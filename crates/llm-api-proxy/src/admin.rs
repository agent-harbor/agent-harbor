// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The proxy's **admin surface**: inner-state inspection (`/status`) and
//! Prometheus scraping (`/metrics`), behind an authentication of its own
//! (`specs/Remote-LLM-Proxy.md` § Observability: the admin surface,
//! decision Q110).
//!
//! # Separation from session credentials
//!
//! The credentials that launch and run agent sessions — device proxy tokens
//! ([`crate::remote::DeviceTokenVerifier`], `Proxy-Authorization`) on
//! `serve-remote`, session API keys (`/prepare-session`) on `proxy` — never
//! open the admin surface, and an admin token never opens a session:
//!
//! - [`AdminAuth`] verifies against its own table only (a token file or a
//!   digest file named by [`AdminAuthConfig`]). It never asks the device-token
//!   verifier, so a device token presented here is just an unknown token
//!   (`401`), and an admin token never reaches the Agent Harbor server's
//!   introspection endpoint.
//! - The session endpoints ask [`AdminAuth::is_admin_token`] before their own
//!   check and refuse an admin token with `403`
//!   ([`ADMIN_TOKEN_NOT_A_SESSION_CREDENTIAL`]), even when an operator listed
//!   the same value in both files.
//!
//! # Modes
//!
//! - `disabled` (the default): the admin routes answer `404` on every
//!   listener (fail closed). Liveness (`/health`) stays public.
//! - `token-file:<PATH>`: one bearer token, read from a file owned by this
//!   user with no group or other permission bit (as the server service
//!   token).
//! - `token-hashes:<PATH>`: `<sha256-hex> <label>` per line (the format of the
//!   device token file, read into a separate table), so the host holds no
//!   usable admin token.
//! - `none`: no authentication, only when an operator asks for it by name
//!   (a loopback `--admin-listen` scraped by a local collector).
//!
//! A token is presented as `Authorization: Bearer <token>`, or as
//! `Proxy-Authorization: Bearer <token>` (what an HTTPS-proxy client sends on
//! the proxy port). Presenting both, or a non-Bearer scheme, is refused.
//!
//! # Exposition
//!
//! [`PrometheusText`] writes the Prometheus text exposition format 0.0.4
//! (<https://prometheus.io/docs/instrumenting/exposition_formats/#text-based-format>).
//! Every metric is prefixed [`METRIC_PREFIX`]; no metric or label carries a
//! secret (labels are agent names, account names, window kinds, scopes,
//! request outcomes, health states, switch reasons, shim outcomes and backend
//! names).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

/// Public liveness on `serve-remote`.
pub const WELL_KNOWN_HEALTH: &str = "/.well-known/agent-harbor/health";
/// Admin inner-state inspection on `serve-remote` (and on `proxy`).
pub const WELL_KNOWN_STATUS: &str = "/.well-known/agent-harbor/status";
/// Admin Prometheus exposition on `serve-remote` (and on `proxy`).
pub const WELL_KNOWN_METRICS: &str = "/.well-known/agent-harbor/metrics";
/// Public liveness, short form (`proxy`, every `--admin-listen`).
pub const HEALTH_PATH: &str = "/health";
/// Admin inner-state inspection, short form.
pub const STATUS_PATH: &str = "/status";
/// Admin Prometheus exposition, short form.
pub const METRICS_PATH: &str = "/metrics";

/// `Content-Type` of the Prometheus text exposition format.
pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Prefix of every exported metric.
pub const METRIC_PREFIX: &str = "ah_llm_proxy_";

/// Realm of the admin surface's `WWW-Authenticate` challenge (distinct from
/// the device realm, so a client cannot mistake one for the other).
pub const ADMIN_REALM: &str = "agent-harbor-llm-proxy-admin";

/// Error code: the admin surface is disabled on this proxy.
pub const ADMIN_SURFACE_DISABLED: &str = "admin_surface_disabled";
/// Error code: no admin bearer token was presented.
pub const ADMIN_AUTH_REQUIRED: &str = "admin_auth_required";
/// Error code: the presented admin credential is malformed or unknown (a
/// device token or a session API key is unknown here).
pub const ADMIN_TOKEN_INVALID: &str = "admin_token_invalid";
/// Error code: an admin token was presented to a session endpoint.
pub const ADMIN_TOKEN_NOT_A_SESSION_CREDENTIAL: &str = "admin_token_not_a_session_credential";

/// Upper bound on an admin token's length (as for device tokens).
pub const MAX_ADMIN_TOKEN_BYTES: usize = crate::remote::auth::MAX_TOKEN_BYTES;

/// Which admin route a request path names, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminRoute {
    /// Public liveness.
    Health,
    /// Admin inner state (JSON).
    Status,
    /// Admin Prometheus exposition.
    Metrics,
}

impl AdminRoute {
    /// The route of a request target (origin form; a query string is
    /// ignored). Both spellings are recognised: the well-known path and the
    /// short one.
    pub fn of_target(target: &str) -> Option<Self> {
        let path = target.split(['?', '#']).next().unwrap_or(target);
        match path {
            WELL_KNOWN_HEALTH | HEALTH_PATH => Some(Self::Health),
            WELL_KNOWN_STATUS | STATUS_PATH => Some(Self::Status),
            WELL_KNOWN_METRICS | METRICS_PATH => Some(Self::Metrics),
            _ => None,
        }
    }

