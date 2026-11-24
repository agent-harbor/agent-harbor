// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Same-origin, request-scoped noVNC reverse proxy.
//!
//! The WebUI shell ships a strict CSP (`default-src 'self'`, with `frame-src`
//! and `connect-src` effectively `'self'`). To embed the noVNC client in the
//! request's Inbox login card without relaxing that policy, the iframe and its
//! VNC WebSocket must both be same-origin. The noVNC server (`websockify`
//! serving the static client at `/` plus a WebSocket VNC bridge at
//! `/websockify`) is started out-of-band by `ah desktop login-session` and bound
//! to loopback, so the browser cannot reach it directly anyway.
//!
//! This module bridges that gap for a **specific login request**: a handler at
//! `/novnc/{request_id}/{*path}` serves everything the noVNC client needs from
//! the *same* origin as the WebUI, but only for the surface owned by that
//! request:
//!
//! - **WebSocket upgrades** (the VNC stream, `/novnc/{id}/websockify`) are
//!   detected via the optional [`WebSocketUpgrade`] extractor and proxied
//!   bidirectionally to `ws://<upstream>/<path>`, translating between axum's
//!   WebSocket message types and `tokio-tungstenite`'s (Text / Binary / Ping /
//!   Pong / Close). The relay is modelled on the ACP transport bridge in
//!   [`crate::acp::transport`].
//! - **Plain HTTP** (the `vnc.html` page, JS/CSS/asset chunks) is fetched from
//!   `http://<upstream>/<path>` with `reqwest` and streamed back, preserving the
//!   status code and `Content-Type`.
//!
//! **Interactive-Login-Requests M6:** there is no globally reachable remote-view
//! session anymore. The single global `ah-remote-view-state.json` and the legacy
//! global `/novnc/` fallthrough were removed. The leading path segment must name
//! a registered `LoginRequest` surface; the upstream `host:port` is resolved from
//! that request's own registry entry and the request `owner` is enforced before
//! forwarding. A bare `/novnc/` (or `/novnc`), or a first segment that does not
//! name a live request surface, has no upstream to reach and returns
//! `503 Service Unavailable` (or `403` for a caller who is not the owner). When
//! no surface is live for the request (missing entry, dead host PID, or a
//! non-wayvnc provider), the proxy returns `503 Service Unavailable`.
//!
//! The `/novnc/{request_id}/` prefix is stripped before forwarding, so
//! `/novnc/42/vnc.html` maps to upstream `/vnc.html` and `/novnc/42/websockify`
//! to upstream `/websockify`.
//!
//! **APR-AREQ6:** the surface of an *approval* request (a page prepared up to
//! a payment, an identity or an address step) is the person's alone. On a
//! single-user daemon, every request to it, the page and the VNC WebSocket
//! alike, must carry the person credential of that request
//! ([`crate::person_credential`]): the person's UI credential (the WebUI's
//! cookie on a same-origin request, or the desktop app's `AhUiToken`), holding
//! the operating-system confirmation the surface's handle asked for. Anything
//! else is refused (`403`) and logged to the audit log; the tenant id alone,
//! which every unauthenticated loopback caller of a local daemon has, is not
//! enough. Behind the proxy, such a surface's VNC server and noVNC bridge
//! listen only on Unix-domain sockets in the request's owner-only directory
//! (`ah_domain_types::login_surface::approval_surface_novnc_socket`), never on
//! a loopback TCP port, so the proxy is the only way in for any other local
//! user and for an agent's sandbox, which hides the user's runtime directory;
//! an entry naming any other upstream for it is refused.

use std::net::IpAddr;
use std::time::Duration;

