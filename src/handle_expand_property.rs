use std::collections::HashMap;

use futures_util::future::BoxFuture;
use http::{Request, Response, StatusCode, Uri};
use http_body_util::BodyExt;
use xmltree::{Element, Namespace, XMLNode};

use crate::body::Body;
use crate::davpath::DavPath;
use crate::errors::DavError;
use crate::fs::{DavPrivilege, FsError};
use crate::util::MemBuffer;
use crate::xmltree_ext::{ElementExt, dav_elem};
use crate::{DavInner, DavResult};

const DAV_NAMESPACE: &str = "DAV:";

type PropertyResults = HashMap<(String, String), (StatusCode, Option<Element>)>;

#[derive(Clone)]
struct PropertySelector {
    name: String,
    namespace: String,
    children: Vec<PropertySelector>,
}

pub(crate) async fn handle_expand_property_report<C>(
    inner: &DavInner<C>,
    req: &Request<()>,
    xmldata: &[u8],
) -> DavResult<Option<Response<Body>>>
where
    C: Clone + Send + Sync + 'static,
{
    if xmldata.is_empty() {
        return Ok(None);
    }

    let report = Element::parse2(xmldata)?;
    if report.name != "expand-property" || report.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Ok(None);
    }

    let selectors = parse_selectors(&report)?;
    let path = inner.path(req);
    let href = path.with_prefix().as_url_string();
    let response = expand_resource(inner, req, &path, &href, &selectors).await?;
    let mut root = dav_elem(&inner.dav_prefix, "multistatus");
    let mut namespaces = Namespace::empty();
    namespaces.put(inner.dav_prefix.clone(), DAV_NAMESPACE.to_string());
    root.namespaces = Some(namespaces);
    root.push_element(response);
    ensure_namespaces(&mut root);

    let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
    root.write_ev(&mut emitter)?;
    Response::builder()
        .status(StatusCode::MULTI_STATUS)
        .header("content-type", "application/xml; charset=utf-8")
        .body(Body::from(emitter.into_inner().take()))
        .map(Some)
        .map_err(|_| DavError::FsError(FsError::GeneralFailure))
}

fn parse_selectors(element: &Element) -> DavResult<Vec<PropertySelector>> {
    element.child_elems_iter().map(parse_selector).collect()
}

fn parse_selector(element: &Element) -> DavResult<PropertySelector> {
    if element.name != "property" || element.namespace.as_deref() != Some(DAV_NAMESPACE) {
        return Err(DavError::XmlParseError);
    }
    if element
        .attributes
        .keys()
        .any(|attribute| attribute != "name" && attribute != "namespace")
    {
        return Err(DavError::XmlParseError);
    }
    let name = element
        .attributes
        .get("name")
        .filter(|name| !name.is_empty())
        .ok_or(DavError::XmlParseError)?
        .clone();
    let namespace = element
        .attributes
        .get("namespace")
        .cloned()
        .unwrap_or_else(|| DAV_NAMESPACE.to_string());
    let children = element
        .child_elems_iter()
        .map(parse_selector)
        .collect::<DavResult<Vec<_>>>()?;
    Ok(PropertySelector {
        name,
        namespace,
        children,
    })
}

