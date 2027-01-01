// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Server configuration
//!
//! The REST server can be configured via:
//! 1. Command-line arguments (see main.rs)
//! 2. TOML configuration file (--config path/to/config.toml)
//! 3. Environment variables (planned)
//!
//! Configuration is loaded in that order, with later sources overriding earlier ones.

use ah_config_types::sharing::SharingConfig;
use ah_config_types::starting_point::StartingPointConfig;
use ah_core::EventStoragePolicy;
use ah_domain_types::AcpLaunchCommand;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    path::PathBuf,
};

// =============================================================================
// Deployment Mode Configuration (Multi-Tenant Support)
// =============================================================================

/// Deployment mode determines authentication and tenant resolution behavior.
///
/// See specs/Multi-Tenant-Access-Point.status.org and
/// specs/Proposed-Database-Schema.md for design rationale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[serde(try_from = "String")]
pub enum DeploymentMode {
    /// Single-user mode (default for SQLite).
    ///
    /// - No JWT authentication required for the default tenant
    /// - All requests are automatically scoped to tenant zero (the default tenant)
    /// - Suitable for local development and personal use
    /// - There is NO way to access other tenants without JWT authentication
    ///
    /// Safety guardrail: Unauthenticated access is strictly limited to the
    /// default tenant (00000000-0000-0000-0000-000000000000).
    #[default]
    SingleUser,

    /// Multi-tenant mode (default for PostgreSQL).
    ///
    /// - Full JWT authentication required for all tenant-scoped endpoints
    /// - Tenant ID is extracted from JWT claims
    /// - Requests without valid JWT are rejected with 401 Unauthorized
    /// - Requests with JWT missing org_id claim are rejected with 403 Forbidden
    MultiTenant,
}

impl TryFrom<String> for DeploymentMode {
    type Error = String;

    /// Read the `server.deployment_mode` setting. An unknown value is an
    /// error and never a default: the mode decides who is authenticated and
    /// how tenants are kept apart.
    fn try_from(setting: String) -> Result<Self, Self::Error> {
        match setting.as_str() {
            "single_user" | "single-user" => Ok(Self::SingleUser),
            "multi_tenant" | "multi-tenant" => Ok(Self::MultiTenant),
            _ => Err(format!(
                "unknown deployment mode `{setting}`: use `single_user` or `multi_tenant`"
            )),
        }
    }
}

impl DeploymentMode {
    /// Auto-detect deployment mode from database URL.
    ///
    /// - SQLite URLs default to SingleUser mode
    /// - PostgreSQL URLs default to MultiTenant mode
    ///
    /// This can be overridden with explicit configuration.
    pub fn from_database_url(url: &str) -> Self {
        if url.starts_with("sqlite:") {
            Self::SingleUser
        } else if url.starts_with("postgres:") || url.starts_with("postgresql:") {
            Self::MultiTenant
        } else {
            // Unknown database type, default to single-user for safety
            Self::SingleUser
        }
    }

    /// Returns true if this mode requires JWT authentication.
    pub fn requires_jwt(&self) -> bool {
        matches!(self, Self::MultiTenant)
    }
}

/// How a server's [`DeploymentMode`] was decided. [`DeploymentMode`] alone does
/// not tell a server configured for a single user from one that fell back to
/// that mode; [`ServerConfig::deployment_mode_is_certain`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeploymentModeSource {
    /// Nobody stated it: it follows from the database, or is the default.
    #[default]
    Inferred,
    /// `server.deployment_mode` states it, or the selection of single-owner
    /// PostgreSQL does.
    Stated,
}

/// Return `true` if `url` is a PostgreSQL connection URL. The real-hosted boot
/// branch is gated on this: forced RLS is a PostgreSQL-only mechanism, so the
/// server only serves the DB-backed `platform_router` over the request-role pool
/// when the configured `database_path` is PostgreSQL.
pub fn is_postgres(url: &str) -> bool {
    url.starts_with("postgres://")
        || url.starts_with("postgresql://")
        || url.starts_with("postgres:")
        || url.starts_with("postgresql:")
}

/// Return `true` if `database` names an SQLite database: an `sqlite:` URL, a
/// plain path, or `:memory:`.
fn is_sqlite(database: &str) -> bool {
    database.starts_with("sqlite:") || !database.contains("://")
}

/// Decode a 32-byte enterprise-SSO KEK from an operator-supplied string (hex or
/// standard base64), delegating to the SHARED decoder in
/// [`ah_platform_api::hosted_boot::decode_kek`] so the REST server and the
/// access-point accept byte-identical key encodings. Returns `None` for anything
/// that does not decode to exactly 32 bytes, so the caller fails closed.
pub fn decode_sso_kek(raw: &str) -> Option<Vec<u8>> {
    ah_platform_api::hosted_boot::decode_kek(raw)
}

/// Decode and validate the deployment key used to authenticate PostgreSQL
/// transaction-local organization context.
///
/// The accepted operator encodings intentionally match the existing SSO KEK
/// contract (hex or standard base64), but the returned value is the platform's
/// redacting signer rather than raw bytes. This keeps the secret out of derived
/// `Debug` output while making the exactly-32-byte boundary explicit.
pub fn decode_org_context_signer(raw: &str) -> Option<ah_platform_api::security::OrgContextSigner> {
    let bytes = ah_platform_api::hosted_boot::decode_kek(raw)?;
    ah_platform_api::security::OrgContextSigner::new(&bytes).ok()
}

/// Parse the comma-separated origin-ingress host list used by the hosted
/// front-door layer.
///
/// These are transport-only hostnames, such as a Cloudflare Tunnel origin.
/// They are deliberately distinct from the canonical browser/session origin.
pub fn parse_front_door_origin_hosts(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

// =============================================================================
// Platform Configuration (Commercial Features)
// =============================================================================

/// Platform feature configuration for commercial/hosted deployments.
///
/// When `enabled` is false (the default), the server operates in local/OSS mode
/// with no platform-specific features (auth, billing, teams, or executors).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlatformConfig {
    /// Enable platform features (auth, billing, and teams).
    /// Defaults to `false` for local/OSS deployments.
    pub enabled: bool,

    /// Enable local hosted identity fixture endpoints used by readiness tests.
    /// Defaults to `false` so platform-enabled deployments do not expose the
    /// in-memory signup/signin/SAML/passkey fixture surface unless explicitly
    /// requested. Anyone can sign up there, so a server with it serves on a
    /// loopback address only (`auth::bind_policy`).
    pub local_identity_fixtures_enabled: bool,

    /// URL of the billing service (e.g., Stripe integration proxy).
    /// Only used when `enabled` is true.
    pub billing_service_url: Option<String>,

    /// Advertise and enable managed executor provisioning. This is independent
    /// from BYO executors and remains false unless a real provisioning backend
    /// and capacity have been explicitly deployed.
    pub managed_executor_enabled: bool,

    /// The required direct request-role serving PostgreSQL DSN (`ah_request`).
    /// There is no owner/migration fallback on the real-hosted branch.
    pub serving_database_url: Option<String>,

    /// Required direct product-worker PostgreSQL DSN
    /// (`ah_session_delivery_worker`). This login inherits the audited
    /// `ah_worker` capabilities and adds only product-owned durable-delivery
    /// grants; request handlers never receive its pool.
    pub worker_database_url: Option<String>,

    /// The required dedicated non-owner maintenance/JIT PostgreSQL DSN. It must
    /// authenticate as a login distinct from the request login and may assume
    /// only the platform maintenance role.
    pub maintenance_database_url: Option<String>,

    /// Required signer for the HMAC-authenticated PostgreSQL organization
    /// context. Sourced only from `AH_ORG_CONTEXT_HMAC_KEY`; never from TOML,
    /// database owner credentials, or a process-global registry. Its custom
    /// `Debug` implementation redacts the key material.
    #[serde(skip)]
    pub org_context_signer: Option<ah_platform_api::security::OrgContextSigner>,

    /// The deployment-shared key that signs SDK tokens, so a token any replica
    /// mints verifies on every replica and after a restart. Sourced only from
    /// `AH_SDK_TOKEN_HMAC_KEY` (exactly 32 bytes, hex or base64); never from
    /// TOML. Required in a real-hosted deployment; elsewhere a server signs
    /// with a key of its own. Its `Debug` implementation redacts the key.
    #[serde(skip)]
    pub sdk_token_key: Option<crate::sdk_auth::SdkTokenKey>,

    /// The deployment-shared key that seals executor credential grants: the
    /// values a durable `ExecuteAgent` command references instead of carrying
    /// (Durable-Execution-State-and-HA.md §4). The executor gateways hold the
    /// same key to open a grant their executor redeems; no database holds it.
    /// Sourced only from `AH_EXECUTOR_CREDENTIAL_KEY` (exactly 32 bytes, hex or
    /// base64); never from TOML. Required in a real-hosted deployment. Its
    /// `Debug` implementation redacts the key.
    #[serde(skip)]
    pub executor_credential_key: Option<ah_local_db::ExecutorCredentialKey>,

    /// The enterprise-SSO key-encryption key (KEK) `(kek_bytes, kek_id)` used to
    /// envelope-encrypt per-org SSO client secrets (M15-G2). Decoded from
    /// `SSO_SECRETS_KEK` (hex/base64 32 bytes) + `SSO_SECRETS_KEK_ID`. The
    /// real-hosted plane MUST set this — `validate_security_config` fail-closes
    /// when it is absent or not exactly 32 bytes, mirroring the access-point's
    /// fail-closed KEK invariant (the dev/test KEK must never serve production).
    pub sso_secrets_kek: Option<(Vec<u8>, String)>,

    /// The canonical authenticated front-door origin the M15-G1 front-door layer
    /// enforces (default `https://agent-harbor.com`). Alias hosts `308`-redirect
    /// here; logged-out navigations carry a signed return-target against this
    /// origin. Sourced from `AH_CANONICAL_ORIGIN`.
    pub canonical_origin: Option<String>,

    /// Origin-ingress hostnames trusted only for requests forwarded from the
    /// public edge to this server. Sourced from the comma-separated
    /// `AH_FRONT_DOOR_ORIGIN_HOSTS` environment variable; these hosts never
    /// become browser/session origins.
    pub front_door_origin_hosts: Vec<String>,

    /// The marketing/acquisition root a logged-out browser navigation is redirected
    /// to (default `https://get.agent-harbor.com/`). Sourced from
    /// `AH_MARKETING_ROOT`.
    pub marketing_root: Option<String>,

    /// PEM-encoded CA certificate used to issue hosted executor SVIDs. The
    /// real-hosted plane enables `/api/v1/executors/enroll` only when this and
    /// [`Self::executor_svid_ca_key_path`] are both configured. All HTTP
    /// replicas must mount the same materials so enrollment identity survives
    /// process restarts and replica changes.
    pub executor_svid_ca_cert_path: Option<PathBuf>,

    /// PEM-encoded private key matching [`Self::executor_svid_ca_cert_path`].
    /// This is secret material and should be mounted from the deployment's
    /// secret manager rather than embedded in TOML or Nix source.
    pub executor_svid_ca_key_path: Option<PathBuf>,

    /// SPIFFE trust domain used for hosted executor identities. Required when
    /// the shared executor CA is configured (for example `agent-harbor.com`).
    pub executor_trust_domain: Option<String>,

    /// Public QUIC URL operator executors dial after HTTP enrollment.
    /// This is separate from the browser/API origin in hosted deployments.
    pub executor_gateway_url: Option<String>,

    /// Route hosted native sessions to connected operator-supplied executors.
    /// Disabled by default and enabled only after the separate gateway and
    /// shared-identity deployment gates have closed.
    pub byo_executor_enabled: bool,

    /// Fleet Connect M1: how many `POST /api/v1/executors/self-enroll` mints one
    /// user may obtain per minute. `None` ⇒
    /// [`DEFAULT_SELF_ENROLL_MINTS_PER_MINUTE`].
    ///
    /// Modeled as an `Option` rather than a bare `u32` because
    /// [`PlatformConfig`] derives `Default`, and a derived `0` would silently
    /// mean "nobody may ever enroll" — a config default that fails closed in a
    /// way no operator asked for is a worse bug than one that fails open.
    pub self_enroll_mints_per_minute: Option<u32>,

    /// The maximum lifetime of a session instance, in seconds
    /// (Executor-Enrollment §3.1.1, K2, decision D5). A per-session VM's
    /// `session_instance` lease ends at its start plus this, its
    /// session-scoped SVID never outlives that deadline, and the reaper
    /// terminates the lease and revokes the session's SVIDs past it. `None` ⇒
    /// [`ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS`] (24 hours). TOML
    /// `max_session_lifetime_secs`, environment `AH_MAX_SESSION_LIFETIME_SECS`
    /// (the NixOS fleet-hub module's `maxSessionLifetime`).
    ///
    /// An `Option` for the reason [`Self::self_enroll_mints_per_minute`] is
    /// one: a derived `0` would end every session at its start. A setting
    /// above [`ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS`] (366 days) is
    /// capped there ([`Self::max_session_lifetime_secs()`]).
    pub max_session_lifetime_secs: Option<u64>,

    /// How long an executor SVID lives, in seconds. `None` (the default):
    /// SVIDs do not expire, and revocation ends an identity
    /// (`specs/Identity-Lifetimes.md`, operator decision 2026-11-10). TOML
    /// `executor_svid_lifetime_secs`, environment
    /// `AH_EXECUTOR_SVID_LIFETIME_SECS`. A configured `0` is not a lifetime
    /// and reads as none ([`Self::executor_svid_lifetime_secs()`]).
    pub executor_svid_lifetime_secs: Option<u64>,
}

/// Whether an environment flag spells "on".
fn env_flag_is_set(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

/// Default per-user self-enrollment mint budget.
///
/// A daemon needs one mint on first enrollment and one after a revocation
/// (§2.4.2), never one per start, so a healthy host uses this budget perhaps
/// twice a day. The headroom is for a user legitimately re-enrolling several
/// machines in a row, not for a retry loop.
pub const DEFAULT_SELF_ENROLL_MINTS_PER_MINUTE: u32 = 6;

impl PlatformConfig {
    /// Apply the `AH_EXECUTOR_*` / `AH_*_EXECUTOR_ENABLED` environment
    /// overrides to this platform section.
    ///
    /// Shared by the standalone `ah-rest-server` binary and by `ah server
    /// start`'s unified runtime so the two agree on what a deployment's
    /// environment means. Before this existed only the standalone binary read
    /// them, which made the executor-enrollment surface silently unavailable
    /// under `ah server start` no matter how the host was configured.
    pub fn apply_executor_env_overrides(&mut self) {
        if let Some(path) =
            std::env::var_os("AH_EXECUTOR_SVID_CA_CERT_FILE").filter(|value| !value.is_empty())
        {
            self.executor_svid_ca_cert_path = Some(path.into());
        }
        if let Some(path) = ah_proc_contain::server_secrets::var_os("AH_EXECUTOR_SVID_CA_KEY_FILE")
            .filter(|value| !value.is_empty())
        {
            self.executor_svid_ca_key_path = Some(path.into());
        }
        if let Some(domain) =
            std::env::var("AH_EXECUTOR_TRUST_DOMAIN").ok().filter(|value| !value.is_empty())
        {
            self.executor_trust_domain = Some(domain);
        }
        if let Some(url) =
            std::env::var("AH_EXECUTOR_GATEWAY_URL").ok().filter(|value| !value.is_empty())
        {
            self.executor_gateway_url = Some(url);
        }
        if let Ok(value) = std::env::var("AH_BYO_EXECUTOR_ENABLED") {
            self.byo_executor_enabled = env_flag_is_set(&value);
        }
        if let Ok(value) = std::env::var("AH_MANAGED_EXECUTOR_ENABLED") {
            self.managed_executor_enabled = env_flag_is_set(&value);
        }
        if let Some(budget) = std::env::var("AH_SELF_ENROLL_MINTS_PER_MINUTE")
            .ok()
            .and_then(|value| value.trim().parse::<u32>().ok())
        {
            self.self_enroll_mints_per_minute = Some(budget);
        }
        if let Ok(value) = std::env::var(EXECUTOR_SVID_LIFETIME_ENV) {
            match value.trim().parse::<u64>() {
                Ok(secs) => self.executor_svid_lifetime_secs = Some(secs),
                Err(_) => tracing::warn!(
                    value = %value,
                    "{EXECUTOR_SVID_LIFETIME_ENV} is not a number of seconds; ignoring it"
                ),
            }
        }
        if let Ok(value) = std::env::var(MAX_SESSION_LIFETIME_ENV) {
            match parse_max_session_lifetime(&value) {
                Some(secs) => {
                    if secs > ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS {
                        tracing::warn!(
                            value = secs,
                            ceiling = ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS,
                            "{MAX_SESSION_LIFETIME_ENV} is above the ceiling; capping it there"
                        );
                    }
                    self.max_session_lifetime_secs = Some(secs);
                }
                None => tracing::warn!(
                    value = %value,
                    "{MAX_SESSION_LIFETIME_ENV} is not a positive number of seconds; ignoring it"
                ),
            }
        }
    }

    /// The effective per-user self-enrollment mint budget.
    pub fn self_enroll_mint_budget(&self) -> u32 {
        self.self_enroll_mints_per_minute
            .unwrap_or(DEFAULT_SELF_ENROLL_MINTS_PER_MINUTE)
    }

    /// The executor SVID lifetime the enrollment service issues with
    /// ([`Self::executor_svid_lifetime_secs`]), or `None` for SVIDs that do
    /// not expire. A configured `0` reads as none.
    pub fn executor_svid_lifetime_secs(&self) -> Option<i64> {
        self.executor_svid_lifetime_secs
            .filter(|secs| *secs > 0)
            .map(|secs| i64::try_from(secs).unwrap_or(i64::MAX))
    }

    /// The effective maximum session lifetime in seconds
    /// ([`Self::max_session_lifetime_secs`]; 24 hours by default). A
    /// configured `0` is not a lifetime and reads as the default, and a
    /// setting above [`ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS`] (366
    /// days) is capped there, so no setting turns the deadline off or pushes
    /// it past what the reaper can read back.
    pub fn max_session_lifetime_secs(&self) -> u64 {
        self.max_session_lifetime_secs
            .filter(|secs| *secs > 0)
            .map(|secs| secs.min(ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS))
            .unwrap_or(ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS)
    }
}

/// The environment override of [`PlatformConfig::max_session_lifetime_secs`].
pub const MAX_SESSION_LIFETIME_ENV: &str = "AH_MAX_SESSION_LIFETIME_SECS";

/// The environment variable setting
/// [`PlatformConfig::executor_svid_lifetime_secs`].
pub const EXECUTOR_SVID_LIFETIME_ENV: &str = "AH_EXECUTOR_SVID_LIFETIME_SECS";

/// Parse a maximum session lifetime: a positive whole number of seconds.
pub fn parse_max_session_lifetime(value: &str) -> Option<u64> {
    value.trim().parse::<u64>().ok().filter(|secs| *secs > 0)
}

/// Environment keys that can carry a legacy migration/owner credential and are
/// therefore forbidden in the real-hosted serving process.
pub const FORBIDDEN_HOSTED_SERVING_DATABASE_ENV: &[&str] = &[
    "DATABASE_URL",
    "AH_DATABASE_URL",
    "AH_MIGRATION_DATABASE_URL",
    "MIGRATION_DATABASE_URL",
    "OWNER_DATABASE_URL",
    "PGDATABASE",
    "PGHOST",
    "PGHOSTADDR",
    "PGPASSFILE",
    "PGPASSWORD",
    "PGPORT",
    "PGSERVICE",
    "PGSERVICEFILE",
    "PGUSER",
];

/// Return true for every environment key that could introduce a hidden
/// migration/owner database identity into the real-hosted serving process.
pub fn is_forbidden_hosted_serving_database_environment_name(name: &str) -> bool {
    // libpq accepts a broad and evolving PG* environment surface (including
    // TLS key/cert paths and PGOPTIONS). Real-hosted DSNs must be self-contained,
    // so fail closed for the prefix instead of maintaining a partial allowlist.
    name.starts_with("PG")
        || FORBIDDEN_HOSTED_SERVING_DATABASE_ENV.contains(&name)
        || (name.ends_with("DATABASE_URL")
            && name != "AH_SERVING_DATABASE_URL"
            && name != "AH_WORKER_DATABASE_URL"
            && name != "AH_MAINTENANCE_DATABASE_URL")
}

/// Pure fail-closed resolver for the real-hosted serving database boundary.
///
/// Keeping this independent of process globals lets regression tests prove the
/// rejection happens before `Server::new` can open a connection.
pub fn resolve_real_hosted_database_urls<I, S>(
    visible_forbidden: I,
    configured_database_path: &str,
    configured_restricted_urls_present: bool,
    serving_url: Option<String>,
    worker_url: Option<String>,
    maintenance_url: Option<String>,
) -> Result<(String, String, String), String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    if let Some(variable) = visible_forbidden.into_iter().next() {
        let variable = variable.as_ref();
        return Err(format!(
            "{variable} must not be present in a real-hosted serving process; use the separate one-shot ah-migrate unit"
        ));
    }
    if is_postgres(configured_database_path) {
        return Err(
            "real-hosted server configuration must not contain a PostgreSQL database_path; inject the request URL only through AH_SERVING_DATABASE_URL"
                .to_string(),
        );
    }
    if configured_restricted_urls_present {
        return Err(
            "real-hosted serving, worker, and maintenance database URLs must not be stored in TOML; inject them through the serving-only EnvironmentFile"
                .to_string(),
        );
    }
    let serving_url = serving_url.filter(|value| !value.is_empty()).ok_or_else(|| {
        "AH_SERVING_DATABASE_URL is required for real-hosted serving; there is no migration credential fallback"
            .to_string()
    })?;
    let worker_url = worker_url.filter(|value| !value.is_empty()).ok_or_else(|| {
        "AH_WORKER_DATABASE_URL is required for real-hosted background work".to_string()
    })?;
    let maintenance_url = maintenance_url.filter(|value| !value.is_empty()).ok_or_else(|| {
        "AH_MAINTENANCE_DATABASE_URL is required for real-hosted serving".to_string()
    })?;
    Ok((serving_url, worker_url, maintenance_url))
}

/// The call settings of `[voice.call]` the hub applies
/// (`specs/Voice-Channel.md` § Configuration; the rings: [`crate::voice_rings`]).
///
/// Milliseconds in a `u32`, not a `Duration`, for the reason
/// `ServerConfig::usage_summary_keep_alive_millis` gives: the server
/// configuration is copied through many frames of a test thread's stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceCallServerConfig {
    /// `ring_timeout_s`: how long a call rings before it ends unanswered.
    pub ring_timeout_millis: u32,
    /// `engine_url`: the call engine's WebSocket base, to which
    /// `/calls/{ringId}` is appended (`crate::voice_engine`); `None`: no
    /// engine, so calls ring but cannot be taken here.
    pub engine_url: Option<std::sync::Arc<str>>,
    /// The bearer token the hub sends on each engine connection, from the
    /// environment only (`AH_VOICE_ENGINE_TOKEN`, a server secret taken out
    /// of the environment at start-up; never in a configuration file).
    pub engine_token: Option<std::sync::Arc<str>>,
}

impl VoiceCallServerConfig {
    /// A configuration whose calls ring for `ring_timeout` (at most
    /// `u32::MAX` milliseconds, about 49 days).
    pub fn with_ring_timeout(ring_timeout: std::time::Duration) -> Self {
        Self {
            ring_timeout_millis: u32::try_from(ring_timeout.as_millis()).unwrap_or(u32::MAX),
            engine_url: None,
            engine_token: None,
        }
    }

    /// The same configuration with the call engine at `url`.
    pub fn with_engine_url(mut self, url: impl Into<std::sync::Arc<str>>) -> Self {
        self.engine_url = Some(url.into());
        self
    }

    /// The call engine's settings from the environment, where they are set:
    /// `AH_VOICE_ENGINE_URL` and the secret `AH_VOICE_ENGINE_TOKEN`
    /// (read through `ah_proc_contain::server_secrets`, which takes it out of
    /// the environment so no child inherits it). An empty value is unset.
    pub fn apply_env_overrides(&mut self) {
        if let Some(url) =
            std::env::var("AH_VOICE_ENGINE_URL").ok().filter(|value| !value.is_empty())
        {
            self.engine_url = Some(url.into());
        }
        if let Some(token) = ah_proc_contain::server_secrets::var_os("AH_VOICE_ENGINE_TOKEN")
            .and_then(|value| value.into_string().ok())
            .filter(|value| !value.is_empty())
        {
            self.engine_token = Some(token.into());
        }
    }

    /// `ring_timeout_s` as a `Duration`.
    pub fn ring_timeout(&self) -> std::time::Duration {
        std::time::Duration::from_millis(u64::from(self.ring_timeout_millis))
    }
}

impl Default for VoiceCallServerConfig {
    fn default() -> Self {
        Self::with_ring_timeout(crate::voice_rings::DEFAULT_RING_TIMEOUT)
    }
}

