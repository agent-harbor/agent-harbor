// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The WebUI password of the OSS single-user hub (`specs/Self-Hosted-Fleet.md`
//! §3.9, step 2a): its hash store, the sign-in endpoint and the throttle that
//! guards the endpoint.
//!
//! The password is the one credential a browser on another computer needs to
//! open the hub's WebUI, so it is kept as little as possible. Only its Argon2id
//! hash is stored ([`WebuiPasswordStore`]), in an owner-only file beside the
//! daemon database. The file is read at each sign-in, so a password set with
//! `ah server set-password` applies without a restart. A correct password
//! mints a password session ([`crate::data_auth::UiAuth::open_password_session`])
//! and sets the WebUI cookie. Every attempt passes the [`SignInThrottle`]
//! first. A wrong password answers `401 invalid_password`, which shows
//! nothing of how close a guess came; a hub with no usable password (none
//! set, or a damaged file) answers `401 password_not_set` with the command
//! that sets one (`specs/CLI/server.md` SETPW-AREQ3).
//!
//! The password is never logged, never placed in a URL, and never returned.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::data_access::step_up::{FactorError, write_private_json};
use crate::error::ServerError;
use crate::handlers::api_key_session::error as json_error;
use crate::state::AppState;
use crate::webui_passkey::b64;

/// The route of the sign-in, `POST /api/v1/auth/password/session`.
pub const PASSWORD_SESSION_PATH: &str = "/api/v1/auth/password/session";

/// The file that holds the password hash, beside the daemon database.
pub const PASSWORD_FILE_NAME: &str = "webui-password.json";

/// Shortest accepted password, in characters.
pub const MIN_PASSWORD_CHARS: usize = 12;
/// Longest accepted password, in bytes. It bounds the Argon2 input.
pub const MAX_PASSWORD_BYTES: usize = 1024;

/// Format version of [`PasswordFile`].
const PASSWORD_FILE_VERSION: u32 = 1;

/// The longest the throttle makes an address wait between attempts.
pub const MAX_BACKOFF: Duration = Duration::from_secs(300);
/// How long an address with no failure left in the throttle is remembered.
pub const IDLE_EXPIRY: Duration = Duration::from_secs(60 * 60);
/// Addresses the throttle tracks at once. A new address beyond this is refused
/// until an entry expires, so a flood of addresses cannot grow memory without
/// bound.
pub const MAX_TRACKED_ADDRESSES: usize = 1024;
/// The wait given to an attempt while another from the same address runs.
const IN_FLIGHT_RETRY: Duration = Duration::from_secs(1);
/// The wait given to a new address while the throttle is full.
const FULL_RETRY: Duration = Duration::from_secs(60);

/// The password file, as written. `deny_unknown_fields`: a file this version
/// does not understand is refused, not half-read.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PasswordFile {
    version: u32,
    /// The Argon2id PHC string of the password. Never the password.
    password_hash: String,
}

/// Why a password could not be set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasswordError {
    /// The password breaks a rule (length). The message says which.
    #[error("{0}")]
    Invalid(String),
    /// The hash could not be computed or saved.
    #[error("could not save the WebUI password: {0}")]
    Io(String),
}

/// The password file for a hub whose daemon database is `daemon_database`.
pub fn password_file_beside(daemon_database: &Path) -> PathBuf {
    daemon_database.with_file_name(PASSWORD_FILE_NAME)
}

/// Check a new password against the length rules.
pub fn validate_password(password: &str) -> Result<(), PasswordError> {
    if password.chars().count() < MIN_PASSWORD_CHARS {
        return Err(PasswordError::Invalid(format!(
            "the WebUI password must be at least {MIN_PASSWORD_CHARS} characters"
        )));
    }
    if password.len() > MAX_PASSWORD_BYTES {
        return Err(PasswordError::Invalid(format!(
            "the WebUI password must be at most {MAX_PASSWORD_BYTES} bytes"
        )));
    }
    Ok(())
}

/// The hash of the WebUI password, in an owner-only file.
///
/// Without a path (the default, and the embedded server) no password is ever
/// set, so sign-in is refused for every attempt.
#[derive(Debug, Clone, Default)]
pub struct WebuiPasswordStore {
    path: Option<PathBuf>,
}

impl WebuiPasswordStore {
    /// A store kept at `path`, or no store at all when `None`.
    pub fn new(path: Option<PathBuf>) -> Self {
        Self { path }
    }