fn expand_resource<'a, C>(
    inner: &'a DavInner<C>,
    req: &'a Request<()>,
    path: &'a DavPath,
    href: &'a str,
    selectors: &'a [PropertySelector],
) -> BoxFuture<'a, DavResult<Element>>
where
    C: Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let mut response = dav_elem(&inner.dav_prefix, "response");
        response.push_element(dav_elem(&inner.dav_prefix, "href").text(href));
        if selectors.is_empty() {
            return Ok(response);
        }

        if !crate::handle_acl::has_privilege(
            inner.fs.as_ref(),
            path,
            &inner.credentials,
            &DavPrivilege::Read,
        )
        .await?
        {
            let properties = selectors
                .iter()
                .map(|selector| selector_element(selector, &inner.dav_prefix, &HashMap::new()))
                .collect();
            append_propstat(
                &mut response,
                &inner.dav_prefix,
                properties,
                StatusCode::FORBIDDEN,
            );
            return Ok(response);
        }

        let results = match propfind_properties(inner, path, selectors).await {
            Ok(results) => results,
            Err(error)
                if matches!(
                    error.statuscode(),
                    StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
                ) =>
            {
                let properties = selectors
                    .iter()
                    .map(|selector| selector_element(selector, &inner.dav_prefix, &HashMap::new()))
                    .collect();
                append_propstat(
                    &mut response,
                    &inner.dav_prefix,
                    properties,
                    error.statuscode(),
                );
                return Ok(response);
            }
            Err(error) => return Err(error),
        };

        let mut groups = Vec::<(StatusCode, Vec<Element>)>::new();
        for selector in selectors {
            let key = (selector.namespace.clone(), selector.name.clone());
            let (status, property) = results
                .get(&key)
                .cloned()
                .unwrap_or((StatusCode::NOT_FOUND, None));
            let mut property = property
                .unwrap_or_else(|| selector_element(selector, &inner.dav_prefix, &HashMap::new()));
            if status == StatusCode::OK && !selector.children.is_empty() {
                property = expand_property_value(inner, req, selector, property).await?;
            }
            let group = groups
                .iter_mut()
                .find(|(group_status, _)| *group_status == status);
            if let Some((_, properties)) = group {
                properties.push(property);
            } else {
                groups.push((status, vec![property]));
            }
        }
        for (status, properties) in groups {
            append_propstat(&mut response, &inner.dav_prefix, properties, status);
        }
        Ok(response)
    })
}

fn propfind_properties<'a, C>(
    inner: &'a DavInner<C>,
    path: &'a DavPath,
    selectors: &'a [PropertySelector],
) -> BoxFuture<'a, DavResult<PropertyResults>>
where
    C: Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let mut propfind = dav_elem(&inner.dav_prefix, "propfind");
        let mut namespaces = Namespace::empty();
        namespaces.put(inner.dav_prefix.clone(), DAV_NAMESPACE.to_string());
        let mut namespace_prefixes = HashMap::new();
        namespace_prefixes.insert(DAV_NAMESPACE.to_string(), inner.dav_prefix.clone());
        collect_namespaces(selectors, &mut namespace_prefixes, &mut namespaces);
        propfind.namespaces = Some(namespaces);

        let mut prop = dav_elem(&inner.dav_prefix, "prop");
        for selector in selectors {
            prop.push_element(selector_element(
                selector,
                &inner.dav_prefix,
                &namespace_prefixes,
            ));
        }
        propfind.push_element(prop);
        let mut emitter = crate::xmltree_ext::emitter(MemBuffer::new())?;
        propfind.write_ev(&mut emitter)?;

        let request = Request::builder()
            .method("PROPFIND")
            .uri(path.with_prefix().as_url_string())
            .header("Depth", "0")
            .body(())
            .map_err(|_| DavError::FsError(FsError::GeneralFailure))?;
        let response = inner
            .clone()
            .handle_propfind(&request, &emitter.into_inner().take())
            .await?;
        let body = response.into_body().collect().await?.to_bytes();
        let multistatus = Element::parse2(body.as_ref())?;
        let response = multistatus
            .child_elems_iter()
            .find(|element| {
                element.name == "response" && element.namespace.as_deref() == Some(DAV_NAMESPACE)
            })
            .ok_or(DavError::XmlParseError)?;

        let mut results = HashMap::new();
        for propstat in response.child_elems_iter().filter(|element| {
            element.name == "propstat" && element.namespace.as_deref() == Some(DAV_NAMESPACE)
        }) {
            let status = propstat
                .child_elems_iter()
                .find(|element| {
                    element.name == "status" && element.namespace.as_deref() == Some(DAV_NAMESPACE)
                })
                .and_then(Element::get_text)
                .and_then(|text| text.split_whitespace().nth(1)?.parse::<u16>().ok())
                .and_then(|code| StatusCode::from_u16(code).ok())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            let Some(properties) = propstat.child_elems_iter().find(|element| {
                element.name == "prop" && element.namespace.as_deref() == Some(DAV_NAMESPACE)
            }) else {
                continue;
            };
            for property in properties.child_elems_iter() {
                results.insert(
                    (
                        property.namespace.clone().unwrap_or_default(),
                        property.name.clone(),
                    ),
                    (status, Some(property.clone())),
                );
            }
        }
        Ok(results)
    })
}