/// Server configuration
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Address to bind the server to
    pub bind_addr: SocketAddr,

    /// The user configuration layer this server reads for its own user
    /// (`crate::captcha_ledger::resolve_provider`: the user's own captcha
    /// cap); `None` discovers it as every command does. An embedder that
    /// serves another user's daemon names that user's file.
    pub user_config_path: Option<std::path::PathBuf>,

    /// SDS5: the address of the token-only session listener, when the
    /// embedder binds and serves it itself (`ah daemon` through
    /// `BoundServer::with_session_listener`, `ah acp` through
    /// `Server::spawn_session_listener`). Launched sessions are told it as
    /// `AH_DAEMON_SESSION_URL`. `None` makes a server whose executor launches
    /// sessions bind its own on loopback and serve it from `Server::bind`
    /// (`crate::data_auth::SessionListenerSlot`).
    pub session_listener_addr: Option<SocketAddr>,

    /// Where to serve `GET /metrics` (Prometheus text format), on a listener
    /// of its own; `None` (the default) serves no metrics. It carries no
    /// credential and no per-session label, and has no authentication: bind
    /// it to loopback or a network only the metrics collector reaches
    /// (`specs/CLI/server.md` `--metrics-listen`, HHP-M1).
    pub metrics_listen: Option<SocketAddr>,

    /// The `component` label of the `ah_build_info` series this server
    /// serves at `GET /metrics` on its own REST listener; `None` (the
    /// default) serves no such route. The per-user daemon sets `daemon`, so
    /// a collector on the same host reads which build it runs without a
    /// listener of its own (`specs/Versioning-Strategy.md` § Build info
    /// metric). The response is the one series and carries no credential.
    pub build_info_component: Option<&'static str>,

    /// Path to SQLite database
    pub database_path: String,

    /// The hub's own database is a PostgreSQL database served in the
    /// explicitly selected **single-owner PostgreSQL** mode
    /// (`specs/One-Click-Cloud-Launchers.md` § Database Profile Selection):
    /// `database_path` is then a PostgreSQL URL, opened through
    /// `ah_local_db::Database::open_single_owner_postgres`, and
    /// [`Self::deployment_mode`] is [`DeploymentMode::SingleUser`] (one owner
    /// principal, no JWT tenancy). Set only by
    /// [`Self::with_single_owner_postgres`]; never inferred from a URL, so a
    /// plain PostgreSQL `database_path` keeps its multi-tenant meaning.
    pub single_owner_postgres: bool,

    /// Whether this server's own executor runs sessions when the server
    /// serves several people ([`crate::hosted_placement::serves_several_people`])
    /// and runs them here: `run_tasks_of_other_people` in the `[execution]`
    /// section of the server's own configuration file, which its administrator
    /// sets, and nothing else (no variable, user's file, repository, workspace
    /// or task). Off by default: with it, whoever may start tasks here shares
    /// the account this server runs as
    /// ([`crate::hosted_placement::other_peoples_tasks_refusal`]).
    pub run_tasks_of_other_people: bool,

    /// This server as one replica of a hub that several replicas serve from
    /// one database (`specs/Durable-Execution-State-and-HA.md` § 10, FHA-M8);
    /// `None` on a single-node server. Every session this server inserts is
    /// recorded as owned by the replica's node
    /// (`ah_local_db::SessionOwnerStore`), and per-account history syncs hold
    /// a database lease, so a peer neither interrupts the one nor runs the
    /// other at the same time.
    pub replica: Option<ah_local_db::ReplicaIdentity>,

    /// Enable CORS headers for development
    pub enable_cors: bool,

    /// JWT secret for token validation
    pub jwt_secret: Option<String>,

    /// Expected JWT issuer(s). If set, tokens must have a matching `iss` claim.
    pub jwt_issuers: Option<Vec<String>>,

    /// Expected JWT audience(s). If set, tokens must have a matching `aud` claim.
    pub jwt_audiences: Option<Vec<String>>,

    /// API key for authentication
    pub api_key: Option<String>,

    /// Per-user API keys (api-key → user_id) for OSS-edition user attribution
    /// (Remote-Mode M2). Populated from the `[auth.api_keys]` TOML table and
    /// threaded into [`crate::auth::AuthConfig::api_keys`]. A request presenting a
    /// key found here is attributed to the mapped user so single-server OSS
    /// deployments can record `created_by_user_id` / `responder_user_id` without
    /// a multi-tenant identity provider. See `specs/Remote-Mode.md` §3.1.
    pub api_keys: Option<HashMap<String, String>>,

    /// Named per-client API keys (Self-Hosted-Fleet M3), loaded from the
    /// `AH_API_KEYS_DIR` directory by [`Self::with_api_key_env`]. Each
    /// authenticates as the deployment owner; removing one revokes that client
    /// and the sessions it exchanged its key for. See
    /// [`crate::auth::NamedApiKeys`].
    pub named_api_keys: Option<crate::auth::NamedApiKeys>,

    /// The hub's bootstrap-token and owner-key state
    /// (`specs/One-Click-Cloud-Launchers.md`), opened from
    /// `AH_HUB_STATE_DIR` by `ah server start`. `Some` mounts
    /// `POST /api/v1/auth/bootstrap-token/redeem` and makes the owner key it
    /// mints authenticate. `None` for every other deployment.
    pub bootstrap_state: Option<std::sync::Arc<crate::bootstrap_token::BootstrapState>>,

    /// The mount table `GET /api/v1/server/status` consults to report
    /// `storage_mounted` (`proc_pid_mountinfo(5)` format). `None` means the
    /// appliance's choice: PID 1's table (`/proc/1/mountinfo`, the manager's
    /// view; a service's own namespace bind-mounts its writable paths and so
    /// makes any directory look like a mount point), else this process's own.
    /// Tests point it at a file under a temp directory.
    pub hub_mountinfo_path: Option<PathBuf>,

    /// Additional configuration file to load
    pub config_file: Option<String>,

    /// Rate limiting configuration
    pub rate_limit: RateLimitConfig,

    /// The per-host limits of the two session-import routes
    /// (`specs/Fleet-Session-Archive.md` §3, "Request limits of the import
    /// routes"). Not read from the TOML file: the defaults are the decided
    /// limits, and tests lower them to keep their windows short.
    pub session_import_rate_limit: SessionImportRateLimitConfig,

    /// Agent Client Protocol gateway configuration
    pub acp: AcpConfig,

    /// Execution environment configuration
    pub execution: ExecutionConfig,

    /// Session starting-point subsystem configuration, including tracked refs
    /// kept warm by the daemon/server branch-maintenance loop.
    pub starting_point: Option<StartingPointConfig>,

    /// Enable serving the WebUI static assets alongside the API.
    ///
    /// When `true`, the server serves the embedded (or `AH_WEBUI_DIR`-overridden)
    /// webui files as a fallback after the API routes. This is activated by
    /// the `ah webui` subcommand.
    pub enable_webui: bool,

    /// Deployment mode for tenant isolation.
    ///
    /// - `SingleUser`: No JWT required, all requests use tenant zero (default for SQLite)
    /// - `MultiTenant`: JWT required, tenant extracted from claims (default for PostgreSQL)
    ///
    /// If not explicitly set, auto-detected from database URL.
    pub deployment_mode: DeploymentMode,

    /// How [`Self::deployment_mode`] was decided.
    pub deployment_mode_source: DeploymentModeSource,

    /// Platform feature configuration for commercial/hosted deployments.
    pub platform: PlatformConfig,

    /// Session-sharing origin and audience-scope policy (Session-Sharing M5/M11,
    /// `Session-Sharing.md` §"Custom Domains and Permalink Base URL" / §"Access
    /// Control"). Mirrors `ah_config_types::sharing::SharingConfig`:
    ///
    /// * `share_base_url` — optional dedicated share origin distinct from
    ///   `public_base_url` (`service-base-url`).
    /// * `default_scope` — the audience scope the Share control pre-selects
    ///   (defaults to the narrowest, keeping *Anyone with the link* an explicit
    ///   opt-in rather than a default).
    /// * `max_scope` — the operator's **scope ceiling**. A mint of a scope
    ///   broader than this is refused by [`crate::handlers::sharing::mint_share`].
    ///   `None` means no operator ceiling (a single-server OSS deployment has one
    ///   trust domain, so the ceiling is an operator config, not a multi-tenant
    ///   boundary). The hosted platform's per-tenant `share_policy` (default
    ///   ceiling *Signed-in users*) is a commercial overlay layered on top of this
    ///   OSS-enforced baseline — see `platform/specs/Platform-Commercial.md`.
    pub sharing: SharingConfig,

    /// `[history] key-storage`: where the chat history master key may be kept
    /// (`specs/Encrypted-Chat-History-Database.md` § "Key storage"). The
    /// production dependencies build the history key source from it.
    pub chat_history_key_storage: ah_local_db::ChatHistoryKeyStorage,

    /// `[history] index-features`: the indexing and search features the
    /// history store builds (`specs/Encrypted-Chat-History-Database.md`,
    /// "Index features are configurable"). `None` keeps what the store was
    /// built with; a different set rebuilds the affected index tables when
    /// the server opens the store.
    pub history_index_features:
        Option<ah_domain_types::history_index_features::HistoryIndexFeatures>,

    /// SDS6: the human data-access policy: `[data-sources.<kind>]`
    /// `human-access`, `masking`, `read-budget`, and `[step-up]`, resolved by
    /// the embedding daemon with untrusted layers only narrowing
    /// (`ah_config_types::data_sources::DataAccessPolicy::from_layers`).
    pub data_access_policy: ah_config_types::data_sources::DataAccessPolicy,

    /// SDS6: the owner-only file that keeps the enrolled step-up factors (the
    /// history passphrase verifier, step-up passkeys); `None` keeps them in
    /// memory only (`crate::data_access::step_up::StepUpFactorStore`).
    pub step_up_factors_path: Option<PathBuf>,

    /// The owner-only file that holds the hash of the WebUI sign-in password
    /// (Self-Hosted-Fleet §3.9, step 2a; `crate::webui_password`). `None`: no
    /// password can be set, so password sign-in is refused.
    pub webui_password_path: Option<PathBuf>,

    /// The connector proposal directory, holding the approver credential the
    /// local owner presents to decide a write-gated tool proposal
    /// (`specs/Department-SaaS-Connectors.md` §"Approval Proposals", milestone
    /// M3; `ah_extensions::proposal::ApproverCredentialDir`). The proposals
    /// themselves are in the server's database. `None` uses
    /// `connector-proposals/` beside the daemon database or under the Agent
    /// Harbor home (`$AH_HOME`).
    pub connector_proposals_dir: Option<PathBuf>,

    /// The WebUI sign-in mode, relying party and passkey file (Self-Hosted-Fleet
    /// §3.9, step 2b; `crate::webui_passkey`). The default is the password alone.
    pub webui_sign_in: crate::webui_passkey::WebuiSignInConfig,

    /// The WebUI web session lifetimes and trusted proxies (WebUI-PRD
    /// WSIGN-AREQ4, WSIGN-AREQ5; `crate::webui_session`).
    pub webui_session: crate::webui_session::WebuiSessionConfig,

    /// SDS10: where the endpoint brokers resolve an endpoint's credential
    /// reference (`vault:<name>`). `None` uses the vault beside
    /// [`ServerConfig::credential_registry`], unlocked with
    /// `AH_VAULT_PASSPHRASE` (or `AH_VAULT_PASSPHRASE_FILE`) or the OS keystore
    /// (`crate::endpoint_brokers::VaultEndpointCredentials`); without either,
    /// a launch granted an endpoint fails.
    pub endpoint_credentials: Option<crate::endpoint_brokers::SharedEndpointCredentials>,
    /// Where each session's configured LLM credential is kept at rest
    /// ([`crate::session_credentials`]). `None` uses the vault of the
    /// daemon's credential registry (`credential_registry`), when it has one.
    pub session_credentials: Option<crate::session_credentials::SharedSessionCredentials>,
    /// Where the payment methods Agent Harbor fills from are kept
    /// ([`crate::payment_methods`], APR-AREQ5). `None` uses the vault of the
    /// daemon's credential registry (`credential_registry`), when it has one;
    /// without either, no payment is ever filled.
    pub payment_methods: Option<crate::payment_methods::SharedPaymentMethods>,
    /// The history vault the hub opens the chat bundles it is sent with
    /// (HSS6, HSS-AREQ10: the hub is a device of the vault;
    /// [`crate::handlers::chat_history_import`]). `None` uses the vault of
    /// the daemon's credential registry (`credential_registry`), when it has
    /// one; without either, the chat-history import answers `503 no-vault`.
    pub chat_history_vault: Option<crate::handlers::chat_history_import::SharedChatHistoryVault>,
    /// Where the secret-free facts of the sealed service credentials are read
    /// for `GET /api/v1/extensions/{name}/credential-status`
    /// ([`crate::service_credential_status`], operator decision R). `None`
    /// uses the vault of the daemon's credential registry
    /// (`credential_registry`), when it has one; without either the endpoint
    /// answers `404`.
    pub service_credential_facts:
        Option<crate::service_credential_status::SharedServiceCredentialFacts>,
    /// The organization's compute acquisition document
    /// (`fleet.compute-acquisition.guide-path`): the Markdown file whose
    /// `Delivery details` and `Hosting details` sections a prepared compute
    /// order takes where a machine goes from ([`crate::compute_orders`],
    /// FBAL-AREQ9). `None`: no order is prepared; the review reports its
    /// measurements and asks for the document.
    pub compute_acquisition_guide: Option<std::path::PathBuf>,

    /// SDS9: the helper process that reads the Apple Messages store for its
    /// history adapter (`ah history read-apple-messages`; the daemon never
    /// opens that foreign database itself). `None` refuses an Apple Messages
    /// account; the `ah` daemon names its own binary.
    pub history_store_reader: Option<ah_history_adapters::apple_messages::HelperCommand>,

    /// SDS10: how long an endpoint's dynamic operation waits for a human on
    /// the Approval Bus before it is refused.
    pub endpoint_approval_timeout: std::time::Duration,

    /// Event storage policy controlling how session events are persisted.
    ///
    /// - `AhrOnly`: Events in AHR files only (minimal storage)
    /// - `SqliteIndexed`: Lightweight SQLite index + AHR (default, good balance)
    /// - `Hybrid`: Full events in both SQLite and AHR (fastest reads)
    pub event_storage_policy: EventStoragePolicy,

    /// Directory where session recordings are stored.
    ///
    /// Each session gets a subdirectory: `{recordings_dir}/{session_id}/`
    /// containing `recording.ahr` (PTY output) and `events.ahr` (session events).
    /// When `None`, AHR event writing is disabled.
    pub recordings_dir: Option<PathBuf>,

    /// Where this server's own sessions' recorders write their
    /// `{session_id}/recording.ahr`
    /// ([`ah_core::AgentExecutor::get_recordings_dir`]): `AH_HOME/recordings`,
    /// else the platform state directory. It is resolved separately from
    /// [`Self::recordings_dir`] (whose default is the platform *data*
    /// directory), so the two differ on a daemon without `AH_HOME`; readers of
    /// a session's terminal recording look in `recordings_dir` first, then
    /// here ([`crate::handlers::recording_rpc::session_recording_on`]). `None`
    /// on a server that launches no sessions of its own.
    pub local_recordings_dir: Option<PathBuf>,

    /// Index recordings into the session index as they are uploaded
    /// (`specs/Fleet-Session-Archive.md` §4): each append of a live session
    /// adds its events, and each finalize rebuilds the session's entry. The
    /// index is sealed under the chat history master key, so this is on only
    /// where the server's key storage is configured: the daemon (`ah server
    /// start`) and the standalone `ah-rest-server` turn it on, and a server
    /// built from [`ServerConfig::default`] (tests, embeds) does not, so an
    /// upload never provisions a key in an OS credential store as a side
    /// effect. Without it the index still covers every recorded session: a
    /// search first indexes the sessions whose entry is missing or stale.
    pub index_recordings_on_upload: bool,

    /// The credential registry whose accounts `/api/v1/account-limits` lists
    /// (`specs/Account-Limits-Dashboard.md` § REST API). Only its account
    /// names and agents are read, never a stored credential. The daemon sets it
    /// to its own registry; `None` (a server holding no registry) lists the
    /// accounts that have stored observations only.
    pub credential_registry: Option<ah_credentials::CredentialsConfig>,

    /// This device's id (`ah_device_id`), under which the credential expiry
    /// facts of [`ServerConfig::credential_registry`] are derived and stored
    /// (milestone AL6, [`crate::account_limits_facts`]). With both set, the
    /// open server keeps `account_credential_facts` current from the
    /// registry's local metadata; `None` derives nothing.
    pub account_limits_device_id: Option<String>,

    /// Manual refresh of the account limits (milestone AL11): the routes
    /// `POST /api/v1/account-limits/{account_id}/refresh` and
    /// `POST /api/v1/account-limits/refresh` run on the refresh scheduler the
    /// daemon runtime installs here once it has started it
    /// ([`crate::account_limits::manual::ManualRefresh::install`]). It is a
    /// shared handle, so the daemon keeps a clone and installs into the same
    /// one the REST state carries. Empty by default: a server runs no
    /// scheduler, and its refresh routes answer `503`.
    pub account_limits_manual_refresh: crate::account_limits::manual::ManualRefresh,

    /// The device daemon's server synchronization state (milestone AL16):
    /// the sync worker publishes it, and `GET /api/v1/account-limits` and
    /// its SSE stream serve it as `sync_status`. A shared handle, like
    /// [`Self::account_limits_manual_refresh`]. Empty by default: a server
    /// synchronizes with no one and serves no `sync_status`.
    pub account_limits_sync: crate::account_limits::sync::SyncStatusHandle,

    /// The device daemon's read-through relay of the account limits reads to
    /// its hub (milestone AL40, [`crate::account_limits::relay`]): with it,
    /// `GET /api/v1/account-limits*` answer the hub's view, or the marked
    /// local copy, `local_only` while no `sync-server` is configured. `None`
    /// by default: a server (the hub itself) serves its own store, marked
    /// `hub`.
    pub account_limits_hub: Option<crate::account_limits::relay::HubRelaySetup>,

    /// The device daemon's connections to its `[servers.<name>]` entries
    /// (Self-Hosted-Fleet M14): `GET /api/v1/fleet/servers`,
    /// `GET /api/v1/fleet/servers/{name}/executors`, and a task labelled
    /// `agentHarbor.server` created on that server, are served through what
    /// the daemon runtime installs here once its connection pool runs. A
    /// shared handle, like [`Self::account_limits_manual_refresh`]. Empty by
    /// default: a server connected to no other lists none and refuses a task
    /// that names one.
    pub fleet_upstream: crate::fleet_upstream::FleetUpstreamSlot,

    /// Where the daemon's periodic badge merge detector delivers the
    /// session-less merge observations of its user (badge milestone M6,
    /// [`crate::badge_periodic_merge`]): the server the user's sessions
    /// upload their recordings to, under the user's credential. A shared
    /// handle, like [`Self::fleet_upstream`], installed by the daemon
    /// runtime. Empty by default: the observations reach this server's own
    /// ledger only.
    pub badge_observation_delivery: crate::badge_periodic_merge::BadgeObservationDeliverySlot,

    /// The Manager LLM and schedule the evaluation scheduler runs with
    /// (`specs/Manager-Agent.md` § The evaluation scheduler). A shared
    /// handle, like [`Self::fleet_upstream`], read when the server starts.
    /// Empty by default: a server with no Manager LLM evaluates nothing.
    pub manager_evaluation: crate::evaluation_scheduler::ManagerEvaluationSlot,

    /// The Managers of the other tenants of a multi-tenant server
    /// (`specs/Manager-Agent.md` FM-AREQ51, "Any server"): one slot per
    /// tenant, installed when the tenant first needs its Manager
    /// ([`crate::manager_fresh_spawn::ensure_installed`]).
    /// [`Self::manager_evaluation`] stays the default tenant's slot, the
    /// single-user server's one tenant.
    pub manager_tenants: crate::manager_fresh_spawn::ManagerTenantSlots,
    /// The baseline `ah manager tui` registered with this server, which the
    /// default organization's proxy-fed Manager forks at events
    /// (`POST /api/v1/manager/baseline`).
    pub manager_adopted: crate::manager_proxy_fed::AdoptedBaselineSlot,

    /// What the server's configuration resolved `manager.agent` and
    /// `manager.model` to (`specs/Configuration.md` → `[manager]` Section),
    /// or why it has no Manager agent. `None` when the server resolved none:
    /// the standalone server and tests. Reported by
    /// `GET /api/v1/manager/status` while no Manager is installed
    /// ([`crate::evaluation_scheduler::evaluation_status`]).
    pub manager_agent: Option<
        Result<
            ah_core::agent_selection::ManagerAgentChoice,
            crate::evaluation_scheduler::ManagerAgentUnresolved,
        >,
    >,

    /// The Managers' claims on inbox items (`specs/Manager-Agent.md` § The
    /// evaluation scheduler, "No double decisions"): taken through
    /// `POST /api/v1/inbox/items/{itemId}/claim` and by the evaluation
    /// scheduler. A shared handle, empty when the server starts.
    pub inbox_claims: crate::inbox_claims::InboxClaims,

    /// The AREQ ledger (`specs/Manager-Agent.md` § The AREQ Ledger,
    /// `GET /api/v1/areqs`): a shared handle. The default reads no workspace
    /// and serves an empty ledger that says which setting is missing; the
    /// embedding daemon configures it from `[areq-ledger]`.
    pub areq_ledger: std::sync::Arc<crate::areq_ledger::AreqLedgerService>,

    /// The Manager conversation registry (`specs/Manager-Agent.md` § Manager
    /// Conversations, `GET /api/v1/manager/conversations`): a shared handle.
    /// The default keeps conversations in memory; the embedding daemon keeps
    /// them beside its database.
    pub manager_conversations: std::sync::Arc<crate::manager_conversations::ConversationStore>,

    /// Where the Manager's sessions are made from: the workspace whose
    /// journal seeds them and the directory they run in
    /// (`specs/Manager-Agent.md` § The seed). With a resolved
    /// [`Self::manager_agent`], the server starts its Manager over the
    /// fresh-spawn mechanism ([`crate::manager_fresh_spawn::install`]).
    /// `None` by default: no Manager session is made.
    pub manager_spawn: Option<crate::manager_fresh_spawn::ManagerSpawnConfig>,

    /// The account every launch of the Manager's sessions names
    /// (`manager.account`, `specs/Configuration.md` → `[manager]` Section),
    /// so a baseline and the forks of it share one provider prompt cache.
    /// `None` by default: each launch picks its account as any other does.
    pub manager_account: Option<String>,

    /// Whether Claude Code may run the Manager's sessions on another model
    /// when theirs is refused (`manager.model-fallback`,
    /// `specs/Configuration.md` → `[manager]` Section). `true` by default;
    /// `false` sets `CLAUDE_CODE_NO_MODEL_FALLBACK=1` on every Manager session
    /// this server starts.
    pub manager_model_fallback: bool,

    /// The executor an unpinned Manager session runs on (`manager.executor`,
    /// `specs/Configuration.md` → `[manager]` Section; a name or id, as
    /// `ah task create --executor` names one;
    /// `specs/Manager-Agent.md` FM-AREQ51). `None` by default: the standard
    /// executor selection picks one, as for a task without `--executor`.
    pub manager_executor: Option<String>,

    /// The command of the ACP agent the Manager runs (`manager.acp-command`,
    /// `specs/Configuration.md` → `[manager]` Section), as `--acp-agent-cmd`
    /// names one. Read only in the ACP mode (`specs/Manager-Agent.md` §
    /// Mechanism selection follows the session UI style). `None` by default.
    pub manager_acp_command: Option<String>,

    /// The agent UI style the Manager's sessions follow (`task.agent-ui-style`
    /// from the host's layers; `specs/Manager-Agent.md` § Mechanism selection
    /// follows the session UI style): `native`, the default, makes them
    /// native TUI processes under the normal runner; `ah` runs them on the
    /// long-lived ACP host when the agent has an ACP command.
    pub manager_agent_ui_style: ah_domain_types::AgentUiStyle,

    /// How long the Manager's sessions live: `manager.event-forking-ttl`,
    /// `manager.max-tokens-in-fork`, `manager.busy-fork-policy` and
    /// `conversation-stickiness-secs` (`specs/Manager-Agent.md` FM-AREQ25,
    /// FM-AREQ27). The default is one fresh fork per event.
    pub manager_event_forks: crate::manager_event_forks::EventForkSettings,

    /// The evaluation scheduler's `manager.acting-lifetime` and
    /// `manager.acting-bias` (`specs/Configuration.md` → `[manager]`
    /// Section), applied to the installed Manager's setup when the scheduler
    /// starts. `None` by default, and when the host sets neither: the
    /// setup's own defaults (1 h, 0.5) apply. Boxed: every byte this struct
    /// gains is copied into each unoptimized `Router::layer` frame of the
    /// server's middleware stack (FM25 S3's stack note).
    pub manager_schedule: Option<Box<crate::evaluation_scheduler::ManagerScheduleSettings>>,

    /// The device daemon's breakage-report outbox (milestone BI5b,
    /// `specs/Breakage-Ingestion-API.md` § Architecture): the routes
    /// `POST /api/v1/breakage-reports/outbox` and
    /// `GET /api/v1/breakage-reports/preview` read and write it, and the
    /// daemon runtime runs its sender. A shared handle, like
    /// [`Self::account_limits_manual_refresh`]. `None` by default: a server
    /// holds no outbox, and both routes answer `503`.
    pub breakage_reports: Option<std::sync::Arc<ah_breakage_report::client::OutboxService>>,

    /// AH rendezvous directory URL used to resolve cross-machine AgentHarborFS host IDs.
    pub rendezvous_url: Option<String>,

    /// Workspace root the server treats as "the current workspace" for
    /// SingleUser deployments.  When `None`, the process's current working
    /// directory at request time is used (legacy behavior).
    pub workspace_root: Option<PathBuf>,

    /// Path to the master key file for `TokenCipher` (M1 of the
    /// Telegram-Chat initiative).  Used by `ah-bot-manager` to wrap and
    /// unwrap per-tenant DEKs (which in turn wrap per-channel bot
    /// tokens).  The file must contain **either** exactly 32 raw bytes
    /// **or** exactly 64 ASCII hex characters (with an optional
    /// trailing newline).
    ///
    /// When `None`, the server generates a fresh in-memory master key at
    /// startup.  This is fine for tests and single-process developer
    /// runs, but means every restart invalidates all previously-stored
    /// channel tokens.  Production deployments **must** set this.
    pub token_encryption_key_path: Option<PathBuf>,

    /// Inbound Email M2: the `[inbound-email]` section — the deployment's
    /// inbound address model (`mail-domain` / `address-template`, used to
    /// route envelope recipients) and the inbound message API's limits
    /// (`max-message-bytes`, `signature-window-seconds`). Validated when the
    /// server's dependencies are built. Boxed: the configuration is moved by
    /// value through the server's start-up futures, whose debug-build frames
    /// sit close to a test thread's stack size.
    pub inbound_email: Box<ah_config_types::inbound_email::InboundEmailConfig>,

    /// Inbound Email M2: the inbound message API's adapter keys. Secrets, so
    /// never read from the configuration file: the binary fills them from the
    /// runtime-secret environment (`AH_INBOUND_EMAIL_KEYS`,
    /// `AH_INBOUND_EMAIL_REVOKED_KEY_IDS`) with
    /// [`Self::with_inbound_email_env`]. Empty by default, which refuses every
    /// request. `Debug` lists key ids only.
    pub inbound_email_keys: crate::inbound_email::keyring::InboundEmailKeyring,

    /// Inbound Email M3: the deployment's login mail key, which seals login
    /// mail held in the server database for a pending login
    /// (Communication-Channels.md, "Held mail is encrypted"). A secret shared
    /// by every replica, so never read from the configuration file: the
    /// binary fills it from `AH_INBOUND_LOGIN_MAIL_KEY` with
    /// [`Self::with_inbound_login_mail_key`]. When `None`, a server on
    /// PostgreSQL with inbound mailboxes refuses to start, and any other
    /// server seals with a key of its own process. `Debug` redacts it.
    pub inbound_login_mail_key: Option<ah_local_db::LoginMailKey>,

    /// Inbound Email M8: the deployment's relay-provider webhook secrets
    /// (Mailgun, SendGrid, Postmark), which enable the agent-mailbox relay
    /// routes. Filled from `AH_INBOUND_EMAIL_MAILGUN_SIGNING_KEY`,
    /// `AH_INBOUND_EMAIL_SENDGRID_VERIFICATION_KEY` (a public key) and
    /// `AH_INBOUND_EMAIL_POSTMARK_BASIC_AUTH` by
    /// [`Self::with_inbound_email_process_env`]. `Debug` names the configured
    /// providers only.
    pub inbound_email_relay: crate::inbound_email::relay::RelaySecrets,

    /// Inbound Email M8: the password of the `[inbound-email.imap]` catch-all
    /// mailbox, from `AH_INBOUND_EMAIL_IMAP_PASSWORD`. `Debug` redacts it.
    pub inbound_email_imap_password: Option<crate::inbound_email::imap::ImapPassword>,

    /// Where the shared platform-bot token is read from at startup (M2
    /// of the Telegram-Chat initiative).  When `None`, the server runs
    /// with no platform bot configured — useful for development against
    /// the [`ah_bot_manager::MockTelegramApiClient`].
    ///
    /// Production deployments populate this with a [`PlatformTokenSource::File`]
    /// pointing at the plaintext token written by the infra-repo's
    /// deployment script after `age -d`.
    pub platform_bot_token_source: Option<ah_bot_manager::PlatformTokenSource>,

    /// M4 public base URL of this REST server, used when constructing
    /// per-bot webhook URLs to hand to Telegram's `setWebhook`.  Must
    /// be an HTTPS URL Telegram can reach; defaults to `None`, in
    /// which case the M4 transport-switch PATCH refuses to flip a row
    /// to `webhook` (we won't blindly tell Telegram to call a URL we
    /// can't construct).  Trailing slashes are stripped by the helper.
    pub public_base_url: Option<String>,

    /// M5 cap on the number of branded (non-platform) Telegram bots a
    /// single tenant may register.  Defaults to 5.  The
    /// `POST /api/v1/manager/channels` handler returns 429 Too Many
    /// Requests when a tenant attempts to create the N+1th branded
    /// telegram row.  The platform-bot row (purpose = "platform") does
    /// not count against the cap.
    pub max_branded_bots_per_tenant: u32,

    /// Slack-Chat M2: OAuth2 client id used for the AH Slack app's
    /// `Add to Slack` flow and Sign-in-with-Slack OIDC.  `None` disables
    /// the install / user-binding handlers (they return 503).  Production
    /// reads this from a TOML config or env var; tests inject directly.
    pub slack_client_id: Option<String>,

    /// Slack-Chat M2: OAuth2 client secret paired with
    /// [`Self::slack_client_id`].  Stored in plaintext at the
    /// configuration layer (production reads it from an env var or a
    /// permission-restricted file path); never written to the DB.
    pub slack_client_secret: Option<String>,

    /// Slack-Chat M2: per-app signing secret used to seed the per-install
    /// `signing_secret` baked into the install row's metadata.  Slack
    /// signs every inbound Events / Interactivity request with this
    /// secret, so it's also what the webhook handler verifies against.
    pub slack_signing_secret: Option<String>,

    /// Slack-Chat M2: base URL for the Slack OAuth and Web API endpoints.
    /// Defaults to `https://slack.com`; tests point this at a wiremock
    /// server so the OAuth `code` exchange and OIDC token exchange land
    /// on a fixture rather than the real Slack.
    pub slack_oauth_base_url: String,

    /// Slack-Chat M2: redirect URI Slack invokes after a successful
    /// OAuth install.  Slack matches this against the app's configured
    /// redirect list; tests can leave the default unchanged because the
    /// wiremock-driven exchange never actually fetches the URL.
    pub slack_oauth_redirect_uri: String,

    /// Slack-Chat M2: redirect URI Slack invokes for the Sign-in-with-
    /// Slack OIDC user-bind flow.  Separate from
    /// [`Self::slack_oauth_redirect_uri`] because the two flows use
    /// different OAuth endpoints (`oauth.v2.access` vs
    /// `openid.connect.token`) and Slack maintains them as distinct
    /// redirect URIs on the app config.
    pub slack_user_oauth_redirect_uri: String,

    /// GitHub-Channel M1: numeric id of the registered GitHub App that
    /// drives every per-tenant installation.  `None` disables the
    /// JWT-mint path; tests using `MockGitHubApiClient` don't need it
    /// (the mock skips the mint endpoint).
    pub github_app_id: Option<u64>,

    /// GitHub-Channel M1: filesystem path to the registered App's
    /// PEM-encoded private key (`/run/agent-harbor/github-app.pem` in
    /// production).  The same PEM signs JWTs for every install — the
    /// App is the credential, not the install.  `None` disables the
    /// JWT-mint path.
    pub github_app_pem_path: Option<std::path::PathBuf>,

    /// GitHub-Channel M2: redirect URI GitHub invokes after a
    /// successful "Sign in with GitHub" OAuth flow.  M1 doesn't wire
    /// the OAuth handler yet; this field reserves the config so M2's
    /// migration is purely additive.
    pub github_oauth_redirect_uri: String,

    /// GitHub-Channel M1: base URL for GitHub REST + GraphQL
    /// endpoints.  Defaults to `https://api.github.com`; tests point
    /// this at a wiremock server, and M3 will wire it to the per-
    /// install URL for GitHub Enterprise Server.
    pub github_api_base_url: String,

    /// GitHub-Channel M2: GitHub App slug (the `<app-slug>` in
    /// `https://github.com/apps/<app-slug>/installations/new`).  `None`
    /// disables the install-redirect endpoint with a 501 — production
    /// sets this from server config to the registered App's slug.
    pub github_app_slug: Option<String>,

    /// GitHub-Channel M2: OAuth client id of the registered "Sign in
    /// with GitHub" application.  `None` disables both the install and
    /// user-binding OAuth flows.
    pub github_oauth_client_id: Option<String>,

    /// GitHub-Channel M2: OAuth client secret matching
    /// [`Self::github_oauth_client_id`].  `None` disables the OAuth
    /// callback's token exchange step.
    pub github_oauth_client_secret: Option<String>,

    /// GitHub-Channel M2: base URL for GitHub OAuth endpoints
    /// (`/login/oauth/authorize` + `/login/oauth/access_token`).
    /// Defaults to `https://github.com`; tests point this at a wiremock
    /// server so the `code` exchange lands on a fixture rather than the
    /// real GitHub.
    pub github_oauth_base_url: String,

    /// GitHub-Channel M2: app-level webhook signing secret, the HMAC secret
    /// configured in the GitHub App's "Webhook secret" field. GitHub signs
    /// every installation's deliveries with it (`X-Hub-Signature-256`), and
    /// `POST /api/v1/chat/github/webhook/{segment}` verifies it before reading
    /// anything else, then resolves the install by the signed payload's
    /// `installation.id` (operator decision 2026-11-18). `None` (or empty)
    /// refuses every GitHub delivery with `401`.
    pub github_webhook_secret: Option<String>,

    /// GitHub-Channel M3: per-installation in-flight cap.  Defaults to
    /// [`ah_bot_manager::adapters::github::DEFAULT_PER_INSTALL_CONCURRENCY`]
    /// (10).  Reduced to e.g. 5 to tighten the abuse-rate-limit defence
    /// budget; raised when the operator has confirmed a quota
    /// increase with GitHub.  The cap applies per `chat_org_installs`
    /// row, not per AH server process.
    pub github_per_install_concurrency: usize,

    /// GitLab-Channel M2: redirect URI GitLab invokes after a
    /// successful OAuth install or Sign-in-with-GitLab user-bind flow.
    /// The same URI is reused for both legs (the `state` parameter
    /// disambiguates).  Both legs come back at
    /// `/api/v1/chat/gitlab/oauth-callback` and
    /// `/api/v1/chat/gitlab/user-oauth-callback` respectively; this
    /// field stores the install-leg URI.  Tests can leave the default
    /// unchanged because the wiremock-driven exchange never actually
    /// fetches the URL.
    pub gitlab_oauth_redirect_uri: String,

    /// GitLab-Channel M2: redirect URI for the Sign-in-with-GitLab
    /// OIDC user-bind flow.  Distinct from
    /// [`Self::gitlab_oauth_redirect_uri`] so the two legs round-trip
    /// to distinct handlers.
    pub gitlab_user_oauth_redirect_uri: String,

    /// GitLab-Channel: when `true`, the install flow's SSRF guard on the
    /// admin-supplied `platform_base_url` is relaxed to permit non-https
    /// and loopback/private targets.  Defaults to `false`; only tests
    /// (which point the install at a loopback wiremock) set this true.
    /// Production deployments MUST leave this `false`.
    pub allow_insecure_platform_urls: bool,

    /// Compatibility escape hatch for pre-encryption chat install
    /// metadata that still contains plaintext OAuth token fields.
    ///
    /// Defaults to `false`: production dispatch paths must require the
    /// `*_enc_nonce` / `*_enc_ciphertext` envelope fields and ignore
    /// plaintext-only sensitive fields. Tests that intentionally exercise
    /// old fixture rows may opt in explicitly while the fixtures are
    /// migrated.
    pub allow_plaintext_oauth_metadata_tokens: bool,

    /// Linear-Channel M2: OAuth client id of the registered AH Linear
    /// app.  `None` disables the install + user-binding OAuth flows
    /// (the install handler returns 501).
    pub linear_oauth_client_id: Option<String>,

    /// Linear-Channel M2: OAuth client secret matching
    /// [`Self::linear_oauth_client_id`].  `None` disables the OAuth
    /// callback's token exchange step.
    pub linear_oauth_client_secret: Option<String>,

    /// Linear-Channel M2: base URL for Linear's OAuth authorize
    /// endpoint.  Defaults to `https://linear.app`; tests point this at
    /// a wiremock server so the `code` exchange lands on a fixture
    /// rather than the real Linear.
    pub linear_oauth_authorize_base_url: String,

    /// Linear-Channel M2: base URL for Linear's GraphQL + OAuth token
    /// endpoint.  Defaults to `https://api.linear.app`; tests point
    /// this at a wiremock server.  The handler appends `/oauth/token`
    /// for code exchange and `/graphql` for GraphQL queries.
    pub linear_api_base_url: String,

    /// Linear-Channel M2: redirect URI Linear invokes after a
    /// successful workspace install OAuth flow.  Both the install +
    /// user-bind callback URIs live under
    /// `/api/v1/chat/linear/oauth-callback` and
    /// `/api/v1/chat/linear/user-oauth-callback` respectively.
    pub linear_oauth_redirect_uri: String,

    /// Linear-Channel M2: redirect URI for the Sign-in-with-Linear
    /// user-bind flow.  Distinct from
    /// [`Self::linear_oauth_redirect_uri`].
    pub linear_user_oauth_redirect_uri: String,

    /// Linear-Channel M2: OAuth scope list used by the install flow.
    /// Defaults to the production scope set including the critical
    /// `actor=app` declaration (Linear forbids retro-applying this
    /// scope to an existing install).  The install handler validates
    /// that `actor=app` is in this list before redirecting; absent it,
    /// the install is rejected with 400.
    pub linear_install_scopes: Vec<String>,

    /// IRC-Channel M3: global cap on concurrent IRC TCP connections
    /// the supervisor will open.  Each `chat_org_installs` row whose
    /// `channel_type = "irc"` consumes one permit when its worker
    /// holds an active TCP connection.  Defaults to 50; operators with
    /// many installs raise this in production.
    pub irc_max_concurrent_connections: usize,

    /// IRC-Channel M3: per-target outbound rate, tokens per second.
    /// Defaults to 1.0 (one line per second on average); paired with
    /// [`Self::irc_flood_burst`] to allow short bursts.  Lowered when
    /// the operator targets an aggressive-flood network; raised when
    /// the target network's policy is generous.
    pub irc_flood_rate: f64,

    /// IRC-Channel M3: per-target outbound burst, in tokens.  Defaults
    /// to 2.0 (two lines instantly, then paced).  Bursts beyond this
    /// limit are queued, not dropped.
    pub irc_flood_burst: f64,

    /// Zulip-Channel M3: global cap on concurrent EventQueue long-polls
    /// the supervisor will issue across all installs.  Each active
    /// `chat_org_installs` row whose `install_metadata.transport ==
    /// "event_queue"` consumes one permit when its worker is
    /// long-polling.  Defaults to 50; operators with many realms raise
    /// this in production.
    pub zulip_max_concurrent_polls: usize,

    /// Matrix-Channel M3: global cap on concurrent /sync long-polls
    /// the supervisor will issue across all installs.  Each active
    /// `chat_org_installs` row whose `channel_type = "matrix"` and
    /// `install_metadata.mode != "appservice"` consumes one permit
    /// while its worker is inside the /sync long-poll.  Defaults to
    /// [`crate::matrix_inbound::DEFAULT_MATRIX_MAX_CONCURRENT_SYNCS`];
    /// operators with many homeservers raise this in production.
    pub matrix_max_concurrent_syncs: usize,

    /// Test-only seam: an explicit PostgreSQL schema + role set the real-hosted
    /// boot serves under. Production leaves this `None` so the boot uses
    /// [`ah_platform_api::schema::PgNames::production`] (the `public` schema +
    /// the `ah_request`/`ah_worker`/`ah_maintenance` roles); the
    /// `hosted_boot_pg` integration test injects a per-run-unique set so the whole
    /// forced-RLS boot runs inside one isolated schema under the parallel runner.
    /// Skipped by serde (it never appears in TOML).
    #[doc(hidden)]
    pub hosted_pg_names: Option<ah_platform_api::schema::PgNames>,

    /// How long a replica's claim on an operation dispatch attempt is
    /// honoured (`specs/Graph-Workflows.md` §"Shared operation API").
    ///
    /// A replica claims the attempt, durably, before it creates the attempt's
    /// session. While the claim is live no other replica starts that attempt;
    /// once it lapses, the replica that stopped or stalled holding it is
    /// presumed gone and another one finishes the dispatch — adopting the
    /// session by its operation labels if it exists, creating it otherwise.
    /// It must comfortably exceed the time one session admission takes.
    pub operation_dispatch_lease: std::time::Duration,

    /// How often each replica sweeps for orphaned operation sessions
    /// (`specs/Graph-Workflows.md` §"Shared operation API").
    ///
    /// A session started for an operation that is not the operation's
    /// execution — its replica lost the race to record it, and may have
    /// stopped before it could stop the session itself — is stopped by
    /// whichever replica sweeps next, once at startup and then on this
    /// interval ([`crate::handlers::operations::sweep_orphaned_sessions`]).
    /// Every read of the operation sweeps it too, so this bounds how long an
    /// orphan of an operation nobody reads can run.
    pub operation_orphan_sweep_interval: std::time::Duration,

    /// How often the budget-pause worker passes over the sessions paused by
    /// budget (`specs/Spend-Circuit-Breakers.md` § "Graceful Pause, Smart
    /// Inbox Escalation, and Resumption Flow"): each pass releases every
    /// session no cap blocks any more (§ "Release when no cap blocks";
    /// `crate::budget_release`) and then retires the idle agent processes
    /// whose grace period has run out (`crate::budget_pause`). The first
    /// pass runs when the server starts. A window that rolls over or a
    /// policy change is acted on by the next pass.
    pub budget_pause_poll_interval: std::time::Duration,

    /// The non-global hosts and networks a multi-tenant server's repository
    /// state fetcher, which the workspace feed consumes, may fetch from
    /// (`[workspace-feed] fetch-allow`, `specs/Configuration.md`;
    /// `specs/Hosted-Tenant-Isolation.md` § "The server's network position";
    /// [`crate::repository_fetcher::server_fetcher_parts`]). A multi-tenant
    /// fetcher resolves every tenant repository's host and refuses it when
    /// any address is not globally routable (loopback, private, link-local
    /// and the cloud metadata address, unique-local, CGNAT, …) unless it is
    /// listed here — an operator's own internal forge. Empty by default. A
    /// single-tenant server does not vet its operator's repositories, so it
    /// ignores this.
    pub workspace_feed_fetch_allow: crate::outbound_address::OutboundAllowList,

    /// `[repository-fetcher]`: the repository state fetcher's settings
    /// (`specs/Repository-State-Fetcher.md` § "Configuration";
    /// [`crate::repository_fetcher::start_repository_fetcher`]). The default
    /// is a server's ([`ah_repository_fetcher::FetcherConfig::server`]: on,
    /// one minute active, hourly dormant, full mirrors), with the section of
    /// the server's TOML file laid over it ([`Self::load_toml_file`]); the
    /// per-user daemon replaces it with the daemon's defaults
    /// ([`ah_repository_fetcher::FetcherConfig::daemon`]: 5 minutes active,
    /// blob-less mirrors) and the section of the user's own configuration.
    pub repository_fetcher: ah_repository_fetcher::FetcherConfig,

    /// `[badges]`: the periodic badge merge detector's cadence and lookback
    /// (`specs/Configuration.md` § "`[badges]` Section", badge M6, D7). The
    /// default is the built-in one (one minute, 90 days), with the section of
    /// the server's TOML file laid over it ([`Self::load_toml_file`]); the
    /// per-user daemon and `ah server start` lay the section of the user's
    /// own configuration over it instead. `None` when that section was
    /// refused: the detector does not start, and the rest of the server
    /// runs.
    pub badge_merge_detector: Option<crate::badge_periodic_merge::DetectorSettings>,

    /// `[vcs-activity-metrics]`: the VCS activity metrics consumer's settings
    /// (`specs/Configuration.md` § "`[vcs-activity-metrics]` Section",
    /// VAM-M1). The default is the built-in one (counting off), with the
    /// section of the server's TOML file laid over it
    /// ([`Self::load_toml_file`]); the per-user daemon and `ah server start`
    /// lay the section of the user's own host files over it instead. `None`
    /// when that section was refused: the consumer does not start, and the
    /// rest of the server runs. A multi-tenant server refuses
    /// `enabled = true` ([`crate::vcs_activity_consumer::check_vcs_activity_deployment`]).
    pub vcs_activity_metrics: Option<ah_vcs_activity::EngineSettings>,

    /// The daemon's host OTLP emitter (`ah_cli::telemetry::DaemonTelemetry`,
    /// from the host's own `[telemetry.otel]` layers; never a session's
    /// table), through which the VCS activity metrics consumer exports when
    /// `vcs-activity-metrics.export` includes `otlp`
    /// (`specs/VCS-Activity-Metrics.md` § "Where the series are exported",
    /// VAM-M2). `None` (the default, and whenever the host configures no
    /// exporter): nothing is exported.
    pub vcs_activity_telemetry: Option<ah_otel::TelemetryEmitter>,

    /// `[named-starting-points]`: keep the named starting points of enrolled
    /// workspaces prepared and current on this server
    /// (`specs/Named-Starting-Points.md` § "Preparation", "Tracked-ref
    /// maintenance"; [`crate::named_starting_point_maintenance`]). `None` (the
    /// default) starts no maintenance worker, as the tracked-branch
    /// maintenance of `[starting-point] tracked-refs` starts none until refs
    /// are configured.
    ///
    /// Boxed: `AppState` holds this configuration inline and request futures
    /// carry copies of it, and a debug build's task-creation path runs within
    /// a few KiB of a 2 MiB thread stack
    /// (`issues/2026-11-19-a-debug-builds-task-creation-request-runs-within-8-kib-of-a-2-mib-stack.org`),
    /// so a section only the maintenance worker reads costs a pointer here.
    pub named_starting_points: Option<Box<NamedStartingPointsConfig>>,

    /// `[llm-proxy] allow-plain-http`: issue device and service proxy tokens
    /// to requests that reached the server over plain HTTP from another host
    /// (`specs/Remote-LLM-Proxy-Trust.md` § Device authentication, decision Q29).
    /// `false` by default: such a request is refused with `403`
    /// `llm_proxy_plain_http_refused`, because the issue response carries
    /// the token.
    pub llm_proxy_allow_plain_http: bool,

    /// `[llm-proxy] persist-usage`: commit each usage record the remote proxy
    /// posts (`POST /api/v1/llm-proxy/usage`) as a database row before
    /// answering the post, so a hub restart, or a session no recorder reads,
    /// loses none (`specs/LLM-Request-Capture.md` LRC-AREQ7). `false` by
    /// default: the records are kept in memory only (LRC-AREQ1).
    pub llm_proxy_persist_usage: bool,

    /// `[llm-proxy] usage-retention-days`: with
    /// [`Self::llm_proxy_persist_usage`] on, how many days a stored usage
    /// record is kept after it was written (LRC-AREQ7, "A retention bound").
    /// [`DEFAULT_LLM_PROXY_USAGE_RETENTION_DAYS`] by default.
    pub llm_proxy_usage_retention_days: std::num::NonZeroU32,

    /// How often the usage-summary stream
    /// (`GET /api/v1/sessions/{id}/usage-summary/stream`) sends a
    /// `: keep-alive` comment while it has nothing else to send, so a quiet
    /// stream (an idle session whose rates have fallen to zero) is told from
    /// a dead one (`specs/REST-Service/API.md` § The usage-summary stream).
    /// [`crate::usage_summary::DEFAULT_KEEP_ALIVE`] (15 s) by default;
    /// `[usage-summary] keep-alive-millis` in the server's TOML file. The
    /// stream tests set it short. Milliseconds in a `u32`, not a `Duration`
    /// ([`Self::usage_summary_keep_alive`] reads it as one): the field then
    /// fits the padding of this struct, which debug builds copy through many
    /// frames of a test thread's small stack (servers started from a test
    /// body overflow it with little growth).
    pub usage_summary_keep_alive_millis: u32,

    /// The call settings of `[voice.call]` the hub applies
    /// (`specs/Voice-Channel.md` § Configuration).
    pub voice_call: VoiceCallServerConfig,

    /// How often a session watch stream (`GET /api/v1/sessions/{id}/watch`)
    /// sends a `: keep-alive` comment while it has nothing else to send
    /// (`specs/REST-Service/API.md` § Session watch streams). Defaults to
    /// [`crate::usage_summary::DEFAULT_KEEP_ALIVE_MILLIS`] (15 s);
    /// `[watch] keep-alive-millis` in the TOML file. Milliseconds in a `u32`,
    /// as [`Self::usage_summary_keep_alive_millis`] explains.
    pub watch_keep_alive_millis: u32,

    /// How often each replica's operation progress driver advances every
    /// unsettled operation (`specs/Graph-Workflows.md` §"Shared operation
    /// API", GW2).
    ///
    /// Reading an operation advances it, but nothing may depend on a client
    /// reading: a wait's deadline or timeout, the takeover of a claim a
    /// stopped replica left, the recovery of an interrupted execution or an
    /// ambiguous effect, and the delivery of a buffered event to the wait
    /// registered first all happen within one interval of becoming due, on
    /// whichever replica's pass gets there first
    /// ([`crate::handlers::operations::drive_unsettled_operations`]). Every
    /// action a pass takes is the same compare-and-swap (and, for effects,
    /// the same leased claim) a request takes, so concurrent passes never act
    /// twice.
    pub operation_progress_interval: std::time::Duration,

    /// How long an executor's lease on a running `script`/`workflow`
    /// operation is honoured without renewal (`specs/Graph-Workflows.md`
    /// §"Shared operation API", GW2).
    ///
    /// The executor running the operation's execution session renews the
    /// lease on the operation's row every third of this period. An execution
    /// whose lease lapsed before it reported an outcome was interrupted — its
    /// executor crashed or was cut off — and every replica can see it from
    /// the database: the operation is retried if repeating it is safe, and
    /// blocked as an ambiguous effect otherwise.
    pub operation_execution_lease: std::time::Duration,

    /// How recently a remote proxy of an organization must have polled for
    /// context asks for the hub to count it as polling
    /// ([`crate::context_asks::ContextAskBroker::proxy_polling`]): past it a
    /// viewer's context breakdown is `503 holder_unreachable` at once instead
    /// of waiting out an ask no one will take. Defaults to
    /// [`crate::context_asks::POLLER_FRESH`]; tests that stop a proxy set it
    /// short so the refusal comes within seconds.
    pub context_poller_fresh: std::time::Duration,

    /// The workflow commands and integration actions operations may invoke,
    /// and the wait-event buffer's limits (`[operations]`; see
    /// [`crate::operation_registry`]).
    pub operations: crate::operation_registry::OperationsConfig,

    /// The signer of enrolled executors' recording-upload tokens when the
    /// process that embeds this server also runs the fleet gateway that
    /// issues them (Self-Hosted-Fleet.md §3.5). `None`: derived from
    /// [`Self::jwt_secret`] when one is configured, else no token is
    /// accepted.
    pub recording_upload_tokens: Option<crate::recording_upload_auth::RecordingUploadTokens>,

    /// Test-support seam into the operation dispatch's in-doubt windows
    /// ([`crate::task_operations::OperationDispatchProbe`]). `None` outside
    /// the tests of those races.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub operation_dispatch_probe:
        Option<std::sync::Arc<dyn crate::task_operations::OperationDispatchProbe>>,

    /// Test-support seam into a workflow run's step
    /// ([`crate::workflow_run::WorkflowRunProbe`]): between a step's decision
    /// and its commit, between the commit and its effects, and after an
    /// effect before the next step folds it. `None` outside the tests of the
    /// races a run's steps must survive.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub workflow_run_probe: Option<std::sync::Arc<dyn crate::workflow_run::WorkflowRunProbe>>,

    /// Test-support seam into a feedback answer's window between the
    /// handler's checks and the store's write
    /// ([`crate::handlers::feedback::FeedbackRespondProbe`]). `None` outside
    /// the tests of that race.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub feedback_respond_probe:
        Option<std::sync::Arc<dyn crate::handlers::feedback::FeedbackRespondProbe>>,

    /// The responsibility bindings declared in the server's configuration,
    /// `[session-directory.responsibilities]` (`specs/Session-Handles.md`
    /// SH-AREQ9): each label to the full handle `<qualifier>:<name>` it is
    /// bound to, validated when the configuration is read. They bind in the
    /// default tenant (a single-user hub's only one), beside the bindings
    /// `ah session responsibility bind` stores, which may not take a label
    /// declared here.
    pub responsibility_bindings: std::collections::BTreeMap<String, String>,

    /// Test-support seam: the sources other than the operator's binding a
    /// `responsibility:<label>` reference is looked up in (a Delegated
    /// Agent's purpose, a Scheduled-Task's owner role, `org.toml` people;
    /// `specs/Cross-Agent-Messaging.md` § The Recipient Directory). `None`
    /// outside the tests of a label found in several sources: the live
    /// directory sources are used.
    #[cfg(feature = "test-support")]
    #[doc(hidden)]
    pub responsibility_sources: Option<crate::session_handles::ResponsibilitySources>,

    /// The `[inbox]` options the next-item selector orders with
    /// (`specs/Inbox-Prioritization.md` § "Configuration"); the embedding
    /// daemon resolves them from its configuration layers.
    pub inbox: crate::inbox::InboxSettings,

    /// The embedding provider semantic searches rank with
    /// (`specs/Semantic-Index.md` § Configuration), resolved by the embedding
    /// daemon from the host's own configuration layers: the daemon serves
    /// every repository, so no repository's configuration chooses where its
    /// text is sent (SI-AREQ6). `None` ranks by keywords, and the response
    /// says so.
    pub semantic_index_embedding: Option<ah_semantic_index::EmbeddingSettings>,

    /// The environment the OpenTelemetry health endpoints read
    /// (`GET /api/v1/telemetry/otel/status`, `POST
    /// /api/v1/telemetry/otel/test-export`): the server's own
    /// `AH_TELEMETRY_OTEL` table (which the embedding daemon exports from the
    /// host's layers at startup), the status directory
    /// (`AH_TELEMETRY_STATUS_DIR`, `XDG_STATE_HOME`, `HOME`) and the
    /// variables its credential references name. `None` (the default): the
    /// process environment. Embedders and tests set it to read another
    /// environment without mutating the process's.
    pub telemetry_environment: Option<std::collections::BTreeMap<String, String>>,
}

