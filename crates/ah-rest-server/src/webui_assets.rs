// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebUI static asset serving
//!
//! Embeds the CSR (Client-Side Rendered) webui static files into the binary
//! at compile time via `rust-embed`. At runtime these files are served by the
//! Axum router as a fallback after the `/api/v1/` routes, so the REST API
//! remains reachable while the webui is served at the root path.
//!
//! ## Development override
//!
//! Set the `AH_WEBUI_DIR` environment variable to a filesystem path to serve
//! files from disk instead of the embedded assets. This is useful during webui
//! development where a live-reload workflow is preferred:
//!
//! ```bash
//! AH_WEBUI_DIR=./webui/app/dist/client cargo run -- webui
//! ```
//!
//! ## Build integration
//!
//! The embedded directory (`webui/app/dist/client/`) is produced by the CSR
//! build script at `webui/app/scripts/build-csr.sh`. When the directory does
//! not exist at compile time (e.g. in a pure Rust CI job), the embed is empty
//! and the server will return a helpful 404 page instead.

use axum::{
    Router,
    body::Body,
    http::{HeaderValue, Response, StatusCode, Uri, header},
    response::IntoResponse,
};
use rust_embed::Embed;
use std::path::PathBuf;
use tower_http::services::ServeDir;
use tracing::info;

/// Environment variable that, when set, overrides the embedded assets with
/// a filesystem directory. Intended for webui development workflows.
pub const AH_WEBUI_DIR_ENV: &str = "AH_WEBUI_DIR";

/// Embedded webui static assets.
///
/// The `folder` path is relative to the `ah-rest-server` crate root
/// (i.e. `crates/ah-rest-server/`). `allow_missing` ensures compilation
/// succeeds even when the webui has not been built yet.
#[derive(Embed)]
#[folder = "../../webui/app/dist/client/"]
#[allow_missing = true]
struct WebUiAssets;

/// Returns `true` when there is at least one embedded asset available.
///
/// This will be `false` when the crate was compiled without the
/// `webui/app/dist/client/` directory present.
pub fn has_embedded_assets() -> bool {
    // `iter()` yields all embedded file paths; checking the first is sufficient.
    WebUiAssets::iter().next().is_some()
}

/// Build an Axum router that serves the webui static files.
///
/// The returned router is intended to be merged as a **fallback** on the main
/// application router so that `/api/v1/` routes take precedence.
///
/// When `AH_WEBUI_DIR` is set, files are served from that directory via
/// `tower_http::services::ServeDir`. Otherwise the compile-time embedded
/// assets are used.
pub fn webui_router() -> Router {
    if let Ok(dir) = std::env::var(AH_WEBUI_DIR_ENV) {
        let dir_path = PathBuf::from(&dir);
        info!(
            path = %dir_path.display(),
            "Serving webui from filesystem (AH_WEBUI_DIR override)"
        );
        // ServeDir serves files from the filesystem and automatically handles
        // index.html for directory requests. We use `fallback` to serve
        // index.html for client-side routing (SPA behaviour).
        let serve_dir = ServeDir::new(&dir_path).append_index_html_on_directories(true).fallback(
            tower::service_fn(move |_req: axum::http::Request<Body>| {
                let dir = dir_path.clone();
                async move {
                    // For SPA client-side routing: if the requested file does not
                    // exist, serve index.html so the client-side router can handle
                    // the path.
                    let index_path = dir.join("index.html");
                    match tokio::fs::read(&index_path).await {
                        Ok(contents) => Ok(Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, HeaderValue::from_static("text/html"))
                            .body(Body::from(contents))
                            .expect("valid response")),
                        Err(_) => Ok(not_found_response()),
                    }
                }
            }),
        );

        Router::new().fallback_service(serve_dir)
    } else if has_embedded_assets() {
        info!("Serving webui from embedded assets");
        Router::new().fallback(serve_embedded)
    } else {
        info!("No webui assets available (neither embedded nor AH_WEBUI_DIR set)");
        Router::new().fallback(no_assets_handler)
    }
}

/// Axum handler that serves a file from the compile-time embedded assets.
///
/// Requests to `/` are rewritten to `/index.html`. Unknown paths that do not
/// map to an embedded file are served `index.html` as well (SPA fallback).
/// Content-Type is inferred from the file extension via `mime_guess`.
async fn serve_embedded(uri: Uri) -> impl IntoResponse {
    let path = uri.path().trim_start_matches('/');

    // Determine the effective path: empty or root maps to index.html.
    let effective_path = if path.is_empty() { "index.html" } else { path };

    // Try to serve the requested file directly.
    if let Some(file) = WebUiAssets::get(effective_path) {
        return embedded_file_response(effective_path, &file);
    }

    // SPA fallback: serve index.html for paths that don't match a static file
    // so the client-side router can handle the route.
    if let Some(index) = WebUiAssets::get("index.html") {
        return embedded_file_response("index.html", &index);
    }

    not_found_response()
}

/// Build an HTTP response from an embedded file, setting the appropriate
/// Content-Type header based on the file extension.
fn embedded_file_response(path: &str, file: &rust_embed::EmbeddedFile) -> Response<Body> {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    Response::builder()
        .status(StatusCode::OK)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_str(mime.as_ref())
                .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
        )
        .body(Body::from(file.data.clone()))
        .expect("valid response")
}

/// Handler returned when no webui assets are available at all.
async fn no_assets_handler() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        [(header::CONTENT_TYPE, "text/html")],
        NO_ASSETS_HTML,
    )
}

/// Build a generic 404 response.
fn not_found_response() -> Response<Body> {
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("text/html"))
        .body(Body::from(NOT_FOUND_HTML))
        .expect("valid response")
}

