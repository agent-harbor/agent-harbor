// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The organization roles that only read (`specs/Organizations-and-Teams.md`
//! § Roles that only read).
//!
//! A caller whose role in the acting organization is one of
//! [`READ_ONLY_ROLES`] may send `GET` and `HEAD` requests, and of the others
//! only those on two short lists: what is the person's own ([`OWN_CHANGES`])
//! and, for `billing_admin`, the billing ([`BILLING_CHANGES`]).
//! [`refusal`] is the one decision; every way into the server asks it before a
//! handler runs:
//!
//! - the REST routes, the notification routes and the noVNC proxy in
//!   [`crate::middleware::tenant::tenant_middleware`], where the role of the
//!   request is resolved;
//! - the platform routes (organizations, teams, billing, the vault relay),
//!   which are served outside that middleware, in
//!   [`refuse_read_only_role_on_platform_router`];
//! - the ACP gateway, a WebSocket of its own listener, in `acp::transport`,
//!   when it connects and before every method.
//!
//! The decision is made from the request alone and denies by default: a route
//! added later is refused for these roles unless it is a plain read. What a
//! method does not show is listed: a WebSocket carries input after a `GET`
//! ([`WEBSOCKET_ROUTES`]; an upgrade is refused on every other path as well),
//! and some `GET` routes change something ([`CHANGING_GET_ROUTES`]). A new
//! route of either kind belongs on its list.

use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use ah_platform_api::auth_handlers::AuthError;

use crate::error::{ServerError, ServerResult};

/// The organization roles that only read.
pub const READ_ONLY_ROLES: [&str; 2] = ["viewer", "billing_admin"];

/// The part of the refusal that is the same for each role and request.
pub const READ_ONLY_ROLE_REFUSAL: &str = "does not allow this request, so it was not carried out. \
     An owner of the organization can do it for you or give you another role.";

/// The one of [`READ_ONLY_ROLES`] that changes the billing.
const BILLING_ADMIN: &str = "billing_admin";

/// What `billing_admin` changes: the subscription, the payment methods and the
/// extras of the organization. The platform asks for its permission to manage
/// billing on each of them as well. The paths have the form of
/// [`WEBSOCKET_ROUTES`].
pub const BILLING_CHANGES: [(Method, &str); 8] = [
    (Method::PATCH, "/api/v1/orgs/:org_id/subscription"),
    (Method::DELETE, "/api/v1/orgs/:org_id/subscription"),
    (Method::POST, "/api/v1/orgs/:org_id/subscription/checkout"),
    (Method::POST, "/api/v1/orgs/:org_id/subscription/portal"),
    (Method::POST, "/api/v1/orgs/:org_id/payment-methods"),
    (
        Method::DELETE,
        "/api/v1/orgs/:org_id/payment-methods/:pm_id",
    ),
    (
        Method::PUT,
        "/api/v1/orgs/:org_id/payment-methods/:pm_id/default",
    ),
    (Method::POST, "/api/v1/orgs/:org_id/extras/:sku/checkout"),
];

/// What each role that only reads changes: the person's own preferences, the
/// read mark of a notification addressed to them, and their own push
/// subscriptions. A route belongs here only when its handler acts for the
/// authenticated caller alone; the handler of `acknowledge` does so for these
/// roles by [`ah_notification_routing::OwnNotificationsOnly`].
pub const OWN_CHANGES: [(Method, &str); 5] = [
    (Method::PUT, "/api/v1/user/preferences"),
    (Method::PUT, "/api/v1/notification-preferences"),
    (Method::POST, "/api/v1/notifications/:id/acknowledge"),
    (Method::POST, "/api/v1/push/subscriptions"),
    (Method::DELETE, "/api/v1/push/subscriptions/:id"),
];

/// The path of the ACP gateway's WebSocket.
pub const ACP_CONNECT_PATH: &str = "/acp/v1/connect";

/// The routes that open a WebSocket: what the client sends on it is not a
/// request of its own, so the whole connection is refused. A pattern is a full
/// path; `:name` stands for one segment and a final `*name` for the rest.
pub const WEBSOCKET_ROUTES: [&str; 6] = [
    "/api/v1/sessions/:id/terminal",
    "/api/v1/sessions/:id/subprocesses/:command_id/terminal",
    "/api/v1/voice/calls/:call_id/media",
    "/api/v1/notifications/:id/remote-view/ws",
    "/novnc/*path",
    ACP_CONNECT_PATH,
];