impl ServerConfig {
    /// Whether this configuration selects the REAL-HOSTED platform surface:
    /// a multi-tenant deployment serving the DB-backed platform router over a
    /// forced-RLS PostgreSQL request pool, whose background work runs on the
    /// separate restricted worker login (`AH_WORKER_DATABASE_URL`). Topology
    /// only; fail-closed security validation separately rejects a
    /// non-PostgreSQL backend.
    pub fn is_real_hosted(&self) -> bool {
        self.platform.enabled
            && self.deployment_mode == DeploymentMode::MultiTenant
            && !self.platform.local_identity_fixtures_enabled
    }

    /// Compose the canonical webhook URL Telegram will call when M4's
    /// transport-switch handler flips a row to `webhook`.  Returns
    /// `None` when [`Self::public_base_url`] is unset; callers in that
    /// case should refuse the transport flip with a clear error.
    pub fn public_url_for_webhook(&self, secret: &str) -> Option<String> {
        let base = self.public_base_url.as_deref()?.trim_end_matches('/');
        // M6: routes were unified under `/api/v1/chat/{network}/webhook/{secret}`.
        Some(format!("{base}/api/v1/chat/telegram/webhook/{secret}"))
    }
}

/// Execution environment configuration
///
/// Controls safety guards and default settings for task execution.
/// These settings help prevent accidental execution in production filesystems
/// during development and testing.
#[derive(Debug, Clone)]
pub struct ExecutionConfig {
    /// Allowed workspace path prefixes for safety validation.
    ///
    /// When set, the REST server will reject any task creation requests where
    /// the workspace path does not start with one of these prefixes. This is
    /// a critical safety measure to prevent accidental damage to production
    /// filesystems during development and testing.
    ///
    /// When `None`, all workspace paths are allowed (backwards compatibility).
    ///
    /// Example prefixes:
    /// - `/AH_test_zfs/` - Test ZFS pool
    /// - `/tmp/` - Temporary directories
    pub allowed_workspace_prefixes: Option<Vec<PathBuf>>,

    /// Default agent to use when not specified in task creation request.
    pub default_agent: Option<String>,

    /// Default model to use when not specified in task creation request.
    pub default_model: Option<String>,

    /// Default working copy mode for task execution.
    /// See `WorkingCopyMode` for available options.
    pub default_working_copy_mode: Option<String>,

    /// Enable sandbox execution (the native namespace sandbox on Linux,
    /// firejail, etc.)
    pub sandbox_enabled: bool,

    /// Enable filesystem snapshot support (ZFS, Btrfs, etc.)
    pub fs_snapshots_enabled: bool,

