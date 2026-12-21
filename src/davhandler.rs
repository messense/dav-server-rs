//
// This module contains the main entry point of the library,
// DavHandler.
//
use std::error::Error as StdError;
use std::io;
use std::pin::pin;
use std::sync::Arc;

use bytes::{self, buf::Buf};
use derive_where::derive_where;
use futures_util::stream::Stream;
use headers::HeaderMapExt;
use http::{Request, Response, StatusCode};
use http_body::Body as HttpBody;
use http_body_util::BodyExt;

use crate::body::{Body, StreamBody};
use crate::davheaders::{self, Depth};
use crate::davpath::DavPath;
use crate::util::{DavMethod, DavMethodSet, dav_method};

use crate::DavResult;
use crate::errors::DavError;
use crate::fs::*;
use crate::ls::*;
use crate::voidfs::{VoidFs, is_voidfs};

#[derive(Clone, Copy, PartialEq)]
pub enum DavOptionHide {
    Never,
    InAutoIndexListings,
    InListings,
    ForDirectPaths,
    Always,
}

/// WebDAV request handler.
///
/// The [`new`](Self::new) and [`builder`](Self::builder) methods are used to instantiate a handler.
///
/// The [`handle`](Self::handle) and [`handle_with`](Self::handle_with) methods do the actual work.
///
/// Type parameter `C` represents credentials for file systems with access control.
#[derive(Clone)]
#[derive_where(Default)]
pub struct DavHandler<C = ()> {
    pub(crate) config: Arc<DavConfig<C>>,
}

/// Configuration of the handler.
#[derive(Clone)]
#[derive_where(Default)]
pub struct DavConfig<C = ()> {
    // Prefix to be stripped off when handling request.
    pub(crate) prefix: Option<String>,
    // Filesystem backend.
    pub(crate) fs: Option<Box<dyn GuardedFileSystem<C>>>,
    // Locksystem backend.
    pub(crate) ls: Option<Box<dyn DavLockSystem>>,
    // Set of allowed methods (None means "all methods")
    pub(crate) allow: Option<DavMethodSet>,
    // Principal is webdav speak for "user", used to give locks an owner (if a locksystem is
    // active).
    pub(crate) principal: Option<String>,
    // Hide symbolic links? `None` maps to `true`.
    pub(crate) hide_symlinks: Option<bool>,
    // Allow infinity depth header? Default: `false`.
    pub(crate) allow_infinity_depth: Option<bool>,
    // Hide files/directories beginning with "."? Default: `HideDotPrefix::InAutoIndexListings`.
    pub(crate) hide_dot_prefix: Option<DavOptionHide>,
    // Does GET on a directory return indexes.
    pub(crate) autoindex: Option<bool>,
    // index.html
    pub(crate) indexfile: Option<String>,
    // read buffer size in bytes
    pub(crate) read_buf_size: Option<usize>,
    // Does GET on a file return 302 redirect.
    pub(crate) redirect: Option<bool>,
    // Does GET on a collection return an empty 200. Default: `false`.
    pub(crate) collection_get_empty: Option<bool>,
    // Namespace prefix for DAV: in XML responses. Default: `D`.
    pub(crate) dav_prefix: Option<String>,
}

/// Prefixes that dav-server declares for other namespaces in its responses.
const RESERVED_PREFIXES: [&str; 6] = ["A", "Z", "C", "CARD", "oc", "nc"];

/// Checks that `prefix` can be used for the DAV: namespace: an XML namespace prefix
/// (ASCII only) that is not reserved by XML and not used by dav-server for another
/// namespace.
fn check_dav_prefix(prefix: &str) -> Result<(), String> {
    let mut chars = prefix.chars();
    let valid = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid {
        return Err(format!("{prefix:?} is not a valid XML namespace prefix"));
    }
    if prefix.to_ascii_lowercase().starts_with("xml") {
        return Err(format!("{prefix:?} is reserved by XML"));
    }
    if RESERVED_PREFIXES.contains(&prefix) {
        return Err(format!(
            "{prefix:?} is used by dav-server for another namespace"
        ));
    }
    Ok(())
}