/// A `GET` route that changes something.
#[derive(Clone, Copy, Debug)]
pub struct ChangingGet {
    /// The full path (see [`WEBSOCKET_ROUTES`] for its form).
    pub pattern: &'static str,
    /// The query parameter whose presence makes the request a change; `None`
    /// when each request of the route is one.
    pub query: Option<&'static str>,
    /// What it changes.
    pub changes: &'static str,
}

const fn changing(
    pattern: &'static str,
    query: Option<&'static str>,
    changes: &'static str,
) -> ChangingGet {
    ChangingGet {
        pattern,
        query,
        changes,
    }
}

/// The `GET` routes that change something a caller asked to change: a stored
/// record, another person's or a session's state, or what an outside service
/// holds. A read that only keeps the server's own books (an audit line, a
/// cache, a counter, an entry whose time had run out) is not one.
pub const CHANGING_GET_ROUTES: [ChangingGet; 18] = [
    changing(
        "/api/v1/chat/:network/install",
        None,
        "starts the installation of a chat integration",
    ),
    changing(
        "/api/v1/chat/:network/oauth-callback",
        None,
        "stores a chat integration's credentials for the organization",
    ),
    changing(
        "/api/v1/chat/:network/install-callback",
        None,
        "stores a chat integration's installation for the organization",
    ),
    changing(
        "/api/v1/chat/:network/user-oauth-callback",
        None,
        "links an account of a chat network and stores its credentials",
    ),
    changing(
        "/api/v1/notifications/:id/remote-view",
        None,
        "issues the ticket that drives the browser shown in the view",
    ),
    changing(
        "/novnc/*path",
        None,
        "forwards the request to a desktop's remote-control server",
    ),
    changing(
        "/api/v1/daemon-channel",
        None,
        "registers the caller as the channel that carries requests to a daemon",
    ),
    changing(
        "/api/v1/sessions/:id/delivery-operations/:operation_id",
        Some("retrieved_by"),
        "marks a message as retrieved by its session",
    ),
    changing(
        "/api/v1/areqs",
        Some("refresh"),
        "recomputes the requirements ledger",
    ),
    changing(
        "/api/v1/voice/rings/events",
        Some("surface"),
        "registers a surface as one that calls ring on",
    ),
    changing(
        "/api/v1/plugin/tui-frames",
        Some("viewer"),
        "closes the widgets that viewer opened when the stream ends",
    ),
    changing(
        "/api/v1/tasks/:id/graph",
        None,
        "advances the task graph, which starts sessions",
    ),
    changing(
        "/api/v1/tasks/:id/operations",
        None,
        "advances the operations of the task",
    ),
    changing(
        "/api/v1/tasks/:id/operations/:operation_id",
        None,
        "advances the operation",
    ),
    changing(
        "/api/v1/tasks/:id/operations/:operation_id/:part",
        None,
        "advances the operation while it waits or lists its events",
    ),
    changing(
        "/api/v1/tasks/:id/workflow-runs",
        None,
        "advances the workflow runs of the task",
    ),
    changing(
        "/api/v1/tasks/:id/workflow-runs/:run_id",
        None,
        "advances the workflow run",
    ),
    changing(
        "/api/v1/tasks/:id/workflow-runs/:run_id/wait",
        None,
        "advances the workflow run while it waits",
    ),
];

/// Whether `path` has the form of `pattern`. A refusal rests on it, so where a
/// router might read a path in two ways this one matches: a `:name` takes any
/// segment, also an empty one, and a final `*name` takes any rest.
fn path_has_form(pattern: &str, path: &str) -> bool {
    let mut segments = path.split('/');
    for wanted in pattern.split('/') {
        if wanted.starts_with('*') {
            return true;
        }
        match segments.next() {
            Some(segment) if wanted.starts_with(':') || segment == wanted => {}
            _ => return false,
        }
    }
    segments.next().is_none()
}

/// Whether the request asks to be upgraded to a WebSocket (RFC 6455 § 4.1).
/// Over HTTP/2 that is a `CONNECT` (RFC 8441), which is no read by its method.
fn asks_for_a_websocket(headers: &HeaderMap) -> bool {
    headers.contains_key(header::SEC_WEBSOCKET_KEY)
        || headers.get_all(header::UPGRADE).iter().any(|value| {
            String::from_utf8_lossy(value.as_bytes())
                .to_ascii_lowercase()
                .contains("websocket")
        })
}

