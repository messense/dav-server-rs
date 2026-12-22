use std::borrow::Cow;
use std::collections::HashMap;
#[cfg(feature = "proppatch")]
use std::convert::TryFrom;
use std::io::{self, Cursor};
use std::sync::LazyLock;

use futures_util::{FutureExt, StreamExt, future::BoxFuture};
use headers::HeaderMapExt;
use http::{Request, Response, StatusCode, Uri};

use crate::{DavOptionHide, xmltree_ext::*};
use xml::EmitterConfig;
use xml::common::XmlVersion;
use xml::name::Name;
use xml::namespace::Namespace;
use xml::writer::EventWriter;
use xml::writer::XmlEvent as XmlWEvent;
use xmltree::{Element, XMLNode};

use crate::async_stream::AsyncStream;
use crate::body::Body;
use crate::davheaders;
use crate::davpath::*;
use crate::errors::*;
use crate::fs::*;
use crate::handle_lock::{list_lockdiscovery, list_supportedlock};
use crate::ls::*;
use crate::util::MemBuffer;
#[cfg(feature = "proppatch")]
use crate::util::httpdate_to_systemtime;
use crate::util::{
    dav_xml_error, systemtime_to_httpdate, systemtime_to_rfc3339_without_nanosecond,
};
use crate::{DavInner, DavResult};

#[cfg(feature = "caldav")]
use crate::caldav::*;
#[cfg(feature = "carddav")]
use crate::carddav::*;

const NS_APACHE_URI: &str = "http://apache.org/dav/props/";
const NS_DAV_URI: &str = "DAV:";
const NS_MS_URI: &str = "urn:schemas-microsoft-com:";
const NS_NEXTCLOUD_URI: &str = "http://nextcloud.org/ns";
const NS_OWNCLOUD_URI: &str = "http://owncloud.org/ns";

// list returned by PROPFIND <propname/>.
#[cfg(all(feature = "caldav", feature = "carddav"))]
const PROPNAME_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "D:supported-privilege-set",
    "D:principal-URL",
    "D:owner",
    "D:quota-available-bytes",
    "D:quota-used-bytes",
    "A:executable",
    "Z:Win32LastAccessTime",
    "C:calendar-description",
    "C:calendar-timezone",
    "C:supported-calendar-component-set",
    "C:supported-calendar-data",
    "C:calendar-home-set",
    "CARD:addressbook-description",
    "CARD:supported-address-data",
    "CARD:addressbook-home-set",
    "CARD:max-resource-size",
];

#[cfg(all(feature = "caldav", not(feature = "carddav")))]
const PROPNAME_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "D:supported-privilege-set",
    "D:principal-URL",
    "D:owner",
    "D:quota-available-bytes",
    "D:quota-used-bytes",
    "A:executable",
    "Z:Win32LastAccessTime",
    "C:calendar-description",
    "C:calendar-timezone",
    "C:supported-calendar-component-set",
    "C:supported-calendar-data",
    "C:calendar-home-set",
];

#[cfg(all(feature = "carddav", not(feature = "caldav")))]
const PROPNAME_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "D:supported-privilege-set",
    "D:principal-URL",
    "D:owner",
    "D:quota-available-bytes",
    "D:quota-used-bytes",
    "A:executable",
    "Z:Win32LastAccessTime",
    "CARD:addressbook-description",
    "CARD:supported-address-data",
    "CARD:addressbook-home-set",
    "CARD:max-resource-size",
];

#[cfg(not(any(feature = "caldav", feature = "carddav")))]
const PROPNAME_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "D:supported-privilege-set",
    "D:principal-URL",
    "D:owner",
    "D:quota-available-bytes",
    "D:quota-used-bytes",
    "A:executable",
    "Z:Win32LastAccessTime",
];

// properties returned by PROPFIND <allprop/> or empty body.
#[cfg(all(feature = "caldav", feature = "carddav"))]
const ALLPROP_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "C:supported-calendar-component-set",
    "C:supported-calendar-data",
    "CARD:supported-address-data",
];

#[cfg(all(feature = "caldav", not(feature = "carddav")))]
const ALLPROP_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "C:supported-calendar-component-set",
    "C:supported-calendar-data",
];

#[cfg(all(feature = "carddav", not(feature = "caldav")))]
const ALLPROP_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "CARD:supported-address-data",
];

#[cfg(not(any(feature = "caldav", feature = "carddav")))]
const ALLPROP_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
];

// properties returned by PROPFIND with empty body for Microsoft clients.
const MS_ALLPROP_STR: &[&str] = &[
    "D:creationdate",
    "D:displayname",
    "D:getcontentlanguage",
    "D:getcontentlength",
    "D:getcontenttype",
    "D:getetag",
    "D:getlastmodified",
    "D:lockdiscovery",
    "D:resourcetype",
    "D:supportedlock",
    "Z:Win32CreationTime",
    "Z:Win32FileAttributes",
    "Z:Win32LastAccessTime",
    "Z:Win32LastModifiedTime",
];

static ALLPROP: LazyLock<Vec<Element>> = LazyLock::new(|| init_staticprop(ALLPROP_STR));
static MS_ALLPROP: LazyLock<Vec<Element>> = LazyLock::new(|| init_staticprop(MS_ALLPROP_STR));
static PROPNAME: LazyLock<Vec<Element>> = LazyLock::new(|| init_staticprop(PROPNAME_STR));

type Emitter = EventWriter<MemBuffer>;
type Sender = crate::async_stream::Sender<bytes::Bytes, io::Error>;

struct StatusElement {
    status: StatusCode,
    element: Element,
}

enum VersionResourceKind {
    Controlled,
    History,
    Version(DavVersion),
}

fn version_resource_kind(history: &DavVersionHistory, path: &DavPath) -> VersionResourceKind {
    if dav_href_matches_path(&history.href, path) {
        return VersionResourceKind::History;
    }
    if let Some(version) = history
        .versions
        .iter()
        .find(|version| dav_href_matches_path(&version.href, path))
    {
        return VersionResourceKind::Version(version.clone());
    }
    VersionResourceKind::Controlled
}

fn dav_href_matches_path(href: &str, path: &DavPath) -> bool {
    let Ok(uri) = href.parse::<Uri>() else {
        return false;
    };
    let Ok(href_path) = DavPath::from_uri_and_prefix(&uri, path.prefix()) else {
        return false;
    };
    let href_path = href_path.with_prefix().as_url_string();
    let request_path = path.with_prefix().as_url_string();
    trim_path_slash(&href_path) == trim_path_slash(&request_path)
}

fn trim_path_slash(path: &str) -> &str {
    if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    }
}

pub(crate) struct PropWriter<C> {
    emitter: Emitter,
    tx: Option<Sender>,
    name: String,
    props: Vec<Element>,
    fs: Box<dyn GuardedFileSystem<C>>,
    ls: Option<Box<dyn DavLockSystem>>,
    useragent: String,
    q_cache: QuotaCache,
    credentials: C,
    principal: Option<String>,
    // Prefix for the DAV: namespace.
    dav_pfx: String,
}

#[derive(Default, Clone, Copy)]
struct QuotaCache {
    // Filesystem-wide quota from `get_quota`, looked up once per request.
    q_state: u32,
    q_used: u64,
    q_total: Option<u64>,
    // Quota of the collection being written, from `get_quota_at`. Looked up once per
    // resource and reset by `write_props`.
    q_at: Option<FsResult<(u64, Option<u64>)>>,
}

fn init_staticprop(p: &[&str]) -> Vec<Element> {
    let mut v = Vec::new();
    for a in p {
        let mut e = Element::new2(*a);
        e.namespace = match e.prefix.as_deref() {
            Some("D") => Some(NS_DAV_URI.to_string()),
            Some("A") => Some(NS_APACHE_URI.to_string()),
            Some("Z") => Some(NS_MS_URI.to_string()),
            _ => None,
        };
        v.push(e);
    }
    v
}

