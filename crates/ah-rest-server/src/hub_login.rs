// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Hub access by user login (`specs/Hub-User-Login.md`).
//!
//! A device credential (a named key of `AH_API_KEYS_DIR`, or the session
//! exchanged for one) proves which machine asks and lets it **enrol**;
//! everything else is done as the user, with a login session the user granted
//! to that machine (HUL-AREQ1, HUL-AREQ2). This module holds:
//!
//! * the hub's settings ([`HubLoginSettings`]: `auth.device-credentials`,
//!   `auth.user-refresh-lifetime`, and the lifetimes of the grant);
//! * the one gate over the router ([`device_credential_gate`]) with the one
//!   table of endpoints a device credential may call
//!   ([`DEVICE_CREDENTIAL_ENDPOINTS`], HUL § 4.1), which also refuses the access
//!   tokens of a revoked user login, and ends the connections a login's
//!   access token opened (SSE streams, the daemon channel, WebSockets) when
//!   the login is revoked ([`LoginRevocations`]);
//! * how a login ends, with what it brings down ([`end_logins`]): its access
//!   tokens, its open connections and the remote LLM proxy tokens it issued
//!   (decision Q2), whoever ends it (the holder, the user, the revocation of
//!   the executor it was granted to, the removal of its device key);
//! * the refresh token of a user login ([`UserLoginRefreshToken`]): a MAC over
//!   the login's id and its rotation counter, so the database stores no
//!   token, and the current token can be handed again to a renewer that
//!   presents the previous one within the rotation grace (HUL-AREQ4).
//!
//! The device-authorization endpoints themselves are
//! `crate::handlers::hub_login`.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hmac::{Hmac, Mac};
use hyper::body::{Body as HttpBody, Frame, SizeHint};
use sha2::Sha256;
use tokio::sync::watch;

use crate::auth::{AuthConfig, CredentialClass};

/// Environment variable that sets `auth.device-credentials` for a server
/// process (`ah server start --device-credentials` reads it too).
pub const DEVICE_CREDENTIALS_ENV: &str = "AH_DEVICE_CREDENTIALS";

/// Response header that marks a call a device credential made outside
/// enrolment while the hub is in [`DeviceCredentialsPolicy::Warn`].
pub const DEPRECATION_HEADER: &str = "ah-deprecation";

/// The value of [`DEPRECATION_HEADER`].
pub const DEPRECATION_VALUE: &str = "user-login-required";

/// Refusal code of a device credential outside enrolment (HUL-AREQ1).
pub const USER_LOGIN_REQUIRED: &str = "user_login_required";

/// Refusal code of a revoked user login (HUL-AREQ4).
pub const LOGIN_REVOKED: &str = "login_revoked";

/// Refusal code of a user login whose configured refresh lifetime ended.
pub const LOGIN_EXPIRED: &str = "login_expired";

/// How a hub treats a device credential on a non-enrolment endpoint
/// (`auth.device-credentials`, HUL-AREQ5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DeviceCredentialsPolicy {
    /// Accepted, as before this rule.
    Legacy,
    /// Accepted, with [`DEPRECATION_HEADER`] on the response and a log line
    /// per device per hour.
    #[default]
    Warn,
    /// Refused with `403 user_login_required`.
    EnrolmentOnly,
}

impl DeviceCredentialsPolicy {
    /// The setting's spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Warn => "warn",
            Self::EnrolmentOnly => "enrolment-only",
        }
    }
}

impl std::fmt::Display for DeviceCredentialsPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for DeviceCredentialsPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "legacy" => Ok(Self::Legacy),
            "warn" => Ok(Self::Warn),
            "enrolment-only" => Ok(Self::EnrolmentOnly),
            other => Err(format!(
                "auth.device-credentials must be one of legacy, warn, enrolment-only; got {other:?}"
            )),
        }
    }
}