/// Whether the query names `key`, read decoded, as the routes read it.
fn query_names(uri: &Uri, key: &str) -> bool {
    url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes()).any(|(name, _)| name == key)
}

/// Whether the request is more than a read.
pub fn is_more_than_a_read(method: &Method, uri: &Uri, headers: &HeaderMap) -> bool {
    if !matches!(*method, Method::GET | Method::HEAD) {
        return true;
    }
    let path = uri.path();
    if asks_for_a_websocket(headers)
        || WEBSOCKET_ROUTES.iter().any(|pattern| path_has_form(pattern, path))
    {
        return true;
    }
    // `HEAD` runs the `GET` handler and drops its body.
    CHANGING_GET_ROUTES.iter().any(|route| {
        path_has_form(route.pattern, path) && route.query.is_none_or(|key| query_names(uri, key))
    })
}

/// Whether `role` is one of [`READ_ONLY_ROLES`].
pub fn only_reads(role: Option<&str>) -> bool {
    role.is_some_and(|role| READ_ONLY_ROLES.contains(&role))
}

/// Whether the request is a change that `role`, one of [`READ_ONLY_ROLES`],
/// may make. A permission rests on it, so a path with an empty segment, which
/// a router might read in two ways, is no listed one.
fn is_open_change(role: &str, method: &Method, path: &str) -> bool {
    let is_on = |list: &[(Method, &str)]| {
        list.iter()
            .any(|(listed, pattern)| listed == method && path_has_form(pattern, path))
    };
    !path.contains("//")
        && !path.ends_with('/')
        && (is_on(&OWN_CHANGES) || (role == BILLING_ADMIN && is_on(&BILLING_CHANGES)))
}

/// The sentence a caller with `role` is refused with, for a request that is
/// more than a read and no change open to the role; `None` when the request
/// may go on.
pub fn refusal(
    role: Option<&str>,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<String> {
    let role = role.filter(|role| READ_ONLY_ROLES.contains(role))?;
    let goes_on = !is_more_than_a_read(method, uri, headers)
        || (!asks_for_a_websocket(headers) && is_open_change(role, method, uri.path()));
    (!goes_on).then(|| {
        format!(
            "Your role in this organization ({}) {READ_ONLY_ROLE_REFUSAL}",
            role.replace('_', " ")
        )
    })
}

/// [`refusal`] for the ACP gateway, whose every connection is a WebSocket.
pub fn acp_refusal(role: Option<&str>) -> Option<String> {
    refusal(
        role,
        &Method::GET,
        &Uri::from_static(ACP_CONNECT_PATH),
        &HeaderMap::new(),
    )
}

/// What [`refuse_read_only_role_on_platform_router`] resolves a caller with:
/// the platform's own request pool and token configuration.
#[derive(Clone)]
pub struct PlatformRoleGate {
    /// The pool the platform router serves from.
    pub pool: sqlx::AnyPool,
    /// The configuration the platform router validates its tokens with.
    pub jwt_config: ah_auth::JwtConfig,
}

/// Middleware of the platform router, which is served outside the tenant
/// middleware: the caller's role in the organization the request acts in is
/// looked up as the platform's handlers look it up, and [`refusal`] decides.
///
/// A request that acts in no organization (signing in, the caller's own
/// account, creating an organization, accepting an invitation) has no role and
/// goes on, and so does one whose caller the platform does not know or who is
/// no member: the platform answers those itself. When the role cannot be
/// looked up the request is refused.
pub async fn refuse_read_only_role_on_platform_router(
    State(gate): State<PlatformRoleGate>,
    request: Request,
    next: Next,
) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let headers = request.headers().clone();
    if !is_more_than_a_read(&method, &uri, &headers) {
        return next.run(request).await;
    }
    let roles = match gate.read_only_roles_in_acting_organization(uri.path(), &headers).await {
        Ok(roles) => roles,
        Err(error) => return error.into_response(),
    };
    let refused = roles.iter().find_map(|role| {
        refusal(Some(role.as_str()), &method, &uri, &headers).map(|sentence| (role, sentence))
    });
    if let Some((role, sentence)) = refused {
        tracing::warn!(
            target: "ah_audit",
            event = "read_only_role_refused",
            role = %role,
            method = %method,
            path = %uri.path(),
            "refused a platform request of a role that only reads"
        );
        return ServerError::Forbidden(sentence).into_response();
    }
    next.run(request).await
}