    /// Set (or replace) the password. Only its hash is written, owner-only and
    /// atomically (see [`write_private_json`]).
    pub fn set(&self, password: &str) -> Result<(), PasswordError> {
        validate_password(password)?;
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| PasswordError::Io("no password file is configured".to_string()))?;
        let password_hash = ah_auth::hash_password(password)
            .map_err(|error| PasswordError::Io(format!("hashing the password failed: {error}")))?;
        let file = PasswordFile {
            version: PASSWORD_FILE_VERSION,
            password_hash,
        };
        write_private_json(path, &file).map_err(|error| match error {
            FactorError::Io(message) => PasswordError::Io(message),
            other => PasswordError::Io(other.to_string()),
        })
    }

    /// Whether a password is set and its file is readable.
    pub fn is_set(&self) -> bool {
        self.stored_hash().is_some()
    }

    /// Whether `password` is the one set. `false` when none is set, when the
    /// file is missing, unreadable or malformed, and for a password over
    /// [`MAX_PASSWORD_BYTES`]. Argon2id is deliberately slow, so call this off
    /// the async workers.
    pub fn verify(&self, password: &str) -> bool {
        self.check(password) == PasswordCheck::Verified
    }

    /// Check `password` against the one set, telling a wrong password from
    /// no usable password. A password over [`MAX_PASSWORD_BYTES`] is wrong.
    /// Argon2id is deliberately slow, so call this off the async workers.
    ///
    /// Without a usable hash the password is still checked against a fixed
    /// dummy hash, so the answer takes as long either way.
    pub fn check(&self, password: &str) -> PasswordCheck {
        let stored = self.stored_hash();
        if password.len() > MAX_PASSWORD_BYTES {
            return if stored.is_some() {
                PasswordCheck::Wrong
            } else {
                PasswordCheck::NotSet
            };
        }
        // A hash the hasher cannot parse takes the dummy path too, and counts
        // as no usable password: nothing could ever match it.
        match stored.map(|hash| ah_auth::verify_password(password, &hash)) {
            Some(Ok(true)) => PasswordCheck::Verified,
            Some(Ok(false)) => PasswordCheck::Wrong,
            Some(Err(_)) | None => {
                let _ = ah_auth::verify_password(password, dummy_hash());
                PasswordCheck::NotSet
            }
        }
    }

    /// The command that sets this store's password, for the `password_not_set`
    /// answer: always with `--db-path`, because the hub cannot tell which
    /// default the visitor's shell would resolve (SETPW-AREQ3). `None` when the
    /// store has no file.
    pub fn set_command(&self) -> Option<String> {
        let database = self.path.as_deref()?.with_file_name("daemon.sqlite");
        Some(format!(
            "ah server set-password --db-path {}",
            shell_quote(&database.to_string_lossy())
        ))
    }

    /// The stored hash, when the file exists, parses and names this version.
    /// A file that exists but is damaged is logged (its path, never its
    /// content) and counts as no password.
    fn stored_hash(&self) -> Option<String> {
        let path = self.path.as_deref()?;
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(_) => {
                tracing::error!(path = %path.display(), "the WebUI password file is unreadable");
                return None;
            }
        };
        match serde_json::from_slice::<PasswordFile>(&bytes) {
            Ok(file) if file.version == PASSWORD_FILE_VERSION => Some(file.password_hash),
            _ => {
                tracing::error!(
                    path = %path.display(),
                    "the WebUI password file is malformed; sign-in is unavailable until it is fixed or removed"
                );
                None
            }
        }
    }
}

/// What checking a password against the store found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordCheck {
    Verified,
    Wrong,
    /// No password is set, or its file is unreadable or damaged.
    NotSet,
}

/// `text` as one POSIX shell word: unchanged when it holds only characters a
/// shell never interprets, otherwise in single quotes.
fn shell_quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:,@%".contains(c));
    if plain {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// The hash a password is checked against when none is set. Computed once, on
/// first use, with the same parameters as a real one.
fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| ah_auth::hash_password("webui-password-timing-filler").unwrap_or_default())
}

