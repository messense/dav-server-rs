use bytes::Bytes;
use http::{HeaderValue, Request, Response, StatusCode, header};
use xmltree::{Element, Namespace, XMLNode};

use crate::body::Body;
use crate::conditional::if_match_get_tokens;
use crate::errors::DavError;
use crate::fs::{DavPrivilege, DavVersion, DavVersionHistory, FsError};
use crate::util::DavMethod;
use crate::util::{MemBuffer, systemtime_to_httpdate, systemtime_to_rfc3339_without_nanosecond};
use crate::xmltree_ext::{ElementExt, dav_elem};
use crate::{DavInner, DavResult};

const DAV_NAMESPACE: &str = "DAV:";

impl<C: Clone + Send + Sync + 'static> DavInner<C> {
    pub(crate) async fn handle_version_report(
        &self,
        req: &Request<()>,
        xmldata: &[u8],
    ) -> DavResult<Option<Response<Body>>> {
        if !self.fs.supports_versioning() {
            return Ok(None);
        }

        let report = Element::parse2(xmldata)?;
        if report.namespace.as_deref() != Some(DAV_NAMESPACE) {
            return Ok(None);
        }
        if report.name != "version-tree" {
            return Ok(None);
        }

        let report_children = report.child_elems_iter().collect::<Vec<_>>();
        if report_children.len() != 1
            || report_children[0].name != "prop"
            || report_children[0].namespace.as_deref() != Some(DAV_NAMESPACE)
        {
            return Err(DavError::XmlParseError);
        }
        let properties = report_children[0]
            .child_elems_iter()
            .cloned()
            .collect::<Vec<_>>();
        let path = self.path(req);
        let history = self.fs.version_history(&path, &self.credentials).await?;
        let body = version_tree_response(&history, &properties, &self.dav_prefix)?;
        let response = Response::builder()
            .status(StatusCode::MULTI_STATUS)
            .header("content-type", "application/xml; charset=utf-8")
            .body(Body::from(body))
            .map_err(|_| DavError::FsError(FsError::GeneralFailure))?;
        Ok(Some(response))
    }

    pub(crate) async fn handle_versioning(
        &self,
        req: &Request<()>,
        method: DavMethod,
        xmldata: &[u8],
    ) -> DavResult<Response<Body>> {
        if !self.fs.supports_versioning() {
            return Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED));
        }

        let options = validate_body(method, xmldata)?;

        let mut response = Response::new(Body::empty());
        let mut path = self.path(req);
        let metadata = self.fs.metadata(&path, &self.credentials).await?;
        let metadata = self.fixpath(&mut response, &mut path, metadata);
        let tokens = match if_match_get_tokens(
            req,
            Some(metadata.as_ref()),
            self.fs.as_ref(),
            &self.ls,
            &path,
            &self.credentials,
        )
        .await
        {
            Ok(tokens) => tokens,
            Err(status) => return Err(status.into()),
        };
        if let Some(locksystem) = &self.ls
            && locksystem
                .check(&path, self.principal.as_deref(), false, false, &tokens)
                .await
                .is_err()
        {
            return Err(StatusCode::LOCKED.into());
        }
        if !crate::handle_acl::has_privilege(
            self.fs.as_ref(),
            &path,
            &self.credentials,
            &DavPrivilege::WriteProperties,
        )
        .await?
        {
            return crate::handle_acl::need_privileges_response(
                &self.dav_prefix,
                &path,
                &DavPrivilege::WriteProperties,
            );
        }

        match method {
            DavMethod::VersionControl => {
                self.fs.version_control(&path, &self.credentials).await?;
                *response.status_mut() = StatusCode::OK;
            }
            DavMethod::Checkout => {
                self.fs
                    .checkout(&path, options.fork_ok, &self.credentials)
                    .await?;
                *response.status_mut() = StatusCode::OK;
            }
            DavMethod::Checkin => {
                let version = self
                    .fs
                    .checkin(
                        &path,
                        options.keep_checked_out,
                        options.fork_ok,
                        &self.credentials,
                    )
                    .await?;
                let location = HeaderValue::from_str(&version)
                    .map_err(|_| DavError::FsError(FsError::GeneralFailure))?;
                response.headers_mut().insert(header::LOCATION, location);
                *response.status_mut() = StatusCode::CREATED;
            }
            DavMethod::Uncheckout => {
                self.fs.uncheckout(&path, &self.credentials).await?;
                *response.status_mut() = StatusCode::OK;
            }
            _ => return Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED)),
        }

        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        Ok(response)
    }
}