impl<C: Clone + Send + Sync + 'static> DavInner<C> {
    pub(crate) async fn handle_propfind(
        self,
        req: &Request<()>,
        xmldata: &[u8],
    ) -> DavResult<Response<Body>> {
        // No checks on If: and If-* headers here, because I do not see
        // the point and there's nothing in RFC4918 that indicates we should.

        let mut res = Response::new(Body::empty());

        res.headers_mut()
            .typed_insert(headers::CacheControl::new().with_no_cache());
        res.headers_mut().typed_insert(headers::Pragma::no_cache());

        let depth = match req.headers().typed_get::<davheaders::Depth>() {
            Some(davheaders::Depth::Infinity) => {
                if !self.allow_infinity_depth {
                    let ct = "application/xml; charset=utf-8".to_string();
                    res.headers_mut().typed_insert(davheaders::ContentType(ct));
                    // RFC 4918, section 9.1.1: 403 with the
                    // propfind-finite-depth precondition code.
                    *res.status_mut() = StatusCode::FORBIDDEN;
                    *res.body_mut() = dav_xml_error(&self.dav_prefix, "propfind-finite-depth");
                    return Ok(res);
                }
                davheaders::Depth::Infinity
            }
            Some(d) => d,
            None => self.default_depth,
        };

        // path and meta
        let mut path = self.path(req);
        let (meta, is_principal) = self.visible_metadata(&path).await?;
        let meta = self.fixpath(&mut res, &mut path, meta);

        let mut root = None;
        if !xmldata.is_empty() {
            root = match Element::parse2(xmldata) {
                Ok(t) => {
                    if t.name == "propfind" && t.namespace.as_deref() == Some("DAV:") {
                        Some(t)
                    } else {
                        return Err(DavError::XmlParseError);
                    }
                }
                Err(_) => return Err(DavError::XmlParseError),
            };
        }

        let (name, mut props) = match root {
            None => ("allprop", Vec::new()),
            Some(mut elem) => {
                // RFC 4918 names the element <include>; <includes> is still
                // accepted, as earlier versions read only that name.
                let includes = elem
                    .take_child("include")
                    .or_else(|| elem.take_child("includes"))
                    .map_or(Vec::new(), |n| n.take_child_elems());
                match elem
                    .child_elems_into_iter()
                    .find(|e| e.name == "propname" || e.name == "prop" || e.name == "allprop")
                {
                    Some(elem) => match elem.name.as_str() {
                        "propname" => ("propname", Vec::new()),
                        "prop" => ("prop", elem.take_child_elems()),
                        "allprop" => ("allprop", includes),
                        _ => return Err(DavError::XmlParseError),
                    },
                    None => return Err(DavError::XmlParseError),
                }
            }
        };

        if name == "propname" && is_principal {
            props.extend(init_staticprop(&[
                "D:alternate-URI-set",
                "D:group-member-set",
                "D:group-membership",
            ]));
        }

        trace!("propfind: type request: {name}");

        let mut pw = PropWriter::new(
            req,
            &mut res,
            name,
            props,
            self.fs.clone(),
            self.ls.as_ref(),
            self.principal.clone(),
            self.credentials.clone(),
            &self.dav_prefix,
            #[cfg(any(feature = "caldav", feature = "carddav"))]
            &path,
        )?;

        *res.body_mut() = Body::from(AsyncStream::new(|tx| async move {
            pw.set_tx(tx);
            let is_dir = meta.is_dir();

            pw.write_props(&path, meta, is_principal).await?;
            pw.flush().await?;

            if is_dir && depth != davheaders::Depth::Zero {
                self.propfind_directory(&path, depth, &mut pw).await?;
            }
            pw.close().await?;

            Ok(())
        }));

        Ok(res)
    }

    fn propfind_directory<'a>(
        &'a self,
        path: &'a DavPath,
        depth: davheaders::Depth,
        propwriter: &'a mut PropWriter<C>,
    ) -> BoxFuture<'a, DavResult<()>> {
        async move {
            let mut entries = match self
                .fs
                .read_dir(path, self.get_read_dir_meta(), &self.credentials)
                .await
            {
                Ok(entries) => entries,
                Err(e) => {
                    // if we cannot read_dir, just skip it.
                    error!("read_dir error {e:?}");
                    return Ok(());
                }
            };

            let hide_dot_prefix = self.hide_dot_prefix == DavOptionHide::InListings
                || self.hide_dot_prefix == DavOptionHide::Always;
            while let Some(dirent) = entries.next().await {
                let dirent = match dirent {
                    Ok(dirent) => dirent,
                    Err(e) => {
                        trace!("next dir entry error happened. Skipping {e:?}");
                        continue;
                    }
                };

                if hide_dot_prefix && dirent.name().starts_with(b".") {
                    continue;
                }

                let mut npath = path.clone();
                npath.push_segment(&dirent.name());
                let meta = match dirent.metadata().await {
                    Ok(meta) => meta,
                    Err(e) => {
                        trace!("metadata error on {npath}. Skipping {e:?}");
                        continue;
                    }
                };
                if meta.is_symlink() {
                    continue;
                }
                let is_dir = meta.is_dir();
                if is_dir {
                    npath.add_slash();
                }
                if !crate::handle_acl::has_privilege(
                    self.fs.as_ref(),
                    &npath,
                    &self.credentials,
                    &DavPrivilege::Read,
                )
                .await?
                {
                    propwriter.write_resource_status_response(&npath, StatusCode::FORBIDDEN)?;
                    propwriter.flush().await?;
                    continue;
                }
                // Let the backend flag directory entries as principal resources
                // (RFC3744) so their PROPFIND response is generated accordingly.
                let (meta, is_principal) = if is_dir {
                    match self.fs.principal_metadata(&npath, &self.credentials).await {
                        Ok(Some(pmeta)) => (pmeta, true),
                        Ok(None) => (meta, false),
                        Err(e) => {
                            // Do not fall back to ordinary metadata when the
                            // principal lookup failed: the entry might be a
                            // principal resource we must not expose or recurse
                            // into. Skip it instead.
                            trace!("principal_metadata error on {npath}. Skipping {e:?}");
                            continue;
                        }
                    }
                } else {
                    (meta, false)
                };
                propwriter.write_props(&npath, meta, is_principal).await?;
                propwriter.flush().await?;
                // Only recurse for Depth::Infinity
                if depth == davheaders::Depth::Infinity && is_dir {
                    self.propfind_directory(&npath, depth, propwriter).await?;
                }
            }
            Ok(())
        }
        .boxed()
    }

    // set/change a live property. returns StatusCode::CONTINUE if
    // this wasnt't  a live property (or, if we want it handled
    // as a dead property, e.g. DAV:displayname).
    #[cfg(feature = "proppatch")]
    fn liveprop_set(&self, prop: &Element, can_deadprop: bool) -> StatusCode {
        match prop.namespace.as_deref() {
            Some(NS_DAV_URI) => {
                match prop.name.as_str() {
                    "getcontentlanguage" => {
                        if prop.get_text().is_none() || prop.has_child_elems() {
                            return StatusCode::CONFLICT;
                        }
                        // only here to make "litmus" happy, really...
                        if let Some(s) = prop.get_text()
                            && davheaders::ContentLanguage::try_from(s.as_ref()).is_err()
                        {
                            return StatusCode::CONFLICT;
                        }
                        if can_deadprop {
                            StatusCode::CONTINUE
                        } else {
                            StatusCode::FORBIDDEN
                        }
                    }
                    "displayname" => {
                        if prop.get_text().is_none() || prop.has_child_elems() {
                            return StatusCode::CONFLICT;
                        }
                        if can_deadprop {
                            StatusCode::CONTINUE
                        } else {
                            StatusCode::FORBIDDEN
                        }
                    }
                    "getlastmodified" => {
                        // we might allow setting modified time
                        // by using utimes() on unix. Not yet though.
                        if prop.get_text().is_none() || prop.has_child_elems() {
                            return StatusCode::CONFLICT;
                        }
                        StatusCode::FORBIDDEN
                    }
                    _ => StatusCode::FORBIDDEN,
                }
            }
            Some(NS_APACHE_URI) => {
                match prop.name.as_str() {
                    "executable" => {
                        // we could allow toggling the execute bit.
                        // to be implemented.
                        if prop.get_text().is_none() || prop.has_child_elems() {
                            return StatusCode::CONFLICT;
                        }
                        StatusCode::FORBIDDEN
                    }
                    _ => StatusCode::FORBIDDEN,
                }
            }
            Some(NS_MS_URI) => {
                match prop.name.as_str() {
                    "Win32CreationTime" | "Win32FileAttributes" | "Win32LastAccessTime" => {
                        if prop.get_text().is_none() || prop.has_child_elems() {
                            return StatusCode::CONFLICT;
                        }
                        // Always report back that we successfully
                        // changed these, even if we didn't --
                        // makes the windows webdav client work.
                        StatusCode::OK
                    }
                    // Win32LastModifiedTime is applied in handle_proppatch.
                    _ => StatusCode::FORBIDDEN,
                }
            }
            _ => StatusCode::CONTINUE,
        }
    }

    // In general, live properties cannot be removed, with the
    // exception of getcontentlanguage and displayname.
    #[cfg(feature = "proppatch")]
    fn liveprop_remove(&self, prop: &Element, can_deadprop: bool) -> StatusCode {
        match prop.namespace.as_deref() {
            Some(NS_DAV_URI) => match prop.name.as_str() {
                "getcontentlanguage" | "displayname" => {
                    if can_deadprop {
                        StatusCode::OK
                    } else {
                        StatusCode::FORBIDDEN
                    }
                }
                _ => StatusCode::FORBIDDEN,
            },
            Some(NS_APACHE_URI) | Some(NS_MS_URI) => StatusCode::FORBIDDEN,
            _ => StatusCode::CONTINUE,
        }
    }

    /// The time in a `Win32LastModifiedTime` PROPPATCH, or the status of the
    /// property when the value is malformed.
    #[cfg(feature = "proppatch")]
    fn parse_win32_last_modified(prop: &Element) -> Result<std::time::SystemTime, StatusCode> {
        let Some(text) = prop.get_text() else {
            return Err(StatusCode::CONFLICT);
        };
        if prop.has_child_elems() {
            return Err(StatusCode::CONFLICT);
        }
        httpdate_to_systemtime(text.trim()).ok_or(StatusCode::CONFLICT)
    }

    /// Sets the modification time for `Win32LastModifiedTime`. A filesystem
    /// that cannot set it still reports success, as the Windows client
    /// expects.
    #[cfg(feature = "proppatch")]
    async fn apply_win32_last_modified(
        &self,
        path: &DavPath,
        tm: std::time::SystemTime,
    ) -> StatusCode {
        match self.fs.set_modified(path, tm, &self.credentials).await {
            Ok(()) | Err(FsError::NotImplemented) => StatusCode::OK,
            Err(e) => {
                debug!("failed to apply Win32LastModifiedTime: {e:?}");
                DavError::FsError(e).statuscode()
            }
        }
    }

    #[cfg(feature = "proppatch")]
    pub(crate) async fn handle_proppatch(
        self,
        req: &Request<()>,
        xmldata: &[u8],
    ) -> DavResult<Response<Body>> {
        let mut res = Response::new(Body::empty());

        // file must exist.
        let mut path = self.path(req);
        let meta = self.fs.metadata(&path, &self.credentials).await?;
        let meta = self.fixpath(&mut res, &mut path, meta);

        // check the If and If-* headers.
        let tokens = match crate::conditional::if_match_get_tokens(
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

        // if locked check if we hold that lock.
        if let Some(ref locksystem) = self.ls {
            let principal = self.principal.as_deref();
            if let Err(_l) = locksystem
                .check(&path, principal, false, false, &tokens)
                .await
            {
                return Err(StatusCode::LOCKED.into());
            }
        }

        trace!(target: "xml", "proppatch input:\n{}]\n",
               std::string::String::from_utf8_lossy(xmldata));

        // parse xml
        let tree = Element::parse2(xmldata)?;
        if tree.name != "propertyupdate" {
            return Err(DavError::XmlParseError);
        }

        let mut patch = Vec::new();
        let mut ret = Vec::new();
        // Win32LastModifiedTime values, applied once all instructions are checked.
        let mut mtimes = Vec::new();
        let original_mtime = meta.modified().ok();
        let can_deadprop = self.fs.have_props(&path, &self.credentials).await;

        // Collect before awaiting so the xmltree iterator (not Send) is dropped.
        let updates: Vec<(&str, &Element)> = tree
            .child_elems_iter()
            .flat_map(|elem| {
                elem.child_elems_iter()
                    .filter(|e| e.name == "prop")
                    .flat_map(|e| e.child_elems_iter())
                    .map(move |n| (elem.name.as_str(), n))
            })
            .collect();

        // walk over the element tree and feed "set" and "remove" items to
        // the liveprop_set/liveprop_remove functions. If skipped by those,
        // gather .them in the "patch" Vec to be processed as dead properties.
        for (op, n) in updates {
            match op {
                "set" => {
                    if n.namespace.as_deref() == Some(NS_MS_URI)
                        && n.name == "Win32LastModifiedTime"
                    {
                        match Self::parse_win32_last_modified(n) {
                            Ok(tm) => mtimes.push((tm, element_to_davprop(n))),
                            Err(s) => ret.push((s, element_to_davprop(n))),
                        }
                    } else {
                        match self.liveprop_set(n, can_deadprop) {
                            StatusCode::CONTINUE => patch.push((true, element_to_davprop_full(n))),
                            s => ret.push((s, element_to_davprop(n))),
                        }
                    }
                }
                "remove" => match self.liveprop_remove(n, can_deadprop) {
                    StatusCode::CONTINUE => patch.push((false, element_to_davprop(n))),
                    s => ret.push((s, element_to_davprop(n))),
                },
                _ => {}
            }
        }

        // RFC 4918, section 9.2: the instructions are executed all or none.
        // Nothing has been changed so far. The modification time is set
        // before the dead properties, because it can be restored if they fail.
        let mut failed = ret.iter().any(|(s, _)| s != &StatusCode::OK);
        let mut mtime_changed = false;
        for (tm, prop) in mtimes {
            if failed {
                ret.push((StatusCode::FAILED_DEPENDENCY, prop));
                continue;
            }
            let s = self.apply_win32_last_modified(&path, tm).await;
            if s == StatusCode::OK {
                mtime_changed = true;
            } else {
                failed = true;
            }
            ret.push((s, prop));
        }

        if failed {
            // if any set/remove failed, stop processing here.
            ret = failed_dependency(ret);
            ret.extend(
                patch
                    .into_iter()
                    .map(|(_, p)| (StatusCode::FAILED_DEPENDENCY, p)),
            );
        } else if !patch.is_empty() {
            let deadret = self.fs.patch_props(&path, patch, &self.credentials).await?;
            if deadret.iter().any(|(s, _)| s != &StatusCode::OK) {
                failed = true;
                ret = failed_dependency(ret);
            }
            ret.extend(deadret);
        }

        // Undo a modification time that was set when a later step failed.
        if failed
            && mtime_changed
            && let Some(tm) = original_mtime
            && let Err(e) = self.fs.set_modified(&path, tm, &self.credentials).await
        {
            debug!("failed to restore the modification time: {e:?}");
        }

        // group by statuscode.
        let mut hm = HashMap::new();
        for (code, prop) in ret.into_iter() {
            let mut elem = davprop_to_element(prop);
            // Name DAV: properties with the prefix of the response, not with the one
            // of the request. Their content is kept as it is.
            if elem.namespace.as_deref() == Some(NS_DAV_URI)
                && let Some(fixed) =
                    PropWriter::<C>::fix_prop_namespace_prefix(&elem, &self.dav_prefix, NS_DAV_URI)
            {
                elem = fixed;
            }
            hm.entry(code).or_insert_with(Vec::new).push(elem);
        }

        // And reply.
        let mut pw = PropWriter::new(
            req,
            &mut res,
            "propertyupdate",
            Vec::new(),
            self.fs.clone(),
            None,
            self.principal.clone(),
            self.credentials,
            &self.dav_prefix,
            #[cfg(any(feature = "caldav", feature = "carddav"))]
            &path,
        )?;
        *res.body_mut() = Body::from(AsyncStream::new(|tx| async move {
            pw.set_tx(tx);
            pw.write_propresponse(&path, hm)?;
            pw.close().await?;
            Ok::<_, io::Error>(())
        }));

        Ok(res)
    }
}