/// The throttle's per-address wait after `failures` consecutive failures: none
/// after none, then 1 s, 2 s, 4 s and so on, doubling, capped at
/// [`MAX_BACKOFF`].
pub fn backoff_after(failures: u32) -> Duration {
    if failures == 0 {
        return Duration::ZERO;
    }
    let seconds = 1u64.checked_shl(failures - 1).unwrap_or(u64::MAX);
    Duration::from_secs(seconds.min(MAX_BACKOFF.as_secs()))
}

/// One address's failures, and whether an attempt from it is running.
#[derive(Debug, Clone, Copy)]
struct AddressEntry {
    failures: u32,
    last_failure: Instant,
    in_flight: bool,
}

/// Throttles sign-in attempts per client address.
///
/// After each failure an address waits [`backoff_after`] before its next
/// attempt. Only one attempt per address runs at a time, so parallel guesses
/// from one address cannot all pass the wait before the first failure is
/// recorded. A success clears the address. Requests whose peer address is not
/// known share one bucket (`None`), so they cannot evade the throttle. The
/// address is the socket's peer, never a header the client chooses. The state is
/// in memory, so a restart clears it.
#[derive(Debug, Default)]
pub struct SignInThrottle {
    addresses: Mutex<HashMap<Option<IpAddr>, AddressEntry>>,
}

impl SignInThrottle {
    /// Begin an attempt from `address` at `now`, or `Err(wait)` when the
    /// address must wait (for the backoff, for an attempt in flight, or because
    /// the throttle is full).
    pub fn begin(
        &self,
        address: Option<IpAddr>,
        now: Instant,
    ) -> Result<SignInAttempt<'_>, Duration> {
        let Ok(mut addresses) = self.addresses.lock() else {
            return Err(FULL_RETRY);
        };
        addresses.retain(|_, entry| {
            entry.in_flight || now.saturating_duration_since(entry.last_failure) < IDLE_EXPIRY
        });
        match addresses.get_mut(&address) {
            Some(entry) => {
                if entry.in_flight {
                    return Err(IN_FLIGHT_RETRY);
                }
                let ready = entry.last_failure + backoff_after(entry.failures);
                if now < ready {
                    return Err(ready.saturating_duration_since(now));
                }
                entry.in_flight = true;
            }
            None => {
                if addresses.len() >= MAX_TRACKED_ADDRESSES {
                    return Err(FULL_RETRY);
                }
                addresses.insert(
                    address,
                    AddressEntry {
                        failures: 0,
                        last_failure: now,
                        in_flight: true,
                    },
                );
            }
        }
        Ok(SignInAttempt {
            throttle: self,
            address,
            settled: false,
        })
    }

    /// Stop an unsettled attempt. An address with no failure is forgotten; one
    /// with failures stays, its attempt no longer running.
    fn release(&self, address: Option<IpAddr>) {
        if let Ok(mut addresses) = self.addresses.lock() {
            if let Some(entry) = addresses.get_mut(&address) {
                if entry.failures == 0 {
                    addresses.remove(&address);
                } else {
                    entry.in_flight = false;
                }
            }
        }
    }
}

/// A sign-in attempt in progress. Settle it with [`Self::succeeded`] or
/// [`Self::failed`]. Dropped unsettled, it counts as neither (a server error
/// proves nothing about the password).
#[derive(Debug)]
#[must_use = "settle the attempt with `succeeded` or `failed`"]
pub struct SignInAttempt<'a> {
    throttle: &'a SignInThrottle,
    address: Option<IpAddr>,
    settled: bool,
}

impl SignInAttempt<'_> {
    /// The password was right: the address starts afresh.
    pub fn succeeded(mut self) {
        self.settled = true;
        if let Ok(mut addresses) = self.throttle.addresses.lock() {
            addresses.remove(&self.address);
        }
    }

    /// The password was wrong: the address waits longer before its next try.
    pub fn failed(mut self, now: Instant) {
        self.settled = true;
        if let Ok(mut addresses) = self.throttle.addresses.lock() {
            if let Some(entry) = addresses.get_mut(&self.address) {
                entry.failures = entry.failures.saturating_add(1);
                entry.last_failure = now;
                entry.in_flight = false;
            }
        }
    }
}

impl Drop for SignInAttempt<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.throttle.release(self.address);
        }
    }
}

/// The WebUI sign-in as the server holds it: the password store and the
/// throttle that guards it. Held by [`UiAuth`](crate::data_auth::UiAuth), which
/// mints the sessions it admits.
#[derive(Debug, Default)]
pub struct WebuiPasswordSignIn {
    pub store: WebuiPasswordStore,
    pub throttle: SignInThrottle,
}