/// Parse a lifetime setting (`auth.user-refresh-lifetime`): a whole number of
/// seconds, or a whole number with one of the suffixes `s`, `m`, `h`, `d`
/// (`"90d"`). Zero is refused: a login that ends as it starts is a mistake,
/// and "no expiry" is spelled by leaving the setting out.
pub fn parse_lifetime(value: &str) -> Result<Duration, String> {
    let value = value.trim();
    let (digits, unit) = match value.char_indices().last() {
        Some((index, unit @ ('s' | 'm' | 'h' | 'd'))) => (&value[..index], unit),
        _ => (value, 's'),
    };
    let amount: u64 = digits
        .parse()
        .map_err(|_| format!("{value:?} is not a lifetime (a number with s, m, h or d)"))?;
    let unit_secs = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        _ => 86_400,
    };
    let secs = amount
        .checked_mul(unit_secs)
        .filter(|secs| *secs > 0)
        .ok_or_else(|| format!("{value:?} is not a positive lifetime"))?;
    Ok(Duration::from_secs(secs))
}

/// The hub's user-login settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubLoginSettings {
    /// `auth.device-credentials` (HUL-AREQ5).
    pub device_credentials: DeviceCredentialsPolicy,
    /// `auth.user-refresh-lifetime`: how long a user login can be renewed
    /// after it was granted. `None` (the default): until it is revoked
    /// (Identity-Lifetimes.md §2 rule 1).
    pub user_refresh_lifetime: Option<Duration>,
    /// How long a rotated-out refresh token is still accepted (HUL-AREQ4: 60
    /// seconds). A setting only so tests need not wait a minute.
    pub refresh_grace: Duration,
    /// How long a device code is honored (Identity-Lifetimes.md §2 rule 5: 10
    /// minutes). A setting only so tests need not wait.
    pub device_code_lifetime: Duration,
    /// The polling interval the device-code response gives (RFC 8628 §3.2).
    pub poll_interval: Duration,
}

impl Default for HubLoginSettings {
    fn default() -> Self {
        Self {
            device_credentials: DeviceCredentialsPolicy::default(),
            user_refresh_lifetime: None,
            refresh_grace: Duration::from_secs(60),
            device_code_lifetime: Duration::from_secs(600),
            poll_interval: Duration::from_secs(5),
        }
    }
}

/// One endpoint a device credential may call.
struct DeviceCredentialEndpoint {
    method: Method,
    path: &'static str,
}

const fn endpoint(method: Method, path: &'static str) -> DeviceCredentialEndpoint {
    DeviceCredentialEndpoint { method, path }
}

/// The endpoints a device credential may call (`specs/Hub-User-Login.md`
/// § 4.1). The one place this list lives: everything else needs a user
/// credential once the hub is [`DeviceCredentialsPolicy::EnrolmentOnly`].
///
/// The executor's fleet QUIC channel is not HTTP and is untouched (§ 7 Q3).
/// The public endpoints are listed so that a client that sends its credential
/// everywhere is not refused what needs none.
const DEVICE_CREDENTIAL_ENDPOINTS: &[DeviceCredentialEndpoint] = &[
    // Exchange a device key for a device session; renew a device session.
    endpoint(Method::POST, "/api/v1/auth/api-key/session"),
    endpoint(Method::POST, "/api/v1/auth/token"),
    // Enrolment: mint the executor's enrolment capability, redeem it, renew
    // the SVID.
    endpoint(Method::POST, "/api/v1/executors/self-enroll"),
    endpoint(Method::POST, "/api/v1/executors/enroll"),
    // Ask the user for a login, and collect it.
    endpoint(Method::POST, "/api/v1/auth/device/code"),
    endpoint(Method::POST, "/api/v1/auth/device/token"),
    // Public.
    endpoint(Method::GET, "/healthz"),
    endpoint(Method::GET, "/api/v1/healthz"),
    endpoint(Method::GET, "/readyz"),
    endpoint(Method::GET, "/api/v1/readyz"),
    endpoint(Method::GET, "/version"),
    endpoint(Method::GET, "/api/v1/version"),
    endpoint(Method::GET, "/openapi.json"),
    endpoint(Method::GET, "/api/v1/openapi.json"),
];

/// Whether a device credential may call `method path` under any policy.
pub fn is_device_credential_endpoint(method: &Method, path: &str) -> bool {
    DEVICE_CREDENTIAL_ENDPOINTS.iter().any(|allowed| {
        allowed.path == path
            && (allowed.method == method
                || (allowed.method == Method::GET && method == Method::HEAD))
    })
}

/// How often the hub logs, per device, that a device credential was used
/// outside enrolment under [`DeviceCredentialsPolicy::Warn`].
const WARN_LOG_INTERVAL: Duration = Duration::from_secs(3600);

