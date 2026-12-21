use http::{Request, Response, StatusCode, Uri};
use http_body_util::BodyExt;
use xmltree::{Element, Namespace};

use crate::body::Body;
use crate::conditional::if_match_get_tokens;
use crate::davpath::DavPath;
use crate::errors::DavError;
use crate::fs::{
    DavAce, DavAceAccess, DavAcl, DavAclPrecondition, DavAclPrincipal, DavAclRestrictions,
    DavPrincipalPropertySearch, DavPrincipalSearchResult, DavPrivilege, DavProp, FsError, FsResult,
    GuardedFileSystem,
};
use crate::util::MemBuffer;
use crate::xmltree_ext::{ElementExt, dav_elem};
use crate::{DavInner, DavResult};

const DAV_NAMESPACE: &str = "DAV:";

impl<C: Clone + Send + Sync + 'static> DavInner<C> {
    pub(crate) async fn handle_acl(
        &self,
        req: &Request<()>,
        xmldata: &[u8],
    ) -> DavResult<Response<Body>> {
        if !self.fs.supports_acl() {
            return Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED));
        }

        if xmldata.is_empty() {
            return Err(StatusCode::BAD_REQUEST.into());
        }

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

        if !has_privilege(
            self.fs.as_ref(),
            &path,
            &self.credentials,
            &DavPrivilege::WriteAcl,
        )
        .await?
        {
            return need_privileges_response(&self.dav_prefix, &path, &DavPrivilege::WriteAcl);
        }

        let acl = parse_acl(xmldata)?;
        let restrictions = self.fs.acl_restrictions(&path, &self.credentials).await?;
        if let Some(condition) = acl_precondition(&acl, &restrictions) {
            return acl_precondition_response(&self.dav_prefix, condition);
        }
        match self.fs.set_acl(&path, acl, &self.credentials).await {
            Ok(()) => {}
            Err(FsError::AclPrecondition(condition)) => {
                return acl_precondition_response(
                    &self.dav_prefix,
                    backend_acl_precondition_name(condition),
                );
            }
            Err(error) => return Err(error.into()),
        }

        Ok(response)
    }
}

fn backend_acl_precondition_name(condition: DavAclPrecondition) -> &'static str {
    match condition {
        DavAclPrecondition::NoAceConflict => "no-ace-conflict",
        DavAclPrecondition::NoProtectedAceConflict => "no-protected-ace-conflict",
        DavAclPrecondition::NoInheritedAceConflict => "no-inherited-ace-conflict",
        DavAclPrecondition::LimitedNumberOfAces => "limited-number-of-aces",
        DavAclPrecondition::RecognizedPrincipal => "recognized-principal",
        DavAclPrecondition::AllowedPrincipal => "allowed-principal",
    }
}

