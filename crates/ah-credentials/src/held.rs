// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Held rotating logins: the proxy host's side of single-holder ownership
//! (`specs/Remote-LLM-Proxy-Held-Logins.md`, decisions Q17-Q27).
//!
//! A Codex ChatGPT login, a `grok login` OIDC login, an Amp OAuth (WorkOS)
//! login or Claude Code's claude.ai login (decision Q40) rotates its refresh
//! token on every refresh, and the provider revokes the token family (or
//! at least the retired token) when a retired token is presented again (reuse detection,
//! [RFC 9700 §4.14.2](https://www.rfc-editor.org/rfc/rfc9700#section-4.14.2)).
//! Such a login can be shared across a fleet only when exactly one holder
//! refreshes it. On the device that holds it (its registry entry carries a
//! [`HolderRecord`] naming this device) this module refreshes the login:
//!
//! - [`HeldLoginShape`] recognises the login shapes holding is defined
//!   for, says when one is due for a refresh (the agents' own refresh
//!   windows) and merges a token answer into the stored login exactly as the
//!   agent itself stores it.
//! - [`RefreshEndpoints`] is the HTTP side: Codex's JSON refresh grant to
//!   `https://auth.openai.com/oauth/token`, Grok's form-encoded grant to
//!   the `token_endpoint` of the issuer's OpenID discovery document,
//!   Amp's form-encoded grant to WorkOS's
//!   `{apiURL}/user_management/authenticate`, and Claude Code's JSON grant
//!   (client id and scopes) to `https://platform.claude.com/v1/oauth/token`. Each
//!   provider host can be redirected (`--route HOST=URL` of `serve-remote`)
//!   to a simulated provider; nothing here is hard-wired to the internet.
//! - [`refresh_held_login`] is one refresh under the cross-process
//!   credential-file lock, through the write-ahead [`RefreshJournal`]
//!   (`sent`, `received`, commit) with the recovery rule of each journal
//!   state.
//! - [`HeldLogins`] is the in-process side: a cache of each held login's
//!   current token pair and a single-flight per account, so concurrent
//!   requests that need a refresh wait for the one in flight.
//!
//! No function here logs, formats or returns a token in an error. Token
//! answers are redacted in `Debug`; the journal holds the provider's answer
//! with the same protection as the key file next to it (mode `0600`, and a
//! held account is never encrypted).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::config::CredentialsConfig;
use crate::storage::{
    atomic_write_private_file, credential_file_path, load_registry, lock_account_credentials,
    read_account_credentials, save_registry, write_account_credentials_while_locked,
};
use crate::types::{Account, AccountStatus, AgentSoftware};

/// Error code: the held login's refresh was rejected; the operator must log
/// in again on the proxy host.
pub const NEEDS_LOGIN: &str = "remote_proxy_held_credential_needs_login";
/// Error code: the provider reported refresh-token reuse, so another copy of
/// the login exists somewhere.
pub const REUSE_DETECTED: &str = "remote_proxy_held_credential_reuse_detected";
/// Error code: the refresh could not complete now (provider unreachable,
/// `5xx`, an unparseable answer, an interrupted refresh being retried, or the
/// credential-file lock held too long by another process). Retried later.
pub const REFRESH_UNAVAILABLE: &str = "remote_proxy_held_credential_refresh_unavailable";
/// Error code: the provider refused the request because this host is not a
/// trusted device of the account (Claude's `untrusted_device` or
/// `no_device_proof`). A new login does not repair it, so no re-login runs.
pub const TRUSTED_DEVICE_REQUIRED: &str = "remote_proxy_held_credential_trusted_device_required";
/// The reason of a [`NEEDS_LOGIN`] whose refresh was interrupted (a crash or
/// an ambiguous transport failure after the grant was sent) and whose retry
/// was rejected (decision Q24).
pub const INTERRUPTED_REFRESH: &str = "interrupted_refresh";

/// Codex's token endpoint (`codex-rs/login/src/auth/manager.rs`,
/// `REFRESH_TOKEN_URL`).
pub const CODEX_TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
/// The OAuth client id Codex refreshes ChatGPT logins with
/// (`codex-rs/login/src/auth/manager.rs`, `CLIENT_ID`).
pub const CODEX_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
/// The issuer of `grok login` OIDC logins.
pub const GROK_ISSUER: &str = "https://auth.x.ai";
/// The token endpoint hosts of the logins the proxy refreshes: the held
/// login shapes (Amp's WorkOS host among them), and Google's for agy logins
/// ([`crate::google_login`]). `serve-remote --route` may point them at a
/// simulated provider; one [`RefreshEndpoints`] carries those overrides for
/// both.
pub const HELD_LOGIN_AUTH_HOSTS: [&str; 5] = ah_domain_types::REMOTE_PROXY_AUTH_HOSTS;

/// Codex refreshes when the access token's JWT `exp` is at most this far
/// away (`CHATGPT_ACCESS_TOKEN_REFRESH_WINDOW_MINUTES`).
pub const CODEX_REFRESH_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Codex refreshes a login whose access token has no parseable `exp` when
/// `last_refresh` is older than this (`TOKEN_REFRESH_INTERVAL`).
pub const CODEX_REFRESH_INTERVAL: Duration = Duration::from_secs(8 * 24 * 60 * 60);
/// Grok refreshes at `expires_at` minus this
/// (`GROK_AUTH_EARLY_INVALIDATION_SECS`, default 300).
pub const GROK_EARLY_INVALIDATION: Duration = Duration::from_secs(300);
/// Amp's OAuth login is refreshed when its access token's JWT `exp` is at
/// most this far away (as Codex's; WorkOS access tokens live minutes).
pub const AMP_REFRESH_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Claude Code refreshes its claude.ai login when `expiresAt` is at most
/// this far away (`CT(expiresAt)`: `now + 300000 >= expiresAt` in Claude
/// Code 2.1.300; [`crate::claude::CLAUDE_OAUTH_REFRESH_BUFFER_SECS`]).
pub const CLAUDE_REFRESH_WINDOW: Duration =
    Duration::from_secs(crate::claude::CLAUDE_OAUTH_REFRESH_BUFFER_SECS as u64);
/// A transient refresh failure is retried at most this often per account.
pub const TRANSIENT_RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// The bound of one provider exchange (discovery plus token grant). It stays
/// below the credential-file lock wait
/// ([`crate::storage::CREDENTIAL_LOCK_WAIT`]) so a process waiting for the
/// lock is not timed out by a refresh that eventually succeeds.
pub const PROVIDER_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(8);

/// The file holding this host's vault device identity, relative to the
/// credentials storage directory (`ah_vault::paths`, `vault/this-device.json`).
const THIS_DEVICE_FILE: &str = "vault/this-device.json";

