// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plugin-Framework **viewer→tenant server authorization** (the "client sends +
//! server authorizes" model): the per-tenant plugin SSE/POST routes bind the
//! effective tenant to the AUTHENTICATED viewer's session, so a client cannot
//! reach another tenant's stream by supplying a foreign `?tenant=` /
//! `X-AH-Tenant`.
//!
//! The tenant middleware injects an authoritative [`TenantContext`] into request
//! extensions. Here we simulate that with a tiny layer that inserts a fixed
//! (authenticated) tenant, exactly as the real middleware does after a JWT /
//! hosted-session resolves an org. We then drive the REAL production
//! `plugin_frames::routes` over a live `axum::serve`:
//!
//! - `authenticated_viewer_rejected_for_foreign_tenant`: viewer authenticated as
//!   tenant A that asks for tenant B (header) is `403` on every route, and the
//!   POST event is NOT recorded.
//! - `authenticated_viewer_bound_to_own_tenant`: the same viewer subscribing to A
//!   (or supplying no tenant at all) succeeds and receives A's frames; B's frames
//!   never reach A's authenticated stream. A posted event is stamped with A.
//! - `unauthenticated_path_preserves_header_routing`: with NO injected session the
//!   routes fall back to the header/query/default path byte-identically — a
//!   `X-AH-Tenant: t2` subscriber receives t2's frames and never t1's.

use std::time::Duration;

use ah_local_db::{TenantContext, TenantId};
use ah_plugin_protocol::messages::PanelWebFrameParams;
use ah_rest_server::plugin_frames::{plugin_frame_hub, routes as frame_routes};
use axum::Router;
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::Response;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Two distinct, live (non-nil) org tenants. A live multi-tenant org is never the
/// single-user nil UUID, so the handler treats these as genuinely authenticated.
const TENANT_A: &str = "11111111-1111-1111-1111-111111111111";
const TENANT_B: &str = "22222222-2222-2222-2222-222222222222";

fn enable_plugins() {
    // The routes 404 unless the framework is on; the env override is authoritative.
    std::env::set_var("AH_EXPERIMENTAL_PLUGINS", "1");
}

/// Insert a fixed authenticated [`TenantContext`] into every request, mirroring
/// what the real tenant middleware does after a session/JWT resolves an org.
async fn inject_tenant(State(tenant): State<String>, mut req: Request, next: Next) -> Response {
    let ctx = TenantContext::new(TenantId::new(tenant).expect("valid tenant uuid"));
    req.extensions_mut().insert(ctx);
    next.run(req).await
}

/// Serve the REAL plugin frame routes with an authenticated tenant context bound
/// to every request.
async fn spawn_authenticated(tenant: &str) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", frame_routes()).layer(
        axum::middleware::from_fn_with_state(tenant.to_string(), inject_tenant),
    );
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Serve the REAL plugin frame routes with NO tenant context injected — the
/// single-tenant / headless / unauthenticated path.
async fn spawn_unauthenticated() -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::<()>::new().nest("/api/v1", frame_routes());
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    addr
}

/// Send a raw GET and return the full response prefix (headers) once they arrive.
async fn get_raw(addr: std::net::SocketAddr, path: &str, tenant: Option<&str>) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let tenant_header = match tenant {
        Some(t) => format!("X-AH-Tenant: {t}\r\n"),
        None => String::new(),
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n{tenant_header}\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await
}

/// Open an SSE GET and return the live stream once the `200` headers arrive (so
/// the handler has subscribed to the tenant's channel before any frame is pushed).
async fn open_sse(addr: std::net::SocketAddr, path: &str, tenant: Option<&str>) -> TcpStream {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let tenant_header = match tenant {
        Some(t) => format!("X-AH-Tenant: {t}\r\n"),
        None => String::new(),
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: t\r\nAccept: text/event-stream\r\n{tenant_header}\r\n"
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let headers = read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await;
    assert!(
        headers.contains("HTTP/1.1 200"),
        "expected 200 for {path} (tenant {tenant:?}), got: {}",
        headers.chars().take(120).collect::<String>()
    );
    stream
}

/// POST a JSON body and return the raw response.
async fn post_raw(
    addr: std::net::SocketAddr,
    path: &str,
    tenant: Option<&str>,
    body: &str,
) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let tenant_header = match tenant {
        Some(t) => format!("X-AH-Tenant: {t}\r\n"),
        None => String::new(),
    };
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: t\r\nContent-Type: application/json\r\n{tenant_header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    read_until(&mut stream, "\r\n\r\n", Duration::from_secs(5)).await
}

async fn read_until(stream: &mut TcpStream, needle: &str, timeout: Duration) -> String {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut acc = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        if String::from_utf8_lossy(&acc).contains(needle) {
            break;
        }
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => acc.extend_from_slice(&buf[..n]),
            Ok(Err(_)) | Err(_) => break,
        }
    }
    String::from_utf8_lossy(&acc).into_owned()
}

/// Read `window` and count how many times `needle` appears.
async fn count_in_window(stream: &mut TcpStream, needle: &str, window: Duration) -> usize {
    let deadline = tokio::time::Instant::now() + window;
    let mut acc = String::new();
    let mut buf = [0u8; 4096];
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, stream.read(&mut buf)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => acc.push_str(&String::from_utf8_lossy(&buf[..n])),
            Ok(Err(_)) | Err(_) => break,
        }
    }
    acc.matches(needle).count()
}

