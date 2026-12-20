// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Daemon authentication for data endpoints (Sensitive Data Sources, SDS5).
//!
//! A *data endpoint* serves the content of a sensitive data source: today
//! `/api/v1/chat-history/*`, which serves the `llm-chat-history` and
//! `session-history` sources, `/api/v1/account-limits/*`, which serves the
//! `account-limits` source, the reads (`GET`, `HEAD`) of
//! `/api/v1/credentials/*` and `/api/v1/account-picker`, which serve the same
//! source (the credential registry's accounts), the reads of the fleet balance
//! (`/api/v1/fleet/balance`, `/api/v1/fleet/events`), which serve it as well
//! (the fleet's accounts and their verdicts), and the reads of the session search
//! (`/api/v1/search/sessions`, `/api/v1/sessions/{id}/excerpt`), which serve
//! the `session-history` source. On a single-user daemon every other REST route
//! still takes the unauthenticated tenant-zero path when no REST credential is
//! configured; data endpoints never do (SDS-AREQ5). They accept:
//!
//! * a **session capability token** (`Authorization: AhSessionToken …`) that
//!   lists every source the endpoint serves, for a session that has not ended;
//! * a **UI credential**: the Electron GUI's token
//!   (`Authorization: AhUiToken …`) or the WebUI's `ah_ui_session` cookie
//!   (`GET`/`HEAD` only, plus the account limits refresh `POST`s from the
//!   WebUI's own page: [`OPEN_QUESTION_1_WEBUI_COOKIE_ON_REFRESH_POSTS`]),
//!   both minted by [`UiAuth`] over the daemon's control socket, never over
//!   HTTP;
//! * a **REST credential** (`ApiKey`, `Bearer`), but only when REST
//!   authentication is configured, so that the tenant middleware has validated
//!   it.
//!
//! The daemon also serves the application on a second, **token-only** loopback
//! port, the *session listener* ([`session_listener_gate`]). It is the only
//! daemon port a sandbox can reach: the main port's other routes are
//! unauthenticated, so exposing it would expose them all. Every server that
//! launches sessions serves one and tells each session it launches its
//! address ([`SessionListenerSlot`]).
//!
//! The design and its rationale are in `specs/Sensitive-Data-Sources.md`,
//! § "Daemon authentication as implemented (SDS5)".

use crate::config::DeploymentMode;
use crate::error::ServerError;
use crate::middleware::tenant::{AuthenticatedTenantPrincipal, RequestPrincipal};
use crate::state::AppState;
use ah_local_db::{TeamContext, TenantContext};
use axum::{
    extract::{Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use rand::RngCore as _;
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// The data source of web LLM conversations and `ah ask` consultations.
pub const LLM_CHAT_HISTORY_SOURCE: &str = "llm-chat-history";
/// The data source of coding-session transcripts and recordings.
pub const SESSION_HISTORY_SOURCE: &str = "session-history";
/// The data source of the account limits dashboard: every account's usage-limit
/// windows and credential expiry (`specs/Account-Limits-Dashboard.md` § REST
/// API). Account names, aliases and plan tiers are the operator's private data.
pub const ACCOUNT_LIMITS_SOURCE: &str = "account-limits";
/// The screen-activity archive data source (SDS16/SDS17), served on its own
/// route under the history tree.
pub const SCREEN_ACTIVITY_SOURCE: &str = "screen-activity";

/// `Authorization` scheme of a session capability token.
pub const SESSION_TOKEN_SCHEME: &str = "AhSessionToken";
/// `Authorization` scheme of a Manager SDK token (`crate::sdk_auth`).
pub const SDK_TOKEN_SCHEME: &str = "AhSdkToken";
/// `Authorization` scheme of the Electron GUI's token.
pub const UI_TOKEN_SCHEME: &str = "AhUiToken";
/// The WebUI's session cookie, set by the one-time login exchange.
pub const UI_SESSION_COOKIE: &str = "ah_ui_session";
/// Environment variable carrying a launched session's capability token.
pub const SESSION_TOKEN_ENV: &str = "AH_SESSION_TOKEN";
/// Environment variable naming the daemon's session listener (`…/api/v1`).
pub const SESSION_URL_ENV: &str = "AH_DAEMON_SESSION_URL";
/// SDS7: environment variable naming a launched session's granted data
/// sources (a JSON array), for the launcher to expose the granted directory
/// sources and hide the rest (`ah_cli::agent::data_source_grant`). Only
/// sources the configuration offers to agents are listed, the same set the
/// capability token names.
pub const DATA_SOURCE_GRANT_ENV: &str = "AH_DATA_SOURCE_GRANT";
/// The one-time login exchange (`GET …?code=`), the only UI-auth HTTP route.
pub const UI_LOGIN_PATH: &str = "/api/v1/auth/ui-login";

/// How long a WebUI login code stays redeemable.
pub const LOGIN_CODE_TTL: Duration = Duration::from_secs(120);
/// How long a WebUI session or a GUI token stays valid.
pub const UI_SESSION_TTL: Duration = Duration::from_secs(12 * 60 * 60);
/// Upper bound on outstanding UI secrets, so a misbehaving local client that
/// keeps minting cannot grow the daemon's memory without bound. A mint beyond
/// it is refused (`503`), which locks every UI out until secrets expire or are
/// revoked; short-lived clients therefore use connection-bound GUI tokens,
/// which the control socket revokes when they disconnect ([`UiAuth::revoke`]).
pub const MAX_OUTSTANDING_UI_SECRETS: usize = 4096;

const BOTH_HISTORY_SOURCES: &[&str] = &[LLM_CHAT_HISTORY_SOURCE, SESSION_HISTORY_SOURCE];
const ACCOUNT_LIMITS_SOURCES: &[&str] = &[ACCOUNT_LIMITS_SOURCE];
const SESSION_HISTORY_SOURCES: &[&str] = &[SESSION_HISTORY_SOURCE];
/// The screen-activity search route serves only the `screen-activity` source
/// (SDS17); a session token must list it (at least one of the required set).
const SCREEN_ACTIVITY_SOURCES: &[&str] = &[SCREEN_ACTIVITY_SOURCE];
/// The screen-activity read tree, under the history path so a session token
/// needs only to list one of its sources ([`requires_every_source`]).
pub const SCREEN_ACTIVITY_PATH: &str = "/api/v1/history/screen-activity";

/// The session search (Fleet-Session-Archive FSA5,
/// `specs/Fleet-Session-Archive.md` §4): ranked hits with matched snippets
/// from the session index, the coding-session entries of the chat history
/// store.
pub const SESSION_SEARCH_PATH: &str = "/api/v1/search/sessions";

/// The last segment of a session's excerpt route,
/// `/api/v1/sessions/{id}/excerpt` (`ah session show --around`).
pub const SESSION_EXCERPT_SEGMENT: &str = "excerpt";

/// Whether `path` is exactly `/api/v1/sessions/{id}/excerpt` for one non-empty
/// `{id}` segment, as the router matches it. Every other route under
/// `/api/v1/sessions/` keeps its own model, so this never matches a prefix.
pub fn is_session_excerpt_route(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/sessions/") else {
        return false;
    };
    let mut segments = rest.split('/');
    let session = segments.next().unwrap_or_default();
    !session.is_empty()
        && segments.next() == Some(SESSION_EXCERPT_SEGMENT)
        && segments.next().is_none()
}

/// Whether `path` is one of the session search's two read routes, which
/// serve the `session-history` source (see [`data_endpoint_sources`]).
pub fn is_session_search_route(path: &str) -> bool {
    path == SESSION_SEARCH_PATH || is_session_excerpt_route(path)
}

/// The history tree of the conversation model (SDS8): `ah history`, `ah mcp
/// history` and every per-source history read.
pub const HISTORY_PATH: &str = "/api/v1/history";

/// Whether a session token must list **every** source the data endpoint at
/// `path` serves (`true`), or at least one of them (`false`: the history tree,
/// whose handlers serve only the sources the token lists).
pub fn requires_every_source(path: &str) -> bool {
    !path
        .strip_prefix(HISTORY_PATH)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The live chat tools that also search the history for a session holding a
/// grant (SDS8, `specs/Sensitive-Data-Sources.md` § "Delivery to agents"):
/// `chat_search_messages` and `chat_recent_history`. On a single-user daemon
/// (and on the session listener) they accept a session capability token,
/// which every other non-data route refuses; without one they keep the tenant
/// middleware's model.
pub const SESSION_TOOL_PATHS: &[&str] = &[
    "/api/v1/chat/tools/search-messages",
    "/api/v1/chat/tools/recent-history",
];

/// Whether a `method` request to `path` is a live chat tool that takes a
/// session token ([`SESSION_TOOL_PATHS`]).
pub fn is_session_tool_route(method: &Method, path: &str) -> bool {
    *method == Method::POST && SESSION_TOOL_PATHS.contains(&path)
}

/// Whether a `method` request to `path` is one of the Manager's conversation
/// and AREQ routes that an agent session may call with its capability token
/// (`specs/REST-Service/API.md` § Who may decide, and the session listener;
/// agent-upgrades P3, 2026-11-18, SDS5 owner's sign-off pending): reading the
/// AREQ ledger and the active branches, and listing, reading, starting, posting
/// to, settling and reopening Manager conversations. Deciding on an AREQ
/// (`approve`, `reject`, reword) is never among them: that is the operator's.
/// The handlers derive who is calling from the token's session, never from
/// the request body ([`DataPrincipal::AgentSession`]).
///
/// A session token is admitted on these routes only for a session whose
/// execution contract names the Manager as its launch caller
/// ([`manager_session`]), never for one that merely carries the
/// `ah.manager.role` label, which any task launch can set; any other session
/// is admitted on the routes it asks on ([`is_session_ask_route`]).
pub fn is_session_manager_route(method: &Method, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/") else {
        return false;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let get = *method == Method::GET;
    let post = *method == Method::POST;
    match segments.as_slice() {
        ["areqs"] | ["areqs", _] | ["active-branches"] | ["initiatives"] => get,
        ["manager", "conversations"] => get || post,
        ["manager", "conversations", id] => get && !id.is_empty(),
        ["manager", "conversations", id, "turns"] => (get || post) && !id.is_empty(),
        ["manager", "conversations", id, "events"] => get && !id.is_empty(),
        ["manager", "conversations", id, "settle" | "reopen"] => post && !id.is_empty(),
        _ => false,
    }
}

/// Whether `method` `path` is a Manager conversation route an agent session
/// that is not the Manager's may call with its capability token to ask the
/// Manager a question (`ah manager ask`; `specs/REST-Service/API.md`
/// § `POST /api/v1/manager/conversations`, "A session asks"): starting a
/// conversation, reading one, its turns and its events stream, and adding a
/// turn. The handlers keep such a session to the conversations it asked
/// (`404` for any other). Every other Manager route is `403` to it. The
/// session listener admits these as a subset of [`is_session_manager_route`]
/// (`specs/Sensitive-Data-Sources.md` § "Session listener").
pub fn is_session_ask_route(method: &Method, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/manager/conversations") else {
        return false;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    let get = *method == Method::GET;
    let post = *method == Method::POST;
    match segments.as_slice() {
        [""] => post,
        ["", id] => get && !id.is_empty(),
        ["", id, "turns"] => (get || post) && !id.is_empty(),
        ["", id, "events"] => get && !id.is_empty(),
        _ => false,
    }
}

/// Whether `method` `path` reads the AREQ ledger (`GET /areqs`,
/// `/areqs/{key}`, `/active-branches`, `/initiatives`), the part of
/// [`is_session_manager_route`] that is one hub-wide file with no tenant
/// filter (FM25): a multi-tenant hub refuses it to a session token.
pub fn is_areq_ledger_read_route(method: &Method, path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/") else {
        return false;
    };
    let segments: Vec<&str> = rest.split('/').collect();
    *method == Method::GET
        && matches!(
            segments.as_slice(),
            ["areqs"] | ["areqs", _] | ["active-branches"] | ["initiatives"]
        )
}

/// The listing of a session's browser handoffs
/// (`specs/Browser-Automation/Browser-Command.md` § "Handing the page to a
/// person"; `crate::browser_handoffs`): `ah browser handoffs list` inside a
/// session, which cannot open the notification store its sandbox hides.
pub const SESSION_HANDOFFS_PATH: &str = "/api/v1/browser-handoffs";
/// A session's browser runs: `ah browser` inside a session sends its script
/// here and the daemon runs it in a browser host outside the session's
/// sandbox (`crate::browser_hosts`).
pub const SESSION_BROWSER_RUNS_PATH: &str = "/api/v1/browser-runs";
/// A session's browser instances (`ah browser instance new|list|kill`
/// inside a session; `crate::browser_hosts`).
pub const SESSION_BROWSER_INSTANCES_PATH: &str = "/api/v1/browser-instances";

/// A launch narrows its session's browser network below the stored request
/// (`POST`, `crate::browser_network`).
pub const SESSION_BROWSER_NETWORK_PATH: &str = "/api/v1/browser-network";

/// Whether `path` is one of the session browser routes
/// ([`SESSION_HANDOFFS_PATH`], [`SESSION_BROWSER_RUNS_PATH`],
/// [`SESSION_BROWSER_INSTANCES_PATH`], [`SESSION_BROWSER_NETWORK_PATH`]) or
/// under one. These routes take a
/// session capability token and nothing else: they are an agent session's
/// way to use a browser through the daemon, never the person's (the person
/// answers a handoff in the inbox, `/api/v1/notifications/{id}/respond`, and
/// opens its live page at `/api/v1/notifications/{id}/remote-view`).
pub fn is_session_browser_route(path: &str) -> bool {
    [
        SESSION_HANDOFFS_PATH,
        SESSION_BROWSER_RUNS_PATH,
        SESSION_BROWSER_INSTANCES_PATH,
        SESSION_BROWSER_NETWORK_PATH,
    ]
    .iter()
    .any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// A session's own notification queue, drained or followed through the daemon
/// by a reader in the agent's sandbox (`POST /api/v1/session-queue/{reader}`,
/// `crate::session_queue`; SDS3 item 9).
pub const SESSION_QUEUE_PATH: &str = ah_notification_routing::session_reader::SESSION_QUEUE_PATH;

/// The resource-intent ledger of a session's retained snapshots, written
/// through the daemon by `ah agent fs snapshot` in the agent's sandbox
/// (`crate::session_snapshot_intents`; SDS3 item 8).
pub const SESSION_SNAPSHOT_INTENTS_PATH: &str =
    ah_snapshot_service::session_intents::SESSION_SNAPSHOT_INTENTS_PATH;

/// Whether `path` is one of the routes through which a process in an agent's
/// sandbox reaches the daemon database's rows for its own session
/// ([`SESSION_QUEUE_PATH`], [`SESSION_SNAPSHOT_INTENTS_PATH`], or under one):
/// the routes that replace opening `daemon.sqlite` inside the sandbox
/// (`specs/Encrypted-Chat-History-Database.md` § "Who loads the daemon key",
/// items 8 and 9). Like the browser routes they take a session capability
/// token and nothing else, and the handlers scope every call to the token's
/// session.
pub fn is_session_ledger_route(path: &str) -> bool {
    [SESSION_QUEUE_PATH, SESSION_SNAPSHOT_INTENTS_PATH].iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// The base of the session telemetry ingest
/// (`specs/OpenTelemetry-Observability-Export.md` § "Exporter Lifecycle",
/// "Telemetry from inside a sandbox"): a process inside a session's sandbox
/// exports OTLP/HTTP here (`…/v1/traces`, `…/v1/metrics`) with the session's
/// capability token, and the daemon forwards it to the session's collector
/// ([`crate::handlers::telemetry_ingest`]). It is what a sandboxed session's
/// `AH_TELEMETRY_RELAY` names.
pub const SESSION_TELEMETRY_INGEST_PATH: &str = "/api/v1/telemetry/otel/ingest";

/// Whether `path` is one of the session telemetry ingest's two routes
/// ([`SESSION_TELEMETRY_INGEST_PATH`] `/v1/traces` and `/v1/metrics`). Like
/// the session ledger routes they take a session capability token and nothing
/// else, and the handlers attribute everything to the token's session.
pub fn is_session_telemetry_route(path: &str) -> bool {
    path.strip_prefix(SESSION_TELEMETRY_INGEST_PATH)
        .is_some_and(|signal| signal == "/v1/traces" || signal == "/v1/metrics")
}

/// The account limits ingest route (`POST`, milestone AL15): devices and
/// proxies post their limit observations here
/// (`specs/Account-Limits-Dashboard.md` § REST API).
pub const OBSERVATIONS_BATCH_PATH: &str = "/api/v1/account-limits/observations:batch";

/// Whether a `method` request to `path` is the account limits ingest. It
/// lies under the `account-limits` data endpoint, but it writes rather than
/// reads, and admits its own callers ([`authorize_observations_ingest`]):
/// a session capability token is checked against the session's ledger, not
/// against a data-source grant, and a UI credential is refused.
pub fn is_observations_ingest(method: &Method, path: &str) -> bool {
    *method == Method::POST && path == OBSERVATIONS_BATCH_PATH
}

/// The last segment of one account's limit history route,
/// `/api/v1/account-limits/{account_id}/history` (milestone AL18).
pub const ACCOUNT_LIMIT_HISTORY_SEGMENT: &str = "history";

/// Whether a `method` request to `path` reads one account's limit history:
/// `GET` or `HEAD` of exactly `/api/v1/account-limits/{account_id}/history`
/// for one non-empty `{account_id}` segment, as the router matches it. It is
/// the one route of the `account-limits` source a proxy service token with
/// the `account-limits:read` scope may read ([`authorize_proxy_history_read`];
/// `specs/Loss-Metrics.md` § Design, "Hub history read"), so it never
/// matches a prefix or another method.
pub fn is_account_limit_history_read(method: &Method, path: &str) -> bool {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return false;
    }
    let Some(rest) = path.strip_prefix("/api/v1/account-limits/") else {
        return false;
    };
    let mut segments = rest.split('/');
    let account = segments.next().unwrap_or_default();
    !account.is_empty()
        && segments.next() == Some(ACCOUNT_LIMIT_HISTORY_SEGMENT)
        && segments.next().is_none()
}

/// Whether the request presents `Authorization: Bearer ahps_…`, a remote
/// proxy's service token (not yet authenticated: only its shape is read).
fn presents_proxy_service_token(headers: &HeaderMap) -> bool {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| {
            token.trim().starts_with(ah_rest_api_contract::LLM_PROXY_SERVICE_TOKEN_PREFIX)
        })
}

/// How the WebUI's session cookie is treated on the two manual-refresh
/// `POST`s of the account limits dashboard (milestone AL11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshPostCookieRule {
    /// Option A: accepted only with `Sec-Fetch-Site: same-origin` and
    /// [`REQUESTED_WITH_HEADER`]` = `[`REQUESTED_WITH_WEBUI`]. The custom
    /// header forces a CORS preflight, which the daemon grants to no other
    /// origin, so another site cannot send it with the cookie.
    SameOriginWithRequestedWith,
    /// Option C: refused; refresh is offered only to the GUI token and the
    /// CLI.
    Refused,
}