/// SHA-256 of `value`, lowercase hex.
pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// This host's vault device id (the `id` of `vault/this-device.json` under
/// the credentials storage directory), or `None` when this host is not an
/// enrolled vault device. Only the id is read; the wrapped keys are not
/// touched.
pub fn this_host_device_id(config: &CredentialsConfig) -> Option<String> {
    let path = config.storage_dir().ok()?.join(THIS_DEVICE_FILE);
    let bytes = std::fs::read(path).ok()?;
    let document: Value = serde_json::from_slice(&bytes).ok()?;
    document
        .get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

/// The custody state of `account` for operator listings (`ah credentials
/// list` / `status`), or `None` for an account without a holder record:
/// `held`, `held: needs login (<reason>)`, `held: needs login (reuse
/// detected)`, `held: refresh unavailable (<reason>)`, or `retired (held by
/// device <id>)`.
pub fn custody_label(account: &Account) -> Option<String> {
    let holder = account.holder.as_ref()?;
    if account.status == AccountStatus::Retired {
        return Some(format!("retired (held by device {})", holder.device));
    }
    let reason = |fallback: &str| {
        if holder.last_refresh_error_reason.is_empty() {
            fallback.to_string()
        } else {
            holder.last_refresh_error_reason.replace('_', " ")
        }
    };
    Some(match holder.last_refresh_error.as_str() {
        "" => "held".to_string(),
        REUSE_DETECTED => "held: needs login (reuse detected)".to_string(),
        NEEDS_LOGIN => format!("held: needs login ({})", reason("rejected")),
        REFRESH_UNAVAILABLE => format!("held: refresh unavailable ({})", reason("transient")),
        TRUSTED_DEVICE_REQUIRED => {
            format!(
                "held: trusted device required ({})",
                reason("untrusted device")
            )
        }
        other => format!("held: {other}"),
    })
}

/// When the access token of a held login expires, if the login records it
/// (Codex: the access token's JWT `exp`; Grok: `expires_at`).
pub fn access_expires_at(agent: AgentSoftware, payload: &Value) -> Option<DateTime<Utc>> {
    match HeldLoginShape::of(agent, payload)? {
        HeldLoginShape::CodexChatgpt => {
            string_at(payload, &["tokens", "access_token"]).and_then(jwt_exp)
        }
        HeldLoginShape::GrokOidc { entry, .. } => payload
            .get(&entry)
            .and_then(|entry| string_at(entry, &["expires_at"]))
            .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
            .map(|at| at.with_timezone(&Utc)),
        HeldLoginShape::AmpWorkos { .. } => string_at(payload, &["access_token"]).and_then(jwt_exp),
        HeldLoginShape::ClaudeAiOauth { .. } => crate::claude::access_expires_at_of(payload),
    }
}

/// Whether `account` is held by the device `this_device` (its holder record
/// names it).
pub fn is_held_by(account: &Account, this_device: Option<&str>) -> bool {
    match (&account.holder, this_device) {
        (Some(holder), Some(device)) => holder.device == device,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Login families (decision Q39)
// ---------------------------------------------------------------------------

/// The agents whose registry accounts may serve a session of `agent`, in
/// precedence order: the agent itself, and for OpenCode also Codex and grok,
/// whose held ChatGPT and `grok login` OIDC logins are provider-level login
/// families (decision Q39, `specs/Remote-LLM-Proxy-Held-Logins.md`). OpenCode
/// signs in to ChatGPT with the Codex CLI's OAuth client and to SuperGrok
/// with the grok CLI's, so one held login of either serves both agents.
/// Goose's `chatgpt_codex` and `xai_oauth` providers sign in with the same
/// clients, so the families serve Goose too (decision Q57,
/// `specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`).
pub fn account_agents_serving(agent: AgentSoftware) -> Vec<AgentSoftware> {
    if serves_held_families(agent) {
        vec![agent, AgentSoftware::Codex, AgentSoftware::Grok]
    } else {
        vec![agent]
    }
}

/// Whether sessions of `agent` are served by the held Codex ChatGPT and grok
/// OIDC logins as well as by its own accounts: OpenCode (decision Q39) and
/// Goose (decision Q57).
pub fn serves_held_families(agent: AgentSoftware) -> bool {
    matches!(agent, AgentSoftware::Opencode | AgentSoftware::Goose)
}

/// Whether `account` may serve a session of `agent`: an account of the
/// agent itself, or, for OpenCode or Goose, a Codex or grok account with a
/// holder record (a held login of a family, decisions Q39 and Q57). Whether
/// the login can be presented now (held by this host, of a holdable shape)
/// is decided when it is resolved, as for the family's own agent.
pub fn account_serves_agent(account: &Account, agent: AgentSoftware) -> bool {
    account.agent == agent
        || (serves_held_families(agent)
            && matches!(account.agent, AgentSoftware::Codex | AgentSoftware::Grok)
            && account.holder.is_some())
}

/// The accounts among `accounts` that may serve a session of `agent`
/// ([`account_serves_agent`]), in [`account_agents_serving`] order, each
/// name once. A capture session names its account by name only, so where a
/// family account has the name of an account earlier in that order (an
/// OpenCode account and a Codex account both called `work`), the earlier one
/// is the one the name means for `agent`, and the later one does not serve
/// it.
pub fn accounts_serving(accounts: &[Account], agent: AgentSoftware) -> Vec<Account> {
    let mut serving: Vec<Account> = Vec::new();
    for account_agent in account_agents_serving(agent) {
        for account in accounts.iter().filter(|account| account.agent == account_agent) {
            if account_serves_agent(account, agent)
                && !serving.iter().any(|taken| taken.name == account.name)
            {
                serving.push(account.clone());
            }
        }
    }
    serving
}

/// An existing account among `accounts` that a new account `name` of
/// `agent` (`held`: it will carry a holder record) would shadow or be
/// shadowed by. A capture session names its account by name only, and
/// [`accounts_serving`] keeps the first account of a name, so two accounts
/// of one name that serve a session of the same agent (an OpenCode account
/// `work-chatgpt` and a held Codex login `work-chatgpt` both serve OpenCode
/// sessions) make one of them unreachable for that agent. An account of the
/// same name and agent is not reported here (the registry refuses it
/// anyway).
pub fn family_name_conflict<'a>(
    accounts: &'a [Account],
    name: &str,
    agent: AgentSoftware,
    held: bool,
) -> Option<&'a Account> {
    let mut sessions = vec![agent];
    if held && matches!(agent, AgentSoftware::Codex | AgentSoftware::Grok) {
        sessions.push(AgentSoftware::Opencode);
        sessions.push(AgentSoftware::Goose);
    }
    accounts.iter().find(|existing| {
        existing.name == name
            && existing.agent != agent
            && sessions.iter().any(|session| account_serves_agent(existing, *session))
    })
}

/// Whether `payload`, a stored `agent` login whose account recorded
/// `declared` as its kind, is a **single-holder login**: one that must never
/// have more than one holder, because the provider rotates its refresh token
/// on every refresh and revokes the family when a retired token is presented
/// again (`specs/Remote-LLM-Proxy-Held-Login-Custody.md` § Sync of held
/// logins, decisions Q50 and Q59). Such a login is never sealed for every
/// device of a vault; it moves only as a handover to the single custodian.
///
/// It is one of:
///
/// - a login shape holding is defined for ([`HeldLoginShape::of`]: Codex
///   ChatGPT, `grok login` OIDC, Amp OAuth, Claude Code's claude.ai login);
/// - an OpenCode payload with an OAuth entry whose refresh token may rotate
///   ([`crate::opencode_login::has_rotating_oauth_entry`]): the ChatGPT and
///   SuperGrok families stored under OpenCode (decision Q39, its `openai` /
///   `xai` entries) and any other OAuth entry except the static Copilot
///   token, all of which keep the refresh token under `refresh`; Goose's
///   `tokens.json` (decision Q57) keeps it under `refresh_token` and is
///   caught by the rule below;
/// - any other login recorded `rotating-token` or `browser-session`, or
///   carrying a refresh token of a provider whose refresh tokens rotate
///   ([`crate::kind::CredentialKind::refresh_token_rotates`]);
/// - a Muse Code Meta-account login ([`crate::muse_login`]), with or without
///   a refresh token, while the provider table lists Meta as rotating
///   (`specs/Credential-Automation.md` CRED-AREQ14). Such a login is never
///   handed over to the LLM proxy host either: the proxy does not serve Muse,
///   so it has no [`HeldLoginShape`], and it stays with the device that
///   imported it.
///
/// A Google login (agy, Gemini CLI), an API key or a minted setup token is
/// not: it is shareable.
pub fn is_single_holder_login(
    agent: AgentSoftware,
    declared: Option<crate::kind::CredentialKind>,
    payload: &Value,
) -> bool {
    use crate::kind::CredentialKind;
    matches!(
        declared,
        Some(CredentialKind::RotatingToken | CredentialKind::BrowserSession)
    ) || HeldLoginShape::of(agent, payload).is_some()
        || (agent == AgentSoftware::Opencode
            && crate::opencode_login::has_rotating_oauth_entry(payload))
        || CredentialKind::refresh_token_rotates(&agent, payload)
        || (agent == AgentSoftware::Muse
            && crate::muse_login::is_account_login(payload)
            && CredentialKind::classify(&agent, payload).requires_executor_scope())
}

// ---------------------------------------------------------------------------
// Login shapes
// ---------------------------------------------------------------------------

/// A login shape holding is defined for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeldLoginShape {
    /// A Codex ChatGPT login (`auth.json` with `auth_mode` `chatgpt` and a
    /// `tokens.refresh_token`).
    CodexChatgpt,
    /// A `grok login` OIDC login: one `https://auth.x.ai::<client-id>` entry.
    GrokOidc {
        /// The entry's key in the stored login.
        entry: String,
        /// The client id the login was issued to (the entry's
        /// `oidc_client_id`, else the key's suffix).
        client_id: String,
    },
    /// An Amp OAuth login (WorkOS User Management): `auth_mode` `workos`
    /// with `access_token`, `refresh_token`, and the `client_id` and
    /// `api_url` the server's `oauth-config` named at import
    /// ([`crate::amp_login`]).
    AmpWorkos {
        /// The WorkOS client the login was issued to.
        client_id: String,
        /// The WorkOS API origin the refresh grant is sent to.
        api_url: String,
    },
    /// Claude Code's claude.ai subscription login (`specs/Remote-LLM-Proxy-Coverage.md`
    /// G2, decision Q40): a `claudeAiOauth` object with `accessToken`,
    /// `refreshToken`, `expiresAt` (milliseconds) and `scopes`, as
    /// `~/.claude/.credentials.json` (or the macOS Keychain item
    /// `Claude Code-credentials`) holds it. Its refresh is a JSON grant with
    /// Claude Code's client id and the login's scopes to
    /// `https://platform.claude.com/v1/oauth/token`, whose answer carries a
    /// new refresh token (single-use: refreshing invalidates the previous
    /// one, `specs/Credentials-Management.md` § Claude Code).
    ClaudeAiOauth {
        /// The `scope` the refresh grant requests: the login's recorded
        /// `scopes`, else Claude Code's default set.
        scope: String,
    },
}

/// A non-empty string at `path` of `value`.
fn string_at<'a>(value: &'a Value, path: &[&str]) -> Option<&'a str> {
    let mut current = value;
    for key in path {
        current = current.get(key)?;
    }
    current.as_str().map(str::trim).filter(|text| !text.is_empty())
}