impl<C> DavConfig<C> {
    /// Create a new configuration builder.
    pub fn new() -> Self {
        Self::default()
    }

    /// Use the configuration that was built to generate a [`DavHandler`].
    pub fn build_handler(self) -> DavHandler<C> {
        DavHandler {
            config: Arc::new(self),
        }
    }

    /// Prefix to be stripped off before translating the rest of
    /// the request path to a filesystem path.
    pub fn strip_prefix(self, prefix: impl Into<String>) -> Self {
        let mut this = self;
        this.prefix = Some(prefix.into());
        this
    }

    /// Set the filesystem to use.
    pub fn filesystem(self, fs: Box<dyn GuardedFileSystem<C>>) -> Self {
        let mut this = self;
        this.fs = Some(fs);
        this
    }

    /// Set the locksystem to use.
    pub fn locksystem(self, ls: Box<dyn DavLockSystem>) -> Self {
        let mut this = self;
        this.ls = Some(ls);
        this
    }

    /// Which methods to allow (default is all methods).
    pub fn methods(self, allow: DavMethodSet) -> Self {
        let mut this = self;
        this.allow = Some(allow);
        this
    }

    /// Set the URL of the current user's "webdav principal" (RFC5397).
    ///
    /// This is the value returned in the `DAV:current-user-principal` property,
    /// and it will be the owner of any created locks. It is also used to
    /// recognize the current user's own principal resource when the filesystem
    /// backend implements [`principal_metadata()`][GuardedFileSystem::principal_metadata].
    pub fn principal(self, principal: impl Into<String>) -> Self {
        let mut this = self;
        this.principal = Some(principal.into());
        this
    }

    /// Hide symbolic links (default is true)
    pub fn hide_symlinks(self, hide: bool) -> Self {
        let mut this = self;
        this.hide_symlinks = Some(hide);
        this
    }

    /// sets allow_infinity_depth (default is false)
    ///
    /// When false, PROPFIND with `Depth: infinity` is refused with 403 and
    /// `propfind-finite-depth`, and a PROPFIND without a Depth header is
    /// handled as `Depth: 1`. When true, both are handled as `Depth: infinity`.
    pub fn allow_infinity_depth(self, allow: bool) -> Self {
        let mut this = self;
        this.allow_infinity_depth = Some(allow);
        this
    }

    /// sets hide_dot_prefix (default is false)
    pub fn hide_dot_prefix(self, hide: DavOptionHide) -> Self {
        let mut this = self;
        this.hide_dot_prefix = Some(hide);
        this
    }

    /// Does a GET on a directory produce a directory index.
    pub fn autoindex(self, autoindex: bool) -> Self {
        let mut this = self;
        this.autoindex = Some(autoindex);
        this
    }

    /// Indexfile to show (index.html, usually).
    pub fn indexfile(self, indexfile: impl Into<String>) -> Self {
        let mut this = self;
        this.indexfile = Some(indexfile.into());
        this
    }

    /// Read buffer size in bytes
    pub fn read_buf_size(self, size: usize) -> Self {
        let mut this = self;
        this.read_buf_size = Some(size);
        this
    }

    pub fn redirect(self, redirect: bool) -> Self {
        let mut this = self;
        this.redirect = Some(redirect);
        this
    }

    /// Answer GET and HEAD on a collection with an empty `200 OK` (default is false).
    ///
    /// This is what Nextcloud does for every folder, and some clients send such a GET
    /// to test the connection. When set, it takes the place of the redirect to the path
    /// with a trailing slash, the index file and the autoindex page. When not set, those
    /// apply as before, or `405 Method Not Allowed` when none of them does.
    pub fn collection_get_empty(self, empty: bool) -> Self {
        let mut this = self;
        this.collection_get_empty = Some(empty);
        this
    }

