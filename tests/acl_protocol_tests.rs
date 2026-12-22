#[cfg(feature = "memfs")]
mod acl_protocol_tests {
    use std::sync::{Arc, Mutex};

    use dav_server::{
        DavHandler,
        body::Body,
        davpath::DavPath,
        fakels::FakeLs,
        fs::{
            DavAce, DavAceAccess, DavAcl, DavAclPrecondition, DavAclPrincipal, DavAclRestrictions,
            DavDirEntry, DavFile, DavFileSystem, DavMetaData, DavPrincipalPropertyResult,
            DavPrincipalPropertySearch, DavPrincipalSearchProperty, DavPrincipalSearchResult,
            DavPrivilege, DavProp, FsError, FsFuture, FsStream, GuardedFileSystem, OpenOptions,
            ReadDirMeta,
        },
        memfs::MemFs,
    };
    use futures_util::StreamExt;
    use http::{Request, StatusCode};

    type PrivilegeOverrides = Arc<Mutex<Vec<(String, Vec<DavPrivilege>)>>>;

    const ACL_BODY: &str = r#"
        <D:acl xmlns:D="DAV:">
          <D:ace>
            <D:principal><D:href>/principals/users/alice</D:href></D:principal>
            <D:grant>
              <D:privilege><D:read/></D:privilege>
              <D:privilege><D:write-content/></D:privilege>
            </D:grant>
          </D:ace>
        </D:acl>
    "#;

    #[derive(Clone)]
    struct AclFs {
        inner: MemFs,
        acl: Arc<Mutex<DavAcl>>,
        privileges: Vec<DavPrivilege>,
        privilege_overrides: PrivilegeOverrides,
        restrictions: DavAclRestrictions,
        set_acl_error: Option<DavAclPrecondition>,
    }