impl WebuiPasswordSignIn {
    /// Sign-in backed by the password file at `path` (`None`: no password).
    pub fn new(path: Option<PathBuf>) -> Self {
        Self {
            store: WebuiPasswordStore::new(path),
            throttle: SignInThrottle::default(),
        }
    }
}

/// Body of `POST /api/v1/auth/password/session`.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PasswordSessionRequest {
    password: String,
    /// "Keep me signed in" (WebUI-PRD WSIGN-AREQ4). Absent means `false`.
    #[serde(default)]
    keep_signed_in: bool,
}

impl std::fmt::Debug for PasswordSessionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordSessionRequest")
            .field("password", &"<redacted>")
            .field("keep_signed_in", &self.keep_signed_in)
            .finish()
    }
}

/// Whether the browser says the request came from the WebUI's own origin, or
/// from the user typing the address (`none`). A request without the header
/// (not a browser that sends Fetch Metadata) is allowed, as the cookie checks
/// allow it; the rest of the password's protection does not depend on it.
pub(crate) fn sign_in_fetch_is_allowed(headers: &HeaderMap) -> bool {
    match headers.get("sec-fetch-site") {
        None => true,
        Some(value) => matches!(value.to_str(), Ok("same-origin" | "none")),
    }
}

/// `POST /api/v1/auth/password/session`: sign the browser in with the WebUI
/// password.
///
/// `204` with the session cookie on success (`Max-Age` only when
/// `keepSignedIn`, `Secure` behind a trusted TLS proxy). `401
/// invalid_password` for a wrong password, `401 password_not_set` with the
/// command that sets one when none is usable. `429` with `Retry-After` while
/// the address waits. `403` for a request another site made. `503` when the
/// session could not be recorded. The body must be JSON, so a cross-site form
/// cannot send the password (the extractor refuses it). The route is open
/// because it authenticates its own caller, as the API-key exchange does
/// (`crate::middleware::tenant::is_tenant_exempt_path`). Every outcome is
/// logged once ([`crate::webui_session::SignInEvents`]).
pub async fn password_session(
    State(state): State<AppState>,
    peer: Option<ConnectInfo<SocketAddr>>,
    headers: HeaderMap,
    Json(request): Json<PasswordSessionRequest>,
) -> Response {
    use crate::webui_session::{SignInMethod, SignInOutcome, request_origin};
    let origin = request_origin(
        peer.map(|ConnectInfo(addr)| addr.ip()),
        &headers,
        &state.ui_auth.web_sessions().config().trusted_proxies,
    );
    let events = state.ui_auth.sign_in_events();
    let record = |outcome| events.record(SignInMethod::Password, outcome, &origin);
    if !sign_in_fetch_is_allowed(&headers) {
        record(SignInOutcome::CrossSite);
        return json_error(
            StatusCode::FORBIDDEN,
            "cross_site_sign_in",
            "the WebUI password sign-in is refused for a request another site made",
        );
    }
    let sign_in = state.ui_auth.passkey_sign_in();
    let mode = sign_in.config.mode;
    // In `password+passkey` the password only hands out a ticket for the passkey
    // step. With no passkey offered (no home name) that step would refuse, so the
    // password is refused here and no ticket is issued.
    if !mode.offers_password() || (mode.needs_ticket() && !sign_in.config.passkey_offered()) {
        record(SignInOutcome::NotOffered);
        return json_error(
            StatusCode::NOT_FOUND,
            "sign_in_method_not_offered",
            "password sign-in is not offered by this hub",
        );
    }
    let attempt =
        match state.ui_auth.password_sign_in().throttle.begin(origin.client, Instant::now()) {
            Ok(attempt) => attempt,
            Err(wait) => {
                record(SignInOutcome::Throttled {
                    retry_after_s: retry_after_secs(wait),
                });
                return throttled(wait);
            }
        };
    // Read before the check: a password change revokes every session and bumps
    // it, so a sign-in that proved the old password then mints nothing.
    let generation = state.ui_auth.web_sessions().generation();
    // Argon2id is slow: check on a blocking thread, with the password in a
    // buffer that is wiped when the check is done.
    let keep_signed_in = request.keep_signed_in;
    let password = Zeroizing::new(request.password);
    let store = state.ui_auth.password_sign_in().store.clone();
    let checked = match tokio::task::spawn_blocking(move || store.check(&password)).await {
        Ok(checked) => checked,
        Err(_) => {
            record(SignInOutcome::Error);
            return ServerError::Internal("the WebUI password check failed".to_string())
                .into_response();
        }
    };
    match checked {
        PasswordCheck::Verified => {}
        PasswordCheck::Wrong => {
            attempt.failed(Instant::now());
            record(SignInOutcome::WrongPassword);
            return json_error(
                StatusCode::UNAUTHORIZED,
                "invalid_password",
                "the password was not recognized",
            );
        }
        PasswordCheck::NotSet => {
            // Nothing could be guessed, so the address is not made to wait
            // (SETPW-AREQ3): the attempt is dropped unsettled.
            drop(attempt);
            record(SignInOutcome::PasswordNotSet);
            return password_not_set(&state.ui_auth.password_sign_in().store);
        }
    }
    if mode.needs_ticket() {
        // Both factors are required: the password step only hands over a
        // single-use ticket, which carries the "keep me signed in" choice, and
        // the passkey step mints the session.
        let ticket = match state
            .ui_auth
            .passkey_sign_in()
            .book
            .issue_ticket(keep_signed_in, Instant::now())
        {
            Ok(ticket) => ticket,
            Err(error) => {
                record(SignInOutcome::Error);
                return ServerError::Internal(error.to_string()).into_response();
            }
        };
        attempt.succeeded();
        record(SignInOutcome::PasskeyPending);
        return (
            StatusCode::OK,
            Json(serde_json::json!({"ticket": b64(&ticket), "next": "passkey"})),
        )
            .into_response();
    }
    match crate::webui_session::signed_in_response(
        &state.ui_auth,
        crate::webui_session::WebSessionMethod::Password,
        keep_signed_in,
        &origin,
        generation,
    )
    .await
    {
        Ok(response) => {
            attempt.succeeded();
            record(SignInOutcome::SignedIn);
            response
        }
        Err(error) => {
            record(SignInOutcome::Error);
            error.into_response()
        }
    }
}