    /// The route of a request target, recognising only the well-known
    /// spellings (the `serve-remote` main listener, whose short paths
    /// belong to nothing else either, still keeps its namespace under
    /// `/.well-known/agent-harbor/`).
    pub fn of_well_known_target(target: &str) -> Option<Self> {
        let path = target.split(['?', '#']).next().unwrap_or(target);
        match path {
            WELL_KNOWN_HEALTH => Some(Self::Health),
            WELL_KNOWN_STATUS => Some(Self::Status),
            WELL_KNOWN_METRICS => Some(Self::Metrics),
            _ => None,
        }
    }

    /// Whether the route needs admin authentication.
    pub fn is_admin(self) -> bool {
        !matches!(self, Self::Health)
    }
}

/// How the admin surface authenticates (`--admin-auth <MODE>`, the
/// `admin` section of [`crate::config::ProxyConfig`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "kebab-case")]
pub enum AdminAuthConfig {
    /// The admin routes answer `404` (fail closed). The default.
    #[default]
    Disabled,
    /// No authentication: only on an explicit `--admin-auth none`.
    None,
    /// One bearer token read from an owner-only (`0600`) file.
    TokenFile {
        /// The file.
        path: PathBuf,
    },
    /// `<sha256-hex> <label>` lines.
    TokenHashes {
        /// The file.
        path: PathBuf,
    },
}

impl FromStr for AdminAuthConfig {
    type Err = String;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        match input {
            "disabled" => return Ok(Self::Disabled),
            "none" => return Ok(Self::None),
            _ => {}
        }
        let path = |prefix: &str| {
            input.strip_prefix(prefix).filter(|path| !path.is_empty()).map(PathBuf::from)
        };
        if let Some(path) = path("token-file:") {
            return Ok(Self::TokenFile { path });
        }
        if let Some(path) = path("token-hashes:") {
            return Ok(Self::TokenHashes { path });
        }
        Err("expected disabled, none, token-file:<PATH> or token-hashes:<PATH>".to_string())
    }
}

impl AdminAuthConfig {
    /// The mode's name, for logs.
    pub fn mode_name(&self) -> &'static str {
        match self {
            Self::Disabled => "disabled",
            Self::None => "none",
            Self::TokenFile { .. } => "token-file",
            Self::TokenHashes { .. } => "token-hashes",
        }
    }

    /// Read the files the mode names and build the verifier. A file that
    /// does not load is a start failure, never a disabled or open surface.
    pub fn load(&self) -> Result<AdminAuth, AdminAuthError> {
        let mode = match self {
            Self::Disabled => Mode::Disabled,
            Self::None => Mode::Open,
            Self::TokenFile { path } => Mode::Tokens(read_token_file(path, "admin")?),
            Self::TokenHashes { path } => Mode::Tokens(read_token_hashes(path, "admin")?),
        };
        if matches!(&mode, Mode::Tokens(tokens) if tokens.is_empty()) {
            tracing::warn!(
                "the admin token hashes file lists no token; every admin request will be refused"
            );
        }
        Ok(AdminAuth { mode })
    }
}

/// Errors loading a bearer token table: the admin surface's, or the
/// forwarding proxy's client tokens ([`crate::client_auth`]). `what` names
/// which (`admin`, `client`) in the message.
#[derive(Debug, thiserror::Error)]
pub enum TokenTableError {
    /// The file cannot be read (or, for a token file, is not owner-only).
    #[error("{what} token file {path}: {reason}")]
    Read {
        /// Which table.
        what: &'static str,
        /// The file.
        path: PathBuf,
        /// What is wrong (secret-free).
        reason: String,
    },
    /// A token file that does not hold one printable token.
    #[error(
        "{what} token file {path}: expected one printable token of at most \
         {MAX_ADMIN_TOKEN_BYTES} bytes"
    )]
    MalformedToken {
        /// Which table.
        what: &'static str,
        /// The file.
        path: PathBuf,
    },
    /// A line of a token hashes file is malformed.
    #[error("{what} token hashes file {path} line {line}: {reason}")]
    Line {
        /// Which table.
        what: &'static str,
        /// The file.
        path: PathBuf,
        /// 1-based line number.
        line: usize,
        /// What is wrong.
        reason: &'static str,
    },
}

/// Errors loading the admin authentication.
pub type AdminAuthError = TokenTableError;

/// A bearer token table: SHA-256 digest to label. Only digests are kept in
/// memory, also for a token file. Shared by the admin surface and the
/// forwarding proxy's client authentication ([`crate::client_auth`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct TokenTable {
    by_digest: HashMap<String, String>,
}