/// The state of [`device_credential_gate`].
pub struct DeviceCredentialGate {
    auth: AuthConfig,
    policy: DeviceCredentialsPolicy,
    /// Where user logins are kept, to refuse the access tokens of a revoked
    /// one. `None`: no user login can exist (no database), nothing to check.
    db: Option<Arc<ah_local_db::Database>>,
    /// Told when a login is revoked; the connections its access tokens
    /// opened watch it ([`LoginRevoked`]).
    revocations: Arc<LoginRevocations>,
    /// When each device was last logged under `warn`.
    warned: Mutex<HashMap<String, Instant>>,
}

impl DeviceCredentialGate {
    /// The gate of a server authenticating with `auth`, keeping user logins
    /// in `db` and announcing their revocations through `revocations` (the
    /// server's [`crate::state::AppState::login_revocations`], so that every
    /// listener of one server shares it).
    pub fn new(
        auth: AuthConfig,
        policy: DeviceCredentialsPolicy,
        db: Option<Arc<ah_local_db::Database>>,
        revocations: Arc<LoginRevocations>,
    ) -> Arc<Self> {
        Arc::new(Self {
            auth,
            policy,
            db,
            revocations,
            warned: Mutex::new(HashMap::new()),
        })
    }

    /// The gate of the server whose state is `state`, as its listeners mount
    /// it (the REST router, the ACP WebSocket listener).
    pub fn for_state(state: &crate::state::AppState) -> Arc<Self> {
        Self::new(
            AuthConfig::from_server_config(&state.config),
            state.config.hub_login.device_credentials,
            Some(Arc::clone(&state.db)),
            Arc::clone(&state.login_revocations),
        )
    }

    /// Whether `device` should be logged now; records that it was.
    fn should_log(&self, device: &str) -> bool {
        let now = Instant::now();
        let mut warned = self.warned.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        match warned.get(device) {
            Some(last) if now.duration_since(*last) < WARN_LOG_INTERVAL => false,
            _ => {
                warned.insert(device.to_string(), now);
                true
            }
        }
    }

    /// What the gate does with a request carrying `authorization` to
    /// `method path` (see [`device_credential_gate`]).
    async fn admit(
        &self,
        method: Method,
        path: String,
        authorization: Option<String>,
    ) -> Admission {
        match self.auth.classify_credential(authorization.as_deref()) {
            CredentialClass::User {
                login_id: Some(login_id),
                ..
            } => {
                let Some(db) = self.db.as_deref() else {
                    return Admission::Pass;
                };
                // Watch before checking: a revocation that commits after the
                // check below still reaches this request's connection.
                let revoked = self.revocations.subscribe(&login_id);
                match login_state(db, &self.auth, &self.revocations, &login_id).await {
                    Ok(LoginState::Active) => Admission::UserLogin(revoked),
                    Ok(state) => Admission::Refuse(ended_login(state)),
                    Err(error) => {
                        tracing::error!(error = %error, "could not read the user login store");
                        Admission::Refuse(refusal(
                            StatusCode::SERVICE_UNAVAILABLE,
                            "login_store_unavailable",
                            "the hub could not check this user login; retry",
                        ))
                    }
                }
            }
            CredentialClass::Device { name } => {
                if is_device_credential_endpoint(&method, &path) {
                    return Admission::Pass;
                }
                match self.policy {
                    DeviceCredentialsPolicy::Legacy => Admission::Pass,
                    DeviceCredentialsPolicy::Warn => {
                        if self.should_log(&name) {
                            tracing::warn!(
                                target: "ah_audit",
                                event = "device_credential_outside_enrolment",
                                device = %name,
                                method = %method,
                                path = %path,
                                "a device credential called a non-enrolment endpoint; the host \
                                 needs `ah login` (auth.device-credentials = warn; logged once \
                                 per device per hour)"
                            );
                        }
                        Admission::Deprecated
                    }
                    DeviceCredentialsPolicy::EnrolmentOnly => {
                        tracing::info!(
                            target: "ah_audit",
                            event = "device_credential_refused",
                            device = %name,
                            method = %method,
                            path = %path,
                            "refused a device credential outside enrolment"
                        );
                        Admission::Refuse(user_login_required())
                    }
                }
            }
            CredentialClass::User { login_id: None, .. } | CredentialClass::Unclassified => {
                Admission::Pass
            }
        }
    }
}