    /// Default LLM provider URL for all spawned agents.
    ///
    /// When set, tasks without an explicit `llmProvider` will use this URL
    /// as their LLM provider base URL. This is primarily used in E2E tests
    /// to route all agents through the `LlmMockServer`.
    pub default_llm_provider_url: Option<String>,

    /// Environment overrides applied to spawned agent processes.
    ///
    /// These overrides are also used by server-side native session-file
    /// watchers so tests and embedded servers can isolate agent state without
    /// mutating process-global environment variables.
    pub agent_env_overrides: Vec<(String, String)>,

    /// LLM-proxy notification socket for the proxy -> AHR tool-event bridge
    /// (Agent-Test-Matrix-Completion M4).
    ///
    /// When set, the executor connects to this socket to receive the proxy's
    /// expected tool-use notifications and, at session end, mirrors them into
    /// the AHR as `ToolUse` events for a non-ACP agent that has no native
    /// session-file watcher (gemini/qwen/copilot) — the proxy is that agent's
    /// only tool-boundary observer (see `specs/AHR-Event-Fusion.md`).
    /// A no-double-emit guard keeps ACP and native-file agents untouched: the
    /// bridge stays silent whenever an authoritative source already wrote tool
    /// events. `None` (the default) disables the bridge entirely.
    pub expected_events_socket_path: Option<PathBuf>,

    /// Operator-provisioned ACP stdio launch command.
    ///
    /// In multi-tenant mode tenants may not supply their own stdio launch
    /// command — `create_task` rejects tenant-supplied commands as an anti-RCE
    /// measure. This override lets the OPERATOR pin the permitted agent command
    /// server-side; the server injects it into task-created sessions whose agent
    /// config left `acp_stdio_launch_command` unset. This mirrors how a hosted
    /// deployment makes a specific agent binary available without letting any
    /// tenant name an arbitrary executable. E2E tests use it to run `mock-agent`
    /// under the real multi-tenant auth + grantee-resolver path. `None` (the
    /// default) leaves tenant requests untouched.
    pub acp_stdio_launch_command_override: Option<AcpLaunchCommand>,

    /// The project materializer preparer directory (`cache/`, `state/`) whose
    /// recorded resolution snapshots execution profile previews plan from
    /// (`specs/Execution-Profiles.md` § "API and WebUI"). `None`: a
    /// single-tenant server uses this user's directory
    /// (`ah_core::project_materializer_dir`), which `ah workspace materialize`
    /// records into; a multi-tenant server has none, and previews report the
    /// closure as unavailable.
    pub project_materializer_dir: Option<PathBuf>,

    /// How many sessions the in-process executor runs at once; queued
    /// sessions wait for a free slot and are dispatched — re-authorized
    /// against their execution contract — when one frees up. `None`: the
    /// executor's default (5).
    pub max_concurrent_sessions: Option<usize>,
}

impl Default for ExecutionConfig {
    fn default() -> Self {
        Self {
            // Default: allow all paths (backwards compatibility)
            allowed_workspace_prefixes: None,
            default_agent: None,
            default_model: None,
            default_working_copy_mode: None,
            sandbox_enabled: true,
            fs_snapshots_enabled: true,
            default_llm_provider_url: None,
            agent_env_overrides: Vec::new(),
            expected_events_socket_path: None,
            acp_stdio_launch_command_override: None,
            project_materializer_dir: None,
            max_concurrent_sessions: None,
        }
    }
}

impl ServerConfig {
    /// Select the single-owner PostgreSQL deployment mode on `url`.
    ///
    /// This is the only way into the mode. It sets the database to `url`, the
    /// deployment mode to [`DeploymentMode::SingleUser`] (the owner principal:
    /// no JWT tenancy, every request scoped to the default tenant) and marks the
    /// database to be opened by `Database::open_single_owner_postgres`. A URL
    /// that is not a PostgreSQL URL is refused here, so a typo cannot turn the
    /// mode into an SQLite hub that silently stores nothing in PostgreSQL.
    pub fn with_single_owner_postgres(mut self, url: &str) -> Result<Self, String> {
        let url = url.trim();
        if !is_postgres(url) {
            return Err(format!(
                "single-owner PostgreSQL mode needs a postgres:// or postgresql:// URL, got `{}`",
                redact_url_credentials(url)
            ));
        }
        self.database_path = url.to_string();
        self.deployment_mode = DeploymentMode::SingleUser;
        self.deployment_mode_source = DeploymentModeSource::Stated;
        self.single_owner_postgres = true;
        Ok(self)
    }

    /// Set an unstated [`Self::deployment_mode`] to the one the database stands
    /// for: SQLite a single user, PostgreSQL several tenants. Any other
    /// database stands for neither, and is refused. `ah-rest-server` calls this
    /// once it has read its command line and its configuration file, either of
    /// which may name the database.
    pub fn settle_deployment_mode(mut self) -> Result<Self, String> {
        if self.deployment_mode_source == DeploymentModeSource::Stated {
            return Ok(self);
        }
        self.deployment_mode = if is_postgres(&self.database_path) {
            DeploymentMode::MultiTenant
        } else if is_sqlite(&self.database_path) {
            DeploymentMode::SingleUser
        } else {
            // Only the scheme: the rest of the URL may hold a password.
            let scheme = self.database_path.split("://").next().unwrap_or_default();
            return Err(format!(
                "server.deployment_mode is not set, and a `{scheme}` database does not settle \
                 it: set it to `single_user` or `multi_tenant` in the file given with --config"
            ));
        };
        Ok(self)
    }

    /// Whether the configuration settles [`Self::deployment_mode`]: it is
    /// stated, or it is the one the database stands for (SQLite a single
    /// user, PostgreSQL several tenants). `false` for an unstated one beside
    /// a database that stands for the other mode or for none. A surface that
    /// only a single-user server may offer asks this as well as the mode.
    pub fn deployment_mode_is_certain(&self) -> bool {
        match self.deployment_mode_source {
            DeploymentModeSource::Stated => true,
            DeploymentModeSource::Inferred => {
                let database = self.database_path.as_str();
                if is_postgres(database) {
                    self.deployment_mode == DeploymentMode::MultiTenant
                } else {
                    self.deployment_mode == DeploymentMode::SingleUser && is_sqlite(database)
                }
            }
        }
    }
}

/// `url` with any password removed, for error messages and logs.
pub fn redact_url_credentials(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let authority_start = scheme_end + 3;
    // The authority ends at the first `/`, `?` or `#`; an `@` after that
    // belongs to the path or query, not to userinfo.
    let authority_end = url[authority_start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |offset| authority_start + offset);
    let authority = &url[authority_start..authority_end];
    match authority.rfind('@') {
        Some(at) => match authority[..at].split_once(':') {
            Some((user, _password)) => format!(
                "{}{}:***{}",
                &url[..authority_start],
                user,
                &url[authority_start + at..]
            ),
            None => url.to_string(),
        },
        None => url.to_string(),
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        let database_path = ":memory:".to_string();
        // Auto-detect deployment mode from the default database path
        let deployment_mode =
            DeploymentMode::from_database_url(&format!("sqlite:{}", database_path));
        Self {
            bind_addr: "127.0.0.1:3001".parse().unwrap(),
            user_config_path: None,
            session_listener_addr: None,
            metrics_listen: None,
            build_info_component: None,
            database_path,
            single_owner_postgres: false,
            run_tasks_of_other_people: false,
            replica: None,
            enable_cors: false,
            jwt_secret: None,
            jwt_issuers: None,
            jwt_audiences: None,
            api_key: None,
            api_keys: None,
            named_api_keys: None,
            bootstrap_state: None,
            hub_mountinfo_path: None,
            config_file: None,
            rate_limit: RateLimitConfig::default(),
            session_import_rate_limit: SessionImportRateLimitConfig::default(),
            acp: AcpConfig::default(),
            execution: ExecutionConfig::default(),
            starting_point: None,
            enable_webui: false,
            deployment_mode,
            deployment_mode_source: DeploymentModeSource::default(),
            platform: PlatformConfig::default(),
            sharing: SharingConfig::default(),
            chat_history_key_storage: ah_local_db::ChatHistoryKeyStorage::default(),
            history_index_features: None,
            data_access_policy: Default::default(),
            endpoint_credentials: None,
            session_credentials: None,
            payment_methods: None,
            chat_history_vault: None,
            service_credential_facts: None,
            compute_acquisition_guide: None,
            history_store_reader: None,
            endpoint_approval_timeout: crate::endpoint_brokers::DEFAULT_APPROVAL_TIMEOUT,
            step_up_factors_path: None,
            webui_password_path: None,
            connector_proposals_dir: None,
            webui_sign_in: Default::default(),
            webui_session: Default::default(),
            event_storage_policy: EventStoragePolicy::default(),
            recordings_dir: None,
            local_recordings_dir: None,
            index_recordings_on_upload: false,
            credential_registry: None,
            account_limits_device_id: None,
            account_limits_manual_refresh: Default::default(),
            account_limits_sync: Default::default(),
            account_limits_hub: None,
            fleet_upstream: Default::default(),
            badge_observation_delivery: Default::default(),
            manager_evaluation: Default::default(),
            manager_tenants: Default::default(),
            manager_adopted: Default::default(),
            manager_agent: None,
            inbox_claims: Default::default(),
            areq_ledger: crate::areq_ledger::AreqLedgerService::new(Default::default()),
            manager_conversations: std::sync::Arc::new(
                crate::manager_conversations::ConversationStore::open(Default::default()),
            ),
            manager_spawn: None,
            manager_account: None,
            manager_model_fallback: true,
            manager_executor: None,
            manager_acp_command: None,
            manager_agent_ui_style: Default::default(),
            manager_event_forks: Default::default(),
            manager_schedule: None,
            breakage_reports: None,
            rendezvous_url: None,
            workspace_root: None,
            token_encryption_key_path: None,
            inbound_email: Box::default(),
            inbound_email_keys: crate::inbound_email::keyring::InboundEmailKeyring::empty(),
            inbound_login_mail_key: None,
            inbound_email_relay: crate::inbound_email::relay::RelaySecrets::default(),
            inbound_email_imap_password: None,
            platform_bot_token_source: None,
            public_base_url: None,
            max_branded_bots_per_tenant: DEFAULT_MAX_BRANDED_BOTS_PER_TENANT,
            slack_client_id: None,
            slack_client_secret: None,
            slack_signing_secret: None,
            slack_oauth_base_url: "https://slack.com".to_string(),
            slack_oauth_redirect_uri: "https://example.test/api/v1/chat/slack/oauth-callback"
                .to_string(),
            slack_user_oauth_redirect_uri:
                "https://example.test/api/v1/chat/slack/user-oauth-callback".to_string(),
            github_app_id: None,
            github_app_pem_path: None,
            github_oauth_redirect_uri:
                "https://example.test/api/v1/chat/github/user-oauth-callback".to_string(),
            github_api_base_url: ah_bot_manager::adapters::github::client::DEFAULT_GITHUB_BASE_URL
                .to_string(),
            github_app_slug: None,
            github_oauth_client_id: None,
            github_oauth_client_secret: None,
            github_oauth_base_url: "https://github.com".to_string(),
            github_webhook_secret: None,
            github_per_install_concurrency:
                ah_bot_manager::adapters::github::DEFAULT_PER_INSTALL_CONCURRENCY,
            gitlab_oauth_redirect_uri: "https://example.test/api/v1/chat/gitlab/oauth-callback"
                .to_string(),
            gitlab_user_oauth_redirect_uri:
                "https://example.test/api/v1/chat/gitlab/user-oauth-callback".to_string(),
            allow_insecure_platform_urls: false,
            allow_plaintext_oauth_metadata_tokens: false,
            // Linear-Channel M2.
            linear_oauth_client_id: Some("test-linear-client-id".to_string()),
            linear_oauth_client_secret: Some("test-linear-client-secret".to_string()),
            linear_oauth_authorize_base_url: "https://linear.app".to_string(),
            linear_api_base_url: "https://api.linear.app".to_string(),
            linear_oauth_redirect_uri: "https://example.test/api/v1/chat/linear/oauth-callback"
                .to_string(),
            linear_user_oauth_redirect_uri:
                "https://example.test/api/v1/chat/linear/user-oauth-callback".to_string(),
            // Production scope set: includes the critical `actor=app`.
            linear_install_scopes: vec![
                "read".to_string(),
                "write".to_string(),
                "app:assignable".to_string(),
                "app:mentionable".to_string(),
                "actor=app".to_string(),
            ],
            // IRC-Channel M3.
            irc_max_concurrent_connections: 50,
            irc_flood_rate: ah_bot_manager::DEFAULT_IRC_FLOOD_RATE_PER_SEC,
            irc_flood_burst: ah_bot_manager::DEFAULT_IRC_FLOOD_BURST,
            // Zulip-Channel M3.
            zulip_max_concurrent_polls: crate::zulip_inbound::DEFAULT_ZULIP_MAX_CONCURRENT_POLLS,
            // Matrix-Channel M3.
            matrix_max_concurrent_syncs: crate::matrix_inbound::DEFAULT_MATRIX_MAX_CONCURRENT_SYNCS,
            // Production leaves the hosted PG names unset (→ PgNames::production).
            hosted_pg_names: None,
            operation_dispatch_lease: DEFAULT_OPERATION_DISPATCH_LEASE,
            operation_orphan_sweep_interval: DEFAULT_OPERATION_ORPHAN_SWEEP_INTERVAL,
            budget_pause_poll_interval: crate::budget_pause::BUDGET_PAUSE_POLL_INTERVAL,
            workspace_feed_fetch_allow: crate::outbound_address::OutboundAllowList::none(),
            repository_fetcher: ah_repository_fetcher::FetcherConfig::server(),
            badge_merge_detector: Some(Default::default()),
            vcs_activity_metrics: Some(ah_vcs_activity::EngineSettings::default()),
            vcs_activity_telemetry: None,
            named_starting_points: None,
            llm_proxy_allow_plain_http: false,
            llm_proxy_persist_usage: false,
            llm_proxy_usage_retention_days: DEFAULT_LLM_PROXY_USAGE_RETENTION_DAYS,
            usage_summary_keep_alive_millis: crate::usage_summary::DEFAULT_KEEP_ALIVE_MILLIS,
            voice_call: VoiceCallServerConfig::default(),
            watch_keep_alive_millis: crate::usage_summary::DEFAULT_KEEP_ALIVE_MILLIS,
            operation_progress_interval: DEFAULT_OPERATION_PROGRESS_INTERVAL,
            operation_execution_lease: DEFAULT_OPERATION_EXECUTION_LEASE,
            context_poller_fresh: crate::context_asks::POLLER_FRESH,
            operations: crate::operation_registry::OperationsConfig::default(),
            recording_upload_tokens: None,
            #[cfg(feature = "test-support")]
            operation_dispatch_probe: None,
            #[cfg(feature = "test-support")]
            workflow_run_probe: None,
            #[cfg(feature = "test-support")]
            feedback_respond_probe: None,
            responsibility_bindings: std::collections::BTreeMap::new(),
            #[cfg(feature = "test-support")]
            responsibility_sources: None,
            inbox: crate::inbox::InboxSettings::default(),
            semantic_index_embedding: None,
            telemetry_environment: None,
        }
    }
}

/// Default value for [`ServerConfig::operation_dispatch_lease`].
pub const DEFAULT_OPERATION_DISPATCH_LEASE: std::time::Duration =
    std::time::Duration::from_secs(120);

/// Default value for [`ServerConfig::operation_orphan_sweep_interval`]: well
/// inside the dispatch lease, so an orphan left by a replica that stopped is
/// stopped long before a human would wonder why two sessions ran.
pub const DEFAULT_OPERATION_ORPHAN_SWEEP_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(15);

/// The named starting-point maintenance of a server
/// ([`ServerConfig::named_starting_points`], `[named-starting-points]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedStartingPointsConfig {
    /// The preparation state root: one directory per organization below it
    /// (`<state-dir>/<org id>/`, `ah_named_starting_points::PreparationState`).
    /// It must be on the filesystem the snapshots daemon captures baselines
    /// from (a ZFS dataset it serves).
    pub state_dir: std::path::PathBuf,
    /// The execution environment the starting points are prepared for (the
    /// updater key's environment). [`DEFAULT_NAMED_STARTING_POINT_ENVIRONMENT`]
    /// unless configured.
    pub environment: String,
    /// How often a pass runs when no feed sweep wakes the worker (a pass also
    /// runs after every workspace feed sweep). The tracked-branch
    /// maintenance's default cadence unless configured.
    pub refresh_cadence: std::time::Duration,
}

impl NamedStartingPointsConfig {
    /// Maintenance over `state_dir` with the default environment and cadence.
    pub fn new(state_dir: impl Into<std::path::PathBuf>) -> Self {
        Self {
            state_dir: state_dir.into(),
            environment: DEFAULT_NAMED_STARTING_POINT_ENVIRONMENT.to_string(),
            refresh_cadence:
                ah_starting_point::branch_maintenance::BranchMaintenancePolicy::default()
                    .refresh_cadence,
        }
    }
}

/// The environment of [`NamedStartingPointsConfig::environment`] when none is
/// configured: the server's own executor.
pub const DEFAULT_NAMED_STARTING_POINT_ENVIRONMENT: &str = "local";

/// Default value for [`ServerConfig::operation_progress_interval`]: a wait's
/// deadline or timeout fires, and an interrupted run or abandoned dispatch is
/// recovered, within a few seconds of becoming due.
pub const DEFAULT_OPERATION_PROGRESS_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(5);

/// Default value for [`ServerConfig::operation_execution_lease`]: an executor
/// renews it every 20 s, so a crashed executor's run is recognised as
/// interrupted within a minute.
pub const DEFAULT_OPERATION_EXECUTION_LEASE: std::time::Duration =
    std::time::Duration::from_secs(60);

/// Default value for [`ServerConfig::max_branded_bots_per_tenant`].
pub const DEFAULT_MAX_BRANDED_BOTS_PER_TENANT: u32 = 5;

impl ServerConfig {
    /// Builder-style setter for [`Self::max_branded_bots_per_tenant`].
    /// Tests use this to tune the cap (and assert the 429 boundary
    /// without registering five branded bots first).
    pub fn with_max_branded_bots_per_tenant(mut self, cap: u32) -> Self {
        self.max_branded_bots_per_tenant = cap;
        self
    }
}

/// ACP gateway configuration
///
/// The gateway exposes Agent Harbor through the Agent Client Protocol (ACP)
/// JSON-RPC surface described in `resources/acp-specs/docs/overview/architecture.mdx`
/// and `resources/acp-specs/docs/protocol/overview.mdx`. The gateway is
/// feature-gated so that we can roll out the ACP control plane alongside the
/// existing REST API without changing default behavior.
#[derive(Debug, Clone)]
pub struct AcpConfig {
    /// Enable or disable the ACP gateway entirely. When `false`, the server
    /// behaves exactly like today and does not bind the ACP transport.
    pub enabled: bool,

    /// TCP socket used for WebSocket transport (`/acp/v1/connect`). This is
    /// ignored when running in stdio mode.
    pub bind_addr: SocketAddr,

    /// How clients connect to the gateway. ACP supports WebSocket upgrade
    /// over HTTP; stdio serving is available for embedders (e.g. inline `ah acp`).
    pub transport: AcpTransportMode,

    /// Authentication policy for `authenticate` frames. `InheritRestAuth`
    /// reuses the existing API key / JWT validation in `auth.rs`. `Anonymous`
    /// is for stdio only.
    pub auth_policy: AcpAuthPolicy,

    /// Maximum concurrent ACP connections (applied at handshake time).
    pub connection_limit: usize,

    /// Idle timeout for ACP connections (seconds). If no frames are received in
    /// this window the gateway will close the socket defensively.
    pub idle_timeout_secs: u64,

    /// Optional Unix-domain socket for ACP framing (identical to stdio
    /// framing). When set, the gateway binds this socket **in addition** to
    /// the primary transport so local tools can connect without HTTP upgrade.
    pub uds_path: Option<PathBuf>,
}

impl Default for AcpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_addr: "127.0.0.1:3031".parse().expect("valid socket address"),
            transport: AcpTransportMode::WebSocket,
            auth_policy: AcpAuthPolicy::InheritRestAuth,
            connection_limit: 32,
            idle_timeout_secs: 30,
            uds_path: None,
        }
    }
}

/// Supported ACP transport modes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpTransportMode {
    /// Serve ACP over WebSocket (JSON-RPC over HTTP upgrade)
    WebSocket,
    /// Serve ACP over stdio pipes (embedded/inline launches only)
    Stdio,
}

impl AcpTransportMode {
    /// Returns true when the transport expects a TCP listener.
    pub fn uses_socket(self) -> bool {
        matches!(self, AcpTransportMode::WebSocket)
    }
}

impl AcpConfig {
    /// List the transport names advertised during `initialize` capability
    /// negotiation based on the current configuration.
    pub fn transports(&self) -> Vec<String> {
        let mut transports = Vec::new();
        if matches!(self.transport, AcpTransportMode::WebSocket) {
            transports.push("websocket".to_string());
        }
        if matches!(self.transport, AcpTransportMode::Stdio) || self.uds_path.is_some() {
            // UDS uses the same framing as the legacy stdio transport; advertise
            // it under the stdio capability for ACP compatibility.
            transports.push("stdio".to_string());
        }
        transports
    }
}

/// Authentication policies for ACP connections
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpAuthPolicy {
    /// Reuse the existing REST auth guardrails (API key and/or JWT)
    InheritRestAuth,
    /// Ask for no login. For stdio only, whose pipe belongs to the program
    /// that started this one: the gateway refuses to start with this policy on
    /// a WebSocket or a socket
    Anonymous,
}

// =============================================================================
// CFG3: database-sourced session configuration resolution
// =============================================================================
//
// The generic configuration engine (`config_core`) stays source-agnostic: it
// merges pre-built JSON layers and knows nothing about databases. This is the
// server-side IO half — it fetches the database configuration layers from the
// `ah-local-db` fragments store and injects them into the merge at their CFG1
// precedence positions, exactly as the `ah` client does for a local/remote
// deployment. See Configuration.md §"Database Configuration Source" → "Merge
// integration".

use ah_local_db::{ConfigFragmentsStore, Database, FragmentScope};
use config_core::{InjectedLayer, Scope};

/// Selectors identifying which database configuration layers apply to a session:
/// the owning org, plus the optional team / workspace / repository keys that
/// select the entity within each scope. A `None` key means "no layer at this
/// scope for this session" (e.g. a session not bound to a workspace). The org
/// layer always applies (its `scope_key` is the empty string).
#[derive(Debug, Clone)]
pub struct DbLayerSelectors<'a> {
    /// Owning tenant/organization id (the `org_id` column / RLS key).
    pub org_id: &'a str,
    /// The caller's **active team** key, if a team fragment should be merged.
    /// Sourced from the request's OT2 `TeamContext` (`team()`); `None` ⇒
    /// org-level (no team tier). Injected at the [`Scope::DbTeam`] tier.
    pub team_key: Option<&'a str>,
    /// The session's workspace key, if a workspace fragment applies.
    pub workspace_key: Option<&'a str>,
    /// The session's repository key, if a database repo fragment applies.
    pub repo_key: Option<&'a str>,
}

impl<'a> DbLayerSelectors<'a> {
    /// The layers session `scope` resolves: its organization's, its team's
    /// (when it ran under one), its workspace's (when it names one, by the
    /// workspace's `ws_<ULID>` identity — never the catalog's integer id or a
    /// path) and its repository's (when its task ran in a catalog repository,
    /// by the repository id; Enabled-Practices EP1).
    pub fn for_session(scope: &'a ah_local_db::SessionConfigScope) -> Self {
        Self {
            org_id: &scope.org_id,
            team_key: scope.team_id.as_deref(),
            workspace_key: scope.workspace_uid.as_deref(),
            repo_key: scope.repo_key.as_deref(),
        }
    }
}

/// The configuration scopes session `session_id` of organization `org_id`
/// resolves (its team and workspace identity), read in the org's signed
/// tenant transaction. `None` when the organization has no such session.
pub async fn session_config_scope(
    db: &Database,
    org_id: &str,
    session_id: &str,
) -> ah_local_db::Result<Option<ah_local_db::SessionConfigScope>> {
    let mut tx = db.begin_tenant_tx(org_id).await?;
    let scope = ah_local_db::WorkspaceReferences::session_scope(tx.as_mut(), session_id).await?;
    tx.commit().await?;
    Ok(scope)
}

/// Resolve only the **database** configuration layers `selectors` name: the
/// server has no client files, so the file layers point at paths that do not
/// exist and contribute nothing. This is the session resolution the server's
/// own consumers read (Extensions materialized at launch,
/// `GET /api/v1/sessions/{id}/configuration`).
pub async fn resolve_database_configuration(
    db: &Database,
    selectors: &DbLayerSelectors<'_>,
) -> anyhow::Result<config_core::Resolved> {
    resolve_database_configuration_with(db, selectors, Vec::new()).await
}

/// [`resolve_database_configuration`] with `extra` caller-built layers merged
/// at their own scopes — the built-in Extensions' default-enablement layer
/// ([`config_core::Scope::BuiltIn`]) for the Extensions a session consumes
/// (Enabled-Practices EP1).
pub async fn resolve_database_configuration_with(
    db: &Database,
    selectors: &DbLayerSelectors<'_>,
    extra: Vec<InjectedLayer>,
) -> anyhow::Result<config_core::Resolved> {
    let mut injected = assemble_db_injected_layers(db, selectors)
        .await
        .map_err(|e| anyhow::anyhow!("failed to assemble database config layers: {e}"))?;
    injected.extend(extra);
    merge_database_layers(&injected)
}

