// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The person opens a browser handoff's live page through the daemon
//! (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
//! person"; `specs/Browser-Automation/README.md` § "User Intervention —
//! Remote Display").
//!
//! The Electron host serves each handoff's remote view (a CDP-screencast
//! control page and its WebSocket) on `127.0.0.1` only, behind a 256-bit
//! token (`electron-app/src/main/browser-automation/remote-view.ts`). The
//! person approving may be on another device, signed in to the WebUI. These
//! routes serve that view to them from the daemon's own origin, behind the
//! person's UI credential, never behind the token alone:
//!
//! - `GET /api/v1/notifications/{id}/remote-view`: the control page.
//! - `GET /api/v1/notifications/{id}/remote-view/ws`: its WebSocket (the
//!   page connects to its own URL plus `/ws`), relayed both ways to the
//!   view's.
//!
//! What a request must carry, in this order (each refusal is audited as
//! `handoff_view_refused` with its reason):
//!
//! 1. **A `Host` this daemon answers to** ([`host_is_allowed`]): an IP literal,
//!    `localhost`, the host of the configured public base URL or canonical
//!    origin, or one listed in `AH_DAEMON_ALLOWED_HOSTS`. A DNS-rebinding
//!    page names its own host and is refused (`421`), as the view itself
//!    refuses a foreign `Host`.
//! 2. **No foreign `Origin`**: when present it must be this `Host`'s origin
//!    (`http` or `https`); the WebSocket must present one (`403`). This is the
//!    cross-site WebSocket hijacking defence the view applies to its own
//!    socket.
//! 3. **The person's UI credential** ([`crate::data_auth::person_ui_credential`]):
//!    the desktop app's `AhUiToken`, or the WebUI's session cookie on a
//!    request that is not cross-site (`Sec-Fetch-Site` `same-origin` or
//!    `none`), on a single-user daemon. No credential, an agent's session or
//!    SDK token, or the cookie on a cross-site request is `401`. A session
//!    therefore never reaches a view, its own or another's.
//! 4. **An open person-answered request with a remote view that one of this
//!    daemon's own browser helpers raised**: the notification is a handoff
//!    (`answer_by = "person"`), not terminal, its
//!    `payload.extras.visual_handoff_url` is a remote view's loopback URL
//!    ([`ah_notification_routing::session_handoff::remote_view_endpoint`]),
//!    and its `payload.extras.raised_by_host` attestation verifies against a
//!    helper the daemon is running now, for the session and the view URL the
//!    request names, or, for a request that names no session, against a
//!    person's terminal command registered with a UI credential that is
//!    still live (`POST /api/v1/browser-handoff-hosts`, below;
//!    [`crate::handoff_hosts`]); otherwise `404`. A request
//!    inserted any other way (the loopback `POST /api/v1/notifications`
//!    takes one from an unauthenticated caller) is never proxied, so no
//!    process can put a page of its own in front of the person through the
//!    daemon. The daemon forwards only to `127.0.0.1:<port>` with that token;
//!    nothing in the request chooses where.
//!
//! The page is fetched from the view and served with the daemon's own
//! Content-Security-Policy: `sandbox allow-scripts`, so the page runs in an
//! opaque origin and no script of it ever runs in the daemon's origin (it
//! cannot read the daemon's cookies or storage, and its requests to the
//! daemon are cross-site, which the person's cookie credential refuses;
//! <https://www.w3.org/TR/CSP3/#directive-sandbox>,
//! <https://html.spec.whatwg.org/multipage/browsers.html#sandboxing>), the
//! view's script nonce, `connect-src` limited to this host (the view's own
//! names its loopback address, which the person's browser cannot reach),
//! `frame-ancestors 'none'`, no referrer, no caching. An opaque origin's
//! WebSocket presents `Origin: null` and no cookie, so the page carries a
//! one-time ticket the daemon issued with it (`<meta name="ah-view-ticket">`,
//! [`crate::handoff_hosts::HandoffHosts::issue_ticket`]) and its socket
//! presents it (`?ticket=`). A socket is admitted with a valid ticket for
//! this notification, or, for a non-browser client such as the desktop app,
//! with the person's credential and this host's own `Origin`. The upstream
//! WebSocket is opened without an `Origin` (which the view accepts, as it
//! does from a non-browser client); the browser's was checked here. The
//! view's token never reaches the person's browser: it is not in any URL,
//! header or body the daemon sends.

use std::net::IpAddr;
use std::time::Duration;