    impl GuardedFileSystem<()> for AclFs {
        fn create_dir<'a>(&'a self, path: &'a DavPath, _credentials: &'a ()) -> FsFuture<'a, ()> {
            DavFileSystem::create_dir(&self.inner, path)
        }

        fn open<'a>(
            &'a self,
            path: &'a DavPath,
            options: OpenOptions,
            _credentials: &'a (),
        ) -> FsFuture<'a, Box<dyn DavFile>> {
            DavFileSystem::open(&self.inner, path, options)
        }

        fn read_dir<'a>(
            &'a self,
            path: &'a DavPath,
            meta: ReadDirMeta,
            _credentials: &'a (),
        ) -> FsFuture<'a, FsStream<Box<dyn DavDirEntry>>> {
            DavFileSystem::read_dir(&self.inner, path, meta)
        }

        fn metadata<'a>(
            &'a self,
            path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, Box<dyn DavMetaData>> {
            DavFileSystem::metadata(&self.inner, path)
        }

        fn symlink_metadata<'a>(
            &'a self,
            path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, Box<dyn DavMetaData>> {
            DavFileSystem::symlink_metadata(&self.inner, path)
        }

        fn supports_acl(&self) -> bool {
            true
        }

        fn owner<'a>(
            &'a self,
            _path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, Option<String>> {
            Box::pin(async { Ok(Some("/principals/users/alice".to_string())) })
        }

        fn get_acl<'a>(&'a self, _path: &'a DavPath, _credentials: &'a ()) -> FsFuture<'a, DavAcl> {
            let acl = self.acl.lock().unwrap().clone();
            Box::pin(async move { Ok(acl) })
        }

        fn set_acl<'a>(
            &'a self,
            _path: &'a DavPath,
            acl: DavAcl,
            _credentials: &'a (),
        ) -> FsFuture<'a, ()> {
            if let Some(error) = self.set_acl_error {
                return Box::pin(async move { Err(FsError::AclPrecondition(error)) });
            }
            let stored = Arc::clone(&self.acl);
            Box::pin(async move {
                *stored.lock().unwrap() = acl;
                Ok(())
            })
        }

        fn current_user_privileges<'a>(
            &'a self,
            path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, Vec<DavPrivilege>> {
            let path = path.with_prefix().as_url_string();
            let privileges = self
                .privilege_overrides
                .lock()
                .unwrap()
                .iter()
                .find(|(override_path, _)| override_path == &path)
                .map(|(_, privileges)| privileges.clone())
                .unwrap_or_else(|| self.privileges.clone());
            Box::pin(async move { Ok(privileges) })
        }

        fn acl_restrictions<'a>(
            &'a self,
            _path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, DavAclRestrictions> {
            let restrictions = self.restrictions.clone();
            Box::pin(async move { Ok(restrictions) })
        }

        fn principal_match<'a>(
            &'a self,
            _path: &'a DavPath,
            _principal_property: Option<DavProp>,
            _match_self: bool,
            _requested_properties: Vec<DavProp>,
            _credentials: &'a (),
        ) -> FsFuture<'a, Vec<DavPrincipalSearchResult>> {
            Box::pin(async {
                Ok(vec![DavPrincipalSearchResult {
                    href: "/members/alice".to_string(),
                    properties: vec![DavPrincipalPropertyResult {
                        property: DavProp::new(
                            "displayname".to_string(),
                            "D".to_string(),
                            "DAV:".to_string(),
                            "Alice".to_string(),
                        ),
                        status: StatusCode::OK,
                    }],
                }])
            })
        }

        fn principal_property_search<'a>(
            &'a self,
            _path: &'a DavPath,
            _searches: Vec<DavPrincipalPropertySearch>,
            _requested_properties: Vec<DavProp>,
            _apply_to_principal_collection_set: bool,
            _credentials: &'a (),
        ) -> FsFuture<'a, Vec<DavPrincipalSearchResult>> {
            Box::pin(async {
                Ok(vec![DavPrincipalSearchResult {
                    href: "/members/alice".to_string(),
                    properties: vec![
                        DavPrincipalPropertyResult {
                            property: DavProp::new(
                                "displayname".to_string(),
                                "D".to_string(),
                                "DAV:".to_string(),
                                "Alice".to_string(),
                            ),
                            status: StatusCode::OK,
                        },
                        DavPrincipalPropertyResult {
                            property: DavProp {
                                name: "email".to_string(),
                                prefix: Some("D".to_string()),
                                namespace: Some("DAV:".to_string()),
                                xml: None,
                            },
                            status: StatusCode::FORBIDDEN,
                        },
                    ],
                }])
            })
        }

        fn principal_search_properties<'a>(
            &'a self,
            _path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, Vec<DavPrincipalSearchProperty>> {
            Box::pin(async {
                Ok(vec![DavPrincipalSearchProperty {
                    property: DavProp {
                        name: "displayname".to_string(),
                        prefix: Some("D".to_string()),
                        namespace: Some("DAV:".to_string()),
                        xml: None,
                    },
                    description: "Full name".to_string(),
                }])
            })
        }
    }

    fn setup_acl() -> DavHandler {
        setup_acl_with_privileges(vec![DavPrivilege::All])
    }

    fn setup_acl_with_privileges(privileges: Vec<DavPrivilege>) -> DavHandler {
        setup_acl_with_privileges_and_restrictions(privileges, DavAclRestrictions::default())
    }

    fn setup_acl_with_acl(acl: DavAcl, privileges: Vec<DavPrivilege>) -> DavHandler {
        DavHandler::builder()
            .filesystem(Box::new(AclFs {
                inner: *MemFs::new(),
                acl: Arc::new(Mutex::new(acl)),
                privileges,
                privilege_overrides: Arc::new(Mutex::new(Vec::new())),
                restrictions: DavAclRestrictions::default(),
                set_acl_error: None,
            }) as _)
            .locksystem(FakeLs::new())
            .build_handler()
    }

    fn setup_acl_with_privileges_and_restrictions(
        privileges: Vec<DavPrivilege>,
        restrictions: DavAclRestrictions,
    ) -> DavHandler {
        DavHandler::builder()
            .filesystem(Box::new(AclFs {
                inner: *MemFs::new(),
                acl: Arc::new(Mutex::new(DavAcl::default())),
                privileges,
                privilege_overrides: Arc::new(Mutex::new(Vec::new())),
                restrictions,
                set_acl_error: None,
            }) as _)
            .locksystem(FakeLs::new())
            .build_handler()
    }

    fn setup_acl_with_backend_precondition(precondition: DavAclPrecondition) -> DavHandler {
        DavHandler::builder()
            .filesystem(Box::new(AclFs {
                inner: *MemFs::new(),
                acl: Arc::new(Mutex::new(DavAcl::default())),
                privileges: vec![DavPrivilege::All],
                privilege_overrides: Arc::new(Mutex::new(Vec::new())),
                restrictions: DavAclRestrictions::default(),
                set_acl_error: Some(precondition),
            }) as _)
            .locksystem(FakeLs::new())
            .build_handler()
    }

    fn setup_acl_with_privilege_overrides() -> (DavHandler, PrivilegeOverrides) {
        let privilege_overrides = Arc::new(Mutex::new(Vec::new()));
        let server = DavHandler::builder()
            .filesystem(Box::new(AclFs {
                inner: *MemFs::new(),
                acl: Arc::new(Mutex::new(DavAcl::default())),
                privileges: vec![DavPrivilege::All],
                privilege_overrides: Arc::clone(&privilege_overrides),
                restrictions: DavAclRestrictions::default(),
                set_acl_error: None,
            }) as _)
            .locksystem(FakeLs::new())
            .build_handler();
        (server, privilege_overrides)
    }

    async fn body_to_string(mut body: Body) -> String {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        String::from_utf8(bytes).unwrap()
    }

    #[tokio::test]
    async fn acl_method_and_live_properties_round_trip() {
        let server = setup_acl();
        let req = Request::builder()
            .method("ACL")
            .uri("/")
            .body(Body::from(ACL_BODY))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::OK);

        let req = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:acl/><D:acl-restrictions/><D:current-user-privilege-set/><D:inherited-acl-set/><D:owner/><D:principal-collection-set/><D:supported-privilege-set/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:acl>"));
        assert!(body.contains("<D:href>/principals/users/alice</D:href>"));
        assert!(body.contains("<D:write-content"));
        assert!(body.contains("<D:current-user-privilege-set>"));
        assert!(body.contains("<D:owner>"));
        assert!(body.contains("<D:acl-restrictions"));
        assert!(body.contains("<D:inherited-acl-set"));
        assert!(body.contains("<D:principal-collection-set"));
        assert!(body.contains("<D:read>"));
        assert!(body.contains("<D:write>"));
        assert!(!body.contains("<D:all/>"));
        assert!(body.contains("<D:read-acl"));
        assert!(body.contains("<D:abstract"));

        let req = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:propname/></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:acl-restrictions"));
        assert!(body.contains("<D:inherited-acl-set"));
        assert!(body.contains("<D:principal-collection-set"));

        let req = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        let body = body_to_string(response.into_body()).await;
        assert!(!body.contains("<D:acl>"));
        assert!(!body.contains("<D:acl-restrictions"));
        assert!(!body.contains("<D:inherited-acl-set"));

        let req = Request::builder()
            .method("OPTIONS")
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = server.handle(req).await;
        assert!(
            response
                .headers()
                .get("allow")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("ACL")
        );
        assert!(
            response
                .headers()
                .get("allow")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("REPORT")
        );
    }

    #[tokio::test]
    async fn principal_search_property_set_report_is_supported() {
        let server = setup_acl();
        let req = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(
                r#"<D:principal-search-property-set xmlns:D="DAV:"/>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:principal-search-property-set"));
        assert!(body.contains("<D:displayname"));
        assert!(body.contains("Full name"));
        assert!(body.contains(r#"xml:lang="en""#));

        let req = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:supported-report-set/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("principal-match"));
        assert!(body.contains("expand-property"));

        let req = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(r#"<D:expand-property xmlns:D="DAV:"/>"#))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::MULTI_STATUS);

        let req = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(
                r#"<D:expand-property xmlns:D="DAV:"><D:property/></D:expand-property>"#,
            ))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::BAD_REQUEST);

        let req = Request::builder()
            .method("REPORT")
            .uri("/")
            .header("Depth", "1")
            .body(Body::from(
                r#"<D:principal-search-property-set xmlns:D="DAV:"/>"#,
            ))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn malformed_acl_body_is_rejected() {
        let server = setup_acl();
        let req = Request::builder()
            .method("ACL")
            .uri("/")
            .body(Body::from(
                r#"<D:acl xmlns:D="DAV:"><D:ace><D:principal/></D:ace></D:acl>"#,
            ))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn acl_restrictions_are_reported_and_enforced() {
        let restrictions = DavAclRestrictions {
            grant_only: true,
            no_invert: true,
            deny_before_grant: true,
            required_principals: vec![DavAclPrincipal::Href("/principals/users/owner".to_string())],
        };
        let server =
            setup_acl_with_privileges_and_restrictions(vec![DavPrivilege::All], restrictions);
        let req = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:acl-restrictions/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:grant-only"));
        assert!(body.contains("<D:no-invert"));
        assert!(body.contains("<D:deny-before-grant"));
        assert!(body.contains("<D:required-principal>"));
        assert!(body.contains("/principals/users/owner"));

        for (restrictions, acl, condition) in [
            (
                DavAclRestrictions {
                    grant_only: true,
                    ..DavAclRestrictions::default()
                },
                r#"<D:acl xmlns:D="DAV:"><D:ace><D:principal><D:all/></D:principal><D:deny><D:privilege><D:read/></D:privilege></D:deny></D:ace></D:acl>"#,
                "grant-only",
            ),
            (
                DavAclRestrictions {
                    no_invert: true,
                    ..DavAclRestrictions::default()
                },
                r#"<D:acl xmlns:D="DAV:"><D:ace><D:principal><D:invert><D:principal><D:all/></D:principal></D:invert></D:principal><D:grant><D:privilege><D:read/></D:privilege></D:grant></D:ace></D:acl>"#,
                "no-invert",
            ),
            (
                DavAclRestrictions {
                    deny_before_grant: true,
                    ..DavAclRestrictions::default()
                },
                r#"<D:acl xmlns:D="DAV:"><D:ace><D:principal><D:all/></D:principal><D:grant><D:privilege><D:read/></D:privilege></D:grant></D:ace><D:ace><D:principal><D:all/></D:principal><D:deny><D:privilege><D:read/></D:privilege></D:deny></D:ace></D:acl>"#,
                "deny-before-grant",
            ),
            (
                DavAclRestrictions {
                    required_principals: vec![DavAclPrincipal::Href(
                        "/principals/users/owner".to_string(),
                    )],
                    ..DavAclRestrictions::default()
                },
                r#"<D:acl xmlns:D="DAV:"><D:ace><D:principal><D:all/></D:principal><D:grant><D:privilege><D:read/></D:privilege></D:grant></D:ace></D:acl>"#,
                "missing-required-principal",
            ),
        ] {
            let server =
                setup_acl_with_privileges_and_restrictions(vec![DavPrivilege::All], restrictions);
            let req = Request::builder()
                .method("ACL")
                .uri("/")
                .body(Body::from(acl))
                .unwrap();
            let response = server.handle(req).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
            let body = body_to_string(response.into_body()).await;
            assert!(body.contains(&format!("<D:{condition}")), "{body}");
        }
    }

    #[tokio::test]
    async fn backend_acl_conflicts_use_the_corresponding_dav_error() {
        let server =
            setup_acl_with_backend_precondition(DavAclPrecondition::NoProtectedAceConflict);
        let req = Request::builder()
            .method("ACL")
            .uri("/")
            .body(Body::from(ACL_BODY))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:no-protected-ace-conflict"));
    }

    #[tokio::test]
    async fn acl_rejects_abstract_and_unsupported_privileges() {
        let server = setup_acl();
        for privilege in [
            "all",
            "read-acl",
            "read-current-user-privilege-set",
            "write-acl",
        ] {
            let body = format!(
                r#"<D:acl xmlns:D="DAV:"><D:ace><D:principal><D:all/></D:principal><D:grant><D:privilege><D:{privilege}/></D:privilege></D:grant></D:ace></D:acl>"#
            );
            let req = Request::builder()
                .method("ACL")
                .uri("/")
                .body(Body::from(body))
                .unwrap();
            let response = server.handle(req).await;
            assert_eq!(
                response.status(),
                StatusCode::FORBIDDEN,
                "abstract privilege {privilege} was accepted"
            );
            let body = body_to_string(response.into_body()).await;
            assert!(body.contains("<D:no-abstract"));
        }

        let req = Request::builder()
            .method("ACL")
            .uri("/")
            .body(Body::from(
                r#"<D:acl xmlns:D="DAV:" xmlns:X="urn:example:privileges"><D:ace><D:principal><D:all/></D:principal><D:grant><D:privilege><X:custom/></D:privilege></D:grant></D:ace></D:acl>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:not-supported-privilege"));
    }

    #[tokio::test]
    async fn acl_methods_and_properties_require_their_privileges() {
        let server = setup_acl_with_privileges(vec![DavPrivilege::WriteAcl]);
        let req = Request::builder()
            .method("OPTIONS")
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:read"));

        let server = setup_acl_with_privileges(vec![DavPrivilege::Read]);
        let req = Request::builder()
            .method("ACL")
            .uri("/")
            .body(Body::from(ACL_BODY))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:need-privileges"));

        let req = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:acl/><D:current-user-privilege-set/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:acl"));
        assert!(body.contains("<D:current-user-privilege-set"));
        assert!(body.contains("<D:read"));
        assert!(!body.contains("HTTP/1.1 403 Forbidden"));

        let server = setup_acl_with_privileges(vec![DavPrivilege::WriteContent]);
        let req = Request::builder()
            .method("PUT")
            .uri("/new-file")
            .body(Body::from("data"))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:bind"));

        let server = setup_acl_with_privileges(vec![DavPrivilege::Bind]);
        let req = Request::builder()
            .method("PUT")
            .uri("/new-file")
            .body(Body::from("data"))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::CREATED);

        let server = setup_acl_with_privileges(vec![DavPrivilege::WriteAcl]);
        let req = Request::builder()
            .method("ACL")
            .uri("/")
            .body(Body::from(ACL_BODY))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::OK);

        let req = Request::builder()
            .method("PUT")
            .uri("/file")
            .body(Body::from("data"))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:need-privileges"));
    }

    #[tokio::test]
    async fn copy_uses_target_privileges_when_overwriting() {
        let server = setup_acl_with_privileges(vec![DavPrivilege::Read, DavPrivilege::Bind]);
        for path in ["/source", "/target"] {
            let req = Request::builder()
                .method("PUT")
                .uri(path)
                .body(Body::from("data"))
                .unwrap();
            assert_eq!(server.handle(req).await.status(), StatusCode::CREATED);
        }

        let req = Request::builder()
            .method("COPY")
            .uri("/source")
            .header("Destination", "/target")
            .body(Body::empty())
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:write-content"));
    }

    #[tokio::test]
    async fn recursive_propfind_and_copy_check_each_source_resource() {
        let (server, overrides) = setup_acl_with_privilege_overrides();
        for path in ["/private", "/copy-source"] {
            let req = Request::builder()
                .method("MKCOL")
                .uri(path)
                .body(Body::empty())
                .unwrap();
            assert_eq!(server.handle(req).await.status(), StatusCode::CREATED);
        }
        for path in ["/private/secret", "/copy-source/secret"] {
            let req = Request::builder()
                .method("PUT")
                .uri(path)
                .body(Body::from("private"))
                .unwrap();
            assert_eq!(server.handle(req).await.status(), StatusCode::CREATED);
        }

        overrides.lock().unwrap().extend([
            ("/private/".to_string(), Vec::new()),
            ("/copy-source/secret".to_string(), Vec::new()),
        ]);

        let req = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "1")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:allprop/></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:href>/private/</D:href>"));
        assert!(body.contains("HTTP/1.1 403 Forbidden"), "{body}");
        assert!(!body.contains("<D:href>/private/secret</D:href>"));

        let req = Request::builder()
            .method("COPY")
            .uri("/copy-source/")
            .header("Destination", "/copy-destination/")
            .header("Depth", "infinity")
            .body(Body::empty())
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:href>/copy-source/secret</D:href>"));
        assert!(body.contains("HTTP/1.1 403 Forbidden"), "{body}");

        let req = Request::builder()
            .method("GET")
            .uri("/copy-destination/secret")
            .body(Body::empty())
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn recursive_delete_checks_unbind_on_each_member_collection() {
        let (server, overrides) = setup_acl_with_privilege_overrides();
        let req = Request::builder()
            .method("MKCOL")
            .uri("/tree")
            .body(Body::empty())
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::CREATED);
        let req = Request::builder()
            .method("PUT")
            .uri("/tree/secret")
            .body(Body::from("data"))
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::CREATED);
        overrides
            .lock()
            .unwrap()
            .push(("/tree/".to_string(), vec![DavPrivilege::Read]));

        let req = Request::builder()
            .method("DELETE")
            .uri("/tree/")
            .body(Body::empty())
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:href>/tree/secret</D:href>"));
        assert!(body.contains("HTTP/1.1 403 Forbidden"), "{body}");

        let req = Request::builder()
            .method("GET")
            .uri("/tree/secret")
            .body(Body::empty())
            .unwrap();
        assert_eq!(server.handle(req).await.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn acl_principal_prop_set_reports_each_principal_once() {
        let ace = DavAce {
            principal: DavAclPrincipal::Href("/".to_string()),
            access: DavAceAccess::Grant,
            privileges: vec![DavPrivilege::Read],
            inherited_from: None,
            protected: false,
        };
        let server = setup_acl_with_acl(
            DavAcl {
                aces: vec![ace.clone(), ace],
            },
            vec![DavPrivilege::Read, DavPrivilege::ReadAcl],
        );
        let req = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(
                r#"<D:acl-principal-prop-set xmlns:D="DAV:"><D:prop><D:displayname/></D:prop></D:acl-principal-prop-set>"#,
            ))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert_eq!(body.matches("<D:response>").count(), 1);
        assert!(body.contains("<D:href>/</D:href>"));

        let req = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(r#"<D:acl-principal-prop-set xmlns:D="DAV:"/>"#))
            .unwrap();
        let response = server.handle(req).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:href>/</D:href>"));
        assert!(body.contains("HTTP/1.1 200 OK"));
    }

    #[tokio::test]
    async fn principal_match_and_property_search_use_backend_results() {
        let server = setup_acl();
        let principal_match = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(
                r#"<D:principal-match xmlns:D="DAV:"><D:self/><D:prop><D:displayname/></D:prop></D:principal-match>"#,
            ))
            .unwrap();
        let response = server.handle(principal_match).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:href>/members/alice</D:href>"));
        assert!(body.contains("<D:displayname>Alice</D:displayname>"));

        let property_search = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(
                r#"<D:principal-property-search xmlns:D="DAV:"><D:property-search><D:prop><D:displayname/></D:prop><D:match>ali</D:match></D:property-search><D:prop><D:displayname/><D:email/></D:prop></D:principal-property-search>"#,
            ))
            .unwrap();
        let response = server.handle(property_search).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:href>/members/alice</D:href>"));
        assert!(body.contains("<D:displayname>Alice</D:displayname>"));
        assert!(
            body.contains("<D:email/>")
                || body.contains("<D:email></D:email>")
                || body.contains("<D:email />"),
            "{body}"
        );
        assert!(body.contains("HTTP/1.1 403 Forbidden"), "{body}");

        let unsupported_search = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(
                r#"<D:principal-property-search xmlns:D="DAV:" xmlns:X="urn:unsupported"><D:property-search><D:prop><X:field/></D:prop><D:match>ali</D:match></D:property-search></D:principal-property-search>"#,
            ))
            .unwrap();
        let response = server.handle(unsupported_search).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        assert!(
            !body_to_string(response.into_body())
                .await
                .contains("members/alice")
        );

        for report in [
            r#"<D:principal-match xmlns:D="DAV:"/>"#,
            r#"<D:principal-property-search xmlns:D="DAV:"/>"#,
        ] {
            let req = Request::builder()
                .method("REPORT")
                .uri("/")
                .body(Body::from(report))
                .unwrap();
            assert_eq!(server.handle(req).await.status(), StatusCode::BAD_REQUEST);
        }
    }

    #[tokio::test]
    async fn acl_is_not_advertised_for_unconfigured_backend() {
        let server = DavHandler::builder()
            .filesystem(MemFs::new())
            .locksystem(FakeLs::new())
            .build_handler();

        let req = Request::builder()
            .method("OPTIONS")
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = server.handle(req).await;
        assert!(
            !response
                .headers()
                .get("allow")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("ACL")
        );

        let req = Request::builder()
            .method("ACL")
            .uri("/")
            .body(Body::from(ACL_BODY))
            .unwrap();
        assert_eq!(
            server.handle(req).await.status(),
            StatusCode::NOT_IMPLEMENTED
        );
    }
}