pub(crate) async fn handle_acl_report<C>(
    inner: &DavInner<C>,
    req: &Request<()>,
    xmldata: &[u8],
    dav_prefix: &str,
    supports_acl: bool,
) -> DavResult<Option<Response<Body>>>
where
    C: Clone + Send + Sync + 'static,
{
    if !supports_acl {
        return Ok(None);
    }

    let report = Element::parse2(xmldata)?;
    if report.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Ok(None);
    }
    if req
        .headers()
        .get("Depth")
        .is_some_and(|depth| depth.to_str().ok() != Some("0"))
    {
        return Err(StatusCode::BAD_REQUEST.into());
    }

    if report.name == "acl-principal-prop-set" {
        return inner
            .handle_acl_principal_prop_set(req, &report)
            .await
            .map(Some);
    }
    if report.name == "principal-match" {
        return inner.handle_principal_match(req, &report).await.map(Some);
    }
    if report.name == "principal-property-search" {
        return inner
            .handle_principal_property_search(req, &report)
            .await
            .map(Some);
    }
    if report.name != "principal-search-property-set" {
        return Err(DavError::StatusClose(StatusCode::NOT_IMPLEMENTED));
    }
    if report.child_elems_iter().next().is_some() {
        return Err(StatusCode::BAD_REQUEST.into());
    }

    let path = inner.path(req);
    let searchable_properties = inner
        .fs
        .principal_search_properties(&path, &inner.credentials)
        .await?;
    let mut response_element = dav_elem(dav_prefix, "principal-search-property-set");
    let mut namespaces = Namespace::empty();
    namespaces.put(dav_prefix.to_string(), DAV_NAMESPACE.to_string());
    response_element.namespaces = Some(namespaces);
    for searchable_property in searchable_properties {
        let mut search_property = dav_elem(dav_prefix, "principal-search-property");
        let mut prop = dav_elem(dav_prefix, "prop");
        prop.push_element(principal_result_property_element(
            &searchable_property.property,
        )?);
        search_property.push_element(prop);
        let mut description =
            dav_elem(dav_prefix, "description").text(searchable_property.description);
        description
            .attributes
            .insert("xml:lang".to_string(), "en".to_string());
        search_property.push_element(description);
        response_element.push_element(search_property);
    }

    let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
    response_element.write_ev(&mut emitter)?;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "application/xml; charset=utf-8")
        .body(Body::from(emitter.into_inner().take()))
        .map_err(|_| DavError::FsError(FsError::GeneralFailure))?;
    Ok(Some(response))
}