use ah_domain_types::login_surface;
use ah_domain_types::remote_view::RemoteViewProvider;
use ah_local_db::{LoginRequestId, LoginRequestStore, RequestKind, TenantContext};
use axum::{
    Extension, Router,
    body::Body,
    extract::{
        Path, RawQuery, State,
        ws::{CloseFrame, Message as AxumMessage, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::any,
};
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message as WsClientMessage;
use tracing::{debug, warn};

use crate::handlers::remote_view;
use crate::state::AppState;

/// Connect/read timeout for the plain-HTTP leg of the proxy. noVNC's static
/// assets are tiny and served from loopback, so this is deliberately short.
const HTTP_PROXY_TIMEOUT: Duration = Duration::from_secs(15);

/// Connect timeout for opening the upstream WebSocket. The stream itself is
/// long-lived (the VNC session), so only the handshake is bounded.
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Build the router exposing the noVNC reverse proxy over `state` (the
/// approval requests and their person credentials, see the module
/// documentation).
///
/// Returned as a `Router<()>` so the caller can merge it onto the main app
/// **before** the WebUI SPA fallback (and outside the `/api/v1` nest).
pub fn router(state: AppState) -> Router {
    Router::new()
        // A bare `/novnc/` (or `/novnc`) has no request id to scope to — since
        // M6 there is no global remote-view session, so there is nothing to
        // forward to. Reject it explicitly.
        .route("/novnc/", any(no_global_surface))
        .route("/novnc", any(no_global_surface))
        // Everything else under the prefix. `proxy_path` requires the first
        // segment to name a registered `LoginRequest` surface: only then is the
        // request-scoped, owner-checked path taken (Interactive-Login-Requests
        // M2/M6). A first segment that does not name a live surface is rejected
        // (there is no global fallthrough). This includes `vnc.html`, asset
        // chunks, and the `websockify` WebSocket, each scoped under
        // `/novnc/{request_id}/…`.
        .route("/novnc/*path", any(proxy_path))
        .with_state(state)
}

/// Whether request `request_id` of `tenant` is an approval request, whose
/// surface needs the person credential (APR-AREQ6). An id that is not a number
/// or names no request of the tenant is not one (a login request's id is a
/// number too, and keeps its owner check alone). A store that cannot answer is
/// taken to mean one, so a failure never lowers the bar.
async fn is_approval_request(state: &AppState, tenant: &TenantContext, request_id: &str) -> bool {
    let Ok(id) = request_id.parse::<i64>() else {
        return false;
    };
    let store = LoginRequestStore::new(state.db.as_ref(), tenant);
    match store.get(LoginRequestId(id)).await {
        Ok(Some(record)) => record.kind == RequestKind::Approval,
        Ok(None) => false,
        Err(error) => {
            warn!(request_id, %error, "novnc proxy: cannot read the request; treating it as an approval request");
            true
        }
    }
}

/// The person credential of APR-AREQ6 on a request to approval request
/// `request_id`'s surface: on a single-user daemon, the person's UI credential
/// holding the operating system's confirmation for this request; on a
/// multi-tenant deployment, the caller's credential holding a passkey
/// confirmation for it (`crate::person_passkey`).
fn person_credential_admits(
    state: &AppState,
    tenant: &TenantContext,
    headers: &HeaderMap,
    request_id: &str,
) -> Result<(), &'static str> {
    if matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::MultiTenant
    ) {
        // The hosted person credential: a passkey assertion with user
        // verification for this request (`crate::person_passkey`).
        let credential = crate::person_passkey::hosted_person_credential(headers)
            .ok_or("no credential to hold a passkey confirmation")?;
        return if state
            .person_credentials
            .holds(tenant.org_id().as_str(), request_id, &credential)
        {
            Ok(())
        } else {
            Err("no passkey confirmation of the person for this request")
        };
    }
    let credential = crate::data_auth::person_ui_credential(state, headers, &Method::GET)
        .ok_or("no person UI credential")?;
    if state
        .person_credentials
        .holds(tenant.org_id().as_str(), request_id, &credential)
    {
        Ok(())
    } else {
        Err("no operating-system confirmation of the person for this request")
    }
}

/// Resolve a request-scoped surface, enforce the `owner`, and forward to that
/// request's own upstream noVNC bind.
///
/// Per-request authorization (Interactive-Login-Requests M2): only the request
/// `owner` — via their authenticated context (the tenant id) — may reach the
/// surface. A non-owner (or a request with no live surface) is rejected. This is
/// what makes concurrent, multi-tenant login surfaces safe: one tenant's surface
/// is never reachable through another's path.
///
/// An approval request's surface (`approval`) is reached only over its private
/// Unix socket (APR-AREQ6): an entry naming a TCP upstream for it is refused,
/// so its remote view is never served from a loopback port another local user
/// could open directly.
// Each argument is a separate concern of one proxied request (who, which
// surface, the upgrade and what bounds its lifetime, where to forward).
#[allow(clippy::too_many_arguments)]
async fn proxy_scoped(
    tenant_ctx: &TenantContext,
    request_id: &str,
    approval: bool,
    ws: Option<WebSocketUpgrade>,
    upgrade_activity: Option<Extension<crate::request_activity::UpgradeActivity>>,
    revoked: Option<crate::hub_login::LoginRevoked>,
    path: String,
    query: Option<String>,
) -> Response {
    let caller = Some(tenant_ctx.org_id().as_str());
    match resolve_scoped_upstream(request_id, caller) {
        ScopedUpstream::Forbidden => {
            warn!(
                request_id,
                "novnc proxy: caller is not authorized to drive this request's surface"
            );
            forbidden()
        }
        ScopedUpstream::Unavailable => service_unavailable(),
        ScopedUpstream::Ready(authority)
            if approval && !approval_upstream_is_private(&authority) =>
        {
            warn!(
                %authority,
                request_id,
                "novnc proxy: an approval surface is served only over its private socket"
            );
            service_unavailable()
        }
        ScopedUpstream::Ready(authority) => match ws {
            Some(upgrade) => proxy_websocket(
                upgrade,
                crate::request_activity::hold_upgraded(upgrade_activity),
                revoked,
                authority,
                path,
                query,
            ),
            None => proxy_http(authority, path, query).await,
        },
    }
}

/// Split a `/novnc/`-relative path into a leading segment and the remainder.
/// `"42/vnc.html"` → `("42", "vnc.html")`; `"42"` → `("42", "")`;
/// `"vnc.html"` → `("vnc.html", "")`.
fn split_leading_segment(path: &str) -> (&str, &str) {
    match path.split_once('/') {
        Some((head, rest)) => (head, rest),
        None => (path, ""),
    }
}

/// Whether `authority` is an approval surface's private upstream: a Unix
/// socket whose directory is still owner-only (checked again at every
/// connection, so a directory opened up after the surface started is refused).
fn approval_upstream_is_private(authority: &str) -> bool {
    #[cfg(unix)]
    {
        login_surface::unix_endpoint_path(authority)
            .and_then(std::path::Path::parent)
            .is_some_and(|dir| login_surface::check_private_dir(dir).is_ok())
    }
    #[cfg(not(unix))]
    {
        let _ = authority;
        false
    }
}

/// Outcome of resolving a request-scoped surface for a caller.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScopedUpstream {
    /// The caller is not the request owner — reject (`403`).
    Forbidden,
    /// No live surface for this request (missing entry, dead PID, no wayvnc
    /// transport, non-local upstream) — `503`.
    Unavailable,
    /// A live, owner-authorized, local upstream authority to forward to.
    Ready(String),
}