/// HTML served when the webui has not been built and no `AH_WEBUI_DIR` is set.
const NO_ASSETS_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>Agent Harbor</title></head>
<body>
  <h1>WebUI not available</h1>
  <p>The webui assets have not been embedded in this build.</p>
  <p>To serve from a local build, set the <code>AH_WEBUI_DIR</code>
     environment variable to the <code>webui/app/dist/client/</code>
     directory.</p>
</body>
</html>
"#;

/// Generic 404 HTML (file not found within an otherwise available webui).
const NOT_FOUND_HTML: &str = r#"<!DOCTYPE html>
<html lang="en">
<head><meta charset="utf-8"><title>Not Found</title></head>
<body><h1>404 &mdash; Not Found</h1></body>
</html>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use axum::http::Request;
    use std::{
        fs::{File, metadata},
        io::Write as IoWrite,
        path::PathBuf,
    };
    use tower::ServiceExt;
    use uuid::Uuid;

    /// Per-test log file that prints its path on failure so developers can
    /// inspect detailed output without flooding the console.
    struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!("ah-webui-assets-{}-{}.log", name, Uuid::new_v4()));
            let file = File::create(&path).expect("create log file");
            Self { path, file }
        }

        fn record(&mut self, msg: &str) {
            writeln!(self.file, "{}", msg).expect("write log line");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                if let Ok(meta) = metadata(&self.path) {
                    tracing::info!(
                        "test log available at {} ({} bytes)",
                        self.path.display(),
                        meta.len()
                    );
                } else {
                    tracing::info!("test log available at {}", self.path.display());
                }
            }
        }
    }

    /// When no embedded assets exist and `AH_WEBUI_DIR` is not set, the
    /// fallback handler should return a helpful "not available" page.
    #[tokio::test]
    async fn test_no_assets_returns_helpful_html() {
        let mut log = TestLog::new("no_assets_returns_helpful_html");

        // Ensure the env var is not set for this test.
        std::env::remove_var(AH_WEBUI_DIR_ENV);

        let router = webui_router();
        let request = Request::builder().uri("/").body(Body::empty()).unwrap();
        let response = router.oneshot(request).await.unwrap();

        let status = response.status();
        log.record(&format!("status: {}", status));

        let body_bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8_lossy(&body_bytes);
        log.record(&format!("body length: {}", body.len()));

        if has_embedded_assets() {
            // If embedded assets happen to exist (e.g. a full build), we get
            // a 200 with the actual index.html.
            assert_eq!(status, StatusCode::OK);
        } else {
            // The common CI case: no assets built, expect the helpful message.
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert!(
                body.contains("AH_WEBUI_DIR"),
                "expected hint about AH_WEBUI_DIR in: {}",
                body
            );
        }
    }

    /// Verify that the `AH_WEBUI_DIR` override serves files from the
    /// filesystem instead of the embedded assets.
    #[tokio::test]
    async fn test_webui_dir_override_serves_from_filesystem() {
        let mut log = TestLog::new("webui_dir_override");

        let tmp = tempfile::tempdir().expect("create tempdir");
        let index_content = "<html><body>override works</body></html>";
        let index_path = tmp.path().join("index.html");
        std::fs::write(&index_path, index_content).expect("write index.html");

        // Also create a nested asset to verify deep paths work.
        std::fs::create_dir_all(tmp.path().join("assets")).expect("create assets dir");
        let css_content = "body { color: red; }";
        std::fs::write(tmp.path().join("assets/style.css"), css_content).expect("write style.css");

        log.record(&format!("tmp dir: {}", tmp.path().display()));

        // Set the override env var.
        std::env::set_var(AH_WEBUI_DIR_ENV, tmp.path().to_str().unwrap());

        let router = webui_router();

        // Test root path serves index.html
        let request = Request::builder().uri("/").body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8_lossy(&body);
        log.record(&format!("root body: {}", body_str));
        assert!(
            body_str.contains("override works"),
            "expected override content, got: {}",
            body_str
        );

        // Test nested asset path
        let request = Request::builder().uri("/assets/style.css").body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8_lossy(&body);
        log.record(&format!("css body: {}", body_str));
        assert!(
            body_str.contains("color: red"),
            "expected CSS content, got: {}",
            body_str
        );

        // Test SPA fallback: unknown path should serve index.html
        let request = Request::builder().uri("/some/client/route").body(Body::empty()).unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8_lossy(&body);
        log.record(&format!("spa fallback body: {}", body_str));
        assert!(
            body_str.contains("override works"),
            "SPA fallback should serve index.html, got: {}",
            body_str
        );

        // Clean up the env var so it doesn't leak into other tests.
        std::env::remove_var(AH_WEBUI_DIR_ENV);
    }

    /// Verify that `has_embedded_assets()` returns a boolean without panicking,
    /// regardless of whether the webui has been built.
    #[test]
    fn test_has_embedded_assets_does_not_panic() {
        let mut log = TestLog::new("has_embedded_assets");
        let result = has_embedded_assets();
        log.record(&format!("has_embedded_assets: {}", result));
        // We just verify it doesn't panic. The actual value depends on whether
        // the webui has been built.
    }

    /// Verify that the embedded asset struct compiles and iterates without
    /// errors even when the folder is missing.
    #[test]
    fn test_embedded_asset_iteration_is_safe() {
        let mut log = TestLog::new("embedded_asset_iteration");
        let count = WebUiAssets::iter().count();
        log.record(&format!("embedded asset count: {}", count));
        // Zero is fine when webui isn't built; any positive count means we have
        // embedded assets.
    }
}