impl<C: Clone + Send + Sync + 'static> PropWriter<C> {
    #[allow(clippy::borrowed_box)]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        req: &Request<()>,
        res: &mut Response<Body>,
        name: &str,
        mut props: Vec<Element>,
        fs: Box<dyn GuardedFileSystem<C>>,
        ls: Option<&Box<dyn DavLockSystem>>,
        principal: Option<String>,
        credentials: C,
        dav_pfx: &str,
        #[cfg(any(feature = "caldav", feature = "carddav"))] dav_path: &DavPath,
    ) -> DavResult<Self> {
        let contenttype = "application/xml; charset=utf-8".parse().unwrap();
        res.headers_mut().insert("content-type", contenttype);
        *res.status_mut() = StatusCode::MULTI_STATUS;

        let mut emitter = EventWriter::new_with_config(
            MemBuffer::new(),
            EmitterConfig {
                normalize_empty_elements: false,
                perform_indent: false,
                indent_string: Cow::Borrowed(""),
                ..Default::default()
            },
        );
        emitter.write(XmlWEvent::StartDocument {
            version: XmlVersion::Version10,
            encoding: Some("utf-8"),
            standalone: None,
        })?;

        // user-agent header.
        let ua = match req.headers().get("user-agent") {
            Some(s) => s.to_str().unwrap_or(""),
            None => "",
        };

        if name != "prop" && name != "propertyupdate" {
            let mut v = Vec::new();
            let iter = if name == "allprop" {
                if ua.contains("Microsoft") {
                    MS_ALLPROP.iter()
                } else {
                    ALLPROP.iter()
                }
            } else {
                PROPNAME.iter()
            };
            for a in iter {
                if !props
                    .iter()
                    .any(|e| a.namespace == e.namespace && a.name == e.name)
                {
                    v.push(a.clone());
                }
            }
            props.append(&mut v);
        }
        if fs.supports_acl() && name == "propname" {
            props.extend(init_staticprop(&[
                "D:acl",
                "D:acl-restrictions",
                "D:current-user-privilege-set",
                "D:inherited-acl-set",
                "D:owner",
                "D:principal-collection-set",
            ]));
        }
        if fs.supports_versioning() && (name == "allprop" || name == "propname") {
            props.extend(init_staticprop(&[
                "D:checked-in",
                "D:checked-out",
                "D:version-history",
            ]));
        }

        // check the prop namespaces to see what namespaces
        // we need to put in the preamble.
        let mut ev = XmlWEvent::start_element(Name::prefixed("multistatus", dav_pfx))
            .ns(dav_pfx, NS_DAV_URI);
        if name != "propertyupdate" {
            let mut a = false;
            let mut m = false;
            let mut nc = false; // Nextcloud
            let mut oc = false; // OwnCloud
            #[cfg(feature = "caldav")]
            let mut c = false; // CalDAV
            #[cfg(feature = "carddav")]
            let mut card = false; // CardDAV

            for prop in &props {
                match prop.namespace.as_deref() {
                    Some(NS_APACHE_URI) => a = true,
                    Some(NS_MS_URI) => m = true,
                    Some(NS_NEXTCLOUD_URI) => nc = true,
                    Some(NS_OWNCLOUD_URI) => oc = true,
                    #[cfg(feature = "caldav")]
                    Some(NS_CALDAV_URI) => c = true,
                    #[cfg(feature = "carddav")]
                    Some(NS_CARDDAV_URI) => card = true,
                    _ => {}
                }
            }
            if a {
                ev = ev.ns("A", NS_APACHE_URI);
            }
            if m {
                ev = ev.ns("Z", NS_MS_URI);
            }
            if nc {
                ev = ev.ns("nc", NS_NEXTCLOUD_URI);
            }
            if oc {
                ev = ev.ns("oc", NS_OWNCLOUD_URI);
            }
            #[cfg(feature = "caldav")]
            if c || req.uri().path().starts_with(&format!(
                "{}{}",
                dav_path.prefix(),
                DEFAULT_CALDAV_DIRECTORY
            )) {
                ev = ev.ns("C", NS_CALDAV_URI);
            }
            #[cfg(feature = "carddav")]
            if card
                || req.uri().path().starts_with(&format!(
                    "{}{}",
                    dav_path.prefix(),
                    DEFAULT_CARDDAV_DIRECTORY
                ))
            {
                ev = ev.ns("CARD", NS_CARDDAV_URI);
            }
        }
        emitter.write(ev)?;

        Ok(Self {
            emitter,
            tx: None,
            name: name.to_string(),
            props,
            fs,
            ls: ls.cloned(),
            useragent: ua.to_string(),
            q_cache: Default::default(),
            credentials,
            principal,
            dav_pfx: dav_pfx.to_string(),
        })
    }

    pub fn set_tx(&mut self, tx: Sender) {
        self.tx = Some(tx)
    }

    /// Writes the start tag of the DAV: element `name`, with the configured prefix.
    fn start_dav(&mut self, name: &str) -> Result<(), DavError> {
        let name = Name::prefixed(name, &self.dav_pfx);
        self.emitter.write(XmlWEvent::start_element(name))?;
        Ok(())
    }

    /// Is `path` the URL of the current user's principal resource?
    #[cfg(any(feature = "caldav", feature = "carddav"))]
    fn is_principal_url(&self, path: &DavPath) -> bool {
        let Some(pr) = self.principal.as_deref() else {
            return false;
        };
        let href = path.with_prefix().as_url_string();
        href.trim_end_matches('/') == pr.trim_end_matches('/')
    }

    fn build_elem<T>(
        &self,
        content: bool,
        pfx: &str,
        e: &Element,
        text: T,
    ) -> DavResult<StatusElement>
    where
        T: Into<String>,
    {
        let mut elem = Element {
            prefix: Some(pfx.to_string()),
            namespace: None,
            namespaces: None,
            name: e.name.clone(),
            attributes: HashMap::new(),
            children: Vec::new(),
        };
        if content {
            let t: String = text.into();
            if !t.is_empty() {
                elem.children.push(XMLNode::Text(t));
            }
        }
        Ok(StatusElement {
            status: StatusCode::OK,
            element: elem,
        })
    }

    async fn get_quota<'a>(
        &'a self,
        qc: &'a mut QuotaCache,
        path: &'a DavPath,
        meta: &'a dyn DavMetaData,
    ) -> FsResult<(u64, Option<u64>)> {
        // A collection can report its own quota.
        if meta.is_dir() {
            let at = match qc.q_at {
                Some(at) => at,
                None => {
                    let at = self.fs.get_quota_at(path, &self.credentials).await;
                    qc.q_at = Some(at);
                    at
                }
            };
            match at {
                Ok((used, total)) => {
                    let avail = total.map(|total| total.saturating_sub(used));
                    return Ok((used, avail));
                }
                // Not provided: use the filesystem-wide quota below.
                Err(FsError::NotImplemented) => {}
                Err(e) => return Err(e),
            }
        }

        // do lookup only once.
        match qc.q_state {
            0 => match self.fs.get_quota(&self.credentials).await {
                Err(e) => {
                    qc.q_state = 1;
                    return Err(e);
                }
                Ok((u, t)) => {
                    qc.q_used = u;
                    qc.q_total = t;
                    qc.q_state = 2;
                }
            },
            1 => return Err(FsError::NotImplemented),
            _ => {}
        }

        // if not "/", return for "used" just the size of this file/dir.
        let used = if meta.is_dir() { qc.q_used } else { meta.len() };

        // calculate available space.
        let avail = qc.q_total.map(|total| total.saturating_sub(used));
        Ok((used, avail))
    }

    fn fix_prop_namespace_prefix(prop: &Element, prefix: &str, namespace: &str) -> Option<Element> {
        let namespaces = prop.namespaces.as_ref()?;

        // only do this if we encounter the DAV namespace with a different prefix
        let has_wrong_prefix = namespaces
            .iter()
            .any(|(key, value)| value == namespace && key != prefix);

        if !has_wrong_prefix {
            return None;
        }

        // Bind `prefix` first: `Namespace::put` keeps an existing binding, so a request
        // that binds the same prefix to another namespace (`xmlns:d="urn:x"` next to
        // `xmlns:z="DAV:"`) cannot take its place. The other bindings are copied over.
        let mut new_namespace = Namespace::empty();
        new_namespace.put(prefix, namespace);
        for (k, ns) in namespaces.iter() {
            if ns != namespace {
                new_namespace.put(k, ns);
            }
        }

        let mut cln = prop.clone();
        cln.namespaces = Some(new_namespace);
        cln.prefix = Some(prefix.into());
        Some(cln)
    }

    async fn build_prop<'a>(
        &'a self,
        prop: &'a Element,
        path: &'a DavPath,
        meta: &'a dyn DavMetaData,
        qc: &'a mut QuotaCache,
        docontent: bool,
        is_principal: bool,
    ) -> DavResult<StatusElement> {
        // in some cases, a live property might be stored in the
        // dead prop database, like DAV:displayname.
        let mut try_deadprop = false;
        let mut pfx = "";

        match prop.namespace.as_deref() {
            Some(NS_DAV_URI) => {
                pfx = self.dav_pfx.as_str();

                // prop may come from the document the client sent, so it may contain different
                // namespace prefixs than we are using.
                // We may need to clone it in order to fix its namespace map,and if we do that,
                // we need to keep the clone alive longer than the burrow.
                let cln;
                let prop =
                    if let Some(new_ele) = Self::fix_prop_namespace_prefix(prop, pfx, NS_DAV_URI) {
                        cln = new_ele;
                        &cln
                    } else if prop.prefix.as_deref() != Some(pfx) {
                        // The allprop and propname lists use `D`.
                        let mut c = prop.clone();
                        c.prefix = Some(pfx.to_string());
                        cln = c;
                        &cln
                    } else {
                        prop
                    };

                match prop.name.as_str() {
                    "supported-report-set"
                        if self.fs.supports_acl()
                            || self.fs.supports_versioning()
                            || cfg!(feature = "caldav")
                            || cfg!(feature = "carddav") =>
                    {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: create_supported_report_set(
                                pfx,
                                self.fs.supports_acl(),
                                self.fs.supports_versioning(),
                            ),
                        });
                    }
                    "creationdate" => {
                        if let Ok(time) = meta.created() {
                            let tm = systemtime_to_rfc3339_without_nanosecond(time);
                            return self.build_elem(docontent, pfx, prop, tm);
                        }
                        // use ctime instead - apache seems to do this.
                        if let Ok(ctime) = meta.status_changed() {
                            let mut time = ctime;
                            if let Ok(mtime) = meta.modified()
                                && mtime < ctime
                            {
                                time = mtime;
                            }
                            let tm = systemtime_to_rfc3339_without_nanosecond(time);
                            return self.build_elem(docontent, pfx, prop, tm);
                        }
                    }
                    "displayname" | "getcontentlanguage" => {
                        try_deadprop = true;
                    }
                    "getetag" => {
                        if let Some(etag) = davheaders::ETag::from_meta(meta) {
                            return self.build_elem(docontent, pfx, prop, etag.to_string());
                        }
                    }
                    "getcontentlength" if !meta.is_dir() => {
                        return self.build_elem(docontent, pfx, prop, meta.len().to_string());
                    }
                    "getcontenttype" => {
                        return if meta.is_dir() {
                            self.build_elem(docontent, pfx, prop, "httpd/unix-directory")
                        } else {
                            self.build_elem(docontent, pfx, prop, path.get_mime_type_str())
                        };
                    }
                    "getlastmodified" => {
                        if let Ok(time) = meta.modified() {
                            let tm = systemtime_to_httpdate(time);
                            return self.build_elem(docontent, pfx, prop, tm);
                        }
                    }
                    "resourcetype" => {
                        let mut elem = prop.clone();
                        let version_kind = if self.fs.supports_versioning() && docontent {
                            match self.fs.version_history(path, &self.credentials).await {
                                Ok(history) => Some(version_resource_kind(&history, path)),
                                Err(FsError::NotFound) => None,
                                Err(error) => return Err(error.into()),
                            }
                        } else {
                            None
                        };
                        if meta.is_dir() && docontent {
                            let dir = dav_elem(pfx, "collection");
                            elem.children.push(XMLNode::Element(dir));

                            #[cfg(feature = "caldav")]
                            if meta.is_calendar(path) {
                                let calendar = Element::new2("C:calendar");
                                elem.children.push(XMLNode::Element(calendar));
                            }

                            #[cfg(feature = "carddav")]
                            if meta.is_addressbook(path) {
                                let addressbook = Element::new2("CARD:addressbook");
                                elem.children.push(XMLNode::Element(addressbook));
                            }

                            // RFC3744 principal resource.
                            if is_principal {
                                let principal = dav_elem(pfx, "principal");
                                elem.children.push(XMLNode::Element(principal));
                            }
                        }
                        match version_kind {
                            Some(VersionResourceKind::Controlled) => {
                                elem.children.push(XMLNode::Element(dav_elem(
                                    pfx,
                                    "version-controlled-configuration",
                                )));
                            }
                            Some(VersionResourceKind::History) => {
                                elem.children
                                    .push(XMLNode::Element(dav_elem(pfx, "version-history")));
                            }
                            Some(VersionResourceKind::Version(_)) => {
                                elem.children
                                    .push(XMLNode::Element(dav_elem(pfx, "version")));
                            }
                            None => {}
                        }
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: elem,
                        });
                    }
                    // RFC5397. This property is computed per request, so it
                    // is not included in allprop/propname responses; clients
                    // must ask for it explicitly.
                    "current-user-principal" => {
                        if let Some(pr) = &self.principal {
                            let mut elem = prop.clone();
                            let mut principal_href = dav_elem(pfx, "href");
                            principal_href = principal_href.text(pr.clone());
                            elem.children
                                .push(xmltree::XMLNode::Element(principal_href));
                            return Ok(StatusElement {
                                status: StatusCode::OK,
                                element: elem,
                            });
                        }
                    }
                    "alternate-URI-set" | "group-member-set" | "group-membership"
                        if is_principal =>
                    {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        let hrefs = match prop.name.as_str() {
                            "alternate-URI-set" => {
                                self.fs.alternate_uri_set(path, &self.credentials).await?
                            }
                            "group-member-set" => {
                                self.fs.group_member_set(path, &self.credentials).await?
                            }
                            "group-membership" => {
                                self.fs.group_membership(path, &self.credentials).await?
                            }
                            _ => unreachable!(),
                        };
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: create_href_set(pfx, &prop.name, &hrefs),
                        });
                    }
                    // RFC3744 section 4.3. Only exists on principal resources.
                    "principal-URL" if is_principal => {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        let mut elem = prop.clone();
                        let mut href = dav_elem(pfx, "href");
                        href = href.text(path.with_prefix().as_url_string());
                        elem.children.push(xmltree::XMLNode::Element(href));
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: elem,
                        });
                    }
                    // RFC3744 section 2.1.1. Only exists on principal resources.
                    "owner" if is_principal => {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        let mut elem = prop.clone();
                        let mut href = dav_elem(pfx, "href");
                        href = href.text(path.with_prefix().as_url_string());
                        elem.children.push(xmltree::XMLNode::Element(href));
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: elem,
                        });
                    }
                    "owner" if self.fs.supports_acl() => {
                        if let Some(owner) = self.fs.owner(path, &self.credentials).await? {
                            if !docontent {
                                return self.build_elem(false, pfx, prop, "");
                            }
                            let mut elem = prop.clone();
                            elem.push_element(dav_elem(pfx, "href").text(owner));
                            return Ok(StatusElement {
                                status: StatusCode::OK,
                                element: elem,
                            });
                        }
                    }
                    // RFC3744 section 5.3. The set is static capability
                    // information about the resource, not a per-user claim.
                    "supported-privilege-set" => {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: create_supported_privilege_set(pfx),
                        });
                    }
                    "acl" if self.fs.supports_acl() => {
                        if !crate::handle_acl::has_privilege(
                            self.fs.as_ref(),
                            path,
                            &self.credentials,
                            &DavPrivilege::ReadAcl,
                        )
                        .await?
                        {
                            return Ok(StatusElement {
                                status: StatusCode::FORBIDDEN,
                                element: prop.clone(),
                            });
                        }
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        let acl = self.fs.get_acl(path, &self.credentials).await?;
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: create_acl_element(pfx, &acl),
                        });
                    }
                    "acl-restrictions" if self.fs.supports_acl() => {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        let restrictions =
                            self.fs.acl_restrictions(path, &self.credentials).await?;
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: create_acl_restrictions_element(pfx, &restrictions),
                        });
                    }
                    "current-user-privilege-set" if self.fs.supports_acl() => {
                        if !crate::handle_acl::has_privilege(
                            self.fs.as_ref(),
                            path,
                            &self.credentials,
                            &DavPrivilege::ReadCurrentUserPrivilegeSet,
                        )
                        .await?
                        {
                            return Ok(StatusElement {
                                status: StatusCode::FORBIDDEN,
                                element: prop.clone(),
                            });
                        }
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        let privileges = self
                            .fs
                            .current_user_privileges(path, &self.credentials)
                            .await?;
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: create_current_user_privilege_set(pfx, &privileges),
                        });
                    }
                    "inherited-acl-set" | "principal-collection-set" if self.fs.supports_acl() => {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        let hrefs = if prop.name == "inherited-acl-set" {
                            self.fs.inherited_acl_set(path, &self.credentials).await?
                        } else {
                            self.fs
                                .principal_collection_set(path, &self.credentials)
                                .await?
                        };
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: create_href_set(pfx, &prop.name, &hrefs),
                        });
                    }
                    "version-history"
                    | "checked-in"
                    | "checked-out"
                    | "version-set"
                    | "root-version"
                    | "version-name"
                    | "comment"
                    | "creator-displayname"
                    | "predecessor-set"
                    | "successor-set"
                        if self.fs.supports_versioning() =>
                    {
                        let history = match self.fs.version_history(path, &self.credentials).await {
                            Ok(history) => history,
                            Err(FsError::NotFound) => {
                                return Ok(StatusElement {
                                    status: StatusCode::NOT_FOUND,
                                    element: prop.clone(),
                                });
                            }
                            Err(error) => return Err(error.into()),
                        };
                        let element =
                            match (prop.name.as_str(), version_resource_kind(&history, path)) {
                                ("version-history", VersionResourceKind::Controlled)
                                | ("version-history", VersionResourceKind::Version(_)) => {
                                    Some(create_href_set(
                                        pfx,
                                        &prop.name,
                                        std::slice::from_ref(&history.href),
                                    ))
                                }
                                ("checked-in", VersionResourceKind::Controlled) => {
                                    history.checked_in.as_ref().map(|href| {
                                        create_href_set(pfx, &prop.name, std::slice::from_ref(href))
                                    })
                                }
                                ("checked-out", VersionResourceKind::Controlled) => {
                                    history.checked_out.as_ref().map(|href| {
                                        create_href_set(pfx, &prop.name, std::slice::from_ref(href))
                                    })
                                }
                                ("version-set", VersionResourceKind::History) => {
                                    if history.versions.is_empty() {
                                        return Err(FsError::GeneralFailure.into());
                                    }
                                    Some(create_href_set(
                                        pfx,
                                        &prop.name,
                                        &history
                                            .versions
                                            .iter()
                                            .map(|version| version.href.clone())
                                            .collect::<Vec<_>>(),
                                    ))
                                }
                                ("root-version", VersionResourceKind::History) => {
                                    let roots = history
                                        .versions
                                        .iter()
                                        .filter(|version| version.predecessors.is_empty())
                                        .collect::<Vec<_>>();
                                    if roots.len() != 1 {
                                        return Err(FsError::GeneralFailure.into());
                                    }
                                    Some(create_href_set(pfx, &prop.name, &[roots[0].href.clone()]))
                                }
                                ("version-name", VersionResourceKind::Version(version)) => {
                                    version.name.map(|value| create_text_property(prop, value))
                                }
                                ("comment", VersionResourceKind::Version(version)) => version
                                    .comment
                                    .map(|value| create_text_property(prop, value)),
                                ("creator-displayname", VersionResourceKind::Version(version)) => {
                                    version
                                        .creator_displayname
                                        .map(|value| create_text_property(prop, value))
                                }
                                ("predecessor-set", VersionResourceKind::Version(version)) => {
                                    Some(create_href_set(pfx, &prop.name, &version.predecessors))
                                }
                                ("successor-set", VersionResourceKind::Version(version)) => {
                                    let hrefs = history
                                        .versions
                                        .iter()
                                        .filter(|successor| {
                                            successor
                                                .predecessors
                                                .iter()
                                                .any(|href| href == &version.href)
                                        })
                                        .map(|successor| successor.href.clone())
                                        .collect::<Vec<_>>();
                                    Some(create_href_set(pfx, &prop.name, &hrefs))
                                }
                                _ => None,
                            };
                        if let Some(element) = element {
                            if !docontent {
                                return self.build_elem(false, pfx, prop, "");
                            }
                            return Ok(StatusElement {
                                status: StatusCode::OK,
                                element,
                            });
                        }
                        return Ok(StatusElement {
                            status: StatusCode::NOT_FOUND,
                            element: prop.clone(),
                        });
                    }
                    "supportedlock" => {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: list_supportedlock(self.ls.as_ref(), pfx),
                        });
                    }
                    "lockdiscovery" => {
                        if !docontent {
                            return self.build_elem(false, pfx, prop, "");
                        }
                        return Ok(StatusElement {
                            status: StatusCode::OK,
                            element: list_lockdiscovery(self.ls.as_ref(), path, pfx).await,
                        });
                    }
                    "quota-available-bytes" => {
                        if let Ok((_, Some(avail))) = self.get_quota(qc, path, meta).await {
                            return self.build_elem(docontent, pfx, prop, avail.to_string());
                        }
                    }
                    "quota-used-bytes" => {
                        if let Ok((used, _)) = self.get_quota(qc, path, meta).await {
                            let used = if self.useragent.contains("WebDAVFS") {
                                // Need this on MacOs, otherwise the value is off
                                // by a factor of 10 or so .. ?!?!!?
                                format!("{used:014}")
                            } else {
                                used.to_string()
                            };
                            return self.build_elem(docontent, pfx, prop, used);
                        }
                    }
                    _ => {}
                }
            }
            Some(NS_APACHE_URI) => {
                pfx = "A";
                if prop.name.as_str() == "executable"
                    && let Ok(x) = meta.executable()
                {
                    let b = if x { "T" } else { "F" };
                    return self.build_elem(docontent, pfx, prop, b);
                }
            }
            #[cfg(feature = "caldav")]
            Some(NS_CALDAV_URI) => {
                pfx = "C";

                // The current user's principal resource advertises the
                // calendar home collection (RFC4791 section 5.2).
                if prop.name.as_str() == "calendar-home-set"
                    && is_principal
                    && self.is_principal_url(path)
                {
                    return Ok(StatusElement {
                        status: StatusCode::OK,
                        element: calendar_home_set(
                            path.prefix(),
                            DEFAULT_CALDAV_DIRECTORY_ENDSLASH,
                            &self.dav_pfx,
                        ),
                    });
                }

                if meta.is_calendar(path) {
                    match prop.name.as_str() {
                        "supported-calendar-component-set" => {
                            let components = vec![
                                CalendarComponentType::VEvent,
                                CalendarComponentType::VTodo,
                                CalendarComponentType::VJournal,
                                CalendarComponentType::VFreeBusy,
                            ];
                            let elem = create_supported_calendar_component_set(&components);
                            return Ok(StatusElement {
                                status: StatusCode::OK,
                                element: elem,
                            });
                        }
                        "supported-calendar-data" => {
                            let elem = create_supported_calendar_data();
                            return Ok(StatusElement {
                                status: StatusCode::OK,
                                element: elem,
                            });
                        }
                        "calendar-description" => {
                            if let Ok(props) =
                                self.fs.get_props(path, docontent, &self.credentials).await
                            {
                                for prop_item in props {
                                    if prop_item.name.contains("calendar-description") {
                                        return Ok(StatusElement {
                                            status: StatusCode::OK,
                                            element: davprop_to_element(prop_item),
                                        });
                                    }
                                }
                            }
                        }
                        "calendar-timezone" => {
                            // Default to UTC if not set
                            let timezone = "BEGIN:VTIMEZONE\r\nTZID:UTC\r\nEND:VTIMEZONE\r\n";
                            return self.build_elem(docontent, pfx, prop, timezone);
                        }
                        "max-resource-size" => {
                            return self.build_elem(docontent, pfx, prop, "1048576");
                            // 1MB
                        }
                        "min-date-time" => {
                            return self.build_elem(docontent, pfx, prop, "19000101T000000Z");
                        }
                        "max-date-time" => {
                            return self.build_elem(docontent, pfx, prop, "20991231T235959Z");
                        }
                        _ => {}
                    }
                }
            }
            #[cfg(feature = "carddav")]
            Some(NS_CARDDAV_URI) => {
                pfx = "CARD";

                // The current user's principal resource advertises the
                // addressbook home collection (RFC6352 section 5.2).
                if prop.name.as_str() == "addressbook-home-set"
                    && is_principal
                    && self.is_principal_url(path)
                {
                    return Ok(StatusElement {
                        status: StatusCode::OK,
                        element: addressbook_home_set(
                            path.prefix(),
                            DEFAULT_CARDDAV_DIRECTORY_ENDSLASH,
                            &self.dav_pfx,
                        ),
                    });
                }

                if meta.is_addressbook(path) {
                    match prop.name.as_str() {
                        "supported-address-data" => {
                            let elem = create_supported_address_data();
                            return Ok(StatusElement {
                                status: StatusCode::OK,
                                element: elem,
                            });
                        }
                        "addressbook-description" => {
                            if let Ok(props) =
                                self.fs.get_props(path, docontent, &self.credentials).await
                            {
                                for prop_item in props {
                                    if prop_item.name.contains("addressbook-description") {
                                        return Ok(StatusElement {
                                            status: StatusCode::OK,
                                            element: davprop_to_element(prop_item),
                                        });
                                    }
                                }
                            }
                        }
                        "max-resource-size" => {
                            let size = DEFAULT_MAX_RESOURCE_SIZE.to_string();
                            return self.build_elem(docontent, pfx, prop, size);
                        }
                        _ => {}
                    }
                }
            }
            Some(NS_MS_URI) => {
                pfx = "Z";
                match prop.name.as_str() {
                    "Win32CreationTime" => {
                        if let Ok(time) = meta.created() {
                            let tm = systemtime_to_httpdate(time);
                            return self.build_elem(docontent, pfx, prop, tm);
                        }
                        // use ctime instead - apache seems to do this.
                        if let Ok(ctime) = meta.status_changed() {
                            let mut time = ctime;
                            if let Ok(mtime) = meta.modified()
                                && mtime < ctime
                            {
                                time = mtime;
                            }
                            let tm = systemtime_to_httpdate(time);
                            return self.build_elem(docontent, pfx, prop, tm);
                        }
                    }
                    "Win32LastAccessTime" => {
                        if let Ok(time) = meta.accessed() {
                            let tm = systemtime_to_httpdate(time);
                            return self.build_elem(docontent, pfx, prop, tm);
                        }
                    }
                    "Win32LastModifiedTime" => {
                        if let Ok(time) = meta.modified() {
                            let tm = systemtime_to_httpdate(time);
                            return self.build_elem(docontent, pfx, prop, tm);
                        }
                    }
                    "Win32FileAttributes" => {
                        let mut attr = 0u32;
                        // Enable when we implement permissions() on DavMetaData.
                        //if meta.permissions().readonly() {
                        //    attr |= 0x0001;
                        //}
                        if path.file_name_bytes().starts_with(b".") {
                            attr |= 0x0002;
                        }
                        if meta.is_dir() {
                            attr |= 0x0010;
                        } else {
                            // this is the 'Archive' bit, which is set by
                            // default on _all_ files on creation and on
                            // modification.
                            attr |= 0x0020;
                        }
                        return self.build_elem(docontent, pfx, prop, format!("{attr:08x}"));
                    }
                    _ => {}
                }
            }
            _ => {
                try_deadprop = true;
            }
        }

        if try_deadprop && self.name == "prop" && self.fs.have_props(path, &self.credentials).await
        {
            // asking for a specific property.
            let dprop = element_to_davprop(prop);
            if let Ok(xml) = self.fs.get_prop(path, dprop, &self.credentials).await
                && let Ok(e) = Element::parse2(&xml)
            {
                return Ok(StatusElement {
                    status: StatusCode::OK,
                    element: e,
                });
            }
        }
        let prop = if !pfx.is_empty() {
            self.build_elem(false, pfx, prop, "")
                .map(|s| s.element)
                .unwrap()
        } else {
            prop.clone()
        };
        Ok(StatusElement {
            status: StatusCode::NOT_FOUND,
            element: prop,
        })
    }

    pub async fn write_props<'a>(
        &'a mut self,
        path: &'a DavPath,
        meta: Box<dyn DavMetaData + 'static>,
        is_principal: bool,
    ) -> Result<(), DavError> {
        // A HashMap<StatusCode, Vec<Element>> for the result.
        let mut props = HashMap::new();

        // Get properties one-by-one
        let do_content = self.name != "propname";
        let mut qc = self.q_cache;
        qc.q_at = None;
        // Properties requested by name that do not exist. RFC 4918, section 9.1, requires
        // them in a 404 propstat; `allprop` and `propname` only list what exists. They are
        // added last, because the code below may still provide some of them.
        let mut not_found = Vec::new();
        for p in &self.props {
            let res = self
                .build_prop(p, path, &*meta, &mut qc, do_content, is_principal)
                .await?;
            if res.status == StatusCode::OK {
                add_sc_elem(&mut props, res.status, res.element);
            } else if self.name == "prop" {
                not_found.push((p, res));
            }
        }
        self.q_cache = qc;

        #[cfg(feature = "caldav")]
        {
            let path_string = path.to_string();
            if path_string == DEFAULT_CALDAV_DIRECTORY
                || path_string == DEFAULT_CALDAV_DIRECTORY_ENDSLASH
            {
                let elem = calendar_home_set(
                    path.prefix(),
                    DEFAULT_CALDAV_DIRECTORY_ENDSLASH,
                    &self.dav_pfx,
                );
                add_sc_elem(&mut props, StatusCode::OK, elem);
                remove_found(&mut not_found, Some(NS_CALDAV_URI), "calendar-home-set");
            }
        }

        #[cfg(feature = "carddav")]
        {
            let path_string = path.to_string();
            if path_string == DEFAULT_CARDDAV_DIRECTORY
                || path_string == DEFAULT_CARDDAV_DIRECTORY_ENDSLASH
            {
                let elem = addressbook_home_set(
                    path.prefix(),
                    DEFAULT_CARDDAV_DIRECTORY_ENDSLASH,
                    &self.dav_pfx,
                );
                add_sc_elem(&mut props, StatusCode::OK, elem);
                remove_found(&mut not_found, Some(NS_CARDDAV_URI), "addressbook-home-set");
            }
        }

        // and list props of the filesystem driver if it supports DAV properties:
        // all of them for allprop (with values) and propname (names only), and for
        // prop only those that were requested and not found above, since a
        // filesystem may provide some properties through get_props only.
        if self.fs.have_props(path, &self.credentials).await
            && let Ok(v) = self.fs.get_props(path, do_content, &self.credentials).await
        {
            for prop in v {
                let requested = remove_found(&mut not_found, prop.namespace.as_deref(), &prop.name);
                if self.name == "prop" && !requested {
                    continue;
                }
                add_sc_elem(&mut props, StatusCode::OK, davprop_to_element(prop));
            }
        }

        for (_, res) in not_found {
            add_sc_elem(&mut props, res.status, res.element);
        }

        self.write_propresponse(path, props)
    }

    pub fn write_propresponse(
        &mut self,
        path: &DavPath,
        props: HashMap<StatusCode, Vec<Element>>,
    ) -> Result<(), DavError> {
        self.start_dav("response")?;
        let p = path.with_prefix().as_url_string();
        dav_elem(&self.dav_pfx, "href")
            .text(p)
            .write_ev(&mut self.emitter)?;

        let mut keys = props.keys().collect::<Vec<_>>();
        keys.sort();
        for status in keys {
            let v = props.get(status).unwrap();
            self.start_dav("propstat")?;
            self.start_dav("prop")?;
            for i in v.iter() {
                i.write_ev(&mut self.emitter)?;
            }
            self.emitter.write(XmlWEvent::end_element())?;
            dav_elem(&self.dav_pfx, "status")
                .text("HTTP/1.1 ".to_string() + &status.to_string())
                .write_ev(&mut self.emitter)?;
            self.emitter.write(XmlWEvent::end_element())?;
        }

        self.emitter.write(XmlWEvent::end_element())?; // response

        Ok(())
    }

    fn write_resource_status_response(
        &mut self,
        path: &DavPath,
        status: StatusCode,
    ) -> Result<(), DavError> {
        self.start_dav("response")?;
        dav_elem(&self.dav_pfx, "href")
            .text(path.with_prefix().as_url_string())
            .write_ev(&mut self.emitter)?;
        dav_elem(&self.dav_pfx, "status")
            .text(format!("HTTP/1.1 {status}"))
            .write_ev(&mut self.emitter)?;
        self.emitter.write(XmlWEvent::end_element())?;
        Ok(())
    }

    pub async fn flush(&mut self) -> DavResult<()> {
        let buffer = self.emitter.inner_mut().take();
        self.tx.as_mut().unwrap().send(buffer).await;
        Ok(())
    }

    pub async fn close(&mut self) -> DavResult<()> {
        let _ = self.emitter.write(XmlWEvent::end_element());
        self.flush().await
    }

    #[cfg(feature = "caldav")]
    pub(crate) fn write_calendar_data_response(
        &mut self,
        href: &DavPath,
        etag: &str,
        calendar_data: &str,
    ) -> DavResult<()> {
        self.start_dav("response")?;

        let p = href.as_url_string();
        dav_elem(&self.dav_pfx, "href")
            .text(p)
            .write_ev(&mut self.emitter)?;

        self.start_dav("propstat")?;
        self.start_dav("prop")?;

        // Write calendar-data element with content
        let mut elem = Element::new2("C:calendar-data").ns("C", NS_CALDAV_URI);
        elem.children.push(XMLNode::Text(calendar_data.to_string()));
        elem.write_ev(&mut self.emitter)?;

        // Write getetag element
        dav_elem(&self.dav_pfx, "getetag")
            .text(etag)
            .write_ev(&mut self.emitter)?;

        self.emitter.write(XmlWEvent::end_element())?; // D:prop

        dav_elem(&self.dav_pfx, "status")
            .text("HTTP/1.1 200 OK".to_string())
            .write_ev(&mut self.emitter)?;

        self.emitter.write(XmlWEvent::end_element())?; // D:propstat
        self.emitter.write(XmlWEvent::end_element())?; // D:response

        Ok(())
    }

    #[cfg(feature = "caldav")]
    pub(crate) fn write_calendar_not_found_response(&mut self, href: &str) -> DavResult<()> {
        self.start_dav("response")?;

        dav_elem(&self.dav_pfx, "href")
            .text(href.to_string())
            .write_ev(&mut self.emitter)?;

        self.start_dav("propstat")?;

        dav_elem(&self.dav_pfx, "status")
            .text("HTTP/1.1 404 Not Found".to_string())
            .write_ev(&mut self.emitter)?;

        self.emitter.write(XmlWEvent::end_element())?; // D:propstat
        self.emitter.write(XmlWEvent::end_element())?; // D:response

        Ok(())
    }

    #[cfg(feature = "carddav")]
    pub(crate) fn write_vcard_data_response(
        &mut self,
        href: &DavPath,
        etag: &str,
        vcard_data: &str,
    ) -> DavResult<()> {
        self.start_dav("response")?;

        let p = href.as_url_string();
        dav_elem(&self.dav_pfx, "href")
            .text(p)
            .write_ev(&mut self.emitter)?;

        self.start_dav("propstat")?;
        self.start_dav("prop")?;

        // Write address-data element with content
        let mut elem = Element::new2("CARD:address-data").ns("CARD", NS_CARDDAV_URI);
        elem.children.push(XMLNode::Text(vcard_data.to_string()));
        elem.write_ev(&mut self.emitter)?;

        // Write getetag element
        dav_elem(&self.dav_pfx, "getetag")
            .text(etag)
            .write_ev(&mut self.emitter)?;

        self.emitter.write(XmlWEvent::end_element())?; // D:prop

        dav_elem(&self.dav_pfx, "status")
            .text("HTTP/1.1 200 OK".to_string())
            .write_ev(&mut self.emitter)?;

        self.emitter.write(XmlWEvent::end_element())?; // D:propstat
        self.emitter.write(XmlWEvent::end_element())?; // D:response

        Ok(())
    }

    #[cfg(feature = "carddav")]
    pub(crate) fn write_vcard_not_found_response(&mut self, href: &str) -> DavResult<()> {
        self.start_dav("response")?;

        dav_elem(&self.dav_pfx, "href")
            .text(href.to_string())
            .write_ev(&mut self.emitter)?;

        self.start_dav("propstat")?;

        dav_elem(&self.dav_pfx, "status")
            .text("HTTP/1.1 404 Not Found".to_string())
            .write_ev(&mut self.emitter)?;

        self.emitter.write(XmlWEvent::end_element())?; // D:propstat
        self.emitter.write(XmlWEvent::end_element())?; // D:response

        Ok(())
    }
}