use axum::{
    Extension,
    body::Body,
    extract::{Path, Query, State, ws::WebSocketUpgrade},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use tracing::warn;

use crate::state::AppState;
use ah_local_db::TenantContext;
use ah_notification_routing::session_handoff::{RemoteViewEndpoint, remote_view_endpoint};
use ah_notification_routing::{VISUAL_HANDOFF_URL_EXTRAS_KEY, requires_person_answer};

/// Extra hosts the daemon answers to, comma separated (`ah.example.lan`).
pub const ALLOWED_HOSTS_ENV: &str = "AH_DAEMON_ALLOWED_HOSTS";
/// Bound on fetching the control page from the view.
const PAGE_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest control page accepted from the view (it is a few KiB).
const MAX_PAGE_BYTES: usize = 256 * 1024;

/// Why a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    Host,
    Origin,
    Credential,
    NoView,
    /// A handoff no helper of this daemon raised (module docs, check 4).
    NotRaisedByHost,
    Upstream,
}

impl Refusal {
    fn reason(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Origin => "origin",
            Self::Credential => "credential",
            Self::NoView => "no_view",
            Self::NotRaisedByHost => "not_raised_by_host",
            Self::Upstream => "upstream",
        }
    }

    fn response(self) -> Response {
        let (status, text) = match self {
            Self::Host => (
                StatusCode::MISDIRECTED_REQUEST,
                "this daemon does not answer to that host name",
            ),
            Self::Origin => (StatusCode::FORBIDDEN, "cross-origin request refused"),
            Self::Credential => (
                StatusCode::UNAUTHORIZED,
                "sign in to the Agent Harbor inbox to open the live page",
            ),
            Self::NoView | Self::NotRaisedByHost => {
                (StatusCode::NOT_FOUND, "no live page for this request")
            }
            Self::Upstream => (StatusCode::BAD_GATEWAY, "the live page is not reachable"),
        };
        let mut response = (status, text).into_response();
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
        response
    }
}

fn refuse(refusal: Refusal, id: &str) -> Response {
    warn!(
        target: "ah_audit",
        event = "handoff_view_refused",
        notification_id = %id,
        reason = refusal.reason(),
        "refused a request for a handoff's live page"
    );
    refusal.response()
}

/// The host part of a `Host` header value (`[::1]:8080` → `::1`), lowercase.
fn host_name(authority: &str) -> Option<String> {
    let authority = authority.trim();
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| matches!(b, b'@' | b'/' | b'?' | b'#' | b'\\') || b.is_ascii_whitespace())
    {
        return None;
    }
    let url = url::Url::parse(&format!("http://{authority}/")).ok()?;
    let host = url.host_str()?.trim_start_matches('[').trim_end_matches(']');
    Some(host.to_ascii_lowercase())
}

/// Whether `authority` (a `Host` header) names this daemon (module docs).
/// IP literals are always accepted: DNS rebinding needs a name the attacker
/// controls, and a page served under an IP literal is of that origin.
pub fn host_is_allowed(state: &AppState, authority: &str) -> bool {
    let Some(host) = host_name(authority) else {
        return false;
    };
    if host.parse::<IpAddr>().is_ok() || host == "localhost" {
        return true;
    }
    let configured = [
        state.config.public_base_url.as_deref(),
        state.config.platform.canonical_origin.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|base| url::Url::parse(base).ok())
    .filter_map(|url| url.host_str().map(str::to_ascii_lowercase));
    let listed = std::env::var(ALLOWED_HOSTS_ENV)
        .unwrap_or_default()
        .split(',')
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>();
    configured.chain(listed).any(|allowed| allowed == host)
}

/// Whether `origin` is `authority`'s own origin, over either scheme (the
/// daemon may be behind a TLS-terminating proxy).
fn origin_matches(origin: &str, authority: &str) -> bool {
    let authority = authority.trim().to_ascii_lowercase();
    let origin = origin.trim().to_ascii_lowercase();
    origin == format!("http://{authority}") || origin == format!("https://{authority}")
}

/// Check 1 of the module docs; the `Host` value on success.
fn check_host<'a>(state: &AppState, headers: &'a HeaderMap) -> Result<&'a str, Refusal> {
    let host = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or(Refusal::Host)?;
    if !host_is_allowed(state, host) {
        return Err(Refusal::Host);
    }
    Ok(host)
}