    /// Namespace prefix for the `DAV:` namespace in XML responses (default is `D`).
    ///
    /// The prefix does not change the meaning of a response, but some clients look up
    /// elements by their literal names. The Nextcloud iOS app, for example, only finds
    /// `d:multistatus`, `d:response` and so on, as Nextcloud writes them, so a server for
    /// those clients needs `dav_prefix("d")`.
    ///
    /// # Panics
    ///
    /// Panics if `prefix` is not a valid XML namespace prefix (ASCII only), starts with
    /// `xml`, or is one of the prefixes dav-server uses for other namespaces: `A`, `Z`,
    /// `C`, `CARD`, `oc` and `nc`.
    pub fn dav_prefix(self, prefix: impl Into<String>) -> Self {
        let prefix = prefix.into();
        if let Err(e) = check_dav_prefix(&prefix) {
            panic!("DavConfig::dav_prefix: {e}");
        }
        let mut this = self;
        this.dav_prefix = Some(prefix);
        this
    }

    fn merge(&self, new: Self) -> Self {
        Self {
            prefix: new.prefix.or_else(|| self.prefix.clone()),
            fs: new.fs.or_else(|| self.fs.clone()),
            ls: new.ls.or_else(|| self.ls.clone()),
            allow: new.allow.or(self.allow),
            principal: new.principal.or_else(|| self.principal.clone()),
            hide_symlinks: new.hide_symlinks.or(self.hide_symlinks),
            allow_infinity_depth: new.allow_infinity_depth.or(self.allow_infinity_depth),
            hide_dot_prefix: new.hide_dot_prefix.or(self.hide_dot_prefix),
            autoindex: new.autoindex.or(self.autoindex),
            indexfile: new.indexfile.or_else(|| self.indexfile.clone()),
            read_buf_size: new.read_buf_size.or(self.read_buf_size),
            redirect: new.redirect.or(self.redirect),
            collection_get_empty: new.collection_get_empty.or(self.collection_get_empty),
            dav_prefix: new.dav_prefix.or_else(|| self.dav_prefix.clone()),
        }
    }
}

// The actual inner struct.
//
// At the start of the request, DavConfig is used to generate
// a DavInner struct. DavInner::handle then handles the request.
#[derive(Clone)]
pub(crate) struct DavInner<C> {
    pub prefix: String,
    pub fs: Box<dyn GuardedFileSystem<C>>,
    pub ls: Option<Box<dyn DavLockSystem>>,
    pub allow: Option<DavMethodSet>,
    pub principal: Option<String>,
    pub hide_symlinks: bool,
    pub allow_infinity_depth: bool,
    pub default_depth: Depth,
    pub hide_dot_prefix: DavOptionHide,
    pub autoindex: Option<bool>,
    pub indexfile: Option<String>,
    pub read_buf_size: Option<usize>,
    pub redirect: Option<bool>,
    pub collection_get_empty: bool,
    pub dav_prefix: String,
    pub credentials: C,
}

impl<C: Clone + Send + Sync + 'static> DavHandler<C> {
    /// Create a new `DavHandler`.
    ///
    /// This returns a DavHandler with an empty configuration. That's only
    /// useful if you use the `handle_with` method instead of `handle`.
    /// Normally you should create a new `DavHandler` using `DavHandler::build`
    /// and configure at least the filesystem, and probably the strip_prefix.
    pub fn new() -> Self {
        Self {
            config: Default::default(),
        }
    }

    /// Return a configuration builder.
    pub fn builder() -> DavConfig<C> {
        DavConfig::new()
    }

    /// Process a WebDAV request to a file system with access control.
    pub async fn handle_guarded<ReqBody, ReqData, ReqError>(
        &self,
        req: Request<ReqBody>,
        principal: String,
        credentials: C,
    ) -> Response<Body>
    where
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
        ReqBody: HttpBody<Data = ReqData, Error = ReqError>,
    {
        let mut inner = DavInner::new(self.config.as_ref().clone(), credentials);
        inner.principal = Some(principal);
        inner.handle(req).await
    }
}

impl DavHandler {
    /// Process a WebDAV request to a file system without access control.
    pub async fn handle<ReqBody, ReqData, ReqError>(&self, req: Request<ReqBody>) -> Response<Body>
    where
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
        ReqBody: HttpBody<Data = ReqData, Error = ReqError>,
    {
        let inner = DavInner::new(self.config.as_ref().clone(), ());
        inner.handle(req).await
    }

