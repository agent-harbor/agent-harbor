// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Logging a host in to an OSS hub as the user (`specs/Hub-User-Login.md`).
//!
//! A host's **device** credential (the key its `[servers.<name>]` entry names
//! in `device_key_file`) only enrolls it and asks for a login; every other
//! call runs as the user, with a login the user granted to this host
//! (HUL-AREQ1, HUL-AREQ2). This module is the client side of that grant:
//!
//! - [`sign_in`] — `ah login --server <name>`: exchange the device key for a
//!   device session (`POST /api/v1/auth/api-key/session`), ask the hub for a
//!   device-authorization code with it (`POST /api/v1/auth/device/code`,
//!   [RFC 8628](https://www.rfc-editor.org/rfc/rfc8628)), show the user code
//!   and the verification address, poll `device/token` at the hub's interval
//!   until the user approves it, and store the granted login in the session
//!   store as kind `user` (HUL-AREQ3, HUL-AREQ4). A host that already holds
//!   a login the hub accepts is left as it is.
//! - [`approve`] — `ah login approve <user-code>`: show which device asks,
//!   from where, then approve (or deny) it as the user.
//! - [`list_logins`] / [`revoke_login`] — `ah login sessions [revoke <id>]`.
//! - [`revoke_own_login`] — `ah logout`'s `POST /api/v1/auth/revoke`.
//! - [`status`] — `ah login status --server <name>`'s `user_login` object.
//!
//! The wire is `specs/REST-Service/API.md` § "Hub user login". No token,
//! key or refresh token is ever printed, logged or put in an error: the
//! output names the server, the user code, the login id and the device.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_rest_client::{AuthConfig, AuthMethod, CredentialRenewal, RestClient, RestClientError};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::login::device_flow::{self, DeviceFlowReporter};
use crate::login::renewal::StoredSessionRenewal;
use crate::login::session::{EndedLogin, SessionEntry, SessionKind, SessionStore, UserLogin};
use crate::login::{LoginTarget, api_key};

/// `GET`: the calling user's logins; also how a login is checked.
pub const SESSIONS_PATH: &str = "/api/v1/auth/sessions";
/// `POST`: end a login by its refresh token (RFC 7009).
pub const REVOKE_PATH: &str = "/api/v1/auth/revoke";

/// What [`sign_in`] did.
#[derive(Debug, Clone)]
pub struct UserSignIn {
    /// The host already held a login the hub accepts: nothing was asked.
    pub already_logged_in: bool,
    /// The user the login runs as.
    pub user_id: Option<String>,
    /// The login's id on the hub.
    pub login_id: String,
    /// Where the login is stored.
    pub session_path: PathBuf,
    /// The daemon's reconcile summary, when one was reachable.
    pub fleet_summary: Option<String>,
}