/// The `401 password_not_set` answer: the message, the exact command that sets
/// the password for this hub, and the account the hub runs as.
fn password_not_set(store: &WebuiPasswordStore) -> Response {
    let user = whoami::username().unwrap_or_else(|_| "the hub's user".to_string());
    let command = store.set_command();
    let message = match &command {
        Some(command) => format!(
            "no password is set on this hub; on the hub's computer, as {user}, run `{command}`"
        ),
        None => "no password can be set on this server".to_string(),
    };
    (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({
            "error": "password_not_set",
            "message": message,
            "command": command,
            "user": user,
        })),
    )
        .into_response()
}

/// Whole seconds of `wait`, rounded up, at least one.
pub(crate) fn retry_after_secs(wait: Duration) -> u64 {
    (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1)
}

/// The `429` answer of a throttled attempt, with its `Retry-After` in whole
/// seconds (rounded up, at least one).
pub(crate) fn throttled(wait: Duration) -> Response {
    let seconds = retry_after_secs(wait);
    // The message states the wait and that nothing changed, so a lockout is
    // never read as a forgotten password (the operator's report of 2026-11-06).
    let mut response = json_error(
        StatusCode::TOO_MANY_REQUESTS,
        "too_many_attempts",
        &format!(
            "too many sign-in attempts from this address; try again in {seconds} s \
             (the password was not changed)"
        ),
    );
    if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// The route of the owner's password change, `PUT /api/v1/auth/webui-password`.
pub const ADMIN_PASSWORD_PATH: &str = "/api/v1/auth/webui-password";

/// Body of `PUT /api/v1/auth/webui-password`.
#[derive(Deserialize)]
pub struct SetPasswordRequest {
    password: String,
}

impl std::fmt::Debug for SetPasswordRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetPasswordRequest").field("password", &"<redacted>").finish()
    }
}