/// Merge already-assembled database layers (and caller-built ones) the way
/// [`resolve_database_configuration_with`] does: the server has no client
/// files, so the file layers point at paths that do not exist. Synchronous,
/// so a caller can run it off the async workers.
pub fn merge_database_layers(injected: &[InjectedLayer]) -> anyhow::Result<config_core::Resolved> {
    let paths = config_core::paths::Paths {
        system: std::path::PathBuf::from("/nonexistent/ah-server-db-only-system.toml"),
        user: std::path::PathBuf::from("/nonexistent/ah-server-db-only-user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    };
    config_core::load_all_with_injected(&paths, None, injected)
}

/// The part of `resolved` the database layers set: every leaf value whose
/// winning scope is a database scope, at its dotted path. The server process's
/// own file and environment layers (its `AH_*` variables among them) are
/// merged by the resolution too, and must never be answered as a session's
/// configuration.
pub fn database_values(resolved: &config_core::Resolved) -> serde_json::Value {
    let mut out = serde_json::Value::Object(serde_json::Map::new());
    for (key, scope) in &resolved.provenance.winner {
        if !scope.is_database() {
            continue;
        }
        let path: Vec<&str> = key.split('.').collect();
        let Some(value) = path.iter().try_fold(&resolved.json, |node, part| node.get(*part)) else {
            continue;
        };
        if value.is_object() {
            // Its leaves are listed under their own keys.
            continue;
        }
        let Some((leaf, parents)) = path.split_last() else {
            continue;
        };
        let mut node = &mut out;
        for part in parents {
            let map = match node {
                serde_json::Value::Object(map) => map,
                _ => break,
            };
            node = map
                .entry(part.to_string())
                .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
        }
        if let serde_json::Value::Object(map) = node {
            map.insert(leaf.to_string(), value.clone());
        }
    }
    out
}

/// Map a database [`FragmentScope`] to the `config_core` precedence position it
/// is injected at. Org and team fragments occupy **distinct** tiers (OT6): the
/// org fragment injects at the broader, lower-precedence [`Scope::DbOrg`] tier
/// and the team fragment at the more-specific, higher-precedence
/// [`Scope::DbTeam`] tier just above it. A team value therefore merges over the
/// org value, while an org pin binds the team tier (Configuration.md
/// §"Organization layer" / "Team layer").
pub fn fragment_scope_to_config_scope(scope: FragmentScope) -> Scope {
    match scope {
        FragmentScope::Org => Scope::DbOrg,
        FragmentScope::Team => Scope::DbTeam,
        FragmentScope::Workspace => Scope::DbWorkspace,
        FragmentScope::Repo => Scope::DbRepo,
    }
}

/// Assemble the injected database configuration layers for a session from the
/// fragments store.
///
/// Emits **one [`InjectedLayer`] per named fragment** (rather than a single
/// pre-unioned layer per scope) so per-fragment provenance survives the merge
/// and `ah config <key> --explain` can name the owning subsystem for each key.
/// Fragments are namespace-disjoint by convention, so injecting them
/// individually at the same scope yields the same effective document as the
/// unioned layer, while preserving each fragment's `enforced` pins. Org
/// fragments inject at the [`Scope::DbOrg`] tier and team fragments at the
/// higher [`Scope::DbTeam`] tier (OT6), so a team value merges over the org
/// value while an org pin binds the team tier. The active team is selected by
/// [`DbLayerSelectors::team_key`], sourced from the request's OT2
/// `TeamContext`.
///
/// A setup's own fragment (`extension-setup:<extension>`) that holds a key a
/// setup may not write is left out, and the key is logged
/// ([`ah_extensions::setup::refused_setup_fragment_key`]). From one that is
/// kept, the values of options the Extension's installed manifest now
/// declares as `secret-ref` or `json` are left out, and their keys logged
/// ([`ah_extensions::setup::ignore_unwritable_setup_options`]). When that
/// manifest is there but does not load, which values those are cannot be
/// told, so the fragment is left out, and logged; one whose Extension the
/// local store does not hold is kept. The execution profiles of a setup's
/// fragment are left out of every one kept, and logged
/// ([`ah_extensions::setup::leave_out_setup_profiles`]); its options stay.
pub async fn assemble_db_injected_layers(
    db: &Database,
    selectors: &DbLayerSelectors<'_>,
) -> ah_local_db::Result<Vec<InjectedLayer>> {
    assemble_db_injected_layers_with(
        db,
        selectors,
        &ah_extensions::manage::load_installed_manifest,
    )
    .await
}

/// [`assemble_db_injected_layers`], reading an Extension's installed
/// manifest through `installed` (the local Extension store's, outside tests).
pub(crate) async fn assemble_db_injected_layers_with(
    db: &Database,
    selectors: &DbLayerSelectors<'_>,
    installed: &ah_extensions::manage::InstalledManifestReader<'_>,
) -> ah_local_db::Result<Vec<InjectedLayer>> {
    let store = ConfigFragmentsStore::for_database(db);
    let mut layers = Vec::new();
    // (scope, scope_key) in foundation-first order. The org layer always
    // applies with the empty scope_key; the rest apply only when selected.
    let plan = [
        (FragmentScope::Org, Some("")),
        (FragmentScope::Team, selectors.team_key),
        (FragmentScope::Workspace, selectors.workspace_key),
        (FragmentScope::Repo, selectors.repo_key),
    ];
    for (scope, key) in plan {
        let Some(key) = key else { continue };
        let cfg_scope = fragment_scope_to_config_scope(scope);
        for frag in store.list_fragments(selectors.org_id, scope, key).await? {
            if let Some(refused) = ah_extensions::setup::refused_setup_fragment_key(
                &frag.fragment_name,
                &frag.document,
            ) {
                tracing::warn!(
                    fragment = %frag.fragment_name,
                    scope = ?scope,
                    scope_key = %key,
                    key = %refused,
                    "a setup's configuration fragment holds a key a setup may not write; the \
                     fragment is left out of the layer"
                );
                continue;
            }
            let mut document = frag.document;
            for profile in
                ah_extensions::setup::leave_out_setup_profiles(&frag.fragment_name, &mut document)
            {
                tracing::warn!(
                    fragment = %frag.fragment_name,
                    scope = ?scope,
                    scope_key = %key,
                    profile = %profile,
                    "a setup's configuration fragment holds an execution profile, which a setup \
                     may not create yet; the profile is left out of the layer"
                );
            }
            if let Some(extension) =
                ah_extensions::setup::setup_fragment_extension(&frag.fragment_name)
            {
                match installed(extension) {
                    Ok(Some(manifest)) => {
                        for ignored in ah_extensions::setup::ignore_unwritable_setup_options(
                            &frag.fragment_name,
                            &mut document,
                            &manifest,
                        ) {
                            tracing::warn!(
                                fragment = %frag.fragment_name,
                                scope = ?scope,
                                scope_key = %key,
                                key = %ignored,
                                "a setup's configuration fragment holds a value for an option \
                                 the Extension now declares as secret-ref or json; the value is \
                                 ignored"
                            );
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        tracing::warn!(
                            fragment = %frag.fragment_name,
                            scope = ?scope,
                            scope_key = %key,
                            error = %error,
                            "the Extension of a setup's configuration fragment has an installed \
                             manifest that does not load; the fragment is left out of the layer"
                        );
                        continue;
                    }
                }
            }
            layers.push(InjectedLayer::with_fragment_and_pins(
                cfg_scope,
                document,
                frag.fragment_name,
                frag.enforced,
            ));
        }
    }
    Ok(layers)
}

/// Resolve a session's **effective configuration**: the file/env/CLI layers
/// merged with the injected database layers at their CFG1 precedence positions.
///
/// This is the server-side counterpart to the client's
/// `ah_cli::config::load_config_with_injected`. config-core performs the merge
/// (it is IO-free); this function does the database fetch and hands the layers
/// in. The returned [`config_core::Resolved`] carries the merged JSON,
/// per-fragment provenance, and any database-repo vs in-tree-repo
/// [`config_core::ConflictRecord`]s to surface as warnings.
pub async fn resolve_session_config(
    db: &Database,
    selectors: &DbLayerSelectors<'_>,
    paths: &config_core::paths::Paths,
    cli_overrides: Option<&serde_json::Value>,
) -> anyhow::Result<config_core::Resolved> {
    let injected = assemble_db_injected_layers(db, selectors)
        .await
        .map_err(|e| anyhow::anyhow!("failed to assemble database config layers: {e}"))?;
    config_core::load_all_with_injected(paths, cli_overrides, &injected)
}

/// Resolve a session's effective **org context** from the merged configuration
/// (CFG4). This is the source-of-authority the [`crate::grantee_resolver`] and
/// the agent-launch people-prose injection read, replacing the former standalone
/// `.ah/org/org.toml` load.
///
/// The org/team database fragment (`config_fragments`, scope `org`, fragment
/// `org`) is authoritative in hosted mode — when it pins the `org.*` keys, no
/// higher-precedence layer can override the roster — and it merges with any
/// in-tree `[org]` sections in the workspace `.agents/config.toml`. The `org`
/// subtree of the resolved document is deserialized into an
/// [`ah_config_types::org::OrgConfig`] and lowered into an [`OrgContext`] via
/// [`OrgContext::from_config`].
///
/// Returns:
/// - `Ok(None)` when the merged configuration carries **no** `[org]` sections —
///   the caller substitutes its own no-org behavior (the grantee resolver
///   derives authority from JWT roles; people-prose injects nothing). This
///   mirrors the former "no `.ah/org/` present" branch.
/// - `Ok(Some(ctx))` when `[org]` sections are present and structurally valid.
/// - `Err(_)` when the `org` subtree is malformed or fails the structural
///   fail-closed checks (dangling role reference, duplicate id, …). Callers that
///   mint authority MUST treat this as fail-closed (viewer), never a 500.
pub async fn resolve_session_org_context(
    db: &Database,
    org_id: &str,
    workspace_root: Option<&std::path::Path>,
) -> anyhow::Result<Option<ah_org_context::OrgContext>> {
    resolve_org_context_in_workspace(db, org_id, workspace_root, None).await
}

/// [`resolve_session_org_context`] with the DB workspace layer of catalog
/// workspace `workspace_uid` (`ws_<ULID>`) merged too: the org configuration
/// of that workspace, which decides who holds `org.change` for its capability
/// policy (APR-AREQ11). `None` resolves the tenant's own configuration.
pub async fn resolve_org_context_in_workspace(
    db: &Database,
    org_id: &str,
    workspace_root: Option<&std::path::Path>,
    workspace_uid: Option<&str>,
) -> anyhow::Result<Option<ah_org_context::OrgContext>> {
    let selectors = DbLayerSelectors {
        org_id,
        team_key: None,
        workspace_key: workspace_uid,
        repo_key: None,
    };
    let paths = config_core::paths::discover_paths(workspace_root);
    let resolved = resolve_session_config(db, &selectors, &paths, None).await?;
    org_context_from_configuration(&resolved.json)
}

/// The org context of a merged configuration document (CFG4): its `org`
/// subtree deserialized and lowered, `None` when it has no `[org]` sections,
/// and an error when they are malformed (see
/// [`resolve_session_org_context`] for what callers do with each).
pub fn org_context_from_configuration(
    configuration: &serde_json::Value,
) -> anyhow::Result<Option<ah_org_context::OrgContext>> {
    match configuration.get("org") {
        Some(value) if !value.is_null() => {
            let cfg: ah_config_types::org::OrgConfig = serde_json::from_value(value.clone())
                .map_err(|e| anyhow::anyhow!("malformed [org] configuration sections: {e}"))?;
            let ctx = ah_org_context::OrgContext::from_config(Some(&cfg))?;
            Ok(Some(ctx))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{File, metadata},
        io::Write,
        path::PathBuf,
    };
    use uuid::Uuid;

    /// A key file another user owns is refused whatever its mode: a root server
    /// would otherwise accept a 0600 file that user can rewrite. By the decision
    /// itself: a test cannot make a file another user's without privilege.
    #[cfg(unix)]
    #[test]
    fn an_api_key_file_owned_by_another_user_is_refused() {
        let problem = key_file_access_problem(0o100600, 1000, 0, false).expect("another user's");
        assert!(problem.contains("owned by uid 1000"), "{problem}");
        let problem = key_file_access_problem(0o100400, 1000, 986, true).expect("another user's");
        assert!(problem.contains("owned by uid 1000"), "{problem}");
        assert!(key_file_access_problem(0o100600, 1000, 1000, false).is_none());
        assert!(key_file_access_problem(0o100640, 1000, 1000, false).is_some());
    }

    /// systemd's `LoadCredential=` file is root's, mode 0400, and readable by
    /// the service user through an ACL whose mask `stat` shows as group read
    /// (0440). Root can rewrite any file anyway, so a root-owned key is the
    /// server's to use; group read is accepted only in the credentials
    /// directory, where it is that mask (decision: operator via
    /// agent-upgrades, 2026-11-19).
    #[cfg(unix)]
    #[test]
    fn a_root_owned_systemd_credential_is_accepted() {
        assert_eq!(key_file_access_problem(0o100400, 0, 986, true), None);
        assert_eq!(key_file_access_problem(0o100440, 0, 986, true), None);
        assert_eq!(key_file_access_problem(0o100400, 0, 986, false), None);
        assert_eq!(key_file_access_problem(0o100600, 986, 986, true), None);
        // Group read outside the credentials directory is a real group's.
        assert!(key_file_access_problem(0o100440, 0, 986, false).is_some());
        // Only a root-owned credential's group bits are systemd's ACL mask.
        assert!(key_file_access_problem(0o100440, 986, 986, true).is_some());
    }

    /// Writable by its group, executable by its group, or accessible to
    /// others: refused wherever the file is and whoever owns it.
    #[cfg(unix)]
    #[test]
    fn a_group_writable_or_world_accessible_key_file_is_refused() {
        for (mode, owner) in [
            (0o100460, 0),
            (0o100420, 0),
            (0o100450, 0),
            (0o100404, 0),
            (0o100401, 0),
            (0o100620, 986),
            (0o100604, 986),
        ] {
            for in_credentials_dir in [true, false] {
                let problem = key_file_access_problem(mode, owner, 986, in_credentials_dir)
                    .unwrap_or_else(|| panic!("mode {mode:o} owner {owner} accepted"));
                assert!(problem.contains("group or others"), "{problem}");
            }
        }
    }

    /// A key file is in the credentials directory only when it is directly
    /// in the directory `$CREDENTIALS_DIRECTORY` names, after symbolic links
    /// are resolved: a link there to a file elsewhere is not, nor is a file
    /// in a subdirectory, and a relative or unset variable names nothing.
    #[cfg(unix)]
    #[test]
    fn a_key_file_is_in_the_credentials_directory_only_directly() {
        let root = tempfile::tempdir().expect("tempdir");
        let creds = root.path().join("credentials");
        std::fs::create_dir(&creds).unwrap();
        std::fs::create_dir(creds.join("sub")).unwrap();
        for file in [
            creds.join("api-key"),
            creds.join("sub/api-key"),
            root.path().join("elsewhere"),
        ] {
            std::fs::write(file, "k").unwrap();
        }
        std::os::unix::fs::symlink(root.path().join("elsewhere"), creds.join("link")).unwrap();
        std::os::unix::fs::symlink(creds.join("api-key"), root.path().join("in")).unwrap();
        let dir = Some(creds.as_os_str());
        let placed =
            |path: &std::path::Path| credential_in_directory(path, dir).map(|(file, _)| file);
        let canonical = std::fs::canonicalize(creds.join("api-key")).unwrap();
        assert_eq!(placed(&creds.join("api-key")), Some(canonical.clone()));
        assert_eq!(
            placed(&creds.join("sub/../api-key")),
            Some(canonical.clone())
        );
        assert_eq!(placed(&root.path().join("in")), Some(canonical));
        assert_eq!(placed(&creds.join("sub/api-key")), None);
        assert_eq!(placed(&creds.join("link")), None);
        assert_eq!(placed(&root.path().join("elsewhere")), None);
        assert!(credential_in_directory(&creds.join("api-key"), None).is_none());
        assert!(
            credential_in_directory(
                &creds.join("api-key"),
                Some(std::ffi::OsStr::new("credentials"))
            )
            .is_none()
        );
    }

    /// Group read is a systemd credential's only in a directory protected as
    /// systemd makes it: root's, 0500 or 0700 (0550 with its ACL mask), not
    /// a user's or a group-writable or world-accessible one that
    /// `$CREDENTIALS_DIRECTORY` happens to name.
    #[cfg(unix)]
    #[test]
    fn only_a_root_protected_directory_is_a_credentials_directory() {
        for mode in [0o040500, 0o040700, 0o040550, 0o040750] {
            assert!(credentials_directory_is_protected(mode, 0), "{mode:o}");
        }
        assert!(!credentials_directory_is_protected(0o040500, 986));
        for mode in [0o040770, 0o040720, 0o040705, 0o040701, 0o040755] {
            assert!(!credentials_directory_is_protected(mode, 0), "{mode:o}");
        }
    }

    /// The refusal of a root-owned group-readable key outside the credentials
    /// directory names the exception, so a unit whose `LoadCredential=` path
    /// is copied or whose `$CREDENTIALS_DIRECTORY` is missing is diagnosable.
    #[cfg(unix)]
    #[test]
    fn a_refused_root_owned_group_readable_key_names_the_credentials_directory() {
        let problem = key_file_access_problem(0o100440, 0, 986, false).expect("refused");
        assert!(problem.contains("$CREDENTIALS_DIRECTORY"), "{problem}");
        let problem = key_file_access_problem(0o100604, 986, 986, false).expect("refused");
        assert!(!problem.contains("$CREDENTIALS_DIRECTORY"), "{problem}");
    }

    /// Of the database names a hosted server refuses, the `AH_*` ones are the
    /// server's and scrubbed. The generic ones no server reads as its own: they
    /// are the operator's and a project's, and reach a launch.
    #[test]
    fn the_database_names_are_scrubbed_from_every_launch() {
        for name in FORBIDDEN_HOSTED_SERVING_DATABASE_ENV {
            assert_eq!(
                ah_core::server_secrets::is_server_secret(name),
                name.starts_with("AH_"),
                "{name}"
            );
        }
        assert!(ah_core::server_secrets::is_server_secret(
            "AH_SERVING_DATABASE_URL"
        ));
        assert!(ah_core::server_secrets::is_server_secret(
            "AH_WORKER_DATABASE_URL"
        ));
        assert!(!ah_core::server_secrets::is_server_secret("DATABASE_URL"));
        assert!(!ah_core::server_secrets::is_server_secret("PGHOST"));
    }

    /// `AH_API_KEY_FILE`: a key its group or others can access, a directory and
    /// a FIFO are refused before anything is read; a private file, and a
    /// symbolic link to one, are read.
    #[cfg(unix)]
    #[test]
    fn an_api_key_file_must_be_a_private_regular_file() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let resolve = |path: &std::path::Path| {
            ApiKeySources {
                api_key_file: Some(path.to_path_buf()),
                ..Default::default()
            }
            .resolve()
        };
        let key = dir.path().join("key");
        std::fs::write(&key, "the-key\n").unwrap();
        for mode in [0o644, 0o640, 0o604, 0o660] {
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(mode)).unwrap();
            let error = resolve(&key).unwrap_err();
            assert!(error.contains("group or others"), "{mode:o}: {error}");
            assert!(!error.contains("the-key"), "{error}");
        }
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(resolve(&key).unwrap().0.as_deref(), Some("the-key"));
        let link = dir.path().join("link");
        symlink(&key, &link).unwrap();
        assert_eq!(resolve(&link).unwrap().0.as_deref(), Some("the-key"));

        assert!(resolve(dir.path()).is_err(), "a directory");
        let fifo = dir.path().join("fifo");
        let fifo_c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        assert!(resolve(&fifo).unwrap_err().contains("not a regular file"));
    }

    pub(super) struct TestLog {
        path: PathBuf,
        file: File,
    }

    impl TestLog {
        pub(super) fn new(name: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!("ah-rest-server-{}-{}.log", name, Uuid::new_v4()));
            let file = File::create(&path).expect("create log file");
            Self { path, file }
        }

        pub(super) fn record(&mut self, msg: &str) {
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

    /// A session's configuration answers what the database layers set and
    /// nothing the server process's own environment or files set.
    #[test]
    #[serial_test::parallel(env)]
    fn database_values_keeps_only_database_layers() {
        let mut provenance = config_core::provenance::Provenance::default();
        for (key, scope) in [
            ("extensions", Scope::DbWorkspace),
            ("extensions.probe", Scope::DbWorkspace),
            ("extensions.probe.enabled", Scope::DbWorkspace),
            ("extensions.probe.label", Scope::DbOrg),
            ("daemon-pid-file", Scope::Env),
            ("ui", Scope::User),
        ] {
            provenance.winner.insert(key.to_string(), scope);
        }
        let resolved = config_core::Resolved {
            json: serde_json::json!({
                "extensions": {"probe": {"enabled": true, "label": "org"}},
                "daemon-pid-file": "/run/ah/server.pid",
                "ui": "tui",
            }),
            provenance,
            conflicts: Vec::new(),
            layer_errors: Vec::new(),
            layers: Vec::new(),
            otel_floor: Vec::new(),
        };
        assert_eq!(
            database_values(&resolved),
            serde_json::json!({"extensions": {"probe": {"enabled": true, "label": "org"}}})
        );
    }

    /// Verifies AcpConfig defaults are secure and ACP is opt-in.
    #[test]
    #[serial_test::parallel(env)]
    fn acp_config_defaults() {
        let mut log = TestLog::new("acp_config_defaults");
        let config = ServerConfig::default();
        log.record(&format!("defaults: {:?}", config.acp));

        assert!(
            !config.acp.enabled,
            "ACP must be opt-in so REST defaults stay unchanged"
        );
        assert_eq!(
            config.acp.bind_addr,
            "127.0.0.1:3031".parse().unwrap(),
            "default ACP bind address should be local-only"
        );
        assert_eq!(config.acp.transport, AcpTransportMode::WebSocket);
        assert_eq!(config.acp.auth_policy, AcpAuthPolicy::InheritRestAuth);
        assert_eq!(config.acp.connection_limit, 32);
        assert_eq!(config.acp.idle_timeout_secs, 30);
        assert!(config.acp.uds_path.is_none());
    }
}

/// Rate limiting configuration
#[derive(Debug, Clone)]
pub struct RateLimitConfig {
    /// Requests per minute per IP
    pub requests_per_minute: u64,

    /// Burst size
    pub burst_size: u64,

    /// Messages one session may send as itself per minute
    /// (`specs/REST-Service/API.md` § Send Prompt, "A session as the
    /// sender"); TOML `rate_limit.session_messages_per_minute`.
    pub session_messages_per_minute: u32,

    /// Messages from sessions one target session takes per minute; TOML
    /// `rate_limit.session_messages_per_target_per_minute`.
    pub session_messages_per_target_per_minute: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            requests_per_minute: 60,
            burst_size: 10,
            session_messages_per_minute: crate::session_sender::DEFAULT_MESSAGES_PER_MINUTE,
            session_messages_per_target_per_minute:
                crate::session_sender::DEFAULT_MESSAGES_PER_TARGET_PER_MINUTE,
        }
    }
}

/// The per-host request limits of `POST /api/v1/sessions/import/held` and
/// `POST /api/v1/sessions/import` (`specs/Fleet-Session-Archive.md` §3,
/// "Request limits of the import routes";
/// [`crate::middleware::session_import_rate_limit`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionImportRateLimitConfig {
    /// Held lookups (up to 500 keys each) one device, or one token's
    /// executor, may make per [`Self::window`]. Default 12.
    pub held_per_window: u32,
    /// Registrations (one session each) one device, or one token's executor,
    /// may make per [`Self::window`]. Default 120.
    pub register_per_window: u32,
    /// Held lookups all of a tenant's devices may make together per
    /// [`Self::window`] with the owner's credential (tokens are not
    /// counted). Default 60.
    pub held_backstop_per_window: u32,
    /// Registrations all of a tenant's devices may make together per
    /// [`Self::window`] with the owner's credential. Default 600.
    pub register_backstop_per_window: u32,
    /// The sliding window every limit counts over. Default one minute.
    pub window: std::time::Duration,
    /// The clock the limits read. The system clock; a test passes
    /// [`crate::middleware::rate_limit::LimiterClock::manual`] to cross a window without waiting.
    pub clock: crate::middleware::rate_limit::LimiterClock,
}

/// The decided limit of the held lookup, per device or token and minute.
pub const SESSION_IMPORT_HELD_PER_MINUTE: u32 = 12;

/// The decided limit of the registration, per device or token and minute.
pub const SESSION_IMPORT_REGISTER_PER_MINUTE: u32 = 120;

/// The decided backstop of the held lookup, per tenant and minute.
pub const SESSION_IMPORT_HELD_BACKSTOP_PER_MINUTE: u32 = 60;

/// The decided backstop of the registration, per tenant and minute.
pub const SESSION_IMPORT_REGISTER_BACKSTOP_PER_MINUTE: u32 = 600;

impl Default for SessionImportRateLimitConfig {
    fn default() -> Self {
        Self {
            held_per_window: SESSION_IMPORT_HELD_PER_MINUTE,
            register_per_window: SESSION_IMPORT_REGISTER_PER_MINUTE,
            held_backstop_per_window: SESSION_IMPORT_HELD_BACKSTOP_PER_MINUTE,
            register_backstop_per_window: SESSION_IMPORT_REGISTER_BACKSTOP_PER_MINUTE,
            window: std::time::Duration::from_secs(60),
            clock: crate::middleware::rate_limit::LimiterClock::system(),
        }
    }
}

// ============================================================================
// TOML Configuration File Support
// ============================================================================

/// TOML configuration file structure.
///
/// This structure mirrors the ServerConfig but uses Option<T> for all fields
/// to support partial configuration files where only some values are overridden.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlConfig {
    #[serde(default)]
    pub server: TomlServerConfig,

    #[serde(default)]
    pub auth: TomlAuthConfig,

    #[serde(default)]
    pub execution: TomlExecutionConfig,

    #[serde(default, rename = "starting-point")]
    pub starting_point: Option<StartingPointConfig>,

    #[serde(default)]
    pub acp: TomlAcpConfig,

    #[serde(default)]
    pub rate_limit: TomlRateLimitConfig,

    #[serde(default)]
    pub platform: TomlPlatformConfig,

    #[serde(default)]
    pub rendezvous: TomlRendezvousConfig,

    /// `[inbound-email]`: inbound address model and inbound message API limits.
    #[serde(default, rename = "inbound-email")]
    pub inbound_email: Option<ah_config_types::inbound_email::InboundEmailConfig>,

    /// `[workspace-feed]`: the workspace feed sweep's outbound exceptions.
    #[serde(default, rename = "workspace-feed")]
    pub workspace_feed: TomlWorkspaceFeedConfig,

    /// `[repository-fetcher]`: the repository state fetcher
    /// (`specs/Configuration.md` § "`[repository-fetcher]` Section"), the
    /// section type the daemon's configuration uses too, unknown keys refused.
    #[serde(default, rename = "repository-fetcher")]
    pub repository_fetcher: Option<ah_config_types::repository_fetcher::RepositoryFetcherConfig>,

    /// `[badges]`: the periodic badge merge detector
    /// (`specs/Configuration.md` § "`[badges]` Section"), the section type the
    /// daemon's configuration uses too, unknown keys refused.
    #[serde(default)]
    pub badges: Option<ah_config_types::badges::BadgesConfig>,

    /// `[vcs-activity-metrics]`: the VCS activity metrics consumer
    /// (`specs/Configuration.md` § "`[vcs-activity-metrics]` Section"), the
    /// section type the daemon's configuration uses too, unknown keys refused.
    #[serde(default, rename = "vcs-activity-metrics")]
    pub vcs_activity_metrics:
        Option<ah_config_types::vcs_activity_metrics::VcsActivityMetricsConfig>,

    /// `[named-starting-points]`: named starting-point maintenance.
    #[serde(default, rename = "named-starting-points")]
    pub named_starting_points: Option<TomlNamedStartingPointsConfig>,

    /// `[llm-proxy]`: the remote LLM proxy rules of this server.
    #[serde(default, rename = "llm-proxy")]
    pub llm_proxy: TomlLlmProxyConfig,

    /// `[session-directory]`: responsibility bindings declared in
    /// configuration (`specs/Session-Handles.md` SH-AREQ9).
    #[serde(default, rename = "session-directory")]
    pub session_directory: TomlSessionDirectoryConfig,

    /// `[usage-summary]`: the usage-summary stream's keep-alive period.
    #[serde(default, rename = "usage-summary")]
    pub usage_summary: TomlUsageSummaryConfig,

    /// `[watch]`: the session watch streams' keep-alive period.
    #[serde(default)]
    pub watch: TomlWatchConfig,

    /// `[operations]`: registered workflow commands and integration actions,
    /// and the operation execution and wait-event limits.
    #[serde(default)]
    pub operations: Option<crate::operation_registry::TomlOperationsConfig>,
}

/// `[session-directory]` section of the server's TOML config
/// (`specs/Session-Handles.md` SH-AREQ9).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlSessionDirectoryConfig {
    /// `[session-directory.responsibilities]`: `<label> = "<qualifier>:<name>"`
    /// ([`ServerConfig::responsibility_bindings`]).
    #[serde(default)]
    pub responsibilities: std::collections::BTreeMap<String, String>,
}

/// Validate `[session-directory.responsibilities]`: each key a
/// responsibility label and each value a full handle, whose qualifier is
/// folded as a typed one is. The first entry that is neither is the error,
/// as `(key, message)`.
pub fn responsibility_bindings_from_toml(
    entries: &std::collections::BTreeMap<String, String>,
) -> Result<std::collections::BTreeMap<String, String>, (String, String)> {
    use ah_domain_types::session_handle::{
        ResponsibilityLabel, SessionRef, qualifier_from_device_name,
    };
    let mut out = std::collections::BTreeMap::new();
    for (label, handle) in entries {
        ResponsibilityLabel::parse(label).map_err(|error| (label.clone(), error.to_string()))?;
        let SessionRef::Full { qualifier, name } = SessionRef::parse(handle) else {
            return Err((
                label.clone(),
                "a responsibility is bound to a full handle `<qualifier>:<name>`".to_string(),
            ));
        };
        out.insert(
            label.clone(),
            format!("{}:{name}", qualifier_from_device_name(&qualifier)),
        );
    }
    Ok(out)
}

