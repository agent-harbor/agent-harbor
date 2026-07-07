// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Same-origin noVNC reverse proxy.
//!
//! The WebUI shell ships a strict CSP (`default-src 'self'`, with `frame-src`
//! and `connect-src` effectively `'self'`). To embed the noVNC client in the
//! `/remote-view` page without relaxing that policy, the iframe and its VNC
//! WebSocket must both be same-origin. The noVNC server (`websockify` serving
//! the static client at `/` plus a WebSocket VNC bridge at `/websockify`) is
//! started out-of-band by `ah desktop login-session` and bound to loopback, so
//! the browser cannot reach it directly anyway.
//!
//! This module bridges that gap: a single handler at `/novnc/{*path}` serves
//! everything the noVNC client needs from the *same* origin as the WebUI:
//!
//! - **WebSocket upgrades** (the VNC stream, `/novnc/websockify`) are detected
//!   via the optional [`WebSocketUpgrade`] extractor and proxied bidirectionally
//!   to `ws://<upstream>/<path>`, translating between axum's WebSocket message
//!   types and `tokio-tungstenite`'s (Text / Binary / Ping / Pong / Close). The
//!   relay is modelled on the ACP transport bridge in [`crate::acp::transport`].
//! - **Plain HTTP** (the `vnc.html` page, JS/CSS/asset chunks) is fetched from
//!   `http://<upstream>/<path>` with `reqwest` and streamed back, preserving the
//!   status code and `Content-Type`.
//!
//! The upstream `host:port` is resolved **exclusively** from the request-id-keyed
//! [`LoginSurfaceRegistry`]: every `/novnc/<id>/…` path routes to the surface
//! owned by that `LoginRequest` id (Interactive-Login-Requests M5/M6). There is
//! no global remote-view state and no globally reachable surface — a path without
//! a live request-scoped surface returns `503 Service Unavailable`. The former
//! global `ah-remote-view-state.json` fallback was removed in M6.
//!
//! The `/novnc/` prefix is stripped before forwarding, so `/novnc/vnc.html` maps
//! to upstream `/vnc.html` and `/novnc/websockify` to upstream `/websockify`. A
//! bare `/novnc/` (or `/novnc`) maps to the upstream root.

use std::time::Duration;