/// `ah login --server <name>` against an OSS hub (HUL-AREQ3): see the module
/// docs. `login_hint` is how the user names the server (the catalog name).
pub async fn sign_in<R: DeviceFlowReporter>(
    target: &LoginTarget,
    login_hint: &str,
    device_name: String,
    credentials_dir: &Path,
    reporter: &R,
) -> Result<UserSignIn> {
    let session_path = SessionStore::path_in(credentials_dir);
    // HUL-AREQ3: re-running `ah login` where the hub accepts this host's
    // login is a no-op, so an activation script can run it every time.
    if let Some(login) = accepted_login(&target.url, credentials_dir, login_hint).await? {
        return Ok(UserSignIn {
            already_logged_in: true,
            user_id: login.user_id,
            login_id: login.login_id,
            session_path,
            fleet_summary: None,
        });
    }

    let device_key = read_device_key(target, login_hint)?;
    let device_session =
        api_key::exchange_api_key_for_session(&target.url, &device_key, &device_name)
            .await
            .with_context(|| format!("exchange the device key of '{login_hint}'"))?;
    drop(device_key);
    let device_token = device_session.access_token.clone();
    // The device session is what this host enrolls with (HUL-AREQ1 § 4.1):
    // stored where the fleet reconciler and the declared enrollment find it,
    // beside (never instead of) the user login.
    api_key::store_session(
        &target.url,
        device_session,
        device_name.clone(),
        credentials_dir,
    )?;

    let tokens = device_flow::run_device_flow_as(
        &target.url,
        AuthConfig {
            method: AuthMethod::bearer(device_token),
            ..AuthConfig::default()
        },
        Some(device_name.clone()),
        reporter,
        tokio::time::sleep,
    )
    .await
    .with_context(|| format!("log in to '{login_hint}'"))?;
    let login_id = tokens
        .login_id
        .clone()
        .ok_or_else(|| anyhow!("the hub '{login_hint}' granted a login without naming it"))?;
    let now = chrono::Utc::now().timestamp();
    let login = UserLogin {
        session: SessionEntry {
            server: target.url.clone(),
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            access_token_expires_at: tokens.expires_in.map(|ttl| now + ttl),
            device_name: Some(device_name),
            kind: Some(SessionKind::User),
        },
        login_id: login_id.clone(),
        user_id: tokens.user_id.clone(),
        granted_at: now,
        ended: None,
    };
    // Re-read under the store lock: the grant can take minutes.
    SessionStore::update(&session_path, |store| store.upsert_user_login(login))?;

    // HUL-AREQ3 step 3: the daemon switches its upstream connection to the
    // login (it also notices the store change on its own). Best effort.
    let fleet_summary =
        crate::fleet::poke_daemon_reconcile_best_effort(crate::fleet::DaemonSpawn::IfAbsent).await;
    crate::login::write_unlock_marker(credentials_dir)?;
    Ok(UserSignIn {
        already_logged_in: false,
        user_id: tokens.user_id,
        login_id,
        session_path,
        fleet_summary,
    })
}

/// The host's active user login for `url`, when the hub still accepts it.
///
/// Asks the hub (`GET /api/v1/auth/sessions`), renewing the access token when
/// it is expired or refused; a login the hub ended is marked so by the
/// renewal and answers `None`. A hub that cannot be asked is an error: whether
/// the login works is then unknown.
async fn accepted_login(
    url: &str,
    credentials_dir: &Path,
    login_hint: &str,
) -> Result<Option<UserLogin>> {
    let path = SessionStore::path_in(credentials_dir);
    let Some(login) = SessionStore::load(&path)?.user_login_for_url(url).cloned() else {
        return Ok(None);
    };
    if !login.is_active() {
        return Ok(None);
    }
    match check_login(&login, credentials_dir, login_hint).await {
        Ok(()) => Ok(SessionStore::load(&path)?.user_login_for_url(url).cloned()),
        Err(RestClientError::Auth(message)) if ah_rest_client::is_user_login_ended(&message) => {
            Ok(None)
        }
        Err(error) => Err(anyhow!(
            "could not check the user login for '{login_hint}': {}",
            ah_rest_api_contract::redaction::redact_secrets(&error.to_string())
        )),
    }
}

/// One `GET /api/v1/auth/sessions` with `login`, renewing it as needed.
async fn check_login(
    login: &UserLogin,
    credentials_dir: &Path,
    login_hint: &str,
) -> Result<(), RestClientError> {
    let client = user_login_client(login, credentials_dir, login_hint)?;
    client.get_json::<serde_json::Value>(SESSIONS_PATH).await.map(|_| ())
}

/// A client for `login`'s hub that presents the login and renews it.
fn user_login_client(
    login: &UserLogin,
    credentials_dir: &Path,
    login_hint: &str,
) -> Result<RestClient, RestClientError> {
    let expired = login.session.is_effectively_expired(chrono::Utc::now().timestamp());
    let renewal: Arc<dyn CredentialRenewal> = Arc::new(StoredSessionRenewal::for_user_login(
        login.session.server.clone(),
        credentials_dir.to_path_buf(),
        login_hint.to_string(),
    ));
    Ok(RestClient::from_url(
        &login.session.server,
        AuthConfig {
            method: AuthMethod::bearer(login.session.access_token.clone()),
            ..AuthConfig::default()
        },
    )?
    .with_credential_renewal_due(renewal, expired))
}