/// Resolve and authorize a request-scoped surface for `caller`, without
/// performing any I/O to the upstream (so it is unit-testable).
///
/// Enforces per-request authorization (Interactive-Login-Requests M2): the
/// caller's identity must match the surface `owner` (an ownerless entry allows
/// any caller for single-user local dev). Only then is the wayvnc/noVNC upstream
/// bind returned, and only if it is live and loopback-local (the same SSRF guard
/// the global path applies).
fn resolve_scoped_upstream(request_id: &str, caller: Option<&str>) -> ScopedUpstream {
    let Some(entry) = login_surface::load_entry(request_id) else {
        return ScopedUpstream::Unavailable;
    };
    // Owner check first: a non-owner must never learn whether a surface is live.
    if !entry.is_authorized(caller) {
        return ScopedUpstream::Forbidden;
    }
    let Some(config) = entry.config.as_ref() else {
        // A LocalDesktop surface has no VNC transport to proxy.
        return ScopedUpstream::Unavailable;
    };
    if !matches!(config.provider, RemoteViewProvider::Wayvnc) {
        return ScopedUpstream::Unavailable;
    }
    if !remote_view::any_pid_alive(&entry.pids) {
        return ScopedUpstream::Unavailable;
    }
    let Some(authority) = config.web_client_url.clone() else {
        return ScopedUpstream::Unavailable;
    };
    // A Unix-socket upstream is an approval surface's (APR-AREQ6), and only the
    // socket in that request's own private directory is ever reached: a path
    // planted in the entry, which is a file on disk, names nothing else.
    if let Some(path) = login_surface::unix_endpoint_path(&authority) {
        if login_surface::approval_surface_novnc_socket(request_id).as_deref() != Some(path) {
            warn!(
                %authority,
                request_id,
                "novnc proxy: refusing a Unix-socket upstream outside the request's private socket directory"
            );
            return ScopedUpstream::Unavailable;
        }
        return ScopedUpstream::Ready(authority);
    }
    if !is_local_authority(&authority) {
        warn!(
            %authority,
            request_id,
            "novnc proxy: refusing to forward request-scoped surface to non-local upstream"
        );
        return ScopedUpstream::Unavailable;
    }
    ScopedUpstream::Ready(authority)
}