impl<C: Clone + Send + Sync + 'static> DavInner<C> {
    async fn handle_acl_principal_prop_set(
        &self,
        req: &Request<()>,
        report: &Element,
    ) -> DavResult<Response<Body>> {
        let children = report.child_elems_iter().collect::<Vec<_>>();
        let prop_nodes = children
            .iter()
            .filter(|child| {
                child.name == "prop" && child.namespace.as_deref() == Some(DAV_NAMESPACE)
            })
            .copied()
            .collect::<Vec<_>>();
        if prop_nodes.len() > 1
            || children.iter().any(|child| {
                child.namespace.as_deref() == Some(DAV_NAMESPACE) && child.name != "prop"
            })
        {
            return Err(StatusCode::BAD_REQUEST.into());
        }
        let requested = prop_nodes
            .first()
            .map(|prop| prop.child_elems_iter().cloned().collect::<Vec<_>>())
            .unwrap_or_default();

        let mut path = self.path(req);
        let metadata = self.fs.metadata(&path, &self.credentials).await?;
        let mut response_headers = Response::new(Body::empty());
        self.fixpath(&mut response_headers, &mut path, metadata);
        if !has_privilege(
            self.fs.as_ref(),
            &path,
            &self.credentials,
            &DavPrivilege::ReadAcl,
        )
        .await?
        {
            return need_privileges_response(&self.dav_prefix, &path, &DavPrivilege::ReadAcl);
        }

        let acl = self.fs.get_acl(&path, &self.credentials).await?;
        let mut principal_urls = Vec::new();
        for ace in &acl.aces {
            match principal_href(&ace.principal) {
                Some(href) => push_unique(&mut principal_urls, href),
                None => {
                    if let Some(property) = principal_property(&ace.principal) {
                        if let Some(href) = self.propfind_property_href(&path, &property).await? {
                            push_unique(&mut principal_urls, href);
                        }
                    }
                }
            }
        }

        let mut root = dav_elem(&self.dav_prefix, "multistatus");
        let mut namespaces = Namespace::empty();
        namespaces.put(self.dav_prefix.clone(), DAV_NAMESPACE.to_string());
        root.namespaces = Some(namespaces);
        for href in principal_urls {
            if requested.is_empty() {
                root.push_element(principal_without_properties(&self.dav_prefix, &href));
                continue;
            }
            let Some(principal_path) = self.local_principal_path(req, &href)? else {
                root.push_element(principal_props_unavailable(
                    &self.dav_prefix,
                    &href,
                    &requested,
                ));
                continue;
            };
            if !has_privilege(
                self.fs.as_ref(),
                &principal_path,
                &self.credentials,
                &DavPrivilege::Read,
            )
            .await?
            {
                return need_privileges_response(
                    &self.dav_prefix,
                    &principal_path,
                    &DavPrivilege::Read,
                );
            }
            let doc = self
                .propfind_document(&principal_path.with_prefix().as_url_string(), &requested)
                .await?;
            if let Some(response) = doc.child_elems_iter().find(|element| {
                element.name == "response" && element.namespace.as_deref() == Some(DAV_NAMESPACE)
            }) {
                root.push_element(response.clone());
            }
        }

        let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
        root.write_ev(&mut emitter)?;
        Response::builder()
            .status(StatusCode::MULTI_STATUS)
            .header("content-type", "application/xml; charset=utf-8")
            .body(Body::from(emitter.into_inner().take()))
            .map_err(|_| DavError::FsError(FsError::GeneralFailure))
    }

    async fn handle_principal_match(
        &self,
        req: &Request<()>,
        report: &Element,
    ) -> DavResult<Response<Body>> {
        let mut match_self = false;
        let mut principal_property = None;
        let mut requested_properties = Vec::new();
        let mut saw_requested_properties = false;
        for child in report.child_elems_iter() {
            if child.namespace.as_deref() != Some(DAV_NAMESPACE) {
                return Err(StatusCode::BAD_REQUEST.into());
            }
            match child.name.as_str() {
                "self" if !match_self && principal_property.is_none() => {
                    if child.child_elems_iter().next().is_some() {
                        return Err(StatusCode::BAD_REQUEST.into());
                    }
                    match_self = true;
                }
                "principal-property" if !match_self && principal_property.is_none() => {
                    let properties = child.child_elems_iter().collect::<Vec<_>>();
                    if properties.len() != 1 {
                        return Err(StatusCode::BAD_REQUEST.into());
                    }
                    principal_property =
                        Some(crate::handle_props::element_to_davprop(properties[0]));
                }
                "prop"
                    if !saw_requested_properties
                        && (match_self || principal_property.is_some()) =>
                {
                    requested_properties = parse_requested_properties(child)?;
                    saw_requested_properties = true;
                }
                _ => return Err(StatusCode::BAD_REQUEST.into()),
            }
        }
        if match_self == principal_property.is_some() {
            return Err(StatusCode::BAD_REQUEST.into());
        }

        let path = self.path(req);
        let results = self
            .fs
            .principal_match(
                &path,
                principal_property,
                match_self,
                requested_properties.clone(),
                &self.credentials,
            )
            .await?;
        principal_search_response(&results, &requested_properties, &self.dav_prefix)
    }

    async fn handle_principal_property_search(
        &self,
        req: &Request<()>,
        report: &Element,
    ) -> DavResult<Response<Body>> {
        let mut searches = Vec::new();
        let mut requested_properties = Vec::new();
        let mut apply_to_principal_collection_set = false;
        let mut saw_requested_properties = false;
        let mut saw_apply = false;
        for child in report.child_elems_iter() {
            if child.namespace.as_deref() != Some(DAV_NAMESPACE) {
                return Err(StatusCode::BAD_REQUEST.into());
            }
            match child.name.as_str() {
                "property-search" => {
                    if saw_requested_properties || saw_apply {
                        return Err(StatusCode::BAD_REQUEST.into());
                    }
                    let search_children = child.child_elems_iter().collect::<Vec<_>>();
                    let prop_nodes = search_children
                        .iter()
                        .filter(|element| {
                            element.name == "prop"
                                && element.namespace.as_deref() == Some(DAV_NAMESPACE)
                        })
                        .copied()
                        .collect::<Vec<_>>();
                    let match_nodes = search_children
                        .iter()
                        .filter(|element| {
                            element.name == "match"
                                && element.namespace.as_deref() == Some(DAV_NAMESPACE)
                        })
                        .copied()
                        .collect::<Vec<_>>();
                    if search_children.len() != 2 || prop_nodes.len() != 1 || match_nodes.len() != 1
                    {
                        return Err(StatusCode::BAD_REQUEST.into());
                    }
                    let properties = parse_requested_properties(prop_nodes[0])?;
                    if properties.is_empty() {
                        return Err(StatusCode::BAD_REQUEST.into());
                    }
                    let match_text = match_nodes[0]
                        .get_text()
                        .ok_or(DavError::XmlParseError)?
                        .into_owned();
                    searches.push(DavPrincipalPropertySearch {
                        properties,
                        match_text,
                    });
                }
                "prop" if !saw_requested_properties && !saw_apply => {
                    requested_properties = parse_requested_properties(child)?;
                    saw_requested_properties = true;
                }
                "apply-to-principal-collection-set" if !saw_apply && !searches.is_empty() => {
                    if child.child_elems_iter().next().is_some() {
                        return Err(StatusCode::BAD_REQUEST.into());
                    }
                    apply_to_principal_collection_set = true;
                    saw_apply = true;
                }
                _ => return Err(StatusCode::BAD_REQUEST.into()),
            }
        }
        if searches.is_empty() {
            return Err(StatusCode::BAD_REQUEST.into());
        }

        let path = self.path(req);
        let searchable_properties = self
            .fs
            .principal_search_properties(&path, &self.credentials)
            .await?;
        if searches
            .iter()
            .flat_map(|search| &search.properties)
            .any(|property| {
                !searchable_properties.iter().any(|searchable| {
                    searchable.property.name == property.name
                        && searchable.property.namespace == property.namespace
                })
            })
        {
            return principal_search_response(&[], &requested_properties, &self.dav_prefix);
        }
        let results = self
            .fs
            .principal_property_search(
                &path,
                searches,
                requested_properties.clone(),
                apply_to_principal_collection_set,
                &self.credentials,
            )
            .await?;
        principal_search_response(&results, &requested_properties, &self.dav_prefix)
    }

    async fn propfind_property_href(
        &self,
        path: &DavPath,
        property: &Element,
    ) -> DavResult<Option<String>> {
        let doc = self
            .propfind_document(&path.with_prefix().as_url_string(), &[property.clone()])
            .await?;
        Ok(doc
            .child_elems_iter()
            .find(|element| element.name == "response")
            .and_then(|response| {
                response
                    .child_elems_iter()
                    .find(|element| element.name == "propstat")
            })
            .and_then(|propstat| {
                propstat
                    .child_elems_iter()
                    .find(|element| element.name == "prop")
            })
            .and_then(|prop| {
                prop.child_elems_iter().find(|element| {
                    element.name == property.name && element.namespace == property.namespace
                })
            })
            .and_then(|property| {
                property
                    .child_elems_iter()
                    .find(|element| element.name == "href")
            })
            .and_then(Element::get_text)
            .map(|href| href.into_owned()))
    }

    fn local_principal_path(&self, req: &Request<()>, href: &str) -> DavResult<Option<DavPath>> {
        let uri = match href.parse::<Uri>() {
            Ok(uri) => uri,
            Err(_) => return Ok(None),
        };
        if uri.scheme_str().is_some_and(|scheme| {
            !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https")
        }) {
            return Ok(None);
        }
        if let Some(authority) = uri.authority() {
            let request_authority = req.uri().authority().map(ToString::to_string).or_else(|| {
                req.headers()
                    .get("host")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string)
            });
            if request_authority
                .as_deref()
                .is_none_or(|request| !request.eq_ignore_ascii_case(authority.as_str()))
            {
                return Ok(None);
            }
        }
        Ok(Some(DavPath::from_uri_and_prefix(&uri, &self.prefix)?))
    }

    async fn propfind_document(&self, uri: &str, requested: &[Element]) -> DavResult<Element> {
        let mut propfind = dav_elem(&self.dav_prefix, "propfind");
        let mut namespaces = Namespace::empty();
        namespaces.put(self.dav_prefix.clone(), DAV_NAMESPACE.to_string());
        propfind.namespaces = Some(namespaces);
        let mut prop = dav_elem(&self.dav_prefix, "prop");
        for property in requested {
            prop.push_element(property.clone());
        }
        propfind.push_element(prop);
        let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
        propfind.write_ev(&mut emitter)?;

        let request = Request::builder()
            .method("PROPFIND")
            .uri(uri)
            .header("Depth", "0")
            .body(())
            .map_err(|_| DavError::FsError(FsError::GeneralFailure))?;
        let response = self
            .clone()
            .handle_propfind(&request, &emitter.into_inner().take())
            .await?;
        let body = response.into_body().collect().await?.to_bytes();
        Element::parse2(body.as_ref()).map_err(Into::into)
    }
}