/// What [`device_credential_gate`] does with one request.
enum Admission {
    /// Passed unchanged.
    Pass,
    /// Passed, marked with [`DEPRECATION_HEADER`] (a device credential
    /// outside enrolment under `warn`).
    Deprecated,
    /// Passed: an active user login's access token. Its response, and any
    /// connection the request upgrades to, end when the login is revoked.
    UserLogin(LoginRevoked),
    /// Answered by the gate.
    Refuse(Response),
}

/// The open connections of each user login, told when it is revoked
/// (HUL-AREQ4: "revocation ends it"). A request authorized by a login's access
/// token is admitted only while the login is active, but an SSE stream, the
/// daemon channel or a WebSocket outlives that check by hours; each watches
/// its login here and closes when it is revoked.
///
/// One per server ([`crate::state::AppState::login_revocations`]); every way a
/// login ends calls [`Self::revoked`] through [`end_logins`]. In memory only:
/// a restarted hub has no open connections to end.
#[derive(Debug, Default)]
pub struct LoginRevocations {
    watched: Mutex<HashMap<String, watch::Sender<bool>>>,
}

impl LoginRevocations {
    /// Watch `login_id` until it is revoked.
    pub fn subscribe(&self, login_id: &str) -> LoginRevoked {
        let mut watched = self.watched.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        // Forget the logins nobody watches any more, so the map holds only
        // the logins with an open connection.
        watched.retain(|_, sender| sender.receiver_count() > 0);
        let sender = watched.entry(login_id.to_string()).or_insert_with(|| watch::channel(false).0);
        LoginRevoked(sender.subscribe())
    }

    /// `login_id` was revoked: end every connection that watches it.
    pub fn revoked(&self, login_id: &str) {
        let sender = self
            .watched
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(login_id);
        if let Some(sender) = sender {
            // No receiver left is not an error: nothing was open.
            let _ = sender.send(true);
        }
    }

    /// How many logins have a watched connection (for tests).
    pub fn watched_logins(&self) -> usize {
        let mut watched = self.watched.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        watched.retain(|_, sender| sender.receiver_count() > 0);
        watched.len()
    }
}

/// One connection's watch of its user login ([`LoginRevocations::subscribe`]).
/// [`device_credential_gate`] puts it into the extensions of every request an
/// active login's access token authorizes; a handler that upgrades the
/// request takes it (`Option<Extension<LoginRevoked>>`) and runs the upgraded
/// connection under [`until_login_revoked`].
#[derive(Debug, Clone)]
pub struct LoginRevoked(watch::Receiver<bool>);

impl LoginRevoked {
    /// Whether the login has been revoked.
    pub fn is_revoked(&self) -> bool {
        *self.0.borrow()
    }

    /// Resolves once the login is revoked. The registry going away (the
    /// server shutting down) ends the wait too: nothing can announce a
    /// revocation any more.
    pub async fn wait(mut self) {
        let _ = self.0.wait_for(|revoked| *revoked).await;
    }
}

/// Run an upgraded connection until it ends or, when it was opened with a
/// user login's access token (`revoked` is `Some`), until that login is
/// revoked; dropping the connection's future closes its socket.
pub async fn until_login_revoked<F>(revoked: Option<LoginRevoked>, connection: F)
where
    F: Future<Output = ()>,
{
    match revoked {
        None => connection.await,
        Some(revoked) => {
            tokio::select! {
                () = connection => {}
                () = revoked.wait() => {
                    tracing::info!(
                        target: "ah_audit",
                        event = "user_login_connection_closed",
                        "closed a connection whose user login was revoked"
                    );
                }
            }
        }
    }
}

/// A response body that ends when the user login that authorized its request
/// is revoked, and otherwise forwards every frame unchanged: what ends an
/// SSE stream or the daemon channel opened with a revoked login's access
/// token.
struct RevocableBody {
    inner: Body,
    revoked: Pin<Box<dyn Future<Output = ()> + Send>>,
    ended: bool,
}