    /// Handle a webdav request, overriding parts of the config.
    ///
    /// For example, the `principal` can be set for this request.
    ///
    /// Or, the default config has no locksystem, and you pass in
    /// a fake locksystem (`FakeLs`) because this is a request from a
    /// windows or macos client that needs to see locking support.
    pub async fn handle_with<ReqBody, ReqData, ReqError>(
        &self,
        config: DavConfig,
        req: Request<ReqBody>,
    ) -> Response<Body>
    where
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
        ReqBody: HttpBody<Data = ReqData, Error = ReqError>,
    {
        let inner = DavInner::new(self.config.merge(config), ());
        inner.handle(req).await
    }

    /// Handles a request with a `Stream` body instead of a `HttpBody`.
    /// Used with webserver frameworks that have not
    /// opted to use the `http_body` crate just yet.
    #[doc(hidden)]
    pub async fn handle_stream<ReqBody, ReqData, ReqError>(
        &self,
        req: Request<ReqBody>,
    ) -> Response<Body>
    where
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
        ReqBody: Stream<Item = Result<ReqData, ReqError>>,
    {
        let req = {
            let (parts, body) = req.into_parts();
            Request::from_parts(parts, StreamBody::new(body))
        };
        let inner = DavInner::new(self.config.as_ref().clone(), ());
        inner.handle(req).await
    }

    /// Handles a request with a `Stream` body instead of a `HttpBody`.
    #[doc(hidden)]
    pub async fn handle_stream_with<ReqBody, ReqData, ReqError>(
        &self,
        config: DavConfig,
        req: Request<ReqBody>,
    ) -> Response<Body>
    where
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
        ReqBody: Stream<Item = Result<ReqData, ReqError>>,
    {
        let req = {
            let (parts, body) = req.into_parts();
            Request::from_parts(parts, StreamBody::new(body))
        };
        let inner = DavInner::new(self.config.merge(config), ());
        inner.handle(req).await
    }
}