/// Reject a bare `/novnc/` (or `/novnc`) request. Since M6 there is no global
/// remote-view session, so a request that names no request id has no surface to
/// reach.
async fn no_global_surface() -> Response {
    service_unavailable()
}

/// Handle `/novnc/{*path}` — the first path segment must name a registered
/// `LoginRequest` surface. When it does, the request-scoped, owner-checked path
/// is taken (Interactive-Login-Requests M2/M6). When it does not, there is no
/// global fallthrough — the request is unavailable.
///
/// `load_entry` refuses traversal ids, so a `..`/`/`-bearing head can never
/// match and simply resolves to `503`.
// One argument per axum extractor.
#[allow(clippy::too_many_arguments)]
async fn proxy_path(
    State(state): State<AppState>,
    Extension(tenant_ctx): Extension<TenantContext>,
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    ws: Option<WebSocketUpgrade>,
    upgrade_activity: Option<Extension<crate::request_activity::UpgradeActivity>>,
    login: Option<Extension<crate::hub_login::LoginRevoked>>,
) -> Response {
    let (head, rest) = split_leading_segment(&path);
    // APR-AREQ6: an approval request's surface is the person's, whatever the
    // registry says about it. Checked before the registry is consulted, so a
    // caller without the credential never learns whether a surface is live.
    let approval = is_approval_request(&state, &tenant_ctx, head).await;
    if approval {
        if let Err(reason) = person_credential_admits(&state, &tenant_ctx, &headers, head) {
            warn!(
                target: "ah_audit",
                event = "novnc_person_credential_refused",
                request_id = head,
                reason,
                "novnc proxy: an approval surface was refused without the person credential"
            );
            return forbidden();
        }
    }
    if login_surface::load_entry(head).is_some() {
        return proxy_scoped(
            &tenant_ctx,
            head,
            approval,
            ws,
            upgrade_activity,
            login.map(|Extension(revoked)| revoked),
            rest.to_string(),
            query,
        )
        .await;
    }
    // No request-scoped surface for this id, and no legacy global session to
    // fall back to. Nothing to forward.
    service_unavailable()
}

/// Whether `authority` (a `host:port` or bare `host` string) resolves to a
/// local bind that the noVNC proxy is allowed to reach.
///
/// Accepts:
/// - `127.0.0.0/8` and `::1` (loopback per [`IpAddr::is_loopback`]).
/// - `0.0.0.0` and `::` (unspecified) — Linux `connect(2)` maps these to
///   loopback, and the CLI's default `web_client_url` for wayvnc is
///   `"0.0.0.0:6080"` for exactly this reason.
/// - Literal `"localhost"` hostname (case-insensitive).
///
/// Everything else — public IPs, link-local addresses like the cloud metadata
/// endpoint (`169.254.169.254`), and arbitrary hostnames — is rejected.
///
/// Also rejects authorities that contain URL structural characters (`@`, `/`,
/// `?`, `#`, whitespace) or a non-numeric port. Without the `@` guard an
/// authority like `"127.0.0.1:6080@169.254.169.254"` splits at the last colon
/// with host=`"127.0.0.1"` (loopback) but is parsed by reqwest as
/// `userinfo=127.0.0.1:6080` + `host=169.254.169.254`, turning the same-origin
/// proxy into an SSRF gadget for the cloud metadata endpoint. The check has to
/// happen here because a maliciously-planted `web_client_url` in the state
/// file is a filesystem trust boundary independent of the REST auth layer.
pub(crate) fn is_local_authority(authority: &str) -> bool {
    let trimmed = authority.trim();
    if trimmed.is_empty() {
        return false;
    }
    // Reject characters that would let a URL parser reinterpret the string as
    // `userinfo@host`, a path segment, or a query, all of which flip the
    // effective destination away from what the host check below verified.
    if trimmed
        .as_bytes()
        .iter()
        .any(|b| matches!(*b, b'@' | b'/' | b'?' | b'#') || b.is_ascii_whitespace())
    {
        return false;
    }
    // Try the whole thing as a bare IPv6 first (`::1`, `::`) — otherwise
    // `host_from_authority` would misparse it as `host:port`.
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return ip.is_loopback() || ip.is_unspecified();
    }
    let (host, port) = match split_host_port(trimmed) {
        Some(pair) => pair,
        None => return false,
    };
    if host.is_empty() {
        return false;
    }
    // A port, when present, must parse as a numeric u16 so `port@target` and
    // similar smuggling patterns cannot slip past the host check.
    if let Some(port_str) = port {
        if port_str.parse::<u16>().is_err() {
            return false;
        }
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        return ip.is_loopback() || ip.is_unspecified();
    }
    host.eq_ignore_ascii_case("localhost")
}