/// `PUT /api/v1/auth/webui-password`: set the hub's WebUI password over its
/// admin API, for `ah server set-password --server` (`specs/CLI/server.md`
/// SETPW-AREQ2).
///
/// Offered only by a single-user server with REST authentication (`404`
/// otherwise), and only to an `Authorization` credential, which the tenant
/// middleware has validated by the time this runs: a browser's cookie is
/// refused (`403`), so a page cannot change the password it signed in with.
/// The password follows the length rules (`400`). Every web session is then
/// revoked, since the old password may be known (WebUI-PRD WSIGN-AREQ3).
/// Answers `200 {"status":"set","sessionsEnded":n}`, never the hash.
pub async fn set_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SetPasswordRequest>,
) -> Response {
    let offered = matches!(
        state.config.deployment_mode,
        crate::config::DeploymentMode::SingleUser
    ) && crate::auth::AuthConfig::from_server_config(&state.config).requires_auth();
    if !offered {
        return json_error(
            StatusCode::NOT_FOUND,
            "not_offered",
            "this server has no REST authentication, so its WebUI asks for no password",
        );
    }
    if headers.get(header::AUTHORIZATION).is_none() {
        return json_error(
            StatusCode::FORBIDDEN,
            "credential_required",
            "the WebUI password is set with the hub's API credential, not a browser session",
        );
    }
    let password = Zeroizing::new(request.password);
    if let Err(error) = validate_password(&password) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "invalid_password_rule",
            &error.to_string(),
        );
    }
    let store = state.ui_auth.password_sign_in().store.clone();
    let set = tokio::task::spawn_blocking(move || store.set(&password)).await;
    match set {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::error!(error = %error, "could not set the WebUI password");
            return ServerError::Internal("the WebUI password could not be saved".to_string())
                .into_response();
        }
        Err(_) => {
            return ServerError::Internal("the WebUI password could not be saved".to_string())
                .into_response();
        }
    }
    let ended = match state.ui_auth.web_sessions().revoke_all().await {
        Ok(ended) => ended,
        Err(error) => {
            // The password is changed; say so, and that the sessions were not
            // ended, so the owner can retry rather than believe they were.
            tracing::error!("the WebUI password was set, but its sessions could not be ended");
            return error.into_response();
        }
    };
    tracing::info!(
        target: "ah_audit",
        event = "webui_password_set",
        via = "admin-api",
        sessions_ended = ended,
        "the WebUI password was set over the admin API; every WebUI session was ended"
    );
    (
        StatusCode::OK,
        Json(serde_json::json!({"status": "set", "sessionsEnded": ended})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    //! Unit tests of the store and the throttle. They touch the real
    //! filesystem (a temporary directory, owner-only modes) and the real
    //! Argon2id hasher; no test double stands in for either. The clock is the
    //! one thing passed in rather than read, so the throttle's schedule can be
    //! checked without sleeping. The HTTP endpoint is tested end to end in
    //! `crates/ah-rest-server/tests/webui_password_sign_in.rs`.

    use super::*;
    use std::net::Ipv4Addr;

    const PASSWORD: &str = "correct horse battery";

    fn address(last: u8) -> Option<IpAddr> {
        Some(IpAddr::V4(Ipv4Addr::new(192, 168, 1, last)))
    }

    #[test]
    fn the_password_is_stored_as_an_owner_only_argon2id_hash() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join(PASSWORD_FILE_NAME);
        let store = WebuiPasswordStore::new(Some(path.clone()));

        store.set(PASSWORD).expect("set");

        let bytes = std::fs::read(&path).expect("read the password file");
        let text = String::from_utf8(bytes.clone()).expect("utf8");
        assert!(
            text.contains("$argon2id$"),
            "the file holds an Argon2id hash"
        );
        assert!(
            !bytes.windows(PASSWORD.len()).any(|window| window == PASSWORD.as_bytes()),
            "the plaintext password must not be in the file"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "the file is owner-only");
        }
        assert!(store.is_set());
        assert!(store.verify(PASSWORD));
        assert!(!store.verify("correct horse battery staple"));
    }

    #[test]
    fn a_password_outside_the_length_rules_is_not_stored() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join(PASSWORD_FILE_NAME);
        let store = WebuiPasswordStore::new(Some(path.clone()));

        assert!(matches!(store.set("short"), Err(PasswordError::Invalid(_))));
        let too_long = "x".repeat(MAX_PASSWORD_BYTES + 1);
        assert!(matches!(
            store.set(&too_long),
            Err(PasswordError::Invalid(_))
        ));
        assert!(!path.exists(), "a refused password writes nothing");
    }

    #[test]
    fn a_store_with_no_usable_file_verifies_nothing() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join(PASSWORD_FILE_NAME);

        let unconfigured = WebuiPasswordStore::default();
        assert!(!unconfigured.verify(PASSWORD));
        assert!(!unconfigured.is_set());

        let missing = WebuiPasswordStore::new(Some(path.clone()));
        assert!(!missing.verify(PASSWORD));

        std::fs::write(
            &path,
            b"{\"version\": 1, \"passwordHash\": \"$argon2id$junk\", \"extra\": 1}",
        )
        .expect("write a damaged file");
        let damaged = WebuiPasswordStore::new(Some(path));
        assert!(!damaged.verify(PASSWORD), "a damaged file verifies nothing");
        assert!(!damaged.is_set());
    }

    #[test]
    fn the_backoff_doubles_from_one_second_and_stops_at_five_minutes() {
        assert_eq!(backoff_after(0), Duration::ZERO);
        assert_eq!(backoff_after(1), Duration::from_secs(1));
        assert_eq!(backoff_after(2), Duration::from_secs(2));
        assert_eq!(backoff_after(3), Duration::from_secs(4));
        assert_eq!(backoff_after(9), Duration::from_secs(256));
        assert_eq!(backoff_after(10), MAX_BACKOFF);
        assert_eq!(backoff_after(u32::MAX), MAX_BACKOFF);
    }

    #[test]
    fn a_failed_sign_in_makes_its_address_wait_before_the_next_attempt() {
        let throttle = SignInThrottle::default();
        let t0 = Instant::now();

        throttle.begin(address(1), t0).expect("first attempt").failed(t0);
        let wait = throttle
            .begin(address(1), t0 + Duration::from_millis(500))
            .expect_err("a second attempt inside the backoff waits");
        assert_eq!(wait, Duration::from_millis(500));
        throttle
            .begin(address(1), t0 + Duration::from_secs(1))
            .expect("after the backoff the attempt may run")
            .failed(t0 + Duration::from_secs(1));
        assert!(
            throttle.begin(address(1), t0 + Duration::from_secs(2)).is_err(),
            "the second failure doubles the wait to two seconds"
        );
    }

    #[test]
    fn only_one_attempt_per_address_runs_at_a_time() {
        let throttle = SignInThrottle::default();
        let now = Instant::now();

        let running = throttle.begin(address(2), now).expect("first attempt");
        assert!(
            throttle.begin(address(2), now).is_err(),
            "a parallel attempt from the same address waits"
        );
        drop(running);
        assert!(
            throttle.begin(address(2), now).is_ok(),
            "dropping an attempt unsettled releases it without a failure"
        );
    }

    #[test]
    fn a_success_clears_the_address_and_other_addresses_are_not_throttled() {
        let throttle = SignInThrottle::default();
        let t0 = Instant::now();
        // Each failure is ten minutes after the last, so every attempt is past
        // its backoff and the failures accumulate.
        for step in 0..3 {
            let at = t0 + Duration::from_secs(600 * step);
            throttle.begin(address(3), at).expect("attempt").failed(at);
        }
        let t_end = t0 + Duration::from_secs(1200);
        assert!(throttle.begin(address(3), t_end).is_err());
        assert!(
            throttle.begin(address(4), t_end).is_ok(),
            "another address is not throttled by this one"
        );

        let later = t_end + Duration::from_secs(60);
        throttle
            .begin(address(3), later)
            .expect("attempt after the backoff")
            .succeeded();
        assert!(
            throttle.begin(address(3), later).is_ok(),
            "a success starts the address afresh"
        );
    }

    #[test]
    fn a_full_throttle_refuses_a_new_address_until_entries_expire() {
        let throttle = SignInThrottle::default();
        let t0 = Instant::now();
        for index in 0..MAX_TRACKED_ADDRESSES {
            let ip = IpAddr::V4(Ipv4Addr::from(index as u32 + 1));
            throttle.begin(Some(ip), t0).expect("tracked").failed(t0);
        }
        let fresh = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
        assert!(
            throttle.begin(Some(fresh), t0).is_err(),
            "a full throttle refuses"
        );
        let after_expiry = t0 + IDLE_EXPIRY + Duration::from_secs(1);
        assert!(
            throttle.begin(Some(fresh), after_expiry).is_ok(),
            "idle entries expire, freeing room"
        );
    }
}