/// A web frame whose HTML embeds `marker` so the subscriber can identify it.
fn frame_with(marker: &str) -> PanelWebFrameParams {
    PanelWebFrameParams {
        contribution_id: "repo-stats:repo-overview".to_string(),
        viewer: Some("viewer-1".to_string()),
        html: format!("<section><p>{marker}</p></section>"),
        morph: Some("outer".to_string()),
        span: None,
        extra: Default::default(),
    }
}

#[tokio::test]
async fn authenticated_viewer_rejected_for_foreign_tenant() {
    enable_plugins();
    let addr = spawn_authenticated(TENANT_A).await;

    // Every SSE route rejects a foreign `?tenant=` when the session is tenant A.
    for path in [
        "/api/v1/plugin/frames",
        "/api/v1/plugin/tui-frames",
        "/api/v1/plugin/inbox",
    ] {
        let resp = get_raw(addr, path, Some(TENANT_B)).await;
        assert!(
            resp.contains("HTTP/1.1 403"),
            "{path} must 403 for a foreign tenant, got: {}",
            resp.chars().take(120).collect::<String>()
        );
    }

    // The POST event route rejects it too, and records nothing.
    let before = plugin_frame_hub().drain_events().len();
    let resp = post_raw(
        addr,
        "/api/v1/plugin/events",
        Some(TENANT_B),
        r#"{"contributionId":"repo-stats:repo-overview","surface":"web","type":"action","name":"refresh"}"#,
    )
    .await;
    assert!(
        resp.contains("HTTP/1.1 403"),
        "POST events must 403 for a foreign tenant, got: {}",
        resp.chars().take(120).collect::<String>()
    );
    let after = plugin_frame_hub().drain_events().len();
    assert_eq!(
        before, after,
        "a rejected event must NOT be recorded into the hub"
    );
}

#[tokio::test]
async fn authenticated_viewer_bound_to_own_tenant() {
    enable_plugins();
    let addr = spawn_authenticated(TENANT_A).await;

    // Subscribing to A (matching header) AND supplying no tenant at all both bind
    // to the session tenant A and return 200.
    let mut with_header = open_sse(addr, "/api/v1/plugin/frames", Some(TENANT_A)).await;
    let mut no_header = open_sse(addr, "/api/v1/plugin/frames", None).await;

    // A frame produced for tenant A reaches the authenticated A stream(s)...
    assert!(plugin_frame_hub().push_web_frame(&[TENANT_A.to_string()], &frame_with("HELLO-A")));
    let a_body = read_until(&mut with_header, "HELLO-A", Duration::from_secs(5)).await;
    assert!(
        a_body.contains("event: plugin.panel.web.frame") && a_body.contains("HELLO-A"),
        "authenticated viewer must receive their own tenant's frame"
    );
    let a_body2 = read_until(&mut no_header, "HELLO-A", Duration::from_secs(5)).await;
    assert!(
        a_body2.contains("HELLO-A"),
        "the no-tenant request must bind to the session tenant A and receive A's frame"
    );

    // ...while a frame produced for tenant B never reaches the A stream (no B
    // subscriber exists, so the push finds no receiver — that is precisely the
    // isolation we assert).
    let _ = plugin_frame_hub().push_web_frame(&[TENANT_B.to_string()], &frame_with("SECRET-B"));
    let b_hits = count_in_window(&mut with_header, "SECRET-B", Duration::from_secs(1)).await;
    assert_eq!(
        b_hits, 0,
        "authenticated tenant A must NEVER receive tenant B's frames"
    );

    // A POST event with the matching tenant is accepted and stamped with A.
    let _ = plugin_frame_hub().drain_events();
    let resp = post_raw(
        addr,
        "/api/v1/plugin/events",
        Some(TENANT_A),
        r#"{"contributionId":"repo-stats:repo-overview","surface":"web","type":"action","name":"refresh"}"#,
    )
    .await;
    assert!(
        resp.contains("HTTP/1.1 202"),
        "POST events for the own tenant must be accepted, got: {}",
        resp.chars().take(120).collect::<String>()
    );
    let drained = plugin_frame_hub().drain_events();
    assert_eq!(drained.len(), 1, "the event must be recorded");
    assert_eq!(
        drained[0].tenant.as_deref(),
        Some(TENANT_A),
        "the recorded event must be stamped with the authoritative session tenant"
    );
}

#[tokio::test]
async fn unauthenticated_path_preserves_header_routing() {
    enable_plugins();
    // No injected session: the routes fall back to header/query/default, exactly
    // as the single-tenant deployment and the existing isolation test rely on.
    let addr = spawn_unauthenticated().await;

    let mut t2 = open_sse(addr, "/api/v1/plugin/frames", Some("t2")).await;
    // A foreign header is NOT rejected here (no authenticated session to bind to):
    // it simply selects that tenant's channel.
    assert!(plugin_frame_hub().push_web_frame(&["t2".to_string()], &frame_with("FOR-T2")));
    let body = read_until(&mut t2, "FOR-T2", Duration::from_secs(5)).await;
    assert!(
        body.contains("FOR-T2"),
        "unauthenticated header routing must still deliver t2's frame"
    );

    // And t1's frames never reach the t2 subscriber.
    let _ = plugin_frame_hub().push_web_frame(&["t1".to_string()], &frame_with("FOR-T1"));
    let t1_hits = count_in_window(&mut t2, "FOR-T1", Duration::from_secs(1)).await;
    assert_eq!(t1_hits, 0, "t2 subscriber must never receive t1's frames");
}