fn add_sc_elem(hm: &mut HashMap<StatusCode, Vec<Element>>, sc: StatusCode, e: Element) {
    hm.entry(sc).or_default();
    hm.get_mut(&sc).unwrap().push(e)
}

/// Reports the properties that succeeded as `424 Failed Dependency`, for a
/// PROPPATCH in which another instruction failed.
#[cfg(feature = "proppatch")]
fn failed_dependency(ret: Vec<(StatusCode, DavProp)>) -> Vec<(StatusCode, DavProp)> {
    ret.into_iter()
        .map(|(s, p)| {
            if s == StatusCode::OK {
                (StatusCode::FAILED_DEPENDENCY, p)
            } else {
                (s, p)
            }
        })
        .collect()
}

/// Drops the requested property `namespace:name` from `not_found`, it was found after all.
/// Removes the property from `not_found`. Returns whether it was there.
fn remove_found(
    not_found: &mut Vec<(&Element, StatusElement)>,
    namespace: Option<&str>,
    name: &str,
) -> bool {
    let before = not_found.len();
    not_found.retain(|(p, _)| p.namespace.as_deref() != namespace || p.name != name);
    not_found.len() != before
}

/// A `<D:privilege>` element containing the named privileges.
fn dav_privilege(pfx: &str, names: &[&str]) -> Element {
    let mut e = dav_elem(pfx, "privilege");
    for n in names {
        e.children.push(XMLNode::Element(dav_elem(pfx, n)));
    }
    e
}