fn principal_href(principal: &DavAclPrincipal) -> Option<String> {
    match principal {
        DavAclPrincipal::Href(href) => Some(href.clone()),
        DavAclPrincipal::Invert(principal) => principal_href(principal),
        _ => None,
    }
}

fn parse_requested_properties(prop: &Element) -> DavResult<Vec<DavProp>> {
    if prop.name != "prop" || prop.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Err(DavError::XmlParseError);
    }
    Ok(prop
        .child_elems_iter()
        .map(crate::handle_props::element_to_davprop)
        .collect())
}

fn principal_search_response(
    results: &[DavPrincipalSearchResult],
    requested: &[DavProp],
    pfx: &str,
) -> DavResult<Response<Body>> {
    let mut root = dav_elem(pfx, "multistatus");
    let mut namespaces = Namespace::empty();
    namespaces.put(pfx.to_string(), DAV_NAMESPACE.to_string());
    root.namespaces = Some(namespaces);

    for result in results {
        let mut response = dav_elem(pfx, "response");
        response.push_element(dav_elem(pfx, "href").text(result.href.clone()));
        if requested.is_empty() {
            response.push_element(dav_elem(pfx, "status").text("HTTP/1.1 200 OK"));
        } else {
            let mut found = Vec::new();
            let mut property_statuses = Vec::<(StatusCode, Vec<Element>)>::new();
            for requested_property in requested {
                let result = result.properties.iter().find(|result| {
                    result.property.namespace == requested_property.namespace
                        && result.property.name == requested_property.name
                });
                let status = result
                    .map(|result| result.status)
                    .unwrap_or(StatusCode::NOT_FOUND);
                let mut property = match result {
                    Some(result) if status == StatusCode::OK => {
                        principal_result_property_element(&result.property)?
                    }
                    _ => requested_property_element(requested_property)?,
                };
                if status != StatusCode::OK {
                    property.children.clear();
                }
                if status == StatusCode::OK {
                    found.push(property);
                } else {
                    let group = property_statuses
                        .iter_mut()
                        .find(|(group_status, _)| *group_status == status);
                    if let Some((_, properties)) = group {
                        properties.push(property);
                    } else {
                        property_statuses.push((status, vec![property]));
                    }
                }
            }
            append_report_propstat(&mut response, pfx, found, StatusCode::OK);
            for (status, properties) in property_statuses {
                append_report_propstat(&mut response, pfx, properties, status);
            }
        }
        root.push_element(response);
    }

    let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
    root.write_ev(&mut emitter)?;
    Response::builder()
        .status(StatusCode::MULTI_STATUS)
        .header("content-type", "application/xml; charset=utf-8")
        .body(Body::from(emitter.into_inner().take()))
        .map_err(|_| DavError::FsError(FsError::GeneralFailure))
}