impl TokenTable {
    pub(crate) fn from_digests<I, D, L>(entries: I) -> Self
    where
        I: IntoIterator<Item = (D, L)>,
        D: Into<String>,
        L: Into<String>,
    {
        Self {
            by_digest: entries
                .into_iter()
                .map(|(digest, label)| (digest.into(), label.into()))
                .collect(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.by_digest.is_empty()
    }

    /// The label of `token`, if the table lists it. The presented token is
    /// hashed and its digest compared with every listed digest in constant
    /// time, so neither how much of a guessed token is right nor which entry
    /// it is close to shows in the comparison time.
    pub(crate) fn label_of(&self, token: &str) -> Option<&str> {
        let digest = sha256_hex(token);
        let mut found = None;
        for (listed, label) in &self.by_digest {
            if constant_time_eq(listed.as_bytes(), digest.as_bytes()) {
                found = Some(label.as_str());
            }
        }
        found
    }

    /// Read a token file: one bearer token in a file owned by this user with
    /// no group or other permission bit.
    pub(crate) fn read_token_file(
        path: &Path,
        what: &'static str,
    ) -> Result<Self, TokenTableError> {
        read_token_file(path, what)
    }

    /// Read a token hashes file: `<sha256-hex> <label>` per line.
    pub(crate) fn read_token_hashes(
        path: &Path,
        what: &'static str,
    ) -> Result<Self, TokenTableError> {
        read_token_hashes(path, what)
    }
}

/// Whether `left` and `right` are equal, in a time that depends only on
/// their lengths (equal-length digests here).
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let difference = left.iter().zip(right).fold(0_u8, |acc, (l, r)| acc | (l ^ r));
    std::hint::black_box(difference) == 0
}

pub(crate) fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// Whether `token` is usable as a bearer token: non-empty, bounded, printable
/// ASCII without whitespace.
pub(crate) fn is_token_shaped(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= MAX_ADMIN_TOKEN_BYTES
        && token.bytes().all(|byte| byte.is_ascii_graphic())
}

fn read_token_file(path: &Path, what: &'static str) -> Result<TokenTable, TokenTableError> {
    use crate::remote::state::OwnerOnlyReadError;
    let text = crate::remote::state::read_owner_only(path).map_err(|error| {
        let reason = match error {
            OwnerOnlyReadError::Io { action, source } => format!("{action}: {source}"),
            OwnerOnlyReadError::Permissions { mode } => format!(
                "must be owned by this user with no group or other permission (mode {mode:o}; \
                 chmod 600)"
            ),
        };
        TokenTableError::Read {
            what,
            path: path.to_path_buf(),
            reason,
        }
    })?;
    let token = text.trim();
    if !is_token_shaped(token) {
        return Err(TokenTableError::MalformedToken {
            what,
            path: path.to_path_buf(),
        });
    }
    Ok(TokenTable {
        by_digest: HashMap::from([(sha256_hex(token), "token-file".to_string())]),
    })
}

fn read_token_hashes(path: &Path, what: &'static str) -> Result<TokenTable, TokenTableError> {
    let text = std::fs::read_to_string(path).map_err(|error| TokenTableError::Read {
        what,
        path: path.to_path_buf(),
        reason: error.to_string(),
    })?;
    let by_digest = crate::remote::auth::parse_digest_table(&text).map_err(|(line, reason)| {
        TokenTableError::Line {
            what,
            path: path.to_path_buf(),
            line,
            reason,
        }
    })?;
    Ok(TokenTable { by_digest })
}

#[derive(Debug, Clone)]
enum Mode {
    Disabled,
    Open,
    Tokens(TokenTable),
}

/// The loaded admin authentication of one proxy process.
#[derive(Debug, Clone)]
pub struct AdminAuth {
    mode: Mode,
}

impl Default for AdminAuth {
    /// Disabled.
    fn default() -> Self {
        Self::disabled()
    }
}

/// The answer to one admin request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminAccess {
    /// Served. `principal` names who (a token label, or `unauthenticated`
    /// under `none`) for the log; it is never a secret.
    Granted {
        /// The token's label.
        principal: String,
    },
    /// The admin surface is disabled (`404`).
    Disabled,
    /// No admin credential was presented (`401`).
    Missing,
    /// A credential header that cannot be used (`401`).
    Malformed(&'static str),
    /// A well-formed token that is not an admin token (`401`): a device
    /// token or a session API key lands here.
    Rejected,
}

/// A refusal of an admin request, ready to be written by either listener.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminRefusal {
    /// HTTP status.
    pub status: u16,
    /// Reason phrase.
    pub reason: &'static str,
    /// `WWW-Authenticate`, when the status is `401`.
    pub www_authenticate: Option<String>,
    /// The JSON error code.
    pub code: &'static str,
    /// A secret-free message.
    pub message: &'static str,
}

impl AdminRefusal {
    /// The JSON body `{"error": <code>, "message": <message>}`.
    pub fn body(&self) -> Vec<u8> {
        serde_json::json!({ "error": self.code, "message": self.message })
            .to_string()
            .into_bytes()
    }

    /// The refusal of an admin token presented to a session endpoint.
    pub fn admin_token_on_session_endpoint() -> Self {
        Self {
            status: 403,
            reason: "Forbidden",
            www_authenticate: None,
            code: ADMIN_TOKEN_NOT_A_SESSION_CREDENTIAL,
            message: "an admin token opens the admin surface only; it cannot launch or carry \
                      agent sessions",
        }
    }
}