/// A `<D:description>` element with the language required by RFC3744
/// section 5.3 ("Servers MUST indicate the human language ... using the
/// xml:lang attribute").
fn dav_description(pfx: &str, text: &str) -> Element {
    let mut e = dav_elem(pfx, "description");
    e.attributes
        .insert("xml:lang".to_string(), "en".to_string());
    e.text(text)
}

/// A `<D:supported-privilege>` element containing the named privilege,
/// optionally marked abstract, and its human-readable description.
///
/// Element order follows RFC3744 section 5.3:
/// `(privilege, abstract?, description, supported-privilege*)`.
fn dav_supported_privilege(pfx: &str, name: &str, description: &str, is_abstract: bool) -> Element {
    let mut e = dav_elem(pfx, "supported-privilege");
    e.children
        .push(XMLNode::Element(dav_privilege(pfx, &[name])));
    if is_abstract {
        e.children.push(XMLNode::Element(dav_elem(pfx, "abstract")));
    }
    e.children
        .push(XMLNode::Element(dav_description(pfx, description)));
    e
}

/// DAV:supported-privilege-set (RFC3744 section 5.3).
///
/// This describes which privileges exist on a resource; it does not say
/// anything about the privileges of the current user.
fn create_supported_privilege_set(pfx: &str) -> Element {
    // RFC3744 section 3.12: DAV:write MUST contain DAV:bind, DAV:unbind,
    // DAV:write-properties and DAV:write-content.
    let mut write = dav_supported_privilege(pfx, "write", "Write any object", false);
    for (name, description) in [
        ("bind", "Add a member to a collection"),
        ("unbind", "Remove a member from a collection"),
        ("write-properties", "Write properties"),
        ("write-content", "Write resource content"),
    ] {
        write
            .children
            .push(XMLNode::Element(dav_supported_privilege(
                pfx,
                name,
                description,
                false,
            )));
    }

    write
        .children
        .push(XMLNode::Element(dav_supported_privilege(
            pfx,
            "write-acl",
            "Write the access control list",
            true,
        )));

    let mut read = dav_supported_privilege(pfx, "read", "Read any object", false);
    for (name, description) in [
        ("read-acl", "Read the access control list"),
        (
            "read-current-user-privilege-set",
            "Read the current user's effective privileges",
        ),
    ] {
        read.children.push(XMLNode::Element(dav_supported_privilege(
            pfx,
            name,
            description,
            true,
        )));
    }

    // DAV:all is an aggregate privilege and is abstract.
    let mut all = dav_supported_privilege(pfx, "all", "Any operation", true);
    all.children.push(XMLNode::Element(read));
    all.children.push(XMLNode::Element(write));
    all.children.push(XMLNode::Element(dav_supported_privilege(
        pfx,
        "unlock",
        "Unlock a resource",
        false,
    )));

    let mut e = dav_elem(pfx, "supported-privilege-set");
    e.children.push(XMLNode::Element(all));
    e
}