/// `specs/Account-Limits-Dashboard.md` § Open Questions, item 1, "Decision
/// Needed (SDS owner): the WebUI cookie on the refresh `POST`s". Undecided,
/// so the spec's proposal, Option A, is implemented behind this constant;
/// the decision changes this one line (Option B, an action token minted over
/// an authenticated `GET`, would be new code).
pub const OPEN_QUESTION_1_WEBUI_COOKIE_ON_REFRESH_POSTS: RefreshPostCookieRule =
    RefreshPostCookieRule::SameOriginWithRequestedWith;

/// The header the WebUI sends on a state-changing account limits request.
pub const REQUESTED_WITH_HEADER: &str = "x-ah-requested-with";
/// [`REQUESTED_WITH_HEADER`]'s value from the WebUI.
pub const REQUESTED_WITH_WEBUI: &str = "webui";

/// Whether a `method` request to `path` is one of the account limits manual
/// refresh `POST`s: `/api/v1/account-limits/refresh` or
/// `/api/v1/account-limits/{account_id}/refresh`.
pub fn is_account_limits_refresh(method: &Method, path: &str) -> bool {
    if *method != Method::POST {
        return false;
    }
    let Some(rest) = path.strip_prefix("/api/v1/account-limits/") else {
        return false;
    };
    rest == "refresh"
        || rest
            .strip_suffix("/refresh")
            .is_some_and(|account| !account.is_empty() && !account.contains('/'))
}

/// Whether the cookie may authenticate this state-changing `method` request
/// to `path` (only the refresh `POST`s, and only under
/// [`OPEN_QUESTION_1_WEBUI_COOKIE_ON_REFRESH_POSTS`]). `Sec-Fetch-Site:
/// same-origin` is checked by [`ui_cookie_principal`] for every
/// state-changing cookie request.
fn cookie_may_change_state(method: &Method, path: &str, headers: &HeaderMap) -> bool {
    is_account_limits_refresh(method, path)
        && OPEN_QUESTION_1_WEBUI_COOKIE_ON_REFRESH_POSTS
            == RefreshPostCookieRule::SameOriginWithRequestedWith
        && requested_with_webui(headers)
}

/// Who posted to the ingest route, as [`authorize_observations_ingest`]
/// admitted it. The handler (`handlers::account_limits`) finishes the
/// authorization: it checks the session's ledger, authenticates a proxy
/// service token and its scope, and takes the device from the credential.
#[derive(Clone, Debug)]
pub enum IngestCaller {
    /// A session capability token whose signature, scope and expiry the
    /// daemon's issuer verified (a proxy's sink (b), milestone AL2c).
    Session(crate::sdk_auth::SessionCapabilityClaims),
    /// `Authorization: Bearer ahps_…`: a remote proxy's service token, not
    /// yet authenticated (the handler looks it up and checks its
    /// `account-limits:write` scope).
    ProxyService,
    /// Another REST credential, which the tenant middleware validates.
    RestCredential,
}

/// The data sources a `method` request to a REST path serves, when it is a
/// data endpoint.
///
/// The unified chat-history endpoint serves both history sources at once, so
/// a session token must list both there. The history tree (SDS8,
/// [`HISTORY_PATH`]) serves each history source on its own: a session token
/// must list at least one of them ([`requires_every_source`]), and its
/// handlers read only the sources the token lists
/// (`crate::handlers::history`). The account limits tree serves the
/// `account-limits` source (`specs/Account-Limits-Dashboard.md`, AL3).
///
/// The credentials tree is a data endpoint for its reads only (`GET`, `HEAD`):
/// since AL7 they list the daemon's credential registry (account names, kinds,
/// expiry, factor labels, browser-session origins and each account's
/// `limits_summary`), the same accounts `/api/v1/account-limits` serves, so they
/// serve the same `account-limits` source rather than a second source that
/// would grant the same names. Its other methods are the Credential-Automation
/// M12 actions, which keep the tenant middleware's owner model (the daemon's
/// registry-backed provider refuses them all), so they are not data endpoints.
///
/// The fleet balance's reads (`GET`, `HEAD` of `/api/v1/fleet/balance[/…]`
/// and `/api/v1/fleet/events`, FBAL-M2) serve the `account-limits` source
/// too: the snapshot's account rows and its `perishable` entries name the
/// accounts the account limits store holds, with their verdicts. Without this
/// a single-user daemon with no REST credential would serve them to any local
/// process. The remedies (`/api/v1/fleet/remedies[/…]`, FBAL-M4) are a data
/// endpoint of the same source for every method: the list, one record and
/// its dismissal. The rest of `/api/v1/fleet/…` is not a data endpoint.
///
/// The session search's reads (`GET`, `HEAD` of [`SESSION_SEARCH_PATH`] and of
/// `/api/v1/sessions/{id}/excerpt`, [`is_session_search_route`]) serve the
/// `session-history` source: the full text of every recorded session, through
/// the session index, which before FSA5 a client read through
/// `/api/v1/chat-history/sessions?kind=coding`. Only those two exact routes
/// are classified; the other `/api/v1/sessions/…` routes are not data
/// endpoints.
///
/// Future source endpoints register here.
pub fn data_endpoint_sources(method: &Method, path: &str) -> Option<&'static [&'static str]> {
    /// Trees that are data endpoints for every method.
    const TREES: [(&str, &[&str]); 4] = [
        ("/api/v1/chat-history", BOTH_HISTORY_SOURCES),
        (
            HISTORY_PATH,
            ah_domain_types::conversation::HISTORY_MODEL_SOURCES,
        ),
        ("/api/v1/account-limits", ACCOUNT_LIMITS_SOURCES),
        // The fleet's remedies (FBAL-M4): the records name its pools, the
        // accounts a remedy answers and their prices, beside the balance;
        // the dismissal changes them, so every method is a data endpoint.
        (
            ah_rest_api_contract::fleet_remedies::FLEET_REMEDIES_PATH,
            ACCOUNT_LIMITS_SOURCES,
        ),
    ];
    /// Trees that are data endpoints for `GET` and `HEAD` only.
    const READ_ONLY_TREES: [(&str, &[&str]); 4] = [
        ("/api/v1/credentials", ACCOUNT_LIMITS_SOURCES),
        // The account picker's items are the account-limits data and the
        // registry's account names, as the picker lists them (ACCP-AREQ1).
        ("/api/v1/account-picker", ACCOUNT_LIMITS_SOURCES),
        // The fleet balance (FBAL-M2) and its event stream name every
        // account, its verdict and the quota resetting unused on it, all
        // read from the account limits store.
        (
            ah_rest_api_contract::fleet_balance::FLEET_BALANCE_PATH,
            ACCOUNT_LIMITS_SOURCES,
        ),
        (
            ah_rest_api_contract::fleet_balance::FLEET_EVENTS_PATH,
            ACCOUNT_LIMITS_SOURCES,
        ),
    ];
    let under = |prefix: &str| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    if is_observations_ingest(method, path) {
        // A data endpoint that requires no read grant: its writes are
        // authorized per account by `authorize_observations_ingest` and the
        // handler.
        return Some(&[]);
    }
    // The chat-history ingestion route (HSS6) writes the owner's history and
    // serves no source: it is not a data endpoint, and its own credential
    // rule ([`authorize_chat_history_import`]) admits no session token.
    if is_chat_history_import_route(path) {
        return None;
    }
    let read = matches!(*method, Method::GET | Method::HEAD);
    if read && is_session_search_route(path) {
        return Some(SESSION_HISTORY_SOURCES);
    }
    // The screen-activity read tree lives under the history path but serves its
    // own source, so it is matched before the generic history tree (which would
    // otherwise require one of the conversation-model sources). SDS17.
    if under(SCREEN_ACTIVITY_PATH) {
        return Some(SCREEN_ACTIVITY_SOURCES);
    }
    TREES
        .iter()
        .chain(READ_ONLY_TREES.iter().filter(|_| read))
        .find_map(|(prefix, sources)| under(prefix).then_some(*sources))
}

/// The prefix of the routes only a human UI may call (SDS6): step-up and the
/// data-source audit view. They serve no content, but they raise or reveal
/// what a principal may read, so a session token or an unauthenticated
/// caller never reaches them.
pub const STEP_UP_PATH: &str = "/api/v1/auth/step-up";
/// The data-source audit view (`ah audit data-sources`, the WebUI).
pub const DATA_SOURCE_AUDIT_PATH: &str = "/api/v1/audit/data-sources";

/// The adoption of a Manager baseline seeded by `ah manager tui`
/// (`handlers::manager_baseline`): its launch configuration chooses what the
/// Manager's forks run under the Manager's account, so an agent's session or
/// SDK token, or the no-credential single-user path, never reaches it.
pub const MANAGER_BASELINE_PATH: &str = "/api/v1/manager/baseline";

/// The segment of a session's endpoint-approval routes (SDS10):
/// `/api/v1/sessions/{id}/endpoint-approvals[/…]`. Approving is a human's
/// act, so an agent's session token (or any other non-UI caller) never
/// reaches them, and an agent cannot approve its own request.
pub const ENDPOINT_APPROVALS_SEGMENT: &str = "endpoint-approvals";

/// Whether `path` is a route only a human UI credential may call.
pub fn is_human_ui_route(path: &str) -> bool {
    let prefixed =
        [STEP_UP_PATH, DATA_SOURCE_AUDIT_PATH, MANAGER_BASELINE_PATH]
            .iter()
            .any(|prefix| {
                path.strip_prefix(prefix)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            });
    // Enrolling a passkey is a sign-in factor, so only a human UI credential may
    // add one. An API key or a login code would otherwise mint a passkey that
    // signs in to the WebUI without the password (Self-Hosted-Fleet §3.9).
    let passkey_enrolment = path == crate::webui_passkey::PASSKEY_REGISTRATION_OPTIONS_PATH
        || path == crate::webui_passkey::PASSKEY_REGISTRATION_PATH;
    prefixed || is_endpoint_approval_route(path) || passkey_enrolment
}

/// Whether `path` is under `/api/v1/sessions/{id}/endpoint-approvals`.
fn is_endpoint_approval_route(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("/api/v1/sessions/") else {
        return false;
    };
    let mut segments = rest.split('/');
    let session = segments.next().unwrap_or_default();
    !session.is_empty() && segments.next() == Some(ENDPOINT_APPROVALS_SEGMENT)
}

/// The approval requests' tree (`/api/v1/approval-requests[/…]`), whose
/// decision and surface routes need the person credential (APR-AREQ6).
pub const APPROVAL_REQUESTS_PATH: &str = "/api/v1/approval-requests";

/// Whether `path` is [`APPROVAL_REQUESTS_PATH`] or under it.
pub fn is_approval_request_route(path: &str) -> bool {
    path.strip_prefix(APPROVAL_REQUESTS_PATH)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// A UI credential's identity: the SHA-256 digest of its secret, which is the
/// key [`UiAuth`] already stores it under. It names one GUI token or one WebUI
/// session, so a step-up grant can be bound to exactly the credential that
/// earned it. The digest cannot be turned back into the secret.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct UiCredentialId([u8; 32]);

impl UiCredentialId {
    /// From a digest (tests and the credential store).
    pub fn from_digest(digest: [u8; 32]) -> Self {
        Self(digest)
    }

    /// The first 8 bytes in hex: enough to tell credentials apart in an audit
    /// record or a log line.
    pub fn short(&self) -> String {
        hex::encode(&self.0[..8])
    }

    /// Equality in constant time: every byte is compared whatever the first
    /// difference, so the time taken says nothing about where two digests
    /// differ.
    pub fn ct_eq(&self, other: &Self) -> bool {
        let difference = self.0.iter().zip(other.0.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b));
        std::hint::black_box(difference) == 0
    }
}

impl std::fmt::Debug for UiCredentialId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UiCredentialId({})", self.short())
    }
}

/// Who a data-endpoint request was authenticated as. Inserted into the
/// request's extensions for the handlers, which charge budgets and write
/// audit records against it (`crate::data_access`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataPrincipal {
    /// An agent session holding a capability token.
    AgentSession {
        session_id: String,
        sources: Vec<String>,
    },
    /// The user, through the Electron GUI or a signed-in WebUI, holding the
    /// UI credential `credential`.
    HumanUi { credential: UiCredentialId },
    /// A REST client with a credential the tenant middleware validated. On a
    /// multi-tenant server the data-auth layer inserts this before the tenant
    /// middleware has run, and a handler that budgets its reads per caller
    /// attributes it with [`DataPrincipal::attributed_to_tenant`].
    RestCredential,
    /// A REST credential on a multi-tenant server, attributed to the
    /// organization and user the tenant middleware authenticated
    /// (`specs/Sensitive-Data-Sources.md` § "Read budgets on a multi-tenant
    /// server"). `user_id` is the platform user id (a Bearer JWT's `sub`, or
    /// the hosted browser session's user), `None` for a credential that
    /// names no user (an `AhSdkToken`).
    TenantRestCredential {
        org_id: String,
        user_id: Option<String>,
    },
}

impl DataPrincipal {
    /// The principal of a multi-tenant request: a [`Self::RestCredential`]
    /// becomes a [`Self::TenantRestCredential`] of `org_id` and the user the
    /// tenant middleware resolved (`caller`); any other principal is returned
    /// unchanged (the multi-tenant data-auth layer admits only REST
    /// credentials, so there is none today).
    pub fn attributed_to_tenant(
        self,
        org_id: &str,
        caller: Option<&crate::middleware::tenant::AuthenticatedTenantPrincipal>,
    ) -> Self {
        match self {
            Self::RestCredential => Self::TenantRestCredential {
                org_id: org_id.to_string(),
                user_id: caller.and_then(|caller| caller.user_id.clone()),
            },
            other => other,
        }
    }
}

/// Which UI credential a control-socket client asks the daemon for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCredentialKind {
    /// A single-use WebUI login code ([`LOGIN_CODE_TTL`]).
    LoginCode,
    /// The Electron GUI's bearer token ([`UI_SESSION_TTL`]).
    GuiToken,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SecretKind {
    LoginCode,
    /// The Electron GUI's token. A browser's cookie session is a web session,
    /// kept apart in [`crate::webui_session::WebSessions`].
    UiSession,
}

struct Outstanding {
    kind: SecretKind,
    expires_at: Instant,
}

/// The daemon's UI credentials: login codes, GUI tokens and the browsers' web
/// sessions.
///
/// Secrets are 256 random bits, handed out once, and kept only as SHA-256
/// digests, so nothing on disk or in a heap dump can be replayed. Login codes
/// and GUI tokens live in memory only and end with the daemon. Web sessions
/// ([`crate::webui_session`]) are also kept in the server's database, so they
/// outlive a restart (WebUI-PRD WSIGN-AREQ3). Login codes and GUI tokens are
/// minted only from the control socket (`ah_server::rpc::server`), which first
/// attests the peer; a web session only by a sign-in that proved the password,
/// a passkey or a login code.
pub struct UiAuth {
    secrets: Mutex<HashMap<[u8; 32], Outstanding>>,
    /// The WebUI password sign-in (`crate::webui_password`): the password's
    /// hash store and the throttle that guards its endpoint. It mints its
    /// sessions into `secrets` above.
    password_sign_in: crate::webui_password::WebuiPasswordSignIn,
    /// The WebUI passkey sign-in (`crate::webui_passkey`): the sign-in mode, the
    /// relying party, the enrolled passkeys and the single-use challenges. It
    /// mints its sessions into `secrets` above.
    passkey_sign_in: crate::webui_passkey::WebuiPasskeySignIn,
    /// The browsers' cookie sessions, whatever signed them in.
    web_sessions: crate::webui_session::WebSessions,
    /// The sign-in log and its counters (WebUI-PRD WSIGN-AREQ6).
    sign_in_events: crate::webui_session::SignInEvents,
}

impl std::fmt::Debug for UiAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let outstanding = self.secrets.lock().map(|map| map.len()).unwrap_or_default();
        f.debug_struct("UiAuth").field("outstanding", &outstanding).finish()
    }
}

impl Default for UiAuth {
    fn default() -> Self {
        Self::new()
    }
}

impl UiAuth {
    pub fn new() -> Self {
        Self::with_password_file(None)
    }

    /// A credential store whose WebUI password is the hash in `password_file`
    /// (`None`: no password can be set, so password sign-in is refused). The
    /// daemon builds its store this way; tests that need no password use
    /// [`Self::new`].
    pub fn with_password_file(password_file: Option<std::path::PathBuf>) -> Self {
        Self::with_sign_in(
            password_file,
            crate::webui_passkey::WebuiSignInConfig::default(),
        )
    }

    /// A credential store whose WebUI sign-in is `sign_in`: its mode, its
    /// relying party and its passkey file, beside the password in `password_file`.
    pub fn with_sign_in(
        password_file: Option<std::path::PathBuf>,
        sign_in: crate::webui_passkey::WebuiSignInConfig,
    ) -> Self {
        Self {
            secrets: Mutex::new(HashMap::new()),
            password_sign_in: crate::webui_password::WebuiPasswordSignIn::new(password_file),
            passkey_sign_in: crate::webui_passkey::WebuiPasskeySignIn::new(sign_in),
            web_sessions: crate::webui_session::WebSessions::default(),
            sign_in_events: crate::webui_session::SignInEvents::default(),
        }
    }

    /// This store with `config` as its web session lifetimes and trusted
    /// proxies, timed by the system clock.
    pub fn with_web_sessions(self, config: crate::webui_session::WebuiSessionConfig) -> Self {
        self.with_web_sessions_and_clock(
            config,
            std::sync::Arc::new(crate::webui_session::SystemClock),
        )
    }

    /// [`Self::with_web_sessions`] timed by `clock` (tests move time with it).
    pub fn with_web_sessions_and_clock(
        mut self,
        config: crate::webui_session::WebuiSessionConfig,
        clock: std::sync::Arc<dyn crate::webui_session::Clock>,
    ) -> Self {
        self.web_sessions = crate::webui_session::WebSessions::new(config, clock);
        self
    }