/// The device key of `target`: the key an `api_key` entry (or
/// `--api-key-file`) already resolved, else the login entry's
/// `device_key_file`. Errors name the entry and the file, never the key.
fn read_device_key(target: &LoginTarget, login_hint: &str) -> Result<String> {
    if let Some(key) = &target.api_key {
        return Ok(key.clone());
    }
    let Some(file) = &target.device_key_file else {
        bail!(
            "server '{login_hint}' names no device key: add `device_key_file = \"<path>\"` to its \
             [servers.{login_hint}] entry (Hub-User-Login.md HUL-AREQ5)"
        );
    };
    let path = expand_home(file);
    let text = std::fs::read_to_string(&path).map_err(|error| {
        anyhow!(
            "server '{login_hint}': cannot read device_key_file '{}': {}",
            path.display(),
            error.kind()
        )
    })?;
    let key = text.trim();
    if key.is_empty() {
        bail!(
            "server '{login_hint}': device_key_file '{}' is empty",
            path.display()
        );
    }
    Ok(key.to_string())
}

/// `path` with a leading `~/` expanded against `HOME`, as the catalog's
/// other key files are.
fn expand_home(path: &Path) -> PathBuf {
    match path.strip_prefix("~") {
        Ok(rest) => match std::env::var_os("HOME").filter(|home| !home.is_empty()) {
            Some(home) => PathBuf::from(home).join(rest),
            None => path.to_path_buf(),
        },
        Err(_) => path.to_path_buf(),
    }
}

/// A pending login request as the approver is shown it
/// (`GET /api/v1/auth/device/grants/{user_code}`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceGrant {
    pub user_code: String,
    /// `pending`, `approved`, `denied` or `redeemed`.
    pub state: String,
    pub device_name: String,
    /// The device credential's key name: the host's enrolment identity.
    #[serde(default)]
    pub key_name: Option<String>,
    pub remote_addr: String,
    pub requested_at: String,
    pub expires_at: String,
    #[serde(default)]
    pub expired: bool,
}

impl DeviceGrant {
    /// The lines `ah login approve` shows before it decides. Every field is
    /// the hub's text, so each line is made inert before a terminal shows it
    /// ([`crate::session_report::inert_text`]): a device name is what the host
    /// that asked chose to call itself.
    pub fn describe(&self) -> Vec<String> {
        [
            format!("Login request {}:", self.user_code),
            format!("  device:     {}", self.device_name),
            format!(
                "  enrolled as: {}",
                self.key_name.as_deref().unwrap_or("(no device key name)")
            ),
            format!("  from:       {}", self.remote_addr),
            format!("  requested:  {}", self.requested_at),
            format!("  expires:    {}", self.expires_at),
        ]
        .iter()
        .map(|line| crate::session_report::inert_text(line))
        .collect()
    }
}

/// The login request `user_code` on the hub `client` reaches.
pub async fn grant(client: &RestClient, user_code: &str) -> Result<DeviceGrant> {
    let code = user_code.trim();
    if code.is_empty() || !code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("'{user_code}' is not a user code (eight letters, such as BCDF-GHJK)");
    }
    client
        .get_json::<DeviceGrant>(&format!("/api/v1/auth/device/grants/{code}"))
        .await
        .map_err(|error| request_error(error, "look up the login request"))
}

/// Approve (or, with `deny`, deny) `grant` as the user `client` presents.
/// Refuses a request that is no longer pending, before asking the hub.
pub async fn approve(client: &RestClient, grant: &DeviceGrant, deny: bool) -> Result<DeviceGrant> {
    if grant.state != "pending" || grant.expired {
        bail!(
            "login request {} is {}; ask the host to run `ah login` again for a new code",
            crate::session_report::inert_text(&grant.user_code),
            if grant.expired && grant.state == "pending" {
                "expired".to_string()
            } else {
                crate::session_report::inert_text(&grant.state)
            }
        );
    }
    let path = if deny {
        "/api/v1/auth/device/deny"
    } else {
        "/api/v1/auth/device/approve"
    };
    client
        .post_json::<DeviceGrant, _>(path, &serde_json::json!({ "user_code": grant.user_code }))
        .await
        .map_err(|error| {
            request_error(
                error,
                if deny {
                    "deny the login request"
                } else {
                    "approve the login request"
                },
            )
        })
}