impl AdminAccess {
    /// The refusal to answer, or `None` when access is granted.
    pub fn refusal(&self) -> Option<AdminRefusal> {
        let challenge = |error: Option<&str>| {
            let mut value = format!("Bearer realm=\"{ADMIN_REALM}\"");
            if let Some(error) = error {
                value.push_str(&format!(", error=\"{error}\""));
            }
            Some(value)
        };
        match self {
            Self::Granted { .. } => None,
            Self::Disabled => Some(AdminRefusal {
                status: 404,
                reason: "Not Found",
                www_authenticate: None,
                code: ADMIN_SURFACE_DISABLED,
                message: "the admin surface is disabled on this proxy (--admin-auth)",
            }),
            Self::Missing => Some(AdminRefusal {
                status: 401,
                reason: "Unauthorized",
                www_authenticate: challenge(None),
                code: ADMIN_AUTH_REQUIRED,
                message: "admin requests need Authorization: Bearer <admin token>",
            }),
            Self::Malformed(message) => Some(AdminRefusal {
                status: 401,
                reason: "Unauthorized",
                www_authenticate: challenge(Some("invalid_request")),
                code: ADMIN_TOKEN_INVALID,
                message,
            }),
            Self::Rejected => Some(AdminRefusal {
                status: 401,
                reason: "Unauthorized",
                www_authenticate: challenge(Some("invalid_token")),
                code: ADMIN_TOKEN_INVALID,
                message: "not an admin token (device tokens and session API keys do not open \
                          the admin surface)",
            }),
        }
    }
}

impl AdminAuth {
    /// The disabled surface.
    pub fn disabled() -> Self {
        Self {
            mode: Mode::Disabled,
        }
    }

    /// The unauthenticated surface (`--admin-auth none`).
    pub fn unauthenticated() -> Self {
        Self { mode: Mode::Open }
    }

    /// A surface opened by the tokens whose SHA-256 digests (lowercase hex)
    /// map to their labels.
    pub fn from_digests<I, D, L>(entries: I) -> Self
    where
        I: IntoIterator<Item = (D, L)>,
        D: Into<String>,
        L: Into<String>,
    {
        Self {
            mode: Mode::Tokens(TokenTable::from_digests(entries)),
        }
    }

    /// Whether the admin routes are served at all.
    pub fn is_enabled(&self) -> bool {
        !matches!(self.mode, Mode::Disabled)
    }

    /// Whether the admin routes are served without authentication.
    pub fn is_unauthenticated(&self) -> bool {
        matches!(self.mode, Mode::Open)
    }

    /// [`Self::check`] for a request that arrived on the admin socket
    /// (`on_admin_socket`) or on the listener devices connect to. An
    /// unauthenticated surface (`none`) exists for a local scrape of the
    /// admin socket and is never served on the device-facing listener,
    /// where it answers as a disabled surface.
    pub fn check_on<'h>(
        &self,
        on_admin_socket: bool,
        headers: impl IntoIterator<Item = (&'h str, &'h str)>,
    ) -> AdminAccess {
        if !on_admin_socket && self.is_unauthenticated() {
            return AdminAccess::Disabled;
        }
        self.check(headers)
    }

    /// The surface as the listener devices connect to serves it: `none`
    /// becomes disabled there ([`Self::check_on`]); a token mode is unchanged.
    pub fn on_device_listener(&self) -> Self {
        match self.mode {
            Mode::Open => Self::disabled(),
            _ => self.clone(),
        }
    }

    /// Whether `token` is an admin token. Session endpoints ask this before
    /// their own check and refuse an admin token
    /// ([`AdminRefusal::admin_token_on_session_endpoint`]).
    pub fn is_admin_token(&self, token: &str) -> bool {
        match &self.mode {
            Mode::Tokens(tokens) => tokens.label_of(token).is_some(),
            Mode::Disabled | Mode::Open => false,
        }
    }

    /// Whether any credential header of `headers` (`Authorization`,
    /// `Proxy-Authorization` — Bearer, or Basic's password part — and
    /// `x-api-key`) carries an admin token.
    pub fn headers_carry_admin_token<'h>(
        &self,
        headers: impl IntoIterator<Item = (&'h str, &'h str)>,
    ) -> bool {
        if !matches!(self.mode, Mode::Tokens(_)) {
            return false;
        }
        headers.into_iter().any(|(name, value)| {
            let candidates: Vec<String> = if name.eq_ignore_ascii_case("x-api-key") {
                vec![value.trim().to_string()]
            } else if name.eq_ignore_ascii_case("authorization")
                || name.eq_ignore_ascii_case("proxy-authorization")
            {
                credential_candidates(value)
            } else {
                Vec::new()
            };
            candidates.iter().any(|candidate| self.is_admin_token(candidate))
        })
    }

    /// Decide an admin request from its headers.
    pub fn check<'h>(&self, headers: impl IntoIterator<Item = (&'h str, &'h str)>) -> AdminAccess {
        let tokens = match &self.mode {
            Mode::Disabled => return AdminAccess::Disabled,
            Mode::Open => {
                return AdminAccess::Granted {
                    principal: "unauthenticated".to_string(),
                };
            }
            Mode::Tokens(tokens) => tokens,
        };
        let mut values = headers.into_iter().filter(|(name, _)| {
            name.eq_ignore_ascii_case("authorization")
                || name.eq_ignore_ascii_case("proxy-authorization")
        });
        let Some((_, value)) = values.next() else {
            return AdminAccess::Missing;
        };
        if values.next().is_some() {
            return AdminAccess::Malformed(
                "more than one Authorization / Proxy-Authorization header",
            );
        }
        let Some((scheme, token)) = value.trim().split_once(char::is_whitespace) else {
            return AdminAccess::Malformed("the credential has no token after its scheme");
        };
        if !scheme.eq_ignore_ascii_case("bearer") {
            return AdminAccess::Malformed("admin requests use the Bearer scheme");
        }
        let token = token.trim();
        if !is_token_shaped(token) {
            return AdminAccess::Malformed("the admin token is empty, too long or not printable");
        }
        match tokens.label_of(token) {
            Some(label) => AdminAccess::Granted {
                principal: label.to_string(),
            },
            None => AdminAccess::Rejected,
        }
    }
}