    /// The browsers' web sessions.
    pub fn web_sessions(&self) -> &crate::webui_session::WebSessions {
        &self.web_sessions
    }

    /// The sign-in log and its counters.
    pub fn sign_in_events(&self) -> &crate::webui_session::SignInEvents {
        &self.sign_in_events
    }

    /// The WebUI passkey sign-in: its mode, relying party, passkeys and challenges.
    pub fn passkey_sign_in(&self) -> &crate::webui_passkey::WebuiPasskeySignIn {
        &self.passkey_sign_in
    }

    /// The WebUI password sign-in: its store and its throttle.
    pub fn password_sign_in(&self) -> &crate::webui_password::WebuiPasswordSignIn {
        &self.password_sign_in
    }

    /// Mint a credential of `kind`. The returned string is the only copy of
    /// the secret; callers must never log it.
    pub fn mint(&self, kind: UiCredentialKind) -> Result<String, ServerError> {
        let (kind, ttl) = match kind {
            UiCredentialKind::LoginCode => (SecretKind::LoginCode, LOGIN_CODE_TTL),
            UiCredentialKind::GuiToken => (SecretKind::UiSession, UI_SESSION_TTL),
        };
        self.insert(kind, ttl)
    }

    /// Mint a browser-length web session signed in by the password. Tests use
    /// it to hold an owner session without a sign-in request.
    pub async fn open_password_session(&self) -> Result<String, ServerError> {
        self.web_sessions
            .open(crate::webui_session::WebSessionMethod::Password, false)
            .await
            .map(|(secret, _)| secret)
    }

    /// Redeem a login code: it is consumed whether or not it is still valid,
    /// and a valid one yields a new browser-length web session of method
    /// `login-link` (SETPW-AREQ4), with the reach of a password session.
    pub async fn exchange_login_code(
        &self,
        code: &str,
    ) -> Result<Option<(String, crate::webui_session::WebSessionInfo)>, ServerError> {
        let digest = digest(code);
        let redeemed = {
            let mut secrets = self.lock()?;
            let now = Instant::now();
            purge_expired(&mut secrets, now);
            match secrets.remove(&digest) {
                Some(entry) if entry.kind == SecretKind::LoginCode => true,
                Some(entry) => {
                    // Not a login code (a session secret presented as a code):
                    // put it back untouched and refuse.
                    secrets.insert(digest, entry);
                    false
                }
                None => false,
            }
        };
        if !redeemed {
            return Ok(None);
        }
        self.web_sessions
            .open(crate::webui_session::WebSessionMethod::LoginLink, false)
            .await
            .map(Some)
    }

    /// Forget the secret `id` names (of any kind) at once, so that it
    /// authenticates nothing more and no longer counts against
    /// [`MAX_OUTSTANDING_UI_SECRETS`]. Returns how many secrets are still
    /// outstanding afterwards. Revoking a secret that is unknown or already
    /// expired changes nothing else.
    ///
    /// The control socket calls it for every connection-bound GUI token when
    /// the connection that minted it closes (`ah credentials status`), so a
    /// client that runs every few seconds never accumulates live tokens.
    pub fn revoke(&self, id: &UiSecretId) -> Result<usize, ServerError> {
        let mut secrets = self.lock()?;
        secrets.remove(&id.0);
        purge_expired(&mut secrets, Instant::now());
        Ok(secrets.len())
    }

    /// How many unexpired secrets are outstanding.
    pub fn outstanding(&self) -> Result<usize, ServerError> {
        let mut secrets = self.lock()?;
        purge_expired(&mut secrets, Instant::now());
        Ok(secrets.len())
    }

    /// Whether `secret` is a live WebUI session or GUI token.
    pub fn authenticate(&self, secret: &str) -> bool {
        self.authenticate_web_session(secret).is_some()
    }

    /// The identity of `secret` when it is a live GUI token. A web session is
    /// not a GUI token, so the `AhUiToken` scheme refuses it.
    pub fn authenticate_credential(&self, secret: &str) -> Option<UiCredentialId> {
        self.live_secret_of(secret, &[SecretKind::UiSession])
    }

    /// The identity of `secret` when it authenticates the data endpoints as a
    /// WebUI cookie: a live web session (sliding it), or a GUI token, which
    /// the cookie has always accepted too.
    pub fn authenticate_web_session(&self, secret: &str) -> Option<UiCredentialId> {
        if let Some((digest, _)) = self.web_sessions.authenticate(secret) {
            return Some(UiCredentialId(digest));
        }
        self.live_secret_of(secret, &[SecretKind::UiSession])
    }

    /// Whether `secret` is a live web session, however it was signed in. The
    /// tenant middleware admits only these to the routes beyond the data
    /// endpoints ([`password_session_admits`]).
    pub fn authenticate_browser_session(&self, secret: &str) -> bool {
        self.web_sessions.authenticate(secret).is_some()
    }

    /// Whether the GUI token `id` names is still live (not revoked, not
    /// expired). A terminal command's handoff-view registration attests only
    /// while it is (`crate::handoff_hosts`).
    pub fn credential_is_live(&self, id: &UiCredentialId) -> bool {
        let Ok(mut secrets) = self.lock() else {
            return false;
        };
        purge_expired(&mut secrets, Instant::now());
        secrets.get(&id.0).is_some_and(|entry| entry.kind == SecretKind::UiSession)
    }

    /// The identity of `secret` when it is a live secret of one of `kinds`.
    fn live_secret_of(&self, secret: &str, kinds: &[SecretKind]) -> Option<UiCredentialId> {
        let mut secrets = self.lock().ok()?;
        let now = Instant::now();
        purge_expired(&mut secrets, now);
        let digest = digest(secret);
        secrets
            .get(&digest)
            .is_some_and(|entry| kinds.contains(&entry.kind))
            .then_some(UiCredentialId(digest))
    }

    fn insert(&self, kind: SecretKind, ttl: Duration) -> Result<String, ServerError> {
        let mut raw = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let secret = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw);
        let mut secrets = self.lock()?;
        let now = Instant::now();
        purge_expired(&mut secrets, now);
        if secrets.len() >= MAX_OUTSTANDING_UI_SECRETS {
            return Err(ServerError::ServiceUnavailable(
                "too many outstanding UI credentials; retry after some expire".to_string(),
            ));
        }
        secrets.insert(
            digest(&secret),
            Outstanding {
                kind,
                expires_at: now + ttl,
            },
        );
        Ok(secret)
    }

    fn lock(
        &self,
    ) -> Result<std::sync::MutexGuard<'_, HashMap<[u8; 32], Outstanding>>, ServerError> {
        self.secrets
            .lock()
            .map_err(|_| ServerError::Internal("the UI credential store is poisoned".to_string()))
    }
}

/// Names a UI secret by its SHA-256 digest, so that a holder that must revoke
/// it later (the control-socket connection that minted a connection-bound
/// token) keeps nothing that could be replayed.
#[derive(Clone, PartialEq, Eq)]
pub struct UiSecretId([u8; 32]);

impl UiSecretId {
    /// The id of `secret`.
    pub fn of(secret: &str) -> Self {
        Self(digest(secret))
    }
}

impl std::fmt::Debug for UiSecretId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UiSecretId(..)")
    }
}

fn purge_expired(secrets: &mut HashMap<[u8; 32], Outstanding>, now: Instant) {
    secrets.retain(|_, entry| entry.expires_at > now);
}

fn digest(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

/// The credential a request presents, classified without validating it.
enum Presented<'a> {
    SessionToken(&'a str),
    UiToken(&'a str),
    SdkToken(&'a str),
    RestCredential,
    UnknownScheme,
    None,
}

/// Whether the request presents an agent's credential: a session capability
/// token or an SDK token. Such a caller is an agent session, never the
/// person, whatever role the deployment would otherwise grant; decisions
/// reserved to the operator refuse it (`specs/Manager-Agent.md` § Approving,
/// rewording and rejecting: "The Manager may not approve an AREQ").
pub fn presents_agent_credential(headers: &HeaderMap) -> bool {
    matches!(
        presented_credential(headers),
        Presented::SessionToken(_) | Presented::SdkToken(_)
    )
}

/// Whether the request presents a person's UI credential: an `AhUiToken`
/// or the WebUI's session cookie. A page does not act as a Manager's
/// scheduler, so the routes reserved to one refuse it
/// (`specs/REST-Service/API.md` § Deliver a Manager decision, "Who may
/// call").
pub fn presents_ui_credential(headers: &HeaderMap) -> bool {
    matches!(presented_credential(headers), Presented::UiToken(_))
        || ui_session_cookie(headers).is_some()
}

/// Classify the `Authorization` header as `<scheme> <credential>`.
///
/// A scheme without a credential (`AhSdkToken` alone) is malformed, not that
/// scheme: the layers that validate a scheme recognise it only by its
/// `"<scheme> "` prefix (`crate::sdk_auth::sdk_auth_middleware`, the tenant
/// middleware), so a bare scheme would reach none of them, and the session
/// listener's gate must not treat it as a token either.
fn presented_credential(headers: &HeaderMap) -> Presented<'_> {
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return Presented::None;
    };
    let Ok(value) = value.to_str() else {
        return Presented::UnknownScheme;
    };
    let Some((scheme, rest)) = value.split_once(' ') else {
        return Presented::UnknownScheme;
    };
    let rest = rest.trim();
    if rest.is_empty() {
        return Presented::UnknownScheme;
    }
    match scheme {
        SESSION_TOKEN_SCHEME => Presented::SessionToken(rest),
        UI_TOKEN_SCHEME => Presented::UiToken(rest),
        SDK_TOKEN_SCHEME => Presented::SdkToken(rest),
        "ApiKey" | "Bearer" => Presented::RestCredential,
        _ => Presented::UnknownScheme,
    }
}

pub(crate) fn ui_session_cookie(headers: &HeaderMap) -> Option<&str> {
    headers.get_all(header::COOKIE).iter().find_map(|value| {
        value.to_str().ok()?.split(';').find_map(|part| {
            let (name, value) = part.trim().split_once('=')?;
            (name == UI_SESSION_COOKIE && !value.is_empty()).then_some(value)
        })
    })
}

/// Whether a request that carries **no** `Authorization` header may reach a
/// route beyond the data endpoints, on the strength of its WebUI cookie. Only
/// a web session qualifies ([`UiAuth::authenticate_browser_session`]),
/// and only for a request the WebUI made itself: the same Fetch Metadata check
/// the data endpoints apply ([`cookie_request_is_same_origin`]), and a request
/// that changes state must prove it is the WebUI's own: by `Sec-Fetch-Site:
/// same-origin`, or, when the browser sent no Fetch Metadata at all, by an
/// `Origin` that is exactly the hub's own ([`origin_is_the_hubs_own`]). With
/// those checks a cross-site page cannot use the cookie to change anything,
/// which stands in for a CSRF token. `peer` is the socket peer, which decides
/// whether a trusted TLS proxy's `X-Forwarded-Proto` is believed.
pub(crate) fn password_session_admits(
    ui_auth: &UiAuth,
    headers: &HeaderMap,
    method: &Method,
    peer: Option<std::net::IpAddr>,
) -> bool {
    let Some(secret) = ui_session_cookie(headers) else {
        return false;
    };
    if !cookie_request_is_same_origin(headers) {
        return false;
    }
    let safe_method = matches!(*method, Method::GET | Method::HEAD);
    let proven_same_origin = match headers.get("sec-fetch-site") {
        Some(value) => value.to_str().ok() == Some("same-origin"),
        // Self-Hosted-Fleet § 3.9, "Plain-HTTP fallback" (the operator's
        // decision of 2026-11-14): a browser sends Fetch Metadata only to a
        // potentially trustworthy origin, so the hub's WebUI on plain HTTP
        // sends none, but it does send `Origin` on every change
        // (<https://fetch.spec.whatwg.org/#origin-header>). Removed once the
        // hub is reached over HTTPS (SHF-AREQ1).
        None => origin_is_the_hubs_own(
            headers,
            peer,
            &ui_auth.web_sessions().config().trusted_proxies,
        ),
    };
    (safe_method || proven_same_origin) && ui_auth.authenticate_browser_session(secret)
}

/// Whether the request's `Origin` header is exactly the hub's own origin: the
/// scheme it was reached over (`https` only through a trusted TLS proxy,
/// [`crate::webui_session::request_origin`]) and its `Host` (host and port).
/// Origins compare ASCII case-insensitively, as their scheme and host do
/// (<https://www.rfc-editor.org/rfc/rfc6454#section-4>); browsers serialize
/// both in lower case and leave out a default port in both headers. A missing
/// `Origin` or `Host`, `Origin: null`, or anything else is not the hub's own.
fn origin_is_the_hubs_own(
    headers: &HeaderMap,
    peer: Option<std::net::IpAddr>,
    trusted_proxies: &[std::net::IpAddr],
) -> bool {
    let header_text = |name: header::HeaderName| {
        headers.get(name).and_then(|value| value.to_str().ok()).map(str::trim)
    };
    let (Some(origin), Some(host)) = (header_text(header::ORIGIN), header_text(header::HOST))
    else {
        return false;
    };
    // A `Host` is `host[:port]`; anything that could close the authority early
    // and smuggle in a path, user info or another URL (or two joined values) is
    // not one.
    if host.is_empty() || host.contains(['/', '\\', '@', '?', '#', ' ', ',']) {
        return false;
    }
    let scheme = if crate::webui_session::request_origin(peer, headers, trusted_proxies).https {
        "https"
    } else {
        "http"
    };
    origin.eq_ignore_ascii_case(&format!("{scheme}://{host}"))
}

/// Whether a cookie-carrying request came from the daemon's own origin.
///
/// Browsers do not isolate cookies by port (RFC 6265 § 8.5), and
/// `SameSite=Strict` treats every port of `127.0.0.1` as the same site, so a
/// page served by any other loopback listener would send `ah_ui_session` with
/// its requests to the daemon. Fetch Metadata tells them apart: a browser
/// marks such a request `Sec-Fetch-Site: same-site` (or `cross-site`), and the
/// WebUI's own requests `same-origin`; `none` is the user opening a data URL
/// directly (<https://www.w3.org/TR/fetch-metadata/#sec-fetch-site-header>).
/// A request without the header is not from a browser that implements it,
/// and is judged by the cookie alone, as `SameSite` already was.
fn cookie_request_is_same_origin(headers: &HeaderMap) -> bool {
    const SEC_FETCH_SITE: &str = "sec-fetch-site";
    match headers.get(SEC_FETCH_SITE) {
        None => true,
        Some(value) => matches!(value.to_str(), Ok("same-origin" | "none")),
    }
}

/// Validate a session capability token and require that it lists every source
/// in `required` (`every`), or at least one of them (`!every`: the history
/// tree and the live chat tools), for a session that is still live.
async fn authorize_session_token(
    state: &AppState,
    token: &str,
    required: &[&str],
    every: bool,
) -> Result<DataPrincipal, ServerError> {
    authorize_session_token_of(state, token, required, every, SessionState::Live).await
}

/// Which sessions' tokens an authorization admits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionState {
    /// Only a session that has not ended.
    Live,
    /// Any recorded session, ended or not ([`is_session_ledger_route`]).
    Recorded,
}

async fn authorize_session_token_of(
    state: &AppState,
    token: &str,
    required: &[&str],
    every: bool,
    admitted: SessionState,
) -> Result<DataPrincipal, ServerError> {
    let claims = state
        .sdk_tokens
        .validate_session_capability(token)
        .map_err(|error| ServerError::DataAuthRequired(error.to_string()))?;
    // A session token reaches a multi-tenant hub only on the Manager routes
    // (`authorize_session_manager_route`), and the request store cannot find a
    // session by id there without a tenant, which the token does not carry:
    // the lookup is the tenant-global one, and the tenant is then the row's.
    let store = if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        &state.background_session_store
    } else {
        &state.session_store
    };
    let session = store.get_session(&claims.sid).await.map_err(|error| {
        ServerError::Internal(format!("look up the token's session: {error:#}"))
    })?;
    match session {
        // A direct launch's browser session (`crate::direct_sessions`) is
        // live while its launcher's control connection is open; it is never
        // a row of the session store.
        None if state.direct_sessions.is_live(&claims.sid) => {}
        None => {
            return Err(ServerError::DataAuthRequired(
                "the session capability token's session does not exist".to_string(),
            ));
        }
        Some(session) if admitted == SessionState::Live && session.session.status.is_terminal() => {
            return Err(ServerError::DataAuthRequired(
                "the session capability token's session has ended".to_string(),
            ));
        }
        Some(_) => {}
    }
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|source| !claims.sources.iter().any(|granted| granted == source))
        .collect();
    let refused = if every {
        !missing.is_empty()
    } else {
        !required.is_empty() && missing.len() == required.len()
    };
    if refused {
        return Err(ServerError::DataSourceNotGranted(format!(
            "the session is not granted {}",
            missing.join(", ")
        )));
    }
    Ok(DataPrincipal::AgentSession {
        session_id: claims.sid,
        sources: claims.sources,
    })
}

/// Resolve the data principal of a single-user request to a data endpoint.
///
/// `Ok(principal, authenticated_here)`: `authenticated_here` is `false` for a
/// REST credential, which the tenant middleware still has to validate.
async fn resolve_single_user_data_principal(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    path: &str,
    required: &[&str],
) -> Result<(DataPrincipal, bool), ServerError> {
    match presented_credential(headers) {
        Presented::SessionToken(token) => {
            authorize_session_token(state, token, required, requires_every_source(path))
                .await
                .map(|p| (p, true))
        }
        Presented::UiToken(token) => ui_token_principal(state, token).map(|p| (p, true)),
        Presented::SdkToken(_) => Err(ServerError::Forbidden(
            "an SDK token is not a data credential; data endpoints need a session capability \
             token"
                .to_string(),
        )),
        Presented::RestCredential => {
            if crate::auth::AuthConfig::from_server_config(&state.config).requires_auth() {
                Ok((DataPrincipal::RestCredential, false))
            } else {
                // Without configured REST authentication the tenant middleware
                // ignores this header, so it would prove nothing.
                Err(ServerError::DataAuthRequired(
                    "this daemon has no REST authentication configured, so an ApiKey or Bearer \
                     credential cannot be verified; sign in with `ah webui --open`"
                        .to_string(),
                ))
            }
        }
        Presented::UnknownScheme => Err(ServerError::DataAuthRequired(
            "unsupported Authorization scheme for a data endpoint".to_string(),
        )),
        Presented::None => match ui_session_cookie(headers) {
            Some(secret) => {
                // Data endpoints only read: the cookie works for GET and HEAD,
                // and for the account limits refresh POSTs under the rule of
                // the spec's open question 1 (AL11).
                if !matches!(*method, Method::GET | Method::HEAD)
                    && !cookie_may_change_state(method, path, headers)
                {
                    return Err(ServerError::DataAuthRequired(
                        if is_account_limits_refresh(method, path) {
                            "the WebUI session cookie refreshes account limits only from the \
                             WebUI's own page (Sec-Fetch-Site: same-origin and \
                             X-AH-Requested-With: webui)"
                        } else {
                            "the WebUI session cookie reads data endpoints only with GET"
                        }
                        .to_string(),
                    ));
                }
                ui_cookie_principal(state, headers, method, secret).map(|p| (p, true))
            }
            None => Err(ServerError::DataAuthRequired(
                "data endpoints require a session capability token or a signed-in UI; run \
                 `ah webui --open` to sign in"
                    .to_string(),
            )),
        },
    }
}