fn expand_property_value<'a, C>(
    inner: &'a DavInner<C>,
    req: &'a Request<()>,
    selector: &'a PropertySelector,
    element: Element,
) -> BoxFuture<'a, DavResult<Element>>
where
    C: Clone + Send + Sync + 'static,
{
    Box::pin(async move {
        let mut element = element;
        let children = std::mem::take(&mut element.children);
        let mut expanded = Vec::new();
        for child in children {
            match child {
                XMLNode::Element(child)
                    if child.name == "href"
                        && child.namespace.as_deref() == Some(DAV_NAMESPACE) =>
                {
                    let href = child.get_text().unwrap_or_default().trim().to_string();
                    let Some(path) = local_href_path(inner, req, &href)? else {
                        expanded.push(XMLNode::Element(child));
                        continue;
                    };
                    let response =
                        expand_resource(inner, req, &path, &href, &selector.children).await?;
                    expanded.push(XMLNode::Element(response));
                }
                XMLNode::Element(child) => {
                    expanded.push(XMLNode::Element(
                        expand_property_value(inner, req, selector, child).await?,
                    ));
                }
                other => expanded.push(other),
            }
        }
        element.children = expanded;
        Ok(element)
    })
}

fn local_href_path<C>(
    inner: &DavInner<C>,
    req: &Request<()>,
    href: &str,
) -> DavResult<Option<DavPath>>
where
    C: Clone + Send + Sync + 'static,
{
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
    Ok(DavPath::from_uri_and_prefix(&uri, &inner.prefix).ok())
}

fn collect_namespaces(
    selectors: &[PropertySelector],
    prefixes: &mut HashMap<String, String>,
    namespaces: &mut Namespace,
) {
    for selector in selectors {
        if !prefixes.contains_key(&selector.namespace) {
            let mut index = 0;
            let prefix = loop {
                let prefix = format!("EP{index}");
                if !prefixes.values().any(|existing| existing == &prefix) {
                    break prefix;
                }
                index += 1;
            };
            namespaces.put(prefix.clone(), selector.namespace.clone());
            prefixes.insert(selector.namespace.clone(), prefix);
        }
        collect_namespaces(&selector.children, prefixes, namespaces);
    }
}

fn selector_element(
    selector: &PropertySelector,
    dav_prefix: &str,
    namespace_prefixes: &HashMap<String, String>,
) -> Element {
    let prefix = namespace_prefixes
        .get(&selector.namespace)
        .map(String::as_str)
        .unwrap_or(dav_prefix);
    let mut element = Element::new3(prefix, &selector.name, Vec::new());
    element.namespace = Some(selector.namespace.clone());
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

fn ensure_namespaces(element: &mut Element) {
    if let Some(namespace) = &element.namespace {
        let mut declarations = element.namespaces.take().unwrap_or_else(Namespace::empty);
        declarations.put(
            element.prefix.clone().unwrap_or_default(),
            namespace.clone(),
        );
        element.namespaces = Some(declarations);
    }
    for child in &mut element.children {
        if let XMLNode::Element(child) = child {
            ensure_namespaces(child);
        }
    }
}