/// Split a `host:port` (or bracketed `[ipv6]:port`) authority into its host
/// and optional port components. Returns `None` if the input is structurally
/// invalid (e.g. an unmatched IPv6 bracket, or unexpected content after `]`).
fn split_host_port(authority: &str) -> Option<(&str, Option<&str>)> {
    let s = authority.trim();
    if let Some(rest) = s.strip_prefix('[') {
        // IPv6 in URL form: `[::1]:6080` or `[::1]`. Require a matching `]`
        // and either end-of-string or exactly `:<port>` after it.
        let (host, after) = rest.split_once(']')?;
        if after.is_empty() {
            return Some((host, None));
        }
        let port = after.strip_prefix(':')?;
        return Some((host, Some(port)));
    }
    // A stray `]` in a non-bracketed authority is malformed.
    if s.contains(']') {
        return None;
    }
    // `host:port` — take everything before the LAST colon.
    match s.rsplit_once(':') {
        Some((host, port)) => Some((host, Some(port))),
        None => Some((s, None)),
    }
}

/// Proxy a plain HTTP `GET http://<authority>/<path>` to the upstream noVNC
/// server, streaming the response body back and preserving the status code and
/// `Content-Type`.
///
/// A `unix:` authority (an approval surface's private socket) is reached over
/// that Unix-domain socket, with `localhost` as the request's host.
async fn proxy_http(authority: String, path: String, query: Option<String>) -> Response {
    // Reassigned only in the Unix-only `unix:` arm below.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = reqwest::Client::builder().timeout(HTTP_PROXY_TIMEOUT);
    let host = match login_surface::unix_endpoint_path(&authority) {
        #[cfg(unix)]
        Some(socket) => {
            builder = builder.unix_socket(socket.to_path_buf());
            "localhost".to_string()
        }
        #[cfg(not(unix))]
        Some(_) => return bad_gateway(),
        None => authority,
    };
    let url = match &query {
        Some(q) if !q.is_empty() => format!("http://{host}/{path}?{q}"),
        _ => format!("http://{host}/{path}"),
    };

    let client = match builder.build() {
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
    held: Option<crate::request_activity::ActivityToken>,
    revoked: Option<crate::hub_login::LoginRevoked>,
    authority: String,
    path: String,
    query: Option<String>,
) -> Response {
    let socket_path =
        login_surface::unix_endpoint_path(&authority).map(std::path::Path::to_path_buf);
    let host = if socket_path.is_some() {
        "localhost"
    } else {
        authority.as_str()
    };
    let upstream_url = match &query {
        Some(q) if !q.is_empty() => format!("ws://{host}/{path}?{q}"),
        _ => format!("ws://{host}/{path}"),
    };
    // noVNC speaks the bare RFB-over-WebSocket subprotocol historically
    // advertised as `binary`; websockify accepts a missing/!binary subprotocol
    // too, so we don't force one here and let the client negotiate.
    upgrade.on_upgrade(move |socket| {
        // Closed when the hub user login it was opened with is revoked
        // (Hub-User-Login.md HUL-AREQ4).
        crate::hub_login::until_login_revoked(revoked, async move {
            // Activity for as long as the relay runs (`crate::request_activity`).
            let _held = held;
            let relayed = match socket_path {
                Some(path) => relay_websocket_over_unix(socket, &path, &upstream_url).await,
                None => relay_websocket(socket, &upstream_url).await,
            };
            if let Err(err) = relayed {
                debug!(%upstream_url, %err, "novnc proxy: websocket relay ended");
            }
        })
    })
}

/// Connect to the upstream WebSocket and relay frames in both directions until
/// either side closes or errors.
pub(crate) async fn relay_websocket(client: WebSocket, upstream_url: &str) -> Result<(), String> {
    let connect = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        tokio_tungstenite::connect_async(upstream_url),
    )
    .await
    .map_err(|_| "upstream websocket connect timed out".to_string())?
    .map_err(|err| format!("upstream websocket connect failed: {err}"))?;
    let (upstream, _resp) = connect;
    relay_frames(client, upstream).await
}

