// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WebUI static asset serving
//!
//! Embeds the CSR (Client-Side Rendered) webui static files into the binary
//! at compile time via `rust-embed`. At runtime these files are served by the
//! Axum router as a fallback after the `/api/v1/` routes, so the REST API
//! remains reachable while the webui is served at the root path.
//!
//! ## Reserved prefixes
//!
//! A path under a reserved prefix (`/api/`, `/.well-known/`; see
//! [`RESERVED_PREFIXES`]) that neither a route nor a WebUI file answers is a
//! JSON `404` (`application/problem+json`), never the SPA's `index.html`
//! (`specs/REST-Service/API.md` § Reserved paths and the WebUI fallback,
//! decision Q105). Machine clients request those paths, and a `200
//! text/html` answer reads to them as a document that exists but does not
//! parse.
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
use serde_json::json;
use std::path::{Component, Path, PathBuf};
use tracing::info;

/// Environment variable that, when set, overrides the embedded assets with
/// a filesystem directory. Intended for webui development workflows.
pub const AH_WEBUI_DIR_ENV: &str = "AH_WEBUI_DIR";

/// Baseline browser policy for the embedded/local WebUI shell.
///
/// The generated CSR index currently contains a small inline hydration shim,
/// so `script-src` allows inline scripts. It deliberately does not allow
/// `unsafe-eval`, which keeps Electron from treating the page as an
/// eval-capable renderer.
const WEBUI_CONTENT_SECURITY_POLICY: &str = concat!(
    "default-src 'self'; ",
    "script-src 'self' 'unsafe-inline'; ",
    "style-src 'self' 'unsafe-inline'; ",
    "img-src 'self' data: blob:; ",
    "font-src 'self' data:; ",
    "connect-src 'self'; ",
    "media-src 'self' blob:; ",
    "object-src 'none'; ",
    "base-uri 'none'; ",
    "form-action 'self'; ",
    "frame-ancestors 'none'"
);

/// The installable app's web manifest (specs/Phone-PWA.md § The Manifest;
/// <https://www.w3.org/TR/appmanifest/>).
pub const PWA_MANIFEST_PATH: &str = "manifest.webmanifest";

/// The app's service worker (specs/Phone-PWA.md § The Service Worker). It
/// lives at the origin's root so its default scope is the whole app.
pub const SERVICE_WORKER_PATH: &str = "sw.js";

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
        Router::new().fallback(move |uri: Uri| serve_filesystem(dir_path.clone(), uri))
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

    let effective_path = normalize_webui_path(path);

    // Try to serve the requested file directly.
    if let Some(file) = WebUiAssets::get(effective_path) {
        return embedded_file_response(effective_path, &file);
    }

    if is_static_asset_request(path) {
        return not_found_response();
    }

    if is_reserved_request(path) {
        return reserved_not_found_response(uri.path());
    }

    // SPA fallback: serve index.html for paths that don't match a static file
    // so the client-side router can handle the route.
    if let Some(index) = WebUiAssets::get("index.html") {
        return embedded_file_response("index.html", &index);
    }

    not_found_response()
}

/// Serve a file from an `AH_WEBUI_DIR` override directory.
///
/// The Solid/Vinxi client runtime requests dynamic chunks under
/// `/_build/assets/...`, while the CSR output directory stores those files
/// under `assets/...`. Normalize that prefix before disk lookup so the runtime
/// and package layout stay compatible.
async fn serve_filesystem(root: PathBuf, uri: Uri) -> impl IntoResponse {
    let raw_path = uri.path().trim_start_matches('/');
    let normalized = normalize_webui_path(raw_path);

    match safe_join(&root, normalized) {
        Some(file_path) => match tokio::fs::read(&file_path).await {
            Ok(contents) => return file_response(normalized, contents),
            Err(_) if is_static_asset_request(raw_path) => return not_found_response(),
            Err(_) => {}
        },
        None => return not_found_response(),
    }

    if is_reserved_request(raw_path) {
        return reserved_not_found_response(uri.path());
    }

    let index_path = root.join("index.html");
    match tokio::fs::read(&index_path).await {
        Ok(contents) => file_response("index.html", contents),
        Err(_) => not_found_response(),
    }
}