impl HeldLoginShape {
    /// The shape of `payload`, a stored `agent` login, or `None` when holding
    /// is not defined for it.
    pub fn of(agent: AgentSoftware, payload: &Value) -> Option<Self> {
        match agent {
            AgentSoftware::Codex => {
                let chatgpt = string_at(payload, &["auth_mode"])
                    .is_some_and(crate::provider_headers::codex_auth_mode_is_chatgpt_subscription);
                let api_key = string_at(payload, &["OPENAI_API_KEY"]).is_some();
                (chatgpt
                    && !api_key
                    && string_at(payload, &["tokens", "refresh_token"]).is_some()
                    && string_at(payload, &["tokens", "access_token"]).is_some())
                .then_some(Self::CodexChatgpt)
            }
            AgentSoftware::Grok => {
                let entries = payload.as_object()?;
                let mut found = None;
                for (key, entry) in entries {
                    let Some((issuer, key_client)) = key.split_once("::") else {
                        continue;
                    };
                    if string_at(entry, &["refresh_token"]).is_none() {
                        continue;
                    }
                    let issuer = string_at(entry, &["oidc_issuer"]).unwrap_or(issuer);
                    if issuer.trim_end_matches('/') != GROK_ISSUER {
                        continue;
                    }
                    if string_at(entry, &["auth_mode"]).is_some_and(|mode| mode != "oidc") {
                        continue;
                    }
                    let client_id =
                        string_at(entry, &["oidc_client_id"]).unwrap_or(key_client).to_string();
                    if client_id.is_empty() || found.is_some() {
                        // Two refreshable entries: which one the agent uses
                        // is not knowable, so neither is held.
                        return None;
                    }
                    found = Some(Self::GrokOidc {
                        entry: key.clone(),
                        client_id,
                    });
                }
                found
            }
            AgentSoftware::Amp => {
                crate::amp_login::stored_workos_client(payload).map(|client| Self::AmpWorkos {
                    client_id: client.client_id,
                    api_url: client.api_url,
                })
            }
            // A setup token (`CLAUDE_CODE_OAUTH_TOKEN`) or an API key has no
            // refresh token and is served without custody.
            AgentSoftware::Claude => {
                string_at(payload, &["claudeAiOauth", "accessToken"])?;
                string_at(payload, &["claudeAiOauth", "refreshToken"])?;
                crate::claude::refresh_scope_of(payload).map(|scope| Self::ClaudeAiOauth { scope })
            }
            _ => None,
        }
    }

    /// A short name of the shape (`codex-chatgpt`, `grok-oidc`).
    pub fn name(&self) -> &'static str {
        match self {
            Self::CodexChatgpt => "codex-chatgpt",
            Self::GrokOidc { .. } => "grok-oidc",
            Self::AmpWorkos { .. } => "amp-workos",
            Self::ClaudeAiOauth { .. } => "claude-ai-oauth",
        }
    }

    /// The stored refresh token.
    pub fn refresh_token<'a>(&self, payload: &'a Value) -> Option<&'a str> {
        match self {
            Self::CodexChatgpt => string_at(payload, &["tokens", "refresh_token"]),
            Self::GrokOidc { entry, .. } => {
                payload.get(entry).and_then(|entry| string_at(entry, &["refresh_token"]))
            }
            Self::AmpWorkos { .. } => string_at(payload, &["refresh_token"]),
            Self::ClaudeAiOauth { .. } => string_at(payload, &["claudeAiOauth", "refreshToken"]),
        }
    }

    /// Whether the stored access token is inside the agent's own refresh
    /// window at `now` (Codex: the access token's JWT `exp` at most five
    /// minutes away, else `last_refresh` older than eight days; Grok:
    /// `expires_at` minus 300 seconds has passed; Amp: the access token's
    /// JWT `exp` at most five minutes away; Claude: `expiresAt` at most five
    /// minutes away). A login whose expiry cannot be read is due.
    pub fn refresh_due(&self, payload: &Value, now: DateTime<Utc>) -> bool {
        match self {
            Self::CodexChatgpt => {
                let exp = string_at(payload, &["tokens", "access_token"]).and_then(jwt_exp);
                match exp {
                    Some(exp) => exp - chrono_duration(CODEX_REFRESH_WINDOW) <= now,
                    None => string_at(payload, &["last_refresh"])
                        .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                        .is_none_or(|last| {
                            last.with_timezone(&Utc) + chrono_duration(CODEX_REFRESH_INTERVAL)
                                <= now
                        }),
                }
            }
            Self::GrokOidc { entry, .. } => payload
                .get(entry)
                .and_then(|entry| string_at(entry, &["expires_at"]))
                .and_then(|text| DateTime::parse_from_rfc3339(text).ok())
                .is_none_or(|expires| {
                    expires.with_timezone(&Utc) - chrono_duration(GROK_EARLY_INVALIDATION) <= now
                }),
            Self::AmpWorkos { .. } => string_at(payload, &["access_token"])
                .and_then(jwt_exp)
                .is_none_or(|exp| exp - chrono_duration(AMP_REFRESH_WINDOW) <= now),
            Self::ClaudeAiOauth { .. } => crate::claude::access_expires_at_of(payload)
                .is_none_or(|expires| expires - chrono_duration(CLAUDE_REFRESH_WINDOW) <= now),
        }
    }

    /// `payload` with the token answer merged in, as the agent itself stores
    /// it: Codex keeps every field the answer omits and sets `last_refresh`
    /// (`persist_tokens`); Grok stores `key`, `refresh_token` and
    /// `expires_at` (from `expires_in`, counted from `received_at`); Amp
    /// stores the new `access_token` and `refresh_token` (WorkOS answers no
    /// `expires_in`: the access token's JWT `exp` is its deadline); Claude
    /// stores `accessToken`, `refreshToken` (kept when the answer omits it,
    /// as Claude Code does), `expiresAt` in milliseconds from `expires_in`,
    /// `scopes` from `scope`, and `refreshTokenExpiresAt` from
    /// `refresh_token_expires_in` (dropped when a new refresh token comes
    /// without one).
    pub fn merge(
        &self,
        payload: &Value,
        response: &TokenResponse,
        received_at: DateTime<Utc>,
    ) -> Value {
        let mut merged = payload.clone();
        match self {
            Self::CodexChatgpt => {
                if let Some(object) = merged.as_object_mut() {
                    let tokens =
                        object.entry("tokens").or_insert_with(|| Value::Object(Default::default()));
                    if !tokens.is_object() {
                        *tokens = Value::Object(Default::default());
                    }
                    if let Some(tokens) = tokens.as_object_mut() {
                        for (field, value) in [
                            ("id_token", &response.id_token),
                            ("access_token", &response.access_token),
                            ("refresh_token", &response.refresh_token),
                        ] {
                            if let Some(value) = value {
                                tokens.insert(field.to_string(), Value::String(value.clone()));
                            }
                        }
                    }
                    object.insert(
                        "last_refresh".to_string(),
                        Value::String(received_at.to_rfc3339_opts(SecondsFormat::Micros, true)),
                    );
                }
            }
            Self::GrokOidc { entry, .. } => {
                if let Some(entry) = merged.get_mut(entry).and_then(Value::as_object_mut) {
                    if let Some(access) = &response.access_token {
                        entry.insert("key".to_string(), Value::String(access.clone()));
                    }
                    if let Some(refresh) = &response.refresh_token {
                        entry.insert("refresh_token".to_string(), Value::String(refresh.clone()));
                    }
                    if let Some(seconds) = response.expires_in {
                        let expires = received_at
                            + chrono::Duration::seconds(
                                i64::try_from(seconds).unwrap_or(i64::MAX / 2),
                            );
                        entry.insert(
                            "expires_at".to_string(),
                            Value::String(expires.to_rfc3339_opts(SecondsFormat::Millis, true)),
                        );
                    }
                }
            }
            Self::AmpWorkos { .. } => {
                if let Some(object) = merged.as_object_mut() {
                    for (field, value) in [
                        ("access_token", &response.access_token),
                        ("refresh_token", &response.refresh_token),
                    ] {
                        if let Some(value) = value {
                            object.insert(field.to_string(), Value::String(value.clone()));
                        }
                    }
                }
            }
            Self::ClaudeAiOauth { .. } => {
                if let Some(oauth) = merged.get_mut("claudeAiOauth").and_then(Value::as_object_mut)
                {
                    if let Some(access) = &response.access_token {
                        oauth.insert("accessToken".to_string(), Value::String(access.clone()));
                    }
                    if let Some(refresh) = &response.refresh_token {
                        oauth.insert("refreshToken".to_string(), Value::String(refresh.clone()));
                        if response.refresh_token_expires_in.is_none() {
                            oauth.remove("refreshTokenExpiresAt");
                        }
                    }
                    let after = |seconds: u64| {
                        received_at
                            + chrono::Duration::seconds(
                                i64::try_from(seconds).unwrap_or(i64::MAX / 2_000_000),
                            )
                    };
                    if let Some(seconds) = response.expires_in {
                        oauth.remove("expires_at");
                        oauth.insert(
                            "expiresAt".to_string(),
                            Value::from(after(seconds).timestamp_millis()),
                        );
                    }
                    if let Some(seconds) = response.refresh_token_expires_in {
                        oauth.insert(
                            "refreshTokenExpiresAt".to_string(),
                            Value::from(after(seconds).timestamp_millis()),
                        );
                    }
                    if let Some(scope) = &response.scope {
                        let scopes = crate::claude::parse_response_scope(scope);
                        if !scopes.is_empty() {
                            oauth.insert(
                                "scopes".to_string(),
                                Value::Array(scopes.into_iter().map(Value::String).collect()),
                            );
                        }
                    }
                }
            }
        }
        merged
    }
}

fn chrono_duration(duration: Duration) -> chrono::Duration {
    chrono::Duration::from_std(duration).unwrap_or(chrono::Duration::MAX)
}

