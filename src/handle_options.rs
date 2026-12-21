use headers::HeaderMapExt;
use http::{Request, Response};

use crate::body::Body;
use crate::util::{DavMethod, dav_method};
use crate::{DavInner, DavResult};

impl<C: Clone + Send + Sync + 'static> DavInner<C> {
    pub(crate) async fn handle_options(&self, req: &Request<()>) -> DavResult<Response<Body>> {
        let mut res = Response::new(Body::empty());

        let h = res.headers_mut();

        // We could simply not report webdav level 2 support if self.allow doesn't
        // contain LOCK/UNLOCK. However we do advertise support, since there might
        // be LOCK/UNLOCK support in another part of the URL space.
        #[cfg(all(feature = "caldav", feature = "carddav"))]
        let dav = "1,2,3,sabredav-partialupdate,calendar-access,addressbook";
        #[cfg(all(feature = "caldav", not(feature = "carddav")))]
        let dav = "1,2,3,sabredav-partialupdate,calendar-access";
        #[cfg(all(feature = "carddav", not(feature = "caldav")))]
        let dav = "1,2,3,sabredav-partialupdate,addressbook";
        #[cfg(not(any(feature = "caldav", feature = "carddav")))]
        let dav = "1,2,3,sabredav-partialupdate";
        let mut dav = dav.to_string();
        if self.fs.supports_acl() {
            dav.push_str(",access-control");
        }
        if self.fs.supports_versioning() {
            dav.push_str(",version-control,checkout-in-place,version-history");
        }
        h.insert("DAV", dav.parse().unwrap());
        h.insert("MS-Author-Via", "DAV".parse().unwrap());
        h.typed_insert(headers::ContentLength(0));

        // Helper to add method to array if method is in fact
        // allowed. If the current method is not OPTIONS, leave
        // out the current method since we're probably called
        // for DavMethodNotAllowed.
        let method = dav_method(req.method()).unwrap_or(DavMethod::Options);
        let islock = |m| m == DavMethod::Lock || m == DavMethod::Unlock;
        let mm = |v: &mut Vec<String>, m: &str, y: DavMethod| {
            if (y == DavMethod::Options || (y != method || islock(y) != islock(method)))
                && (!islock(y) || self.ls.is_some())
                && self.allow.map(|x| x.contains(y)).unwrap_or(true)
            {
                v.push(m.to_string());
            }
        };

        let path = self.path(req);
        // Consult principal_metadata() too so OPTIONS on a principal
        // resource (RFC3744) reports the mapped-collection method list.
        let meta = self.lookup_metadata(&path).await.map(|(meta, _)| meta);
        let is_unmapped = meta.is_err();
        let is_file = meta.map(|m| m.is_file()).unwrap_or_default();
        let is_star = path.is_star() && method == DavMethod::Options;

        let mut v = Vec::new();
        if is_unmapped && !is_star {
            mm(&mut v, "OPTIONS", DavMethod::Options);
            mm(&mut v, "MKCOL", DavMethod::MkCol);
            mm(&mut v, "PUT", DavMethod::Put);
            mm(&mut v, "LOCK", DavMethod::Lock);
            #[cfg(feature = "caldav")]
            mm(&mut v, "MKCALENDAR", DavMethod::MkCalendar);
            #[cfg(feature = "carddav")]
            mm(&mut v, "MKADDRESSBOOK", DavMethod::MkAddressbook);
        } else {
            if is_file || is_star {
                mm(&mut v, "HEAD", DavMethod::Head);
                mm(&mut v, "GET", DavMethod::Get);
                mm(&mut v, "PATCH", DavMethod::Patch);
                mm(&mut v, "PUT", DavMethod::Put);
            }
            mm(&mut v, "OPTIONS", DavMethod::Options);
            mm(&mut v, "PROPFIND", DavMethod::PropFind);
            mm(&mut v, "COPY", DavMethod::Copy);
            if self.fs.supports_acl() {
                mm(&mut v, "ACL", DavMethod::Acl);
            }
            if self.fs.supports_versioning() {
                mm(&mut v, "VERSION-CONTROL", DavMethod::VersionControl);
                mm(&mut v, "CHECKIN", DavMethod::Checkin);
                mm(&mut v, "CHECKOUT", DavMethod::Checkout);
                mm(&mut v, "UNCHECKOUT", DavMethod::Uncheckout);
            }
            if self.fs.supports_acl() || self.fs.supports_versioning() {
                mm(&mut v, "REPORT", DavMethod::Report);
            }
            #[cfg(any(feature = "caldav", feature = "carddav"))]
            if !self.fs.supports_acl() && !self.fs.supports_versioning() {
                mm(&mut v, "REPORT", DavMethod::Report);
            }
            if path.as_bytes() != b"/" {
                mm(&mut v, "MOVE", DavMethod::Move);
                mm(&mut v, "DELETE", DavMethod::Delete);
            }
            mm(&mut v, "LOCK", DavMethod::Lock);
            mm(&mut v, "UNLOCK", DavMethod::Unlock);
            #[cfg(feature = "caldav")]
            if is_unmapped {
                mm(&mut v, "MKCALENDAR", DavMethod::MkCalendar);
            }
            #[cfg(feature = "carddav")]
            if is_unmapped {
                mm(&mut v, "MKADDRESSBOOK", DavMethod::MkAddressbook);
            }
        }

        let a = v.join(",").parse().unwrap();
        res.headers_mut().insert("allow", a);

        Ok(res)
    }
}