/// Checks 1–3 of the module docs; the `Host` value on success.
fn check_request(
    state: &AppState,
    headers: &HeaderMap,
    require_origin: bool,
) -> Result<String, Refusal> {
    let host = check_host(state, headers)?;
    match headers.get(header::ORIGIN).map(|value| value.to_str()) {
        Some(Ok(origin)) if origin_matches(origin, host) => {}
        Some(_) => return Err(Refusal::Origin),
        None if require_origin => return Err(Refusal::Origin),
        None => {}
    }
    crate::data_auth::person_ui_credential(state, headers, &Method::GET)
        .ok_or(Refusal::Credential)?;
    Ok(host.to_string())
}

/// The organization a request is made in.
fn org_of(tenant: Option<&Extension<TenantContext>>) -> String {
    tenant
        .map(|Extension(tenant)| tenant.clone())
        .unwrap_or_default()
        .org_id()
        .as_str()
        .to_string()
}

/// Check 4: the open handoff's view endpoint, when one of this daemon's
/// running helpers raised it.
async fn view_of(state: &AppState, org: &str, id: &str) -> Result<RemoteViewEndpoint, Refusal> {
    let id = uuid::Uuid::parse_str(id).map_err(|_| Refusal::NoView)?;
    let store = state.notification_routes.clone().ok_or(Refusal::NoView)?;
    let notification = store
        .get_notification(org, id)
        .await
        .map_err(|_| Refusal::NoView)?
        .ok_or(Refusal::NoView)?;
    if !requires_person_answer(&notification) || notification.state.is_terminal() {
        return Err(Refusal::NoView);
    }
    let extras = &notification.payload.extras;
    let url = extras
        .get(VISUAL_HANDOFF_URL_EXTRAS_KEY)
        .and_then(serde_json::Value::as_str)
        .ok_or(Refusal::NoView)?;
    let endpoint = remote_view_endpoint(url).ok_or(Refusal::NoView)?;
    let live = |credential: &crate::data_auth::UiCredentialId| {
        state.ui_auth.credential_is_live(credential)
    };
    if !state.handoff_hosts.attests(org, extras, url, &live) {
        return Err(Refusal::NotRaisedByHost);
    }
    Ok(endpoint)
}

/// What a person's terminal command must present to register its handoff
/// view (`crate::handoff_hosts`, "A person's terminal command"): a `Host`
/// this daemon answers to, no `Origin` (no web page registers a view), and
/// the person's UI credential as an `AhUiToken` (the connection-bound token
/// the daemon mints on its control socket for an attested, unsandboxed
/// process; the WebUI's cookie is not taken). Returns the credential.
fn terminal_host_credential(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> Result<crate::data_auth::UiCredentialId, Refusal> {
    check_host(state, headers)?;
    if headers.contains_key(header::ORIGIN) {
        return Err(Refusal::Origin);
    }
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .strip_prefix(crate::data_auth::UI_TOKEN_SCHEME)
                .is_some_and(|rest| rest.starts_with(' '))
        });
    if !bearer {
        return Err(Refusal::Credential);
    }
    crate::data_auth::person_ui_credential(state, headers, method).ok_or(Refusal::Credential)
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

/// `POST /api/v1/browser-handoff-hosts`: register a person's terminal
/// command whose handoffs' views this daemon may then serve
/// (`crate::handoff_hosts::HandoffHosts::register_terminal_host`). Answers
/// `{ "id", "key", "org" }`; the key is the registration's secret.
pub async fn register_terminal_host(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    headers: HeaderMap,
) -> Response {
    let credential = match terminal_host_credential(&state, &headers, &Method::POST) {
        Ok(credential) => credential,
        Err(refusal) => return refuse(refusal, "-"),
    };
    let org = org_of(tenant.as_ref());
    let live = |credential: &crate::data_auth::UiCredentialId| {
        state.ui_auth.credential_is_live(credential)
    };
    match state.handoff_hosts.register_terminal_host(&org, credential, &live) {
        Ok((id, key)) => {
            tracing::info!(
                target: "ah_audit",
                event = "handoff_terminal_host_registered",
                host_id = %id,
                credential = %credential.short(),
                "registered a person's terminal command as a handoff view host"
            );
            no_store(
                axum::Json(serde_json::json!({ "id": id, "key": key.as_str(), "org": org }))
                    .into_response(),
            )
        }
        Err(crate::handoff_hosts::TerminalHostError::TooMany) => no_store(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "too many terminal handoff hosts are registered",
            )
                .into_response(),
        ),
    }
}