fn create_supported_report_set(
    pfx: &str,
    supports_acl: bool,
    supports_versioning: bool,
) -> Element {
    let mut namespaces = Namespace::empty();
    namespaces.put(pfx.to_string(), NS_DAV_URI.to_string());
    #[cfg(feature = "caldav")]
    namespaces.put("C".to_string(), NS_CALDAV_URI.to_string());
    #[cfg(feature = "carddav")]
    namespaces.put("CARD".to_string(), NS_CARDDAV_URI.to_string());

    let mut reports = dav_elem(pfx, "supported-report-set");
    reports.namespaces = Some(namespaces);
    let mut report_names = vec![(NS_DAV_URI, pfx, "expand-property")];
    if supports_versioning {
        report_names.push((NS_DAV_URI, pfx, "version-tree"));
    }
    if supports_acl {
        report_names.extend([
            (NS_DAV_URI, pfx, "acl-principal-prop-set"),
            (NS_DAV_URI, pfx, "principal-match"),
            (NS_DAV_URI, pfx, "principal-property-search"),
            (NS_DAV_URI, pfx, "principal-search-property-set"),
        ]);
    }
    #[cfg(feature = "caldav")]
    report_names.extend([
        (NS_CALDAV_URI, "C", "calendar-query"),
        (NS_CALDAV_URI, "C", "calendar-multiget"),
    ]);
    #[cfg(feature = "carddav")]
    report_names.extend([
        (NS_CARDDAV_URI, "CARD", "addressbook-query"),
        (NS_CARDDAV_URI, "CARD", "addressbook-multiget"),
    ]);

    for (namespace, prefix, report_name) in report_names {
        let mut supported_report = dav_elem(pfx, "supported-report");
        let mut report = dav_elem(pfx, "report");
        let mut name = Element::new3(prefix, report_name, Vec::new());
        name.namespace = Some(namespace.to_string());
        report.push_element(name);
        supported_report.push_element(report);
        reports.push_element(supported_report);
    }
    reports
}