/// [`relay_websocket`] to a WebSocket server listening on the Unix-domain
/// socket `socket` (an approval surface's noVNC bridge, APR-AREQ6);
/// `upstream_url` gives the handshake's path and `Host`.
async fn relay_websocket_over_unix(
    client: WebSocket,
    socket: &std::path::Path,
    upstream_url: &str,
) -> Result<(), String> {
    #[cfg(unix)]
    {
        let connect = async {
            let stream = tokio::net::UnixStream::connect(socket)
                .await
                .map_err(|err| format!("upstream socket connect failed: {err}"))?;
            tokio_tungstenite::client_async(upstream_url, stream)
                .await
                .map_err(|err| format!("upstream websocket handshake failed: {err}"))
        };
        let (upstream, _resp) = tokio::time::timeout(WS_CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| "upstream websocket connect timed out".to_string())??;
        relay_frames(client, upstream).await
    }
    #[cfg(not(unix))]
    {
        let _ = (client, socket, upstream_url);
        Err("a Unix-socket upstream needs a Unix host".to_string())
    }
}

/// Relay frames between the browser's WebSocket and the upstream one in both
/// directions until either side closes or errors.
async fn relay_frames<S>(
    client: WebSocket,
    upstream: tokio_tungstenite::WebSocketStream<S>,
) -> Result<(), String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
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