impl PlatformRoleGate {
    /// The roles that only read among those the request's callers hold in the
    /// organization it acts in.
    async fn read_only_roles_in_acting_organization(
        &self,
        path: &str,
        headers: &HeaderMap,
    ) -> ServerResult<Vec<String>> {
        let mut roles = Vec::new();
        let Some(org) = self.acting_organization(path, headers)? else {
            return Ok(roles);
        };
        for user in self.callers(headers).await? {
            match ah_platform_api::middleware::get_member_role(&self.pool, &user, &org).await {
                Ok(role) if only_reads(Some(role.as_str())) => roles.push(role),
                Ok(_) | Err(AuthError::Forbidden(_) | AuthError::Unauthorized(_)) => {}
                Err(error) => return Err(role_unknown(&error)),
            }
        }
        Ok(roles)
    }

    /// The organization the request acts in: the one an `/api/v1/orgs/{org}`
    /// path names, or, on the vault relay, whose paths name none, the one the
    /// token names.
    fn acting_organization(&self, path: &str, headers: &HeaderMap) -> ServerResult<Option<String>> {
        if let Some(rest) = path.strip_prefix("/api/v1/orgs/") {
            let org = rest.split('/').next().unwrap_or("");
            // The platform decodes the segment; an identifier needs no escape.
            if org.contains('%') {
                return Err(ServerError::BadRequest(
                    "the organization in the path must be written without escapes".to_string(),
                ));
            }
            // PostgreSQL takes a UUID in several spellings and prints one.
            return Ok(Some(
                uuid::Uuid::parse_str(org).map_or_else(|_| org.to_string(), |id| id.to_string()),
            ));
        }
        if path.starts_with("/api/v1/vault/") {
            return Ok(headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .and_then(|token| ah_auth::validate_access_token(&self.jwt_config, token).ok())
                .and_then(|claims| claims.tenant_id.or(claims.org_id)));
        }
        Ok(None)
    }

    /// The users the request shows a credential of. Some of the platform's
    /// handlers read the session cookie first and some only the token, so both
    /// are judged when a request carries both.
    async fn callers(&self, headers: &HeaderMap) -> ServerResult<Vec<String>> {
        let mut users = Vec::new();
        match ah_platform_api::middleware::resolve_cookie_session(&self.pool, headers).await {
            Ok(session) => users.extend(session.map(|session| session.user.user_id)),
            Err(AuthError::Unauthorized(_)) => {}
            Err(error) => return Err(role_unknown(&error)),
        }
        if let Ok(user) = ah_platform_api::middleware::extract_auth_user(headers, &self.jwt_config)
        {
            if !users.contains(&user) {
                users.push(user);
            }
        }
        Ok(users)
    }
}