use ah_domain_types::login_surface::LoginSurfaceRegistry;
use ah_domain_types::remote_view::RemoteViewProvider;
use axum::{
    Router,
    body::Body,
    extract::{
        Path, RawQuery,
        ws::{CloseFrame, Message as AxumMessage, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as WsClientMessage;
use tracing::{debug, warn};

/// Connect/read timeout for the plain-HTTP leg of the proxy. noVNC's static
/// assets are tiny and served from loopback, so this is deliberately short.
const HTTP_PROXY_TIMEOUT: Duration = Duration::from_secs(15);

/// Connect timeout for opening the upstream WebSocket. The stream itself is
/// long-lived (the VNC session), so only the handshake is bounded.
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Build the stateless router exposing the noVNC reverse proxy.
///
/// Returned as a `Router<()>` so the caller can merge it onto the main app
/// **before** the WebUI SPA fallback (and outside the `/api/v1` nest).
pub fn router() -> Router {
    Router::new()
        // Root of the proxied client (`/novnc/` or `/novnc`).
        .route("/novnc/", any(proxy_root))
        .route("/novnc", any(proxy_root))
        // Everything else under the prefix, including `vnc.html`, asset chunks,
        // and the `websockify` WebSocket.
        .route("/novnc/*path", any(proxy_path))
}

/// Handle a bare `/novnc/` (or `/novnc`) request — map it to the upstream root,
/// which `websockify` serves as the noVNC index (`vnc.html`).
async fn proxy_root(RawQuery(query): RawQuery, ws: Option<WebSocketUpgrade>) -> Response {
    proxy(ws, String::new(), query).await
}

/// Handle `/novnc/{*path}` — strip the prefix and forward `path` upstream.
async fn proxy_path(
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
    ws: Option<WebSocketUpgrade>,
) -> Response {
    proxy(ws, path, query).await
}

/// Whether any of the surface's host PIDs is still alive.
///
/// Sentinel/placeholder PIDs (`<= 1`) are skipped so we never probe init or the
/// whole process group. Uses `kill(pid, 0)` which performs the permission /
/// existence check without delivering a signal.
#[cfg(unix)]
fn any_pid_alive(pids: &[u32]) -> bool {
    pids.iter()
        .filter(|&&p| p > 1)
        .any(|&pid| unsafe { libc::kill(pid as libc::pid_t, 0) == 0 })
}

#[cfg(not(unix))]
fn any_pid_alive(_pids: &[u32]) -> bool {
    // Liveness probing via signals is Unix-only; on other platforms assume the
    // persisted registry record is authoritative.
    true
}

/// Resolve the live upstream noVNC bind for a request-scoped surface, from the
/// request-id-keyed [`LoginSurfaceRegistry`] (Interactive-Login-Requests M5).
///
/// Returns the per-request `host:port` only when the request owns a live wayvnc
/// surface with a `web_client_url`. This scopes each surface to its request id
/// so there is no globally reachable remote view.
fn request_scoped_upstream(request_id: &str) -> Option<String> {
    let record = LoginSurfaceRegistry::new().get(request_id)?;
    let config = record.config?;
    if !matches!(config.provider, RemoteViewProvider::Wayvnc) {
        return None;
    }
    if !any_pid_alive(&record.pids) {
        return None;
    }
    config.web_client_url
}

/// Resolve `(upstream authority, path to forward)` for a proxied noVNC request.
///
/// Every proxied path is request-scoped: the first path segment is the owning
/// `LoginRequest` id, so `/novnc/<id>/<rest>` routes to that request's per-request
/// upstream (M5 request-scoping) and forwards `<rest>`. There is **no** global
/// fallback (removed in M6): a path whose first segment does not resolve to a
/// live request-scoped surface yields `None` (→ `503`). Request ids are numeric,
/// so they never collide with the noVNC client's own asset paths (`vnc.html`,
/// `websockify`, …) — those only ever appear as the `<rest>` after the id.
fn resolve_upstream(path: &str) -> Option<(String, String)> {
    let (first, rest) = match path.split_once('/') {
        Some((first, rest)) => (first, rest),
        None => (path, ""),
    };
    if first.is_empty() {
        return None;
    }
    request_scoped_upstream(first).map(|authority| (authority, rest.to_string()))
}

/// Shared entry point: dispatch to the WebSocket relay or the HTTP proxy.
///
/// `path` is the already-prefix-stripped upstream path (no leading slash);
/// `query` is the raw query string (without the leading `?`), forwarded
/// verbatim so cache-busting / client params survive the hop.
async fn proxy(ws: Option<WebSocketUpgrade>, path: String, query: Option<String>) -> Response {
    let Some((authority, forward_path)) = resolve_upstream(&path) else {
        return service_unavailable();
    };

    match ws {
        Some(upgrade) => proxy_websocket(upgrade, authority, forward_path, query),
        None => proxy_http(authority, forward_path, query).await,
    }
}

/// Proxy a plain HTTP `GET http://<authority>/<path>` to the upstream noVNC
/// server, streaming the response body back and preserving the status code and
/// `Content-Type`.
async fn proxy_http(authority: String, path: String, query: Option<String>) -> Response {
    let url = match &query {
        Some(q) if !q.is_empty() => format!("http://{authority}/{path}?{q}"),
        _ => format!("http://{authority}/{path}"),
    };

    let client = match reqwest::Client::builder().timeout(HTTP_PROXY_TIMEOUT).build() {
        Ok(client) => client,
        Err(err) => {
            warn!(%err, "novnc proxy: failed to build HTTP client");
            return bad_gateway();
        }
    };

    let upstream = match client.get(&url).send().await {
        Ok(resp) => resp,
        Err(err) => {
            debug!(%url, %err, "novnc proxy: upstream HTTP request failed");
            return bad_gateway();
        }
    };

    let status =
        StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = upstream
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let is_html = content_type.as_deref().is_some_and(|ct| ct.starts_with("text/html"));

    // The noVNC client page (`vnc.html`) is buffered so we can inject the
    // clipboard bridge (see `CLIPBOARD_BRIDGE`) before serving it. Everything
    // else (JS/CSS/asset chunks) is streamed straight through.
    if is_html {
        let bytes = match upstream.bytes().await {
            Ok(bytes) => bytes,
            Err(err) => {
                debug!(%url, %err, "novnc proxy: reading upstream HTML body failed");
                return bad_gateway();
            }
        };
        let html = String::from_utf8_lossy(&bytes);
        let injected = inject_clipboard_bridge(&html);
        let mut builder = Response::builder().status(status);
        if let Some(ct) = content_type {
            builder = builder.header(header::CONTENT_TYPE, ct);
        }
        return builder.body(Body::from(injected)).unwrap_or_else(|err| {
            warn!(%err, "novnc proxy: failed to build HTML response");
            bad_gateway()
        });
    }

    // Stream the body back rather than buffering it whole.
    let stream = upstream.bytes_stream();
    let body = Body::from_stream(stream);

    let mut builder = Response::builder().status(status);
    if let Some(ct) = content_type {
        builder = builder.header(header::CONTENT_TYPE, ct);
    }
    builder.body(body).unwrap_or_else(|err| {
        warn!(%err, "novnc proxy: failed to build HTTP response");
        bad_gateway()
    })
}

/// Insert the clipboard bridge `<script>` just before `</body>` in the noVNC
/// client page. Falls back to appending it if no `</body>` is present.
fn inject_clipboard_bridge(html: &str) -> String {
    if let Some(idx) = html.rfind("</body>") {
        let mut out = String::with_capacity(html.len() + CLIPBOARD_BRIDGE.len());
        out.push_str(&html[..idx]);
        out.push_str(CLIPBOARD_BRIDGE);
        out.push_str(&html[idx..]);
        out
    } else {
        format!("{html}{CLIPBOARD_BRIDGE}")
    }
}

/// Client-side bridge that makes a local paste (Ctrl/Cmd+V) work inside the VNC
/// session by **synchronizing the clipboard**, not by simulating keystrokes.
///
/// noVNC 1.6.0 only offers a *manual* clipboard side-panel, and forwarding a raw
/// Ctrl+V to the session merely pastes the server-side Wayland selection — which
/// is never synced with the viewer's local clipboard, so nothing useful appears.
///
/// Rather than typing the pasted text out character-by-character (which defeats
/// any application that handles Ctrl+V specially — e.g. an editor that pastes
/// with re-indentation, or a terminal in bracketed-paste mode), we:
///
/// 1. read the text off the local `paste` event's `clipboardData` (synchronous,
///    needs no clipboard permission prompt);
/// 2. push it to the **server's** Wayland selection via `RFB.clipboardPasteFrom`,
///    which sends an RFB `ClientCutText` message. `wayvnc` applies it to the seat
///    selection through the `wlr-data-control` protocol (sway implements it);
/// 3. send a *real* Ctrl+V key chord into the session, so the focused
///    application performs its own native paste from the now-synced selection,
///    preserving whatever custom Ctrl+V behaviour it has.
///
/// The Ctrl+V is sent on a short timer so the `ClientCutText` has reached
/// `wayvnc` and the selection is in place before the app reads it. We intercept
/// the local Ctrl/Cmd+V keydown (capture phase, ahead of noVNC's canvas
/// listener) so noVNC does not *also* forward the chord against the stale
/// selection. Browsers that expose no `clipboardData` text fall back to typing
/// the characters directly. `ui.js` exports `UI` as an ES-module singleton, so
/// importing it here yields the same instance (and its live `UI.rfb`).
const CLIPBOARD_BRIDGE: &str = r#"<script type="module">
import UI from './app/ui.js';
(function () {
  var XK_Control_L = 0xffe3, XK_v = 0x76;
  function keysymFor(ch) {
    if (ch === '\n' || ch === '\r') return 0xff0d; // XK_Return
    if (ch === '\t') return 0xff09;                // XK_Tab
    const cp = ch.codePointAt(0);
    if (cp >= 0x20 && cp <= 0xff) return cp;        // Latin-1 maps 1:1 to keysyms
    return 0x01000000 + cp;                         // X11 Unicode keysym range
  }
  function typeString(rfb, text) {
    for (const ch of text) {
      try { rfb.sendKey(keysymFor(ch), null); } catch (_) { /* ignore */ }
    }
  }
  // Send a genuine Ctrl+V chord so the focused app does its own paste.
  function sendCtrlV(rfb) {
    try {
      rfb.sendKey(XK_Control_L, 'ControlLeft', true);
      rfb.sendKey(XK_v, 'KeyV', true);
      rfb.sendKey(XK_v, 'KeyV', false);
      rfb.sendKey(XK_Control_L, 'ControlLeft', false);
    } catch (_) { /* ignore */ }
  }
  function whenReady(cb) {
    if (UI && UI.rfb) { cb(UI.rfb); return; }
    const t = setInterval(function () {
      if (UI && UI.rfb) { clearInterval(t); cb(UI.rfb); }
    }, 150);
  }
  whenReady(function (rfb) {
    // Stop noVNC from forwarding the local Ctrl/Cmd+V itself: it would paste the
    // not-yet-synced server selection. We resend a real Ctrl+V after syncing.
    // Don't preventDefault here, so the 'paste' event still fires.
    window.addEventListener('keydown', function (e) {
      if ((e.ctrlKey || e.metaKey) && (e.key === 'v' || e.key === 'V')) {
        e.stopImmediatePropagation();
      }
    }, true);
    document.addEventListener('paste', function (e) {
      const text = e.clipboardData && e.clipboardData.getData('text');
      if (!text) { return; }
      e.preventDefault();
      // Push the local clipboard to the server selection, then trigger a native
      // paste once it has landed. Fall back to typing if the API is absent.
      if (typeof rfb.clipboardPasteFrom === 'function') {
        try {
          rfb.clipboardPasteFrom(text);
          setTimeout(function () { sendCtrlV(rfb); }, 60);
          return;
        } catch (_) { /* fall through to typing */ }
      }
      typeString(rfb, text);
    }, true);
  });
})();
</script>"#;

/// Upgrade the client WebSocket and proxy it bidirectionally to the upstream
/// noVNC `ws://<authority>/<path>` endpoint.
fn proxy_websocket(
    upgrade: WebSocketUpgrade,
    authority: String,
    path: String,
    query: Option<String>,
) -> Response {
    let upstream_url = match &query {
        Some(q) if !q.is_empty() => format!("ws://{authority}/{path}?{q}"),
        _ => format!("ws://{authority}/{path}"),
    };
    // noVNC speaks the bare RFB-over-WebSocket subprotocol historically
    // advertised as `binary`; websockify accepts a missing/!binary subprotocol
    // too, so we don't force one here and let the client negotiate.
    upgrade.on_upgrade(move |socket| async move {
        if let Err(err) = relay_websocket(socket, &upstream_url).await {
            debug!(%upstream_url, %err, "novnc proxy: websocket relay ended");
        }
    })
}

/// Connect to the upstream WebSocket and relay frames in both directions until
/// either side closes or errors.
async fn relay_websocket(client: WebSocket, upstream_url: &str) -> Result<(), String> {
    let connect = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async(upstream_url),
    )
    .await
    .map_err(|_| "upstream websocket connect timed out".to_string())?
    .map_err(|err| format!("upstream websocket connect failed: {err}"))?;
    let (upstream, _resp) = connect;

    let (mut client_tx, mut client_rx) = client.split();
    let (mut upstream_tx, mut upstream_rx) = upstream.split();

    // Browser → upstream. Each browser frame is translated to its tungstenite
    // equivalent and forwarded. A Close frame is forwarded too (so the upstream
    // sees the same code/reason) and then ends this direction.
    let client_to_upstream = async {
        while let Some(msg) = client_rx.next().await {
            let msg = msg.map_err(|err| format!("client recv error: {err}"))?;
            let is_close = matches!(msg, AxumMessage::Close(_));
            let out = axum_to_client(msg);
            upstream_tx
                .send(out)
                .await
                .map_err(|err| format!("upstream send error: {err}"))?;
            if is_close {
                break;
            }
        }
        Ok::<(), String>(())
    };

    // Upstream → browser. Mirror image of the above; tungstenite frames are
    // translated to axum frames and forwarded, terminating on Close.
    let upstream_to_client = async {
        while let Some(msg) = upstream_rx.next().await {
            let msg = msg.map_err(|err| format!("upstream recv error: {err}"))?;
            // `Frame` is only produced by the low-level API, never from a read
            // stream — skip it defensively rather than translate.
            if matches!(msg, WsClientMessage::Frame(_)) {
                continue;
            }
            let is_close = matches!(msg, WsClientMessage::Close(_));
            let out = client_to_axum(msg);
            client_tx.send(out).await.map_err(|err| format!("client send error: {err}"))?;
            if is_close {
                break;
            }
        }
        Ok::<(), String>(())
    };

    // Run both directions concurrently; the first to finish (close or error)
    // tears the whole relay down.
    tokio::select! {
        res = client_to_upstream => res,
        res = upstream_to_client => res,
    }
}

/// Translate an axum (browser-side) WebSocket message into its tungstenite
/// (upstream-side) equivalent, preserving Close code/reason.
fn axum_to_client(msg: AxumMessage) -> WsClientMessage {
    use tokio_tungstenite::tungstenite::protocol::CloseFrame as TungCloseFrame;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

    match msg {
        AxumMessage::Text(text) => WsClientMessage::Text(text),
        AxumMessage::Binary(bin) => WsClientMessage::Binary(bin),
        AxumMessage::Ping(data) => WsClientMessage::Ping(data),
        AxumMessage::Pong(data) => WsClientMessage::Pong(data),
        AxumMessage::Close(frame) => WsClientMessage::Close(frame.map(|f| TungCloseFrame {
            code: CloseCode::from(f.code),
            reason: f.reason,
        })),
    }
}

/// Translate a tungstenite (upstream-side) WebSocket message into its axum
/// (browser-side) equivalent, preserving Close code/reason.
///
/// The caller filters out the low-level `Frame` variant (never produced by a
/// read stream) before invoking this, so it is treated as an empty binary frame
/// defensively here.
fn client_to_axum(msg: WsClientMessage) -> AxumMessage {
    match msg {
        WsClientMessage::Text(text) => AxumMessage::Text(text),
        WsClientMessage::Binary(bin) => AxumMessage::Binary(bin),
        WsClientMessage::Ping(data) => AxumMessage::Ping(data),
        WsClientMessage::Pong(data) => AxumMessage::Pong(data),
        WsClientMessage::Close(frame) => AxumMessage::Close(frame.map(|f| CloseFrame {
            code: f.code.into(),
            reason: f.reason,
        })),
        WsClientMessage::Frame(_) => AxumMessage::Binary(Vec::new()),
    }
}

/// `503` returned when there is no active wayvnc session to proxy to.
fn service_unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        "no active remote-view (wayvnc/noVNC) session",
    )
        .into_response()
}