/// The `exp` claim of a JWT-shaped token (three non-empty segments, payload
/// base64url JSON), read without verifying a signature, as Codex reads it
/// (`codex-rs/login/src/token_data.rs`, `decode_jwt_payload`).
pub fn jwt_exp(token: &str) -> Option<DateTime<Utc>> {
    let mut segments = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) = (
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ) else {
        return None;
    };
    if header.is_empty() || payload.is_empty() || signature.is_empty() {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    let exp = claims.get("exp")?.as_i64()?;
    DateTime::from_timestamp(exp, 0)
}

// ---------------------------------------------------------------------------
// Token answers and the journal
// ---------------------------------------------------------------------------

/// The token fields of a successful refresh answer. `Debug` redacts them.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenResponse {
    /// A new id token (Codex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    /// The new access token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    /// The new refresh token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// The access token's lifetime in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    /// The granted scopes, space-separated (Claude).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// The new refresh token's lifetime in seconds (Claude, when the
    /// provider bounds it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token_expires_in: Option<u64>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("id_token", &self.id_token.as_ref().map(|_| "<redacted>"))
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "<redacted>"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("expires_in", &self.expires_in)
            .field("scope", &self.scope)
            .field("refresh_token_expires_in", &self.refresh_token_expires_in)
            .finish()
    }
}

impl TokenResponse {
    /// Parse a `2xx` answer body. `None` when it carries no access token
    /// (an unparseable answer is a transient failure, never a commit).
    pub(crate) fn parse(body: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(body).ok()?;
        let text = |field: &str| string_at(&value, &[field]).map(str::to_string);
        let seconds = |field: &str| {
            value.get(field).and_then(|v| {
                v.as_u64().or_else(|| v.as_str().and_then(|text| text.trim().parse().ok()))
            })
        };
        let response = Self {
            id_token: text("id_token"),
            access_token: text("access_token"),
            refresh_token: text("refresh_token"),
            expires_in: seconds("expires_in"),
            scope: text("scope"),
            refresh_token_expires_in: seconds("refresh_token_expires_in"),
        };
        response.access_token.is_some().then_some(response)
    }
}

/// The write-ahead refresh journal, `keys/<account>/.<agent>.refresh.json`
/// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Refreshing a held login, "Write-ahead
/// journal"). `Debug` never shows a token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum RefreshJournal {
    /// Written before the provider call.
    Sent {
        /// When the grant was about to be sent.
        started_at: DateTime<Utc>,
        /// SHA-256 of the refresh token presented.
        presented_refresh_token_sha256: String,
    },
    /// Written on a `2xx` answer, before the key file is replaced.
    Received {
        /// When the answer arrived (Grok's `expires_at` counts from it).
        received_at: DateTime<Utc>,
        /// SHA-256 of the refresh token the answered grant presented. The
        /// answer is merged only over that login (or over the login it
        /// already produced): a login replaced since, by `ah credentials
        /// reauth` or a new custody, starts a new token family that a stale
        /// answer must never overwrite. Empty in a journal written before the
        /// field existed, which is committed as before.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        presented_refresh_token_sha256: String,
        /// The token fields of the answer.
        response: TokenResponse,
    },
}

/// The journal path of `account`.
pub fn journal_path(config: &CredentialsConfig, account: &Account) -> crate::Result<PathBuf> {
    let key_file = credential_file_path(config, &account.name, &account.agent, false)?;
    let dir = key_file
        .parent()
        .ok_or_else(|| crate::Error::PermissionDenied(key_file.clone()))?;
    Ok(dir.join(format!(".{}.refresh.json", account.agent.cli_arg())))
}