impl HttpBody for RevocableBody {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        // Every field is `Unpin`, so the body may be projected directly.
        let this = self.get_mut();
        if !this.ended && this.revoked.as_mut().poll(cx).is_ready() {
            this.ended = true;
            tracing::info!(
                target: "ah_audit",
                event = "user_login_connection_closed",
                "ended a response stream whose user login was revoked"
            );
        }
        if this.ended {
            return Poll::Ready(None);
        }
        Pin::new(&mut this.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.ended || self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        if self.ended {
            SizeHint::with_exact(0)
        } else {
            self.inner.size_hint()
        }
    }
}

/// The JSON body of the hub-login refusals: the stable `code` the spec names,
/// repeated as `error` for clients that read the OSS routes' `error` field.
pub fn refusal(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(serde_json::json!({ "code": code, "error": code, "message": message })),
    )
        .into_response()
}

/// The refusal of a device credential outside enrolment (HUL-AREQ1). The same
/// for every endpoint, so it reveals nothing about what the endpoint holds.
/// It names the remedy generically; the hub does not know the name the host
/// gave it, and never repeats the credential.
pub fn user_login_required() -> Response {
    refusal(
        StatusCode::FORBIDDEN,
        USER_LOGIN_REQUIRED,
        "this hub accepts device credentials only for enrolment; this call needs a user login. \
         Run `ah login --server <name>` on this host, where <name> is this hub's entry in the \
         host's server catalog",
    )
}

/// Whether the user login `login_id` still authorizes calls now. A login
/// this hub does not know is not active; neither is one granted through a
/// device key the hub no longer holds (`AH_API_KEYS_DIR`): removing a device
/// key ends the logins granted through it (HUL-AREQ4), and the first request
/// that finds such a login records its revocation ([`end_logins`]). An error
/// reading the store is reported as `Err`.
pub async fn login_state(
    db: &ah_local_db::Database,
    auth: &AuthConfig,
    revocations: &LoginRevocations,
    login_id: &str,
) -> Result<LoginState, String> {
    let now = chrono::Utc::now().timestamp();
    let org = ah_local_db::TenantContext::default();
    let mut tx = db.begin_tenant_tx(org.org_id().as_str()).await.map_err(|e| e.to_string())?;
    let login = ah_local_db::HubUserLogins::find(tx.as_mut(), org.org_id().as_str(), login_id)
        .await
        .map_err(|e| e.to_string())?;
    drop(tx);
    let Some(login) = login else {
        return Ok(LoginState::Revoked);
    };
    if login.revoked_at.is_some() {
        return Ok(LoginState::Revoked);
    }
    if !login.is_active(now) {
        return Ok(LoginState::Expired);
    }
    if device_key_removed(auth, &login) {
        end_logins(
            db,
            revocations,
            &[(login.user_id.as_str(), login.login_id.as_str())],
            LoginEnd::DeviceKeyRemoved,
        )
        .await?;
        return Ok(LoginState::Revoked);
    }
    Ok(LoginState::Active)
}

/// Whether `login` was granted through a device key the hub no longer holds.
pub fn device_key_removed(auth: &AuthConfig, login: &ah_local_db::UserLogin) -> bool {
    login.key_name.as_deref().is_some_and(|name| !auth.holds_device_key(name))
}

/// Why a user login ended, for the audit log and the `revoked_reason` of
/// the proxy tokens it issued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginEnd {
    /// Its holder ended it (`POST /api/v1/auth/revoke`, `ah logout`).
    Holder,
    /// Its user revoked it from their login list
    /// (`DELETE /api/v1/auth/sessions/{id}`, `ah login sessions revoke`).
    User,
    /// The executor its device enrolled was revoked.
    ExecutorRevoked,
    /// The device key it was granted through was removed from the hub.
    DeviceKeyRemoved,
}

impl LoginEnd {
    fn as_str(self) -> &'static str {
        match self {
            Self::Holder => "holder",
            Self::User => "user",
            Self::ExecutorRevoked => "executor_revoked",
            Self::DeviceKeyRemoved => "device_key_removed",
        }
    }
}