impl<C> DavInner<C>
where
    C: Clone + Send + Sync + 'static,
{
    pub fn new(cfg: DavConfig<C>, credentials: C) -> Self {
        let DavConfig {
            prefix,
            fs,
            ls,
            allow,
            principal,
            hide_symlinks,
            allow_infinity_depth,
            hide_dot_prefix,
            autoindex,
            indexfile,
            read_buf_size,
            redirect,
            collection_get_empty,
            dav_prefix,
        } = cfg;
        let allow_infinity_depth = allow_infinity_depth.unwrap_or(false);
        Self {
            prefix: prefix.unwrap_or_default(),
            fs: fs.unwrap_or_else(|| VoidFs::<C>::new()),
            ls,
            allow,
            principal,
            hide_symlinks: hide_symlinks.unwrap_or(false),
            allow_infinity_depth,
            // A request without a Depth header is treated as "Depth: infinity"
            // (RFC 4918, section 9.1) when that is allowed, and as "Depth: 1"
            // otherwise, as SabreDAV does.
            default_depth: if allow_infinity_depth {
                Depth::Infinity
            } else {
                Depth::One
            },
            hide_dot_prefix: hide_dot_prefix.unwrap_or(DavOptionHide::InAutoIndexListings),
            autoindex,
            indexfile,
            read_buf_size,
            redirect,
            collection_get_empty: collection_get_empty.unwrap_or(false),
            dav_prefix: dav_prefix.unwrap_or_else(|| "D".to_string()),
            credentials,
        }
    }

    // helper.
    pub(crate) async fn has_parent<'a>(&'a self, path: &'a DavPath) -> bool {
        let p = path.parent();
        self.fs
            .metadata(&p, &self.credentials)
            .await
            .map(|m| m.is_dir())
            .unwrap_or(false)
    }

    // helper. Like `fs.metadata()`, but consults the backend's optional
    // `principal_metadata()` first so that WebDAV principal resources
    // (RFC3744) are recognized. The bool is true when the backend flagged
    // the path as a principal resource.
    pub(crate) async fn lookup_metadata(
        &self,
        path: &DavPath,
    ) -> FsResult<(Box<dyn DavMetaData>, bool)> {
        if let Some(meta) = self.fs.principal_metadata(path, &self.credentials).await? {
            return Ok((meta, true));
        }
        self.fs
            .metadata(path, &self.credentials)
            .await
            .map(|meta| (meta, false))
    }

    // helper.
    pub(crate) fn path(&self, req: &Request<()>) -> DavPath {
        // This never fails (has been checked before)
        DavPath::from_uri_and_prefix(req.uri(), &self.prefix).unwrap()
    }

    // See if this is a directory and if so, if we have
    // to fixup the path by adding a slash at the end.
    pub(crate) fn fixpath(
        &self,
        res: &mut Response<Body>,
        path: &mut DavPath,
        meta: Box<dyn DavMetaData>,
    ) -> Box<dyn DavMetaData> {
        if meta.is_dir() && !path.is_collection() {
            path.add_slash();
            let newloc = path.with_prefix().as_url_string();
            res.headers_mut()
                .typed_insert(davheaders::ContentLocation(newloc));
        }
        meta
    }

    // drain request body and return length.
    pub(crate) async fn read_request<ReqBody, ReqData, ReqError>(
        &self,
        body: ReqBody,
        max_size: usize,
    ) -> DavResult<Vec<u8>>
    where
        ReqBody: HttpBody<Data = ReqData, Error = ReqError>,
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
    {
        let mut data = Vec::new();
        let mut body = pin!(body);

        while let Some(res) = body.frame().await {
            let mut data_frame = res.map_err(|_| {
                DavError::IoError(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "UnexpectedEof",
                ))
            })?;

            let Some(buf) = data_frame.data_mut() else {
                continue;
            };

            while buf.has_remaining() {
                if data.len() + buf.remaining() > max_size {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE.into());
                }
                let b = buf.chunk();
                let l = b.len();
                data.extend_from_slice(b);
                buf.advance(l);
            }
        }
        Ok(data)
    }

    // internal dispatcher.
    async fn handle<ReqBody, ReqData, ReqError>(self, req: Request<ReqBody>) -> Response<Body>
    where
        ReqBody: HttpBody<Data = ReqData, Error = ReqError>,
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
    {
        let is_ms = req
            .headers()
            .get("user-agent")
            .and_then(|s| s.to_str().ok())
            .map(|s| s.contains("Microsoft"))
            .unwrap_or(false);

        // Turn any DavError results into a HTTP error response.
        match self.handle2(req).await {
            Ok(resp) => {
                debug!("== END REQUEST result OK");
                resp
            }
            Err(err) => {
                debug!("== END REQUEST result {err:?}");
                let mut resp = Response::builder();
                if is_ms && err.statuscode() == StatusCode::NOT_FOUND {
                    // This is an attempt to convince Windows to not
                    // cache a 404 NOT_FOUND for 30-60 seconds.
                    //
                    // That is a problem since windows caches the NOT_FOUND in a
                    // case-insensitive way. So if "www" does not exist, but "WWW" does,
                    // and you do a "dir www" and then a "dir WWW" the second one
                    // will fail.
                    //
                    // Ofcourse the below is not sufficient. Fixes welcome.
                    resp = resp
                        .header("Cache-Control", "no-store, no-cache, must-revalidate")
                        .header("Progma", "no-cache")
                        .header("Expires", "0")
                        .header("Vary", "*");
                }
                resp = resp.header("Content-Length", "0").status(err.statuscode());
                if err.must_close() {
                    resp = resp.header("connection", "close");
                }
                resp.body(Body::empty()).unwrap()
            }
        }
    }

    // internal dispatcher part 2.
    async fn handle2<ReqBody, ReqData, ReqError>(
        mut self,
        req: Request<ReqBody>,
    ) -> DavResult<Response<Body>>
    where
        ReqBody: HttpBody<Data = ReqData, Error = ReqError>,
        ReqData: Buf + Send + 'static,
        ReqError: StdError + Send + Sync + 'static,
    {
        let (req, body) = {
            let (parts, body) = req.into_parts();
            (Request::from_parts(parts, ()), body)
        };

        // debug when running the webdav litmus tests.
        if log_enabled!(log::Level::Debug)
            && let Some(t) = req.headers().typed_get::<davheaders::XLitmus>()
        {
            debug!("X-Litmus: {t:?}");
        }

        // translate HTTP method to Webdav method.
        let method = match dav_method(req.method()) {
            Ok(m) => m,
            Err(e) => {
                debug!("refusing method {} request {}", req.method(), req.uri());
                return Err(e);
            }
        };

        // See if method makes sense if we don't have a filesystem.
        if is_voidfs::<C>(&self.fs) {
            match method {
                DavMethod::Options => {
                    if self
                        .allow
                        .as_ref()
                        .map(|a| a.contains(DavMethod::Options))
                        .unwrap_or(true)
                    {
                        let mut a = DavMethodSet::none();
                        a.add(DavMethod::Options);
                        self.allow = Some(a);
                    }
                }
                _ => {
                    debug!("no filesystem: method not allowed on request {}", req.uri());
                    return Err(DavError::StatusClose(StatusCode::METHOD_NOT_ALLOWED));
                }
            }
        }

        // see if method is allowed.
        if let Some(ref a) = self.allow
            && !a.contains(method)
        {
            debug!(
                "method {} not allowed on request {}",
                req.method(),
                req.uri()
            );
            return Err(DavError::StatusClose(StatusCode::METHOD_NOT_ALLOWED));
        }

        // make sure the request path is valid.
        let path = DavPath::from_uri_and_prefix(req.uri(), &self.prefix)?;
        if self.fs.supports_acl()
            && matches!(method, DavMethod::Put | DavMethod::Patch | DavMethod::Lock)
        {
            let (privilege_path, privilege) = if method != DavMethod::Patch {
                match self.fs.metadata(&path, &self.credentials).await {
                    Ok(_) => (path.clone(), DavPrivilege::WriteContent),
                    Err(FsError::NotFound) => (path.parent(), DavPrivilege::Bind),
                    Err(error) => return Err(error.into()),
                }
            } else {
                (path.clone(), DavPrivilege::WriteContent)
            };
            if !crate::handle_acl::has_privilege(
                self.fs.as_ref(),
                &privilege_path,
                &self.credentials,
                &privilege,
            )
            .await?
            {
                return Ok(crate::handle_acl::need_privileges_response(
                    &self.dav_prefix,
                    &privilege_path,
                    &privilege,
                )?);
            }
        }
        let required_privilege = match method {
            DavMethod::Get
            | DavMethod::Head
            | DavMethod::PropFind
            | DavMethod::Report
            | DavMethod::Copy
            | DavMethod::Options => Some(DavPrivilege::Read),
            DavMethod::PropPatch => Some(DavPrivilege::WriteProperties),
            DavMethod::Delete => Some(DavPrivilege::Unbind),
            DavMethod::MkCol | DavMethod::MkCalendar | DavMethod::MkAddressbook => {
                Some(DavPrivilege::Bind)
            }
            _ => None,
        };
        if let Some(privilege) = required_privilege {
            let privilege_path = match method {
                DavMethod::Delete
                | DavMethod::MkCol
                | DavMethod::MkCalendar
                | DavMethod::MkAddressbook => path.parent(),
                _ => path.clone(),
            };
            if !crate::handle_acl::has_privilege(
                self.fs.as_ref(),
                &privilege_path,
                &self.credentials,
                &privilege,
            )
            .await?
            {
                return Ok(crate::handle_acl::need_privileges_response(
                    &self.dav_prefix,
                    &privilege_path,
                    &privilege,
                )?);
            }
        }

        // PUT is the only handler that reads the body itself. All the
        // other handlers either expected no body, or a pre-read Vec<u8>.
        let (body_strm, body_data) = match method {
            DavMethod::Put | DavMethod::Patch => (Some(body), Vec::new()),
            _ => (None, self.read_request(body, 65536).await?),
        };

        // Not all methods accept a body.
        match method {
            DavMethod::Put
            | DavMethod::Patch
            | DavMethod::PropFind
            | DavMethod::PropPatch
            | DavMethod::Lock
            | DavMethod::Acl
            | DavMethod::VersionControl
            | DavMethod::Checkin
            | DavMethod::Checkout
            | DavMethod::Uncheckout
            | DavMethod::Report
            | DavMethod::MkCalendar
            | DavMethod::MkAddressbook => {}
            _ => {
                if !body_data.is_empty() {
                    return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE.into());
                }
            }
        }

        debug!("== START REQUEST {method:?} {path}");

        match method {
            DavMethod::Options => self.handle_options(&req).await,
            DavMethod::PropFind => self.handle_propfind(&req, &body_data).await,
            #[cfg(feature = "proppatch")]
            DavMethod::PropPatch => self.handle_proppatch(&req, &body_data).await,
            #[cfg(not(feature = "proppatch"))]
            DavMethod::PropPatch => Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED)),
            DavMethod::MkCol => self.handle_mkcol(&req).await,
            DavMethod::Delete => self.handle_delete(&req).await,
            DavMethod::Acl => self.handle_acl(&req, &body_data).await,
            DavMethod::VersionControl
            | DavMethod::Checkin
            | DavMethod::Checkout
            | DavMethod::Uncheckout => self.handle_versioning(&req, method, &body_data).await,
            DavMethod::Lock => self.handle_lock(&req, &body_data).await,
            DavMethod::Unlock => self.handle_unlock(&req).await,
            DavMethod::Head | DavMethod::Get => self.handle_get(&req).await,
            DavMethod::Copy | DavMethod::Move => self.handle_copymove(&req, method).await,
            DavMethod::Put | DavMethod::Patch => self.handle_put(&req, body_strm.unwrap()).await,
            #[cfg(any(feature = "caldav", feature = "carddav"))]
            DavMethod::Report => {
                if let Some(response) =
                    crate::handle_expand_property::handle_expand_property_report(
                        &self, &req, &body_data,
                    )
                    .await?
                {
                    Ok(response)
                } else if let Some(response) = self.handle_version_report(&req, &body_data).await? {
                    Ok(response)
                } else if let Some(response) = crate::handle_acl::handle_acl_report(
                    &self,
                    &req,
                    &body_data,
                    &self.dav_prefix,
                    self.fs.supports_acl(),
                )
                .await?
                {
                    Ok(response)
                } else {
                    self.handle_report(&req, &body_data).await
                }
            }
            #[cfg(feature = "caldav")]
            DavMethod::MkCalendar => self.handle_mkcalendar(&req, &body_data).await,
            #[cfg(feature = "carddav")]
            DavMethod::MkAddressbook => self.handle_mkaddressbook(&req, &body_data).await,
            #[cfg(not(any(feature = "caldav", feature = "carddav")))]
            DavMethod::Report => {
                if let Some(response) =
                    crate::handle_expand_property::handle_expand_property_report(
                        &self, &req, &body_data,
                    )
                    .await?
                {
                    Ok(response)
                } else if let Some(response) = self.handle_version_report(&req, &body_data).await? {
                    Ok(response)
                } else if let Some(response) = crate::handle_acl::handle_acl_report(
                    &self,
                    &req,
                    &body_data,
                    &self.dav_prefix,
                    self.fs.supports_acl(),
                )
                .await?
                {
                    Ok(response)
                } else {
                    Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED))
                }
            }
            #[cfg(not(feature = "caldav"))]
            DavMethod::MkCalendar => Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED)),
            #[cfg(not(feature = "carddav"))]
            DavMethod::MkAddressbook => Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check_dav_prefix;

    #[test]
    fn dav_prefix_check() {
        for ok in ["d", "D", "dav", "_x", "a1.b-c"] {
            assert!(check_dav_prefix(ok).is_ok(), "{ok:?}");
        }
        for bad in [
            "", "1d", "-d", ".d", "a:b", "d d", "d\u{e9}", "xml", "XMLfoo", "A", "Z", "C", "CARD",
            "oc", "nc",
        ] {
            assert!(check_dav_prefix(bad).is_err(), "{bad:?}");
        }
    }
}
