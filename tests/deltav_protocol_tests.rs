#[cfg(feature = "memfs")]
mod deltav_protocol_tests {
    use std::sync::{Arc, Mutex};

    use dav_server::{
        DavHandler,
        body::Body,
        davpath::DavPath,
        fakels::FakeLs,
        fs::{
            DavDirEntry, DavFile, DavFileSystem, DavMetaData, DavVersion, DavVersionHistory,
            FsError, FsFuture, FsStream, GuardedFileSystem, OpenOptions, ReadDirMeta,
        },
        memfs::MemFs,
    };
    use futures_util::StreamExt;
    use http::{Request, StatusCode};

    #[derive(Clone)]
    struct VersionFs {
        inner: MemFs,
        history: Arc<Mutex<Option<DavVersionHistory>>>,
    }

    impl GuardedFileSystem<()> for VersionFs {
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

        fn create_dir<'a>(&'a self, path: &'a DavPath, _credentials: &'a ()) -> FsFuture<'a, ()> {
            DavFileSystem::create_dir(&self.inner, path)
        }

        fn symlink_metadata<'a>(
            &'a self,
            path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, Box<dyn DavMetaData>> {
            DavFileSystem::symlink_metadata(&self.inner, path)
        }

        fn supports_versioning(&self) -> bool {
            true
        }

        fn version_control<'a>(
            &'a self,
            _path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, ()> {
            let history = Arc::clone(&self.history);
            Box::pin(async move {
                *history.lock().unwrap() = Some(DavVersionHistory {
                    href: "/.versions/history/1".to_string(),
                    versions: vec![DavVersion {
                        href: "/.versions/1".to_string(),
                        name: Some("1".to_string()),
                        comment: None,
                        creator_displayname: Some("Alice".to_string()),
                        modified: None,
                        predecessors: Vec::new(),
                    }],
                    checked_in: Some("/.versions/1".to_string()),
                    checked_out: None,
                });
                Ok(())
            })
        }

        fn checkout<'a>(
            &'a self,
            _path: &'a DavPath,
            _fork_ok: bool,
            _credentials: &'a (),
        ) -> FsFuture<'a, ()> {
            let history = Arc::clone(&self.history);
            Box::pin(async move {
                let mut state = history.lock().unwrap();
                let history = state.as_mut().ok_or(FsError::NotFound)?;
                history.checked_out = history.checked_in.take();
                Ok(())
            })
        }

        fn checkin<'a>(
            &'a self,
            _path: &'a DavPath,
            keep_checked_out: bool,
            _fork_ok: bool,
            _credentials: &'a (),
        ) -> FsFuture<'a, String> {
            let history = Arc::clone(&self.history);
            Box::pin(async move {
                let mut state = history.lock().unwrap();
                let history = state.as_mut().ok_or(FsError::NotFound)?;
                let href = format!("/.versions/{}", history.versions.len() + 1);
                let name = (history.versions.len() + 1).to_string();
                history.versions.push(DavVersion {
                    href: href.clone(),
                    name: Some(name),
                    comment: None,
                    creator_displayname: Some("Alice".to_string()),
                    modified: None,
                    predecessors: history
                        .checked_out
                        .iter()
                        .chain(history.checked_in.iter())
                        .cloned()
                        .collect(),
                });
                if keep_checked_out {
                    history.checked_out = Some(href.clone());
                } else {
                    history.checked_in = Some(href.clone());
                    history.checked_out = None;
                }
                Ok(href)
            })
        }

        fn uncheckout<'a>(&'a self, _path: &'a DavPath, _credentials: &'a ()) -> FsFuture<'a, ()> {
            let history = Arc::clone(&self.history);
            Box::pin(async move {
                let mut state = history.lock().unwrap();
                let history = state.as_mut().ok_or(FsError::NotFound)?;
                history.checked_in = history.checked_out.take();
                Ok(())
            })
        }

        fn version_history<'a>(
            &'a self,
            _path: &'a DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, DavVersionHistory> {
            let history = self.history.lock().unwrap().clone();
            Box::pin(async move { history.ok_or(FsError::NotFound) })
        }
    }

    fn setup() -> DavHandler {
        DavHandler::builder()
            .filesystem(Box::new(VersionFs {
                inner: *MemFs::new(),
                history: Arc::new(Mutex::new(None)),
            }) as _)
            .locksystem(FakeLs::new())
            .build_handler()
    }

    async fn call(server: &DavHandler, method: &str, body: &str) -> http::Response<Body> {
        call_uri(server, method, "/", body).await
    }

    async fn call_uri(
        server: &DavHandler,
        method: &str,
        uri: &str,
        body: &str,
    ) -> http::Response<Body> {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from(body.to_string()))
            .unwrap();
        server.handle(req).await
    }

    async fn body_to_string(mut body: Body) -> String {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        String::from_utf8(bytes).unwrap()
    }

    #[tokio::test]
    async fn version_control_checkout_checkin_preserve_resource_url() {
        let server = setup();
        assert_eq!(
            call(&server, "VERSION-CONTROL", "").await.status(),
            StatusCode::OK
        );

        let propfind = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:version-history/><D:checked-in/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(propfind).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:version-controlled-configuration"));
        assert!(body.contains("<D:version-history><D:href>/.versions/history/1</D:href>"));
        assert!(body.contains("<D:checked-in><D:href>/.versions/1</D:href>"));

        for uri in [
            "/.versions/",
            "/.versions/history/",
            "/.versions/history/1/",
            "/.versions/1/",
        ] {
            assert_eq!(
                call_uri(&server, "MKCOL", uri, "").await.status(),
                StatusCode::CREATED
            );
        }
        let propfind = Request::builder()
            .method("PROPFIND")
            .uri("/.versions/history/1")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:version-set/><D:root-version/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(propfind).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:version-history"));
        assert!(body.contains("<D:version-set><D:href>/.versions/1</D:href>"));
        assert!(body.contains("<D:root-version><D:href>/.versions/1</D:href>"));

        let propfind = Request::builder()
            .method("PROPFIND")
            .uri("/.versions/1")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:version-history/><D:version-name/><D:creator-displayname/><D:predecessor-set/><D:successor-set/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(propfind).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:version>"));
        assert!(body.contains("<D:version-history><D:href>/.versions/history/1</D:href>"));
        assert!(body.contains("<D:version-name>1</D:version-name>"));
        assert!(body.contains("<D:creator-displayname>Alice</D:creator-displayname>"));

        let propfind = Request::builder()
            .method("PROPFIND")
            .uri("/")
            .header("Depth", "0")
            .body(Body::from(
                r#"<D:propfind xmlns:D="DAV:"><D:prop><D:supported-report-set/></D:prop></D:propfind>"#,
            ))
            .unwrap();
        let response = server.handle(propfind).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:supported-report-set"));
        assert!(body.contains("<D:expand-property"));
        assert!(body.contains("<D:version-tree"));

        assert_eq!(call(&server, "CHECKOUT", "").await.status(), StatusCode::OK);
        let checkin = call(
            &server,
            "CHECKIN",
            r#"<D:checkin xmlns:D="DAV:"><D:keep-checked-out/><D:fork-ok/></D:checkin>"#,
        )
        .await;
        assert_eq!(checkin.status(), StatusCode::CREATED);
        assert_eq!(
            checkin.headers().get("location").unwrap().to_str().unwrap(),
            "/.versions/2"
        );
        assert_eq!(
            call(&server, "UNCHECKOUT", "").await.status(),
            StatusCode::OK
        );

        let report = Request::builder()
            .method("REPORT")
            .uri("/")
            .body(Body::from(
                r#"<D:version-tree xmlns:D="DAV:"><D:prop><D:version-name/><D:comment/><D:creator-displayname/><D:predecessor-set/><D:successor-set/></D:prop></D:version-tree>"#,
            ))
            .unwrap();
        let response = server.handle(report).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(response.into_body()).await;
        assert!(body.contains("<D:href>/.versions/1</D:href>"));
        assert!(body.contains("<D:href>/.versions/2</D:href>"));
        assert!(body.contains("<D:version-name>1</D:version-name>"));
        assert!(body.contains("<D:creator-displayname>Alice</D:creator-displayname>"));
        assert!(body.contains("<D:predecessor-set><D:href>/.versions/1</D:href>"));
        assert!(body.contains("<D:successor-set><D:href>/.versions/2</D:href>"));
        assert!(body.contains("HTTP/1.1 404 Not Found"));
        assert_eq!(
            call(&server, "REPORT", r#"<D:version-tree xmlns:D="DAV:"/>"#)
                .await
                .status(),
            StatusCode::BAD_REQUEST
        );

        let options = call(&server, "OPTIONS", "").await;
        let allow = options.headers().get("allow").unwrap().to_str().unwrap();
        assert!(allow.contains("VERSION-CONTROL"));
        assert!(allow.contains("CHECKIN"));
        assert!(allow.contains("REPORT"));
        let dav = options.headers().get("dav").unwrap().to_str().unwrap();
        assert!(dav.contains("version-control"));
        assert!(dav.contains("version-history"));
    }

    #[tokio::test]
    async fn unsupported_backend_does_not_advertise_versioning() {
        let server = DavHandler::builder()
            .filesystem(MemFs::new())
            .locksystem(FakeLs::new())
            .build_handler();
        let response = call(&server, "VERSION-CONTROL", "").await;
        assert_eq!(response.status(), StatusCode::NOT_IMPLEMENTED);
    }

    #[tokio::test]
    async fn expand_property_reports_nested_resource_properties() {
        let server = setup();
        assert_eq!(
            call(&server, "VERSION-CONTROL", "").await.status(),
            StatusCode::OK
        );
        for uri in [
            "/.versions/",
            "/.versions/history/",
            "/.versions/history/1/",
            "/.versions/1/",
        ] {
            assert_eq!(
                call_uri(&server, "MKCOL", uri, "").await.status(),
                StatusCode::CREATED
            );
        }

        let report = call(
            &server,
            "REPORT",
            r#"<D:expand-property xmlns:D="DAV:"><D:property name="version-history"><D:property name="version-set"><D:property name="resourcetype"/></D:property></D:property></D:expand-property>"#,
        )
        .await;
        assert_eq!(report.status(), StatusCode::MULTI_STATUS);
        let body = body_to_string(report.into_body()).await;
        assert!(body.contains("<D:version-history><D:response>"));
        assert!(body.contains("<D:version-set><D:response>"));
        assert!(body.contains("<D:href>/.versions/1</D:href>"));
        assert!(body.contains("<D:version />"));
    }
}
