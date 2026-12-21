//! Integration tests ensuring `DavHandler` + `LocalFs` cannot escape `basedir`.

#[cfg(feature = "localfs")]
mod path_traversal_tests {
    use std::path::{Path, PathBuf};

    use dav_server::{DavHandler, body::Body, fakels::FakeLs, localfs::LocalFs};
    use futures_util::StreamExt;
    use http::{Request, StatusCode};

    struct TempRoot {
        root: PathBuf,
        basedir: PathBuf,
        outside: PathBuf,
    }

    impl TempRoot {
        fn new(label: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "dav-server-traversal-{label}-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            let basedir = root.join("davroot");
            let outside = root.join("outside.txt");
            std::fs::create_dir_all(&basedir).unwrap();
            std::fs::write(&outside, "secret").unwrap();
            std::fs::write(basedir.join("inside.txt"), "inside").unwrap();
            Self {
                root,
                basedir,
                outside,
            }
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    async fn send(
        server: &DavHandler,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, String) {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        let req = builder.body(Body::from(body.to_string())).unwrap();
        let mut resp = server.handle(req).await;
        let status = resp.status();
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.body_mut().next().await {
            bytes.extend_from_slice(&chunk.unwrap());
        }
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    fn build_server(basedir: &Path, prefix: Option<&str>, case_insensitive: bool) -> DavHandler {
        let mut cfg = DavHandler::builder()
            .filesystem(LocalFs::new(basedir, true, case_insensitive, false))
            .locksystem(FakeLs::new());
        if let Some(p) = prefix {
            cfg = cfg.strip_prefix(p);
        }
        cfg.build_handler()
    }

    #[tokio::test]
    async fn strip_prefix_without_trailing_slash_cannot_escape_basedir() {
        let tmp = TempRoot::new("prefix");
        let server = build_server(&tmp.basedir, Some("/dav"), false);

        assert_eq!(
            send(&server, "GET", "/dav/inside.txt", &[], "").await,
            (StatusCode::OK, "inside".to_string())
        );

        let outside_str = tmp
            .outside
            .to_str()
            .unwrap()
            .replace('\\', "/")
            .replace(' ', "%20");
        let escape_uri = format!("/davx{outside_str}");

        let (status, body) = send(&server, "GET", &escape_uri, &[], "").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY, "body was: {body:?}");
        assert!(!body.contains("secret"));

        let (status, _) = send(&server, "PUT", &escape_uri, &[], "pwned").await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert_eq!(std::fs::read_to_string(&tmp.outside).unwrap(), "secret");
    }

    #[tokio::test]
    async fn backslash_and_drive_prefix_requests_are_rejected() {
        let tmp = TempRoot::new("winpaths");
        for case_insensitive in [false, true] {
            let server = build_server(&tmp.basedir, Some("/dav"), case_insensitive);

            for bad_uri in [
                "/dav/..%5coutside.txt",
                "/dav/..%5c..%5cWindows%5cwin.ini",
                "/dav/%5cWindows%5cwin.ini",
                "/dav/%5c%5cserver%5cshare%5cfile.txt",
                "/dav/C:%5coutside.txt",
                "/dav/C:/Windows/win.ini",
                "/dav/D:secret.txt",
            ] {
                let (status, body) = send(&server, "GET", bad_uri, &[], "").await;
                assert_eq!(
                    status,
                    StatusCode::BAD_REQUEST,
                    "GET {bad_uri} (case_insensitive={case_insensitive}) returned {status} {body:?}"
                );
            }

            let (status, _) = send(&server, "PUT", "/dav/..%5coutside.txt", &[], "pwned").await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let (status, _) = send(&server, "DELETE", "/dav/..%5coutside.txt", &[], "").await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let (status, _) = send(
                &server,
                "COPY",
                "/dav/inside.txt",
                &[("Destination", "http://example.com/dav/..%5coutside.txt")],
                "",
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);

            assert_eq!(std::fs::read_to_string(&tmp.outside).unwrap(), "secret");
        }
    }
}