/// Read `account`'s journal; `None` when there is none.
pub async fn read_journal(
    config: &CredentialsConfig,
    account: &Account,
) -> crate::Result<Option<RefreshJournal>> {
    let path = journal_path(config, account)?;
    match tokio::fs::read(&path).await {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Write `account`'s journal with the store's atomic write.
pub async fn write_journal(
    config: &CredentialsConfig,
    account: &Account,
    journal: &RefreshJournal,
) -> crate::Result<()> {
    let path = journal_path(config, account)?;
    atomic_write_private_file(&path, &serde_json::to_vec(journal)?).await
}

/// Remove `account`'s journal (and `fsync` the directory, so the removal
/// survives a crash). A missing journal is not an error.
pub async fn remove_journal(config: &CredentialsConfig, account: &Account) -> crate::Result<()> {
    let path = journal_path(config, account)?;
    match tokio::fs::remove_file(&path).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    #[cfg(unix)]
    if let Some(parent) = path.parent() {
        let parent = parent.to_path_buf();
        tokio::task::spawn_blocking(move || std::fs::File::open(parent)?.sync_all())
            .await
            .map_err(|error| std::io::Error::other(format!("directory sync task: {error}")))??;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Failures
// ---------------------------------------------------------------------------

/// Why a held login cannot be served now
/// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held logins). The
/// messages name no token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeldFailure {
    /// The refresh was rejected; a new login is needed. Permanent until
    /// `ah credentials reauth` on the proxy host.
    NeedsLogin {
        /// The provider's error code, `interrupted_refresh`, or another
        /// short reason.
        reason: String,
    },
    /// The provider reported refresh-token reuse. Permanent.
    ReuseDetected,
    /// The refresh cannot complete now; retried after `retry_after`.
    RefreshUnavailable {
        /// When the next attempt is made.
        retry_after: Duration,
        /// A short, secret-free reason.
        reason: String,
    },
    /// The provider refused this host as an untrusted device. Permanent, and
    /// not repaired by a new login (operator decision 2026-11-26: no trusted
    /// device is enrolled).
    TrustedDeviceRequired {
        /// The provider's refusal code (`untrusted_device`,
        /// `no_device_proof`).
        refusal: String,
    },
}

impl HeldFailure {
    /// The stable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NeedsLogin { .. } => NEEDS_LOGIN,
            Self::ReuseDetected => REUSE_DETECTED,
            Self::RefreshUnavailable { .. } => REFRESH_UNAVAILABLE,
            Self::TrustedDeviceRequired { .. } => TRUSTED_DEVICE_REQUIRED,
        }
    }

    /// Whether the failure stays until the login is replaced.
    pub fn is_permanent(&self) -> bool {
        !matches!(self, Self::RefreshUnavailable { .. })
    }

    /// The reason recorded next to the code.
    pub fn reason(&self) -> &str {
        match self {
            Self::NeedsLogin { reason } | Self::RefreshUnavailable { reason, .. } => reason,
            Self::ReuseDetected => "refresh_token_reused",
            Self::TrustedDeviceRequired { refusal } => refusal,
        }
    }

    /// The permanent failure a registry entry records (`status = "expired"`
    /// with a held-login code in `last_refresh_error`), if any.
    pub fn recorded(account: &Account) -> Option<Self> {
        if account.status != AccountStatus::Expired {
            return None;
        }
        let holder = account.holder.as_ref()?;
        Some(match holder.last_refresh_error.as_str() {
            REUSE_DETECTED => Self::ReuseDetected,
            TRUSTED_DEVICE_REQUIRED => Self::TrustedDeviceRequired {
                refusal: holder.last_refresh_error_reason.clone(),
            },
            _ => Self::NeedsLogin {
                reason: if holder.last_refresh_error_reason.is_empty() {
                    "expired".to_string()
                } else {
                    holder.last_refresh_error_reason.clone()
                },
            },
        })
    }

    /// An operator-facing message naming the agent, the account and the fix.
    pub fn message(&self, agent: AgentSoftware, account: &str) -> String {
        let agent = agent.cli_arg();
        match self {
            Self::NeedsLogin { reason } => format!(
                "the {agent} login {account:?} held by the LLM proxy host was rejected by the \
                 provider ({reason}); log in again on the proxy host with `ah credentials \
                 reauth {account}`"
            ),
            Self::ReuseDetected => format!(
                "the provider reported refresh-token reuse for the {agent} login {account:?} \
                 held by the LLM proxy host, so another copy of it is still in use: find the \
                 copy that was not retired (never with `codex logout`, which revokes the \
                 login), then run `ah credentials reauth {account}` on the proxy host"
            ),
            Self::RefreshUnavailable {
                retry_after,
                reason,
            } => format!(
                "the {agent} login {account:?} held by the LLM proxy host cannot be refreshed \
                 now ({reason}); retrying in {}s",
                retry_after.as_secs().max(1)
            ),
            Self::TrustedDeviceRequired { refusal } => format!(
                "the provider refused the {agent} login {account:?} because this host is not a \
                 trusted device of the account ({refusal}); this is not an expired login and a \
                 new login does not repair it"
            ),
        }
    }
}

/// How a provider exchange failed.
#[derive(Debug)]
pub(crate) enum ExchangeError {
    /// Known to precede delivery of the grant (name resolution, connect, TLS
    /// handshake, or a failed discovery before the grant was sent).
    BeforeDelivery(String),
    /// The grant may have been delivered: a timeout or reset after the
    /// request was written, a `5xx`, an unparseable answer, or a rejection
    /// that is not classified as permanent.
    AfterSend(String),
    /// A rejection classified as reuse.
    Reuse,
    /// A rejection classified as permanent (`invalid_grant`,
    /// `refresh_token_expired`, `refresh_token_invalidated`, a `401`).
    Permanent(String),
    /// A refusal of this host as an untrusted device
    /// ([`crate::claude::trusted_device_refusal`]).
    TrustedDevice(&'static str),
}

/// The provider's error code in a rejection body, read as Codex reads it
/// (`codex-rs/login/src/oauth/error.rs`, `TokenErrorDetail::parse`): a string
/// `error`, else `error.code`, else a top-level `code`.
fn provider_error_code(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    value
        .get("error")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(|error| error.get("code")).and_then(Value::as_str))
        .or_else(|| value.get("code").and_then(Value::as_str))
        .map(str::trim)
        .filter(|code| !code.is_empty())
        .map(str::to_ascii_lowercase)
}

/// Classify a non-`2xx` answer as Codex classifies it
/// (`classify_refresh_token_failure`): `refresh_token_reused` is reuse;
/// `refresh_token_expired`, `refresh_token_invalidated`, a `401` and `400
/// invalid_grant` are permanent; anything else is transient.
fn classify_rejection(status: u16, body: &[u8]) -> ExchangeError {
    // Checked first: Claude may send it with a 401, which would otherwise
    // read as a rejected login.
    if let Some(refusal) = crate::claude::trusted_device_refusal(body) {
        return ExchangeError::TrustedDevice(refusal);
    }
    let code = provider_error_code(body);
    // The code is the provider's; keep only a short token-free identifier.
    let code_label = code
        .as_deref()
        .filter(|code| {
            code.len() <= 64
                && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
        .map(str::to_string);
    match code.as_deref() {
        Some("refresh_token_reused") => ExchangeError::Reuse,
        Some("refresh_token_expired" | "refresh_token_invalidated") => {
            ExchangeError::Permanent(code_label.unwrap_or_default())
        }
        Some("invalid_grant") if status == 400 => {
            ExchangeError::Permanent("invalid_grant".to_string())
        }
        _ if status == 401 => {
            ExchangeError::Permanent(code_label.unwrap_or_else(|| "http_401".to_string()))
        }
        _ => ExchangeError::AfterSend(format!(
            "token endpoint answered {status}{}",
            code_label.map(|code| format!(" ({code})")).unwrap_or_default()
        )),
    }
}

/// Whether a request error is known to precede delivery of the request.
fn before_delivery(error: &reqwest::Error) -> bool {
    error.is_connect() || error.is_builder()
}

// ---------------------------------------------------------------------------
// Endpoints
// ---------------------------------------------------------------------------

/// The HTTP side of held-login refreshes: the client, and the per-host
/// upstream overrides (simulated providers).
#[derive(Debug, Clone)]
pub struct RefreshEndpoints {
    client: reqwest::Client,
    overrides: BTreeMap<String, reqwest::Url>,
    exchange_timeout: Duration,
}

impl RefreshEndpoints {
    /// Endpoints that send every request to its real host, trusting the
    /// public web PKI and, when given, `extra_root_ca_pem` (PEM; for
    /// simulated providers).
    pub fn new(extra_root_ca_pem: Option<&[u8]>) -> crate::Result<Self> {
        // Tests set the outbound guard: a host they did not route to a
        // simulator is refused before any credential leaves this host.
        let mut builder = crate::outbound_guard::guard(
            reqwest::Client::builder()
                .use_rustls_tls()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(PROVIDER_EXCHANGE_TIMEOUT),
        );
        if let Some(pem) = extra_root_ca_pem {
            for certificate in reqwest::Certificate::from_pem_bundle(pem)
                .map_err(|_| crate::Error::Config("the extra root CA is not valid PEM".into()))?
            {
                builder = builder.add_root_certificate(certificate);
            }
        }
        let client = builder
            .build()
            .map_err(|error| crate::Error::Config(format!("build the refresh client: {error}")))?;
        Ok(Self {
            client,
            overrides: BTreeMap::new(),
            exchange_timeout: PROVIDER_EXCHANGE_TIMEOUT,
        })
    }

    /// Send requests for `host` to `base_url` instead (scheme, host and port
    /// replaced; the path and query are kept). `base_url` must be `http(s)`.
    pub fn with_override(mut self, host: &str, base_url: &str) -> crate::Result<Self> {
        let url = reqwest::Url::parse(base_url)
            .map_err(|_| crate::Error::Config(format!("override for {host} is not a URL")))?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(crate::Error::Config(format!(
                "override for {host} must be an http(s) URL with a host"
            )));
        }
        self.overrides.insert(host.trim_end_matches('.').to_ascii_lowercase(), url);
        Ok(self)
    }

    /// Bound one provider exchange by `timeout` instead of
    /// [`PROVIDER_EXCHANGE_TIMEOUT`] (tests).
    pub fn with_exchange_timeout(mut self, timeout: Duration) -> Self {
        self.exchange_timeout = timeout;
        self
    }

    /// `url` with its origin replaced by the override of its host, if any.
    /// Only `https` URLs are accepted from a login or a discovery document.
    fn resolve(&self, url: &str) -> Result<reqwest::Url, ExchangeError> {
        let mut parsed = reqwest::Url::parse(url)
            .map_err(|_| ExchangeError::BeforeDelivery("endpoint URL does not parse".into()))?;
        if parsed.scheme() != "https" {
            return Err(ExchangeError::BeforeDelivery(
                "endpoint URL is not https".into(),
            ));
        }
        let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
        if let Some(base) = self.overrides.get(&host) {
            let path = parsed.path().to_string();
            let query = parsed.query().map(str::to_string);
            let mut redirected = base.clone();
            let base_path = base.path().trim_end_matches('/');
            redirected.set_path(&format!("{base_path}{path}"));
            redirected.set_query(query.as_deref());
            parsed = redirected;
        }
        Ok(parsed)
    }

    /// The token endpoint of `shape` (Grok: from the issuer's discovery
    /// document). A failure here precedes delivery of any grant.
    async fn token_endpoint(&self, shape: &HeldLoginShape) -> Result<reqwest::Url, ExchangeError> {
        match shape {
            HeldLoginShape::CodexChatgpt => self.resolve(CODEX_TOKEN_URL),
            HeldLoginShape::GrokOidc { .. } => {
                let discovery =
                    self.resolve(&format!("{GROK_ISSUER}/.well-known/openid-configuration"))?;
                let response = self.client.get(discovery).send().await.map_err(|error| {
                    ExchangeError::BeforeDelivery(format!(
                        "OpenID discovery failed: {}",
                        error_kind(&error)
                    ))
                })?;
                if !response.status().is_success() {
                    return Err(ExchangeError::BeforeDelivery(format!(
                        "OpenID discovery answered {}",
                        response.status().as_u16()
                    )));
                }
                let document: Value = response.json().await.map_err(|_| {
                    ExchangeError::BeforeDelivery("OpenID discovery document does not parse".into())
                })?;
                let endpoint = string_at(&document, &["token_endpoint"]).ok_or_else(|| {
                    ExchangeError::BeforeDelivery("OpenID discovery names no token_endpoint".into())
                })?;
                self.resolve(endpoint)
            }
            HeldLoginShape::AmpWorkos { api_url, .. } => self.resolve(&format!(
                "{api_url}{}",
                crate::amp_login::WORKOS_AUTHENTICATE_PATH
            )),
            HeldLoginShape::ClaudeAiOauth { .. } => {
                self.resolve(crate::claude::CLAUDE_OAUTH_TOKEN_URL)
            }
        }
    }

    /// Send a form-encoded refresh grant (`form`) to `url` (its host's
    /// override applied), classified like every other grant: a `2xx` answer
    /// with an access token, or the [`ExchangeError`] of the failure. Used by
    /// [`crate::google_login`], whose grant shape is agy's own.
    pub(crate) async fn send_form_grant(
        &self,
        url: &str,
        form: &[(&str, &str)],
    ) -> Result<TokenResponse, ExchangeError> {
        let endpoint = self.resolve(url)?;
        let request = self.client.post(endpoint).timeout(self.exchange_timeout).form(form);
        self.answer_of(request).await
    }

    /// `POST` `body` as JSON to `url` (its host's override applied) with
    /// `bearer` as `Authorization: Bearer`, and return the JSON answer of a
    /// `2xx`. Used by [`crate::cursor_login`] for Cursor's API-key exchange,
    /// whose request shape is `cursor-agent`'s own. A `401` or `403` is
    /// [`ExchangeError::Permanent`] (the key was refused); any other failure
    /// is transient, as for a grant.
    pub(crate) async fn post_bearer_json(
        &self,
        url: &str,
        bearer: &str,
        body: &Value,
    ) -> Result<Value, ExchangeError> {
        let endpoint = self.resolve(url)?;
        let response = self
            .client
            .post(endpoint)
            .timeout(self.exchange_timeout)
            .bearer_auth(bearer)
            .json(body)
            .send()
            .await
            .map_err(|error| {
                let kind = error_kind(&error);
                if before_delivery(&error) {
                    ExchangeError::BeforeDelivery(format!("endpoint unreachable: {kind}"))
                } else {
                    ExchangeError::AfterSend(format!("request failed: {kind}"))
                }
            })?;
        let status = response.status().as_u16();
        let answer = response
            .bytes()
            .await
            .map_err(|_| ExchangeError::AfterSend("answer was cut off".into()))?;
        if matches!(status, 401 | 403) {
            return Err(ExchangeError::Permanent(format!("http_{status}")));
        }
        if !(200..300).contains(&status) {
            return Err(ExchangeError::AfterSend(format!(
                "endpoint answered {status}"
            )));
        }
        serde_json::from_slice(&answer)
            .map_err(|_| ExchangeError::AfterSend("answer does not parse".into()))
    }

    /// Send `request` (a refresh grant) and classify the answer.
    async fn answer_of(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<TokenResponse, ExchangeError> {
        let response = request.send().await.map_err(|error| {
            let kind = error_kind(&error);
            if before_delivery(&error) {
                ExchangeError::BeforeDelivery(format!("token endpoint unreachable: {kind}"))
            } else {
                ExchangeError::AfterSend(format!("token request failed: {kind}"))
            }
        })?;
        let status = response.status().as_u16();
        let body = response
            .bytes()
            .await
            .map_err(|_| ExchangeError::AfterSend("token answer was cut off".into()))?;
        if !(200..300).contains(&status) {
            return Err(classify_rejection(status, &body));
        }
        TokenResponse::parse(&body)
            .ok_or_else(|| ExchangeError::AfterSend("token answer does not parse".into()))
    }

    /// Send the refresh grant for `refresh_token` to `endpoint`.
    async fn send_grant(
        &self,
        shape: &HeldLoginShape,
        endpoint: reqwest::Url,
        refresh_token: &str,
    ) -> Result<TokenResponse, ExchangeError> {
        let request = match shape {
            HeldLoginShape::CodexChatgpt => self.client.post(endpoint).json(&serde_json::json!({
                "client_id": CODEX_CLIENT_ID,
                "grant_type": "refresh_token",
                "refresh_token": refresh_token,
            })),
            HeldLoginShape::GrokOidc { client_id, .. }
            | HeldLoginShape::AmpWorkos { client_id, .. } => self.client.post(endpoint).form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", client_id.as_str()),
            ]),
            // Claude Code's own grant (2.1.300, `bee`): JSON with its client
            // id and the login's scopes.
            HeldLoginShape::ClaudeAiOauth { scope } => self
                .client
                .post(endpoint)
                .header(
                    reqwest::header::USER_AGENT,
                    crate::claude::CLAUDE_OAUTH_USER_AGENT,
                )
                .json(&serde_json::json!({
                    "grant_type": "refresh_token",
                    "refresh_token": refresh_token,
                    "client_id": crate::claude::CLAUDE_OAUTH_CLIENT_ID,
                    "scope": scope,
                })),
        };
        self.answer_of(request).await
    }
}

/// A secret-free description of a request error (never its URL or body).
fn error_kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_request() {
        "request"
    } else if error.is_body() || error.is_decode() {
        "body"
    } else {
        "transport"
    }
}