/// End the user logins `logins` (`(user id, login id)` pairs; a pair whose
/// login is not that user's, or is already revoked, is skipped) and what
/// each brings down with it (HUL-AREQ4, decision Q2): the login is marked
/// revoked, so its refresh and access tokens are refused; the remote LLM
/// proxy tokens it issued are revoked, in the same transaction; and its open
/// connections are told to close ([`LoginRevocations::revoked`]). Returns the
/// ids of the logins this call revoked.
pub async fn end_logins(
    db: &ah_local_db::Database,
    revocations: &LoginRevocations,
    logins: &[(&str, &str)],
    why: LoginEnd,
) -> Result<Vec<String>, String> {
    if logins.is_empty() {
        return Ok(Vec::new());
    }
    let now = chrono::Utc::now();
    let org = ah_local_db::TenantContext::default();
    let org_id = org.org_id().as_str();
    let mut tx = db.begin_tenant_tx(org_id).await.map_err(|e| e.to_string())?;
    let mut ended = Vec::new();
    let mut proxy_tokens = 0u64;
    for (user_id, login_id) in logins {
        let revoked = ah_local_db::HubUserLogins::revoke(
            tx.as_mut(),
            org_id,
            user_id,
            login_id,
            now.timestamp(),
        )
        .await
        .map_err(|e| e.to_string())?;
        if revoked {
            proxy_tokens += ah_local_db::HubUserLogins::revoke_proxy_tokens(
                tx.as_mut(),
                org_id,
                login_id,
                now.timestamp_millis(),
                &format!("user login revoked ({})", why.as_str()),
            )
            .await
            .map_err(|e| e.to_string())?;
            ended.push((*login_id).to_string());
        }
    }
    tx.commit().await.map_err(|e| e.to_string())?;
    for login_id in &ended {
        revocations.revoked(login_id);
        tracing::info!(
            target: "ah_audit",
            event = "user_login_revoked",
            login_id = %login_id,
            by = why.as_str(),
            "a user login was ended"
        );
    }
    if proxy_tokens > 0 {
        tracing::info!(
            target: "ah_audit",
            event = "llm_proxy_device_tokens_revoked",
            tokens = proxy_tokens,
            by = why.as_str(),
            "revoked the proxy tokens of ended user logins"
        );
    }
    Ok(ended)
}

/// End the unrevoked user logins granted through any of the device keys
/// `key_names` (the keys that enrolled a revoked executor). Returns the ids
/// of the logins this call revoked.
pub async fn end_logins_of_device_keys(
    db: &ah_local_db::Database,
    revocations: &LoginRevocations,
    key_names: &[String],
    why: LoginEnd,
) -> Result<Vec<String>, String> {
    let org = ah_local_db::TenantContext::default();
    let org_id = org.org_id().as_str();
    let mut logins = Vec::new();
    {
        let mut tx = db.begin_tenant_tx(org_id).await.map_err(|e| e.to_string())?;
        for key_name in key_names {
            logins.extend(
                ah_local_db::HubUserLogins::unrevoked_for_key(tx.as_mut(), org_id, key_name)
                    .await
                    .map_err(|e| e.to_string())?,
            );
        }
    }
    let pairs: Vec<(&str, &str)> = logins
        .iter()
        .map(|login| (login.user_id.as_str(), login.login_id.as_str()))
        .collect();
    end_logins(db, revocations, &pairs, why).await
}

/// End every active user login granted through a device key the hub no
/// longer holds. Run once as a hub starts: a key is removed from
/// `AH_API_KEYS_DIR` while the hub is stopped (there is no live reload), and
/// the proxy tokens such a login issued must end even if its host never calls
/// again. Returns the ids of the logins it revoked.
pub async fn end_logins_of_removed_device_keys(
    db: &ah_local_db::Database,
    auth: &AuthConfig,
    revocations: &LoginRevocations,
) -> Result<Vec<String>, String> {
    let org = ah_local_db::TenantContext::default();
    let org_id = org.org_id().as_str();
    let active = {
        let mut tx = db.begin_tenant_tx(org_id).await.map_err(|e| e.to_string())?;
        ah_local_db::HubUserLogins::list_active(tx.as_mut(), org_id, chrono::Utc::now().timestamp())
            .await
            .map_err(|e| e.to_string())?
    };
    let pairs: Vec<(&str, &str)> = active
        .iter()
        .filter(|login| device_key_removed(auth, login))
        .map(|login| (login.user_id.as_str(), login.login_id.as_str()))
        .collect();
    end_logins(db, revocations, &pairs, LoginEnd::DeviceKeyRemoved).await
}