fn append_report_propstat(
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

fn requested_property_element(prop: &DavProp) -> DavResult<Element> {
    principal_result_property_element(prop)
}

fn principal_result_property_element(prop: &DavProp) -> DavResult<Element> {
    let mut element = match &prop.xml {
        Some(xml) => Element::parse2(xml).map_err(|_| DavError::XmlParseError)?,
        None => Element::new(&prop.name),
    };
    if prop.xml.is_none() {
        if let Some(namespace) = &prop.namespace {
            let prefix = prop.prefix.as_deref().unwrap_or("");
            element = element.ns(prefix, namespace);
            element.prefix = prop.prefix.clone();
            element.namespace = Some(namespace.clone());
        }
    }
    if element.name != prop.name || element.namespace != prop.namespace {
        return Err(DavError::XmlParseError);
    }
    Ok(element)
}

fn principal_property(principal: &DavAclPrincipal) -> Option<Element> {
    match principal {
        DavAclPrincipal::Property { namespace, name } => {
            let mut property = Element::new(name);
            property.namespace = namespace.clone();
            Some(property)
        }
        DavAclPrincipal::Invert(principal) => principal_property(principal),
        _ => None,
    }
}

fn push_unique(values: &mut Vec<String>, value: String) {
    if !values.contains(&value) {
        values.push(value);
    }
}

fn principal_props_unavailable(pfx: &str, href: &str, requested: &[Element]) -> Element {
    let mut response = dav_elem(pfx, "response");
    response.push_element(dav_elem(pfx, "href").text(href.to_string()));
    let mut propstat = dav_elem(pfx, "propstat");
    let mut prop = dav_elem(pfx, "prop");
    for property in requested {
        prop.push_element(property.clone());
    }
    propstat.push_element(prop);
    propstat.push_element(dav_elem(pfx, "status").text("HTTP/1.1 404 Not Found"));
    response.push_element(propstat);
    response
}

fn principal_without_properties(pfx: &str, href: &str) -> Element {
    let mut response = dav_elem(pfx, "response");
    response.push_element(dav_elem(pfx, "href").text(href.to_string()));
    response.push_element(dav_elem(pfx, "status").text("HTTP/1.1 200 OK"));
    response
}

pub(crate) fn need_privileges_response(
    pfx: &str,
    path: &DavPath,
    privilege: &DavPrivilege,
) -> DavResult<Response<Body>> {
    let mut error = dav_elem(pfx, "error");
    let mut namespaces = Namespace::empty();
    namespaces.put(pfx.to_string(), DAV_NAMESPACE.to_string());
    error.namespaces = Some(namespaces);

    let mut need_privileges = dav_elem(pfx, "need-privileges");
    let mut resource = dav_elem(pfx, "resource");
    resource.push_element(dav_elem(pfx, "href").text(path.with_prefix().as_url_string()));
    let mut required = dav_elem(pfx, "privilege");
    required.push_element(crate::handle_props::create_privilege_element(
        pfx, privilege,
    ));
    resource.push_element(required);
    need_privileges.push_element(resource);
    error.push_element(need_privileges);

    let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
    error.write_ev(&mut emitter)?;
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("content-type", "application/xml; charset=utf-8")
        .header("connection", "close")
        .body(Body::from(emitter.into_inner().take()))
        .map_err(|_| DavError::FsError(crate::fs::FsError::GeneralFailure))
}

pub(crate) async fn has_privilege<C>(
    fs: &dyn GuardedFileSystem<C>,
    path: &DavPath,
    credentials: &C,
    required: &DavPrivilege,
) -> FsResult<bool>
where
    C: Clone + Send + Sync + 'static,
{
    if !fs.supports_acl() {
        return Ok(true);
    }

    let granted = fs.current_user_privileges(path, credentials).await?;
    Ok(granted.iter().any(|privilege| {
        privilege == &DavPrivilege::All
            || privilege == required
            || match privilege {
                DavPrivilege::Write => matches!(
                    required,
                    DavPrivilege::WriteAcl
                        | DavPrivilege::Bind
                        | DavPrivilege::Unbind
                        | DavPrivilege::WriteProperties
                        | DavPrivilege::WriteContent
                ),
                DavPrivilege::Read => matches!(
                    required,
                    DavPrivilege::ReadAcl | DavPrivilege::ReadCurrentUserPrivilegeSet
                ),
                _ => false,
            }
    }))
}

fn parse_acl(xmldata: &[u8]) -> DavResult<DavAcl> {
    let root = Element::parse2(xmldata)?;
    if root.name != "acl" || root.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Err(DavError::XmlParseError);
    }

    let aces = root
        .child_elems_iter()
        .map(parse_ace)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(DavAcl { aces })
}