// ---------------------------------------------------------------------------
// One refresh
// ---------------------------------------------------------------------------

/// What a refresh call is for.
#[derive(Debug, Clone, Default)]
pub struct RefreshRequest {
    /// SHA-256 of the refresh token the caller meant to present (its cached
    /// copy). When the stored token differs, another process refreshed and
    /// its result is adopted instead.
    pub expected_refresh_token_sha256: Option<String>,
    /// Refresh even when the access token is not inside the refresh window
    /// (after an upstream `401` answered to the current token, Q21).
    pub force: bool,
}

/// What a successful [`refresh_held_login`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshOutcome {
    /// Nothing was due; the stored login is current.
    NotDue,
    /// Another process had refreshed; its result was adopted.
    Adopted,
    /// A `received` journal was committed (a crash after the answer).
    Recovered,
    /// A refresh was performed and committed.
    Committed,
}

/// The login after a successful [`refresh_held_login`]. `Debug` redacts it.
#[derive(Clone)]
pub struct RefreshReport {
    /// What happened.
    pub outcome: RefreshOutcome,
    /// The stored login now.
    pub payload: Value,
}

impl std::fmt::Debug for RefreshReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshReport")
            .field("outcome", &self.outcome)
            .finish_non_exhaustive()
    }
}

fn unavailable(reason: impl Into<String>) -> HeldFailure {
    HeldFailure::RefreshUnavailable {
        retry_after: TRANSIENT_RETRY_INTERVAL,
        reason: reason.into(),
    }
}

/// Refresh `account`, a held login, if it is due (or `request.force`), under
/// the cross-process credential-file lock and through the write-ahead
/// journal (`specs/Remote-LLM-Proxy-Held-Logins.md` § Refreshing a held login).
///
/// In order, under the lock:
///
/// 1. **Recovery** of a journal left by an earlier attempt: `received` is
///    committed again (idempotent) and its result returned; `sent` whose
///    presented token is still the stored one means the provider may or may
///    not have processed the grant, so the stored token is presented once
///    more and a rejection is `needs_login` (`interrupted_refresh`), never
///    reuse (Q24); `sent` with another stored token was superseded and is
///    removed.
/// 2. **Adoption**: the key file is re-read; a stored refresh token other
///    than the one the caller expected means another process refreshed, and
///    that result is returned. A login that is not due (and not forced) is
///    returned as stored.
/// 3. **Refresh**: `sent` is journaled, the grant is sent, a `2xx` answer is
///    journaled as `received` and committed (key file, holder record,
///    journal removed). A rejection is recorded in the holder record (and
///    `status = "expired"`) before the journal is removed. A failure known to
///    precede delivery removes the journal; any other transient failure
///    leaves it in `sent` for the next attempt's recovery.
///
/// Every provider refresh logs one `held credential refresh` event with the
/// agent, account, outcome, code and duration, never a token.
pub async fn refresh_held_login(
    config: &CredentialsConfig,
    account: &Account,
    endpoints: &RefreshEndpoints,
    request: &RefreshRequest,
) -> Result<RefreshReport, HeldFailure> {
    if account.encrypted {
        return Err(HeldFailure::NeedsLogin {
            reason: "encrypted_account".into(),
        });
    }
    let lock = lock_account_credentials(config, account).await.map_err(|error| {
        tracing::warn!(
            agent = account.agent.cli_arg(),
            account = %account.name,
            error = %error,
            "cannot take the credential-file lock of a held login"
        );
        unavailable("credential-file lock unavailable")
    })?;
    refresh_held_login_while_locked(config, account, endpoints, request, &lock).await
}

/// [`refresh_held_login`] for a caller that already holds `account`'s
/// credential-file lock (`_lock`, from [`lock_account_credentials`]), so that
/// it can read the login, decide, refresh and use the result in one critical
/// section (the launch materialization of a Claude full login,
/// [`crate::claude_full_login::materialize`]). The same recovery, adoption,
/// journal and commit; only the lock is the caller's.
pub async fn refresh_held_login_while_locked(
    config: &CredentialsConfig,
    account: &Account,
    endpoints: &RefreshEndpoints,
    request: &RefreshRequest,
    _lock: &crate::storage::CredentialFileLock,
) -> Result<RefreshReport, HeldFailure> {
    if account.encrypted {
        return Err(HeldFailure::NeedsLogin {
            reason: "encrypted_account".into(),
        });
    }
    let store_error = |what: &'static str| {
        move |error: crate::Error| {
            tracing::warn!(
                agent = account.agent.cli_arg(),
                account = %account.name,
                error = %error,
                "{what}"
            );
            unavailable("credential store unavailable")
        }
    };

    // 1. Recovery.
    let mut interrupted = false;
    match read_journal(config, account)
        .await
        .map_err(store_error("cannot read the refresh journal"))?
    {
        Some(RefreshJournal::Received {
            received_at,
            presented_refresh_token_sha256,
            response,
        }) => {
            let stored = read_stored(config, account).await?;
            let shape = shape_of(account, &stored)?;
            if !received_journal_applies(
                &shape,
                &stored,
                &presented_refresh_token_sha256,
                &response,
            ) {
                // The login was replaced after this answer arrived: the
                // answer belongs to the old token family. Drop it, never
                // merge it over the new login.
                remove_journal(config, account)
                    .await
                    .map_err(store_error("cannot remove a superseded refresh journal"))?;
                tracing::info!(
                    agent = account.agent.cli_arg(),
                    account = %account.name,
                    "dropped a received refresh journal of a replaced login"
                );
            } else {
                let payload =
                    commit(config, account, &shape, &stored, &response, received_at).await?;
                tracing::info!(
                    agent = account.agent.cli_arg(),
                    account = %account.name,
                    "recovered a held login refresh from its received journal"
                );
                return Ok(RefreshReport {
                    outcome: RefreshOutcome::Recovered,
                    payload,
                });
            }
        }
        Some(RefreshJournal::Sent {
            presented_refresh_token_sha256,
            ..
        }) => {
            let stored = read_stored(config, account).await?;
            let shape = shape_of(account, &stored)?;
            let stored_sha = shape.refresh_token(&stored).map(sha256_hex);
            if stored_sha.as_deref() == Some(presented_refresh_token_sha256.as_str()) {
                interrupted = true;
            } else {
                remove_journal(config, account)
                    .await
                    .map_err(store_error("cannot remove a superseded refresh journal"))?;
            }
        }
        None => {}
    }

    // 2. Adoption.
    let stored = read_stored(config, account).await?;
    let shape = shape_of(account, &stored)?;
    let refresh_token = shape
        .refresh_token(&stored)
        .ok_or_else(|| HeldFailure::NeedsLogin {
            reason: "no_refresh_token".into(),
        })?
        .to_string();
    let stored_sha = sha256_hex(&refresh_token);
    if !interrupted {
        if request
            .expected_refresh_token_sha256
            .as_deref()
            .is_some_and(|expected| expected != stored_sha)
        {
            return Ok(RefreshReport {
                outcome: RefreshOutcome::Adopted,
                payload: stored,
            });
        }
        if !request.force && !shape.refresh_due(&stored, Utc::now()) {
            return Ok(RefreshReport {
                outcome: RefreshOutcome::NotDue,
                payload: stored,
            });
        }
    }

    // 3. Refresh.
    let started = Instant::now();
    let result = exchange(
        config,
        account,
        endpoints,
        &shape,
        &refresh_token,
        &stored_sha,
    )
    .await;
    let (outcome, failure, payload) = match result {
        Ok((received_at, response)) => {
            let payload = commit(config, account, &shape, &stored, &response, received_at).await?;
            ("committed", None, Some(payload))
        }
        Err(ExchangeError::BeforeDelivery(reason)) => {
            // This grant never reached the provider. Its journal goes, unless
            // it is the recovery of an earlier grant that may have: that
            // ambiguity is still unresolved.
            if !interrupted {
                let _ = remove_journal(config, account).await;
            }
            let failure = unavailable(reason);
            record_outcome(config, account, Some(&failure)).await;
            ("unavailable", Some(failure), None)
        }
        Err(ExchangeError::AfterSend(reason)) => {
            // The provider may have rotated the token: keep `sent`, so the
            // next attempt is the recovery of step 1.
            let failure = unavailable(reason);
            record_outcome(config, account, Some(&failure)).await;
            ("unavailable", Some(failure), None)
        }
        Err(
            rejection @ (ExchangeError::Reuse
            | ExchangeError::Permanent(_)
            | ExchangeError::TrustedDevice(_)),
        ) => {
            let failure = if let ExchangeError::TrustedDevice(refusal) = rejection {
                // Not a verdict on the token, so it wins over an interrupted
                // refresh's `interrupted_refresh`.
                HeldFailure::TrustedDeviceRequired {
                    refusal: refusal.to_string(),
                }
            } else if interrupted {
                HeldFailure::NeedsLogin {
                    reason: INTERRUPTED_REFRESH.into(),
                }
            } else if let ExchangeError::Permanent(reason) = rejection {
                HeldFailure::NeedsLogin { reason }
            } else {
                HeldFailure::ReuseDetected
            };
            // The refusal is recorded before the journal is removed, so a
            // crash between the two leaves `sent`, never a forgotten refusal.
            record_outcome(config, account, Some(&failure)).await;
            let _ = remove_journal(config, account).await;
            ("rejected", Some(failure), None)
        }
    };
    tracing::info!(
        agent = account.agent.cli_arg(),
        account = %account.name,
        outcome,
        code = failure.as_ref().map(HeldFailure::code).unwrap_or(""),
        reason = failure.as_ref().map(HeldFailure::reason).unwrap_or(""),
        interrupted,
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "held credential refresh"
    );
    match (failure, payload) {
        (Some(failure), _) => Err(failure),
        (None, Some(payload)) => Ok(RefreshReport {
            outcome: RefreshOutcome::Committed,
            payload,
        }),
        (None, None) => Err(unavailable("refresh produced no login")),
    }
}