/// The token values a credential header may carry: the Bearer token, or
/// both halves of a Basic pair (a device sends `<session>:<token>`).
fn credential_candidates(value: &str) -> Vec<String> {
    use base64::Engine as _;
    let Some((scheme, rest)) = value.trim().split_once(char::is_whitespace) else {
        return Vec::new();
    };
    let rest = rest.trim();
    if scheme.eq_ignore_ascii_case("bearer") {
        return vec![rest.to_string()];
    }
    if !scheme.eq_ignore_ascii_case("basic") {
        return Vec::new();
    }
    base64::engine::general_purpose::STANDARD
        .decode(rest)
        .ok()
        .and_then(|decoded| String::from_utf8(decoded).ok())
        .map(|decoded| decoded.splitn(2, ':').map(str::to_string).collect())
        .unwrap_or_default()
}

/// Whether a socket address is a loopback one (where `--admin-auth none`
/// is meant to be used).
pub fn is_loopback(addr: &std::net::SocketAddr) -> bool {
    addr.ip().is_loopback()
}

/// Warn when the admin surface is served without authentication on a
/// listener that is not loopback.
pub fn warn_if_exposed(auth: &AdminAuth, listener: &str, addr: &std::net::SocketAddr) {
    if auth.is_unauthenticated() && !is_loopback(addr) {
        tracing::warn!(
            %addr,
            listener,
            "--admin-auth none serves the proxy's inner state and metrics without \
             authentication on a non-loopback address; prefer a loopback --admin-listen or \
             token authentication"
        );
    }
}

/// Why `--admin-listen` cannot be served with the admin authentication
/// chosen ([`validate_admin_listen`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdminListenError {
    /// `--admin-auth none` is served on the admin socket only, and only on
    /// a loopback one.
    #[error(
        "--admin-auth none serves the admin surface on the --admin-listen socket only, and only \
         on a loopback address: pass --admin-listen 127.0.0.1:<port> (or use a token mode)"
    )]
    OpenNeedsLoopbackSocket,
    /// The admin socket is plain HTTP, which would carry the admin token in
    /// clear to its network.
    #[error(
        "--admin-listen {0} is not a loopback address: the admin socket is plain HTTP and would \
         carry the admin token in clear; use a loopback address and a local collector, or (for \
         serve-remote, whose main listener is TLS) serve the routes on the main listener with \
         a token mode"
    )]
    TokenOnPlainSocket(std::net::SocketAddr),
    /// The `proxy` subcommand's own listener is plain HTTP too.
    #[error(
        "--host {0} is not a loopback address: the proxy's own listener is plain HTTP, so a \
         token mode would carry the admin token in clear; bind a loopback --host, serve the \
         admin surface on a loopback --admin-listen, or disable it"
    )]
    TokenOnPlainMainListener(std::net::SocketAddr),
}

/// Decide whether the `proxy` subcommand may serve the admin surface `auth`
/// opens on its own listener at `addr`. That listener is plain HTTP (unlike
/// `serve-remote`'s, which is TLS), so a token mode refuses a non-loopback
/// address at start; `none` is never served there
/// ([`AdminAuth::on_device_listener`]).
pub fn validate_plain_main_listener(
    auth: &AdminAuth,
    addr: &std::net::SocketAddr,
) -> Result<(), AdminListenError> {
    if auth.is_enabled() && !auth.is_unauthenticated() && !is_loopback(addr) {
        return Err(AdminListenError::TokenOnPlainMainListener(*addr));
    }
    Ok(())
}

/// Decide whether `listen` (`--admin-listen`) may serve the admin surface
/// `auth` opens: the socket is plain HTTP, so an unauthenticated surface
/// needs a loopback one, and a token mode refuses a non-loopback one.
pub fn validate_admin_listen(
    auth: &AdminAuth,
    listen: Option<std::net::SocketAddr>,
) -> Result<(), AdminListenError> {
    if auth.is_unauthenticated() {
        return match listen {
            Some(addr) if is_loopback(&addr) => Ok(()),
            _ => Err(AdminListenError::OpenNeedsLoopbackSocket),
        };
    }
    match listen {
        Some(addr) if auth.is_enabled() && !is_loopback(&addr) => {
            Err(AdminListenError::TokenOnPlainSocket(addr))
        }
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------
// Prometheus text exposition
// ---------------------------------------------------------------------------

/// A metric family's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricKind {
    /// Monotonically increasing.
    Counter,
    /// Goes up and down.
    Gauge,
    /// A sum and a count of observations (`_sum`, `_count`), written by
    /// [`PrometheusText::summary`]; no quantiles.
    Summary,
}

impl MetricKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Counter => "counter",
            Self::Gauge => "gauge",
            Self::Summary => "summary",
        }
    }
}

/// One sample: its labels and value.
pub type Sample<'a> = (Vec<(&'a str, String)>, f64);

/// A writer of the Prometheus text exposition format 0.0.4.
#[derive(Debug, Default)]
pub struct PrometheusText {
    out: String,
}

