# dav-server-rs

[![Apache-2.0 licensed](https://img.shields.io/badge/license-Apache2.0-blue.svg)](https://www.apache.org/licenses/LICENSE-2.0.txt)
[![Crates.io](https://img.shields.io/crates/v/dav-server.svg)](https://crates.io/crates/dav-server)
[![docs.rs](https://docs.rs/dav-server/badge.svg)](https://docs.rs/dav-server)

A fork of the [webdav-handler-rs](https://github.com/miquels/webdav-handler-rs) project.

### Generic async HTTP/Webdav handler

[`Webdav`] (RFC4918) is defined as
HTTP (GET/HEAD/PUT/DELETE) plus a bunch of extension methods (PROPFIND, etc).
These extension methods are used to manage collections (like unix directories),
get information on collections (like unix `ls` or `readdir`), rename and
copy items, lock/unlock items, etc.

A `handler` is a piece of code that takes a `http::Request`, processes it in some
way, and then generates a `http::Response`. This library is a `handler` that maps
the HTTP/Webdav protocol to the filesystem. Or actually, "a" filesystem. Included
is an adapter for the local filesystem (`localfs`), and an adapter for an
in-memory filesystem (`memfs`).

So this library can be used as a handler with HTTP servers like [hyper],
[warp], [actix-web], etc. Either as a correct and complete HTTP handler for
files (GET/HEAD) or as a handler for the entire Webdav protocol. In the latter case, you can
mount it as a remote filesystem: Linux, Windows, macOS can all mount Webdav filesystems.

### Backend interfaces.

The backend interfaces are similar to the ones from the Go `x/net/webdav package`:

- the library contains a [HTTP handler][DavHandler].
- you supply a [filesystem][DavFileSystem] for backend storage, which can optionally
  implement reading/writing [DAV properties][DavProp]. If the file system requires
  authorization, implement a [special trait][GuardedFileSystem].
- you can supply a [locksystem][DavLockSystem] that handles webdav locks.

The handler in this library works with the standard http types
from the `http` and `http_body` crates. That means that you can use it
straight away with http libraries / frameworks that also work with
those types, like hyper. Compatibility modules for [actix-web][actix-compat]
and [warp][warp-compat] are also provided.

### Implemented standards.

Currently [passes the "basic", "copymove", "props", "locks" and "http"
checks][README_litmus] of the Webdav Litmus Test testsuite. That's all of the base
[RFC4918] webdav specification.

- In most implementations "proppatch" is not needed. If you do need it then specify the "proppatch" feature, otherwise only specify the features you need. The "proppatch" feature is on by default.

The litmus test suite also has tests for RFC3744 "acl" and "principal".
Principal metadata and principal-related properties are supported. A guarded
filesystem can opt into the ACL method and ACL properties by implementing the
ACL hooks and reporting `supports_acl()`, or by wrapping a filesystem with
`GuardedFileSystemWrapper` and a `GuardedFileSystemHooks` implementation. It must
provide stored ACLs and effective per-user privileges; it may also provide ACL
restrictions, inherited ACLs, and principal collections. Principal resources
expose alternate URI and group membership properties. The handler enforces core
ACL restrictions, checks privileges for core operations, and emits RFC-style
privilege errors.
Handlers exist for all four RFC 3744 principal reports:
`acl-principal-prop-set`, `principal-match`, `principal-property-search`, and
`principal-search-property-set`. The first uses internal PROPFIND requests;
the other three use backend hooks to match principals and advertise searchable
properties. Backend-specific ACL conflict checks and principal validation
remain backend-dependent, so RFC3744 coverage is partial.

A guarded filesystem can also opt into core DeltaV version-control operations
by implementing the version hooks and reporting `supports_versioning()`.
`VERSION-CONTROL`, `CHECKOUT`, `CHECKIN` and `UNCHECKOUT` preserve the working
resource URL while the backend exposes immutable version URLs. The
`expand-property` REPORT expands same-authority local DAV links. RFC3253 coverage
remains partial; the `version-tree` report returns version names, comments,
creator names, timestamps, resource types, history links, and version
relationships, but workspaces, activities, baselines, and the complete report
set are not implemented.
RFC5842 "bind" is also not supported.

The relevant parts of the HTTP RFCs are also implemented, such as the
preconditions (If-Match, If-None-Match, If-Modified-Since, If-Unmodified-Since,
If-Range), partial transfers (Range).

Also implemented is `partial PUT`, for which there are currently two
non-standard ways to do it: [`PUT` with the `Content-Range` header][PUT],
which is what Apache's `mod_dav` implements, and [`PATCH` with the `X-Update-Range`
header][PATCH] from `SabreDav`.

The ownCloud/Nextcloud `X-OC-MTime` and `X-OC-CTime` request headers are
honored on `PUT` and `MKCOL` so sync clients can preserve original
modification and creation times. When the filesystem backend accepts a
timestamp, the response includes `X-OC-MTime: accepted` and/or
`X-OC-CTime: accepted`. Timestamps are Unix seconds; a fractional part, as
sent by the Nextcloud iOS app, is accepted and truncated. A malformed
timestamp yields `400 Bad Request`.

`PROPPATCH` of Windows Explorer's `Win32LastModifiedTime` is applied via
the same `set_modified` backend. The 207 still reports 200 for that
property so the Windows client keeps working; a malformed value is 409.

### Backends.

Included are two filesystems:

- [`LocalFs`]: serves a directory on the local filesystem
- [`MemFs`]: ephemeral in-memory filesystem. supports DAV properties.

You're able to implement custom filesystem adapter:

- [`DavFileSystem`][DavFileSystem]: without authorization.
- [`GuardedFileSystem`][GuardedFileSystem]: when access control is required.

Also included are two locksystems:

- [`MemLs`]: ephemeral in-memory locksystem.
- [`FakeLs`]: fake locksystem. just enough LOCK/UNLOCK support for macOS/Windows.

External filesystems:

- [`OpendalFs`](https://github.com/apache/opendal/tree/main/integrations/dav-server): serves different storage services via [opendal](https://github.com/apache/opendal)

### Example.

Example server using [hyper] that serves the /tmp directory in r/w mode. You should be
able to mount this network share from Linux, macOS and Windows. [Examples][examples]
for other frameworks are also available.

```rust
use std::{convert::Infallible, net::SocketAddr};
use hyper::{server::conn::http1, service::service_fn};
use hyper_util::rt::TokioIo;
use tokio::net::TcpListener;
use dav_server::{fakels::FakeLs, localfs::LocalFs, DavHandler};

#[tokio::main]
async fn main() {
    let dir = "/tmp";
    let addr: SocketAddr = ([127, 0, 0, 1], 4918).into();

    let dav_server = DavHandler::builder()
        .filesystem(LocalFs::new(dir, false, false, false))
        .locksystem(FakeLs::new())
        .build_handler();

    let listener = TcpListener::bind(addr).await.unwrap();

    println!("Listening {addr}");

    // We start a loop to continuously accept incoming connections
    loop {
        let (stream, _) = listener.accept().await.unwrap();
        let dav_server = dav_server.clone();

        // Use an adapter to access something implementing `tokio::io` traits as if they implement
        // `hyper::rt` IO traits.
        let io = TokioIo::new(stream);

        // Spawn a tokio task to serve multiple connections concurrently
        tokio::task::spawn(async move {
            // Finally, we bind the incoming connection to our `hello` service
            if let Err(err) = http1::Builder::new()
                // `service_fn` converts our function in a `Service`
                .serve_connection(
                    io,
                    service_fn({
                        move |req| {
                            let dav_server = dav_server.clone();
                            async move { Ok::<_, Infallible>(dav_server.handle(req).await) }
                        }
                    }),
                )
                .await
            {
                eprintln!("Failed serving: {err:?}");
            }
        });
    }
}
```

[DavHandler]: https://docs.rs/dav-server/latest/dav_server/struct.DavHandler.html
[DavFileSystem]: https://docs.rs/dav-server/latest/dav_server/fs/index.html
[GuardedFileSystem]: https://docs.rs/dav-server/latest/dav_server/fs/trait.GuardedFileSystem.html
[DavLockSystem]: https://docs.rs/dav-server/latest/dav_server/ls/index.html
[DavProp]: https://docs.rs/dav-server/latest/dav_server/fs/struct.DavProp.html
[`WebDav`]: https://tools.ietf.org/html/rfc4918
[RFC4918]: https://tools.ietf.org/html/rfc4918
[`MemLs`]: https://docs.rs/dav-server/latest/dav_server/memls/index.html
[`MemFs`]: https://docs.rs/dav-server/latest/dav_server/memfs/index.html
[`LocalFs`]: https://docs.rs/dav-server/latest/dav_server/localfs/index.html
[`FakeLs`]: https://docs.rs/dav-server/latest/dav_server/fakels/index.html
[actix-compat]: https://docs.rs/dav-server/latest/dav_server/actix/index.html
[warp-compat]: https://docs.rs/dav-server/latest/dav_server/warp/index.html
[README_litmus]: https://github.com/messense/dav-server-rs/blob/main/README.litmus-test.md
[examples]: https://github.com/messense/dav-server-rs/tree/main/examples/
[PUT]: https://github.com/messense/dav-server-rs/tree/main/doc/Apache-PUT-with-Content-Range.md
[PATCH]: https://github.com/messense/dav-server-rs/tree/main/doc/SABREDAV-partialupdate.md
[hyper]: https://hyper.rs/
[warp]: https://crates.io/crates/warp
[actix-web]: https://actix.rs/

### Building.

This crate uses std::future::Future and async/await, so it only works with Rust 1.39 and up.

### Testing.

```
RUST_LOG=dav_server=debug cargo run --example sample-litmus-server
```

This will start a server on port 4918, serving an in-memory filesystem.
For other options, run `cargo run --example sample-litmus-server -- --help`

### Copyright and License.

 * © 2018, 2019, 2020 XS4ALL Internet bv
 * © 2018, 2019, 2020 Miquel van Smoorenburg
 * © 2021 - 2023 Messense Lv
 * [Apache License, Version 2.0](http://www.apache.org/licenses/LICENSE-2.0)