fn ui_token_principal(state: &AppState, token: &str) -> Result<DataPrincipal, ServerError> {
    state
        .ui_auth
        .authenticate_credential(token)
        .map(|credential| DataPrincipal::HumanUi { credential })
        .ok_or_else(|| {
            ServerError::DataAuthRequired("the UI token is invalid or expired".to_string())
        })
}

/// The principal of a request authenticated by the WebUI's cookie.
///
/// The cookie is refused on a fetch another site initiated
/// ([`cookie_request_is_same_origin`]). A request that changes state (a
/// step-up, enrolling a factor) must in addition *prove* it is the WebUI's own:
/// `Sec-Fetch-Site: same-origin` is required, not merely tolerated when
/// absent, so a cross-site form post from a browser without Fetch Metadata
/// cannot ride the cookie either.
fn ui_cookie_principal(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
    secret: &str,
) -> Result<DataPrincipal, ServerError> {
    if !cookie_request_is_same_origin(headers) {
        return Err(ServerError::DataAuthRequired(
            "the WebUI session cookie is accepted only on the WebUI's own requests".to_string(),
        ));
    }
    let safe_method = matches!(*method, Method::GET | Method::HEAD);
    let proven_same_origin = matches!(
        headers.get("sec-fetch-site").map(|value| value.to_str()),
        Some(Ok("same-origin"))
    );
    if !safe_method && !proven_same_origin {
        return Err(ServerError::DataAuthRequired(
            "a WebUI request that changes state must come from the WebUI's own page".to_string(),
        ));
    }
    state
        .ui_auth
        .authenticate_web_session(secret)
        .map(|credential| DataPrincipal::HumanUi { credential })
        .ok_or_else(|| {
            ServerError::DataAuthRequired(
                "the WebUI session is invalid or expired; sign in again with `ah webui --open`"
                    .to_string(),
            )
        })
}

/// Resolve the principal of a request to a human-UI-only route
/// ([`is_human_ui_route`]): a GUI token, or the WebUI's cookie.
fn resolve_human_ui_principal(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> Result<DataPrincipal, ServerError> {
    match presented_credential(headers) {
        Presented::UiToken(token) => ui_token_principal(state, token),
        Presented::None => match ui_session_cookie(headers) {
            Some(secret) => ui_cookie_principal(state, headers, method, secret),
            None => Err(ServerError::DataAuthRequired(
                "this route requires a signed-in UI; run `ah webui --open` to sign in".to_string(),
            )),
        },
        _ => Err(ServerError::DataAuthRequired(
            "this route accepts only a signed-in UI (AhUiToken or the WebUI session)".to_string(),
        )),
    }
}

/// The person's UI credential on a request, if it carries a valid one: the
/// Electron GUI's `AhUiToken`, or the signed-in WebUI's session cookie under
/// the same Fetch Metadata rules as the human-UI-only routes (a request that
/// changes state must prove `Sec-Fetch-Site: same-origin`). Only a
/// single-user daemon has these credentials; a multi-tenant deployment
/// returns `None`. Used to admit the person's answer to a request only they
/// may answer (`ah_notification_routing::person_answer`), which the daemon
/// mints for attested, unsandboxed Agent Harbor processes only, so an agent
/// in a sandbox cannot present one.
pub(crate) fn person_ui_credential(
    state: &AppState,
    headers: &HeaderMap,
    method: &Method,
) -> Option<UiCredentialId> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return None;
    }
    match resolve_human_ui_principal(state, headers, method) {
        Ok(DataPrincipal::HumanUi { credential }) => Some(credential),
        _ => None,
    }
}

/// The connector proposal decision routes, `POST /api/v1/proposals/{id}/approve`
/// and `…/reject` (`specs/Department-SaaS-Connectors.md` § Approval Proposals),
/// where a single-user server also accepts the person's UI credentials
/// ([`proposal_decision_ui_credential`], operator decision Q).
pub fn is_proposal_decision_route(method: &Method, path: &str) -> bool {
    if *method != Method::POST {
        return false;
    }
    let Some(rest) = path.strip_prefix("/api/v1/proposals/") else {
        return false;
    };
    match rest.split_once('/') {
        Some((id, verdict)) => !id.is_empty() && matches!(verdict, "approve" | "reject"),
        None => false,
    }
}

/// Which of the person's UI credentials proved the local owner on a connector
/// proposal decision ([`proposal_decision_ui_credential`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProposalDecisionUiCredential {
    /// `Authorization: AhUiToken <token>`, the Electron GUI's token.
    GuiToken(UiCredentialId),
    /// The signed-in WebUI's `ah_ui_session` cookie, from the WebUI's own page.
    WebuiSession(UiCredentialId),
}

impl ProposalDecisionUiCredential {
    /// The credential's identity (the digest the server keeps).
    pub fn id(&self) -> &UiCredentialId {
        match self {
            Self::GuiToken(id) | Self::WebuiSession(id) => id,
        }
    }
}

/// Whether the request carries `X-AH-Requested-With: webui`, the header the
/// WebUI adds to its state-changing requests. A custom header forces a CORS
/// preflight, which the daemon grants to no other origin, so another site
/// cannot send it with the cookie
/// (<https://fetch.spec.whatwg.org/#cors-preflight-fetch>).
fn requested_with_webui(headers: &HeaderMap) -> bool {
    headers
        .get(REQUESTED_WITH_HEADER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value == REQUESTED_WITH_WEBUI)
}

/// The person's UI credential on a connector proposal decision (operator
/// decision Q; `specs/Department-SaaS-Connectors.md` § Approval Proposals,
/// "The WebUI decides as the local owner"):
///
/// - `Authorization: AhUiToken <token>` with a live GUI token. A bearer header
///   is never sent ambiently by a browser, so a cross-site page cannot ride it
///   and no CSRF proof is needed on top.
/// - Without an `Authorization` header, the WebUI's live `ah_ui_session`
///   cookie under the SDS5 CSRF rule for a state-changing cookie request:
///   `Sec-Fetch-Site: same-origin` (required, not merely tolerated when
///   absent; [`ui_cookie_principal`]) **and** `X-AH-Requested-With: webui`,
///   as on the account limits refresh `POST`s. The cookie's premise, that no
///   sandbox can read it, rests on the Linux sandbox hiding the browsers'
///   profile directories (`ah_domain_types::browser_stores`, the operator's
///   decision of 2026-11-19), which
///   `e2e_webui_decision_credentials_are_not_reachable_from_a_sandbox`
///   (`crates/ah-cli/tests/daemon_rest.rs`) keeps proving.
///
/// `None` on a multi-tenant server, where the local credentials mean nothing,
/// and for anything else: an invalid or expired token or cookie, another
/// scheme, or a cookie without the WebUI's proof. Such a caller is
/// unauthenticated, and the proposal handler then needs the approver
/// credential.
pub fn proposal_decision_ui_credential(
    state: &AppState,
    headers: &HeaderMap,
) -> Option<ProposalDecisionUiCredential> {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return None;
    }
    match presented_credential(headers) {
        Presented::UiToken(token) => state
            .ui_auth
            .authenticate_credential(token)
            .map(ProposalDecisionUiCredential::GuiToken),
        Presented::None => {
            let secret = ui_session_cookie(headers)?;
            if !requested_with_webui(headers) {
                return None;
            }
            match ui_cookie_principal(state, headers, &Method::POST, secret) {
                Ok(DataPrincipal::HumanUi { credential }) => {
                    Some(ProposalDecisionUiCredential::WebuiSession(credential))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether the request's only UI credential is the WebUI's `ah_ui_session`
/// cookie (no `Authorization` header), valid or not. The proposal handler uses
/// it to say why such a decision is refused when
/// [`proposal_decision_ui_credential`] did not accept it: the cookie is
/// expired, or the request lacks the WebUI's proof of its own page.
pub fn presents_only_webui_session_cookie(headers: &HeaderMap) -> bool {
    matches!(presented_credential(headers), Presented::None) && ui_session_cookie(headers).is_some()
}

/// Middleware enforcing data-endpoint authentication. It runs before the
/// tenant middleware: for a principal it authenticates itself it injects the
/// tenant-zero context (so the tenant middleware's unauthenticated fallback is
/// never what admits the request), except a proxy service token on the limit
/// history read, which reads under its own organization
/// ([`authorize_proxy_history_read`]), and it refuses a session capability
/// token on every other route.
pub async fn data_endpoint_auth_middleware(
    State(state): State<std::sync::Arc<AppState>>,
    mut req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    if is_chat_history_import_route(&path) {
        return authorize_chat_history_import(&state, req, next).await;
    }
    if is_delta_apply_route(&path) {
        return authorize_delta_apply(&state, req, next).await;
    }
    if is_breakage_reports_route(&path) {
        return authorize_breakage_reports_route(&state, req, next, &path).await;
    }
    if is_session_browser_route(&path) {
        return authorize_session_browser_route(&state, req, next, &path).await;
    }
    if is_session_ledger_route(&path) || is_session_telemetry_route(&path) {
        return authorize_session_ledger_route(&state, req, next, &path).await;
    }
    let Some(required) = data_endpoint_sources(req.method(), &path) else {
        if matches!(
            presented_credential(req.headers()),
            Presented::SessionToken(_)
        ) {
            if is_session_tool_route(req.method(), &path)
                && !matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
            {
                return authorize_session_tool(&state, req, next, &path).await;
            }
            if is_session_manager_route(req.method(), &path) {
                return authorize_session_manager_route(&state, req, next, &path).await;
            }
            if is_session_sender_route(req.method(), &path) {
                return authorize_session_sender(&state, req, next).await;
            }
            return ServerError::Forbidden(
                "a session capability token is accepted only on data endpoints".to_string(),
            )
            .into_response();
        }
        if is_human_ui_route(&path) {
            return authorize_human_ui_route(&state, req, next, &path).await;
        }
        // APR-AREQ6: deciding an approval request and opening its surface need
        // the person's UI credential (`crate::person_credential`). A request
        // carrying a valid one is the deployment owner's, as on the data
        // endpoints, so on a single-user hub with REST authentication it is
        // admitted as tenant zero instead of being refused for lacking a REST
        // credential. Without one it goes on unmarked, and the handlers refuse
        // what needs the person.
        if is_approval_request_route(&path) {
            if let Some(credential) = person_ui_credential(&state, req.headers(), req.method()) {
                let principal = DataPrincipal::HumanUi { credential };
                insert_single_user_context(&mut req, &principal);
                req.extensions_mut().insert(principal);
            }
        }
        // Operator decision Q: a connector proposal decision carrying the
        // person's GUI token, or the WebUI's cookie from the WebUI's own page,
        // is the local owner's, so on a single-user server with REST
        // authentication it is admitted as tenant zero, as above. The
        // proposal handler checks the credential again and records which one
        // decided; a request without one goes on unmarked and the handler
        // refuses it unless it carries the approver credential.
        if is_proposal_decision_route(req.method(), &path) {
            if let Some(credential) = proposal_decision_ui_credential(&state, req.headers()) {
                let principal = DataPrincipal::HumanUi {
                    credential: *credential.id(),
                };
                insert_single_user_context(&mut req, &principal);
                req.extensions_mut().insert(principal);
            }
        }
        return next.run(req).await;
    };

    // A proxy service token on the history read: authenticated and its
    // `account-limits:read` scope checked here, on a single-user and a
    // multi-tenant server alike, since no other layer knows the token.
    if is_account_limit_history_read(req.method(), &path)
        && presents_proxy_service_token(req.headers())
    {
        return authorize_proxy_history_read(&state, req, next).await;
    }

    if is_observations_ingest(req.method(), &path)
        && matches!(state.config.deployment_mode, DeploymentMode::MultiTenant)
    {
        return authorize_observations_ingest(&state, req, next).await;
    }

    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        // A multi-tenant deployment has its own authentication, which never
        // falls back to tenant zero; the local credentials mean nothing there.
        let local_credential = matches!(
            presented_credential(req.headers()),
            Presented::SessionToken(_) | Presented::UiToken(_)
        );
        if local_credential {
            return ServerError::DataAuthRequired(
                "local daemon credentials are not accepted by a multi-tenant deployment"
                    .to_string(),
            )
            .into_response();
        }
        req.extensions_mut().insert(DataPrincipal::RestCredential);
        return next.run(req).await;
    }

    if is_observations_ingest(req.method(), &path) {
        return authorize_observations_ingest(&state, req, next).await;
    }

    let resolved =
        resolve_single_user_data_principal(&state, req.headers(), req.method(), &path, required)
            .await;
    match resolved {
        Ok((principal, authenticated_here)) => {
            tracing::info!(
                target: "ah_audit",
                event = "data_endpoint_auth",
                path = %path,
                principal = principal_label(&principal),
                session_id = principal_session(&principal),
                "authenticated a data-endpoint request"
            );
            if authenticated_here {
                insert_single_user_context(&mut req, &principal);
            }
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "data_endpoint_auth_failure",
                path = %path,
                reason = %error,
                "refused a data-endpoint request"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhSessionToken, AhUiToken"),
                );
            }
            response
        }
    }
}

/// Whether `path` is the hub's chat-history ingestion route
/// (`/api/v1/chat-history/import`, HSS6), whatever the method: every method
/// of it goes through [`authorize_chat_history_import`].
pub fn is_chat_history_import_route(path: &str) -> bool {
    path == crate::handlers::chat_history_import::CHAT_HISTORY_IMPORT_PATH
}

/// The deployment and credential checks of the chat-history ingestion route,
/// in the spec's order (`specs/Hub-Synced-Session-Search.md` § "The
/// ingestion route", "The credential", "Order of checks" steps 1 and 2):
///
/// 1. a multi-tenant server answers `501 not-served` before it reads the
///    body or the credential;
/// 2. the route admits the credential `ah session import --upload`
///    presents: the owner's REST credential (`ApiKey` or `Bearer`), which the
///    tenant middleware then validates, only when REST authentication is
///    configured (otherwise it would prove nothing, as on the data
///    endpoints); or an enrollment token (`AhRecordingToken`), which the
///    tenant middleware admits here only with the `chat_history_import`
///    scope. A session capability token is refused `403`, whatever it may
///    read: an agent session must not write into the owner's chat history.
///    A UI credential and an SDK token are refused `403` too: the route
///    admits no other credential. No credential, or a scheme the server does
///    not know, is `401`.
///
/// The request limit (step 2's other half) is the route's own layer, and the
/// size and the bundle (step 3) are the handler's
/// (`crate::handlers::chat_history_import`).
async fn authorize_chat_history_import(state: &AppState, mut req: Request, next: Next) -> Response {
    use crate::handlers::chat_history_import::ImportRefusal;
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return ImportRefusal::not_served().into_response();
    }
    let refusal = match presented_credential(req.headers()) {
        Presented::RestCredential => {
            if crate::auth::AuthConfig::from_server_config(&state.config).requires_auth() {
                req.extensions_mut().insert(DataPrincipal::RestCredential);
                return next.run(req).await;
            }
            ServerError::DataAuthRequired(
                "this hub has no REST authentication configured, so an ApiKey or Bearer \
                 credential cannot be verified; use the enrollment's token"
                    .to_string(),
            )
        }
        Presented::UnknownScheme
            if req
                .headers()
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("AhRecordingToken ")) =>
        {
            // The tenant middleware validates the token and its scope.
            return next.run(req).await;
        }
        Presented::SessionToken(_) => ServerError::Forbidden(
            "a session capability token cannot write the owner's chat history; the hub's \
             chat-history import admits the owner's credential or an enrollment token with \
             the chat_history_import scope"
                .to_string(),
        ),
        Presented::UiToken(_) | Presented::SdkToken(_) => ServerError::Forbidden(
            "the hub's chat-history import admits the owner's credential or an enrollment \
             token with the chat_history_import scope"
                .to_string(),
        ),
        Presented::None if ui_session_cookie(req.headers()).is_some() => ServerError::Forbidden(
            "the hub's chat-history import admits the owner's credential or an enrollment \
             token with the chat_history_import scope"
                .to_string(),
        ),
        Presented::None | Presented::UnknownScheme => ServerError::DataAuthRequired(
            "the hub's chat-history import needs the owner's credential or an enrollment \
             token with the chat_history_import scope"
                .to_string(),
        ),
    };
    tracing::warn!(
        target: "ah_audit",
        event = "chat_history_import_auth_failure",
        reason = %refusal,
        "refused a chat-history import request"
    );
    refusal.into_response()
}

/// Whether `path` is the workspace delta application route
/// (`POST /api/v1/delta/apply`), whatever the method: every method of it goes
/// through [`authorize_delta_apply`].
pub fn is_delta_apply_route(path: &str) -> bool {
    path == crate::handlers::delta::DELTA_APPLY_PATH
}

