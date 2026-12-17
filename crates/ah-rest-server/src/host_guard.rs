// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The server's Host and Origin checks (specs/REST-Service/API.md §"Security
//! and Tenancy", **Host** and **Origin**), built from its configuration and
//! applied by the shared [`ah_http_guard::GuardLayer`] to every listener:
//! the REST listener and its TLS listener, the daemon's token-only session
//! listener (all serve [`crate::server::Server`]'s application) and the ACP
//! WebSocket gateway ([`crate::acp::gateway`]).
//!
//! **Host** (single-user servers, [`applies`]): a request naming a host the
//! server does not answer to is refused `421`. It answers IP literals,
//! exactly `localhost`, the host of the configured public base URL or
//! canonical origin, the hosted front door's origin-ingress hosts, the names
//! in [`TLS_SANS_ENV`] and [`ALLOWED_HOSTS_ENV`], and this machine's host
//! name on a request that came over the server's own TLS. A multi-tenant
//! deployment authenticates every request and its front door owns its host
//! policy, so a rebinding page, which carries none of its credentials,
//! gains nothing there.
//!
//! **Origin** (every deployment: a WebUI cookie is an ambient credential in
//! each): a browser request that changes state, upgrades to a WebSocket,
//! streams, or is a listed side-effecting GET is refused `403` when it comes
//! from another origin than the request host's own, the configured public
//! origins, the origins in [`ah_http_guard::ALLOWED_ORIGINS_ENV`] and the
//! WebUI development origins ([`DEVELOPMENT_ORIGINS`]); a server with
//! `enable_cors` (a development and test switch) also accepts any loopback
//! origin. Exempt: the routes that authenticate a cross-site browser caller
//! themselves ([`EXEMPT_PATHS`]).

use crate::config::ServerConfig;

pub use ah_http_guard::{ALLOWED_HOSTS_ENV, GuardLayer, HostAllowList, OriginPolicy, Refusal};

/// The names and addresses a hub's certificate covers (comma-separated), as
/// the hub's first start reads them; a server answers the names among them.
pub const TLS_SANS_ENV: &str = "AH_TLS_SANS";

/// The WebUI development server's origins (`just webui-dev`), which proxy
/// to the daemon passing the browser's `Origin` through; also the default
/// CORS origins (`Server::build_app`).
pub const DEVELOPMENT_ORIGINS: [&str; 2] = ["http://localhost:3000", "http://127.0.0.1:3000"];

/// Routes that authenticate a cross-site browser caller themselves, so the
/// Origin check does not apply: the handoff remote view's WebSocket (its
/// sandboxed page sends `Origin: null` with a ticket; it applies its own
/// Origin and credential checks, `crate::handoff_view_proxy`) and the SAML
/// assertion consumer (the identity provider's page POSTs the signed
/// assertion cross-site).
pub const EXEMPT_PATHS: [&str; 2] = [
    "/api/v1/notifications/*/remote-view/ws",
    "/api/v1/auth/sso/*/saml/acs",
];

/// GETs that change state, checked as state-changing requests: a delivery
/// operation marked retrieved, the AREQ ledger recomputed, a chat
/// integration's install flow started.
pub const SIDE_EFFECTING_GETS: [(&str, Option<&str>); 3] = [
    (
        "/api/v1/sessions/*/delivery-operations/*",
        Some("retrieved_by"),
    ),
    ("/api/v1/areqs", Some("refresh")),
    ("/api/v1/chat/*/install", None),
];

/// Whether the Host check applies: a single-user server (module docs).
pub fn applies(config: &ServerConfig) -> bool {
    !matches!(config.deployment_mode, crate::DeploymentMode::MultiTenant)
}

/// The hosts of `config`'s public base URL and canonical origin.
fn configured_hosts(config: &ServerConfig) -> Vec<String> {
    [
        config.public_base_url.as_deref(),
        config.platform.canonical_origin.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(|base| url::Url::parse(base).ok())
    .filter_map(|url| url.host_str().map(str::to_string))
    .collect()
}

/// The hosts `config`'s server answers to (module docs).
pub fn host_allow_list(config: &ServerConfig) -> HostAllowList {
    let own = gethostname::gethostname().into_string().ok();
    HostAllowList::new()
        .with_names(configured_hosts(config))
        .with_names(&config.platform.front_door_origin_hosts)
        .with_names_from_env(TLS_SANS_ENV)
        .with_names_from_env(ALLOWED_HOSTS_ENV)
        .with_own_host_name_over_tls(
            own.as_deref(),
            axum::http::HeaderName::from_static(crate::tls_serve::TLS_MARKER_HEADER),
        )
}

/// The browser requests from other origins `config`'s server accepts
/// (module docs).
pub fn origin_policy(config: &ServerConfig) -> OriginPolicy {
    let configured = [
        config.public_base_url.as_deref(),
        config.platform.canonical_origin.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::to_string)
    .collect::<Vec<_>>();
    let mut policy = OriginPolicy::new()
        .with_origins(configured)
        .with_origins(DEVELOPMENT_ORIGINS)
        .with_origins_from_env(ah_http_guard::ALLOWED_ORIGINS_ENV)
        .accepting_loopback_origins(config.enable_cors);
    for path in EXEMPT_PATHS {
        policy = policy.exempting(path);
    }
    for (path, query_key) in SIDE_EFFECTING_GETS {
        policy = policy.with_side_effecting_get(path, query_key);
    }
    policy
}

/// The guard layer for `config`'s server: the Host check where it applies,
/// and the Origin check.
pub fn guard_layer(config: &ServerConfig) -> GuardLayer {
    GuardLayer::new(
        applies(config).then(|| host_allow_list(config)),
        Some(origin_policy(config)),
    )
}

/// `router` behind [`guard_layer`]: the outermost layer, so it runs before
/// every route and every other middleware.
pub fn guard<S>(router: axum::Router<S>, config: &ServerConfig) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    router.layer(guard_layer(config))
}