impl PrometheusText {
    /// An empty exposition.
    pub fn new() -> Self {
        Self::default()
    }

    /// Write one family: `# HELP`, `# TYPE` and its samples. `name` is
    /// given without [`METRIC_PREFIX`]. A family with no samples is still
    /// described, so a scraper sees the metric exists.
    pub fn family<'a>(
        &mut self,
        name: &str,
        kind: MetricKind,
        help: &str,
        samples: impl IntoIterator<Item = Sample<'a>>,
    ) {
        let name = format!("{METRIC_PREFIX}{name}");
        let _ = writeln!(self.out, "# HELP {name} {}", escape_help(help));
        let _ = writeln!(self.out, "# TYPE {name} {}", kind.as_str());
        for (labels, value) in samples {
            self.out.push_str(&name);
            if !labels.is_empty() {
                self.out.push('{');
                for (index, (label, value)) in labels.iter().enumerate() {
                    if index > 0 {
                        self.out.push(',');
                    }
                    let _ = write!(self.out, "{label}=\"{}\"", escape_label_value(value));
                }
                self.out.push('}');
            }
            let _ = writeln!(self.out, " {}", format_value(value));
        }
    }

    /// Write a family with one unlabelled sample.
    pub fn single(&mut self, name: &str, kind: MetricKind, help: &str, value: f64) {
        self.family(name, kind, help, [(Vec::new(), value)]);
    }

    /// Write an unlabelled summary without quantiles: `# HELP`, `# TYPE
    /// summary` and its `<name>_sum` and `<name>_count` samples (the text
    /// format's summary,
    /// <https://prometheus.io/docs/instrumenting/exposition_formats/#text-format-details>).
    pub fn summary(&mut self, name: &str, help: &str, sum: f64, count: u64) {
        let name = format!("{METRIC_PREFIX}{name}");
        let _ = writeln!(self.out, "# HELP {name} {}", escape_help(help));
        let _ = writeln!(self.out, "# TYPE {name} {}", MetricKind::Summary.as_str());
        let _ = writeln!(self.out, "{name}_sum {}", format_value(sum));
        let _ = writeln!(self.out, "{name}_count {}", format_value(count as f64));
    }

    /// The exposition text.
    pub fn finish(self) -> String {
        self.out
    }
}

/// A `# HELP` text: backslash and line feed escaped.
fn escape_help(text: &str) -> String {
    text.replace('\\', "\\\\").replace('\n', "\\n")
}

/// A label value: backslash, double quote and line feed escaped.
fn escape_label_value(text: &str) -> String {
    text.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n")
}