/// One of the user's logins (`GET /api/v1/auth/sessions`). Never a token.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginRecord {
    pub id: String,
    pub device_name: String,
    #[serde(default)]
    pub key_name: Option<String>,
    pub remote_addr: String,
    pub created_at: String,
    #[serde(default)]
    pub last_refreshed_at: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub revoked_at: Option<String>,
    pub active: bool,
    #[serde(default)]
    pub current: bool,
}

#[derive(Deserialize)]
struct LoginList {
    sessions: Vec<LoginRecord>,
}

/// The user's logins on the hub `client` reaches, oldest first.
pub async fn list_logins(client: &RestClient) -> Result<Vec<LoginRecord>> {
    client
        .get_json::<LoginList>(SESSIONS_PATH)
        .await
        .map(|list| list.sessions)
        .map_err(|error| request_error(error, "list the user logins"))
}

/// Revoke login `id` on the hub `client` reaches. When it is this host's own
/// login for `url`, it is marked ended in the store too, so nothing presents
/// it again.
pub async fn revoke_login(
    client: &RestClient,
    id: &str,
    url: &str,
    credentials_dir: Option<&Path>,
) -> Result<()> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        bail!("'{id}' is not a login id (see `ah login sessions`)");
    }
    client
        .delete_json::<serde_json::Value>(&format!("{SESSIONS_PATH}/{id}"))
        .await
        .map_err(|error| request_error(error, "revoke the login"))?;
    if let Some(dir) = credentials_dir {
        let path = SessionStore::path_in(dir);
        SessionStore::update(&path, |store| {
            if let Some(mut login) = store.user_login_for_url(url).cloned() {
                if login.login_id == id && login.ended.is_none() {
                    login.ended = Some(EndedLogin {
                        at: chrono::Utc::now().timestamp(),
                        reason: "login_revoked".to_string(),
                    });
                    store.upsert_user_login(login);
                }
            }
        })?;
    }
    Ok(())
}

/// `ah logout`'s half on the hub (HUL-AREQ4): revoke the login stored for
/// `url` with its refresh token (`POST /api/v1/auth/revoke`). `Ok(None)` when
/// none is stored; `Ok(Some(revoked))` with the hub's answer (`false`: it was
/// already revoked). The local login is left for the caller to delete.
pub async fn revoke_own_login(url: &str, credentials_dir: &Path) -> Result<Option<bool>> {
    let Some(login) = SessionStore::load(&SessionStore::path_in(credentials_dir))?
        .user_login_for_url(url)
        .cloned()
    else {
        return Ok(None);
    };
    let endpoint = url::Url::parse(url)
        .and_then(|base| base.join(REVOKE_PATH))
        .with_context(|| format!("{url} is not a URL"))?;
    let response = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        // The body carries the refresh token: never follow a redirect.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("build the revoke client")?
        .post(endpoint)
        .json(&serde_json::json!({ "refresh_token": login.session.refresh_token }))
        .send()
        .await
        .map_err(|error| anyhow!("POST {REVOKE_PATH}: {}", error.without_url()))?;
    let status = response.status();
    let body = response.bytes().await.unwrap_or_default();
    if !status.is_success() {
        bail!(
            "the hub refused to revoke the login: HTTP {status}, {}",
            crate::login::oauth_error_summary(&body)
        );
    }
    Ok(Some(
        serde_json::from_slice::<serde_json::Value>(&body)
            .ok()
            .and_then(|value| value.get("revoked").and_then(serde_json::Value::as_bool))
            .unwrap_or(false),
    ))
}

