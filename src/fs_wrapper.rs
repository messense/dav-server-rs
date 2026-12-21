//! A decorator that combines an existing filesystem with ACL and version hooks.

use std::future::Future;
use std::pin::Pin;
use std::time::SystemTime;

#[cfg(feature = "proppatch")]
use http::StatusCode;

use crate::davpath::DavPath;
use crate::fs::{
    DavAcl, DavAclRestrictions, DavDirEntry, DavFile, DavMetaData, DavPrincipalPropertySearch,
    DavPrincipalSearchProperty, DavPrincipalSearchResult, DavPrivilege, DavProp, DavVersionHistory,
    FsError, FsFuture, FsStream, GuardedFileSystem, OpenOptions, ReadDirMeta,
};

/// Optional ACL and version operations used by [`GuardedFileSystemWrapper`].
pub trait GuardedFileSystemHooks<C>: Send + Sync
where
    C: Clone + Send + Sync + 'static,
{
    /// Whether this hook provider supports RFC 3744 ACL operations.
    ///
    /// Providers returning `true` must implement the ACL and principal report
    /// hooks required by the protocol.
    fn supports_acl(&self) -> bool {
        false
    }

    /// Return the stored ACL.
    fn get_acl<'a>(&'a self, _path: &'a DavPath, _credentials: &'a C) -> FsFuture<'a, DavAcl> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Replace the modifiable entries in an ACL.
    fn set_acl<'a>(
        &'a self,
        _path: &'a DavPath,
        _acl: DavAcl,
        _credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Return the effective privileges for the current user.
    fn current_user_privileges<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrivilege>> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Return restrictions on ACL updates.
    fn acl_restrictions<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, DavAclRestrictions> {
        Box::pin(async { Ok(DavAclRestrictions::default()) })
    }

    /// Return URLs of resources whose ACLs are inherited by `path`.
    fn inherited_acl_set<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Return collections containing principals available for ACLs.
    fn principal_collection_set<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Return the principal that owns a resource.
    fn owner<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    /// Return alternate descriptive URIs for a principal.
    fn alternate_uri_set<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Return direct members of a group principal.
    fn group_member_set<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Return groups in which a principal is a direct member.
    fn group_membership<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Find collection members that match the authenticated principal.
    fn principal_match<'a>(
        &'a self,
        _path: &'a DavPath,
        _principal_property: Option<DavProp>,
        _match_self: bool,
        _requested_properties: Vec<DavProp>,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrincipalSearchResult>> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Search principals using property constraints.
    fn principal_property_search<'a>(
        &'a self,
        _path: &'a DavPath,
        _searches: Vec<DavPrincipalPropertySearch>,
        _requested_properties: Vec<DavProp>,
        _apply_to_principal_collection_set: bool,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrincipalSearchResult>> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Return the searchable properties for principal search reports.
    fn principal_search_properties<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrincipalSearchProperty>> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Whether this hook provider supports DeltaV version control.
    fn supports_versioning(&self) -> bool {
        false
    }

    /// Create an initial version history for a resource.
    fn version_control<'a>(&'a self, _path: &'a DavPath, _credentials: &'a C) -> FsFuture<'a, ()> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Check out the current checked-in version.
    fn checkout<'a>(
        &'a self,
        _path: &'a DavPath,
        _fork_ok: bool,
        _credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Check in the working resource and return its new version URL.
    fn checkin<'a>(
        &'a self,
        _path: &'a DavPath,
        _keep_checked_out: bool,
        _fork_ok: bool,
        _credentials: &'a C,
    ) -> FsFuture<'a, String> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Discard a checkout and restore the checked-in state.
    fn uncheckout<'a>(&'a self, _path: &'a DavPath, _credentials: &'a C) -> FsFuture<'a, ()> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }

    /// Return version-history metadata.
    fn version_history<'a>(
        &'a self,
        _path: &'a DavPath,
        _credentials: &'a C,
    ) -> FsFuture<'a, DavVersionHistory> {
        Box::pin(async { Err(FsError::NotImplemented) })
    }
}

/// Combine an existing guarded filesystem with separate ACL/version hooks.
///
/// The inner filesystem continues to own ordinary file operations. `Hooks`
/// supplies credential-aware protocol state without requiring a storage
/// adapter to duplicate its file-operation implementation.
#[derive(Clone)]
pub struct GuardedFileSystemWrapper<Fs, Hooks> {
    inner: Fs,
    hooks: Hooks,
}

impl<Fs, Hooks> GuardedFileSystemWrapper<Fs, Hooks> {
    /// Create a wrapper around a filesystem and its protocol hook provider.
    pub fn new(inner: Fs, hooks: Hooks) -> Self {
        Self { inner, hooks }
    }
}