/// `[llm-proxy] usage-retention-days` when unset: a stored usage record is
/// kept 30 days (`specs/Configuration.md` § "`[llm-proxy]` Section (server)").
pub const DEFAULT_LLM_PROXY_USAGE_RETENTION_DAYS: std::num::NonZeroU32 =
    std::num::NonZeroU32::new(30).expect("30 is not zero");

/// `[llm-proxy]` section of the server's TOML config
/// (`specs/Configuration.md` § "`[llm-proxy]` Section (server)").
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlLlmProxyConfig {
    /// `allow-plain-http` ([`ServerConfig::llm_proxy_allow_plain_http`]).
    #[serde(rename = "allow-plain-http")]
    pub allow_plain_http: Option<bool>,
    /// `persist-usage` ([`ServerConfig::llm_proxy_persist_usage`]).
    #[serde(rename = "persist-usage")]
    pub persist_usage: Option<bool>,
    /// `usage-retention-days` ([`ServerConfig::llm_proxy_usage_retention_days`]);
    /// at least 1, so `0` fails the load.
    #[serde(rename = "usage-retention-days")]
    pub usage_retention_days: Option<std::num::NonZeroU32>,
}

impl TomlLlmProxyConfig {
    /// The server section `ah server start` applies: the `[llm-proxy]` keys of
    /// the server's own `ah` configuration that the server side also defines.
    /// `None` (no section, or a section that came only from a layer the server
    /// does not take it from) applies nothing.
    ///
    /// Every field is named (no `..Default::default()`), so a key added to the
    /// server section does not compile until it is mapped here too.
    pub fn from_ah_config(section: Option<&ah_config_types::llm_proxy::LlmProxyConfig>) -> Self {
        Self {
            allow_plain_http: section.map(|section| section.allow_plain_http),
            persist_usage: section.map(|section| section.persist_usage),
            usage_retention_days: section.and_then(|section| section.usage_retention_days),
        }
    }
}

/// `[usage-summary]` section of the server's TOML config
/// (`specs/Configuration.md` § "`[usage-summary]` Section (server)").
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlUsageSummaryConfig {
    /// `keep-alive-millis` ([`ServerConfig::usage_summary_keep_alive_millis`]); must
    /// be positive.
    #[serde(rename = "keep-alive-millis")]
    pub keep_alive_millis: Option<u64>,
}

/// `[watch]` section of the server's TOML config
/// (`specs/Configuration.md` § "`[watch]` Section (server)").
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWatchConfig {
    /// `keep-alive-millis` ([`ServerConfig::watch_keep_alive_millis`]); must be
    /// positive.
    #[serde(rename = "keep-alive-millis")]
    pub keep_alive_millis: Option<u64>,
}

/// `[named-starting-points]` section of the TOML config
/// ([`NamedStartingPointsConfig`]).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlNamedStartingPointsConfig {
    /// `state-dir`: the preparation state root (required).
    #[serde(rename = "state-dir")]
    pub state_dir: Option<std::path::PathBuf>,
    /// `environment`: the execution environment prepared for.
    pub environment: Option<String>,
    /// `refresh-cadence-secs`: seconds between passes no sweep woke.
    #[serde(rename = "refresh-cadence-secs")]
    pub refresh_cadence_secs: Option<u64>,
}

/// `[workspace-feed]` section of the TOML config.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TomlWorkspaceFeedConfig {
    /// `fetch-allow`: host names, IP addresses and CIDR networks a
    /// multi-tenant sweep may fetch from although they are not globally
    /// routable ([`ServerConfig::workspace_feed_fetch_allow`]).
    #[serde(rename = "fetch-allow")]
    pub fetch_allow: Option<Vec<String>>,
}

/// Server section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlServerConfig {
    /// Server port (used with localhost binding)
    pub port: Option<u16>,

    /// Full bind address (overrides port if set)
    pub bind_addr: Option<String>,

    /// Database path
    pub database_path: Option<String>,

    /// Enable CORS
    pub cors: Option<bool>,

    /// Deployment mode: "single_user" or "multi_tenant"; any other value is
    /// refused.
    ///
    /// If not specified, auto-detected from database URL:
    /// - SQLite -> single_user
    /// - PostgreSQL -> multi_tenant
    pub deployment_mode: Option<DeploymentMode>,

    /// Event storage policy: "ahr_only", "sqlite_indexed", or "hybrid"
    pub event_storage_policy: Option<String>,

    /// Directory where session recordings are stored
    pub recordings_dir: Option<String>,
}

/// The keys in the `[server]` section of the TOML text `contents` that
/// [`TomlServerConfig`] does not have, sorted.
fn unknown_server_keys(contents: &str) -> Vec<String> {
    /// Each flattened field takes the keys it knows, in this order, so the map
    /// is left with those the section's own type does not take
    /// (<https://serde.rs/attr-flatten.html>).
    #[derive(Deserialize)]
    struct Section {
        #[serde(flatten)]
        _known: TomlServerConfig,
        #[serde(flatten)]
        unknown: BTreeMap<String, serde::de::IgnoredAny>,
    }
    #[derive(Deserialize)]
    struct File {
        server: Option<Section>,
    }
    toml::from_str::<File>(contents)
        .ok()
        .and_then(|file| file.server)
        .map(|section| section.unknown.into_keys().collect())
        .unwrap_or_default()
}

/// Environment variable naming a file that holds the shared API key (the file
/// form of `AH_API_KEY`, for deployments that keep secrets out of the
/// environment). Surrounding whitespace is trimmed.
pub const API_KEY_FILE_ENV: &str = "AH_API_KEY_FILE";

/// Environment variable naming a directory of named per-client API keys: one
/// file per client, the file name being the client name (see
/// [`crate::auth::NamedApiKeys::load_dir`]).
pub const API_KEYS_DIR_ENV: &str = "AH_API_KEYS_DIR";

/// Where a server's API-key credentials come from (Self-Hosted-Fleet M3).
///
/// Separate from the process environment so the resolution rules are
/// testable; [`Self::from_process_env`] is what server binaries use.
#[derive(Debug, Clone, Default)]
pub struct ApiKeySources {
    /// The shared key itself (`AH_API_KEY`).
    pub api_key: Option<String>,
    /// A file holding the shared key (`AH_API_KEY_FILE`).
    pub api_key_file: Option<PathBuf>,
    /// A directory of named per-client keys (`AH_API_KEYS_DIR`).
    pub api_keys_dir: Option<PathBuf>,
}

impl ApiKeySources {
    /// Read `AH_API_KEY`, [`API_KEY_FILE_ENV`] and [`API_KEYS_DIR_ENV`];
    /// empty values count as unset.
    pub fn from_process_env() -> Self {
        // Through `server_secrets::var`: a daemon took these out of its
        // environment at start-up.
        let nonempty = |name: &str| {
            ah_proc_contain::server_secrets::var(name)
                .ok()
                .filter(|value| !value.trim().is_empty())
        };
        Self {
            api_key: nonempty("AH_API_KEY"),
            api_key_file: nonempty(API_KEY_FILE_ENV).map(PathBuf::from),
            api_keys_dir: nonempty(API_KEYS_DIR_ENV).map(PathBuf::from),
        }
    }

    /// Whether any API-key credential is configured (before reading files).
    pub fn is_configured(&self) -> bool {
        self.api_key.is_some() || self.api_key_file.is_some() || self.api_keys_dir.is_some()
    }

    /// Resolve the shared key and the named keys. Setting both the key and
    /// the key file is an error (one would silently shadow the other); an
    /// unreadable or empty key file and an invalid key directory are errors,
    /// so a provisioning mistake never starts a server with fewer credentials
    /// than the operator configured.
    pub fn resolve(&self) -> Result<(Option<String>, Option<crate::auth::NamedApiKeys>), String> {
        let api_key = match (&self.api_key, &self.api_key_file) {
            (Some(_), Some(_)) => {
                return Err(format!("set only one of AH_API_KEY and {API_KEY_FILE_ENV}"));
            }
            (Some(key), None) => Some(key.clone()),
            (None, Some(path)) => {
                let raw = zeroize::Zeroizing::new(read_private_key_file(path)?);
                let key = raw.trim();
                if key.is_empty() {
                    return Err(format!("API key file {} is empty", path.display()));
                }
                Some(key.to_string())
            }
            (None, None) => None,
        };
        let named = self
            .api_keys_dir
            .as_deref()
            .map(crate::auth::NamedApiKeys::load_dir)
            .transpose()
            .map_err(|error| format!("load named API keys: {error}"))?;
        Ok((api_key, named))
    }
}

/// Read a key file only if it is a regular file (a symbolic link to one is
/// followed, as a provisioning system's secrets are) owned by the server's user
/// or by root that neither its group nor others can access, but for the group
/// read of a systemd credential ([`key_file_access_problem`]). Checked on the opened descriptor, so what is checked is
/// what is read; opened non-blocking, so a FIFO in its place cannot hang the
/// server's start. A key anyone else can read is not a credential. Each file
/// of the named-key directory is read the same way
/// ([`crate::auth::NamedApiKeys::load_dir`]).
fn read_private_key_file(path: &std::path::Path) -> Result<String, String> {
    read_private_secret_file(path, "API key file")
}

/// [`read_private_key_file`] for any secret file, its errors naming the file
/// as `what` (e.g. "API key file", "GitHub token file"): the plugin forge
/// provider's token file is checked the same way
/// ([`crate::plugin_forge_github::GithubTokenSource`]).
pub(crate) fn read_private_secret_file(
    path: &std::path::Path,
    what: &str,
) -> Result<String, String> {
    use std::io::Read;
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let mut file = options
        .open(path)
        .map_err(|error| format!("read {what} {}: {error}", path.display()))?;
    let metadata = file
        .metadata()
        .map_err(|error| format!("read {what} {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{what} {} is not a regular file", path.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // Placing the file resolves its path again: the canonical path must
        // still name the file that was opened, and the directory must be
        // protected like systemd's, whose files only root can replace.
        let in_credentials_dir = credential_in_directory(
            path,
            ah_proc_contain::server_secrets::var_os("CREDENTIALS_DIRECTORY").as_deref(),
        )
        .is_some_and(|(file, dir)| {
            credentials_directory_is_protected(dir.mode(), dir.uid())
                && std::fs::metadata(file).is_ok_and(|placed| {
                    placed.dev() == metadata.dev() && placed.ino() == metadata.ino()
                })
        });
        if let Some(problem) = key_file_access_problem(
            metadata.mode(),
            metadata.uid(),
            unsafe { libc::geteuid() },
            in_credentials_dir,
        ) {
            return Err(format!("{what} {} {problem}", path.display()));
        }
    }
    let mut raw = String::new();
    file.read_to_string(&mut raw)
        .map_err(|error| format!("read {what} {}: {error}", path.display()))?;
    Ok(raw)
}

/// Why a key file with this `st_mode` and owner must not be used by `euid`.
///
/// - It must be owned by `euid` or by root. Another user could rewrite it, so
///   a root server would accept a key that user chose; root can rewrite any
///   file anyway, so a root-owned key is no one else's choice.
/// - Its group may not write or execute it, and others may not access it.
/// - Its group may read it only when it is root's and `in_credentials_dir`
///   (directly in the unit's `$CREDENTIALS_DIRECTORY`). systemd writes a
///   `LoadCredential=` file as root with mode 0400 and gives the service user
///   read access through a POSIX ACL entry, and `stat` then reports the ACL
///   mask in the group bits (systemd `src/core/exec-credential.c`,
///   `write_credential()`: `fchmod(0400)`, then
///   `fd_add_uid_acl_permission(uid, ACL_READ)`). The same rule as
///   `ah_proxy_ca_custody::systemd_credential::file_protection`.
#[cfg(unix)]
pub(crate) fn key_file_access_problem(
    mode: u32,
    owner: u32,
    euid: u32,
    in_credentials_dir: bool,
) -> Option<String> {
    if let Some(problem) = key_owner_problem(owner, euid) {
        return Some(problem);
    }
    let mode = mode & 0o777;
    if owner == 0 && in_credentials_dir {
        return (mode & 0o037 != 0).then(|| {
            format!(
                "is accessible to its group or others (mode {mode:03o}); a systemd credential's \
                 group may only read it"
            )
        });
    }
    (mode & 0o077 != 0).then(|| {
        let credential_hint = if owner == 0 && mode & 0o077 == 0o040 {
            " (a root-owned file may be group-readable only directly in the unit's \
             systemd credentials directory, $CREDENTIALS_DIRECTORY)"
        } else {
            ""
        };
        format!(
            "is accessible to its group or others (mode {mode:03o}); it must be its owner's \
             alone{credential_hint}"
        )
    })
}

/// Why a directory of key files (`AH_API_KEYS_DIR`) with this `st_mode` and
/// owner must not be used by `euid`.
///
/// The directory decides who can add, remove or replace a key and who can
/// learn the clients' names, so it is held to the key-file rule
/// ([`key_file_access_problem`]) without the systemd-credential exception:
/// owned by `euid` or by root, and neither its group nor others may read,
/// write or enter it (`mode & 0o077 == 0`).
#[cfg(unix)]
pub(crate) fn key_directory_access_problem(mode: u32, owner: u32, euid: u32) -> Option<String> {
    key_owner_problem(owner, euid).or_else(|| {
        let mode = mode & 0o777;
        (mode & 0o077 != 0).then(|| {
            format!(
                "is accessible to its group or others (mode {mode:03o}); it must be its owner's \
                 alone"
            )
        })
    })
}

/// Why a key file or key directory owned by `owner` must not be used by
/// `euid`: it must be `euid`'s or root's. Another user could rewrite it, so a
/// root server would accept a key that user chose; root can rewrite any file
/// anyway, so a root-owned key is no one else's choice.
#[cfg(unix)]
fn key_owner_problem(owner: u32, euid: u32) -> Option<String> {
    (owner != euid && owner != 0)
        .then(|| format!("is owned by uid {owner}, neither root nor this server's uid {euid}"))
}

/// The canonical path of the file `path` names, with the metadata of
/// `credentials_dir`, when that file is directly in `credentials_dir`, the
/// unit's systemd credentials directory (`$CREDENTIALS_DIRECTORY`), once
/// symbolic links are resolved: a link there to a file elsewhere is not in it,
/// and a link elsewhere to a file there is. A relative directory names nothing
/// (systemd always sets an absolute one).
#[cfg(unix)]
fn credential_in_directory(
    path: &std::path::Path,
    credentials_dir: Option<&std::ffi::OsStr>,
) -> Option<(std::path::PathBuf, std::fs::Metadata)> {
    let dir = credentials_dir.map(std::path::Path::new).filter(|dir| dir.is_absolute())?;
    let file = std::fs::canonicalize(path).ok()?;
    let dir = std::fs::canonicalize(dir).ok()?;
    if file.parent() != Some(dir.as_path()) {
        return None;
    }
    let dir_metadata = std::fs::metadata(&dir).ok()?;
    Some((file, dir_metadata))
}

/// Whether a credentials directory with this `st_mode` and owner is protected
/// as systemd makes it: root's, writable by no one else and inaccessible to
/// others (systemd gives the service user access through an ACL, shown in the
/// group bits). Then only root can replace a file in it, so a file found there
/// by its canonical path is the one root put there.
#[cfg(unix)]
fn credentials_directory_is_protected(mode: u32, owner: u32) -> bool {
    owner == 0 && mode & 0o027 == 0
}

/// Auth section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlAuthConfig {
    /// Expected JWT issuer(s). Tokens must contain a matching `iss` claim.
    pub jwt_issuers: Option<Vec<String>>,

    /// Expected JWT audience(s). Tokens must contain a matching `aud` claim.
    pub jwt_audiences: Option<Vec<String>>,

    /// Per-user API keys for OSS-edition user attribution (Remote-Mode M2),
    /// declared as a TOML table mapping each api-key to the `user_id` a request
    /// presenting it is attributed to:
    ///
    /// ```toml
    /// [auth.api_keys]
    /// "sk-alice-team-01" = "alice"
    /// "sk-bob-team-02" = "bob"
    /// ```
    ///
    /// SECURITY: the KEYS are secret credential material. They are threaded into
    /// [`crate::auth::AuthConfig::api_keys`] and never logged.
    pub api_keys: Option<HashMap<String, String>>,
}

/// Execution section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlExecutionConfig {
    /// Allowed workspace prefixes for safety validation
    pub allowed_workspace_prefixes: Option<Vec<String>>,

    /// Default agent
    pub default_agent: Option<String>,

    /// Default model
    pub default_model: Option<String>,

    /// Default working copy mode
    pub default_working_copy_mode: Option<String>,

    /// Enable sandbox
    pub sandbox_enabled: Option<bool>,

    /// Enable filesystem snapshots
    pub fs_snapshots_enabled: Option<bool>,

    /// Default LLM provider URL
    pub default_llm_provider_url: Option<String>,

    /// Let this server's own executor run the tasks of a deployment that
    /// serves several people (`ServerConfig::run_tasks_of_other_people`).
    pub run_tasks_of_other_people: Option<bool>,
}

/// ACP section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlAcpConfig {
    /// Enable ACP gateway
    pub enabled: Option<bool>,

    /// ACP bind address
    pub bind_addr: Option<String>,
}

/// Rate limit section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlRateLimitConfig {
    /// Requests per second (converted from per_minute)
    pub requests_per_second: Option<u64>,

    /// Burst size
    pub burst_size: Option<u64>,

    /// [`RateLimitConfig::session_messages_per_minute`].
    pub session_messages_per_minute: Option<u32>,

    /// [`RateLimitConfig::session_messages_per_target_per_minute`].
    pub session_messages_per_target_per_minute: Option<u32>,
}

/// Platform section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlPlatformConfig {
    /// Enable platform features
    pub enabled: Option<bool>,

    /// Enable local hosted identity fixture endpoints
    pub local_identity_fixtures_enabled: Option<bool>,

    /// Billing service URL
    pub billing_service_url: Option<String>,

    /// Enable managed executor provisioning.
    pub managed_executor_enabled: Option<bool>,

    /// The request-role serving PostgreSQL DSN (`ah_request`) for the real hosted
    /// plane. The KEK is deliberately NOT a TOML field (it is a secret sourced only
    /// from the environment); the serving DSN / origin / marketing root are
    /// operational config and may be set in TOML.
    pub serving_database_url: Option<String>,

    /// Dedicated non-owner maintenance/JIT PostgreSQL DSN for the real hosted
    /// plane. Production NixOS deployments inject it through the serving-only
    /// environment file rather than rendering it into TOML.
    pub maintenance_database_url: Option<String>,

    /// The canonical authenticated front-door origin (default
    /// `https://agent-harbor.com`).
    pub canonical_origin: Option<String>,

    /// The marketing root a logged-out navigation is redirected to (default
    /// `https://get.agent-harbor.com/`).
    pub marketing_root: Option<String>,

    /// Non-secret path to the mounted hosted executor CA certificate.
    pub executor_svid_ca_cert_path: Option<PathBuf>,

    /// Path to the secret hosted executor CA private key.
    pub executor_svid_ca_key_path: Option<PathBuf>,

    /// SPIFFE trust domain used for hosted executor identities.
    pub executor_trust_domain: Option<String>,

    /// Public QUIC URL for the separate executor gateway pool.
    pub executor_gateway_url: Option<String>,

    /// Enable durable hosted placement on operator-supplied executors.
    pub byo_executor_enabled: Option<bool>,

    /// Per-user self-enrollment mint budget (Fleet Connect M1).
    pub self_enroll_mints_per_minute: Option<u32>,

    /// Maximum session-instance lifetime in seconds (K2, decision D5).
    pub max_session_lifetime_secs: Option<u64>,

    /// Executor SVID lifetime in seconds; absent, SVIDs do not expire.
    pub executor_svid_lifetime_secs: Option<u64>,
}

/// Rendezvous section of TOML config
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TomlRendezvousConfig {
    /// Base URL for AgentHarborFS host-id directory lookups.
    pub url: Option<String>,
}

impl ServerConfig {
    /// The usage-summary stream's keep-alive period
    /// ([`Self::usage_summary_keep_alive_millis`]).
    pub fn usage_summary_keep_alive(&self) -> std::time::Duration {
        std::time::Duration::from_millis(u64::from(self.usage_summary_keep_alive_millis))
    }

    /// The session watch streams' keep-alive period
    /// ([`Self::watch_keep_alive_millis`]).
    pub fn watch_keep_alive(&self) -> std::time::Duration {
        std::time::Duration::from_millis(u64::from(self.watch_keep_alive_millis))
    }

    /// Apply a server `[llm-proxy]` section (`specs/Configuration.md`
    /// § "`[llm-proxy]` Section (server)"). The one place the section reaches
    /// a [`ServerConfig`]: `ah-rest-server --config` applies its TOML file's
    /// section here, and `ah server start` applies the section of its own
    /// configuration ([`TomlLlmProxyConfig::from_ah_config`]), so the two
    /// servers cannot read the section differently.
    pub fn apply_llm_proxy_section(&mut self, section: &TomlLlmProxyConfig) {
        if let Some(allow) = section.allow_plain_http {
            self.llm_proxy_allow_plain_http = allow;
        }
        if let Some(persist) = section.persist_usage {
            self.llm_proxy_persist_usage = persist;
        }
        if let Some(days) = section.usage_retention_days {
            self.llm_proxy_usage_retention_days = days;
        }
    }

    /// Fill authentication secrets from environment-derived values only when
    /// no explicit configuration has already populated them.
    pub fn with_auth_env_fallbacks(
        mut self,
        jwt_secret: Option<String>,
        api_key: Option<String>,
    ) -> Self {
        if self.jwt_secret.is_none() {
            self.jwt_secret = jwt_secret;
        }
        if self.api_key.is_none() {
            self.api_key = api_key;
        }
        self
    }

    /// Fill the shared API key and the named per-client keys from resolved
    /// [`ApiKeySources`], each only when no explicit configuration has already
    /// populated it (the same precedence as [`Self::with_auth_env_fallbacks`]).
    pub fn with_api_key_sources(mut self, sources: &ApiKeySources) -> Result<Self, String> {
        let (api_key, named) = sources.resolve()?;
        if self.api_key.is_none() {
            self.api_key = api_key;
        }
        if self.named_api_keys.is_none() {
            self.named_api_keys = named;
        }
        Ok(self)
    }

    /// Install the inbound message API's adapter keys from the runtime-secret
    /// environment values `AH_INBOUND_EMAIL_KEYS` and
    /// `AH_INBOUND_EMAIL_REVOKED_KEY_IDS` (either may be absent). A malformed
    /// value is an error, so a typo cannot silently disable or weaken a key.
    pub fn with_inbound_email_env(
        mut self,
        keys: Option<&str>,
        revoked_key_ids: Option<&str>,
    ) -> Result<Self, String> {
        self.inbound_email_keys =
            crate::inbound_email::keyring::InboundEmailKeyring::from_env_values(
                keys,
                revoked_key_ids,
            )?;
        Ok(self)
    }

    /// [`Self::with_inbound_email_env`],
    /// [`Self::with_inbound_login_mail_key`], the relay-provider secrets and
    /// the IMAP mailbox password over the process environment: what the
    /// `ah-rest-server` binary and the `ah` daemon call at startup.
    pub fn with_inbound_email_process_env(mut self) -> Result<Self, String> {
        self.inbound_email_keys =
            crate::inbound_email::keyring::InboundEmailKeyring::from_process_env()?;
        self.inbound_email_relay = crate::inbound_email::relay::RelaySecrets::from_process_env()?;
        self.inbound_email_imap_password =
            crate::inbound_email::imap::ImapPassword::from_process_env();
        let login_mail_key =
            ah_proc_contain::server_secrets::var(ah_local_db::INBOUND_LOGIN_MAIL_KEY_ENV)
                .ok()
                .map(zeroize::Zeroizing::new);
        self.with_inbound_login_mail_key(login_mail_key.as_deref().map(String::as_str))
    }

    /// Install the login mail key from the runtime-secret environment value
    /// `AH_INBOUND_LOGIN_MAIL_KEY` (absent or empty leaves it unset). A value
    /// that is not exactly 32 bytes as hex or base64 is an error, so a typo
    /// cannot leave a deployment sealing with keys its replicas do not share.
    pub fn with_inbound_login_mail_key(mut self, raw: Option<&str>) -> Result<Self, String> {
        self.inbound_login_mail_key = match raw.map(str::trim).filter(|raw| !raw.is_empty()) {
            None => None,
            Some(raw) => Some(ah_local_db::LoginMailKey::decode(raw).ok_or_else(|| {
                format!(
                    "{} must be exactly 32 bytes as hex or base64",
                    ah_local_db::INBOUND_LOGIN_MAIL_KEY_ENV
                )
            })?),
        };
        Ok(self)
    }