/// `DELETE /api/v1/browser-handoff-hosts/{id}`: end a terminal command's
/// registration; only the credential that made it can.
pub async fn unregister_terminal_host(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let credential = match terminal_host_credential(&state, &headers, &Method::DELETE) {
        Ok(credential) => credential,
        Err(refusal) => return refuse(refusal, "-"),
    };
    if state.handoff_hosts.unregister_terminal_host(&id, &credential) {
        no_store(StatusCode::NO_CONTENT.into_response())
    } else {
        no_store((StatusCode::NOT_FOUND, "no such registration").into_response())
    }
}

/// The `<meta>` carrying the page's one-time socket ticket, put right after
/// the upstream page's `<head>`; `None` when the page has no `<head>`.
fn with_ticket(page: &[u8], ticket: &str) -> Option<Vec<u8>> {
    const HEAD: &[u8] = b"<head>";
    let at = page.windows(HEAD.len()).position(|window| window == HEAD)? + HEAD.len();
    // The ticket is hex, so it needs no escaping in an attribute.
    debug_assert!(ticket.bytes().all(|b| b.is_ascii_hexdigit()));
    let meta = format!("<meta name=\"ah-view-ticket\" content=\"{ticket}\">");
    let mut out = Vec::with_capacity(page.len() + meta.len());
    out.extend_from_slice(&page[..at]);
    out.extend_from_slice(meta.as_bytes());
    out.extend_from_slice(&page[at..]);
    Some(out)
}

/// The script nonce of the view's Content-Security-Policy.
fn script_nonce(csp: &str) -> Option<String> {
    csp.split(';').find_map(|directive| {
        let mut parts = directive.split_whitespace();
        (parts.next()? == "script-src").then_some(())?;
        parts.find_map(|source| {
            let nonce = source.strip_prefix("'nonce-")?.strip_suffix('\'')?;
            nonce
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
                .then(|| nonce.to_string())
        })
    })
}

/// The page's policy, from the daemon's origin `host` (module docs). The
/// `sandbox` directive without `allow-same-origin` puts the page in an
/// opaque origin; `allow-scripts` lets its own (nonce'd) script run there.
fn page_policy(nonce: &str, host: &str) -> String {
    format!(
        "sandbox allow-scripts; default-src 'none'; script-src 'nonce-{nonce}'; \
         style-src 'unsafe-inline'; img-src data:; connect-src 'self' ws://{host} wss://{host}; \
         frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    )
}

/// The query of the view's socket.
#[derive(Debug, Default, serde::Deserialize)]
pub struct SocketQuery {
    ticket: Option<String>,
}

/// `GET /api/v1/notifications/{id}/remote-view`.
pub async fn page(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let host = match check_request(&state, &headers, false) {
        Ok(host) => host,
        Err(refusal) => return refuse(refusal, &id),
    };
    let org = org_of(tenant.as_ref());
    let view = match view_of(&state, &org, &id).await {
        Ok(view) => view,
        Err(refusal) => return refuse(refusal, &id),
    };
    let client = match reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(PAGE_FETCH_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(_) => return refuse(Refusal::Upstream, &id),
    };
    let upstream = format!("http://127.0.0.1:{}/handoff/{}", view.port, view.token);
    let fetched = match client.get(&upstream).send().await {
        Ok(response) if response.status() == reqwest::StatusCode::OK => response,
        _ => return refuse(Refusal::Upstream, &id),
    };
    let nonce = fetched
        .headers()
        .get(reqwest::header::CONTENT_SECURITY_POLICY)
        .and_then(|value| value.to_str().ok())
        .and_then(script_nonce);
    let html = fetched
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("text/html"));
    let (Some(nonce), true) = (nonce, html) else {
        return refuse(Refusal::Upstream, &id);
    };
    let body = match fetched.bytes().await {
        Ok(body) if body.len() <= MAX_PAGE_BYTES => body,
        _ => return refuse(Refusal::Upstream, &id),
    };
    let Some(body) = with_ticket(&body, &state.handoff_hosts.issue_ticket(&org, &id)) else {
        return refuse(Refusal::Upstream, &id);
    };
    tracing::info!(
        target: "ah_audit",
        event = "handoff_view_opened",
        notification_id = %id,
        "the person opened a handoff's live page through the daemon"
    );
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_FRAME_OPTIONS, "DENY")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, page_policy(&nonce, &host))
        .body(Body::from(body))
        .unwrap_or_else(|_| Refusal::Upstream.response())
}