fn create_acl_element(pfx: &str, acl: &DavAcl) -> Element {
    let mut acl_element = dav_elem(pfx, "acl");
    for ace in &acl.aces {
        let mut ace_element = dav_elem(pfx, "ace");
        let mut principal = dav_elem(pfx, "principal");
        principal.push_element(create_principal_element(pfx, &ace.principal));
        ace_element.push_element(principal);

        let access_name = match ace.access {
            DavAceAccess::Grant => "grant",
            DavAceAccess::Deny => "deny",
        };
        let mut access = dav_elem(pfx, access_name);
        for privilege in &ace.privileges {
            let mut privilege_element = dav_elem(pfx, "privilege");
            privilege_element.push_element(create_privilege_element(pfx, privilege));
            access.push_element(privilege_element);
        }
        ace_element.push_element(access);

        if let Some(href) = &ace.inherited_from {
            let mut inherited = dav_elem(pfx, "inherited");
            inherited.push_element(dav_elem(pfx, "href").text(href.clone()));
            ace_element.push_element(inherited);
        }
        if ace.protected {
            ace_element.push_element(dav_elem(pfx, "protected"));
        }
        acl_element.push_element(ace_element);
    }
    acl_element
}

fn create_acl_restrictions_element(pfx: &str, restrictions: &DavAclRestrictions) -> Element {
    let mut element = dav_elem(pfx, "acl-restrictions");
    if restrictions.grant_only {
        element.push_element(dav_elem(pfx, "grant-only"));
    }
    if restrictions.no_invert {
        element.push_element(dav_elem(pfx, "no-invert"));
    }
    if restrictions.deny_before_grant {
        element.push_element(dav_elem(pfx, "deny-before-grant"));
    }
    if !restrictions.required_principals.is_empty() {
        let mut required = dav_elem(pfx, "required-principal");
        for principal in &restrictions.required_principals {
            required.push_element(create_principal_element(pfx, principal));
        }
        element.push_element(required);
    }
    element
}

