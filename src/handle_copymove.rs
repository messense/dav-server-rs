use futures_util::{FutureExt, StreamExt, future::BoxFuture};
use headers::HeaderMapExt;
use http::{Request, Response, StatusCode};

use crate::async_stream::AsyncStream;
use crate::body::Body;
use crate::conditional::*;
use crate::davheaders::{self, Depth};
use crate::davpath::DavPath;
use crate::errors::*;
use crate::fs::*;
use crate::multierror::{MultiError, multi_error};
use crate::{DavInner, DavResult, util::DavMethod};

// map_err helper.
async fn add_status<'a>(
    m_err: &'a mut MultiError,
    path: &'a DavPath,
    e: impl Into<DavError> + 'static,
) -> DavResult<()> {
    let daverror = e.into();
    if let Err(x) = m_err.add_status(path, daverror.statuscode()).await {
        return Err(x.into());
    }
    Err(daverror)
}

impl<C: Clone + Send + Sync + 'static> DavInner<C> {
    pub(crate) fn do_copy<'a>(
        &'a self,
        source: &'a DavPath,
        topdest: &'a DavPath,
        dest: &'a DavPath,
        depth: Depth,
        multierror: &'a mut MultiError,
        target_replaced: bool,
    ) -> BoxFuture<'a, DavResult<()>> {
        async move {
            // when doing "COPY /a/b /a/b/c make sure we don't recursively
            // copy /a/b/c/ into /a/b/c.
            if source == topdest {
                return Ok(());
            }

            if !crate::handle_acl::has_privilege(
                self.fs.as_ref(),
                source,
                &self.credentials,
                &DavPrivilege::Read,
            )
            .await?
            {
                return add_status(multierror, source, StatusCode::FORBIDDEN).await;
            }

            let target_meta = match self.fs.symlink_metadata(dest, &self.credentials).await {
                Ok(meta) => Some(meta),
                Err(FsError::NotFound) => None,
                Err(error) => return add_status(multierror, dest, error).await,
            };
            let target_exists = target_meta.is_some();
            if self.fs.supports_acl() {
                if target_exists || (dest == topdest && target_replaced) {
                    for privilege in [DavPrivilege::WriteContent, DavPrivilege::WriteProperties] {
                        if !crate::handle_acl::has_privilege(
                            self.fs.as_ref(),
                            dest,
                            &self.credentials,
                            &privilege,
                        )
                        .await?
                        {
                            return add_status(multierror, dest, StatusCode::FORBIDDEN).await;
                        }
                    }
                } else {
                    let parent = dest.parent();
                    if !crate::handle_acl::has_privilege(
                        self.fs.as_ref(),
                        &parent,
                        &self.credentials,
                        &DavPrivilege::Bind,
                    )
                    .await?
                    {
                        return add_status(multierror, dest, StatusCode::FORBIDDEN).await;
                    }
                }
            }

            // source must exist.
            let meta = match self.fs.metadata(source, &self.credentials).await {
                Err(e) => return add_status(multierror, source, e).await,
                Ok(m) => m,
            };
            let preserve_destination_collection = target_meta
                .as_ref()
                .is_some_and(|target| target.is_dir() && meta.is_dir());
            if target_meta
                .as_ref()
                .is_some_and(|target| target.is_dir() != meta.is_dir())
            {
                if let Err(error) = self
                    .delete_items(
                        multierror,
                        Depth::Infinity,
                        target_meta.unwrap(),
                        dest,
                        crate::handle_delete::DeleteAclRequirement::ReplaceTarget,
                    )
                    .await
                {
                    return match error {
                        DavError::Status(_) => Ok(()),
                        error => Err(error),
                    };
                }
            }

            // if it's a file we can overwrite it.
            if !meta.is_dir() {
                return match self.fs.copy(source, dest, &self.credentials).await {
                    Ok(_) => Ok(()),
                    Err(e) => {
                        debug!("do_copy: self.fs.copy error: {e:?}");
                        add_status(multierror, source, e).await
                    }
                };
            }

            // The file system may copy the whole collection at once, unless the
            // destination is inside it.
            // TODO: support copy_tree for ACL
            if depth == Depth::Infinity
                && !topdest.as_bytes().starts_with(source.as_bytes())
                && !self.fs.supports_acl()
                && !self.fs.supports_versioning()
            {
                match self.fs.copy_tree(source, dest, &self.credentials).await {
                    Ok(()) => return Ok(()),
                    Err(FsError::NotImplemented) => {}
                    Err(e) => {
                        debug!("do_copy: self.fs.copy_tree error: {e:?}");
                        return add_status(multierror, source, e).await;
                    }
                }
            }

            // Copying a directory onto an existing directory with Depth 0
            // is not an error. It means "only copy properties" (which
            // we do not do yet).
            if let Err(e) = self.fs.create_dir(dest, &self.credentials).await
                && (depth != Depth::Zero || e != FsError::Exists)
            {
                debug!("do_copy: self.fs.create_dir({dest}) error: {e:?}");
                return add_status(multierror, dest, e).await;
            }

            // only recurse when Depth > 0.
            if depth == Depth::Zero {
                return Ok(());
            }

            let mut entries = match self
                .fs
                .read_dir(source, ReadDirMeta::DataSymlink, &self.credentials)
                .await
            {
                Ok(entries) => entries,
                Err(e) => {
                    debug!("do_copy: self.fs.read_dir error: {e:?}");
                    return add_status(multierror, source, e).await;
                }
            };

            // If we encounter errors, just print them, and keep going.
            // Last seen error is returned from function.
            let mut retval = Ok::<_, DavError>(());
            let mut source_names = Vec::new();
            while let Some(dirent) = entries.next().await {
                let dirent = match dirent {
                    Ok(dirent) => dirent,
                    Err(e) => return add_status(multierror, source, e).await,
                };

                // NOTE: dirent.metadata() behaves like symlink_metadata()
                let meta = match dirent.metadata().await {
                    Ok(meta) => meta,
                    Err(e) => return add_status(multierror, source, e).await,
                };
                let name = dirent.name();
                source_names.push(name.to_vec());
                let mut nsrc = source.clone();
                let mut ndest = dest.clone();
                nsrc.push_segment(&name);
                ndest.push_segment(&name);

                if meta.is_dir() {
                    nsrc.add_slash();
                    ndest.add_slash();
                }
                // recurse.
                if let Err(e) = self
                    .do_copy(&nsrc, topdest, &ndest, depth, multierror, false)
                    .await
                {
                    retval = Err(e);
                }
            }

            if preserve_destination_collection {
                let mut entries = match self
                    .fs
                    .read_dir(dest, ReadDirMeta::DataSymlink, &self.credentials)
                    .await
                {
                    Ok(entries) => entries,
                    Err(error) => return add_status(multierror, dest, error).await,
                };
                while let Some(dirent) = entries.next().await {
                    let dirent = match dirent {
                        Ok(dirent) => dirent,
                        Err(error) => {
                            retval = add_status(multierror, dest, error).await;
                            continue;
                        }
                    };
                    let name = dirent.name();
                    if source_names.iter().any(|source_name| source_name == &name) {
                        continue;
                    }
                    let mut target_path = dest.clone();
                    target_path.push_segment(&name);
                    let meta = match dirent.metadata().await {
                        Ok(meta) => meta,
                        Err(error) => {
                            retval = add_status(multierror, &target_path, error).await;
                            continue;
                        }
                    };
                    target_path.add_slash_if(meta.is_dir());
                    if let Err(error) = self
                        .delete_items(
                            multierror,
                            Depth::Infinity,
                            meta,
                            &target_path,
                            crate::handle_delete::DeleteAclRequirement::Unbind,
                        )
                        .await
                    {
                        match error {
                            DavError::Status(_) => retval = Err(error),
                            _ => return Err(error),
                        }
                    }
                }
            }

            retval
        }
        .boxed()
    }

    // Right now we handle MOVE with a simple RENAME. RFC4918 #9.9.2 talks
    // about "partially failed moves", which means that we might have to
    // try to move directories with increasing granularity to move as much
    // as possible instead of all-or-nothing.
    //
    // Note that this might not be optional, as the RFC says:
    //
    //  "Any headers included with MOVE MUST be applied in processing every
    //   resource to be moved with the exception of the Destination header."
    //
    // .. so for perfect compliance we might have to process all resources
    // one-by-one anyway. But seriously, who cares.
    //
    pub(crate) async fn do_move<'a>(
        &'a self,
        source: &'a DavPath,
        dest: &'a DavPath,
        multierror: &'a mut MultiError,
    ) -> DavResult<()> {
        if let Err(e) = self.fs.rename(source, dest, &self.credentials).await {
            add_status(multierror, source, e).await
        } else {
            Ok(())
        }
    }

    pub(crate) async fn handle_copymove(
        self,
        req: &Request<()>,
        method: DavMethod,
    ) -> DavResult<Response<Body>> {
        // get and check headers.
        let overwrite = req
            .headers()
            .typed_get::<davheaders::Overwrite>()
            .is_none_or(|o| o.0);
        let depth = match req.headers().typed_get::<Depth>() {
            Some(Depth::Infinity) | None => Depth::Infinity,
            Some(Depth::Zero) if method == DavMethod::Copy => Depth::Zero,
            _ => return Err(StatusCode::BAD_REQUEST.into()),
        };

        // decode and validate destination.
        let dest = match req.headers().typed_get::<davheaders::Destination>() {
            Some(dest) => DavPath::from_str_and_prefix(&dest.0, &self.prefix)?,
            None => return Err(StatusCode::BAD_REQUEST.into()),
        };
        // for MOVE, tread with care- if the path ends in "/" but it actually
        // is a symlink, we want to move the symlink, not what it points to.
        let mut path = self.path(req);
        let meta = if method == DavMethod::Move {
            let meta = self.fs.symlink_metadata(&path, &self.credentials).await?;
            if meta.is_symlink() {
                let m2 = self.fs.metadata(&path, &self.credentials).await?;
                path.add_slash_if(m2.is_dir());
            }
            meta
        } else {
            self.fs.metadata(&path, &self.credentials).await?
        };
        path.add_slash_if(meta.is_dir());

        // parent of the destination must exist.
        if !self.has_parent(&dest).await {
            return Err(StatusCode::CONFLICT.into());
        }

        // for the destination, also check if it's a symlink. If we are going
        // to remove it first, we want to remove the link, not what it points to.
        let (dest_is_file, dmeta) = match self.fs.symlink_metadata(&dest, &self.credentials).await {
            Ok(meta) => {
                let mut is_file = false;
                if meta.is_symlink()
                    && let Ok(m) = self.fs.metadata(&dest, &self.credentials).await
                {
                    is_file = m.is_file();
                }
                if meta.is_file() {
                    is_file = true;
                }
                (is_file, Ok(meta))
            }
            Err(e) => (false, Err(e)),
        };

        // check if overwrite is "F"
        let exists = dmeta.is_ok();
        if !overwrite && exists {
            return Err(StatusCode::PRECONDITION_FAILED.into());
        }
        if method == DavMethod::Copy {
            if exists {
                for privilege in [DavPrivilege::WriteContent, DavPrivilege::WriteProperties] {
                    if !crate::handle_acl::has_privilege(
                        self.fs.as_ref(),
                        &dest,
                        &self.credentials,
                        &privilege,
                    )
                    .await?
                    {
                        return crate::handle_acl::need_privileges_response(
                            &self.dav_prefix,
                            &dest,
                            &privilege,
                        );
                    }
                }
            } else if !crate::handle_acl::has_privilege(
                self.fs.as_ref(),
                &dest.parent(),
                &self.credentials,
                &DavPrivilege::Bind,
            )
            .await?
            {
                return crate::handle_acl::need_privileges_response(
                    &self.dav_prefix,
                    &dest.parent(),
                    &DavPrivilege::Bind,
                );
            }
        } else {
            let source_parent = self.path(req).parent();
            if !crate::handle_acl::has_privilege(
                self.fs.as_ref(),
                &source_parent,
                &self.credentials,
                &DavPrivilege::Unbind,
            )
            .await?
            {
                return crate::handle_acl::need_privileges_response(
                    &self.dav_prefix,
                    &source_parent,
                    &DavPrivilege::Unbind,
                );
            }
            if !crate::handle_acl::has_privilege(
                self.fs.as_ref(),
                &dest.parent(),
                &self.credentials,
                &DavPrivilege::Bind,
            )
            .await?
            {
                return crate::handle_acl::need_privileges_response(
                    &self.dav_prefix,
                    &dest.parent(),
                    &DavPrivilege::Bind,
                );
            }
            if overwrite
                && exists
                && !crate::handle_acl::has_privilege(
                    self.fs.as_ref(),
                    &dest.parent(),
                    &self.credentials,
                    &DavPrivilege::Unbind,
                )
                .await?
            {
                return crate::handle_acl::need_privileges_response(
                    &self.dav_prefix,
                    &dest.parent(),
                    &DavPrivilege::Unbind,
                );
            }
        }

        // check if source == dest
        if path == dest {
            return Err(StatusCode::FORBIDDEN.into());
        }

        // check If and If-* headers for source URL
        let tokens = match if_match_get_tokens(
            req,
            Some(meta.as_ref()),
            self.fs.as_ref(),
            &self.ls,
            &path,
            &self.credentials,
        )
        .await
        {
            Ok(t) => t,
            Err(s) => return Err(s.into()),
        };

        // check locks. since we cancel the entire operation if there is
        // a conflicting lock, we do not return a 207 multistatus, but
        // just a simple status.
        if let Some(ref locksystem) = self.ls {
            let principal = self.principal.as_deref();
            if method == DavMethod::Move {
                // for MOVE check if source path is locked
                if let Err(_l) = locksystem
                    .check(&path, principal, false, true, &tokens)
                    .await
                {
                    return Err(StatusCode::LOCKED.into());
                }
            }
            // for MOVE and COPY check if destination is locked
            if let Err(_l) = locksystem
                .check(&dest, principal, false, true, &tokens)
                .await
            {
                return Err(StatusCode::LOCKED.into());
            }
        }

        let req_path = path.clone();
        // A failure of only the destination itself is answered with a plain status.
        let dest_path = dest.clone();

        let dav_prefix = self.dav_prefix.clone();
        let items = AsyncStream::new(|tx| {
            async move {
                let mut multierror = MultiError::new(tx);

                // MOVE onto an existing destination: the file system may replace it
                // in one step.
                if method == DavMethod::Move && overwrite && exists {
                    match self
                        .fs
                        .rename_replace(&path, &dest, &self.credentials)
                        .await
                    {
                        Ok(()) => {
                            if let Some(ref locksystem) = self.ls {
                                let _ = locksystem.delete(&dest).await;
                                locksystem.delete(&path).await.ok();
                            }
                            let _ = multierror.add_status(&path, StatusCode::NO_CONTENT).await;
                            return Ok(());
                        }
                        Err(FsError::NotImplemented) => {}
                        Err(e) => {
                            let _ = add_status(&mut multierror, &path, e).await;
                            return Ok(());
                        }
                    }
                }

                // see if we need to delete the destination first.
                let destination_type_matches = dmeta
                    .as_ref()
                    .is_ok_and(|destination_meta| destination_meta.is_dir() == meta.is_dir());
                let replace_destination = overwrite
                    && exists
                    && (method == DavMethod::Move
                        || !destination_type_matches
                        || !self.fs.supports_versioning());
                if replace_destination && (depth != Depth::Zero || dest_is_file) {
                    trace!("handle_copymove: deleting destination {dest}");
                    let acl_requirement = if method == DavMethod::Copy {
                        crate::handle_delete::DeleteAclRequirement::ReplaceTarget
                    } else {
                        crate::handle_delete::DeleteAclRequirement::Unbind
                    };
                    if self
                        .delete_items(
                            &mut multierror,
                            Depth::Infinity,
                            dmeta.unwrap(),
                            &dest,
                            acl_requirement,
                        )
                        .await
                        .is_err()
                    {
                        return Ok(());
                    }
                    // should really do this per item, in case the delete partially fails. See TODO.md
                    if let Some(ref locksystem) = self.ls {
                        let _ = locksystem.delete(&dest).await;
                    }
                }

                // COPY or MOVE.
                if method == DavMethod::Copy {
                    if self
                        .do_copy(
                            &path,
                            &dest,
                            &dest,
                            depth,
                            &mut multierror,
                            replace_destination,
                        )
                        .await
                        .is_ok()
                    {
                        let s = if exists {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::CREATED
                        };
                        let _ = multierror.add_status(&path, s).await;
                    }
                } else {
                    // move and if successful, remove locks at old location.
                    if self.do_move(&path, &dest, &mut multierror).await.is_ok() {
                        if let Some(ref locksystem) = self.ls {
                            locksystem.delete(&path).await.ok();
                        }
                        let s = if exists {
                            StatusCode::NO_CONTENT
                        } else {
                            StatusCode::CREATED
                        };
                        let _ = multierror.add_status(&path, s).await;
                    }
                }
                Ok::<_, DavError>(())
            }
        });

        multi_error(req_path, Some(dest_path), dav_prefix, items).await
    }
}