fn parse_ace(element: &Element) -> DavResult<DavAce> {
    require_dav(element, "ace")?;
    let children = element.child_elems_iter().collect::<Vec<_>>();

    let principal = exactly_one(&children, "principal")?;
    let principal = parse_principal(principal)?;

    let access = children
        .iter()
        .filter(|child| child.name == "grant" || child.name == "deny")
        .copied()
        .collect::<Vec<_>>();
    if access.len() != 1 {
        return Err(DavError::XmlParseError);
    }
    let access_element = access[0];
    require_dav(
        access_element,
        if access_element.name == "grant" {
            "grant"
        } else {
            "deny"
        },
    )?;
    let access_kind = if access_element.name == "grant" {
        DavAceAccess::Grant
    } else {
        DavAceAccess::Deny
    };

    let mut privileges = Vec::new();
    for privilege in access_element.child_elems_iter() {
        require_dav(privilege, "privilege")?;
        let nested = privilege.child_elems_iter().collect::<Vec<_>>();
        if nested.len() != 1 {
            return Err(DavError::XmlParseError);
        }
        privileges.push(parse_privilege(nested[0])?);
    }
    if privileges.is_empty() {
        return Err(DavError::XmlParseError);
    }

    if children.iter().any(|child| {
        child.namespace.as_deref() != Some(DAV_NAMESPACE)
            || !matches!(child.name.as_str(), "principal" | "grant" | "deny")
    }) {
        return Err(DavError::XmlParseError);
    }

    Ok(DavAce {
        principal,
        access: access_kind,
        privileges,
        inherited_from: None,
        protected: false,
    })
}