/// The credential check of the workspace delta application route
/// (`specs/REST-Service/API.md` § Workspace Delta Application, "Who may apply,
/// and where"). The route writes a host path the caller names, so it admits
/// only the deployment owner:
///
/// * a multi-tenant or hosted server does not mount the route, and the
///   handler refuses it there; this layer leaves that to them, so an unmounted
///   route answers `404` (it runs on the router's fallback too);
/// * the owner's REST credential (`ApiKey` or `Bearer`), which the tenant
///   middleware then validates, only when REST authentication is configured:
///   otherwise it would prove nothing, and the request is `401`;
/// * a session capability token, a UI credential (GUI token or WebUI cookie)
///   and an SDK token are refused `403`: an agent session must not write into
///   the owner's checkouts, and no person-facing surface applies deltas;
/// * no credential, or a scheme the server does not know, is `401`.
///
/// It marks an admitted request with [`DataPrincipal::RestCredential`], which
/// the handler requires, so a router that mounts the handler without this
/// layer refuses every request.
async fn authorize_delta_apply(state: &AppState, mut req: Request, next: Next) -> Response {
    let refusal = match presented_credential(req.headers()) {
        Presented::RestCredential => {
            if crate::auth::AuthConfig::from_server_config(&state.config).requires_auth() {
                req.extensions_mut().insert(DataPrincipal::RestCredential);
                return next.run(req).await;
            }
            ServerError::DataAuthRequired(
                "this server has no REST authentication configured, so an ApiKey or Bearer \
                 credential cannot be verified; delta application needs the owner's verified \
                 REST credential"
                    .to_string(),
            )
        }
        Presented::SessionToken(_) => ServerError::Forbidden(
            "a session capability token cannot apply a delta to the owner's checkouts; delta \
             application admits only the owner's REST credential"
                .to_string(),
        ),
        Presented::UiToken(_) | Presented::SdkToken(_) => ServerError::Forbidden(
            "delta application admits only the owner's REST credential".to_string(),
        ),
        Presented::None if ui_session_cookie(req.headers()).is_some() => ServerError::Forbidden(
            "delta application admits only the owner's REST credential".to_string(),
        ),
        Presented::None | Presented::UnknownScheme => ServerError::DataAuthRequired(
            "delta application needs the owner's REST credential (ApiKey or Bearer)".to_string(),
        ),
    };
    tracing::warn!(
        target: "ah_audit",
        event = "delta_apply_auth_failure",
        reason = %refusal,
        "refused a delta application request"
    );
    refusal.into_response()
}

/// Admit a request to the account limits ingest route
/// ([`is_observations_ingest`]; `specs/Account-Limits-Dashboard.md`
/// § REST API, "Access control"). It accepts:
///
/// * on a single-user daemon, a **session capability token** whose
///   signature, scope and expiry verify. Whether its session may write each
///   account is the handler's check (the session's ledger, or the token's
///   `limit_accounts` when the daemon holds no row for the session), so a
///   token minted for a direct launch's capture wrapper, whose session has
///   no row, gets this far;
/// * a **proxy service token** (`Bearer ahps_…`), which the handler
///   authenticates and whose `account-limits:write` scope it checks;
/// * another **REST credential**, validated by the tenant middleware, when
///   REST authentication is configured (or always on a multi-tenant server).
///
/// A UI credential (GUI token or WebUI cookie) and an SDK token are refused:
/// the route is a device's or a proxy's, not a human's read credential.
async fn authorize_observations_ingest(state: &AppState, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let multi_tenant = matches!(state.config.deployment_mode, DeploymentMode::MultiTenant);
    let bearer_service_token = presents_proxy_service_token(req.headers());
    let admitted: Result<IngestCaller, ServerError> = match presented_credential(req.headers()) {
        Presented::SessionToken(_) if multi_tenant => Err(ServerError::DataAuthRequired(
            "local daemon credentials are not accepted by a multi-tenant deployment".to_string(),
        )),
        Presented::SessionToken(token) => state
            .sdk_tokens
            .validate_session_capability(token)
            .map(IngestCaller::Session)
            .map_err(|error| ServerError::DataAuthRequired(error.to_string())),
        Presented::RestCredential if bearer_service_token => Ok(IngestCaller::ProxyService),
        Presented::RestCredential => {
            if multi_tenant
                || crate::auth::AuthConfig::from_server_config(&state.config).requires_auth()
            {
                Ok(IngestCaller::RestCredential)
            } else {
                Err(ServerError::DataAuthRequired(
                    "this daemon has no REST authentication configured, so an ApiKey or Bearer \
                     credential cannot be verified"
                        .to_string(),
                ))
            }
        }
        Presented::UiToken(_) | Presented::SdkToken(_) => Err(ServerError::Forbidden(
            "the account limits ingest accepts a device's, a proxy's or a session's \
             credential, not a UI or SDK token"
                .to_string(),
        )),
        Presented::UnknownScheme => Err(ServerError::DataAuthRequired(
            "unsupported Authorization scheme for the account limits ingest".to_string(),
        )),
        Presented::None => Err(if ui_session_cookie(req.headers()).is_some() {
            ServerError::Forbidden(
                "the WebUI session cookie cannot post limit observations".to_string(),
            )
        } else {
            ServerError::DataAuthRequired(
                "the account limits ingest requires a session, proxy or device credential"
                    .to_string(),
            )
        }),
    };
    match admitted {
        Ok(caller) => {
            tracing::info!(
                target: "ah_audit",
                event = "account_limits_ingest_auth",
                path = %path,
                caller = match &caller {
                    IngestCaller::Session(_) => "session",
                    IngestCaller::ProxyService => "proxy-service",
                    IngestCaller::RestCredential => "rest-credential",
                },
                session_id = match &caller {
                    IngestCaller::Session(claims) => claims.sid.as_str(),
                    _ => "",
                },
                "admitted an account limits ingest request"
            );
            match &caller {
                // This layer verified the token; the tenant middleware must not
                // fall back to anything else for it.
                IngestCaller::Session(claims) => insert_single_user_context(
                    &mut req,
                    &DataPrincipal::AgentSession {
                        session_id: claims.sid.clone(),
                        sources: claims.sources.clone(),
                    },
                ),
                // The handler authenticates the service token and takes its
                // organization from it; no user resolver would accept it.
                IngestCaller::ProxyService => {
                    req.extensions_mut().insert(TenantContext::default());
                    req.extensions_mut().insert(TeamContext::new(TenantContext::default(), None));
                    req.extensions_mut().insert(RequestPrincipal::default());
                    req.extensions_mut().insert(AuthenticatedTenantPrincipal::default());
                }
                IngestCaller::RestCredential => {
                    req.extensions_mut().insert(DataPrincipal::RestCredential);
                }
            }
            req.extensions_mut().insert(caller);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "account_limits_ingest_refused",
                path = %path,
                reason = %error,
                "refused an account limits ingest request"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhSessionToken, Bearer"),
                );
            }
            response
        }
    }
}

/// Admit a proxy service token (`Authorization: Bearer ahps_…`) to the
/// history read of one account ([`is_account_limit_history_read`]): the remote
/// proxy's unspent-limits-loss exporter reads it (`specs/Loss-Metrics.md`
/// § Design, "Hub history read"; `specs/Account-Limits-Dashboard.md` § REST
/// API, "Access control"; milestone LSM2b).
///
/// The token must be an active service token (`401` otherwise, as every
/// service-token route answers) and carry
/// [`ah_local_db::ACCOUNT_LIMITS_READ_SCOPE`] (`403` otherwise:
/// `account-limits:write` does not read). The read is the token's
/// organization's, set here as the request's tenant, so the history handler
/// serves it unchanged and the tenant middleware, which no proxy token would
/// satisfy, takes the context as given.
async fn authorize_proxy_history_read(state: &AppState, mut req: Request, next: Next) -> Response {
    let path = req.uri().path().to_string();
    let admitted =
        match crate::handlers::llm_proxy::authenticate_service(state, req.headers()).await {
            Ok(caller)
                if caller
                    .scopes
                    .iter()
                    .any(|scope| scope == ah_local_db::ACCOUNT_LIMITS_READ_SCOPE) =>
            {
                ah_local_db::TenantId::new(caller.org_id.clone())
                    .map(|org| (caller, TenantContext::new(org)))
                    .map_err(|error| {
                        ServerError::Internal(format!(
                            "the service token's organization is not a tenant id: {error}"
                        ))
                    })
            }
            Ok(_) => Err(ServerError::Forbidden(format!(
                "this proxy service token lacks the {scope} scope, which the limit history read \
             needs; mint the proxy a token with its current scopes plus `--scope {scope}` \
             (`ah servers proxy service-token mint`)",
                scope = ah_local_db::ACCOUNT_LIMITS_READ_SCOPE
            ))),
            Err(error) => Err(error),
        };
    match admitted {
        Ok((caller, tenant)) => {
            tracing::info!(
                target: "ah_audit",
                event = "data_endpoint_auth",
                path = %path,
                principal = "proxy-service",
                org_id = %caller.org_id,
                token_id = %caller.token_id,
                "authenticated a proxy's limit history read"
            );
            req.extensions_mut().insert(TeamContext::new(tenant.clone(), None));
            req.extensions_mut().insert(tenant);
            req.extensions_mut().insert(RequestPrincipal::default());
            req.extensions_mut().insert(AuthenticatedTenantPrincipal::default());
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "data_endpoint_auth_failure",
                path = %path,
                reason = %error,
                "refused a proxy's limit history read"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response
                    .headers_mut()
                    .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
            }
            response
        }
    }
}

/// The prefix of the device daemon's breakage-report outbox routes
/// (`crate::handlers::breakage_reports`, milestone BI5b).
pub const BREAKAGE_REPORTS_PREFIX: &str = "/api/v1/breakage-reports";

/// Whether `path` is one of the daemon's breakage-report outbox routes.
pub fn is_breakage_reports_route(path: &str) -> bool {
    path.strip_prefix(BREAKAGE_REPORTS_PREFIX)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// Admit a request to the breakage-report outbox routes
/// (`specs/Breakage-Ingestion-API.md` § Architecture). They serve no data
/// source, but filling the outbox makes the operator's installation send
/// reports, so they never take the tenant-zero fallback. They accept:
///
/// * the Electron GUI's token (`AhUiToken`), which `ah breakage-reports`
///   also mints over the control socket;
/// * a REST credential (`ApiKey`, `Bearer`) when REST authentication is
///   configured, so that the tenant middleware validates it;
/// * the WebUI cookie, for `GET` (the preview) only.
///
/// A **session capability token** is refused (`403`): agents hold it, and
/// an agent must not fill the operator's outbox with fabricated events sent
/// under the operator's installation. So is an SDK token. A request without
/// a credential is `401`. A multi-tenant deployment has no device outbox.
pub async fn authorize_breakage_reports_route(
    state: &AppState,
    mut req: Request,
    next: Next,
    path: &str,
) -> Response {
    let resolved: Result<(DataPrincipal, bool), ServerError> =
        if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
            Err(ServerError::DataAuthRequired(
                "the breakage-reports outbox exists only on a single-user device daemon"
                    .to_string(),
            ))
        } else {
            match presented_credential(req.headers()) {
                Presented::SessionToken(_) => Err(ServerError::Forbidden(
                    "a session capability token cannot hand events to the breakage-reports \
                     outbox; it accepts the GUI token or a validated REST credential"
                        .to_string(),
                )),
                Presented::SdkToken(_) => Err(ServerError::Forbidden(
                    "an SDK token cannot hand events to the breakage-reports outbox".to_string(),
                )),
                Presented::UiToken(token) => ui_token_principal(state, token).map(|p| (p, true)),
                Presented::RestCredential => {
                    if crate::auth::AuthConfig::from_server_config(&state.config).requires_auth() {
                        Ok((DataPrincipal::RestCredential, false))
                    } else {
                        Err(ServerError::DataAuthRequired(
                            "this daemon has no REST authentication configured, so an ApiKey or \
                             Bearer credential cannot be verified; use the GUI token"
                                .to_string(),
                        ))
                    }
                }
                Presented::UnknownScheme => Err(ServerError::DataAuthRequired(
                    "unsupported Authorization scheme for the breakage-reports outbox".to_string(),
                )),
                Presented::None => match ui_session_cookie(req.headers()) {
                    Some(secret) if matches!(*req.method(), Method::GET | Method::HEAD) => {
                        ui_cookie_principal(state, req.headers(), req.method(), secret)
                            .map(|p| (p, true))
                    }
                    Some(_) => Err(ServerError::Forbidden(
                        "the WebUI session cookie cannot hand events to the breakage-reports \
                         outbox"
                            .to_string(),
                    )),
                    None => Err(ServerError::DataAuthRequired(
                        "the breakage-reports outbox requires the GUI token or a validated REST \
                         credential"
                            .to_string(),
                    )),
                },
            }
        };
    match resolved {
        Ok((principal, authenticated_here)) => {
            if authenticated_here {
                insert_single_user_context(&mut req, &principal);
            }
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "breakage_reports_route_refused",
                path = %path,
                reason = %error,
                "refused a breakage-reports outbox request"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhUiToken"),
                );
            }
            response
        }
    }
}

/// Insert the tenant-zero context for a principal this layer authenticated,
/// so the tenant middleware's unauthenticated fallback is never what admits
/// the request.
///
/// The principal's `user_id` is the cooperative `X-User-Id` attribution, as
/// the tenant middleware's single-user path carries it: the credentials reads
/// (Account-Limits-Dashboard AL7) keep the Credential-Automation M12 owner
/// scoping, which is by that id. It is a hint, never a credential.
pub(crate) fn insert_single_user_context(req: &mut Request, principal: &DataPrincipal) {
    let owner = matches!(principal, DataPrincipal::HumanUi { .. });
    let user_id = crate::middleware::tenant::extract_user_id_header(req.headers());
    req.extensions_mut().insert(TenantContext::default());
    req.extensions_mut().insert(TeamContext::new(TenantContext::default(), None));
    req.extensions_mut().insert(RequestPrincipal::default());
    req.extensions_mut().insert(AuthenticatedTenantPrincipal {
        user_id,
        // The human UI acts as the deployment owner, like every single-user
        // caller; an agent session gets no org role.
        role: owner.then(|| "owner".to_string()),
    });
}

/// Admit a live chat tool request ([`is_session_tool_route`]) that carries a
/// session capability token: the token must verify, name a live session and
/// list at least one conversation-model history source. A token without one
/// is refused (`403 data-source-not-granted`), as every session token was on
/// these routes before SDS8: the tools serve a session nothing but the
/// history, which the handler reads only for the sources the token lists,
/// through the governed read path (`crate::handlers::chat_tools`).
async fn authorize_session_tool(
    state: &AppState,
    mut req: Request,
    next: Next,
    path: &str,
) -> Response {
    let Presented::SessionToken(token) = presented_credential(req.headers()) else {
        return ServerError::DataAuthRequired("a session capability token is required".to_string())
            .into_response();
    };
    match authorize_session_token(
        state,
        token,
        ah_domain_types::conversation::HISTORY_MODEL_SOURCES,
        false,
    )
    .await
    {
        Ok(principal) => {
            insert_single_user_context(&mut req, &principal);
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "session_tool_auth_failure",
                path = %path,
                reason = %error,
                "refused a session token on a chat tool"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhSessionToken"),
                );
            }
            response
        }
    }
}

/// A session the server launched as the Manager, and the scope it acts in.
#[derive(Debug, Clone)]
pub(crate) struct ManagerSession {
    /// The organization the session belongs to (its own row's, never the
    /// request's); the default one on a single-user daemon.
    pub tenant: TenantContext,
    /// The team the session is owned by, on a multi-tenant hub.
    pub team: Option<ah_local_db::TeamId>,
}

/// What [`session_scope`] reads of a session: its own tenant and team, and
/// whether it is one of the Manager's.
pub(crate) struct SessionScope {
    pub scope: ManagerSession,
    /// The session's execution contract names the Manager as its launch
    /// caller.
    pub manager: bool,
}

/// The Manager scope of session `session_id` ([`session_scope`]), `Some`
/// only for a session of the Manager.
pub(crate) async fn manager_session(
    state: &AppState,
    session_id: &str,
) -> Result<Option<ManagerSession>, ServerError> {
    Ok(session_scope(state, session_id)
        .await?
        .filter(|session| session.manager)
        .map(|session| session.scope))
}

/// The scope of session `session_id`: its tenant and team, and whether it
/// is the Manager's. It is the Manager's when its execution contract's
/// caller kind is `manager`, which only the server's own Manager launch
/// writes (`FreshSpawnHost`, through `TaskLaunchOrigin`); it is not for
/// every other session, including a worker whose task carries the
/// `ah.manager.role` label (any task launch can set a label) and a session
/// with no contract. Operator decision 2026-11-26 (option 1 of
/// `issues/2026-11-26-a-manager-fork-cannot-reply-on-a-hosted-hub-and-the-manager-marker-is-spoofable.org`).
/// `None` for a hosted session with no organization, which is nobody's to
/// act for.
///
/// The tenant and team are the session's own, read from its row (the
/// tenant-global read of the background login on a hosted hub, since the
/// token names no tenant); the contract is then read under that tenant, as
/// the execution-contract route reads it.
pub(crate) async fn session_scope(
    state: &AppState,
    session_id: &str,
) -> Result<Option<SessionScope>, ServerError> {
    use ah_local_db::SessionStore as DbSessionStore;
    let internal = |what: &str, error: &dyn std::fmt::Display| {
        ServerError::Internal(format!("{what} of session {session_id}: {error}"))
    };
    let multi_tenant = matches!(state.config.deployment_mode, DeploymentMode::MultiTenant);
    let pool = state.background_db.pool();
    let org_id = DbSessionStore::tenant_id_for_session(pool, session_id)
        .await
        .map_err(|error| internal("read the tenant", &error))?;
    let tenant = match org_id.as_deref() {
        Some(org_id) => TenantContext::new(
            ah_local_db::TenantId::new(org_id)
                .map_err(|error| internal("parse the tenant", &error))?,
        ),
        // A hosted session always has an organization; one without is
        // nobody's to act for.
        None if multi_tenant => return Ok(None),
        None => TenantContext::default(),
    };
    let team = if multi_tenant {
        DbSessionStore::team_id_for_session(pool, session_id)
            .await
            .map_err(|error| internal("read the team", &error))?
            .map(ah_local_db::TeamId::new)
            .transpose()
            .map_err(|error| internal("parse the team", &error))?
    } else {
        None
    };
    let task_id = DbSessionStore::for_database(state.db.as_ref(), &tenant)
        .get(session_id)
        .await
        .map_err(|error| internal("read the row", &error))?
        .and_then(|record| record.task_id);
    let contract = crate::admission::contract_for_launch(
        state.db.as_ref(),
        tenant.org_id().as_str(),
        session_id,
        task_id.as_deref(),
    )
    .await
    .map_err(ServerError::Internal)?;
    let launched_by_manager = contract.is_some_and(|contract| {
        contract.stored.caller_kind
            == ah_rest_api_contract::execution_profiles::LaunchCallerKind::Manager.as_str()
    });
    Ok(Some(SessionScope {
        scope: ManagerSession { tenant, team },
        manager: launched_by_manager,
    }))
}