/// A sample value: integers without a fraction, the special values as the
/// format spells them.
fn format_value(value: f64) -> String {
    if value.is_nan() {
        "NaN".to_string()
    } else if value.is_infinite() {
        if value > 0.0 { "+Inf" } else { "-Inf" }.to_string()
    } else if value.fract() == 0.0 && value.abs() < 1e15 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// `1.0` for `true`, `0.0` for `false`.
pub fn flag(value: bool) -> f64 {
    if value { 1.0 } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Iterator<Item = (&'a str, &'a str)> {
        pairs.iter().copied()
    }

    fn socket(text: &str) -> Option<std::net::SocketAddr> {
        Some(text.parse().expect("socket address"))
    }

    /// The admin socket is plain HTTP: an unauthenticated surface is served
    /// on a loopback one only, and a token never crosses a non-loopback one.
    #[test]
    fn the_admin_socket_is_loopback_unless_the_surface_needs_no_token_and_no_socket() {
        let open = AdminAuth::unauthenticated();
        let tokens = AdminAuth::from_digests([("a".repeat(64), "scrape")]);
        let disabled = AdminAuth::disabled();
        assert_eq!(
            validate_admin_listen(&open, socket("127.0.0.1:9100")),
            Ok(())
        );
        assert_eq!(validate_admin_listen(&open, socket("[::1]:9100")), Ok(()));
        assert_eq!(
            validate_admin_listen(&open, None),
            Err(AdminListenError::OpenNeedsLoopbackSocket)
        );
        assert_eq!(
            validate_admin_listen(&open, socket("0.0.0.0:9100")),
            Err(AdminListenError::OpenNeedsLoopbackSocket)
        );
        assert_eq!(validate_admin_listen(&tokens, None), Ok(()));
        assert_eq!(
            validate_admin_listen(&tokens, socket("127.0.0.1:9100")),
            Ok(())
        );
        assert_eq!(
            validate_admin_listen(&tokens, socket("10.0.0.5:9100")),
            Err(AdminListenError::TokenOnPlainSocket(
                "10.0.0.5:9100".parse().unwrap()
            ))
        );
        assert_eq!(validate_admin_listen(&disabled, None), Ok(()));
    }

    /// Under `none` only the admin socket serves the routes; the listener
    /// devices connect to answers them as a disabled surface.
    /// The `proxy` subcommand's own listener is plain HTTP: a token mode
    /// needs a loopback address there, and `none` or a disabled surface
    /// open nothing on it.
    #[test]
    fn a_token_never_crosses_a_non_loopback_plain_main_listener() {
        let tokens = AdminAuth::from_digests([("a".repeat(64), "scrape")]);
        let loopback: std::net::SocketAddr = "127.0.0.1:8080".parse().unwrap();
        let open: std::net::SocketAddr = "0.0.0.0:8080".parse().unwrap();
        assert_eq!(validate_plain_main_listener(&tokens, &loopback), Ok(()));
        assert_eq!(
            validate_plain_main_listener(&tokens, &open),
            Err(AdminListenError::TokenOnPlainMainListener(open))
        );
        assert_eq!(
            validate_plain_main_listener(&AdminAuth::unauthenticated(), &open),
            Ok(())
        );
        assert_eq!(
            validate_plain_main_listener(&AdminAuth::disabled(), &open),
            Ok(())
        );
    }

    #[test]
    fn an_unauthenticated_surface_is_served_on_the_admin_socket_only() {
        let open = AdminAuth::unauthenticated();
        assert!(matches!(
            open.check_on(true, headers(&[])),
            AdminAccess::Granted { .. }
        ));
        assert!(matches!(
            open.check_on(false, headers(&[])),
            AdminAccess::Disabled
        ));
        assert!(matches!(
            open.on_device_listener().check(headers(&[])),
            AdminAccess::Disabled
        ));
        let tokens = AdminAuth::from_digests([("a".repeat(64), "scrape")]);
        assert!(matches!(
            tokens.check_on(false, headers(&[])),
            AdminAccess::Missing
        ));
        assert!(matches!(
            tokens.check_on(true, headers(&[])),
            AdminAccess::Missing
        ));
    }

    #[test]
    fn the_mode_parses_from_the_command_line_spelling() {
        assert_eq!("disabled".parse(), Ok(AdminAuthConfig::Disabled));
        assert_eq!("none".parse(), Ok(AdminAuthConfig::None));
        assert_eq!(
            "token-file:/etc/ah/admin-token".parse(),
            Ok(AdminAuthConfig::TokenFile {
                path: PathBuf::from("/etc/ah/admin-token")
            })
        );
        assert_eq!(
            "token-hashes:/etc/ah/admin-hashes".parse(),
            Ok(AdminAuthConfig::TokenHashes {
                path: PathBuf::from("/etc/ah/admin-hashes")
            })
        );
        for bad in ["", "open", "token-file:", "token-hashes:", "file:/x"] {
            assert!(bad.parse::<AdminAuthConfig>().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_config_section_round_trips_and_defaults_to_disabled() {
        #[derive(Deserialize)]
        struct Wrapper {
            #[serde(default)]
            admin: AdminAuthConfig,
        }
        let parsed: Wrapper = serde_yaml::from_str("{}").expect("empty");
        assert_eq!(parsed.admin, AdminAuthConfig::Disabled);
        let parsed: Wrapper =
            serde_yaml::from_str("admin:\n  mode: token-hashes\n  path: /tmp/hashes\n")
                .expect("token-hashes");
        assert_eq!(
            parsed.admin,
            AdminAuthConfig::TokenHashes {
                path: PathBuf::from("/tmp/hashes")
            }
        );
        let parsed: Wrapper = serde_yaml::from_str("admin:\n  mode: none\n").expect("none");
        assert_eq!(parsed.admin, AdminAuthConfig::None);
    }

    #[test]
    fn disabled_fails_closed_and_none_needs_no_token() {
        let disabled = AdminAuth::disabled();
        assert!(!disabled.is_enabled());
        assert_eq!(
            disabled.check(headers(&[("authorization", "Bearer anything")])),
            AdminAccess::Disabled
        );
        assert_eq!(
            AdminAccess::Disabled.refusal().map(|refusal| refusal.status),
            Some(404)
        );
        let open = AdminAuth::unauthenticated();
        assert!(matches!(
            open.check(headers(&[])),
            AdminAccess::Granted { .. }
        ));
        assert!(!open.is_admin_token("anything"));
    }

    #[test]
    fn only_a_listed_bearer_token_opens_the_surface() {
        let auth = AdminAuth::from_digests([(sha256_hex("ahadm_good"), "ops")]);
        assert_eq!(
            auth.check(headers(&[("Authorization", "Bearer ahadm_good")])),
            AdminAccess::Granted {
                principal: "ops".to_string()
            }
        );
        // The proxy-port spelling.
        assert!(matches!(
            auth.check(headers(&[("proxy-authorization", "bearer ahadm_good")])),
            AdminAccess::Granted { .. }
        ));
        assert_eq!(auth.check(headers(&[])), AdminAccess::Missing);
        // A device token (or any other token) is just unknown here.
        assert_eq!(
            auth.check(headers(&[("authorization", "Bearer ahpx_device")])),
            AdminAccess::Rejected
        );
        // The digest is not the token.
        assert_eq!(
            auth.check(headers(&[(
                "authorization",
                &format!("Bearer {}", sha256_hex("ahadm_good"))
            )])),
            AdminAccess::Rejected
        );
        for value in ["Basic YTpi", "Bearer", "Bearer a b", "Token ahadm_good"] {
            assert!(
                matches!(
                    auth.check(headers(&[("authorization", value)])),
                    AdminAccess::Malformed(_)
                ),
                "{value:?}"
            );
        }
        assert!(matches!(
            auth.check(headers(&[
                ("authorization", "Bearer ahadm_good"),
                ("proxy-authorization", "Bearer ahadm_good"),
            ])),
            AdminAccess::Malformed(_)
        ));
        for access in [
            AdminAccess::Missing,
            AdminAccess::Rejected,
            AdminAccess::Malformed("x"),
        ] {
            let refusal = access.refusal().expect("refused");
            assert_eq!(refusal.status, 401);
            assert!(refusal.www_authenticate.expect("challenge").contains(ADMIN_REALM));
        }
    }

    #[test]
    fn an_admin_token_is_recognised_in_every_session_credential_header() {
        use base64::Engine as _;
        let auth = AdminAuth::from_digests([(sha256_hex("ahadm_good"), "ops")]);
        let basic = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("session-1:ahadm_good")
        );
        for (name, value) in [
            ("Proxy-Authorization", "Bearer ahadm_good"),
            ("Proxy-Authorization", basic.as_str()),
            ("authorization", "Bearer ahadm_good"),
            ("x-api-key", "ahadm_good"),
        ] {
            assert!(
                auth.headers_carry_admin_token([(name, value)]),
                "{name}: {value}"
            );
        }
        assert!(!auth.headers_carry_admin_token([("authorization", "Bearer ahpx_device")]));
        assert!(!AdminAuth::unauthenticated().headers_carry_admin_token([("x-api-key", "x")]));
    }

    #[cfg(unix)]
    #[test]
    fn the_token_file_must_be_owner_only_and_hold_one_token() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("admin-token");
        std::fs::write(&path, "ahadm_secret\n").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        let config = AdminAuthConfig::TokenFile { path: path.clone() };
        let error = config.load().expect_err("group-readable");
        assert!(error.to_string().contains("chmod 600"), "{error}");
        assert!(!error.to_string().contains("ahadm_secret"));

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        let auth = config.load().expect("owner-only");
        assert!(auth.is_admin_token("ahadm_secret"));
        assert!(!format!("{auth:?}").contains("ahadm_secret"));

        std::fs::write(&path, "two tokens\n").expect("write");
        assert!(matches!(
            config.load(),
            Err(AdminAuthError::MalformedToken { .. })
        ));
    }

    #[test]
    fn the_hashes_file_uses_the_digest_table_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("admin-hashes");
        std::fs::write(
            &path,
            format!(
                "# admin tokens\n{} prometheus\n",
                sha256_hex("ahadm_scrape")
            ),
        )
        .expect("write");
        let auth = AdminAuthConfig::TokenHashes { path: path.clone() }.load().expect("load");
        assert_eq!(
            auth.check([("authorization", "Bearer ahadm_scrape")]),
            AdminAccess::Granted {
                principal: "prometheus".to_string()
            }
        );
        std::fs::write(&path, "not-a-digest label\n").expect("write");
        assert!(matches!(
            AdminAuthConfig::TokenHashes { path }.load(),
            Err(AdminAuthError::Line { line: 1, .. })
        ));
    }

    #[test]
    fn routes_match_both_spellings_and_ignore_the_query() {
        assert_eq!(
            AdminRoute::of_target("/metrics?x=1"),
            Some(AdminRoute::Metrics)
        );
        assert_eq!(
            AdminRoute::of_target(WELL_KNOWN_STATUS),
            Some(AdminRoute::Status)
        );
        assert_eq!(AdminRoute::of_target("/health"), Some(AdminRoute::Health));
        assert_eq!(AdminRoute::of_target("/metricsx"), None);
        assert_eq!(AdminRoute::of_well_known_target("/metrics"), None);
        assert!(!AdminRoute::Health.is_admin());
        assert!(AdminRoute::Metrics.is_admin());
    }

    #[test]
    fn the_exposition_escapes_labels_and_formats_values() {
        let mut text = PrometheusText::new();
        text.family(
            "account_healthy",
            MetricKind::Gauge,
            "Whether the account is healthy.\nOne line.",
            [
                (
                    vec![
                        ("agent", "claude".to_string()),
                        ("account", "we\"ird\\name\n".to_string()),
                    ],
                    1.0,
                ),
                (vec![("agent", "codex".to_string())], 0.25),
            ],
        );
        text.single("requests_total", MetricKind::Counter, "Requests.", 42.0);
        text.family("empty", MetricKind::Gauge, "Nothing yet.", []);
        text.summary("request_duration_seconds", "Latency.", 1.25, 3);
        let out = text.finish();
        assert_eq!(
            out,
            "# HELP ah_llm_proxy_account_healthy Whether the account is healthy.\\nOne line.\n\
             # TYPE ah_llm_proxy_account_healthy gauge\n\
             ah_llm_proxy_account_healthy{agent=\"claude\",account=\"we\\\"ird\\\\name\\n\"} 1\n\
             ah_llm_proxy_account_healthy{agent=\"codex\"} 0.25\n\
             # HELP ah_llm_proxy_requests_total Requests.\n\
             # TYPE ah_llm_proxy_requests_total counter\n\
             ah_llm_proxy_requests_total 42\n\
             # HELP ah_llm_proxy_empty Nothing yet.\n\
             # TYPE ah_llm_proxy_empty gauge\n\
             # HELP ah_llm_proxy_request_duration_seconds Latency.\n\
             # TYPE ah_llm_proxy_request_duration_seconds summary\n\
             ah_llm_proxy_request_duration_seconds_sum 1.25\n\
             ah_llm_proxy_request_duration_seconds_count 3\n"
        );
        assert_eq!(format_value(f64::NAN), "NaN");
        assert_eq!(format_value(f64::INFINITY), "+Inf");
        assert_eq!(format_value(-3.0), "-3");
    }
}