    /// Load configuration from a TOML file and merge with the current config.
    ///
    /// Values from the TOML file override the current configuration.
    /// Fields not present in the TOML file retain their current values.
    ///
    /// # Arguments
    ///
    /// * `path` - Path to the TOML configuration file
    ///
    /// # Returns
    ///
    /// A new ServerConfig with values from the file merged in.
    pub fn load_toml_file(&self, path: &str) -> Result<Self, ConfigError> {
        let contents = std::fs::read_to_string(path).map_err(|e| ConfigError::IoError {
            path: path.to_string(),
            source: e,
        })?;

        let toml_config: TomlConfig =
            toml::from_str(&contents).map_err(|e| ConfigError::ParseError {
                path: path.to_string(),
                source: e,
            })?;

        // Not refused: a file written for another version may hold such a key.
        // But a misspelled setting has no effect, and that must show.
        let unknown = unknown_server_keys(&contents);
        if !unknown.is_empty() {
            tracing::warn!(
                config_file = %path,
                "unknown keys in the [server] section, ignored: {}",
                unknown.join(", ")
            );
        }

        // A key is a secret someone has to know: an `[auth.api_keys]` entry
        // whose key is empty, or only white space, is refused, as a named key
        // is (`NamedApiKeys::new`). Refused rather than skipped, because a
        // skipped entry would change who can sign in without saying so.
        if let Some(api_keys) = toml_config.auth.api_keys.as_ref() {
            if let Some(user_id) = api_keys
                .iter()
                .find(|(key, _)| key.trim().is_empty())
                .map(|(_, user_id)| user_id)
            {
                return Err(ConfigError::InvalidValue {
                    path: path.to_string(),
                    key: "auth.api_keys".to_string(),
                    message: format!(
                        "the key of the entry for user {user_id:?} is empty; an empty key is no \
                         credential"
                    ),
                });
            }
        }

        let mut config = self.merge_toml(&toml_config);
        // The operations registry is validated as a whole, and an invalid one
        // refuses the configuration: registering part of it would grant
        // authority nobody wrote down.
        if let Some(operations) = toml_config.operations.as_ref() {
            config.operations = crate::operation_registry::OperationsConfig::from_toml(operations)
                .map_err(|message| ConfigError::Invalid {
                    path: path.to_string(),
                    message,
                })?;
            if let Some(seconds) = operations.execution_lease_seconds {
                if seconds == 0 {
                    return Err(ConfigError::Invalid {
                        path: path.to_string(),
                        message: "operations.execution-lease-seconds must be positive".to_string(),
                    });
                }
                config.operation_execution_lease = std::time::Duration::from_secs(seconds);
            }
            if let Some(millis) = operations.progress_interval_millis {
                if millis == 0 {
                    return Err(ConfigError::Invalid {
                        path: path.to_string(),
                        message: "operations.progress-interval-millis must be positive".to_string(),
                    });
                }
                config.operation_progress_interval = std::time::Duration::from_millis(millis);
            }
        }
        if let Some(millis) = toml_config.usage_summary.keep_alive_millis {
            if millis == 0 {
                return Err(ConfigError::Invalid {
                    path: path.to_string(),
                    message: "usage-summary.keep-alive-millis must be positive".to_string(),
                });
            }
            config.usage_summary_keep_alive_millis =
                u32::try_from(millis).map_err(|_| ConfigError::Invalid {
                    path: path.to_string(),
                    message: "usage-summary.keep-alive-millis is too large".to_string(),
                })?;
        }
        if let Some(millis) = toml_config.watch.keep_alive_millis {
            if millis == 0 {
                return Err(ConfigError::Invalid {
                    path: path.to_string(),
                    message: "watch.keep-alive-millis must be positive".to_string(),
                });
            }
            config.watch_keep_alive_millis =
                u32::try_from(millis).map_err(|_| ConfigError::Invalid {
                    path: path.to_string(),
                    message: "watch.keep-alive-millis is too large".to_string(),
                })?;
        }
        // A binding that does not read would name no session, or another
        // one: the server does not start on it.
        config.responsibility_bindings =
            responsibility_bindings_from_toml(&toml_config.session_directory.responsibilities)
                .map_err(|(key, message)| ConfigError::InvalidValue {
                    path: path.to_string(),
                    key: format!("session-directory.responsibilities.{key}"),
                    message,
                })?;
        if let Some(named) = &toml_config.named_starting_points {
            config.named_starting_points =
                Some(Box::new(named_starting_points_from_toml(named).map_err(
                    |(key, message)| ConfigError::InvalidValue {
                        path: path.to_string(),
                        key: format!("named-starting-points.{key}"),
                        message,
                    },
                )?));
        }
        // `[repository-fetcher]`: a malformed or out-of-range entry stops the
        // server rather than being skipped (`specs/Configuration.md`), and a
        // multi-tenant server refuses `reprobuild-clones`.
        if let Some(section) = &toml_config.repository_fetcher {
            let invalid =
                |error: ah_config_types::repository_fetcher::RepositoryFetcherKeyError| {
                    ConfigError::InvalidValue {
                        path: path.to_string(),
                        key: error.key,
                        message: error.message,
                    }
                };
            let settings = section.validate().map_err(invalid)?;
            config.repository_fetcher =
                crate::repository_fetcher::apply_repository_fetcher_settings(
                    config.repository_fetcher.clone(),
                    &settings,
                )
                .map_err(invalid)?;
        }
        // `[badges]`: a malformed or out-of-range entry stops the server, as
        // for `[repository-fetcher]` (`specs/Configuration.md` § "`[badges]`
        // Section", "Refusal").
        if let Some(section) = &toml_config.badges {
            let settings = section.validate().map_err(|error| ConfigError::InvalidValue {
                path: path.to_string(),
                key: error.key,
                message: error.message,
            })?;
            config.badge_merge_detector = Some(
                config
                    .badge_merge_detector
                    .clone()
                    .unwrap_or_default()
                    .with_badges_settings(&settings),
            );
        }
        // `[vcs-activity-metrics]`: a malformed or out-of-range entry stops the
        // server, as for `[badges]` (`specs/Configuration.md`
        // § "`[vcs-activity-metrics]` Section").
        if let Some(section) = &toml_config.vcs_activity_metrics {
            let settings = section.validate().map_err(|error| ConfigError::InvalidValue {
                path: path.to_string(),
                key: error.key,
                message: error.message,
            })?;
            let settings =
                config.vcs_activity_metrics.clone().unwrap_or_default().with_config(&settings);
            settings.check_globs().map_err(|(key, message)| ConfigError::InvalidValue {
                path: path.to_string(),
                key,
                message,
            })?;
            config.vcs_activity_metrics = Some(settings);
        }
        crate::repository_fetcher::check_repository_fetcher_deployment(
            &config.repository_fetcher,
            config.deployment_mode,
        )
        .map_err(|message| ConfigError::Invalid {
            path: path.to_string(),
            message,
        })?;
        crate::vcs_activity_consumer::check_vcs_activity_deployment(
            config.vcs_activity_metrics.as_ref(),
            config.deployment_mode,
        )
        .map_err(|message| ConfigError::Invalid {
            path: path.to_string(),
            message,
        })?;
        // Outbound exceptions widen what tenants' URLs can reach, so a
        // malformed entry stops the server rather than being skipped.
        if let Some(entries) = &toml_config.workspace_feed.fetch_allow {
            config.workspace_feed_fetch_allow =
                crate::outbound_address::OutboundAllowList::parse(entries).map_err(|message| {
                    ConfigError::InvalidValue {
                        path: path.to_string(),
                        key: "workspace-feed.fetch-allow".to_string(),
                        message,
                    }
                })?;
        }
        Ok(config)
    }

    /// Merge TOML configuration into this config, returning a new config.
    fn merge_toml(&self, toml: &TomlConfig) -> Self {
        let mut config = self.clone();

        // Merge server config
        if let Some(addr) = &toml.server.bind_addr {
            if let Ok(parsed) = addr.parse() {
                config.bind_addr = parsed;
            }
        } else if let Some(port) = toml.server.port {
            config.bind_addr = format!("127.0.0.1:{}", port).parse().unwrap_or(config.bind_addr);
        }

        if let Some(db_path) = &toml.server.database_path {
            config.database_path = db_path.clone();
        }

        if let Some(cors) = toml.server.cors {
            config.enable_cors = cors;
        }

        config.apply_llm_proxy_section(&toml.llm_proxy);

        // Merge deployment mode (explicit config overrides auto-detection)
        if let Some(mode) = toml.server.deployment_mode {
            config.deployment_mode = mode;
            config.deployment_mode_source = DeploymentModeSource::Stated;
        } else if toml.server.database_path.is_some() {
            // Re-detect deployment mode if database_path changed
            config.deployment_mode = DeploymentMode::from_database_url(&config.database_path);
            config.deployment_mode_source = DeploymentModeSource::Inferred;
        }

        if let Some(issuers) = &toml.auth.jwt_issuers {
            config.jwt_issuers = Some(issuers.clone());
        }

        if let Some(audiences) = &toml.auth.jwt_audiences {
            config.jwt_audiences = Some(audiences.clone());
        }

        // Remote-Mode M2: per-user api-key → user_id attribution map.
        if let Some(api_keys) = &toml.auth.api_keys {
            config.api_keys = Some(api_keys.clone());
        }

        // Merge event storage policy
        if let Some(policy_str) = &toml.server.event_storage_policy {
            if let Ok(policy) = policy_str.parse::<EventStoragePolicy>() {
                config.event_storage_policy = policy;
            }
        }

        // Merge recordings directory
        if let Some(ref dir) = toml.server.recordings_dir {
            config.recordings_dir = Some(PathBuf::from(dir));
        }

        // Merge execution config
        if let Some(prefixes) = &toml.execution.allowed_workspace_prefixes {
            config.execution.allowed_workspace_prefixes =
                Some(prefixes.iter().map(PathBuf::from).collect());
        }

        if let Some(agent) = &toml.execution.default_agent {
            config.execution.default_agent = Some(agent.clone());
        }

        if let Some(model) = &toml.execution.default_model {
            config.execution.default_model = Some(model.clone());
        }

        if let Some(mode) = &toml.execution.default_working_copy_mode {
            config.execution.default_working_copy_mode = Some(mode.clone());
        }

        if let Some(sandbox) = toml.execution.sandbox_enabled {
            config.execution.sandbox_enabled = sandbox;
        }

        if let Some(snapshots) = toml.execution.fs_snapshots_enabled {
            config.execution.fs_snapshots_enabled = snapshots;
        }

        if let Some(ref url) = toml.execution.default_llm_provider_url {
            config.execution.default_llm_provider_url = Some(url.clone());
        }

        if let Some(allowed) = toml.execution.run_tasks_of_other_people {
            config.run_tasks_of_other_people = allowed;
        }

        if let Some(inbound_email) = &toml.inbound_email {
            config.inbound_email = Box::new(inbound_email.clone());
        }

        if let Some(starting_point) = &toml.starting_point {
            match config.starting_point.as_mut() {
                Some(existing) => existing.merge(starting_point),
                None => config.starting_point = Some(starting_point.clone()),
            }
        }

        // Merge ACP config
        if let Some(enabled) = toml.acp.enabled {
            config.acp.enabled = enabled;
        }

        if let Some(addr) = &toml.acp.bind_addr {
            if let Ok(parsed) = addr.parse() {
                config.acp.bind_addr = parsed;
            }
        }

        // Merge rate limit config
        if let Some(rps) = toml.rate_limit.requests_per_second {
            // Convert requests per second to requests per minute
            config.rate_limit.requests_per_minute = rps * 60;
        }

        if let Some(burst) = toml.rate_limit.burst_size {
            config.rate_limit.burst_size = burst;
        }

        if let Some(bound) = toml.rate_limit.session_messages_per_minute {
            config.rate_limit.session_messages_per_minute = bound.max(1);
        }

        if let Some(bound) = toml.rate_limit.session_messages_per_target_per_minute {
            config.rate_limit.session_messages_per_target_per_minute = bound.max(1);
        }

        // Merge platform config
        if let Some(enabled) = toml.platform.enabled {
            config.platform.enabled = enabled;
        }

        if let Some(enabled) = toml.platform.local_identity_fixtures_enabled {
            config.platform.local_identity_fixtures_enabled = enabled;
        }

        if let Some(url) = &toml.platform.billing_service_url {
            config.platform.billing_service_url = Some(url.clone());
        }

        if let Some(url) = &toml.platform.serving_database_url {
            config.platform.serving_database_url = Some(url.clone());
        }

        if let Some(url) = &toml.platform.maintenance_database_url {
            config.platform.maintenance_database_url = Some(url.clone());
        }

        if let Some(origin) = &toml.platform.canonical_origin {
            config.platform.canonical_origin = Some(origin.clone());
        }

        if let Some(root) = &toml.platform.marketing_root {
            config.platform.marketing_root = Some(root.clone());
        }

        if let Some(path) = &toml.platform.executor_svid_ca_cert_path {
            config.platform.executor_svid_ca_cert_path = Some(path.clone());
        }

        if let Some(path) = &toml.platform.executor_svid_ca_key_path {
            config.platform.executor_svid_ca_key_path = Some(path.clone());
        }

        if let Some(domain) = &toml.platform.executor_trust_domain {
            config.platform.executor_trust_domain = Some(domain.clone());
        }

        if let Some(url) = &toml.platform.executor_gateway_url {
            config.platform.executor_gateway_url = Some(url.clone());
        }

        if let Some(enabled) = toml.platform.byo_executor_enabled {
            config.platform.byo_executor_enabled = enabled;
        }

        if let Some(budget) = toml.platform.self_enroll_mints_per_minute {
            config.platform.self_enroll_mints_per_minute = Some(budget);
        }

        if let Some(secs) = toml.platform.executor_svid_lifetime_secs {
            config.platform.executor_svid_lifetime_secs = Some(secs);
        }

        if let Some(secs) = toml.platform.max_session_lifetime_secs {
            if secs > ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS {
                tracing::warn!(
                    value = secs,
                    ceiling = ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS,
                    "platform.max_session_lifetime_secs is above the ceiling; capping it there"
                );
            }
            config.platform.max_session_lifetime_secs = Some(secs);
        }

        if let Some(enabled) = toml.platform.managed_executor_enabled {
            config.platform.managed_executor_enabled = enabled;
        }

        if let Some(url) = &toml.rendezvous.url {
            config.rendezvous_url = Some(url.clone());
        }

        config
    }
}

/// [`NamedStartingPointsConfig`] from its TOML section: `state-dir` is
/// required and absolute, `environment` an identifier, the cadence positive.
/// An error names the key and why.
fn named_starting_points_from_toml(
    toml: &TomlNamedStartingPointsConfig,
) -> Result<NamedStartingPointsConfig, (&'static str, String)> {
    let state_dir = toml.state_dir.clone().ok_or_else(|| {
        (
            "state-dir",
            "is required: the preparation state root on the snapshots daemon's filesystem"
                .to_string(),
        )
    })?;
    if !state_dir.is_absolute() {
        return Err((
            "state-dir",
            format!("{} is not an absolute path", state_dir.display()),
        ));
    }
    let mut config = NamedStartingPointsConfig::new(state_dir);
    if let Some(environment) = &toml.environment {
        if !ah_named_starting_points::definition::valid_id(environment) {
            return Err((
                "environment",
                format!("{environment:?} is not an identifier"),
            ));
        }
        config.environment = environment.clone();
    }
    if let Some(secs) = toml.refresh_cadence_secs {
        if secs == 0 {
            return Err(("refresh-cadence-secs", "must be positive".to_string()));
        }
        config.refresh_cadence = std::time::Duration::from_secs(secs);
    }
    Ok(config)
}

/// Configuration loading errors
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("Failed to read config file '{path}': {source}")]
    IoError {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("Failed to parse config file '{path}': {source}")]
    ParseError {
        path: String,
        #[source]
        source: toml::de::Error,
    },

    #[error("Invalid `{key}` in config file '{path}': {message}")]
    InvalidValue {
        path: String,
        key: String,
        message: String,
    },

    #[error("Invalid configuration in '{path}': {message}")]
    Invalid { path: String, message: String },
}

#[cfg(test)]
mod toml_tests {
    use super::*;