/// Journal `sent`, send the grant, journal `received`.
async fn exchange(
    config: &CredentialsConfig,
    account: &Account,
    endpoints: &RefreshEndpoints,
    shape: &HeldLoginShape,
    refresh_token: &str,
    refresh_token_sha: &str,
) -> Result<(DateTime<Utc>, TokenResponse), ExchangeError> {
    let deadline = tokio::time::Instant::now() + endpoints.exchange_timeout;
    let endpoint = tokio::time::timeout_at(deadline, endpoints.token_endpoint(shape))
        .await
        .map_err(|_| ExchangeError::BeforeDelivery("OpenID discovery timed out".into()))??;
    write_journal(
        config,
        account,
        &RefreshJournal::Sent {
            started_at: Utc::now(),
            presented_refresh_token_sha256: refresh_token_sha.to_string(),
        },
    )
    .await
    .map_err(|_| ExchangeError::BeforeDelivery("cannot write the refresh journal".into()))?;
    let response = tokio::time::timeout_at(
        deadline,
        endpoints.send_grant(shape, endpoint, refresh_token),
    )
    .await
    .map_err(|_| ExchangeError::AfterSend("token request timed out".into()))??;
    let received_at = Utc::now();
    write_journal(
        config,
        account,
        &RefreshJournal::Received {
            received_at,
            presented_refresh_token_sha256: refresh_token_sha.to_string(),
            response: response.clone(),
        },
    )
    .await
    .map_err(|_| {
        // The answer is in memory only; the commit below cannot be made
        // durable in order, so treat it as an ambiguous failure.
        ExchangeError::AfterSend("cannot write the received journal".into())
    })?;
    Ok((received_at, response))
}

/// Whether a `received` journal's answer belongs to the stored login: the
/// stored refresh token is the one the answered grant presented, or the one
/// the answer itself issued (the commit already landed). A journal without
/// the presented hash (written before it was recorded) is committed as
/// before. Anything else means the login was replaced since (`ah credentials
/// reauth`, a new custody), and the stale answer must not be merged over it.
fn received_journal_applies(
    shape: &HeldLoginShape,
    stored: &Value,
    presented_refresh_token_sha256: &str,
    response: &TokenResponse,
) -> bool {
    if presented_refresh_token_sha256.is_empty() {
        return true;
    }
    let Some(stored_sha) = shape.refresh_token(stored).map(sha256_hex) else {
        return false;
    };
    stored_sha == presented_refresh_token_sha256
        || response
            .refresh_token
            .as_deref()
            .is_some_and(|issued| sha256_hex(issued) == stored_sha)
}

/// Read the key file of a held login.
async fn read_stored(config: &CredentialsConfig, account: &Account) -> Result<Value, HeldFailure> {
    read_account_credentials(config, account, None).await.map_err(|error| {
        tracing::warn!(
            agent = account.agent.cli_arg(),
            account = %account.name,
            error = %error,
            "cannot read a held login"
        );
        unavailable("credential store unavailable")
    })
}

fn shape_of(account: &Account, stored: &Value) -> Result<HeldLoginShape, HeldFailure> {
    HeldLoginShape::of(account.agent, stored).ok_or_else(|| HeldFailure::NeedsLogin {
        reason: "unsupported_login_shape".into(),
    })
}

/// Commit a token answer: replace the key file with the merged login, update
/// the holder record, remove the journal. Idempotent for one answer.
async fn commit(
    config: &CredentialsConfig,
    account: &Account,
    shape: &HeldLoginShape,
    stored: &Value,
    response: &TokenResponse,
    received_at: DateTime<Utc>,
) -> Result<Value, HeldFailure> {
    let merged = shape.merge(stored, response, received_at);
    write_account_credentials_while_locked(config, account, &merged, None, None)
        .await
        .map_err(|error| {
            tracing::error!(
                agent = account.agent.cli_arg(),
                account = %account.name,
                error = %error,
                "cannot commit a held login refresh; the received journal keeps the answer"
            );
            unavailable("credential store unavailable")
        })?;
    record_outcome(config, account, None).await;
    if let Err(error) = remove_journal(config, account).await {
        // The key file holds the new pair; a leftover `received` journal is
        // committed again (idempotently) by the next attempt.
        tracing::warn!(
            agent = account.agent.cli_arg(),
            account = %account.name,
            error = %error,
            "cannot remove a committed refresh journal"
        );
    }
    Ok(merged)
}

/// The permanent failure the registry on disk records for `account` now, if
/// any. A registry that cannot be read records none (the next refresh
/// reports the store failure).
pub(crate) async fn recorded_failure_on_disk(
    config: &CredentialsConfig,
    account: &Account,
) -> Option<HeldFailure> {
    let registry = load_registry(config).await.ok()?;
    let entry = registry
        .accounts
        .iter()
        .find(|entry| entry.name == account.name && entry.agent == account.agent)?;
    HeldFailure::recorded(entry)
}

/// Record a refresh outcome in the holder record: a success clears the
/// error and sets `last_refresh`; a failure records its code and reason,
/// and a permanent one sets `status = "expired"`. Failures to write the
/// registry are logged, not fatal: the key file is the source of truth for
/// the token pair.
async fn record_outcome(
    config: &CredentialsConfig,
    account: &Account,
    failure: Option<&HeldFailure>,
) {
    let result = async {
        let mut registry = load_registry(config).await?;
        let Some(entry) = registry
            .accounts
            .iter_mut()
            .find(|entry| entry.name == account.name && entry.agent == account.agent)
        else {
            return Ok(());
        };
        let Some(holder) = entry.holder.as_mut() else {
            return Ok(());
        };
        match failure {
            None => {
                holder.last_refresh = Some(Utc::now());
                holder.last_refresh_error.clear();
                holder.last_refresh_error_reason.clear();
            }
            Some(failure) => {
                holder.last_refresh_error = failure.code().to_string();
                holder.last_refresh_error_reason = failure.reason().to_string();
                if failure.is_permanent() {
                    entry.status = AccountStatus::Expired;
                }
            }
        }
        save_registry(config, &registry).await
    }
    .await;
    if let Err(error) = result {
        tracing::warn!(
            agent = account.agent.cli_arg(),
            account = %account.name,
            error = %error,
            "cannot record a held login refresh in the registry"
        );
    }
}

// ---------------------------------------------------------------------------
// The in-process cache and single-flight
// ---------------------------------------------------------------------------

/// The current token pair of a held login, as the proxy injects it.
#[derive(Clone)]
pub struct HeldSnapshot {
    /// The stored login.
    pub payload: Arc<Value>,
    /// Incremented by every change of the cached login; an upstream `401`
    /// answered to an older generation needs no refresh.
    pub generation: u64,
}