fn role_unknown(error: &AuthError) -> ServerError {
    ServerError::Internal(format!(
        "the caller's organization role could not be looked up: {error}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_refused(method: Method, uri: &str) -> bool {
        refusal(
            Some("viewer"),
            &method,
            &uri.parse::<Uri>().expect("a request target"),
            &HeaderMap::new(),
        )
        .is_some()
    }

    /// The two roles, spelled as the organization stores them, and
    /// no other; every method but `GET` and `HEAD`, on a path no route has.
    #[test]
    fn only_get_and_head_are_reads_and_only_for_the_two_roles() {
        let uri = Uri::from_static("/api/v1/a-route-of-tomorrow");
        let none = HeaderMap::new();
        for role in ["viewer", "billing_admin"] {
            for method in [
                Method::POST,
                Method::PUT,
                Method::PATCH,
                Method::DELETE,
                Method::OPTIONS,
                Method::CONNECT,
                Method::TRACE,
                Method::from_bytes(b"PURGE").expect("a method"),
            ] {
                assert!(
                    refusal(Some(role), &method, &uri, &none).is_some(),
                    "{role} may not send {method}"
                );
            }
            for method in [Method::GET, Method::HEAD] {
                assert_eq!(
                    refusal(Some(role), &method, &uri, &none),
                    None,
                    "{role} {method}"
                );
            }
        }
        for role in [
            None,
            Some("owner"),
            Some("operator"),
            Some("member"),
            Some(""),
        ] {
            assert_eq!(refusal(role, &Method::POST, &uri, &none), None, "{role:?}");
        }
    }

    /// A listed path is matched however its open segments are filled, and a
    /// longer or shorter path is another route.
    #[test]
    fn a_listed_path_is_matched_whatever_its_open_segments_hold() {
        for path in [
            "/novnc/a",
            "/novnc/a/../b",
            "/novnc/",
            "/novnc//websockify",
            "/api/v1/sessions/%2e%2e/terminal",
            "/api/v1/sessions//terminal",
        ] {
            assert!(
                is_refused(Method::GET, path),
                "a listed path was read: {path}"
            );
            assert!(
                is_refused(Method::HEAD, path),
                "a listed path was read: {path}"
            );
        }
        for path in [
            "/api/v1/sessions/terminal",
            "/api/v1/sessions/s/terminal/more",
            "/api/v1/sessions/s",
        ] {
            assert!(!is_refused(Method::GET, path), "{path}");
        }
        assert!(is_refused(Method::GET, "/api/v1/areqs?a=1&ref%72esh=1"));
        assert!(!is_refused(Method::GET, "/api/v1/areqs?a=refresh"));
    }

    /// A listed change is open with its own method and its whole path only, and
    /// never as a WebSocket.
    #[test]
    fn a_change_is_open_by_its_exact_method_and_path() {
        let none = HeaderMap::new();
        let refused = |method: Method, path: &str, headers: &HeaderMap| {
            let uri = path.parse::<Uri>().expect("a request target");
            refusal(Some(BILLING_ADMIN), &method, &uri, headers).is_some()
        };
        for (method, pattern) in BILLING_CHANGES.into_iter().chain(OWN_CHANGES) {
            let path = pattern
                .split('/')
                .map(|segment| {
                    if segment.starts_with(':') {
                        "x"
                    } else {
                        segment
                    }
                })
                .collect::<Vec<_>>()
                .join("/");
            assert!(!refused(method.clone(), &path, &none), "{method} {path}");
            for other in [
                format!("{path}/"),
                format!("{path}/x"),
                path.replace("/x", "/"),
                path.replace("/api/v1", "/api//v1"),
            ] {
                assert!(
                    other == path || refused(method.clone(), &other, &none),
                    "{method} {other} is no listed change"
                );
            }
            let mut upgrade = HeaderMap::new();
            upgrade.insert(header::UPGRADE, "websocket".parse().expect("a value"));
            assert!(refused(method, &path, &upgrade), "a WebSocket on {path}");
        }
        for (method, path) in [
            (Method::POST, "/api/v1/user/preferences"),
            (Method::PUT, "/api/v1/orgs/o/subscription"),
            (Method::DELETE, "/api/v1/orgs/o/payment-methods"),
            (Method::POST, "/api/v1/notifications/n/respond"),
            (Method::POST, "/api/v1/push/subscriptions/s/test"),
        ] {
            assert!(refused(method.clone(), path, &none), "{method} {path}");
        }
    }

    /// The two lists of `GET` routes name routes the server has, so a route that
    /// is renamed takes its entry with it; and every `GET` the Origin check counts as a change
    /// is one here.
    #[test]
    fn the_lists_name_routes_of_the_server() {
        let sources = [
            include_str!("server.rs"),
            include_str!("handlers/novnc_proxy.rs"),
            include_str!("acp/transport.rs"),
            include_str!("plugin_frames.rs"),
        ];
        let is_route =
            |path: &str| sources.iter().any(|text| text.contains(&format!("\"{path}\"")));
        let changing = CHANGING_GET_ROUTES.iter().map(|route| route.pattern);
        for pattern in changing.chain(WEBSOCKET_ROUTES) {
            let path = pattern.strip_prefix("/api/v1").unwrap_or(pattern);
            let filled: Vec<String> = if path.contains(":network") {
                ["slack", "github", "gitlab", "linear"]
                    .iter()
                    .map(|network| path.replace(":network", network))
                    .collect()
            } else if path.ends_with(":part") {
                vec![
                    path.replace(":part", "wait"),
                    path.replace(":part", "events"),
                ]
            } else {
                vec![path.to_string()]
            };
            assert!(
                filled.iter().any(|path| is_route(path)),
                "no route of the server has the listed path {pattern}"
            );
        }
        for (path, query) in crate::host_guard::SIDE_EFFECTING_GETS {
            let target = format!(
                "{}{}",
                path.replace('*', "x"),
                query.map(|key| format!("?{key}=1")).unwrap_or_default()
            );
            assert!(is_refused(Method::GET, &target), "{target}");
        }
    }
}