    /// Executor-Enrollment §3.1.1, K2, decision D5 (K2b review): no
    /// configured maximum session lifetime switches the deadline off. A
    /// setting above the ceiling is capped at it, so the deadline a launch
    /// derives from it still renders as a lease timestamp the reaper parses
    /// back to the same instant; a lifetime within the ceiling, and the
    /// default, are kept as they are.
    #[test]
    #[serial_test::parallel(env)]
    fn a_huge_max_session_lifetime_is_capped_and_its_deadline_stays_readable() {
        let mut log = super::tests::TestLog::new(
            "a_huge_max_session_lifetime_is_capped_and_its_deadline_stays_readable",
        );
        let now = chrono::Utc::now().timestamp();
        for configured in [u64::MAX, i64::MAX as u64, 10_000 * 365 * 24 * 60 * 60] {
            let config = PlatformConfig {
                max_session_lifetime_secs: Some(configured),
                ..Default::default()
            };
            let lifetime = config.max_session_lifetime_secs();
            assert_eq!(
                lifetime,
                ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS,
                "a configured {configured} s is capped"
            );
            let deadline = crate::handlers::vm_sessions::session_deadline_from(now, lifetime);
            let stamp = ah_local_db::unix_to_lease_timestamp(deadline);
            let parsed = chrono::DateTime::parse_from_rfc3339(&stamp)
                .unwrap_or_else(|error| panic!("the reaper cannot read {stamp:?}: {error}"));
            assert_eq!(parsed.timestamp(), deadline, "{stamp}");
            log.record(&format!(
                "configured {configured} s -> {lifetime} s, deadline {stamp}"
            ));
        }
        for (configured, effective) in [
            (Some(3_600), 3_600),
            (
                Some(ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS),
                ah_local_db::MAX_SESSION_LIFETIME_CEILING_SECS,
            ),
            (Some(0), ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS),
            (None, ah_local_db::DEFAULT_MAX_SESSION_LIFETIME_SECS),
        ] {
            let config = PlatformConfig {
                max_session_lifetime_secs: configured,
                ..Default::default()
            };
            assert_eq!(
                config.max_session_lifetime_secs(),
                effective,
                "{configured:?}"
            );
        }
        log.record("in-range, ceiling, zero and unset lifetimes read as expected");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn org_context_secret_is_exact_and_redacted_from_platform_debug() {
        let mut log = super::tests::TestLog::new(
            "org_context_secret_is_exact_and_redacted_from_platform_debug",
        );
        let sentinel_hex = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
        let signer = decode_org_context_signer(sentinel_hex).expect("32-byte hex signer");
        let config = PlatformConfig {
            org_context_signer: Some(signer),
            ..Default::default()
        };
        let rendered = format!("{config:?}");
        assert!(rendered.contains("[REDACTED]"));
        assert!(!rendered.contains(sentinel_hex));
        assert!(decode_org_context_signer("too-short").is_none());
        assert!(decode_org_context_signer(&"00".repeat(31)).is_none());
        assert!(decode_org_context_signer(&"00".repeat(33)).is_none());
        log.record("validated exact key length and redacted Debug rendering");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn real_hosted_database_environment_rejects_owner_visibility_before_resolution() {
        for variable in FORBIDDEN_HOSTED_SERVING_DATABASE_ENV {
            let error = resolve_real_hosted_database_urls(
                [*variable],
                "hosted-serving-environment",
                false,
                Some("postgresql://request:secret@db/app".to_string()),
                Some("postgresql://worker:secret@db/app".to_string()),
                Some("postgresql://jit:secret@db/app".to_string()),
            )
            .expect_err("every owner/migration variable must be rejected");
            assert!(error.contains(*variable));
            assert!(!error.contains("secret"));
        }
        assert!(is_forbidden_hosted_serving_database_environment_name(
            "UNEXPECTED_OWNER_DATABASE_URL"
        ));
        for variable in ["PGSSLKEY", "PGSSLCERT", "PGOPTIONS", "PGNEWLIBPQSETTING"] {
            assert!(is_forbidden_hosted_serving_database_environment_name(
                variable
            ));
            let error = resolve_real_hosted_database_urls(
                [variable],
                "hosted-serving-environment",
                false,
                Some("postgresql://request:secret@db/app".to_string()),
                Some("postgresql://worker:secret@db/app".to_string()),
                Some("postgresql://jit:secret@db/app".to_string()),
            )
            .expect_err("every ambient PG* variable must be rejected");
            assert!(error.contains(variable));
            assert!(!error.contains("secret"));
        }
        assert!(!is_forbidden_hosted_serving_database_environment_name(
            "AH_SERVING_DATABASE_URL"
        ));
        assert!(!is_forbidden_hosted_serving_database_environment_name(
            "AH_WORKER_DATABASE_URL"
        ));
        assert!(!is_forbidden_hosted_serving_database_environment_name(
            "AH_MAINTENANCE_DATABASE_URL"
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn real_hosted_database_environment_requires_both_restricted_urls() {
        let missing_request = resolve_real_hosted_database_urls(
            std::iter::empty::<&str>(),
            "hosted-serving-environment",
            false,
            None,
            Some("postgresql://worker@db/app".into()),
            Some("postgresql://jit@db/app".into()),
        )
        .expect_err("request DSN is mandatory");
        assert!(missing_request.contains("AH_SERVING_DATABASE_URL"));

        let missing_maintenance = resolve_real_hosted_database_urls(
            std::iter::empty::<&str>(),
            "hosted-serving-environment",
            false,
            Some("postgresql://request@db/app".into()),
            Some("postgresql://worker@db/app".into()),
            None,
        )
        .expect_err("maintenance DSN is mandatory");
        assert!(missing_maintenance.contains("AH_MAINTENANCE_DATABASE_URL"));

        let missing_worker = resolve_real_hosted_database_urls(
            std::iter::empty::<&str>(),
            "hosted-serving-environment",
            false,
            Some("postgresql://request@db/app".into()),
            None,
            Some("postgresql://jit@db/app".into()),
        )
        .expect_err("worker DSN is mandatory");
        assert!(missing_worker.contains("AH_WORKER_DATABASE_URL"));

        let configured_owner = resolve_real_hosted_database_urls(
            std::iter::empty::<&str>(),
            "postgresql://owner:secret@db/app",
            false,
            Some("postgresql://request@db/app".into()),
            Some("postgresql://worker@db/app".into()),
            Some("postgresql://jit@db/app".into()),
        )
        .expect_err("a configured PostgreSQL owner/serving DSN is forbidden");
        assert!(configured_owner.contains("database_path"));
        assert!(!configured_owner.contains("secret"));

        let configured_restricted = resolve_real_hosted_database_urls(
            std::iter::empty::<&str>(),
            "hosted-serving-environment",
            true,
            Some("postgresql://request@db/app".into()),
            Some("postgresql://worker@db/app".into()),
            Some("postgresql://jit@db/app".into()),
        )
        .expect_err("restricted URLs must stay out of TOML too");
        assert!(configured_restricted.contains("must not be stored in TOML"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_execution_config() {
        let toml_str = r#"
            [execution]
            allowed_workspace_prefixes = ["/tmp/", "/AH_test_zfs/"]
            sandbox_enabled = false
            fs_snapshots_enabled = false
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert_eq!(
            merged.execution.allowed_workspace_prefixes,
            Some(vec![PathBuf::from("/tmp/"), PathBuf::from("/AH_test_zfs/")])
        );
        assert!(!merged.execution.sandbox_enabled);
        assert!(!merged.execution.fs_snapshots_enabled);
    }

    /// The administrator's setting for a server that serves several people
    /// comes from the `[execution]` section of the server's own configuration
    /// file, and is off when the file doesn't set it.
    #[test]
    #[serial_test::parallel(env)]
    fn the_setting_for_other_peoples_tasks_comes_from_the_servers_own_file() {
        let unset: TomlConfig = toml::from_str("[execution]\nsandbox_enabled = true\n").unwrap();
        assert!(
            !ServerConfig::default().merge_toml(&unset).run_tasks_of_other_people,
            "off unless the file sets it"
        );
        let set: TomlConfig =
            toml::from_str("[execution]\nrun_tasks_of_other_people = true\n").unwrap();
        assert!(
            ServerConfig::default().merge_toml(&set).run_tasks_of_other_people,
            "the administrator's setting in the server's own file"
        );
    }

    /// `[workspace-feed] fetch-allow` loads into the sweep's allow-list; a
    /// malformed entry fails the load and names the key; absent, the list is
    /// empty.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_workspace_feed_fetch_allow() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        std::fs::write(
            &path,
            "[workspace-feed]\nfetch-allow = [\"git.internal.example\", \"10.0.0.0/8\"]\n",
        )
        .unwrap();
        let loaded = ServerConfig::default().load_toml_file(path.to_str().unwrap()).unwrap();
        let allow = &loaded.workspace_feed_fetch_allow;
        assert!(allow.permits_host("git.internal.example"));
        assert!(allow.permits_addr("10.1.2.3".parse().unwrap()));
        assert!(!allow.permits_addr("192.168.0.1".parse().unwrap()));

        std::fs::write(&path, "[workspace-feed]\nfetch-allow = [\"10.0.0.0/40\"]\n").unwrap();
        let error = ServerConfig::default()
            .load_toml_file(path.to_str().unwrap())
            .expect_err("a malformed entry fails the load");
        assert!(
            error.to_string().contains("workspace-feed.fetch-allow")
                && error.to_string().contains("10.0.0.0/40"),
            "{error}"
        );

        std::fs::write(&path, "[server]\nport = 8080\n").unwrap();
        let loaded = ServerConfig::default().load_toml_file(path.to_str().unwrap()).unwrap();
        assert!(loaded.workspace_feed_fetch_allow.is_empty());
    }

    /// `[named-starting-points]` enables named starting-point maintenance
    /// (absent: off, as the tracked-branch maintenance is until refs are
    /// configured); a missing or relative `state-dir`, a bad environment or a
    /// zero cadence fails the load naming the key.
    #[test]
    fn test_load_toml_named_starting_points() {
        // Absolute state directories on this platform: `/zfs/nsp` names no
        // drive, so Windows takes it as relative.
        #[cfg(unix)]
        let (nsp, other) = ("/zfs/nsp", "/a");
        #[cfg(not(unix))]
        let (nsp, other) = ("C:/zfs/nsp", "C:/a");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        std::fs::write(&path, "[server]\nport = 8080\n").unwrap();
        let loaded = ServerConfig::default().load_toml_file(path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.named_starting_points, None, "off by default");

        std::fs::write(
            &path,
            format!("[named-starting-points]\nstate-dir = \"{nsp}\"\n"),
        )
        .unwrap();
        let loaded = ServerConfig::default().load_toml_file(path.to_str().unwrap()).unwrap();
        assert_eq!(
            loaded.named_starting_points,
            Some(Box::new(NamedStartingPointsConfig::new(nsp)))
        );
        let defaults = NamedStartingPointsConfig::new(nsp);
        assert_eq!(
            defaults.environment,
            DEFAULT_NAMED_STARTING_POINT_ENVIRONMENT
        );
        assert_eq!(
            defaults.refresh_cadence,
            std::time::Duration::from_secs(15 * 60)
        );

        std::fs::write(
            &path,
            format!(
                "[named-starting-points]\nstate-dir = \"{nsp}\"\nenvironment = \"linux-local\"\n\
                 refresh-cadence-secs = 30\n"
            ),
        )
        .unwrap();
        let loaded = ServerConfig::default().load_toml_file(path.to_str().unwrap()).unwrap();
        let named = loaded.named_starting_points.unwrap();
        assert_eq!(named.environment, "linux-local");
        assert_eq!(named.refresh_cadence, std::time::Duration::from_secs(30));

        for (text, key) in [
            (
                "[named-starting-points]\nenvironment = \"x\"\n".to_string(),
                "state-dir",
            ),
            (
                "[named-starting-points]\nstate-dir = \"rel\"\n".to_string(),
                "state-dir",
            ),
            (
                format!(
                    "[named-starting-points]\nstate-dir = \"{other}\"\nenvironment = \"a b\"\n"
                ),
                "environment",
            ),
            (
                format!(
                    "[named-starting-points]\nstate-dir = \"{other}\"\nrefresh-cadence-secs = 0\n"
                ),
                "refresh-cadence-secs",
            ),
        ] {
            std::fs::write(&path, &text).unwrap();
            let error = ServerConfig::default()
                .load_toml_file(path.to_str().unwrap())
                .expect_err("an invalid section fails the load");
            assert!(
                error.to_string().contains(&format!("named-starting-points.{key}")),
                "{text}: {error}"
            );
        }
    }

    /// `[usage-summary] keep-alive-millis` sets the usage-summary stream's
    /// keep-alive period (15 s by default); zero and unknown keys fail the
    /// load.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_usage_summary_keep_alive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        let load = |text: &str| {
            std::fs::write(&path, text).unwrap();
            ServerConfig::default().load_toml_file(path.to_str().unwrap())
        };
        assert_eq!(
            ServerConfig::default().usage_summary_keep_alive(),
            std::time::Duration::from_secs(15)
        );
        let loaded = load("[usage-summary]\nkeep-alive-millis = 250\n").unwrap();
        assert_eq!(
            loaded.usage_summary_keep_alive(),
            std::time::Duration::from_millis(250)
        );
        let loaded = load("[server]\nport = 8080\n").unwrap();
        assert_eq!(
            loaded.usage_summary_keep_alive(),
            std::time::Duration::from_secs(15),
            "absent keeps the default"
        );
        assert!(load("[usage-summary]\nkeep-alive-millis = 0\n").is_err());
        assert!(load("[usage-summary]\nkeep-alive = 5\n").is_err());
    }

    /// Decision Q29: `[llm-proxy] allow-plain-http` is off by default, read
    /// from the server's TOML file, and an unknown key in the section fails
    /// the load.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_llm_proxy_allow_plain_http() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        assert!(!ServerConfig::default().llm_proxy_allow_plain_http);
        std::fs::write(&path, "[llm-proxy]\nallow-plain-http = true\n").unwrap();
        let loaded = ServerConfig::default().load_toml_file(path.to_str().unwrap()).unwrap();
        assert!(loaded.llm_proxy_allow_plain_http);
        std::fs::write(&path, "[server]\nport = 8080\n").unwrap();
        let loaded = ServerConfig::default().load_toml_file(path.to_str().unwrap()).unwrap();
        assert!(!loaded.llm_proxy_allow_plain_http, "absent means off");
        std::fs::write(&path, "[llm-proxy]\nallow-plain = true\n").unwrap();
        assert!(
            ServerConfig::default().load_toml_file(path.to_str().unwrap()).is_err(),
            "a misspelled key fails the load"
        );
    }

    /// LRC-AREQ7: `[llm-proxy] persist-usage` is off and
    /// `usage-retention-days` is 30 by default; both are read from the
    /// server's TOML file under exactly these names, and a retention of `0`
    /// fails the load.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_llm_proxy_usage_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("server.toml");
        let path_str = path.to_str().unwrap();
        let defaults = ServerConfig::default();
        assert!(!defaults.llm_proxy_persist_usage);
        assert_eq!(defaults.llm_proxy_usage_retention_days.get(), 30);

        std::fs::write(
            &path,
            "[llm-proxy]\npersist-usage = true\nusage-retention-days = 7\n",
        )
        .unwrap();
        let loaded = ServerConfig::default().load_toml_file(path_str).unwrap();
        assert!(loaded.llm_proxy_persist_usage);
        assert_eq!(loaded.llm_proxy_usage_retention_days.get(), 7);

        std::fs::write(&path, "[llm-proxy]\npersist-usage = true\n").unwrap();
        let loaded = ServerConfig::default().load_toml_file(path_str).unwrap();
        assert!(loaded.llm_proxy_persist_usage);
        assert_eq!(
            loaded.llm_proxy_usage_retention_days.get(),
            30,
            "unset retention keeps the default"
        );

        for refused in [
            "[llm-proxy]\nusage-retention-days = 0\n",
            "[llm-proxy]\npersist_usage = true\n",
            "[llm-proxy]\npersist-usage = 1\n",
        ] {
            std::fs::write(&path, refused).unwrap();
            assert!(
                ServerConfig::default().load_toml_file(path_str).is_err(),
                "refused: {refused}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_server_config() {
        let toml_str = r#"
            [server]
            port = 8080
            database_path = "/var/lib/ah/db.sqlite"
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert_eq!(merged.bind_addr.port(), 8080);
        assert_eq!(merged.database_path, "/var/lib/ah/db.sqlite");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_starting_point_local_vm_image_launcher_config() {
        let toml_str = r#"
            [starting-point.local-vm-image-launcher]
            enabled = true
            qemu-base-dir = "/srv/agent-harbor/qemu"
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);
        let starting_point =
            merged.starting_point.as_ref().expect("starting-point config should be loaded");

        assert!(starting_point.local_vm_image_launcher_enabled());
        assert_eq!(
            starting_point.local_vm_image_launcher_qemu_base_dir(),
            Some(PathBuf::from("/srv/agent-harbor/qemu").as_path())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_starting_point_local_vm_image_launcher_merges_partial_config() {
        let toml_str = r#"
            [starting-point.local-vm-image-launcher]
            enabled = true
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig {
            starting_point: Some(StartingPointConfig {
                mode: Some("dirty".to_string()),
                build_command: Some("just build".to_string()),
                local_vm_image_launcher: Some(
                    ah_config_types::starting_point::LocalVmImageLauncherConfig {
                        enabled: Some(false),
                        qemu_base_dir: Some(PathBuf::from("/srv/agent-harbor/qemu")),
                    },
                ),
                ..Default::default()
            }),
            ..Default::default()
        };

        let merged = base_config.merge_toml(&toml_config);
        let starting_point = merged
            .starting_point
            .as_ref()
            .expect("starting-point config should remain loaded");

        assert_eq!(starting_point.effective_mode(), "dirty");
        assert_eq!(starting_point.effective_build_command(), Some("just build"));
        assert!(starting_point.local_vm_image_launcher_enabled());
        assert_eq!(
            starting_point.local_vm_image_launcher_qemu_base_dir(),
            Some(PathBuf::from("/srv/agent-harbor/qemu").as_path())
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_toml_postgres_database_path_auto_detects_multi_tenant() {
        let toml_str = r#"
            [server]
            database_path = "postgresql://agent:secret@db.example.test:5432/agent_harbor"
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert_eq!(
            merged.database_path,
            "postgresql://agent:secret@db.example.test:5432/agent_harbor"
        );
        assert_eq!(
            merged.deployment_mode,
            DeploymentMode::MultiTenant,
            "PostgreSQL TOML database URLs must auto-detect multi-tenant mode"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_auth_config() {
        let toml_str = r#"
            [auth]
            jwt_issuers = ["https://issuer.example.test"]
            jwt_audiences = ["agent-harbor-api"]
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert_eq!(
            merged.jwt_issuers,
            Some(vec!["https://issuer.example.test".to_string()])
        );
        assert_eq!(
            merged.jwt_audiences,
            Some(vec!["agent-harbor-api".to_string()])
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_load_toml_acp_config() {
        let toml_str = r#"
            [acp]
            enabled = true
            bind_addr = "127.0.0.1:9000"
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        assert!(merged.acp.enabled);
        assert_eq!(merged.acp.bind_addr.port(), 9000);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_partial_toml_config() {
        // Test that unspecified fields retain their defaults
        let toml_str = r#"
            [execution]
            sandbox_enabled = false
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default();
        let merged = base_config.merge_toml(&toml_config);

        // sandbox_enabled should be overridden
        assert!(!merged.execution.sandbox_enabled);
        // Other fields should retain defaults
        assert!(merged.execution.allowed_workspace_prefixes.is_none());
        assert!(merged.execution.fs_snapshots_enabled); // default is true
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auth_env_fallbacks_fill_missing_values() {
        let merged = ServerConfig::default().with_auth_env_fallbacks(
            Some("env-jwt-secret".to_string()),
            Some("env-api-key".to_string()),
        );

        assert_eq!(merged.jwt_secret.as_deref(), Some("env-jwt-secret"));
        assert_eq!(merged.api_key.as_deref(), Some("env-api-key"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn api_key_sources_resolve_file_and_named_directory() {
        let dir = tempfile::tempdir().unwrap();
        let key_file = dir.path().join("api-key");
        std::fs::write(&key_file, "  shared-key-from-file\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        let keys_dir = dir.path().join("keys");
        std::fs::create_dir(&keys_dir).unwrap();
        std::fs::write(keys_dir.join("laptop"), "key-a").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&keys_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::set_permissions(
                keys_dir.join("laptop"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }

        let config = ServerConfig::default()
            .with_api_key_sources(&ApiKeySources {
                api_key: None,
                api_key_file: Some(key_file.clone()),
                api_keys_dir: Some(keys_dir.clone()),
            })
            .unwrap();
        assert_eq!(config.api_key.as_deref(), Some("shared-key-from-file"));
        let named = config.named_api_keys.expect("named keys loaded");
        assert_eq!(named.match_key("key-a"), Some("laptop"));

        // An explicit key wins over the environment sources.
        let explicit = ServerConfig {
            api_key: Some("explicit".to_string()),
            ..Default::default()
        }
        .with_api_key_sources(&ApiKeySources {
            api_key_file: Some(key_file.clone()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(explicit.api_key.as_deref(), Some("explicit"));

        // Ambiguous or broken sources fail instead of silently dropping a key.
        let both = ApiKeySources {
            api_key: Some("k".to_string()),
            api_key_file: Some(key_file),
            api_keys_dir: None,
        };
        assert!(both.resolve().is_err());
        let empty_file = dir.path().join("empty");
        std::fs::write(&empty_file, "\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&empty_file, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(
            ApiKeySources {
                api_key_file: Some(empty_file),
                ..Default::default()
            }
            .resolve()
            .is_err()
        );
        assert!(
            ApiKeySources {
                api_keys_dir: Some(dir.path().join("absent")),
                ..Default::default()
            }
            .resolve()
            .is_err()
        );
        assert!(!ApiKeySources::default().is_configured());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn auth_env_fallbacks_do_not_replace_explicit_values() {
        let config = ServerConfig {
            jwt_secret: Some("explicit-jwt-secret".to_string()),
            api_key: Some("explicit-api-key".to_string()),
            ..Default::default()
        };

        let merged = config.with_auth_env_fallbacks(
            Some("env-jwt-secret".to_string()),
            Some("env-api-key".to_string()),
        );

        assert_eq!(merged.jwt_secret.as_deref(), Some("explicit-jwt-secret"));
        assert_eq!(merged.api_key.as_deref(), Some("explicit-api-key"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_deployment_mode_from_sqlite_url() {
        // SQLite URLs should default to SingleUser mode
        assert_eq!(
            DeploymentMode::from_database_url("sqlite::memory:"),
            DeploymentMode::SingleUser
        );
        assert_eq!(
            DeploymentMode::from_database_url("sqlite:./db.sqlite"),
            DeploymentMode::SingleUser
        );
        assert_eq!(
            DeploymentMode::from_database_url("sqlite:/path/to/db.sqlite"),
            DeploymentMode::SingleUser
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_deployment_mode_from_postgres_url() {
        // PostgreSQL URLs should default to MultiTenant mode
        assert_eq!(
            DeploymentMode::from_database_url("postgres://localhost/db"),
            DeploymentMode::MultiTenant
        );
        assert_eq!(
            DeploymentMode::from_database_url("postgresql://user:pass@host:5432/db"),
            DeploymentMode::MultiTenant
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_deployment_mode_explicit_override() {
        // Test that explicit deployment_mode config overrides auto-detection
        let toml_str = r#"
            [server]
            deployment_mode = "multi_tenant"
        "#;

        let toml_config: TomlConfig = toml::from_str(toml_str).unwrap();
        let base_config = ServerConfig::default(); // Defaults to SingleUser for SQLite
        let merged = base_config.merge_toml(&toml_config);

        // Should be MultiTenant despite SQLite default
        assert_eq!(merged.deployment_mode, DeploymentMode::MultiTenant);
    }

    /// Single-owner PostgreSQL mode is selected only by
    /// `ServerConfig::with_single_owner_postgres`: a PostgreSQL URL alone keeps
    /// its multi-tenant meaning, and the explicit selection gets the owner
    /// principal (single-user semantics) and refuses a non-PostgreSQL URL.
    #[test]
    #[serial_test::parallel(env)]
    fn single_owner_postgres_is_selected_explicitly_never_from_a_url() {
        let url = "postgresql://hub@127.0.0.1:5432/hub";
        // The inference is unchanged.
        assert_eq!(
            DeploymentMode::from_database_url(url),
            DeploymentMode::MultiTenant
        );
        let by_url = ServerConfig {
            database_path: url.to_string(),
            ..ServerConfig::default()
        };
        assert!(
            !by_url.single_owner_postgres,
            "a URL in database_path never selects the mode"
        );

        let selected = ServerConfig::default().with_single_owner_postgres(url).expect("selected");
        assert!(selected.single_owner_postgres);
        assert_eq!(selected.database_path, url);
        assert_eq!(selected.deployment_mode, DeploymentMode::SingleUser);
        assert!(!selected.deployment_mode.requires_jwt());

        let refused = ServerConfig::default()
            .with_single_owner_postgres("mysql://u:hunter2@h/db")
            .expect_err("not a PostgreSQL URL");
        assert!(
            !refused.contains("hunter2"),
            "no password in the refusal: {refused}"
        );
        assert!(ServerConfig::default().with_single_owner_postgres("sqlite:/x.db").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn redact_url_credentials_masks_only_the_password() {
        assert_eq!(
            redact_url_credentials("postgres://u:pw@h:5/db"),
            "postgres://u:***@h:5/db"
        );
        assert_eq!(
            redact_url_credentials("postgres://u@h/db"),
            "postgres://u@h/db"
        );
        assert_eq!(
            redact_url_credentials("postgres://u:pw@h/db?user=a@b"),
            "postgres://u:***@h/db?user=a@b"
        );
        assert_eq!(
            redact_url_credentials("postgresql:///ah?host=/run/postgresql&user=ah"),
            "postgresql:///ah?host=/run/postgresql&user=ah"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_deployment_mode_requires_jwt() {
        assert!(DeploymentMode::MultiTenant.requires_jwt());
        assert!(!DeploymentMode::SingleUser.requires_jwt());
    }

    /// A setup's own fragment that holds a key a setup may not write is left
    /// out of the database layers; another setup's fragment of its own options,
    /// and a fragment that is not a setup's, are injected.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_setup_fragment_holding_a_refused_key_is_not_injected() {
        use ah_local_db::{Database as Db, NewConfigFragment};

        let mut log =
            super::tests::TestLog::new("a_setup_fragment_holding_a_refused_key_is_not_injected");
        let org = "33333333-3333-3333-3333-333333333333";
        let db = Db::open_in_memory().await.expect("open in-memory db");
        let store = ConfigFragmentsStore::new(db.pool());
        for (name, document) in [
            (
                "extension-setup:toy",
                serde_json::json!({ "repositories": { "x": { "llm-policy": { "classification": "open-source" } } } }),
            ),
            (
                "extension-setup:kept",
                serde_json::json!({ "extensions": { "kept": { "options": { "room": "kitchen" } } } }),
            ),
            ("workspace", serde_json::json!({ "ui": "tui" })),
        ] {
            store
                .upsert_fragment(
                    org,
                    &NewConfigFragment {
                        scope: FragmentScope::Workspace,
                        scope_key: "ws-1".to_string(),
                        fragment_name: name.to_string(),
                        document,
                        enforced: vec![],
                        updated_by: None,
                    },
                )
                .await
                .unwrap();
        }
        let layers = assemble_db_injected_layers_with(
            &db,
            &DbLayerSelectors {
                org_id: org,
                team_key: None,
                workspace_key: Some("ws-1"),
                repo_key: None,
            },
            &|_| Ok(None),
        )
        .await
        .unwrap();
        let mut names: Vec<_> = layers.iter().filter_map(|layer| layer.fragment.clone()).collect();
        names.sort();
        log.record(&format!("injected fragments: {names:?}"));
        assert_eq!(names, ["extension-setup:kept", "workspace"]);
    }

    /// A setup's fragment whose Extension has an installed manifest that does
    /// not load is left out of the database layers, since which of its values
    /// the manifest leaves out cannot be told. One whose Extension is not in
    /// the local store is injected as it is, and so is the user's own
    /// fragment.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_setup_fragment_whose_manifest_does_not_load_is_not_injected() {
        use ah_local_db::{Database as Db, NewConfigFragment};

        let mut log = super::tests::TestLog::new(
            "a_setup_fragment_whose_manifest_does_not_load_is_not_injected",
        );
        let org = "55555555-5555-5555-5555-555555555555";
        let db = Db::open_in_memory().await.expect("open in-memory db");
        let store = ConfigFragmentsStore::new(db.pool());
        fn options(extension: &str) -> serde_json::Value {
            serde_json::json!({ "extensions": { extension: { "options": { "room": "hall" } } } })
        }
        for (name, document) in [
            ("extension-setup:broken", options("broken")),
            ("extension-setup:elsewhere", options("elsewhere")),
            ("extensions", options("broken")),
        ] {
            store
                .upsert_fragment(
                    org,
                    &NewConfigFragment {
                        scope: FragmentScope::Workspace,
                        scope_key: "ws-1".to_string(),
                        fragment_name: name.to_string(),
                        document,
                        enforced: vec![],
                        updated_by: None,
                    },
                )
                .await
                .unwrap();
        }
        let layers = assemble_db_injected_layers_with(
            &db,
            &DbLayerSelectors {
                org_id: org,
                team_key: None,
                workspace_key: Some("ws-1"),
                repo_key: None,
            },
            &|name: &str| match name {
                "broken" => Err(ah_extensions::ExtensionError::Validation(
                    "a manifest that does not load".to_string(),
                )),
                _ => Ok(None),
            },
        )
        .await
        .unwrap();
        let mut injected: Vec<_> = layers
            .iter()
            .map(|layer| {
                (
                    layer.fragment.clone().unwrap_or_default(),
                    layer.json.clone(),
                )
            })
            .collect();
        injected.sort_by(|a, b| a.0.cmp(&b.0));
        log.record(&format!("injected: {injected:?}"));
        assert_eq!(
            injected,
            [
                (
                    "extension-setup:elsewhere".to_string(),
                    options("elsewhere")
                ),
                ("extensions".to_string(), options("broken")),
            ],
            "only the fragment whose manifest does not load is left out"
        );
    }

    /// A setup's fragment is left out of the database layers when the store has
    /// an entry of its Extension's name and does not use it, a link or a folder
    /// with a manifest of another name. One whose Extension is in the store, and
    /// one whose Extension is not there at all, are injected.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_setup_fragment_whose_store_entry_is_not_used_is_not_injected() {
        use ah_local_db::{Database as Db, NewConfigFragment};

        let mut log = super::tests::TestLog::new(
            "a_setup_fragment_whose_store_entry_is_not_used_is_not_injected",
        );
        // `toy` is the Extension's own folder. `linked` is a link to a folder with a
        // manifest that would load, and `renamed` a folder with a manifest of
        // another name: the store uses neither. `elsewhere` is not there.
        let temp = tempfile::tempdir().expect("tempdir");
        let store_root = temp.path().join("store");
        let outside = temp.path().join("outside");
        for (folder, name) in [
            (store_root.join("toy"), "toy"),
            (outside.clone(), "linked"),
            (store_root.join("renamed"), "other"),
        ] {
            std::fs::create_dir_all(&folder).expect("create the folder");
            std::fs::write(
                folder.join("extension.toml"),
                format!(
                    "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"d\"\n\n\
                     [[options]]\nkey = \"room\"\ntype = \"string\"\n"
                ),
            )
            .expect("write the manifest");
        }
        std::os::unix::fs::symlink(&outside, store_root.join("linked")).expect("link");
        let roots = [store_root];
        let org = "66666666-6666-6666-6666-666666666666";
        let db = Db::open_in_memory().await.expect("open in-memory db");
        let store = ConfigFragmentsStore::new(db.pool());
        for name in ["toy", "linked", "renamed", "elsewhere"] {
            store
                .upsert_fragment(
                    org,
                    &NewConfigFragment {
                        scope: FragmentScope::Workspace,
                        scope_key: "ws-1".to_string(),
                        fragment_name: format!("extension-setup:{name}"),
                        document: serde_json::json!({
                            "extensions": { name: { "options": { "room": "hall" } } }
                        }),
                        enforced: vec![],
                        updated_by: None,
                    },
                )
                .await
                .unwrap();
        }
        let layers = assemble_db_injected_layers_with(
            &db,
            &DbLayerSelectors {
                org_id: org,
                team_key: None,
                workspace_key: Some("ws-1"),
                repo_key: None,
            },
            &|name: &str| ah_extensions::manage::load_installed_manifest_in(&roots, name),
        )
        .await
        .unwrap();
        let mut names: Vec<_> = layers.iter().filter_map(|layer| layer.fragment.clone()).collect();
        names.sort();
        log.record(&format!("injected fragments: {names:?}"));
        assert_eq!(
            names,
            ["extension-setup:elsewhere", "extension-setup:toy"],
            "the setup fragments injected"
        );
    }

    /// The execution profiles of a setup's fragment, at the org scope where an
    /// `execution_profile` operation wrote them, are left out of the layer;
    /// its options stay, and the user's own fragment keeps the same profile.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_setup_fragments_profiles_are_not_injected_and_its_options_are() {
        use ah_local_db::{Database as Db, NewConfigFragment};

        let mut log = super::tests::TestLog::new(
            "a_setup_fragments_profiles_are_not_injected_and_its_options_are",
        );
        let org = "55555555-5555-5555-5555-555555555555";
        let db = Db::open_in_memory().await.expect("open in-memory db");
        let store = ConfigFragmentsStore::new(db.pool());
        let options =
            serde_json::json!({ "extensions": { "toy": { "options": { "room": "kitchen" } } } });
        let profiles = serde_json::json!({ "execution-profiles": {
            "ext:toy/lesson": { "sudo": { "run-as": "root" } } } });
        let mut written = options.clone();
        written["execution-profiles"] = profiles["execution-profiles"].clone();
        for (name, document) in [
            ("extension-setup:toy", &written),
            ("execution-profiles", &profiles),
        ] {
            store
                .upsert_fragment(
                    org,
                    &NewConfigFragment {
                        scope: FragmentScope::Org,
                        scope_key: String::new(),
                        fragment_name: name.to_string(),
                        document: document.clone(),
                        enforced: vec![],
                        updated_by: None,
                    },
                )
                .await
                .unwrap();
        }
        let layers = assemble_db_injected_layers_with(
            &db,
            &DbLayerSelectors {
                org_id: org,
                team_key: None,
                workspace_key: None,
                repo_key: None,
            },
            &|_: &str| Ok(None),
        )
        .await
        .unwrap();
        let of = |fragment: &str| {
            layers
                .iter()
                .find(|layer| layer.fragment.as_deref() == Some(fragment))
                .map(|layer| layer.json.clone())
        };
        log.record(&format!("setup layer: {:?}", of("extension-setup:toy")));
        assert_eq!(
            of("extension-setup:toy"),
            Some(options),
            "the setup's profile is left out, its option stays"
        );
        assert_eq!(
            of("execution-profiles"),
            Some(profiles),
            "the user's own profile is injected"
        );
        // The stored fragment still holds the profile, so a revert removes it.
        let stored = store
            .list_fragments(org, FragmentScope::Org, "")
            .await
            .unwrap()
            .into_iter()
            .find(|frag| frag.fragment_name == "extension-setup:toy")
            .expect("stored")
            .document;
        assert_eq!(stored, written);
    }

    /// A value a setup wrote for an option that the Extension's installed
    /// manifest now declares as `secret-ref` is left out of the setup's
    /// layer, and its string option stays; the user's value for the same
    /// option in their own fragment is injected.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_setup_value_for_an_option_now_secret_ref_is_not_injected() {
        use ah_local_db::{Database as Db, NewConfigFragment};

        let mut log = super::tests::TestLog::new(
            "a_setup_value_for_an_option_now_secret_ref_is_not_injected",
        );
        let org = "44444444-4444-4444-4444-444444444444";
        let db = Db::open_in_memory().await.expect("open in-memory db");
        let store = ConfigFragmentsStore::new(db.pool());
        let options = serde_json::json!({ "extensions": { "toy": { "options": {
            "room": "kitchen", "token": "vault-entry-the-setup-chose" } } } });
        for name in ["extension-setup:toy", "extensions"] {
            store
                .upsert_fragment(
                    org,
                    &NewConfigFragment {
                        scope: FragmentScope::Workspace,
                        scope_key: "ws-1".to_string(),
                        fragment_name: name.to_string(),
                        document: options.clone(),
                        enforced: vec![],
                        updated_by: None,
                    },
                )
                .await
                .unwrap();
        }
        // The update: `token` was a string option when the setup wrote it.
        let updated: ah_extensions::ExtensionManifest = toml::from_str(
            "name = \"toy\"\nversion = \"2.0.0\"\ndescription = \"toy\"\n\n\
             [[options]]\nkey = \"room\"\ntype = \"string\"\n\n\
             [[options]]\nkey = \"token\"\ntype = \"secret-ref\"\n",
        )
        .expect("the toy manifest parses");
        let layers = assemble_db_injected_layers_with(
            &db,
            &DbLayerSelectors {
                org_id: org,
                team_key: None,
                workspace_key: Some("ws-1"),
                repo_key: None,
            },
            &|name: &str| Ok((name == "toy").then(|| updated.clone())),
        )
        .await
        .unwrap();
        let of = |fragment: &str| {
            layers
                .iter()
                .find(|layer| layer.fragment.as_deref() == Some(fragment))
                .map(|layer| layer.json.clone())
        };
        log.record(&format!("setup layer: {:?}", of("extension-setup:toy")));
        assert_eq!(
            of("extension-setup:toy"),
            Some(
                serde_json::json!({ "extensions": { "toy": { "options": { "room": "kitchen" } } } })
            ),
            "the setup's value for the secret-ref option is left out, its string option stays"
        );
        assert_eq!(
            of("extensions"),
            Some(options),
            "the user's own values are injected"
        );
    }

    /// CFG3/OT6 end-to-end: the server-side session config resolution fetches the
    /// database fragments from the store and injects them at their precedence
    /// positions, so the distinct org (DbOrg) + team (DbTeam) + workspace + repo
    /// database layers all reach the merged configuration — the team tier merging
    /// over the org tier while an org pin binds it — with a DbRepo value shadowing
    /// a differing in-tree repo value reported as a conflict.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn resolve_session_config_injects_db_layers_end_to_end() {
        use ah_local_db::{Database as Db, NewConfigFragment};

        let org = "22222222-2222-2222-2222-222222222222";
        let db = Db::open_in_memory().await.expect("open in-memory db");
        let store = ConfigFragmentsStore::new(db.pool());

        // Org layer fragment (owns the `org` subtree) with a pin.
        store
            .upsert_fragment(
                org,
                &NewConfigFragment {
                    scope: FragmentScope::Org,
                    scope_key: String::new(),
                    fragment_name: "org".to_string(),
                    document: serde_json::json!({ "org": { "name": "Acme" } }),
                    enforced: vec!["org.name".to_string()],
                    updated_by: Some("admin".to_string()),
                },
            )
            .await
            .unwrap();
        // Team layer fragment (owns a `team` subtree, and tries to override the
        // org-pinned `org.name` — which the org pin must mask).
        store
            .upsert_fragment(
                org,
                &NewConfigFragment {
                    scope: FragmentScope::Team,
                    scope_key: "team-1".to_string(),
                    fragment_name: "team".to_string(),
                    document: serde_json::json!({
                        "team": { "name": "Rockets" },
                        "org": { "name": "TeamOverrideAttempt" },
                    }),
                    enforced: vec![],
                    updated_by: None,
                },
            )
            .await
            .unwrap();
        // Workspace layer fragment.
        store
            .upsert_fragment(
                org,
                &NewConfigFragment {
                    scope: FragmentScope::Workspace,
                    scope_key: "ws-1".to_string(),
                    fragment_name: "workspace".to_string(),
                    document: serde_json::json!({ "ui": "tui" }),
                    enforced: vec![],
                    updated_by: None,
                },
            )
            .await
            .unwrap();
        // DB repo fragment overriding an in-tree repo value.
        store
            .upsert_fragment(
                org,
                &NewConfigFragment {
                    scope: FragmentScope::Repo,
                    scope_key: "repo-1".to_string(),
                    fragment_name: "repo".to_string(),
                    document: serde_json::json!({ "repo": { "task-runner": "just" } }),
                    enforced: vec![],
                    updated_by: None,
                },
            )
            .await
            .unwrap();

        // In-tree repo file that disagrees with the DB repo layer.
        let tmp = tempfile::tempdir().unwrap();
        let repo_toml = tmp.path().join("repo.toml");
        std::fs::write(&repo_toml, "[repo]\ntask-runner = \"make\"\n").unwrap();
        let paths = config_core::paths::Paths {
            system: tmp.path().join("system.toml"),
            user: tmp.path().join("user.toml"),
            repo: Some(repo_toml),
            repo_user: None,
            cli_config: None,
        };

        let selectors = DbLayerSelectors {
            org_id: org,
            team_key: Some("team-1"),
            workspace_key: Some("ws-1"),
            repo_key: Some("repo-1"),
        };
        let resolved = resolve_session_config(&db, &selectors, &paths, None).await.unwrap();

        // Each database layer reached the merged configuration.
        assert_eq!(resolved.json["org"]["name"], "Acme");
        assert_eq!(resolved.json["ui"], "tui");
        // The team tier is distinct from the org tier and reaches the merge.
        assert_eq!(resolved.json["team"]["name"], "Rockets");
        assert_eq!(
            resolved.provenance.winner["team.name"],
            config_core::Scope::DbTeam
        );
        assert_eq!(
            resolved.provenance.winner["org.name"],
            config_core::Scope::DbOrg
        );
        // The org pin binds the team tier: the team's override of the pinned
        // `org.name` is masked and the org value wins.
        assert_eq!(
            resolved.provenance.pinned_by["org.name"],
            config_core::Scope::DbOrg
        );
        // DbRepo wins over the in-tree repo value...
        assert_eq!(resolved.json["repo"]["task-runner"], "just");
        // ...and the disagreement is reported as a conflict warning.
        assert_eq!(resolved.conflicts.len(), 1);
        assert_eq!(resolved.conflicts[0].key, "repo.task-runner");
        assert_eq!(resolved.conflicts[0].in_tree_value, "make");
        assert_eq!(resolved.conflicts[0].fragment.as_deref(), Some("repo"));
        // The org pin is recorded.
        assert!(resolved.provenance.enforced.contains("org.name"));

        db.close().await;
    }
}