/// `502` returned when the upstream noVNC server is unreachable or misbehaves.
fn bad_gateway() -> Response {
    (StatusCode::BAD_GATEWAY, "noVNC upstream unavailable").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::login_surface::{
        LoginSurfaceKind, LoginSurfaceRecord, LoginSurfaceRegistry,
    };
    use ah_domain_types::remote_view::{
        RemoteViewConfig, RemoteViewConnectionState, RemoteViewStatus,
    };

    /// Point `AH_LOGIN_SURFACE_REGISTRY_DIR` at a per-test temp dir (and restore
    /// any prior `AH_REMOTE_VIEW_STATE_PATH`) so surface resolution is isolated.
    struct SurfaceEnvGuard {
        _dir: tempfile::TempDir,
        prev_registry: Option<std::ffi::OsString>,
        prev_state: Option<std::ffi::OsString>,
    }

    impl SurfaceEnvGuard {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let prev_registry = std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR");
            let prev_state = std::env::var_os("AH_REMOTE_VIEW_STATE_PATH");
            unsafe {
                std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", dir.path());
            }
            Self {
                _dir: dir,
                prev_registry,
                prev_state,
            }
        }
    }

    impl Drop for SurfaceEnvGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.prev_registry {
                    Some(v) => std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", v),
                    None => std::env::remove_var("AH_LOGIN_SURFACE_REGISTRY_DIR"),
                }
                match &self.prev_state {
                    Some(v) => std::env::set_var("AH_REMOTE_VIEW_STATE_PATH", v),
                    None => std::env::remove_var("AH_REMOTE_VIEW_STATE_PATH"),
                }
            }
        }
    }

    fn register_live_wayvnc_surface(request_id: &str) {
        let mut record =
            LoginSurfaceRecord::new(request_id, "chatgpt", LoginSurfaceKind::RemoteView);
        record.config = Some(RemoteViewConfig {
            provider: RemoteViewProvider::Wayvnc,
            server_endpoint: "127.0.0.1:5900".into(),
            host_id: format!("login-{request_id}"),
            access_token: None,
            web_client_url: Some("127.0.0.1:6080".into()),
        });
        record.status = Some(RemoteViewStatus {
            provider: RemoteViewProvider::Wayvnc,
            state: RemoteViewConnectionState::Connected,
            viewer_count: 0,
            host_pid: Some(std::process::id()),
        });
        // Our own PID is a guaranteed-live host PID for the liveness probe.
        record.pids = vec![std::process::id()];
        LoginSurfaceRegistry::new().register(&record).expect("register surface");
    }

    /// verify_no_global_remote_view_state_remains
    ///
    /// The proxy resolves surfaces ONLY from the request-id-keyed registry. Even
    /// when a legacy global `ah-remote-view-state.json` describing a live wayvnc
    /// session is present on disk, a non-request-scoped path (the old global
    /// `/novnc/vnc.html`) resolves to no upstream — no code path reads the global
    /// state anymore.
    #[test]
    #[serial_test::serial(login_surface_registry)]
    fn verify_no_global_remote_view_state_remains() {
        let guard = SurfaceEnvGuard::new();
        // Plant a live-looking legacy global state file; it must be ignored.
        let state_path = guard._dir.path().join("ah-remote-view-state.json");
        let pid = std::process::id();
        let combined = serde_json::json!({
            "status": {"provider": "wayvnc", "state": "connected", "viewer_count": 0, "host_pid": pid},
            "config": {"provider": "wayvnc", "server_endpoint": "127.0.0.1:5900", "host_id": "legacy", "access_token": null, "web_client_url": "127.0.0.1:6080"},
            "pids": [pid],
        });
        std::fs::write(&state_path, serde_json::to_string(&combined).unwrap()).unwrap();
        unsafe {
            std::env::set_var("AH_REMOTE_VIEW_STATE_PATH", &state_path);
        }

        // Global (non-request-scoped) noVNC paths resolve to nothing, despite the
        // planted global state file.
        assert!(resolve_upstream("vnc.html").is_none());
        assert!(resolve_upstream("websockify").is_none());
        assert!(resolve_upstream("").is_none());
    }

    /// e2e_no_globally_reachable_remote_view
    ///
    /// Every surface is reachable ONLY through its owning request id: a live
    /// request-scoped surface resolves for `/novnc/<id>/…`, while the same asset
    /// path without a valid request id (the former globally reachable form) does
    /// not resolve at all.
    #[test]
    #[serial_test::serial(login_surface_registry)]
    fn e2e_no_globally_reachable_remote_view() {
        let _guard = SurfaceEnvGuard::new();
        register_live_wayvnc_surface("123");

        // Request-scoped path reaches the per-request upstream and forwards the rest.
        let (authority, forward) =
            resolve_upstream("123/vnc.html").expect("request-scoped path resolves");
        assert_eq!(authority, "127.0.0.1:6080");
        assert_eq!(forward, "vnc.html");
        let (authority, forward) =
            resolve_upstream("123/websockify").expect("request-scoped websocket resolves");
        assert_eq!(authority, "127.0.0.1:6080");
        assert_eq!(forward, "websockify");

        // An unknown/global first segment reaches nothing — no global fallback.
        assert!(resolve_upstream("vnc.html").is_none());
        assert!(resolve_upstream("999/vnc.html").is_none());
    }
}