fn parse_principal(element: &Element) -> DavResult<DavAclPrincipal> {
    require_dav(element, "principal")?;
    let children = element.child_elems_iter().collect::<Vec<_>>();
    if children.len() != 1 {
        return Err(DavError::XmlParseError);
    }

    let principal = children[0];
    if principal.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Err(DavError::XmlParseError);
    }

    match principal.name.as_str() {
        "all" => {
            reject_child_elements(principal)?;
            Ok(DavAclPrincipal::All)
        }
        "self" => {
            reject_child_elements(principal)?;
            Ok(DavAclPrincipal::SelfPrincipal)
        }
        "authenticated" => {
            reject_child_elements(principal)?;
            Ok(DavAclPrincipal::Authenticated)
        }
        "unauthenticated" => {
            reject_child_elements(principal)?;
            Ok(DavAclPrincipal::Unauthenticated)
        }
        "href" => {
            reject_child_elements(principal)?;
            let href = principal
                .get_text()
                .filter(|href| !href.trim().is_empty())
                .ok_or(DavError::XmlParseError)?
                .into_owned();
            Ok(DavAclPrincipal::Href(href))
        }
        "property" => {
            let properties = principal.child_elems_iter().collect::<Vec<_>>();
            if properties.len() != 1 {
                return Err(DavError::XmlParseError);
            }
            Ok(DavAclPrincipal::Property {
                namespace: properties[0].namespace.clone(),
                name: properties[0].name.clone(),
            })
        }
        "invert" => {
            let nested = principal.child_elems_iter().collect::<Vec<_>>();
            if nested.len() != 1 {
                return Err(DavError::XmlParseError);
            }
            Ok(DavAclPrincipal::Invert(Box::new(parse_principal(
                nested[0],
            )?)))
        }
        _ => Err(DavError::XmlParseError),
    }
}

fn reject_child_elements(element: &Element) -> DavResult<()> {
    if element.child_elems_iter().next().is_some() {
        Err(DavError::XmlParseError)
    } else {
        Ok(())
    }
}