impl<C, Fs, Hooks> GuardedFileSystem<C> for GuardedFileSystemWrapper<Fs, Hooks>
where
    C: Clone + Send + Sync + 'static,
    Fs: GuardedFileSystem<C> + Clone,
    Hooks: GuardedFileSystemHooks<C> + Clone,
{
    fn open<'a>(
        &'a self,
        path: &'a DavPath,
        options: OpenOptions,
        credentials: &'a C,
    ) -> FsFuture<'a, Box<dyn DavFile>> {
        self.inner.open(path, options, credentials)
    }

    fn read_dir<'a>(
        &'a self,
        path: &'a DavPath,
        meta: ReadDirMeta,
        credentials: &'a C,
    ) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
        self.inner.read_dir(path, meta, credentials)
    }

    fn metadata<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.inner.metadata(path, credentials)
    }

    fn symlink_metadata<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Box<dyn DavMetaData>> {
        self.inner.symlink_metadata(path, credentials)
    }

    fn principal_metadata<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Option<Box<dyn DavMetaData>>> {
        self.inner.principal_metadata(path, credentials)
    }

    fn create_dir<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, ()> {
        self.inner.create_dir(path, credentials)
    }

    fn remove_dir<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, ()> {
        self.inner.remove_dir(path, credentials)
    }

    fn remove_file<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, ()> {
        self.inner.remove_file(path, credentials)
    }

    fn rename<'a>(
        &'a self,
        from: &'a DavPath,
        to: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.inner.rename(from, to, credentials)
    }

    fn rename_replace<'a>(
        &'a self,
        from: &'a DavPath,
        to: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.inner.rename_replace(from, to, credentials)
    }

    fn copy<'a>(
        &'a self,
        from: &'a DavPath,
        to: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.inner.copy(from, to, credentials)
    }

    fn remove_tree<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, ()> {
        self.inner.remove_tree(path, credentials)
    }

    fn copy_tree<'a>(
        &'a self,
        from: &'a DavPath,
        to: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.inner.copy_tree(from, to, credentials)
    }

    fn set_accessed<'a>(
        &'a self,
        path: &'a DavPath,
        tm: SystemTime,
        credentials: &C,
    ) -> FsFuture<'a, ()> {
        self.inner.set_accessed(path, tm, credentials)
    }

    fn set_modified<'a>(
        &'a self,
        path: &'a DavPath,
        tm: SystemTime,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.inner.set_modified(path, tm, credentials)
    }

    fn set_created<'a>(
        &'a self,
        path: &'a DavPath,
        tm: SystemTime,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.inner.set_created(path, tm, credentials)
    }

    fn have_props<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        self.inner.have_props(path, credentials)
    }

    #[cfg(feature = "proppatch")]
    fn patch_props<'a>(
        &'a self,
        path: &'a DavPath,
        patch: Vec<(bool, DavProp)>,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<(StatusCode, DavProp)>> {
        self.inner.patch_props(path, patch, credentials)
    }

    fn get_props<'a>(
        &'a self,
        path: &'a DavPath,
        do_content: bool,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavProp>> {
        self.inner.get_props(path, do_content, credentials)
    }

    fn get_prop<'a>(
        &'a self,
        path: &'a DavPath,
        prop: DavProp,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<u8>> {
        self.inner.get_prop(path, prop, credentials)
    }

    fn get_quota<'a>(&'a self, credentials: &'a C) -> FsFuture<'a, (u64, Option<u64>)> {
        self.inner.get_quota(credentials)
    }

    fn get_quota_at<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, (u64, Option<u64>)> {
        self.inner.get_quota_at(path, credentials)
    }

    fn get_acl<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, DavAcl> {
        self.hooks.get_acl(path, credentials)
    }

    fn set_acl<'a>(
        &'a self,
        path: &'a DavPath,
        acl: DavAcl,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.hooks.set_acl(path, acl, credentials)
    }

    fn current_user_privileges<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrivilege>> {
        self.hooks.current_user_privileges(path, credentials)
    }

    fn acl_restrictions<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, DavAclRestrictions> {
        self.hooks.acl_restrictions(path, credentials)
    }

    fn inherited_acl_set<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        self.hooks.inherited_acl_set(path, credentials)
    }

    fn principal_collection_set<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        self.hooks.principal_collection_set(path, credentials)
    }

    fn supports_acl(&self) -> bool {
        self.hooks.supports_acl()
    }

    fn owner<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, Option<String>> {
        self.hooks.owner(path, credentials)
    }

    fn alternate_uri_set<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        self.hooks.alternate_uri_set(path, credentials)
    }

    fn group_member_set<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        self.hooks.group_member_set(path, credentials)
    }

    fn group_membership<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<String>> {
        self.hooks.group_membership(path, credentials)
    }

    fn principal_match<'a>(
        &'a self,
        path: &'a DavPath,
        principal_property: Option<DavProp>,
        match_self: bool,
        requested_properties: Vec<DavProp>,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrincipalSearchResult>> {
        self.hooks.principal_match(
            path,
            principal_property,
            match_self,
            requested_properties,
            credentials,
        )
    }

    fn principal_property_search<'a>(
        &'a self,
        path: &'a DavPath,
        searches: Vec<DavPrincipalPropertySearch>,
        requested_properties: Vec<DavProp>,
        apply_to_principal_collection_set: bool,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrincipalSearchResult>> {
        self.hooks.principal_property_search(
            path,
            searches,
            requested_properties,
            apply_to_principal_collection_set,
            credentials,
        )
    }

    fn principal_search_properties<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, Vec<DavPrincipalSearchProperty>> {
        self.hooks.principal_search_properties(path, credentials)
    }

    fn version_control<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, ()> {
        self.hooks.version_control(path, credentials)
    }

    fn checkout<'a>(
        &'a self,
        path: &'a DavPath,
        fork_ok: bool,
        credentials: &'a C,
    ) -> FsFuture<'a, ()> {
        self.hooks.checkout(path, fork_ok, credentials)
    }

    fn checkin<'a>(
        &'a self,
        path: &'a DavPath,
        keep_checked_out: bool,
        fork_ok: bool,
        credentials: &'a C,
    ) -> FsFuture<'a, String> {
        self.hooks
            .checkin(path, keep_checked_out, fork_ok, credentials)
    }

    fn uncheckout<'a>(&'a self, path: &'a DavPath, credentials: &'a C) -> FsFuture<'a, ()> {
        self.hooks.uncheckout(path, credentials)
    }

    fn version_history<'a>(
        &'a self,
        path: &'a DavPath,
        credentials: &'a C,
    ) -> FsFuture<'a, DavVersionHistory> {
        self.hooks.version_history(path, credentials)
    }

    fn supports_versioning(&self) -> bool {
        self.hooks.supports_versioning()
    }
}