/// The exit status of a command that failed because the user login it ran
/// with ended (`specs/Hub-User-Login.md` HUL-AREQ4).
pub const LOGIN_ENDED_EXIT_STATUS: i32 = 3;

/// The ended-login sentence in `error`'s chain
/// ([`ah_rest_client::user_login_ended_message`]), when the command failed
/// because the user login ended: what `ah` prints before exiting with
/// [`LOGIN_ENDED_EXIT_STATUS`]. Any context in front of it is dropped.
pub fn ended_login_message(error: &anyhow::Error) -> Option<String> {
    error.chain().find_map(|cause| {
        let text = cause.to_string();
        let at = text.find(ah_rest_client::USER_LOGIN_ENDED_PREFIX)?;
        ah_rest_client::is_user_login_ended(&text[at..]).then(|| text[at..].to_string())
    })
}

/// A request error as a sentence: an ended login keeps its own sentence
/// (the CLI exits 3 on it), anything else is scrubbed of credentials.
/// The error of a hub call, as the CLI reports it: secrets redacted, and the
/// hub's text made inert for the terminal that shows it.
fn request_error(error: RestClientError, doing: &str) -> anyhow::Error {
    match error {
        RestClientError::Auth(message) if ah_rest_client::is_user_login_ended(&message) => {
            anyhow!(crate::session_report::inert_text(&message))
        }
        other => anyhow!(
            "could not {doing}: {}",
            crate::session_report::inert_text(&ah_rest_api_contract::redaction::redact_secrets(
                &other.to_string()
            ))
        ),
    }
}

/// `ah login status --server <name>`'s `user_login` object
/// (`specs/CLI/login.md` § `ah login status`):
///
/// ```json
/// {"state": "none"}
/// {"state": "active", "verified": true, "login_id": "…", "user_id": "…",
///  "device_name": "…", "granted_at": "<RFC 3339>",
///  "access_token_expires_at": "<RFC 3339>"}
/// {"state": "ended", "reason": "login_revoked", "ended_at": "<RFC 3339>",
///  "login_id": "…", …}
/// ```
///
/// An active login is checked with the hub first (`verified: true`); a hub
/// that cannot be reached leaves it `active` with `verified: false` and the
/// reason in `error`. A login the hub ended reads `ended` from then on.
pub async fn status(url: &str, credentials_dir: &Path, login_hint: &str) -> serde_json::Value {
    let path = SessionStore::path_in(credentials_dir);
    let stored = |path: &Path| {
        SessionStore::load(path)
            .ok()
            .and_then(|store| store.user_login_for_url(url).cloned())
    };
    let Some(login) = stored(&path) else {
        return serde_json::json!({ "state": "none" });
    };
    let mut check_error = None;
    if login.is_active() {
        if let Err(error) = check_login(&login, credentials_dir, login_hint).await {
            if !matches!(&error, RestClientError::Auth(m) if ah_rest_client::is_user_login_ended(m))
            {
                check_error = Some(ah_rest_api_contract::redaction::redact_secrets(
                    &error.to_string(),
                ));
            }
        }
    }
    let login = stored(&path).unwrap_or(login);
    login_json(&login, check_error)
}

/// [`status`]'s object for a stored login.
fn login_json(login: &UserLogin, check_error: Option<String>) -> serde_json::Value {
    let time = |unix: i64| {
        chrono::DateTime::<chrono::Utc>::from_timestamp(unix, 0).map(|at| at.to_rfc3339())
    };
    let mut value = serde_json::json!({
        "state": if login.is_active() { "active" } else { "ended" },
        "login_id": login.login_id,
        "user_id": login.user_id,
        "device_name": login.session.device_name,
        "granted_at": time(login.granted_at),
        "access_token_expires_at": login.session.access_token_expires_at.and_then(time),
    });
    match &login.ended {
        Some(ended) => {
            value["reason"] = serde_json::json!(ended.reason);
            value["ended_at"] = serde_json::json!(time(ended.at));
        }
        None => {
            value["verified"] = serde_json::json!(check_error.is_none());
            if let Some(error) = check_error {
                value["error"] = serde_json::json!(error);
            }
        }
    }
    value
}