fn normalize_webui_path(path: &str) -> &str {
    let path = if path.is_empty() { "index.html" } else { path };
    path.strip_prefix("_build/").unwrap_or(path)
}

fn is_static_asset_request(path: &str) -> bool {
    let path = path.trim_start_matches('/');
    path.starts_with("assets/")
        || path.starts_with("_build/")
        || matches!(
            path,
            "manifest.js"
                | "manifest.json"
                | "site.webmanifest"
                | "favicon.ico"
                | PWA_MANIFEST_PATH
                | SERVICE_WORKER_PATH
        )
}

/// The path prefixes (without the leading `/`) the SPA fallback never
/// answers (decision Q105): the REST API, and the well-known URIs of RFC 8615
/// (<https://www.rfc-editor.org/rfc/rfc8615>), such as
/// `/.well-known/agent-harbor/*`.
pub const RESERVED_PREFIXES: &[&str] = &["api", ".well-known"];

/// Whether `path` (with or without its leading `/`) is a reserved prefix or
/// lies under one ([`RESERVED_PREFIXES`]).
pub fn is_reserved_request(path: &str) -> bool {
    let path = path.trim_start_matches('/');
    RESERVED_PREFIXES.iter().any(|prefix| {
        path == *prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
    })
}

fn safe_join(root: &Path, rel: &str) -> Option<PathBuf> {
    let mut path = PathBuf::from(root);
    for component in Path::new(rel).components() {
        match component {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some(path)
}

/// Build an HTTP response from an embedded file, setting the appropriate
/// Content-Type header based on the file extension.
fn embedded_file_response(path: &str, file: &rust_embed::EmbeddedFile) -> Response<Body> {
    file_response(path, file.data.clone())
}

fn file_response(path: &str, data: impl Into<Body>) -> Response<Body> {
    let content_type = if path == PWA_MANIFEST_PATH {
        // The media type the manifest spec registers, stated explicitly
        // rather than left to `mime_guess`'s table.
        HeaderValue::from_static("application/manifest+json")
    } else {
        let mime = mime_guess::from_path(path).first_or_octet_stream();
        HeaderValue::from_str(mime.as_ref())
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"))
    };
    let mut builder = webui_security_headers(Response::builder())
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type);
    if path == SERVICE_WORKER_PATH {
        // The browser checks the worker for updates on navigation; no-cache
        // makes every check revalidate, so a new bundle's worker is found at
        // once (<https://www.w3.org/TR/service-workers/#update-algorithm>).
        // Service-Worker-Allowed states the scope the worker may claim.
        builder = builder
            .header(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"))
            .header("service-worker-allowed", HeaderValue::from_static("/"));
    }
    builder.body(data.into()).expect("valid response")
}

/// Handler returned when no webui assets are available at all.
async fn no_assets_handler(uri: Uri) -> impl IntoResponse {
    if is_reserved_request(uri.path()) {
        return reserved_not_found_response(uri.path());
    }

    html_response(StatusCode::NOT_FOUND, NO_ASSETS_HTML)
}

/// Build a generic 404 response.
fn not_found_response() -> Response<Body> {
    html_response(StatusCode::NOT_FOUND, NOT_FOUND_HTML)
}

/// The JSON `404` of a reserved path that no route and no WebUI file
/// answers (decision Q105).
fn reserved_not_found_response(path: &str) -> Response<Body> {
    let segment = path.trim_start_matches('/').split('/').next().unwrap_or_default();
    let detail = if segment == "api" {
        "API route not found"
    } else {
        "well-known resource not found on this server"
    };
    let body = json!({
        "type": "about:blank",
        "title": "Not Found",
        "status": StatusCode::NOT_FOUND.as_u16(),
        "detail": detail,
        "instance": path,
    })
    .to_string();

    webui_security_headers(Response::builder())
        .status(StatusCode::NOT_FOUND)
        .header(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        )
        .body(Body::from(body))
        .expect("valid response")
}

fn html_response(status: StatusCode, body: &'static str) -> Response<Body> {
    webui_security_headers(Response::builder())
        .status(status)
        .header(header::CONTENT_TYPE, HeaderValue::from_static("text/html"))
        .body(Body::from(body))
        .expect("valid response")
}

fn webui_security_headers(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder
        .header(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(WEBUI_CONTENT_SECURITY_POLICY),
        )
        .header(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        )
        .header(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"))
        .header("referrer-policy", HeaderValue::from_static("same-origin"))
        .header(
            "permissions-policy",
            // specs/Phone-PWA.md § Security: the hub's own pages may use the
            // microphone (voice input, calls, rough notes); frames from other
            // origins may not, and the camera and geolocation stay off.
            HeaderValue::from_static("camera=(), microphone=(self), geolocation=()"),
        )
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
    use tokio::sync::Mutex;
    use tower::ServiceExt;
    use uuid::Uuid;

    static ENV_LOCK: Mutex<()> = Mutex::const_new(());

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

    fn assert_webui_security_headers(response: &Response<Body>) {
        let csp = response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert!(
            csp.contains("default-src 'self'"),
            "webui response must set a self-only default-src, got {csp}"
        );
        assert!(
            !csp.contains("unsafe-eval"),
            "webui CSP must not allow unsafe-eval, got {csp}"
        );
        assert_eq!(
            response.headers().get(header::X_CONTENT_TYPE_OPTIONS),
            Some(&HeaderValue::from_static("nosniff"))
        );
        assert_eq!(
            response.headers().get(header::X_FRAME_OPTIONS),
            Some(&HeaderValue::from_static("DENY"))
        );
        assert_eq!(
            response.headers().get("referrer-policy"),
            Some(&HeaderValue::from_static("same-origin"))
        );
        // specs/Phone-PWA.md § Security: the hub's own pages may ask for the
        // microphone (voice input, calls, rough notes); embedded frames,
        // the camera and geolocation stay off.
        assert_eq!(
            response.headers().get("permissions-policy"),
            Some(&HeaderValue::from_static(
                "camera=(), microphone=(self), geolocation=()"
            ))
        );
    }

    /// When no embedded assets exist and `AH_WEBUI_DIR` is not set, the
    /// fallback handler should return a helpful "not available" page.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_no_assets_returns_helpful_html() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = ENV_LOCK.lock().await;
        let mut log = TestLog::new("no_assets_returns_helpful_html");

        // Ensure the env var is not set for this test.
        std::env::remove_var(AH_WEBUI_DIR_ENV);

        let router = webui_router();
        let request = Request::builder().uri("/").body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();

        let status = response.status();
        log.record(&format!("status: {}", status));
        assert_webui_security_headers(&response);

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

        let request = Request::builder()
            .uri("/api/v1/definitely-missing")
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_webui_security_headers(&response);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/problem+json"))
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_json: serde_json::Value =
            serde_json::from_slice(&body).expect("API fallback body should be JSON");
        log.record(&format!("api fallback body: {}", body_json));
        assert_eq!(body_json["instance"], "/api/v1/definitely-missing");

        // Decision Q105: a well-known path is reserved the same way, with
        // the embedded assets or without any.
        let path = "/.well-known/agent-harbor/proxy-ca.json";
        let request = Request::builder().uri(path).body(Body::empty()).unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/problem+json"))
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_json: serde_json::Value =
            serde_json::from_slice(&body).expect("well-known fallback body should be JSON");
        log.record(&format!("well-known fallback body: {}", body_json));
        assert_eq!(body_json["instance"], path);
    }

    /// The reserved prefixes match whole path segments only.
    #[test]
    #[serial_test::parallel(env)]
    fn reserved_prefixes_match_whole_segments() {
        for reserved in [
            "/api",
            "/api/",
            "/api/v1/x",
            "//api/v1/x",
            "/.well-known",
            "/.well-known/",
            "/.well-known/agent-harbor/proxy-ca.json",
            "//.well-known/agent-harbor/proxy-ca.json",
            "api/v1",
        ] {
            assert!(is_reserved_request(reserved), "{reserved}");
        }
        for spa in [
            "/",
            "/apiary",
            "/apis/x",
            "/.well-knownish",
            "/sessions/api",
            // Matched as sent, case-sensitive and not percent-decoded, as the
            // API routes are matched.
            "/API/v1/x",
            "/%2Ewell-known/x",
        ] {
            assert!(!is_reserved_request(spa), "{spa}");
        }
    }

    /// Verify that the `AH_WEBUI_DIR` override serves files from the
    /// filesystem instead of the embedded assets.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_webui_dir_override_serves_from_filesystem() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = ENV_LOCK.lock().await;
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
        assert_webui_security_headers(&response);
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
        assert_webui_security_headers(&response);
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
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_webui_security_headers(&response);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8_lossy(&body);
        log.record(&format!("spa fallback body: {}", body_str));
        assert!(
            body_str.contains("override works"),
            "SPA fallback should serve index.html, got: {}",
            body_str
        );

        // Unknown API paths must not be hidden by the SPA fallback: REST
        // clients should see a JSON 404 instead of a successful HTML page.
        let request = Request::builder().uri("/api/v1/unknown-route").body(Body::empty()).unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_webui_security_headers(&response);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/problem+json"))
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_json: serde_json::Value =
            serde_json::from_slice(&body).expect("API fallback body should be JSON");
        log.record(&format!("api fallback body: {}", body_json));
        assert_eq!(body_json["title"], "Not Found");
        assert_eq!(body_json["status"], 404);
        assert_eq!(body_json["instance"], "/api/v1/unknown-route");

        // Clean up the env var so it doesn't leak into other tests.
        std::env::remove_var(AH_WEBUI_DIR_ENV);
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_webui_dir_override_serves_vinxi_build_assets() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = ENV_LOCK.lock().await;
        let mut log = TestLog::new("webui_dir_override_vinxi_assets");

        let tmp = tempfile::tempdir().expect("create tempdir");
        std::fs::write(tmp.path().join("index.html"), "<html>spa</html>")
            .expect("write index.html");
        std::fs::create_dir_all(tmp.path().join("assets")).expect("create assets dir");
        std::fs::write(
            tmp.path().join("assets/app.js"),
            "export const ok = true;\n",
        )
        .expect("write app.js");

        std::env::set_var(AH_WEBUI_DIR_ENV, tmp.path().to_str().unwrap());

        let router = webui_router();
        let request = Request::builder().uri("/_build/assets/app.js").body(Body::empty()).unwrap();
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        log.record(&format!("content-type: {content_type}"));
        assert!(
            content_type.contains("javascript"),
            "expected JavaScript content type, got {content_type}"
        );
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body_str = String::from_utf8_lossy(&body);
        log.record(&format!("body: {body_str}"));
        assert!(body_str.contains("ok = true"));

        std::env::remove_var(AH_WEBUI_DIR_ENV);
    }

    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_webui_dir_override_missing_build_asset_returns_404() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = ENV_LOCK.lock().await;
        let mut log = TestLog::new("webui_dir_override_missing_build_asset");

        let tmp = tempfile::tempdir().expect("create tempdir");
        std::fs::write(tmp.path().join("index.html"), "<html>spa</html>")
            .expect("write index.html");
        std::env::set_var(AH_WEBUI_DIR_ENV, tmp.path().to_str().unwrap());

        let router = webui_router();
        let request =
            Request::builder().uri("/_build/assets/missing.js").body(Body::empty()).unwrap();
        let response = router.oneshot(request).await.unwrap();
        log.record(&format!("status: {}", response.status()));
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_webui_security_headers(&response);

        std::env::remove_var(AH_WEBUI_DIR_ENV);
    }

    /// specs/Phone-PWA.md § The Manifest and § The Service Worker: the web
    /// app manifest is served as `application/manifest+json`, and the
    /// service worker is revalidated on every update check
    /// (`Cache-Control: no-cache`) and may control the whole origin
    /// (`Service-Worker-Allowed: /`).
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_pwa_manifest_and_service_worker_headers() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = ENV_LOCK.lock().await;
        let mut log = TestLog::new("pwa_manifest_and_service_worker_headers");

        let tmp = tempfile::tempdir().expect("create tempdir");
        std::fs::write(tmp.path().join("index.html"), "<html>spa</html>")
            .expect("write index.html");
        std::fs::write(
            tmp.path().join("manifest.webmanifest"),
            r#"{"name":"Agent Harbor","start_url":"/"}"#,
        )
        .expect("write manifest");
        std::fs::write(
            tmp.path().join("sw.js"),
            "self.addEventListener('push', () => {});\n",
        )
        .expect("write sw.js");
        std::env::set_var(AH_WEBUI_DIR_ENV, tmp.path().to_str().unwrap());

        let router = webui_router();

        let response = router
            .clone()
            .oneshot(Request::builder().uri("/manifest.webmanifest").body(Body::empty()).unwrap())
            .await
            .unwrap();
        log.record(&format!("manifest headers: {:?}", response.headers()));
        assert_eq!(response.status(), StatusCode::OK);
        assert_webui_security_headers(&response);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&HeaderValue::from_static("application/manifest+json"))
        );

        let response = router
            .clone()
            .oneshot(Request::builder().uri("/sw.js").body(Body::empty()).unwrap())
            .await
            .unwrap();
        log.record(&format!("sw headers: {:?}", response.headers()));
        assert_eq!(response.status(), StatusCode::OK);
        assert_webui_security_headers(&response);
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert!(
            content_type.contains("javascript"),
            "a service worker must be served as JavaScript, got {content_type}"
        );
        assert_eq!(
            response.headers().get(header::CACHE_CONTROL),
            Some(&HeaderValue::from_static("no-cache"))
        );
        assert_eq!(
            response.headers().get("service-worker-allowed"),
            Some(&HeaderValue::from_static("/"))
        );

        std::env::remove_var(AH_WEBUI_DIR_ENV);
    }

    /// A missing `/sw.js` or `/manifest.webmanifest` is a 404, never the
    /// SPA's `index.html`: a browser registering the worker or parsing the
    /// manifest would otherwise receive an HTML document.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_missing_pwa_files_are_404_not_index() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _env_guard = ENV_LOCK.lock().await;
        let mut log = TestLog::new("missing_pwa_files_are_404");

        let tmp = tempfile::tempdir().expect("create tempdir");
        std::fs::write(tmp.path().join("index.html"), "<html>spa</html>")
            .expect("write index.html");
        std::env::set_var(AH_WEBUI_DIR_ENV, tmp.path().to_str().unwrap());

        let router = webui_router();
        for path in ["/sw.js", "/manifest.webmanifest"] {
            let response = router
                .clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            log.record(&format!("{path}: {}", response.status()));
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
            assert_webui_security_headers(&response);
        }
        // The positive control: an unknown client route still gets the SPA.
        let response = router
            .clone()
            .oneshot(Request::builder().uri("/notes/new").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);

        std::env::remove_var(AH_WEBUI_DIR_ENV);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_normalize_webui_path_maps_vinxi_build_prefix() {
        assert_eq!(
            normalize_webui_path("_build/assets/runtime.js"),
            "assets/runtime.js"
        );
        assert_eq!(
            normalize_webui_path("assets/runtime.js"),
            "assets/runtime.js"
        );
        assert_eq!(normalize_webui_path(""), "index.html");
    }

    /// Verify that `has_embedded_assets()` returns a boolean without panicking,
    /// regardless of whether the webui has been built.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn test_embedded_asset_iteration_is_safe() {
        let mut log = TestLog::new("embedded_asset_iteration");
        let count = WebUiAssets::iter().count();
        log.record(&format!("embedded asset count: {}", count));
        // Zero is fine when webui isn't built; any positive count means we have
        // embedded assets.
    }
}