fn version_tree_response(
    history: &DavVersionHistory,
    properties: &[Element],
    pfx: &str,
) -> DavResult<Bytes> {
    let mut root = dav_elem(pfx, "multistatus");
    let mut namespaces = Namespace::empty();
    namespaces.put(pfx.to_string(), DAV_NAMESPACE.to_string());
    root.namespaces = Some(namespaces);

    for version in &history.versions {
        let mut response = dav_elem(pfx, "response");
        response.push_element(dav_elem(pfx, "href").text(version.href.clone()));
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for requested in properties {
            match version_property(history, version, requested, pfx) {
                Some(property) => found.push(property),
                None => missing.push(unavailable_property(requested)),
            }
        }
        append_propstat(&mut response, pfx, found, StatusCode::OK);
        append_propstat(&mut response, pfx, missing, StatusCode::NOT_FOUND);
        root.push_element(response);
    }

    let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
    root.write_ev(&mut emitter)?;
    Ok(emitter.into_inner().take())
}

fn version_property(
    history: &DavVersionHistory,
    version: &DavVersion,
    requested: &Element,
    pfx: &str,
) -> Option<Element> {
    if requested.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return None;
    }
    let mut element = dav_elem(pfx, &requested.name);
    match requested.name.as_str() {
        "version-name" => {
            element.children.push(XMLNode::Text(version.name.clone()?));
        }
        "comment" => {
            element
                .children
                .push(XMLNode::Text(version.comment.clone()?));
        }
        "creator-displayname" => {
            element
                .children
                .push(XMLNode::Text(version.creator_displayname.clone()?));
        }
        "creationdate" => {
            element
                .children
                .push(XMLNode::Text(systemtime_to_rfc3339_without_nanosecond(
                    version.modified?,
                )));
        }
        "getlastmodified" => {
            element
                .children
                .push(XMLNode::Text(systemtime_to_httpdate(version.modified?)));
        }
        "version-history" => {
            element.push_element(dav_elem(pfx, "href").text(history.href.clone()));
        }
        "resourcetype" => element.push_element(dav_elem(pfx, "version")),
        "predecessor-set" => {
            for href in &version.predecessors {
                element.push_element(dav_elem(pfx, "href").text(href.clone()));
            }
        }
        "successor-set" => {
            for successor in &history.versions {
                if successor
                    .predecessors
                    .iter()
                    .any(|href| href == &version.href)
                {
                    element.push_element(dav_elem(pfx, "href").text(successor.href.clone()));
                }
            }
        }
        _ => return None,
    }
    Some(element)
}

fn unavailable_property(requested: &Element) -> Element {
    let mut element = requested.clone();
    if let Some(namespace) = &element.namespace {
        let mut namespaces = element.namespaces.take().unwrap_or_else(Namespace::empty);
        namespaces.put(
            element.prefix.clone().unwrap_or_default(),
            namespace.clone(),
        );
        element.namespaces = Some(namespaces);
    }
    element
}

fn append_propstat(
    response: &mut Element,
    pfx: &str,
    properties: Vec<Element>,
    status: StatusCode,
) {
    if properties.is_empty() {
        return;
    }
    let mut propstat = dav_elem(pfx, "propstat");
    let mut prop = dav_elem(pfx, "prop");
    for property in properties {
        prop.push_element(property);
    }
    propstat.push_element(prop);
    propstat.push_element(dav_elem(pfx, "status").text(format!("HTTP/1.1 {status}")));
    response.push_element(propstat);
}

#[derive(Default)]
struct VersioningRequestOptions {
    keep_checked_out: bool,
    fork_ok: bool,
}

fn validate_body(method: DavMethod, xmldata: &[u8]) -> DavResult<VersioningRequestOptions> {
    if xmldata.is_empty() {
        return Ok(VersioningRequestOptions::default());
    }

    let expected = match method {
        DavMethod::VersionControl => "version-control",
        DavMethod::Checkin => "checkin",
        DavMethod::Checkout => "checkout",
        DavMethod::Uncheckout => "uncheckout",
        _ => return Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED)),
    };
    let root = Element::parse2(xmldata)?;
    if root.name != expected || root.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Err(DavError::XmlParseError);
    }
    if matches!(method, DavMethod::VersionControl | DavMethod::Uncheckout) {
        return Ok(VersioningRequestOptions::default());
    }
    let children = root.child_elems_iter().collect::<Vec<_>>();
    let mut options = VersioningRequestOptions::default();
    for child in children {
        if child.namespace.as_deref() != Some(DAV_NAMESPACE) {
            continue;
        }
        let option = match (method, child.name.as_str()) {
            (DavMethod::Checkin, "keep-checked-out") => &mut options.keep_checked_out,
            (DavMethod::Checkin | DavMethod::Checkout, "fork-ok") => &mut options.fork_ok,
            _ => return Err(DavError::XmlParseError),
        };
        if *option || child.child_elems_iter().next().is_some() {
            return Err(DavError::XmlParseError);
        }
        *option = true;
    }
    Ok(options)
}
