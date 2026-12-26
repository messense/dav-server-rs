//! Tests for a COPY or MOVE onto a collection that contains the source.

#[cfg(feature = "memfs")]
mod copymove_parent_tests {
    use dav_server::{DavHandler, body::Body, memfs::MemFs};
    use http::{Request, StatusCode};

    async fn status(server: &DavHandler, method: &str, path: &str, dest: &str) -> StatusCode {
        let mut request = Request::builder().method(method).uri(path);
        if !dest.is_empty() {
            request = request.header("Destination", dest);
        }
        let request = request.body(Body::empty()).unwrap();
        server.handle(request).await.status()
    }

    #[tokio::test]
    async fn source_is_kept() {
        let server = DavHandler::builder()
            .filesystem(MemFs::new())
            .build_handler();
        assert_eq!(
            status(&server, "MKCOL", "/docs", "").await,
            StatusCode::CREATED
        );
        assert_eq!(
            status(&server, "PUT", "/docs/a.txt", "").await,
            StatusCode::CREATED
        );

        for method in ["COPY", "MOVE"] {
            for dest in ["/docs", "/docs/", "/"] {
                let status = status(&server, method, "/docs/a.txt", dest).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{method} to {dest}");
            }
        }
        assert_eq!(
            status(&server, "GET", "/docs/a.txt", "").await,
            StatusCode::OK
        );
        let renamed = status(&server, "MOVE", "/docs/a.txt", "/docs/a").await;
        assert_eq!(renamed, StatusCode::CREATED);
    }
}