fn parse_privilege(element: &Element) -> DavResult<DavPrivilege> {
    if element.child_elems_iter().next().is_some() {
        return Err(DavError::XmlParseError);
    }
    if element.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Ok(DavPrivilege::Extension {
            namespace: element.namespace.clone(),
            name: element.name.clone(),
        });
    }
    Ok(match element.name.as_str() {
        "all" => DavPrivilege::All,
        "read" => DavPrivilege::Read,
        "read-acl" => DavPrivilege::ReadAcl,
        "read-current-user-privilege-set" => DavPrivilege::ReadCurrentUserPrivilegeSet,
        "write" => DavPrivilege::Write,
        "write-acl" => DavPrivilege::WriteAcl,
        "write-properties" => DavPrivilege::WriteProperties,
        "write-content" => DavPrivilege::WriteContent,
        "bind" => DavPrivilege::Bind,
        "unbind" => DavPrivilege::Unbind,
        "unlock" => DavPrivilege::Unlock,
        _ => DavPrivilege::Extension {
            namespace: element.namespace.clone(),
            name: element.name.clone(),
        },
    })
}

fn acl_precondition<'a>(
    acl: &DavAcl,
    restrictions: &'a DavAclRestrictions,
) -> Option<&'static str> {
    if acl.aces.iter().any(|ace| {
        ace.privileges
            .iter()
            .any(|privilege| matches!(privilege, DavPrivilege::Extension { .. }))
    }) {
        return Some("not-supported-privilege");
    }
    if acl.aces.iter().any(|ace| {
        ace.privileges.iter().any(|privilege| {
            matches!(
                privilege,
                DavPrivilege::All
                    | DavPrivilege::ReadAcl
                    | DavPrivilege::ReadCurrentUserPrivilegeSet
                    | DavPrivilege::WriteAcl
            )
        })
    }) {
        return Some("no-abstract");
    }
    if restrictions.grant_only && acl.aces.iter().any(|ace| ace.access == DavAceAccess::Deny) {
        return Some("grant-only");
    }
    if restrictions.no_invert
        && acl
            .aces
            .iter()
            .any(|ace| principal_contains_invert(&ace.principal))
    {
        return Some("no-invert");
    }
    if restrictions.deny_before_grant {
        let mut saw_grant = false;
        for ace in &acl.aces {
            match ace.access {
                DavAceAccess::Grant => saw_grant = true,
                DavAceAccess::Deny if saw_grant => return Some("deny-before-grant"),
                DavAceAccess::Deny => {}
            }
        }
    }
    if restrictions
        .required_principals
        .iter()
        .any(|required| !acl.aces.iter().any(|ace| &ace.principal == required))
    {
        return Some("missing-required-principal");
    }
    None
}

fn principal_contains_invert(principal: &DavAclPrincipal) -> bool {
    match principal {
        DavAclPrincipal::Invert(_) => true,
        _ => false,
    }
}

fn acl_precondition_response(pfx: &str, condition: &str) -> DavResult<Response<Body>> {
    let mut error = dav_elem(pfx, "error");
    let mut namespaces = Namespace::empty();
    namespaces.put(pfx.to_string(), DAV_NAMESPACE.to_string());
    error.namespaces = Some(namespaces);
    error.push_element(dav_elem(pfx, condition));
    let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
    error.write_ev(&mut emitter)?;
    Response::builder()
        .status(StatusCode::FORBIDDEN)
        .header("content-type", "application/xml; charset=utf-8")
        .body(Body::from(emitter.into_inner().take()))
        .map_err(|_| DavError::FsError(crate::fs::FsError::GeneralFailure))
}

fn exactly_one<'a>(children: &[&'a Element], name: &str) -> DavResult<&'a Element> {
    let matches = children
        .iter()
        .copied()
        .filter(|child| child.name == name && child.namespace.as_deref() == Some(DAV_NAMESPACE))
        .collect::<Vec<_>>();
    if matches.len() == 1 {
        Ok(matches[0])
    } else {
        Err(DavError::XmlParseError)
    }
}

fn require_dav(element: &Element, name: &str) -> DavResult<()> {
    if element.name == name && element.namespace.as_deref() == Some(DAV_NAMESPACE) {
        Ok(())
    } else {
        Err(DavError::XmlParseError)
    }
}