/// The human line for [`status`]'s object.
pub fn describe_status(login_hint: &str, url: &str, user_login: &serde_json::Value) -> String {
    let field = |key: &str| user_login.get(key).and_then(serde_json::Value::as_str);
    match field("state") {
        Some("active") => {
            let mut line = format!(
                "{login_hint} ({url}): user login active as {} (login {})",
                field("user_id").unwrap_or("the hub's user"),
                field("login_id").unwrap_or("?")
            );
            if user_login.get("verified") == Some(&serde_json::Value::Bool(false)) {
                line.push_str(&format!(
                    "; not confirmed with the hub: {}",
                    field("error").unwrap_or("unreachable")
                ));
            }
            line
        }
        Some("ended") => format!(
            "{login_hint} ({url}): {} ({})",
            ah_rest_client::user_login_ended_message(login_hint),
            field("reason").unwrap_or("ended")
        ),
        _ => format!("{login_hint} ({url}): no user login; run `ah login --server {login_hint}`"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn login(ended: Option<EndedLogin>) -> UserLogin {
        UserLogin {
            session: SessionEntry {
                server: "http://hub:1".to_string(),
                access_token: "at-secret".to_string(),
                refresh_token: "ahul_secret".to_string(),
                access_token_expires_at: Some(10),
                device_name: Some("host".to_string()),
                kind: Some(SessionKind::User),
            },
            login_id: "login-1".to_string(),
            user_id: Some("single-user".to_string()),
            granted_at: 5,
            ended,
        }
    }

    /// The `ah login status` object's states, never carrying a token.
    #[test]
    fn the_status_object_names_the_state_and_no_token() {
        let active = login_json(&login(None), None);
        assert_eq!(active["state"], "active");
        assert_eq!(active["verified"], true);
        assert_eq!(active["login_id"], "login-1");
        let unverified = login_json(&login(None), Some("unreachable".to_string()));
        assert_eq!(unverified["verified"], false);
        let ended = login_json(
            &login(Some(EndedLogin {
                at: 7,
                reason: "login_revoked".to_string(),
            })),
            None,
        );
        assert_eq!(ended["state"], "ended");
        assert_eq!(ended["reason"], "login_revoked");
        for value in [active, unverified, ended] {
            let text = value.to_string();
            assert!(!text.contains("secret"), "{text}");
        }
        assert!(
            describe_status("hub", "http://hub:1", &serde_json::json!({"state": "none"}))
                .contains("ah login --server hub")
        );
    }

    #[test]
    fn an_ended_login_is_found_in_an_error_chain() {
        let error = anyhow!(RestClientError::Auth(
            ah_rest_client::user_login_ended_message("hub")
        ))
        .context("list sessions");
        assert_eq!(
            ended_login_message(&error).as_deref(),
            Some("user login for hub ended: run ah login --server hub")
        );
        assert!(ended_login_message(&anyhow!("HTTP 500")).is_none());
    }

    #[test]
    fn a_device_key_is_read_from_the_entry_file_and_never_quoted() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("device.key");
        let mut target = LoginTarget {
            url: "http://hub:1".to_string(),
            api_key: None,
            catalog_name: Some("hub".to_string()),
            fallback_urls: Vec::new(),
            user_login_mode: true,
            device_key_file: Some(file.clone()),
        };
        let missing = format!("{:#}", read_device_key(&target, "hub").unwrap_err());
        assert!(missing.contains("device_key_file"), "{missing}");
        std::fs::write(&file, "  \n").unwrap();
        assert!(format!("{:#}", read_device_key(&target, "hub").unwrap_err()).contains("empty"));
        std::fs::write(&file, "device-key-material\n").unwrap();
        assert_eq!(
            read_device_key(&target, "hub").unwrap(),
            "device-key-material"
        );
        target.device_key_file = None;
        let none = format!("{:#}", read_device_key(&target, "hub").unwrap_err());
        assert!(none.contains("device_key_file"), "{none}");
    }
}