/// `GET /api/v1/notifications/{id}/remote-view/ws` (a WebSocket upgrade).
// One argument per axum extractor.
#[allow(clippy::too_many_arguments)]
pub async fn socket(
    State(state): State<AppState>,
    tenant: Option<Extension<TenantContext>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<SocketQuery>,
    upgrade_activity: Option<Extension<crate::request_activity::UpgradeActivity>>,
    login: Option<Extension<crate::hub_login::LoginRevoked>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let org = org_of(tenant.as_ref());
    // The page's own socket: the ticket its page request was issued, from
    // the page's opaque origin (`Origin: null`) or this host's. Otherwise a
    // non-browser client's: the person's credential and this host's Origin.
    let admitted = match query.ticket.as_deref() {
        Some(ticket) => check_host(&state, &headers).and_then(|host| {
            match headers.get(header::ORIGIN).map(|value| value.to_str()) {
                Some(Ok("null")) => Ok(()),
                Some(Ok(origin)) if origin_matches(origin, host) => Ok(()),
                _ => Err(Refusal::Origin),
            }?;
            if state.handoff_hosts.redeem_ticket(ticket, &org, &id) {
                Ok(())
            } else {
                Err(Refusal::Credential)
            }
        }),
        None => check_request(&state, &headers, true).map(|_| ()),
    };
    if let Err(refusal) = admitted {
        return refuse(refusal, &id);
    }
    let view = match view_of(&state, &org, &id).await {
        Ok(view) => view,
        Err(refusal) => return refuse(refusal, &id),
    };
    let upstream = format!("ws://127.0.0.1:{}/handoff/{}/ws", view.port, view.token);
    let held = crate::request_activity::hold_upgraded(upgrade_activity);
    // Closed when the hub user login it was opened with is revoked
    // (Hub-User-Login.md HUL-AREQ4).
    let revoked = login.map(|Extension(revoked)| revoked);
    upgrade.on_upgrade(move |client| {
        crate::hub_login::until_login_revoked(revoked, async move {
            let _held = held;
            if let Err(error) =
                crate::handlers::novnc_proxy::relay_websocket(client, &upstream).await
            {
                tracing::debug!(%error, "handoff view relay ended");
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_names_are_parsed_strictly() {
        assert_eq!(host_name("127.0.0.1:8080").as_deref(), Some("127.0.0.1"));
        assert_eq!(host_name("[::1]:8080").as_deref(), Some("::1"));
        assert_eq!(
            host_name("Daemon.Example.Lan").as_deref(),
            Some("daemon.example.lan")
        );
        for bad in ["", "a b", "x@127.0.0.1", "127.0.0.1/x", "h?x", "h#x"] {
            assert_eq!(host_name(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn an_origin_matches_only_its_own_host() {
        assert!(origin_matches("http://127.0.0.1:8080", "127.0.0.1:8080"));
        assert!(origin_matches("https://ah.example.lan", "ah.example.lan"));
        assert!(!origin_matches("http://127.0.0.1:8081", "127.0.0.1:8080"));
        assert!(!origin_matches("http://evil.example", "127.0.0.1:8080"));
        assert!(!origin_matches("null", "127.0.0.1:8080"));
    }

    #[test]
    fn the_views_nonce_is_taken_and_the_policy_names_only_this_origin() {
        let upstream = "default-src 'none'; script-src 'nonce-AbC+/9=='; style-src 'unsafe-inline'; \
                        img-src data:; connect-src ws://127.0.0.1:5555 http://127.0.0.1:5555; frame-ancestors 'none'";
        assert_eq!(script_nonce(upstream).as_deref(), Some("AbC+/9=="));
        assert_eq!(script_nonce("script-src 'nonce-a\"b'"), None);
        assert_eq!(script_nonce("default-src 'none'"), None);
        let policy = page_policy("AbC+/9==", "127.0.0.1:8080");
        assert!(policy.starts_with("sandbox allow-scripts;"), "{policy}");
        assert!(!policy.contains("allow-same-origin"), "{policy}");
        assert!(policy.contains("connect-src 'self' ws://127.0.0.1:8080 wss://127.0.0.1:8080;"));
        assert!(!policy.contains("5555"));
        assert!(policy.contains("frame-ancestors 'none'"));
    }

    #[test]
    fn the_ticket_is_put_in_the_pages_head() {
        let page =
            b"<!doctype html>\n<html><head><meta charset=\"utf-8\"></head><body></body></html>";
        let out = String::from_utf8(with_ticket(page, "abc123").unwrap()).unwrap();
        assert!(
            out.contains("<head><meta name=\"ah-view-ticket\" content=\"abc123\"><meta charset"),
            "{out}"
        );
        assert!(with_ticket(b"<html><body></body></html>", "abc123").is_none());
    }
}