/// Admit a session capability token of a live session to a Manager route
/// ([`is_session_manager_route`]), on a single-user daemon and on a
/// multi-tenant hub. No data source is required. A session of the Manager
/// ([`session_scope`]) is admitted on every one of these routes; any other
/// session only on the routes it asks the Manager on
/// ([`is_session_ask_route`], `ah manager ask`), where the handlers keep it
/// to its own conversations, and is refused with `403` on the rest, whatever
/// its labels say.
///
/// On a multi-tenant hub the request then acts for the session's own tenant
/// and team, with a principal that has no user and no organization role (the
/// Manager acts for the organization, as a schedule does), and the routes
/// that read the hub-wide AREQ ledger ([`is_areq_ledger_read_route`]) are
/// refused: the ledger has no tenant filter until FM25.
async fn authorize_session_manager_route(
    state: &AppState,
    mut req: Request,
    next: Next,
    path: &str,
) -> Response {
    let Presented::SessionToken(token) = presented_credential(req.headers()) else {
        return ServerError::DataAuthRequired("a session capability token is required".to_string())
            .into_response();
    };
    let multi_tenant = matches!(state.config.deployment_mode, DeploymentMode::MultiTenant);
    // Decided before the first await: a request body is not `Sync`, so the
    // request cannot be borrowed across one.
    let refuse_ledger = multi_tenant && is_areq_ledger_read_route(req.method(), path);
    let asks = is_session_ask_route(req.method(), path);
    let admitted = async {
        let principal = authorize_session_token(state, token, &[], true).await?;
        let DataPrincipal::AgentSession { session_id, .. } = &principal else {
            return Err(ServerError::Forbidden(
                "a Manager route takes a session capability token".to_string(),
            ));
        };
        let manager = match session_scope(state, session_id).await? {
            Some(session) if session.manager || asks => session.scope,
            _ => {
                return Err(ServerError::Forbidden(format!(
                    "session {session_id} is not a session of the workspace's Manager; another \
                     session only asks the Manager (`ah manager ask`): it may start a \
                     conversation and read and add to the ones it asked"
                )));
            }
        };
        if refuse_ledger {
            return Err(ServerError::Forbidden(
                "the AREQ ledger is one hub-wide ledger that is not tenant-scoped (FM25), so a \
                 session token cannot read it on a multi-tenant hub"
                    .to_string(),
            ));
        }
        Ok((principal, manager))
    }
    .await;
    match admitted {
        Ok((principal, manager)) => {
            if multi_tenant {
                let ManagerSession { tenant, team } = manager;
                req.extensions_mut().insert(TeamContext::new(tenant.clone(), team));
                req.extensions_mut().insert(tenant);
                req.extensions_mut().insert(RequestPrincipal::default());
                req.extensions_mut().insert(AuthenticatedTenantPrincipal {
                    user_id: None,
                    role: None,
                });
            } else {
                insert_single_user_context(&mut req, &principal);
            }
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "session_manager_route_auth_failure",
                path = %path,
                reason = %error,
                "refused a session token on a Manager route"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhSessionToken"),
                );
            }
            response
        }
    }
}

/// Admit a request to a session browser route ([`is_session_browser_route`])
/// only with a session capability token of a live session, on a single-user
/// daemon. The layer requires no data source: listing a session's own
/// handoffs reads nothing else, and the browser routes check the profile's
/// grant (`browser-profile:<name>`) themselves, because the profile is in the
/// request body (`crate::browser_hosts`). Every other credential, and none,
/// is refused (`401`): a UI credential has no business driving an agent's
/// browser, and the handlers scope every call to the token's session.
async fn authorize_session_browser_route(
    state: &AppState,
    mut req: Request,
    next: Next,
    path: &str,
) -> Response {
    let resolved = if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        Err(ServerError::DataAuthRequired(
            "a session's browser runs through a single-user daemon only".to_string(),
        ))
    } else {
        match presented_credential(req.headers()) {
            Presented::SessionToken(token) => {
                authorize_session_token(state, token, &[], true).await
            }
            _ => Err(ServerError::DataAuthRequired(
                "a session's browser routes take the session's capability token \
                 (AH_SESSION_TOKEN)"
                    .to_string(),
            )),
        }
    };
    match resolved {
        Ok(principal) => {
            insert_single_user_context(&mut req, &principal);
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "session_browser_auth_failure",
                path = %path,
                reason = %error,
                "refused a request to a session browser route"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhSessionToken"),
                );
            }
            response
        }
    }
}

/// Admit a request to a session ledger route ([`is_session_ledger_route`])
/// or to the session telemetry ingest ([`is_session_telemetry_route`]) only
/// with a session capability token of a recorded session, on a single-user
/// daemon. The layer requires no data source: the routes serve the token's
/// own session's rows, or forward its own telemetry, and nothing else. An
/// ended session's token is admitted: its own monitor reads the end of its
/// stream here, a capture wrapper flushes its last spans as the session ends,
/// and the handlers act only on that session. Every other credential, and
/// none, is refused (`401`).
async fn authorize_session_ledger_route(
    state: &AppState,
    mut req: Request,
    next: Next,
    path: &str,
) -> Response {
    let resolved = if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        Err(ServerError::DataAuthRequired(
            "a session's own ledger and telemetry ingest are served by a single-user daemon only"
                .to_string(),
        ))
    } else {
        match presented_credential(req.headers()) {
            Presented::SessionToken(token) => {
                authorize_session_token_of(state, token, &[], true, SessionState::Recorded).await
            }
            _ => Err(ServerError::DataAuthRequired(
                "a session's own ledger and telemetry ingest routes take the session's \
                 capability token (AH_SESSION_TOKEN)"
                    .to_string(),
            )),
        }
    };
    match resolved {
        Ok(principal) => {
            insert_single_user_context(&mut req, &principal);
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "session_ledger_auth_failure",
                path = %path,
                reason = %error,
                "refused a request to a session ledger route"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhSessionToken"),
                );
            }
            response
        }
    }
}

/// Admit a request to a human-UI-only route ([`is_human_ui_route`]) only with
/// a UI credential, and hand the handler its [`DataPrincipal`].
async fn authorize_human_ui_route(
    state: &AppState,
    mut req: Request,
    next: Next,
    path: &str,
) -> Response {
    let resolved = if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        Err(ServerError::DataAuthRequired(
            "step-up and the data-source audit exist only on a single-user daemon".to_string(),
        ))
    } else {
        resolve_human_ui_principal(state, req.headers(), req.method())
    };
    match resolved {
        Ok(principal) => {
            insert_single_user_context(&mut req, &principal);
            req.extensions_mut().insert(principal);
            next.run(req).await
        }
        Err(error) => {
            tracing::warn!(
                target: "ah_audit",
                event = "human_ui_route_refused",
                path = %path,
                reason = %error,
                "refused a request to a human-UI-only route"
            );
            let mut response = error.into_response();
            if response.status() == StatusCode::UNAUTHORIZED {
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("AhUiToken"),
                );
            }
            response
        }
    }
}

fn principal_label(principal: &DataPrincipal) -> &'static str {
    match principal {
        DataPrincipal::AgentSession { .. } => "agent-session",
        DataPrincipal::HumanUi { .. } => "human-ui",
        DataPrincipal::RestCredential | DataPrincipal::TenantRestCredential { .. } => {
            "rest-credential"
        }
    }
}

fn principal_session(principal: &DataPrincipal) -> &str {
    match principal {
        DataPrincipal::AgentSession { session_id, .. } => session_id,
        _ => "",
    }
}

/// Whether `method` `path` is a route a session sends a message on as itself
/// (ANC-AREQ7, `specs/REST-Service/API.md` § Send Prompt to Existing Session,
/// "A session as the sender"): `POST /api/v1/sessions/{id}/prompt` and
/// `POST /api/v1/sessions/{id}/messages`, for one non-empty `{id}`.
pub fn is_session_sender_route(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let Some(rest) = path.strip_prefix("/api/v1/sessions/") else {
        return false;
    };
    let mut segments = rest.split('/');
    let (Some(id), Some(last), None) = (segments.next(), segments.next(), segments.next()) else {
        return false;
    };
    !id.is_empty() && matches!(last, "prompt" | "messages")
}

/// Admit a session capability token on a [`is_session_sender_route`]: on a
/// single-user server, as the token's session, live; a multi-tenant server
/// refuses it (`401`), as no session of a hub's tenants holds a token it
/// minted. The handler records the token's session as the sender.
async fn authorize_session_sender(state: &AppState, mut req: Request, next: Next) -> Response {
    if matches!(state.config.deployment_mode, DeploymentMode::MultiTenant) {
        return ServerError::DataAuthRequired(
            "a session capability token sends messages only on the daemon that launched the \
             session"
                .to_string(),
        )
        .into_response();
    }
    let Presented::SessionToken(token) = presented_credential(req.headers()) else {
        return ServerError::DataAuthRequired("no session capability token".to_string())
            .into_response();
    };
    let principal = match authorize_session_token(state, token, &[], true).await {
        Ok(principal) => principal,
        Err(error) => return error.into_response(),
    };
    insert_single_user_context(&mut req, &principal);
    req.extensions_mut().insert(principal);
    next.run(req).await
}

/// Whether a session capability token is admitted on `method` `path` at the
/// session listener at all: a data endpoint, or one of the session's tool,
/// browser, ledger, telemetry or Manager routes. Task and session creation
/// are not among them, so nothing inside a sandbox can create a task with a
/// session token (Task-Completion-Criteria.md TCC-AREQ9).
pub fn session_token_route(method: &Method, path: &str) -> bool {
    data_endpoint_sources(method, path).is_some()
        || is_session_sender_route(method, path)
        || is_session_tool_route(method, path)
        || is_session_browser_route(path)
        || is_session_ledger_route(path)
        || is_session_telemetry_route(path)
        || is_session_manager_route(method, path)
}

/// The outermost layer of the session listener: only a session capability
/// token (on a data endpoint) or an SDK token gets through. Everything else,
/// including requests with no credential, a malformed one, a REST credential
/// or a UI cookie, is refused with `401`.
///
/// The gate verifies the token's signature, expiry and scope itself, with the
/// deployment's issuer, instead of trusting its scheme: what this port admits
/// must not depend on a later layer recognising the header. The inner layers
/// then check the rest (the session is live and granted the endpoint's
/// sources; the SDK route allowlist and task scope).
pub async fn session_listener_gate(
    State(issuer): State<std::sync::Arc<crate::sdk_auth::SdkTokenIssuer>>,
    req: Request,
    next: Next,
) -> Response {
    let refusal = match presented_credential(req.headers()) {
        Presented::SessionToken(token) => {
            if !session_token_route(req.method(), req.uri().path()) {
                return ServerError::Forbidden(
                    "a session capability token is accepted only on data endpoints".to_string(),
                )
                .into_response();
            }
            match issuer.validate_session_capability(token) {
                Ok(_) => return next.run(req).await,
                Err(error) => error.to_string(),
            }
        }
        Presented::SdkToken(token) => match issuer.validate(token) {
            Ok(_) => return next.run(req).await,
            Err(error) => error.to_string(),
        },
        _ => "the daemon's session listener accepts only session capability and SDK tokens"
            .to_string(),
    };
    tracing::warn!(
        target: "ah_audit",
        event = "session_listener_refused",
        path = %req.uri().path(),
        reason = %refusal,
        "refused a request on the session listener"
    );
    let mut response = ServerError::DataAuthRequired(refusal).into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("AhSessionToken, AhSdkToken"),
    );
    response
}

/// Query of the one-time login exchange.
#[derive(Debug, serde::Deserialize)]
pub struct UiLoginQuery {
    code: Option<String>,
}

/// `GET /api/v1/auth/ui-login?code=…`: redeem a login code minted by
/// `ah webui --open` or `--login-url`, set the WebUI session cookie and go to
/// the WebUI. The session is a browser-length web session of method
/// `login-link` (SETPW-AREQ4).
pub async fn ui_login(
    State(state): State<AppState>,
    peer: Option<axum::extract::ConnectInfo<std::net::SocketAddr>>,
    headers: HeaderMap,
    Query(query): Query<UiLoginQuery>,
) -> Response {
    use crate::webui_session::{SignInMethod, SignInOutcome, request_origin, session_cookie};
    let origin = request_origin(
        peer.map(|axum::extract::ConnectInfo(addr)| addr.ip()),
        &headers,
        &state.ui_auth.web_sessions().config().trusted_proxies,
    );
    let events = state.ui_auth.sign_in_events();
    let code = query.code.unwrap_or_default();
    let session = if code.is_empty() {
        Ok(None)
    } else {
        state.ui_auth.exchange_login_code(&code).await
    };
    let mut response = match session {
        Ok(Some((secret, _))) => {
            let mut response = (StatusCode::SEE_OTHER, [(header::LOCATION, "/")]).into_response();
            match session_cookie(&secret, None, origin.https) {
                Ok(value) => {
                    response.headers_mut().insert(header::SET_COOKIE, value);
                }
                Err(error) => {
                    events.record(SignInMethod::LoginLink, SignInOutcome::Error, &origin);
                    return error.into_response();
                }
            }
            events.record(SignInMethod::LoginLink, SignInOutcome::SignedIn, &origin);
            response
        }
        Ok(None) => {
            events.record(SignInMethod::LoginLink, SignInOutcome::InvalidLink, &origin);
            ServerError::DataAuthRequired(
                "the login link is invalid, expired or already used; run `ah webui --open` again"
                    .to_string(),
            )
            .into_response()
        }
        Err(error) => {
            events.record(SignInMethod::LoginLink, SignInOutcome::Error, &origin);
            error.into_response()
        }
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

/// The value of [`SESSION_URL_ENV`] for the session listener at `addr`, as
/// every launch the daemon gives a session receives it:
/// `http://<addr>/api/v1`. A client takes the listener's root from it with
/// [`session_listener_root`].
pub fn session_listener_url(addr: std::net::SocketAddr) -> String {
    format!("http://{addr}/api/v1")
}

/// The root (`http://<addr>/`, ending with `/`) of the session listener a
/// [`SESSION_URL_ENV`] value names: the value is the listener's `…/api/v1`
/// ([`session_listener_url`]), and a bare origin is accepted too. A client
/// appends `api/v1/…` paths to it, so neither spelling doubles the prefix.
pub fn session_listener_root(base: &str) -> Result<String, url::ParseError> {
    let mut url = url::Url::parse(base.trim())?;
    let path = url.path().trim_end_matches('/').to_string();
    let path = path.strip_suffix("/api/v1").unwrap_or(&path).to_string();
    url.set_path(&format!("{path}/"));
    url.set_query(None);
    url.set_fragment(None);
    Ok(url.to_string())
}

/// SDS5: the session listener whose address the sessions a server launches
/// are told ([`SESSION_URL_ENV`]), shared by the executor that tells them
/// ([`SessionCapabilities`]) and the server that serves it
/// ([`crate::server::Server::bind`]), so the address a session is told is
/// always the listener that is served.
///
/// Every server that launches sessions serves one, because a sandboxed
/// session reaches the daemon through it alone, and a sandboxed launch that
/// cannot report its narrowed browser network there does not start its agent
/// (`specs/Browser-Automation/Browser-Command.md`). Where it comes from:
///
/// - an embedder that binds the listener itself names its address in
///   [`crate::config::ServerConfig::session_listener_addr`] and serves it
///   ([`Self::named`]): `ah daemon`, which must keep the same port across an
///   in-place exec, through `BoundServer::with_session_listener`, and `ah acp`,
///   which serves no REST port, through `Server::spawn_session_listener`;
/// - otherwise a server whose executor launches sessions binds its own
///   ([`Self::bind_own`]) when its dependencies are built, before the
///   executor starts (it may relaunch persisted sessions at once), and
///   `Server::bind` serves it. Connections a session makes before then wait
///   in the listener's backlog.
///
/// A server that launches no session (a read-only replay server, the mock
/// dependencies) has none and tells nobody one.
#[derive(Clone, Default)]
pub struct SessionListenerSlot(std::sync::Arc<Mutex<SessionListenerSlotInner>>);

#[derive(Default)]
struct SessionListenerSlotInner {
    /// The address launched sessions are told.
    addr: Option<std::net::SocketAddr>,
    /// The listener the server bound itself, until `Server::bind` takes it.
    own: Option<std::net::TcpListener>,
}

impl std::fmt::Debug for SessionListenerSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionListenerSlot")
            .field("addr", &self.addr())
            .finish_non_exhaustive()
    }
}

impl SessionListenerSlot {
    /// The listener at `addr`, which the embedder binds and serves itself;
    /// `None` names none.
    pub fn named(addr: Option<std::net::SocketAddr>) -> Self {
        Self(std::sync::Arc::new(Mutex::new(SessionListenerSlotInner {
            addr,
            own: None,
        })))
    }

    /// Bind the server's own session listener: always loopback, on an
    /// OS-assigned port, as `ah daemon` binds its own. It is bound now, not
    /// when it is served, so its address is final before any session is told
    /// it (no port can be taken in between). A failure is the server's: it
    /// cannot launch the sessions it runs.
    pub fn bind_own() -> std::io::Result<Self> {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        // Tokio serves it (`tokio::net::TcpListener::from_std`).
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        Ok(Self(std::sync::Arc::new(Mutex::new(
            SessionListenerSlotInner {
                addr: Some(addr),
                own: Some(listener),
            },
        ))))
    }

    /// The address launched sessions are told, if any.
    pub fn addr(&self) -> Option<std::net::SocketAddr> {
        self.lock().addr
    }

    /// The listener the server bound itself, for `Server::bind` to serve;
    /// `None` when the embedder serves the listener, or it was taken already.
    pub(crate) fn take_own(&self) -> Option<std::net::TcpListener> {
        self.lock().own.take()
    }