fn create_href_set(pfx: &str, name: &str, hrefs: &[String]) -> Element {
    let mut element = dav_elem(pfx, name);
    for href in hrefs {
        element.push_element(dav_elem(pfx, "href").text(href.clone()));
    }
    element
}

fn create_text_property(prop: &Element, value: String) -> Element {
    let mut element = prop.clone();
    element.children.push(XMLNode::Text(value));
    element
}

fn create_principal_element(pfx: &str, principal: &DavAclPrincipal) -> Element {
    match principal {
        DavAclPrincipal::All => dav_elem(pfx, "all"),
        DavAclPrincipal::SelfPrincipal => dav_elem(pfx, "self"),
        DavAclPrincipal::Authenticated => dav_elem(pfx, "authenticated"),
        DavAclPrincipal::Unauthenticated => dav_elem(pfx, "unauthenticated"),
        DavAclPrincipal::Href(href) => dav_elem(pfx, "href").text(href.clone()),
        DavAclPrincipal::Property { namespace, name } => {
            let mut property = dav_elem(pfx, "property");
            property.push_element(create_qname_element(name, namespace.as_deref(), pfx));
            property
        }
        DavAclPrincipal::Invert(principal) => {
            let mut invert = dav_elem(pfx, "invert");
            let mut nested_principal = dav_elem(pfx, "principal");
            nested_principal.push_element(create_principal_element(pfx, principal));
            invert.push_element(nested_principal);
            invert
        }
    }
}

pub(crate) fn create_privilege_element(pfx: &str, privilege: &DavPrivilege) -> Element {
    match privilege {
        DavPrivilege::All => dav_elem(pfx, "all"),
        DavPrivilege::Read => dav_elem(pfx, "read"),
        DavPrivilege::ReadAcl => dav_elem(pfx, "read-acl"),
        DavPrivilege::ReadCurrentUserPrivilegeSet => {
            dav_elem(pfx, "read-current-user-privilege-set")
        }
        DavPrivilege::Write => dav_elem(pfx, "write"),
        DavPrivilege::WriteAcl => dav_elem(pfx, "write-acl"),
        DavPrivilege::WriteProperties => dav_elem(pfx, "write-properties"),
        DavPrivilege::WriteContent => dav_elem(pfx, "write-content"),
        DavPrivilege::Bind => dav_elem(pfx, "bind"),
        DavPrivilege::Unbind => dav_elem(pfx, "unbind"),
        DavPrivilege::Unlock => dav_elem(pfx, "unlock"),
        DavPrivilege::Extension { namespace, name } => {
            create_qname_element(name, namespace.as_deref(), pfx)
        }
    }
}

fn create_qname_element(name: &str, namespace: Option<&str>, dav_pfx: &str) -> Element {
    match namespace {
        Some("DAV:") => dav_elem(dav_pfx, name),
        Some(namespace) => {
            let mut element = Element::new(name);
            element.prefix = Some("P".to_string());
            element.namespace = Some(namespace.to_string());
            let mut namespaces = Namespace::empty();
            namespaces.put("P".to_string(), namespace.to_string());
            element.namespaces = Some(namespaces);
            element
        }
        None => Element::new(name),
    }
}

fn create_current_user_privilege_set(pfx: &str, privileges: &[DavPrivilege]) -> Element {
    let mut result = dav_elem(pfx, "current-user-privilege-set");
    let mut expanded = Vec::new();
    for privilege in privileges {
        match privilege {
            DavPrivilege::All => {
                for privilege in [
                    DavPrivilege::Read,
                    DavPrivilege::Write,
                    DavPrivilege::Bind,
                    DavPrivilege::Unbind,
                    DavPrivilege::WriteProperties,
                    DavPrivilege::WriteContent,
                    DavPrivilege::Unlock,
                ] {
                    push_unique_privilege(&mut expanded, privilege);
                }
            }
            DavPrivilege::Write => {
                for privilege in [
                    DavPrivilege::Write,
                    DavPrivilege::Bind,
                    DavPrivilege::Unbind,
                    DavPrivilege::WriteProperties,
                    DavPrivilege::WriteContent,
                ] {
                    push_unique_privilege(&mut expanded, privilege);
                }
            }
            DavPrivilege::Read => {
                push_unique_privilege(&mut expanded, DavPrivilege::Read);
            }
            DavPrivilege::ReadAcl
            | DavPrivilege::ReadCurrentUserPrivilegeSet
            | DavPrivilege::WriteAcl => {}
            other => push_unique_privilege(&mut expanded, other.clone()),
        }
    }
    for privilege in &expanded {
        let mut wrapper = dav_elem(pfx, "privilege");
        wrapper.push_element(create_privilege_element(pfx, privilege));
        result.push_element(wrapper);
    }
    result
}

fn push_unique_privilege(privileges: &mut Vec<DavPrivilege>, privilege: DavPrivilege) {
    if !privileges.contains(&privilege) {
        privileges.push(privilege);
    }
}

#[allow(dead_code)]
fn element_to_davprop_full(elem: &Element) -> DavProp {
    let mut emitter = EventWriter::new(Cursor::new(Vec::new()));
    elem.write_ev(&mut emitter).ok();
    let xml = emitter.into_inner().into_inner();
    DavProp {
        name: elem.name.clone(),
        prefix: elem.prefix.clone(),
        namespace: elem.namespace.clone(),
        xml: Some(xml),
    }
}

pub(crate) fn element_to_davprop(elem: &Element) -> DavProp {
    DavProp {
        name: elem.name.clone(),
        prefix: elem.prefix.clone(),
        namespace: elem.namespace.clone(),
        xml: None,
    }
}

fn davprop_to_element(prop: DavProp) -> Element {
    if let Some(xml) = prop.xml {
        match Element::parse2(&xml) {
            Ok(result) => {
                return result;
            }
            Err(error) => {
                log::error!("davprop_to_element(): {}. Please check your GuardedFileSystem.get_props() implementation.
                    'xml' should include complete xml tag. Use DavProp::new() to easy create a DavProp with valid xml syntax.", error);
            }
        }
    }
    let mut elem = Element::new(&prop.name);
    if let Some(ref ns) = prop.namespace {
        let pfx = prop.prefix.as_deref().unwrap_or("");
        elem = elem.ns(pfx, ns.as_str());
    }
    elem.prefix = prop.prefix;
    elem.namespace = prop.namespace;
    elem
}
