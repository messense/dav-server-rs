#[cfg(feature = "memfs")]
mod guarded_wrapper_tests {
    use dav_server::{
        DavHandler, GuardedFileSystemHooks, GuardedFileSystemWrapper,
        body::Body,
        fs::{DavVersion, DavVersionHistory, FsFuture},
        memfs::MemFs,
    };
    use futures_util::StreamExt;
    use http::{Request, StatusCode};

    #[derive(Clone)]
    struct VersionHooks;

    impl GuardedFileSystemHooks<()> for VersionHooks {
        fn supports_versioning(&self) -> bool {
            true
        }

        fn version_control<'a>(
            &'a self,
            _path: &'a dav_server::davpath::DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn version_history<'a>(
            &'a self,
            _path: &'a dav_server::davpath::DavPath,
            _credentials: &'a (),
        ) -> FsFuture<'a, DavVersionHistory> {
            Box::pin(async {
                Ok(DavVersionHistory {
                    href: "/history/file".to_string(),
                    versions: vec![DavVersion {
                        href: "/versions/file/1".to_string(),
                        name: Some("1".to_string()),
                        comment: None,
                        creator_displayname: None,
                        modified: None,
                        predecessors: Vec::new(),
                    }],
                    checked_in: Some("/versions/file/1".to_string()),
                    checked_out: None,
                })
            })
        }
    }

    async fn body_to_string(mut body: Body) -> String {
        let mut bytes = Vec::new();
        while let Some(chunk) = body.next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        String::from_utf8(bytes).unwrap()
    }

    #[tokio::test]
    async fn wrapper_delegates_file_io_and_protocol_hooks() {
        let server = DavHandler::builder()
            .filesystem(Box::new(GuardedFileSystemWrapper::new(*MemFs::new(), VersionHooks)) as _)
            .build_handler();

        let put = Request::builder()
            .method("PUT")
            .uri("/file")
            .body(Body::from("versioned data"))
            .unwrap();
        assert_eq!(server.handle(put).await.status(), StatusCode::CREATED);

        let version_control = Request::builder()
            .method("VERSION-CONTROL")
            .uri("/file")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            server.handle(version_control).await.status(),
            StatusCode::OK
        );

        let report = Request::builder()
            .method("REPORT")
            .uri("/file")
            .body(Body::from(
                r#"<D:version-tree xmlns:D="DAV:"><D:prop><D:version-name/></D:prop></D:version-tree>"#,
            ))
            .unwrap();
        let response = server.handle(report).await;
        assert_eq!(response.status(), StatusCode::MULTI_STATUS);
        assert!(
            body_to_string(response.into_body())
                .await
                .contains("<D:version-name>1</D:version-name>")
        );

        let options = Request::builder()
            .method("OPTIONS")
            .uri("/file")
            .body(Body::empty())
            .unwrap();
        let response = server.handle(options).await;
        assert!(
            response
                .headers()
                .get("allow")
                .unwrap()
                .to_str()
                .unwrap()
                .contains("VERSION-CONTROL")
        );
    }
}