    /// The embedder serves the listener whose address is `addr` instead
    /// (`BoundServer::with_session_listener`): sessions launched from now on
    /// are told it, and a listener of the server's own not yet served is
    /// closed.
    ///
    /// When the attached listener's address cannot be read, no address is
    /// told any more: the one held before may name a listener that is no
    /// longer served (the server's own, which the attached one replaces), and
    /// a session told an unserved address would wait on it. A session
    /// launched without one fails closed instead: its launcher refuses a
    /// session token without a listener (`ah agent start`). Returns the
    /// error so the embedder can report it.
    pub(crate) fn serve_attached(
        &self,
        addr: std::io::Result<std::net::SocketAddr>,
    ) -> std::io::Result<()> {
        let mut inner = self.lock();
        inner.own = None;
        match addr {
            Ok(addr) => {
                inner.addr = Some(addr);
                Ok(())
            }
            Err(error) => {
                inner.addr = None;
                Err(error)
            }
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SessionListenerSlotInner> {
        // The guarded state is two plain fields, each written whole.
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Mints the session capability environment of a session the executor
/// launches: [`SESSION_TOKEN_ENV`] and, when the server serves a session
/// listener ([`SessionListenerSlot`]), [`SESSION_URL_ENV`].
#[derive(Clone)]
pub struct SessionCapabilities {
    issuer: std::sync::Arc<crate::sdk_auth::SdkTokenIssuer>,
    /// Read at each launch: the listener's address may be named after the
    /// executor is built (`BoundServer::with_session_listener`).
    session_listener: SessionListenerSlot,
    /// SDS7: which sources the configuration offers to agent sessions
    /// (`agent-access = "granted"`). A grant naming any other source is
    /// dropped from the token.
    policy: std::sync::Arc<ah_config_types::data_sources::DataAccessPolicy>,
    /// SDS10: the brokers of granted endpoint sources.
    endpoint_brokers: Option<std::sync::Arc<crate::endpoint_brokers::EndpointBrokers>>,
    /// FM23: what a Manager session's launch gets besides its capability
    /// token: the credentials of the ordinary CLI.
    manager_credentials: Option<crate::manager_consent::ManagerCredentials>,
}

impl std::fmt::Debug for SessionCapabilities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionCapabilities")
            .field("session_listener", &self.session_listener)
            .finish_non_exhaustive()
    }
}

impl SessionCapabilities {
    /// Capabilities with the default data-source policy, which offers no
    /// source to agents; see [`Self::with_data_access_policy`]. Sessions are
    /// told the session listener at `session_listener`, if any.
    pub fn new(
        issuer: std::sync::Arc<crate::sdk_auth::SdkTokenIssuer>,
        session_listener: Option<std::net::SocketAddr>,
    ) -> Self {
        Self::for_listener(issuer, SessionListenerSlot::named(session_listener))
    }

    /// [`Self::new`], telling sessions the listener `session_listener` holds
    /// when each is launched (the server's, [`crate::state::AppState::session_listener`]).
    pub fn for_listener(
        issuer: std::sync::Arc<crate::sdk_auth::SdkTokenIssuer>,
        session_listener: SessionListenerSlot,
    ) -> Self {
        Self {
            issuer,
            session_listener,
            policy: std::sync::Arc::default(),
            endpoint_brokers: None,
            manager_credentials: None,
        }
    }

    /// FM23: give every Manager session this executor launches a Bearer JWT
    /// and the server's URL ([`crate::manager_consent::ManagerCredentials`]).
    pub fn with_manager_credentials(
        mut self,
        credentials: crate::manager_consent::ManagerCredentials,
    ) -> Self {
        self.manager_credentials = Some(credentials);
        self
    }

    /// The Manager credentials, when the daemon mints them.
    pub fn manager_credentials(&self) -> Option<&crate::manager_consent::ManagerCredentials> {
        self.manager_credentials.as_ref()
    }

    /// The data-source policy that decides which granted sources a token may
    /// list (the daemon's `[data-sources]` configuration).
    pub fn with_data_access_policy(
        mut self,
        policy: ah_config_types::data_sources::DataAccessPolicy,
    ) -> Self {
        self.policy = std::sync::Arc::new(policy);
        self
    }

    /// SDS10: start a broker for every endpoint source a launch's token lists
    /// (see [`crate::endpoint_brokers`]), whose URL the session gets as
    /// `AH_ENDPOINT_<NAME>_URL`.
    pub fn with_endpoint_brokers(
        mut self,
        brokers: std::sync::Arc<crate::endpoint_brokers::EndpointBrokers>,
    ) -> Self {
        self.endpoint_brokers = Some(brokers);
        self
    }

    /// The sources a token for a launch granted `granted` lists: the launch's
    /// grant (its execution contract's `data-sources`; an unset grant grants
    /// nothing) restricted to the sources the configuration offers to agents
    /// (`specs/Sensitive-Data-Sources.md` § "Session availability",
    /// conditions 1 and 2), deduplicated, in grant order.
    pub fn token_sources(&self, granted: &[String]) -> Vec<String> {
        let mut sources: Vec<String> = Vec::new();
        for source in granted {
            if !self.policy.offers_to_agents(source) {
                tracing::info!(
                    source = %source,
                    "a launch grants a data source the configuration does not offer to agents; \
                     the session's token does not list it"
                );
                continue;
            }
            if !sources.contains(source) {
                sources.push(source.clone());
            }
        }
        sources
    }

    /// The environment entries for `session_id`, whose launch grants
    /// `granted` (see [`Self::token_sources`]).
    pub fn environment(
        &self,
        session_id: &str,
        granted: &[String],
    ) -> Result<Vec<(String, String)>, ServerError> {
        let sources = self.token_sources(granted);
        let mut env = vec![(
            SESSION_TOKEN_ENV.to_string(),
            self.issuer.mint_session_capability_token(session_id, &sources)?,
        )];
        env.push((
            DATA_SOURCE_GRANT_ENV.to_string(),
            serde_json::to_string(&sources).map_err(|error| {
                ServerError::Internal(format!("encode the data-source grant: {error}"))
            })?,
        ));
        if let Some(addr) = self.session_listener.addr() {
            env.push((SESSION_URL_ENV.to_string(), session_listener_url(addr)));
        }
        // SDS10: every granted endpoint gets its broker and its secret-free
        // URL. A launch whose endpoint cannot be brokered fails, rather than
        // start a session without what it was granted.
        let endpoints: Vec<&String> =
            sources.iter().filter(|source| source.starts_with("endpoint:")).collect();
        match &self.endpoint_brokers {
            Some(brokers) => {
                let urls = brokers
                    .start_for_session(session_id, None, &sources)
                    .map_err(ServerError::BadRequest)?;
                env.extend(urls);
            }
            None if !endpoints.is_empty() => {
                return Err(ServerError::BadRequest(
                    "the session is granted an endpoint, and this daemon brokers none".to_string(),
                ));
            }
            None => {}
        }
        Ok(env)
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn session_manager_routes_are_the_conversation_routes_and_the_ledger_reads_only() {
        let admitted = [
            (Method::GET, "/api/v1/areqs"),
            (Method::GET, "/api/v1/areqs/agent-harbor:FM-AREQ39"),
            (Method::GET, "/api/v1/active-branches"),
            (Method::GET, "/api/v1/initiatives"),
            (Method::GET, "/api/v1/manager/conversations"),
            (Method::POST, "/api/v1/manager/conversations"),
            (Method::GET, "/api/v1/manager/conversations/conv_1"),
            (Method::GET, "/api/v1/manager/conversations/conv_1/turns"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/turns"),
            (Method::GET, "/api/v1/manager/conversations/conv_1/events"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/settle"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/reopen"),
        ];
        for (method, path) in admitted {
            assert!(is_session_manager_route(&method, path), "{method} {path}");
        }
        let refused = [
            // Deciding on an AREQ is the operator's.
            (Method::POST, "/api/v1/areqs/proposal:x/approve"),
            (Method::POST, "/api/v1/areqs/proposal:x/reject"),
            (Method::PATCH, "/api/v1/areqs/proposal:x"),
            // The operator's own conveniences.
            (Method::POST, "/api/v1/manager/conversations/conv_1/read"),
            (Method::PATCH, "/api/v1/manager/conversations/conv_1"),
            (Method::DELETE, "/api/v1/manager/conversations/conv_1"),
            (Method::POST, "/api/v1/manager/conversations//turns"),
            (
                Method::GET,
                "/api/v1/manager/conversations/conv_1/turns/extra",
            ),
            (Method::GET, "/api/v1/sessions"),
            (Method::GET, "/areqs"),
        ];
        for (method, path) in refused {
            assert!(!is_session_manager_route(&method, path), "{method} {path}");
        }
    }
    use super::*;

    /// An asking session (`ah manager ask`) reaches the routes it asks on:
    /// starting a conversation, reading one, its turns and its events, and
    /// adding a turn. Each is a Manager route, so the session listener admits
    /// it; listing, settling, reopening and the ledger are not among them.
    #[test]
    fn the_ask_routes_are_the_conversation_routes_a_question_needs() {
        let asks = [
            (Method::POST, "/api/v1/manager/conversations"),
            (Method::GET, "/api/v1/manager/conversations/conv_1"),
            (Method::GET, "/api/v1/manager/conversations/conv_1/turns"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/turns"),
            (Method::GET, "/api/v1/manager/conversations/conv_1/events"),
        ];
        for (method, path) in asks {
            assert!(is_session_ask_route(&method, path), "{method} {path}");
            assert!(is_session_manager_route(&method, path), "{method} {path}");
            assert!(session_token_route(&method, path), "{method} {path}");
        }
        for (method, path) in [
            (Method::GET, "/api/v1/manager/conversations"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/settle"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/reopen"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/read"),
            (Method::PATCH, "/api/v1/manager/conversations/conv_1"),
            (Method::POST, "/api/v1/manager/conversations/conv_1"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/events"),
            (Method::GET, "/api/v1/manager/conversations//turns"),
            (Method::GET, "/api/v1/manager/conversations/conv_1/feedback"),
            (Method::GET, "/api/v1/manager/conversationsx"),
            (Method::GET, "/api/v1/areqs"),
        ] {
            assert!(!is_session_ask_route(&method, path), "{method} {path}");
        }
    }

    /// The routes a multi-tenant hub refuses to a session token (FM25) are the
    /// four ledger reads, all of them Manager routes, and no conversation route.
    #[test]
    fn the_ledger_reads_are_the_manager_routes_a_multi_tenant_hub_refuses() {
        for path in [
            "/api/v1/areqs",
            "/api/v1/areqs/agent-harbor:FM-AREQ39",
            "/api/v1/active-branches",
            "/api/v1/initiatives",
        ] {
            assert!(is_areq_ledger_read_route(&Method::GET, path), "GET {path}");
            assert!(is_session_manager_route(&Method::GET, path), "GET {path}");
            assert!(
                !is_areq_ledger_read_route(&Method::POST, path),
                "POST {path}"
            );
        }
        for (method, path) in [
            (Method::GET, "/api/v1/manager/conversations"),
            (Method::POST, "/api/v1/manager/conversations/conv_1/turns"),
            (Method::GET, "/api/v1/manager/conversations/conv_1/turns"),
            (Method::POST, "/api/v1/areqs/proposal:x/approve"),
            (Method::GET, "/areqs"),
        ] {
            assert!(!is_areq_ledger_read_route(&method, path), "{method} {path}");
        }
    }

    /// The session telemetry ingest is exactly its two signal routes: nothing
    /// under or beside them takes the session-token-only gate by accident.
    #[test]
    fn the_session_telemetry_ingest_is_its_two_signal_routes_only() {
        assert!(is_session_telemetry_route(
            "/api/v1/telemetry/otel/ingest/v1/traces"
        ));
        assert!(is_session_telemetry_route(
            "/api/v1/telemetry/otel/ingest/v1/metrics"
        ));
        for path in [
            "/api/v1/telemetry/otel/ingest",
            "/api/v1/telemetry/otel/ingest/",
            "/api/v1/telemetry/otel/ingest/v1/logs",
            "/api/v1/telemetry/otel/ingest/v1/traces/",
            "/api/v1/telemetry/otel/ingest/v1/traces/x",
            "/api/v1/telemetry/otel/test-export",
            "/telemetry/otel/ingest/v1/traces",
        ] {
            assert!(!is_session_telemetry_route(path), "{path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_the_history_tree_is_a_data_endpoint() {
        for path in [
            "/api/v1/chat-history",
            "/api/v1/chat-history/status",
            "/api/v1/chat-history/sessions",
            "/api/v1/chat-history/sessions/gemini:a@example.test:1",
            "/api/v1/chat-history/facets",
        ] {
            assert_eq!(
                data_endpoint_sources(&Method::GET, path),
                Some(BOTH_HISTORY_SOURCES),
                "{path}"
            );
        }
        for path in [
            "/api/v1/chat-historyx",
            "/api/v1/sessions",
            "/chat-history/sessions",
            "/api/v2/chat-history/sessions",
            "/",
        ] {
            assert_eq!(data_endpoint_sources(&Method::GET, path), None, "{path}");
        }
    }

    /// SDS8: the per-source history tree is a data endpoint of both history
    /// sources for which a token needs to list only one, and only the two
    /// live chat tools (by `POST`) take a session token off the data trees.
    #[test]
    #[serial_test::parallel(env)]
    fn the_history_tree_needs_one_source_and_two_chat_tools_take_a_session_token() {
        for path in [
            "/api/v1/history",
            "/api/v1/history/sources",
            "/api/v1/history/search",
            "/api/v1/history/conversations/gemini:a@example.test:1/thread",
        ] {
            assert_eq!(
                data_endpoint_sources(&Method::GET, path),
                Some(ah_domain_types::conversation::HISTORY_MODEL_SOURCES),
                "{path}"
            );
            assert!(!requires_every_source(path), "{path}");
        }
        for path in [
            "/api/v1/historyx",
            "/api/v1/chat-history/sessions",
            "/api/v1/account-limits",
        ] {
            assert!(requires_every_source(path), "{path}");
        }
        assert_eq!(
            data_endpoint_sources(&Method::GET, "/api/v1/historyx"),
            None
        );
        assert!(is_session_tool_route(
            &Method::POST,
            "/api/v1/chat/tools/search-messages"
        ));
        assert!(is_session_tool_route(
            &Method::POST,
            "/api/v1/chat/tools/recent-history"
        ));
        for (method, path) in [
            (Method::GET, "/api/v1/chat/tools/search-messages"),
            (Method::POST, "/api/v1/chat/tools/get-user"),
            (Method::POST, "/api/v1/chat/tools/list-room-members"),
            (Method::POST, "/api/v1/chat/tools/search-messages/x"),
        ] {
            assert!(!is_session_tool_route(&method, path), "{method} {path}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_account_limits_tree_is_a_data_endpoint_of_its_own_source() {
        for path in [
            "/api/v1/account-limits",
            "/api/v1/account-limits/events",
            "/api/v1/account-limits/claude%3Awork-a",
        ] {
            assert_eq!(
                data_endpoint_sources(&Method::GET, path),
                Some(ACCOUNT_LIMITS_SOURCES),
                "{path}"
            );
        }
        assert_eq!(ACCOUNT_LIMITS_SOURCES, [ACCOUNT_LIMITS_SOURCE]);
        for path in [
            "/api/v1/account-limitsx",
            "/api/v1/account-limit",
            "/account-limits",
            "/api/v2/account-limits",
        ] {
            assert_eq!(data_endpoint_sources(&Method::GET, path), None, "{path}");
        }
        // Every method: the planned refresh `POST`s are data endpoints too.
        assert_eq!(
            data_endpoint_sources(&Method::POST, "/api/v1/account-limits/claude%3Awork-a"),
            Some(ACCOUNT_LIMITS_SOURCES)
        );
    }

    /// The account picker's items (ACCP-AREQ1) are the account-limits data and
    /// the registry's account names, so `GET /api/v1/account-picker` is a read
    /// data endpoint of the `account-limits` source and nothing near it is.
    #[test]
    #[serial_test::parallel(env)]
    fn the_account_picker_is_a_read_data_endpoint_of_the_account_limits_source() {
        for method in [Method::GET, Method::HEAD] {
            assert_eq!(
                data_endpoint_sources(&method, "/api/v1/account-picker"),
                Some(ACCOUNT_LIMITS_SOURCES)
            );
        }
        assert_eq!(
            data_endpoint_sources(&Method::POST, "/api/v1/account-picker"),
            None,
            "the tree is read-only"
        );
        for path in [
            "/api/v1/account-pickers",
            "/account-picker",
            "/api/v2/account-picker",
        ] {
            assert_eq!(data_endpoint_sources(&Method::GET, path), None, "{path}");
        }
    }

    /// The fleet balance (FBAL-M2) names every account of the fleet, its
    /// verdict and the quota resetting unused on it, which is the
    /// `account-limits` source's data, so `GET /api/v1/fleet/balance` and the
    /// fleet event stream are read data endpoints of that source (SDS-AREQ5),
    /// and nothing else under `/api/v1/fleet` becomes one.
    #[test]
    #[serial_test::parallel(env)]
    fn the_fleet_balance_and_its_stream_are_read_data_endpoints_of_the_account_limits_source() {
        for path in [
            "/api/v1/fleet/balance",
            "/api/v1/fleet/events",
            "/api/v1/fleet/balance/history",
        ] {
            for method in [Method::GET, Method::HEAD] {
                assert_eq!(
                    data_endpoint_sources(&method, path),
                    Some(ACCOUNT_LIMITS_SOURCES),
                    "{method} {path}"
                );
            }
        }
        for path in [
            "/api/v1/fleet",
            "/api/v1/fleet/servers",
            "/api/v1/fleet/balancex",
            "/api/v1/fleet/eventsx",
            "/api/v2/fleet/balance",
        ] {
            assert_eq!(data_endpoint_sources(&Method::GET, path), None, "{path}");
        }
    }

    /// FBAL-M4: the fleet's remedies (the list, one record and its
    /// dismissal) are data endpoints of the `account-limits` source for
    /// every method, and the near misses are not.
    #[test]
    #[serial_test::parallel(env)]
    fn the_fleet_remedies_are_data_endpoints_of_the_account_limits_source() {
        for path in [
            "/api/v1/fleet/remedies",
            "/api/v1/fleet/remedies/rem_01JD0000000000000000000004",
            "/api/v1/fleet/remedies/rem_01JD0000000000000000000004/dismiss",
        ] {
            for method in [Method::GET, Method::HEAD, Method::POST] {
                assert_eq!(
                    data_endpoint_sources(&method, path),
                    Some(ACCOUNT_LIMITS_SOURCES),
                    "{method} {path}"
                );
            }
        }
        for path in ["/api/v1/fleet/remediesx", "/api/v2/fleet/remedies"] {
            assert_eq!(data_endpoint_sources(&Method::GET, path), None, "{path}");
        }
    }

    /// Account-Limits-Dashboard AL11: the two refresh `POST`s are data
    /// endpoints of the `account-limits` source, and the cookie may change
    /// state only there and only with `X-AH-Requested-With: webui` (Option A
    /// of the spec's open question 1).
    #[test]
    #[serial_test::parallel(env)]
    fn only_the_two_refresh_posts_are_account_limits_refreshes() {
        for path in [
            "/api/v1/account-limits/refresh",
            "/api/v1/account-limits/claude%3Awork-a/refresh",
        ] {
            assert!(is_account_limits_refresh(&Method::POST, path), "{path}");
            assert!(!is_account_limits_refresh(&Method::GET, path), "{path}");
            assert_eq!(
                data_endpoint_sources(&Method::POST, path),
                Some(ACCOUNT_LIMITS_SOURCES),
                "{path} is a data endpoint of the account-limits source"
            );
        }
        for path in [
            "/api/v1/account-limits",
            "/api/v1/account-limits/",
            "/api/v1/account-limits//refresh",
            "/api/v1/account-limits/a/b/refresh",
            "/api/v1/account-limits/claude%3Awork-a",
            "/api/v1/account-limits/claude%3Awork-a/refresh/x",
            OBSERVATIONS_BATCH_PATH,
            "/api/v1/credentials/refresh",
        ] {
            assert!(!is_account_limits_refresh(&Method::POST, path), "{path}");
        }
        let mut headers = HeaderMap::new();
        assert!(!cookie_may_change_state(
            &Method::POST,
            "/api/v1/account-limits/refresh",
            &headers
        ));
        headers.insert(REQUESTED_WITH_HEADER, HeaderValue::from_static("other"));
        assert!(!cookie_may_change_state(
            &Method::POST,
            "/api/v1/account-limits/refresh",
            &headers
        ));
        headers.insert(REQUESTED_WITH_HEADER, HeaderValue::from_static("webui"));
        assert!(cookie_may_change_state(
            &Method::POST,
            "/api/v1/account-limits/refresh",
            &headers
        ));
        assert!(!cookie_may_change_state(
            &Method::POST,
            OBSERVATIONS_BATCH_PATH,
            &headers
        ));
    }

    /// Account-Limits-Dashboard AL15: the ingest is a data endpoint that
    /// requires no read grant (the handler authorizes each account), for
    /// `POST` on its exact path only; the rest of the tree keeps its source.
    #[test]
    #[serial_test::parallel(env)]
    fn the_observations_ingest_requires_no_read_grant_and_only_for_its_post() {
        assert!(is_observations_ingest(
            &Method::POST,
            OBSERVATIONS_BATCH_PATH
        ));
        assert_eq!(
            data_endpoint_sources(&Method::POST, OBSERVATIONS_BATCH_PATH),
            Some(&[][..])
        );
        for (method, path) in [
            (Method::GET, OBSERVATIONS_BATCH_PATH),
            (Method::POST, "/api/v1/account-limits/observations%3Abatch"),
            (Method::POST, "/api/v1/account-limits/observations:batch/x"),
            (Method::POST, "/api/v1/account-limits/claude%3Awork-a"),
        ] {
            assert!(!is_observations_ingest(&method, path), "{method} {path}");
            assert_eq!(
                data_endpoint_sources(&method, path),
                Some(ACCOUNT_LIMITS_SOURCES),
                "{method} {path}"
            );
        }
    }

    /// LSM2b: the proxy's history read is exactly `GET`/`HEAD` of one
    /// account's history route, never a prefix, another method or another
    /// route of the tree, which keep their own admission.
    #[test]
    #[serial_test::parallel(env)]
    fn the_proxy_history_read_route_is_exactly_one_account_history() {
        // Vacuity guard: the matcher accepts the route it exists for.
        let history = "/api/v1/account-limits/claude%3Aaccount-A/history";
        assert!(is_account_limit_history_read(&Method::GET, history));
        assert!(is_account_limit_history_read(&Method::HEAD, history));
        for (method, path) in [
            (Method::POST, history),
            (Method::DELETE, history),
            (Method::GET, "/api/v1/account-limits"),
            (Method::GET, "/api/v1/account-limits/"),
            (Method::GET, "/api/v1/account-limits/claude%3Aaccount-A"),
            (
                Method::GET,
                "/api/v1/account-limits/claude%3Aaccount-A/history/x",
            ),
            (
                Method::GET,
                "/api/v1/account-limits/claude%3Aaccount-A/history/",
            ),
            (Method::GET, "/api/v1/account-limits//history"),
            (Method::GET, "/api/v1/account-limits/a/b/history"),
            (
                Method::GET,
                "/api/v1/account-limits/claude%3Aaccount-A/refresh",
            ),
            (Method::GET, "/api/v1/account-limits/history"),
            (Method::POST, OBSERVATIONS_BATCH_PATH),
            (Method::GET, "/api/v1/account-limitsx/a/history"),
            (Method::GET, "/api/v1/credentials/a/history"),
        ] {
            assert!(
                !is_account_limit_history_read(&method, path),
                "{method} {path}"
            );
        }
    }

    /// Account-Limits-Dashboard AL7: the credentials reads serve the registry's
    /// accounts, so they are data endpoints of the `account-limits` source;
    /// the M12 actions on the same paths are not.
    #[test]
    #[serial_test::parallel(env)]
    fn the_credentials_reads_are_data_endpoints_of_the_account_limits_source() {
        let reads = [
            "/api/v1/credentials",
            "/api/v1/credentials/claude%3Awork-a",
            "/api/v1/credentials/claude%3Awork-a/2fa",
            "/api/v1/credentials/claude%3Awork-a/browser-session",
        ];
        for method in [Method::GET, Method::HEAD] {
            for path in reads {
                assert_eq!(
                    data_endpoint_sources(&method, path),
                    Some(ACCOUNT_LIMITS_SOURCES),
                    "{method} {path}"
                );
            }
        }
        for method in [Method::POST, Method::DELETE, Method::PUT, Method::PATCH] {
            for path in reads.iter().copied().chain([
                "/api/v1/credentials/claude%3Awork-a/verify",
                "/api/v1/credentials/claude%3Awork-a/2fa/phone",
            ]) {
                assert_eq!(
                    data_endpoint_sources(&method, path),
                    None,
                    "{method} {path}"
                );
            }
        }
        for path in [
            "/api/v1/credentialsx",
            "/api/v1/credential",
            "/credentials",
            "/api/v2/credentials",
        ] {
            assert_eq!(data_endpoint_sources(&Method::GET, path), None, "{path}");
        }
    }

    /// Fleet-Session-Archive FSA5: the session search and a session's
    /// excerpt are data endpoints of the `session-history` source for their
    /// reads, matched exactly, so no other `/api/v1/sessions/…` route is.
    #[test]
    #[serial_test::parallel(env)]
    fn the_session_search_reads_are_data_endpoints_of_the_session_history_source() {
        let reads = [
            "/api/v1/search/sessions",
            "/api/v1/sessions/6c1e0000-0000-4000-8000-000000000001/excerpt",
            "/api/v1/sessions/coding-fixture/excerpt",
        ];
        for method in [Method::GET, Method::HEAD] {
            for path in reads {
                assert_eq!(
                    data_endpoint_sources(&method, path),
                    Some(SESSION_HISTORY_SOURCES),
                    "{method} {path}"
                );
                assert!(requires_every_source(path), "{path}");
            }
        }
        assert_eq!(SESSION_HISTORY_SOURCES, [SESSION_HISTORY_SOURCE]);
        for method in [Method::POST, Method::DELETE, Method::PUT, Method::PATCH] {
            for path in reads {
                assert_eq!(
                    data_endpoint_sources(&method, path),
                    None,
                    "{method} {path}"
                );
            }
        }
        for path in [
            "/api/v1/sessions",
            "/api/v1/sessions/",
            "/api/v1/sessions//excerpt",
            "/api/v1/sessions/s1",
            "/api/v1/sessions/s1/events",
            "/api/v1/sessions/s1/conversation",
            "/api/v1/sessions/s1/recording",
            "/api/v1/sessions/s1/info",
            "/api/v1/sessions/s1/excerpt/",
            "/api/v1/sessions/s1/excerpt/x",
            "/api/v1/sessions/s1/excerpts",
            "/api/v1/sessions/s1/x/excerpt",
            "/api/v1/sessions/import",
            "/api/v1/sessions/excerpt",
            "/api/v1/search/sessionsx",
            "/api/v1/search/sessions/",
            "/api/v1/search",
            "/api/v2/search/sessions",
            "/search/sessions",
            "/api/v2/sessions/s1/excerpt",
        ] {
            assert_eq!(data_endpoint_sources(&Method::GET, path), None, "{path}");
        }
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_login_code_is_single_use_and_is_not_a_session() {
        let auth = UiAuth::new();
        let code = auth.mint(UiCredentialKind::LoginCode).expect("mint");
        assert!(
            !auth.authenticate(&code),
            "a login code is not a UI session"
        );
        let (session, info) =
            auth.exchange_login_code(&code).await.expect("exchange").expect("redeemed");
        assert_eq!(
            info.method,
            crate::webui_session::WebSessionMethod::LoginLink
        );
        assert!(!info.keep_signed_in, "a link session is browser-length");
        assert!(auth.authenticate(&session));
        assert_ne!(session, code);
        assert_eq!(
            auth.exchange_login_code(&code).await.expect("exchange"),
            None,
            "a login code is single use"
        );
        assert_eq!(
            auth.exchange_login_code(&session).await.expect("exchange"),
            None,
            "a session secret is not a login code"
        );
        assert!(
            auth.authenticate(&session),
            "refusing it as a code keeps the session"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_gui_token_authenticates_and_an_unknown_secret_does_not() {
        let auth = UiAuth::new();
        let token = auth.mint(UiCredentialKind::GuiToken).expect("mint");
        assert!(auth.authenticate(&token));
        assert!(!auth.authenticate("not-a-token"));
        assert!(!auth.authenticate(""));
        let other = UiAuth::new();
        assert!(
            !other.authenticate(&token),
            "a restarted daemon signs every UI out"
        );
    }

    /// A revoked token authenticates nothing, leaves the other secrets alone
    /// and stops counting against the cap: a client that mints and revokes
    /// far more than `MAX_OUTSTANDING_UI_SECRETS` times is never refused.
    #[test]
    #[serial_test::parallel(env)]
    fn a_revoked_token_is_refused_and_frees_its_place_under_the_cap() {
        let auth = UiAuth::new();
        let kept = auth.mint(UiCredentialKind::GuiToken).expect("mint");
        let revoked = auth.mint(UiCredentialKind::GuiToken).expect("mint");
        assert_eq!(auth.outstanding().expect("count"), 2);
        assert_eq!(auth.revoke(&UiSecretId::of(&revoked)).expect("revoke"), 1);
        assert!(!auth.authenticate(&revoked));
        assert!(auth.authenticate(&kept), "only the named secret is revoked");
        assert_eq!(
            auth.revoke(&UiSecretId::of("never-minted")).expect("revoke"),
            1,
            "an unknown secret changes nothing"
        );

        for _ in 0..MAX_OUTSTANDING_UI_SECRETS + 8 {
            let token = auth.mint(UiCredentialKind::GuiToken).expect("never over the cap");
            assert_eq!(auth.revoke(&UiSecretId::of(&token)).expect("revoke"), 1);
        }
        assert!(auth.authenticate(&kept));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn expired_secrets_are_refused() {
        let auth = UiAuth::new();
        let token = auth.insert(SecretKind::UiSession, Duration::ZERO).expect("insert");
        assert!(!auth.authenticate(&token));
        let code = auth.insert(SecretKind::LoginCode, Duration::ZERO).expect("insert");
        assert_eq!(
            auth.exchange_login_code(&code).await.expect("exchange"),
            None
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_capability_tokens_and_sdk_tokens_are_not_interchangeable() {
        let issuer = crate::sdk_auth::SdkTokenIssuer::with_secret(b"k".repeat(32));
        let sources = vec![LLM_CHAT_HISTORY_SOURCE.to_string()];
        let session = issuer.mint_session_capability_token("ses-1", &sources).expect("mint");
        let claims = issuer.validate_session_capability(&session).expect("valid");
        assert_eq!(claims.sid, "ses-1");
        assert_eq!(claims.sources, sources);
        assert!(issuer.validate(&session).is_err(), "not an SDK token");

        let sdk = issuer.mint_manager_token("task-1").expect("mint");
        assert!(
            issuer.validate_session_capability(&sdk).is_err(),
            "an SDK token is not a session token"
        );

        let other = crate::sdk_auth::SdkTokenIssuer::with_secret(b"o".repeat(32));
        assert!(
            other.validate_session_capability(&session).is_err(),
            "another key's token"
        );
    }

    /// SDS7: the token lists the launch's `data-sources` grant, restricted to
    /// the sources the configuration offers to agents; an unset grant and the
    /// default policy grant nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn the_launch_environment_lists_only_granted_and_offered_sources() {
        use ah_config_types::data_sources::{DataAccessPolicy, SourceAgentPolicy};
        let issuer = std::sync::Arc::new(crate::sdk_auth::SdkTokenIssuer::with_secret(
            b"k".repeat(32),
        ));
        let token_sources = |capabilities: &SessionCapabilities, granted: &[String]| {
            let env = capabilities.environment("ses-7", granted).expect("env");
            let token = env
                .iter()
                .find(|(key, _)| key == SESSION_TOKEN_ENV)
                .map(|(_, value)| value.clone())
                .expect("token");
            let claims = issuer.validate_session_capability(&token).expect("valid");
            assert_eq!(claims.sid, "ses-7");
            claims.sources
        };
        let grant: Vec<String> = vec![
            "llm-chat-history".into(),
            "email".into(),
            "llm-chat-history".into(),
            "session-history".into(),
        ];
        let default_policy =
            SessionCapabilities::new(issuer.clone(), Some("127.0.0.1:4242".parse().unwrap()));
        assert!(
            token_sources(&default_policy, &grant).is_empty(),
            "the default policy offers nothing"
        );
        let offered = default_policy.with_data_access_policy(
            DataAccessPolicy::default()
                .with_agent_policy("llm-chat-history", SourceAgentPolicy::granted())
                .with_agent_policy("session-history", SourceAgentPolicy::granted()),
        );
        assert_eq!(
            token_sources(&offered, &grant),
            vec![
                "llm-chat-history".to_string(),
                "session-history".to_string()
            ],
            "email is not offered; duplicates collapse"
        );
        assert!(
            token_sources(&offered, &[]).is_empty(),
            "unset grants nothing"
        );
        let env = offered.environment("ses-7", &grant).expect("env");
        assert!(
            env.contains(&(
                DATA_SOURCE_GRANT_ENV.to_string(),
                r#"["llm-chat-history","session-history"]"#.to_string()
            )),
            "the launcher learns the same offered grant: {env:?}"
        );
        let env = offered.environment("ses-7", &[]).expect("env");
        assert!(env.contains(&(
            SESSION_URL_ENV.to_string(),
            "http://127.0.0.1:4242/api/v1".to_string()
        )));
        let without_listener = SessionCapabilities::new(issuer.clone(), None);
        let env = without_listener.environment("ses-7", &[]).expect("env");
        assert!(env.iter().all(|(key, _)| key != SESSION_URL_ENV));
    }

    /// SDS5: a listener attached in place of the server's own is the one
    /// sessions are told from then on; one whose address cannot be read
    /// leaves sessions told none (they fail closed), never the replaced
    /// listener's address, which is no longer served.
    #[test]
    #[serial_test::parallel(env)]
    fn an_attached_session_listener_replaces_the_servers_own_or_none_is_told() {
        let issuer = std::sync::Arc::new(crate::sdk_auth::SdkTokenIssuer::new_ephemeral());
        let url_of = |capabilities: &SessionCapabilities| {
            capabilities
                .environment("ses-7", &[])
                .expect("env")
                .into_iter()
                .find(|(key, _)| key == SESSION_URL_ENV)
                .map(|(_, value)| value)
        };

        let slot = SessionListenerSlot::bind_own().expect("bind the server's own listener");
        let own = slot.addr().expect("the server's own listener has an address");
        assert!(
            own.ip().is_loopback(),
            "the server's own listener is loopback: {own}"
        );
        assert_ne!(own.port(), 0, "the OS assigned the port");
        let capabilities = SessionCapabilities::for_listener(issuer, slot.clone());
        assert_eq!(url_of(&capabilities), Some(session_listener_url(own)));

        let attached: std::net::SocketAddr = "127.0.0.1:4243".parse().expect("addr");
        slot.serve_attached(Ok(attached)).expect("an attached address");
        assert_eq!(url_of(&capabilities), Some(session_listener_url(attached)));
        assert!(slot.take_own().is_none(), "the replaced listener is closed");

        let unreadable = std::io::Error::other("no address");
        assert!(slot.serve_attached(Err(unreadable)).is_err());
        assert_eq!(slot.addr(), None);
        assert_eq!(
            url_of(&capabilities),
            None,
            "an unreadable attached listener leaves sessions told no address"
        );
    }

    fn origin_headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(*name, HeaderValue::from_str(value).expect("header value"));
        }
        headers
    }

    /// Self-Hosted-Fleet § 3.9, "Plain-HTTP fallback": the hub's own origin is
    /// its `Host` with the scheme it was reached over.
    #[test]
    #[serial_test::parallel(env)]
    fn the_hubs_own_origin_is_its_host_with_the_scheme_it_was_reached_over() {
        let peer: std::net::IpAddr = "10.100.0.1".parse().expect("ip");
        let plain = |origin: &str, host: &str| {
            origin_is_the_hubs_own(
                &origin_headers(&[("origin", origin), ("host", host)]),
                Some(peer),
                &[],
            )
        };
        assert!(plain("http://hub.home.arpa:39030", "hub.home.arpa:39030"));
        assert!(plain("HTTP://Hub.Home.Arpa:39030", "hub.home.arpa:39030"));
        assert!(plain("http://hub.home.arpa", "hub.home.arpa"));
        assert!(!plain("http://hub.home.arpa:39031", "hub.home.arpa:39030"));
        assert!(!plain("https://hub.home.arpa:39030", "hub.home.arpa:39030"));
        assert!(!plain("http://evil.example", "hub.home.arpa:39030"));
        assert!(!plain("null", "hub.home.arpa:39030"));
        assert!(!plain("http://hub.home.arpa:39030/", "hub.home.arpa:39030"));
        assert!(!plain("http://a@hub", "a@hub"));
        assert!(!plain("http://hub/x", "hub/x"));
        assert!(!origin_is_the_hubs_own(
            &origin_headers(&[("host", "hub.home.arpa:39030")]),
            Some(peer),
            &[]
        ));
        assert!(!origin_is_the_hubs_own(
            &origin_headers(&[("origin", "http://hub.home.arpa:39030")]),
            Some(peer),
            &[]
        ));

        // Behind a trusted TLS proxy the scheme is `https`; an untrusted peer's
        // `X-Forwarded-Proto` is not believed.
        let proxied = origin_headers(&[
            ("origin", "https://hub.home.arpa"),
            ("host", "hub.home.arpa"),
            ("x-forwarded-proto", "https"),
        ]);
        assert!(origin_is_the_hubs_own(&proxied, Some(peer), &[peer]));
        assert!(!origin_is_the_hubs_own(&proxied, Some(peer), &[]));
    }
}