impl std::fmt::Debug for HeldSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldSnapshot")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct SlotState {
    payload: Option<Arc<Value>>,
    refresh_token_sha: Option<String>,
    generation: u64,
    /// A transient failure and when the next attempt may be made.
    unavailable_until: Option<(Instant, HeldFailure)>,
    /// A permanent failure (until the login is replaced on disk).
    permanent: Option<HeldFailure>,
}

#[derive(Default)]
struct Slot {
    /// The single-flight: held for every refresh (and every disk sync).
    flight: tokio::sync::Mutex<()>,
    state: Mutex<SlotState>,
}

impl Slot {
    fn state(&self) -> std::sync::MutexGuard<'_, SlotState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The in-process side of held logins: a cache of each login's current token
/// pair, refreshed through [`refresh_held_login`] with one refresh in flight
/// per `(agent, account)`.
///
/// Requests use [`HeldLogins::current`]: the cached login when it is not due,
/// else the result of the refresh in flight (or of a new one). A transient
/// failure is answered for [`TRANSIENT_RETRY_INTERVAL`] without another
/// attempt; a permanent one until the login on disk changes
/// ([`HeldLogins::sync`]).
pub struct HeldLogins {
    endpoints: RefreshEndpoints,
    retry_interval: Duration,
    slots: Mutex<HashMap<(AgentSoftware, String), Arc<Slot>>>,
}

impl std::fmt::Debug for HeldLogins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldLogins")
            .field("retry_interval", &self.retry_interval)
            .finish_non_exhaustive()
    }
}

impl HeldLogins {
    /// A cache refreshing through `endpoints`.
    pub fn new(endpoints: RefreshEndpoints) -> Self {
        Self {
            endpoints,
            retry_interval: TRANSIENT_RETRY_INTERVAL,
            slots: Mutex::default(),
        }
    }

    /// Retry transient failures after `interval` instead of
    /// [`TRANSIENT_RETRY_INTERVAL`] (tests).
    pub fn with_retry_interval(mut self, interval: Duration) -> Self {
        self.retry_interval = interval;
        self
    }

    fn slot(&self, account: &Account) -> Arc<Slot> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry((account.agent, account.name.clone()))
            .or_default()
            .clone()
    }

    /// Bring the cache in line with the registry entry and the key file, as
    /// they are when a connection is opened: a login replaced on disk
    /// (`ah credentials reauth`, another process's refresh) replaces the
    /// cached one and clears its failures; a permanent failure recorded in
    /// the entry is answered. Skipped while a refresh is in flight, whose
    /// result is newer than anything read now.
    pub async fn sync(
        &self,
        config: &CredentialsConfig,
        account: &Account,
    ) -> Result<(), HeldFailure> {
        let slot = self.slot(account);
        if let Some(recorded) = HeldFailure::recorded(account) {
            slot.state().permanent = Some(recorded.clone());
            return Err(recorded);
        }
        let Ok(_flight) = slot.flight.try_lock() else {
            return Ok(());
        };
        if slot.state().permanent.is_some() {
            // `account` may predate the failure: a connection that read the
            // registry just before a refresh recorded its rejection. Clearing
            // the cached failure on that stale entry would present the
            // rejected token again (and misreport an interrupted refresh as
            // reuse), so the record on disk decides.
            if let Some(recorded) = recorded_failure_on_disk(config, account).await {
                slot.state().permanent = Some(recorded.clone());
                return Err(recorded);
            }
        }
        let Ok(stored) = read_account_credentials(config, account, None).await else {
            // Unreadable now: the next refresh reports it.
            return Ok(());
        };
        let Some(shape) = HeldLoginShape::of(account.agent, &stored) else {
            return Ok(());
        };
        let sha = shape.refresh_token(&stored).map(sha256_hex);
        let mut state = slot.state();
        if state.permanent.is_some() {
            // The entry no longer records a permanent failure: the login was
            // replaced (`ah credentials reauth` clears the record).
            state.permanent = None;
            state.unavailable_until = None;
        }
        if state.payload.is_some() && state.refresh_token_sha != sha {
            state.payload = Some(Arc::new(stored));
            state.refresh_token_sha = sha;
            state.generation += 1;
            state.unavailable_until = None;
        }
        Ok(())
    }

    /// The current login of `account`, refreshed first when it is due.
    pub async fn current(
        &self,
        config: &CredentialsConfig,
        account: &Account,
    ) -> Result<HeldSnapshot, HeldFailure> {
        let slot = self.slot(account);
        if let Some(snapshot) = Self::fresh(&slot, account)? {
            return Ok(snapshot);
        }
        let _flight = self.wait_flight(&slot).await?;
        // Another request may have refreshed while this one waited.
        if let Some(snapshot) = Self::fresh(&slot, account)? {
            return Ok(snapshot);
        }
        self.refresh_locked(config, account, &slot, false).await
    }

    /// An upstream `401` answered a request that carried `generation`
    /// (Q21): refresh, unless the login changed since (a refresh already
    /// replaced it) or is in a failure state. The `401` itself is passed to
    /// the agent by the caller, which never replays the request.
    pub async fn upstream_rejected(
        &self,
        config: &CredentialsConfig,
        account: &Account,
        generation: u64,
    ) {
        let slot = self.slot(account);
        let Ok(_flight) = self.wait_flight(&slot).await else {
            return;
        };
        {
            let state = slot.state();
            if state.generation != generation
                || state.permanent.is_some()
                || state
                    .unavailable_until
                    .as_ref()
                    .is_some_and(|(until, _)| Instant::now() < *until)
            {
                return;
            }
        }
        let _ = self.refresh_locked(config, account, &slot, true).await;
    }

    /// Run the recovery of `account`'s journal now, if it has one (at
    /// `serve-remote` start).
    pub async fn recover(&self, config: &CredentialsConfig, account: &Account) {
        if !matches!(read_journal(config, account).await, Ok(Some(_))) {
            return;
        }
        let slot = self.slot(account);
        if let Ok(_flight) = self.wait_flight(&slot).await {
            let _ = self.refresh_locked(config, account, &slot, false).await;
        };
    }

    /// Wait for the single-flight, at most as long as one refresh can take.
    async fn wait_flight<'a>(
        &self,
        slot: &'a Slot,
    ) -> Result<tokio::sync::MutexGuard<'a, ()>, HeldFailure> {
        let bound = crate::storage::CREDENTIAL_LOCK_WAIT + self.endpoints.exchange_timeout;
        tokio::time::timeout(bound, slot.flight.lock()).await.map_err(|_| {
            HeldFailure::RefreshUnavailable {
                retry_after: Duration::from_secs(1),
                reason: "a refresh is in progress".into(),
            }
        })
    }

    /// The cached login when it can be served without a refresh; the
    /// recorded failure when one is in force; `None` when a refresh is
    /// needed.
    fn fresh(slot: &Slot, account: &Account) -> Result<Option<HeldSnapshot>, HeldFailure> {
        let state = slot.state();
        if let Some(permanent) = &state.permanent {
            return Err(permanent.clone());
        }
        if let Some((until, failure)) = &state.unavailable_until {
            let now = Instant::now();
            if now < *until {
                let mut failure = failure.clone();
                if let HeldFailure::RefreshUnavailable { retry_after, .. } = &mut failure {
                    *retry_after = until.saturating_duration_since(now);
                }
                return Err(failure);
            }
            return Ok(None);
        }
        let Some(payload) = &state.payload else {
            return Ok(None);
        };
        let due = HeldLoginShape::of(account.agent, payload)
            .is_none_or(|shape| shape.refresh_due(payload, Utc::now()));
        Ok((!due).then(|| HeldSnapshot {
            payload: payload.clone(),
            generation: state.generation,
        }))
    }

    /// One [`refresh_held_login`] with the single-flight held, and the cache
    /// updated from its result.
    async fn refresh_locked(
        &self,
        config: &CredentialsConfig,
        account: &Account,
        slot: &Slot,
        force: bool,
    ) -> Result<HeldSnapshot, HeldFailure> {
        let expected = slot.state().refresh_token_sha.clone();
        let request = RefreshRequest {
            expected_refresh_token_sha256: expected,
            force,
        };
        let result = refresh_held_login(config, account, &self.endpoints, &request).await;
        let mut state = slot.state();
        match result {
            Ok(report) => {
                let sha = HeldLoginShape::of(account.agent, &report.payload)
                    .and_then(|shape| shape.refresh_token(&report.payload).map(sha256_hex));
                let changed = state.refresh_token_sha != sha || state.payload.is_none();
                state.payload = Some(Arc::new(report.payload));
                state.refresh_token_sha = sha;
                if changed {
                    state.generation += 1;
                }
                state.unavailable_until = None;
                state.permanent = None;
                let payload = state.payload.clone().unwrap_or_default();
                Ok(HeldSnapshot {
                    payload,
                    generation: state.generation,
                })
            }
            Err(failure) => {
                if failure.is_permanent() {
                    state.permanent = Some(failure.clone());
                    Err(failure)
                } else {
                    let failure = HeldFailure::RefreshUnavailable {
                        retry_after: self.retry_interval,
                        reason: failure.reason().to_string(),
                    };
                    state.unavailable_until =
                        Some((Instant::now() + self.retry_interval, failure.clone()));
                    Err(failure)
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "held_tests.rs"]
mod tests;