/// `403` returned when the caller does not own the request-scoped surface.
fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        "not authorized to drive this login request's surface",
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::{
        ScopedUpstream, is_local_authority, resolve_scoped_upstream, split_leading_segment,
    };
    use ah_domain_types::login_surface::{LoginSurface, LoginSurfaceEntry};
    use ah_domain_types::remote_view::{
        RemoteViewConfig, RemoteViewConnectionState, RemoteViewProvider, RemoteViewStatus,
    };

    /// Point `AH_LOGIN_SURFACE_REGISTRY_DIR` at a per-test temp dir so the
    /// request-scoped surface reader resolves an isolated registry.
    struct RegistryDirGuard {
        _temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl RegistryDirGuard {
        fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("surface registry temp dir");
            let previous = std::env::var_os("AH_LOGIN_SURFACE_REGISTRY_DIR");
            unsafe {
                std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", temp_dir.path());
            }
            Self {
                _temp_dir: temp_dir,
                previous,
            }
        }

        fn write(&self, entry: &LoginSurfaceEntry) {
            let path =
                ah_domain_types::login_surface::entry_path(&entry.request_id).expect("entry path");
            std::fs::write(&path, serde_json::to_string_pretty(entry).unwrap()).unwrap();
        }
    }

    impl Drop for RegistryDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(v) => std::env::set_var("AH_LOGIN_SURFACE_REGISTRY_DIR", v),
                    None => std::env::remove_var("AH_LOGIN_SURFACE_REGISTRY_DIR"),
                }
            }
        }
    }

    fn owned_wayvnc_entry(request_id: &str, owner: &str) -> LoginSurfaceEntry {
        // Use our own PID as a guaranteed-live host so the liveness gate passes.
        let live_pid = std::process::id();
        LoginSurfaceEntry {
            request_id: request_id.to_string(),
            owner: Some(owner.to_string()),
            surface: LoginSurface::remote_view(request_id, "gemini"),
            config: Some(RemoteViewConfig {
                provider: RemoteViewProvider::Wayvnc,
                server_endpoint: "127.0.0.1:5900".to_string(),
                host_id: format!("login-{request_id}"),
                access_token: None,
                web_client_url: Some("127.0.0.1:6080".to_string()),
            }),
            status: Some(RemoteViewStatus {
                provider: RemoteViewProvider::Wayvnc,
                state: RemoteViewConnectionState::Connected,
                viewer_count: 0,
                host_pid: Some(live_pid),
            }),
            pids: vec![live_pid],
        }
    }

    /// The request-scoped `/novnc/{id}/…` proxy rejects a caller who is not the
    /// request owner, and admits the owner (per-request authorization,
    /// Interactive-Login-Requests M2).
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn scoped_proxy_rejects_non_owner_and_admits_owner() {
        let _env = crate::test_env::EnvSnapshot::take();
        let guard = RegistryDirGuard::new();
        guard.write(&owned_wayvnc_entry("42", "tenant-a"));

        // A different tenant is forbidden — never learns the surface is live.
        assert_eq!(
            resolve_scoped_upstream("42", Some("tenant-b")),
            ScopedUpstream::Forbidden
        );
        // An anonymous caller is likewise forbidden for an owned surface.
        assert_eq!(
            resolve_scoped_upstream("42", None),
            ScopedUpstream::Forbidden
        );
        // The owner is admitted and gets the live loopback upstream.
        assert_eq!(
            resolve_scoped_upstream("42", Some("tenant-a")),
            ScopedUpstream::Ready("127.0.0.1:6080".to_string())
        );
    }

    /// Per-request authorization (Interactive-Login-Requests M5): the login
    /// surface is drivable ONLY by the request owner, and the owner is bound to
    /// the caller's authenticated tenant — not an opaque string. A different
    /// WebUI session/tenant that knows the request id still cannot drive or even
    /// probe the surface (it is `Forbidden`, indistinguishable from a live one),
    /// while the owning tenant is admitted.
    ///
    /// This is the M5 `test_login_surface_authorized_to_request_owner_only`
    /// acceptance case: it exercises the exact `resolve_scoped_upstream` path the
    /// `/novnc/{id}/…` proxy runs, with the caller identity being the tenant id
    /// the tenant middleware resolves (`tenant_ctx.org_id()`), which is the
    /// same value the M5 create handler binds as the request `owner`.
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn test_login_surface_authorized_to_request_owner_only() {
        let _env = crate::test_env::EnvSnapshot::take();
        let guard = RegistryDirGuard::new();
        // The owner is a concrete tenant id (what the authenticated principal
        // resolves to), bound at raise time by the create handler.
        let owner_tenant = "123e4567-e89b-12d3-a456-426614174000";
        let other_tenant = "00000000-0000-0000-0000-000000000000";
        guard.write(&owned_wayvnc_entry("login-req-9", owner_tenant));

        // The owning tenant — the authenticated principal that raised the request
        // — drives the surface and reaches the live loopback upstream.
        assert_eq!(
            resolve_scoped_upstream("login-req-9", Some(owner_tenant)),
            ScopedUpstream::Ready("127.0.0.1:6080".to_string())
        );

        // A DIFFERENT authenticated tenant/session, even knowing the request id,
        // is Forbidden — it cannot drive the surface and cannot distinguish a live
        // surface from a missing one (both deny), so one tenant's login surface is
        // never reachable across the tenant boundary.
        assert_eq!(
            resolve_scoped_upstream("login-req-9", Some(other_tenant)),
            ScopedUpstream::Forbidden
        );
        // An unauthenticated (anonymous) caller is likewise denied.
        assert_eq!(
            resolve_scoped_upstream("login-req-9", None),
            ScopedUpstream::Forbidden
        );
    }

    /// Concurrent requests each resolve to their own surface — a caller scoped to
    /// one request id never reaches another request's surface.
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn scoped_proxy_isolates_surfaces_by_request_id() {
        let _env = crate::test_env::EnvSnapshot::take();
        let guard = RegistryDirGuard::new();
        guard.write(&owned_wayvnc_entry("100", "tenant-a"));
        guard.write(&owned_wayvnc_entry("200", "tenant-b"));

        // Each owner reaches only their own request's surface.
        assert!(matches!(
            resolve_scoped_upstream("100", Some("tenant-a")),
            ScopedUpstream::Ready(_)
        ));
        assert_eq!(
            resolve_scoped_upstream("200", Some("tenant-a")),
            ScopedUpstream::Forbidden
        );
        // An unknown request id is simply unavailable.
        assert_eq!(
            resolve_scoped_upstream("999", Some("tenant-a")),
            ScopedUpstream::Unavailable
        );
    }

    /// A surface whose host PID is dead resolves as unavailable even for the
    /// owner — the surface's liveness is honoured.
    #[test]
    #[serial_test::serial(env, login_surface_registry)]
    fn scoped_proxy_reports_unavailable_when_host_pid_dead() {
        let _env = crate::test_env::EnvSnapshot::take();
        let guard = RegistryDirGuard::new();
        let mut entry = owned_wayvnc_entry("7", "tenant-a");
        // A very-high PID that is overwhelmingly unlikely to be live.
        entry.pids = vec![4_000_000_000];
        if let Some(status) = entry.status.as_mut() {
            status.host_pid = Some(4_000_000_000);
        }
        guard.write(&entry);

        assert_eq!(
            resolve_scoped_upstream("7", Some("tenant-a")),
            ScopedUpstream::Unavailable
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn split_leading_segment_extracts_request_id_prefix() {
        assert_eq!(split_leading_segment("42/vnc.html"), ("42", "vnc.html"));
        assert_eq!(split_leading_segment("42/websockify"), ("42", "websockify"));
        assert_eq!(split_leading_segment("42"), ("42", ""));
        assert_eq!(split_leading_segment("vnc.html"), ("vnc.html", ""));
        assert_eq!(split_leading_segment("42/app/ui.js"), ("42", "app/ui.js"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn accepts_loopback_and_unspecified_authorities() {
        assert!(is_local_authority("127.0.0.1:6080"));
        assert!(is_local_authority("127.1.2.3:6080"));
        assert!(is_local_authority("0.0.0.0:6080"));
        assert!(is_local_authority("localhost:6080"));
        assert!(is_local_authority("LOCALHOST"));
        assert!(is_local_authority("[::1]:6080"));
        assert!(is_local_authority("[::]:6080"));
        assert!(is_local_authority("::1"));
        assert!(is_local_authority("::"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rejects_non_loopback_authorities() {
        // Public IPs.
        assert!(!is_local_authority("1.2.3.4:80"));
        assert!(!is_local_authority("8.8.8.8:80"));
        // AWS metadata endpoint - the canonical SSRF target.
        assert!(!is_local_authority("169.254.169.254:80"));
        // Documentation range (TEST-NET-3).
        assert!(!is_local_authority("203.0.113.1:80"));
        // Arbitrary hostnames.
        assert!(!is_local_authority("example.com:80"));
        assert!(!is_local_authority("attacker.local:6080"));
        // Empty / malformed.
        assert!(!is_local_authority(""));
        assert!(!is_local_authority("   "));
    }

    /// SSRF regression: an authority that "looks loopback" up to the last
    /// colon but hides a `userinfo@target` payload must be rejected. Without
    /// this guard, `reqwest`/`url` parses `http://<authority>/...` per
    /// RFC 3986 as `userinfo="127.0.0.1:6080"` + `host="169.254.169.254"`,
    /// turning the same-origin proxy into an SSRF gadget for the cloud
    /// metadata endpoint. A file-level attacker that planted a malicious
    /// `web_client_url` in the remote-view state file would otherwise ride
    /// that path.
    #[test]
    #[serial_test::parallel(env)]
    fn rejects_userinfo_smuggling_bypass() {
        // Canonical bypass: loopback-looking host, real destination hidden
        // in what looks like a port.
        assert!(!is_local_authority("127.0.0.1:6080@169.254.169.254"));
        assert!(!is_local_authority("127.0.0.1:80@evil.com"));
        assert!(!is_local_authority("localhost:80@evil.com"));
        assert!(!is_local_authority("0.0.0.0:6080@169.254.169.254"));
        // Bracketed IPv6 with userinfo smuggling.
        assert!(!is_local_authority("[::1]:6080@evil.com"));
        // Bare `@` in an otherwise loopback-shaped host is also refused.
        assert!(!is_local_authority("127.0.0.1@evil.com"));
        assert!(!is_local_authority("localhost@evil.com"));
        // Path/query/fragment characters inside the authority slot are
        // structurally invalid for an authority and must be refused so
        // `format!("http://{authority}/...")` cannot be redirected via a
        // reinterpreted URL structure.
        assert!(!is_local_authority("127.0.0.1:6080/../attacker"));
        assert!(!is_local_authority("127.0.0.1:6080?redir=evil"));
        assert!(!is_local_authority("127.0.0.1:6080#evil"));
        assert!(!is_local_authority("127.0.0.1 evil.com"));
        // A non-numeric port must also be rejected (the loopback host check
        // would otherwise pass) so callers cannot smuggle intent into the
        // port component.
        assert!(!is_local_authority("127.0.0.1:notaport"));
        assert!(!is_local_authority("localhost:port"));
    }
}