/// See [`login_state`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginState {
    Active,
    Revoked,
    Expired,
}

/// The response refusing a user login in `state` (never `Active`).
pub fn ended_login(state: LoginState) -> Response {
    match state {
        LoginState::Expired => refusal(
            StatusCode::UNAUTHORIZED,
            LOGIN_EXPIRED,
            "this user login has expired; run `ah login --server <name>` again",
        ),
        _ => refusal(
            StatusCode::UNAUTHORIZED,
            LOGIN_REVOKED,
            "this user login was revoked; run `ah login --server <name>` again",
        ),
    }
}

/// The gate of HUL-AREQ1 over the whole router.
///
/// * A user login's access token is refused once the login is revoked or
///   expired (HUL-AREQ4), whatever the endpoint; while it is active, the
///   response body and any connection the request upgrades to end when the
///   login is revoked ([`LoginRevocations`]).
/// * A device credential passes on [`DEVICE_CREDENTIAL_ENDPOINTS`]; elsewhere
///   the hub's [`DeviceCredentialsPolicy`] decides.
/// * Everything else passes unchanged. Whether a credential is valid at all is
///   the tenant middleware's decision (this layer runs after it), so this
///   layer never admits anything that layer refused.
pub async fn device_credential_gate(
    State(gate): State<Arc<DeviceCredentialGate>>,
    mut req: Request,
    next: Next,
) -> Response {
    let authorization = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    // The decision runs boxed. This layer wraps every request, and in an
    // unoptimized build the poll frame of an `async fn` reserves stack for
    // every future it awaits inline; the login lookup's would sit on the
    // stack under every handler, which a 2 MiB test thread cannot spare
    // (issues/2026-11-17-…-overflow-their-test-thread-stack.org).
    let admission = Box::pin(gate.admit(
        req.method().clone(),
        req.uri().path().to_string(),
        authorization,
    ))
    .await;
    let (deprecated, revoked) = match admission {
        Admission::Refuse(response) => return response,
        Admission::Pass => (false, None),
        Admission::Deprecated => (true, None),
        Admission::UserLogin(revoked) => {
            req.extensions_mut().insert(revoked.clone());
            (false, Some(revoked))
        }
    };
    let mut response = next.run(req).await;
    if deprecated {
        response.headers_mut().insert(
            DEPRECATION_HEADER,
            HeaderValue::from_static(DEPRECATION_VALUE),
        );
    }
    match revoked {
        Some(revoked) => response.map(|inner| {
            Body::new(RevocableBody {
                inner,
                revoked: Box::pin(revoked.wait()),
                ended: false,
            })
        }),
        None => response,
    }
}

/// Prefix of a user login's refresh token, so the token grant tells it from
/// the signed refresh token of a device or owner session.
pub const USER_LOGIN_REFRESH_PREFIX: &str = "ahul_";

/// Domain-separation tag of the user-login refresh MAC key.
const USER_LOGIN_REFRESH_KEY_TAG: &str = "ah-hub-user-login-refresh-v1";

/// A user login's refresh token: `ahul_<login id>.<generation>.<mac>`, the MAC
/// being HMAC-SHA256 ([RFC 2104](https://www.rfc-editor.org/rfc/rfc2104)) over
/// `<login id>.<generation>` with a key derived from the hub's signing secret.
/// Only the store's generation counter decides which token is current, so
/// rotation, its grace and revocation need no stored token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserLoginRefreshToken {
    pub login_id: String,
    pub generation: i64,
}

impl UserLoginRefreshToken {
    fn mac(signing_secret: &str, login_id: &str, generation: i64) -> Hmac<Sha256> {
        let key = format!("{signing_secret}\0{USER_LOGIN_REFRESH_KEY_TAG}");
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())
            .expect("HMAC-SHA256 accepts a key of any length");
        mac.update(login_id.as_bytes());
        mac.update(b".");
        mac.update(generation.to_string().as_bytes());
        mac
    }

    /// The token string, signed with `signing_secret`.
    pub fn encode(&self, signing_secret: &str) -> String {
        use base64::Engine as _;
        let tag = Self::mac(signing_secret, &self.login_id, self.generation)
            .finalize()
            .into_bytes();
        format!(
            "{USER_LOGIN_REFRESH_PREFIX}{}.{}.{}",
            self.login_id,
            self.generation,
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(tag)
        )
    }

    /// Parse and verify a token (constant-time MAC comparison). `None` for
    /// anything that is not a token this hub signed.
    pub fn decode(token: &str, signing_secret: &str) -> Option<Self> {
        use base64::Engine as _;
        let rest = token.trim().strip_prefix(USER_LOGIN_REFRESH_PREFIX)?;
        let mut parts = rest.split('.');
        let (login_id, generation, tag) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || login_id.is_empty() {
            return None;
        }
        let generation: i64 = generation.parse().ok().filter(|g| *g >= 0)?;
        let tag = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(tag).ok()?;
        Self::mac(signing_secret, login_id, generation).verify_slice(&tag).ok()?;
        Some(Self {
            login_id: login_id.to_string(),
            generation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_parses_the_documented_spellings_only() {
        assert_eq!("legacy".parse(), Ok(DeviceCredentialsPolicy::Legacy));
        assert_eq!("warn".parse(), Ok(DeviceCredentialsPolicy::Warn));
        assert_eq!(
            " enrolment-only ".parse(),
            Ok(DeviceCredentialsPolicy::EnrolmentOnly)
        );
        assert!("strict".parse::<DeviceCredentialsPolicy>().is_err());
        assert_eq!(
            DeviceCredentialsPolicy::default(),
            DeviceCredentialsPolicy::Warn
        );
    }

    #[test]
    fn lifetimes_parse_with_units() {
        assert_eq!(parse_lifetime("90"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_lifetime("2m"), Ok(Duration::from_secs(120)));
        assert_eq!(parse_lifetime("3h"), Ok(Duration::from_secs(3 * 3600)));
        assert_eq!(parse_lifetime("30d"), Ok(Duration::from_secs(30 * 86_400)));
        assert!(parse_lifetime("0").is_err());
        assert!(parse_lifetime("d").is_err());
        assert!(parse_lifetime("1w").is_err());
        assert!(parse_lifetime("-5s").is_err());
    }

    #[test]
    fn the_allow_list_is_method_and_path_exact() {
        assert!(is_device_credential_endpoint(
            &Method::POST,
            "/api/v1/executors/self-enroll"
        ));
        assert!(is_device_credential_endpoint(
            &Method::HEAD,
            "/api/v1/healthz"
        ));
        assert!(!is_device_credential_endpoint(
            &Method::GET,
            "/api/v1/executors/self-enroll"
        ));
        assert!(!is_device_credential_endpoint(
            &Method::GET,
            "/api/v1/sessions"
        ));
        assert!(!is_device_credential_endpoint(
            &Method::POST,
            "/api/v1/auth/device/approve"
        ));
        assert!(!is_device_credential_endpoint(
            &Method::POST,
            "/api/v1/auth/token/x"
        ));
    }

    #[test]
    fn refresh_tokens_verify_only_with_their_secret_and_fields() {
        let token = UserLoginRefreshToken {
            login_id: "login-1".to_string(),
            generation: 3,
        };
        let encoded = token.encode("secret-a");
        assert!(encoded.starts_with(USER_LOGIN_REFRESH_PREFIX));
        assert_eq!(
            UserLoginRefreshToken::decode(&encoded, "secret-a"),
            Some(token)
        );
        assert_eq!(UserLoginRefreshToken::decode(&encoded, "secret-b"), None);
        let tampered = encoded.replacen(".3.", ".4.", 1);
        assert_eq!(UserLoginRefreshToken::decode(&tampered, "secret-a"), None);
        assert_eq!(UserLoginRefreshToken::decode("ahul_x.1", "secret-a"), None);
        assert_eq!(
            UserLoginRefreshToken::decode("not-a-token", "secret-a"),
            None
        );
    }

    #[test]
    fn warn_logs_once_per_device_per_interval() {
        let gate = DeviceCredentialGate::new(
            AuthConfig::default(),
            DeviceCredentialsPolicy::Warn,
            None,
            Arc::default(),
        );
        assert!(gate.should_log("laptop"));
        assert!(!gate.should_log("laptop"));
        assert!(gate.should_log("ci"));
    }
}
