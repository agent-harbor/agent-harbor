// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Upstream credential injection on the remote proxy
//! (`specs/Remote-LLM-Proxy.md` § The proxy service, "Upstream credentials").
//!
//! Devices hold only a proxy token; the remote proxy presents the real
//! provider credential upstream. For every forwarded request it:
//!
//! 1. drops every **account-bound** header the agent sent
//!    ([`crate::account_cache::ACCOUNT_BOUND_HEADERS`] plus `x-goog-api-key`)
//!    and every `key=` query parameter (Google's query-string API key), so a
//!    credential presented by the agent — the placeholder, or a real key an
//!    operator left in the agent's environment — is never forwarded;
//! 2. adds the headers of the account the device selected
//!    ([`UpstreamCredential`]), computed by the same mapping a local launch
//!    uses (`ah_credentials::provider_headers`).
//!
//! # Where credentials come from
//!
//! [`UpstreamCredentialSource`] resolves a device's [`AccountSelection`]
//! (agent, optional account name; it travels in the device's capture
//! session) to a credential. [`RegistryCredentialSource`] reads the proxy
//! host's own `ah-credentials` registry: the named account, else the host's
//! configured default account for the agent. There is no further fallback
//! (no "first account", no other agent's account), because a fallback would
//! present an account the device did not choose. The server's credential
//! vault is zero-knowledge and cannot supply plaintext, which is why the
//! proxy host's registry is the source (decision Q2 of the remote-proxy
//! milestones).
//!
//! # What is refused
//!
//! Every refusal is an [`InjectionError`] with a stable `code`, answered
//! before any upstream connection:
//!
//! - a credential that rotates on use (OAuth refresh-token logins, browser
//!   sessions) and that this host does not hold —
//!   `remote_proxy_rotating_credential_unsupported`. Presenting it from the
//!   proxy host as well as from the device that refreshes it would trip
//!   refresh-token reuse detection (RFC 9700 §4.14.2) and invalidate the
//!   token family (decision Q10);
//! - a login the vault's view (the store's `accounts.toml`) does not let
//!   this host serve (`specs/Vault-Account-Registry.md` § When the vault and
//!   the secrets disagree, Q76 per credential): a credential retired or
//!   removed, held by another device, handed over, of another identity than
//!   its account, or held here for the device's own agents
//!   (`serves = "device"`); and a login the vault records as held here whose
//!   secret is missing — `remote_proxy_held_credential_missing`;
//! - a held login that cannot be served now —
//!   `remote_proxy_held_credential_needs_login`, `..._reuse_detected`
//!   (`502`) or `..._refresh_unavailable` (`503` with `Retry-After`);
//! - an encrypted account (the service holds no passphrase), an inactive
//!   one, one that is missing, or a payload the mapping cannot present;
//! - a request to a provider host the credential does not belong to
//!   ([`UpstreamCredential::serves_host`]): an Anthropic key is never sent to
//!   an OpenAI host, even for an agent that talks to both. OpenCode's own
//!   key goes to OpenCode's gateway only ([`CredentialAudience`]);
//! - a request to an intercepted host no stored credential belongs to
//!   ([`has_injection_rule`]) — `remote_proxy_no_injection_rule`.
//!
//! # Held logins
//!
//! A Codex ChatGPT or `grok login` OIDC login whose registry entry carries a
//! holder record naming this host (`ah_credentials::held`) is the one
//! rotating credential the proxy serves (`specs/Remote-LLM-Proxy-Held-Logins.md`
//! § Planned Changes, Q17-Q27). This host is its only holder: the proxy
//! refreshes it itself, one refresh in flight per account, under the
//! credential-file lock and through the write-ahead refresh journal
//! ([`ah_credentials::held::HeldLogins`]). Its credential is looked up **per
//! request** from that cache, not once per connection, because a tunnel can
//! outlive an access token; an upstream `401` answered to the current access
//! token triggers a refresh before the `401` is passed on (Q21).
//!
//! # Google logins
//!
//! agy's Google-account login and Gemini CLI's "Sign in with Google" login
//! carry a refresh token, but Google's do not rotate, so they are served
//! without custody (decisions Q32 and Q48, [`ah_credentials::google_login`]):
//! the proxy refreshes the access token itself, keeps it in memory, and
//! presents it as `Authorization: Bearer` on the agent's own Cloud Code hosts
//! ([`google_login_hosts`]: agy's three frontends; Gemini CLI's Code Assist
//! host `cloudcode-pa.googleapis.com`, never the Gemini API host its API-key
//! accounts use) and for the user-info lookup on the identity host, looked up
//! per request like a held login's, with the same `401` rule. An agy login
//! of another `auth_method` (or a Gemini CLI credential of another `type`)
//! is `remote_proxy_unsupported_credential`.
//!
//! # Cursor accounts
//!
//! A Cursor API key is exchanged for an access token **on this host**
//! (decision Q45, [`ah_credentials::cursor_login`]): the token is kept in
//! memory, exchanged again when due or after a `401`, and presented on
//! `api2.cursor.sh` as `Authorization: Bearer`. The device's `cursor-agent`
//! runs with the remote-mode placeholder as its API key; its own exchange of
//! that placeholder is answered here with a placeholder token
//! (`ConnectionInjection::answer_cursor_exchange`) and never forwarded, so
//! no credential derived from the proxy host's key reaches the device. A
//! Cursor login's access token is presented as stored until it expires
//! (decision Q46); its refresh token is never presented.
//!
//! Credential values are never logged or formatted: [`UpstreamCredential`]
//! redacts them in `Debug`, and error messages carry account and agent names
//! only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_credentials::cursor_login::{CursorCredential, CursorExchanges, CursorFailure};
use ah_credentials::google_login::{GoogleFailure, GoogleLogin, GoogleLogins};
use ah_credentials::held::{
    HeldFailure, HeldLoginShape, HeldLogins, RefreshEndpoints, accounts_serving,
};
use ah_credentials::held_placeholder::PlaceholderDescriptor;
use ah_credentials::pool_admission::{HoldCause, PoolVerdict};
use ah_credentials::provider_headers::{
    AuthMode, ProviderKind, credential_info_from_stored, opencode_provider_key_info,
    provider_headers,
};
use ah_credentials::routing::ConfiguredAccount;
use ah_credentials::unspent_loss::RecordedStandings;
use ah_credentials::{
    Account, AccountRegistry, AccountStatus, CredentialKind, CredentialsConfig,
    NoPermittedAccountError,
};
use ah_domain_types::AgentSoftware;
use futures::future::BoxFuture;

use super::capture::{AccountEventLine, CaptureSession, CaptureSessionRequest, CaptureSessions};
use super::selection::{
    AccountLoad, BACKOFF_WITHOUT_RESET, BindingDecision, LimitBook, ObservationTime, OrderInputs,
    ResponseObservationContext, SelectionReason, SelectionSettings, candidate_order_admitted,
    candidate_order_explained, replay_bound,
};
use super::switch_coordinator::{PassOnCause, SwitchReason};
use crate::account_cache::ACCOUNT_BOUND_HEADERS;
use crate::mitm::{
    LocalAnswer, MitmCapture, ReplayDecision, ReplayHistory, UpstreamAttempt, UpstreamHeaders,
    UpstreamRefusal, UpstreamRequestHooks, UpstreamResponseContext,
};
use crate::rate_limit_wait::RateLimitWaitPolicy;
use crate::subscription_mode::ANTHROPIC_OAUTH_BETA_FEATURE;

/// Error code of a refused rotating credential (decision Q10).
pub const ROTATING_CREDENTIAL_UNSUPPORTED: &str = "remote_proxy_rotating_credential_unsupported";

/// Error code of a login the vault records as held by this host whose secret
/// is missing (`specs/Vault-Account-Registry.md` § When the vault and the
/// secrets disagree, Q76).
pub const HELD_CREDENTIAL_MISSING: &str = "remote_proxy_held_credential_missing";

/// [`InjectionError::BoundAccountLost`] of an account no longer in the
/// proxy host's registry.
pub const BOUND_ACCOUNT_REMOVED: &str = "was removed";

/// [`InjectionError::BoundAccountLost`] of an account that is not active.
pub const BOUND_ACCOUNT_INACTIVE: &str = "is not active";

/// Decision Q118 (`specs/Remote-LLM-Proxy-Account-Selection.md` § Which
/// account a session gets): the switch that moves an unnamed session off
/// its bound account when resolving that account failed with `error`, and
/// how [`InjectionError::BoundAccountLost`] describes the loss; `None` for
/// every other refusal, which stands.
fn lost_binding(error: &InjectionError) -> Option<(SwitchReason, &'static str)> {
    match error {
        InjectionError::AccountNotFound { .. } => {
            Some((SwitchReason::AccountRemoved, BOUND_ACCOUNT_REMOVED))
        }
        // Also an account whose credential another device now holds (a
        // metadata entry), and one an interrupted handover left inactive.
        InjectionError::AccountInactive { .. } => {
            Some((SwitchReason::AccountInactive, BOUND_ACCOUNT_INACTIVE))
        }
        _ => None,
    }
}

/// Headers the remote proxy never forwards from an agent: the account-bound
/// headers, plus Google's API-key header, which the local account rewrite
/// does not need to name because no local profile carries a Google key.
pub fn is_agent_credential_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("x-goog-api-key")
        || ACCOUNT_BOUND_HEADERS.iter().any(|bound| bound.eq_ignore_ascii_case(name))
}

/// Remove every `key=` query parameter (Google's query-string API key,
/// <https://ai.google.dev/gemini-api/docs/api-key>) from `url`. Returns
/// whether one was removed. The other parameters keep their order.
pub fn strip_query_credentials(url: &mut reqwest::Url) -> bool {
    if url.query().is_none() {
        return false;
    }
    let pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    let kept: Vec<&(String, String)> =
        pairs.iter().filter(|(name, _)| !name.eq_ignore_ascii_case("key")).collect();
    if kept.len() == pairs.len() {
        return false;
    }
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept.iter().map(|(n, v)| (n, v)));
    }
    true
}

/// The provider hosts a credential of `provider` may be presented to when
/// `agent` uses it: the provider family's API hosts that are also among the
/// agent's own production hosts. Empty when the remote proxy does not route
/// that provider for that agent.
pub fn injection_hosts(agent: AgentSoftware, provider: ProviderKind) -> Vec<&'static str> {
    let family: &[&str] = match provider {
        ProviderKind::Anthropic => &["api.anthropic.com"],
        // Grok's xAI key is presented through the OpenAI-compatible proxy
        // provider, but belongs to xAI's hosts, never OpenAI's.
        ProviderKind::OpenAi if agent == AgentSoftware::Grok => {
            &["api.x.ai", "cli-chat-proxy.grok.com"]
        }
        ProviderKind::OpenAi => &["api.openai.com", "chatgpt.com"],
        ProviderKind::Google => &["generativelanguage.googleapis.com"],
        ProviderKind::Cursor => &["api2.cursor.sh"],
        // A GitHub token goes to Copilot's API only (OpenCode's Copilot
        // login, a `copilot` account; decision Q55), never to
        // `api.github.com`.
        ProviderKind::GitHub => &[ah_domain_types::REMOTE_PROXY_GITHUB_COPILOT_HOST],
        ProviderKind::OpenRouter => &[],
        // The Amp account's key or OAuth access token goes to Amp's API only
        // (G6), never to `static.ampcode.com`. The thread gateway WebSocket
        // is on `ampcode.com` too, so its upgrade carries the credential.
        ProviderKind::Amp => &[ah_domain_types::REMOTE_PROXY_AMP_HOST],
    };
    let agent_hosts: BTreeSet<&str> = agent
        .provider_model()
        .production_redirect_hosts()
        .filter(|host| !host.forward_only)
        .map(|host| host.host)
        .collect();
    family.iter().copied().filter(|host| agent_hosts.contains(host)).collect()
}

/// OpenCode's hosted gateway: the only host OpenCode's own key
/// (`ah_credentials::provider_headers::opencode_own_key`) is presented to.
pub const OPENCODE_GATEWAY_HOST: &str = "opencode.ai";

/// The hosts a stored credential belongs to.
///
/// Usually a provider family's API hosts. OpenCode's own key is the one
/// credential whose header shape is a provider's (OpenAI-compatible
/// `Authorization: Bearer`, so the shared mapping files it under
/// [`ProviderKind::OpenAi`]) but whose owner is not: it belongs to OpenCode's
/// gateway and must never reach `api.openai.com`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialAudience {
    /// The API hosts of a provider family ([`injection_hosts`]).
    Provider(ProviderKind),
    /// OpenCode's gateway ([`OPENCODE_GATEWAY_HOST`]).
    OpenCodeGateway,
}

impl CredentialAudience {
    /// Every audience, for the host-coverage check ([`has_injection_rule`]).
    pub const ALL: [Self; 8] = [
        Self::Provider(ProviderKind::OpenAi),
        Self::Provider(ProviderKind::Anthropic),
        Self::Provider(ProviderKind::Google),
        Self::Provider(ProviderKind::GitHub),
        Self::Provider(ProviderKind::Cursor),
        Self::Provider(ProviderKind::OpenRouter),
        Self::Provider(ProviderKind::Amp),
        Self::OpenCodeGateway,
    ];

    /// The audience of a stored payload that the shared mapping read as a
    /// `provider` credential for `agent`: OpenCode's gateway when an OpenCode
    /// account stores no provider key (the mapping then fell through to
    /// OpenCode's own key), else the provider.
    pub fn of_stored(
        agent: AgentSoftware,
        provider: ProviderKind,
        payload: &serde_json::Value,
    ) -> Self {
        if agent == AgentSoftware::Opencode && opencode_provider_key_info(payload).is_none() {
            Self::OpenCodeGateway
        } else {
            Self::Provider(provider)
        }
    }

    /// The hosts a credential of this audience may be presented to when
    /// `agent` uses it; empty when the remote proxy routes none of them for
    /// that agent.
    pub fn hosts(self, agent: AgentSoftware) -> Vec<&'static str> {
        match self {
            Self::Provider(provider) => injection_hosts(agent, provider),
            Self::OpenCodeGateway => agent
                .provider_model()
                .production_redirect_hosts()
                .filter(|host| !host.forward_only && host.host == OPENCODE_GATEWAY_HOST)
                .map(|host| host.host)
                .collect(),
        }
    }
}

/// Whether any stored credential can be injected for `host`: the credential
/// of some agent whose accounts the registry can hold
/// ([`AgentSoftware::credential_capable_variants`]) belongs to it, for some
/// audience.
///
/// An intercepted host without an injection rule is refused with
/// `remote_proxy_no_injection_rule` before any upstream connection: the proxy
/// has nothing to present there, and it never forwards the agent's own
/// credential instead. OpenCode's gateway (`opencode.ai`) has the rule of
/// OpenCode's own key ([`CredentialAudience::OpenCodeGateway`]) since
/// OpenCode accounts are storable (G5), and Copilot's API that of
/// OpenCode's Copilot login. The Cloud Code hosts have the rule of agy's and
/// Gemini CLI's Google logins ([`google_login_hosts`], decisions Q32 and
/// Q48). The rule set follows the registry.
pub fn has_injection_rule(host: &str) -> bool {
    let host = crate::mitm::normalize_host(host);
    [AgentSoftware::AntiGravity, AgentSoftware::Gemini]
        .iter()
        .any(|agent| google_login_hosts(*agent).contains(&host.as_str()))
        || AgentSoftware::credential_capable_variants().iter().any(|agent| {
            CredentialAudience::ALL
                .iter()
                .any(|audience| audience.hosts(*agent).contains(&host.as_str()))
        })
        || endpoint_key_hosts().contains(&host.as_str())
}

/// Which account a device wants its requests presented as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountSelection {
    /// The agent the account belongs to.
    pub agent: AgentSoftware,
    /// The account name; `None` selects the proxy host's default for the
    /// agent.
    pub account: Option<String>,
}

/// A resolved upstream credential: the account's provider headers and the
/// hosts they may be presented to. `Debug` redacts the header values.
///
/// The credential of a held login is bound to the in-process cache of held
/// logins: [`UpstreamCredential::for_request`] looks its current access token
/// up for every request.
#[derive(Clone)]
pub struct UpstreamCredential {
    account_name: String,
    agent: AgentSoftware,
    provider: ProviderKind,
    auth_mode: AuthMode,
    headers: Vec<(String, String)>,
    hosts: Vec<&'static str>,
    /// For a login the proxy refreshes (held, or a Google login), how its
    /// current token is looked up per request.
    refreshed: Option<Refreshed>,
    /// For a login the proxy refreshes, and for an OpenCode key or Copilot
    /// login, the non-secret shape the device's placeholder login is written
    /// from.
    placeholder: Option<PlaceholderDescriptor>,
    /// OpenCode's gateway key: presented in whichever credential header the
    /// request carries ([`UpstreamCredential::apply`]), because OpenCode's
    /// gateway serves the OpenAI-compatible, Anthropic and Gemini protocols
    /// on one host, each with its own header.
    mirror_request_header: bool,
    /// For a Google login, the scopes Google granted it as its last refresh
    /// answer named them ([`ah_credentials::google_login::GoogleAccess::granted_scopes`]).
    google_scopes: Option<String>,
}

/// The credential headers OpenCode's gateway takes, in the protocols that
/// use them: `authorization` (`Bearer`; `chat/completions`, `responses`),
/// `x-api-key` (`messages`, the Anthropic SDK) and `x-goog-api-key` (Gemini
/// models).
const GATEWAY_KEY_HEADERS: [&str; 3] = ["authorization", "x-api-key", "x-goog-api-key"];

/// The cache a refreshed login's current token comes from.
#[derive(Clone)]
enum Refreshed {
    /// A rotating login this host holds.
    Held(Arc<HeldBinding>),
    /// A Google login served without custody.
    Google(Arc<GoogleBinding>),
    /// A Cursor API key, exchanged on this host (decision Q45).
    Cursor(Arc<CursorBinding>),
}

impl std::fmt::Debug for UpstreamCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamCredential")
            .field("account_name", &self.account_name)
            .field("agent", &self.agent)
            .field("provider", &self.provider)
            .field("auth_mode", &self.auth_mode)
            .field("header_names", &self.header_names())
            .field("hosts", &self.hosts)
            .field(
                "refreshed",
                &match &self.refreshed {
                    None => "no",
                    Some(Refreshed::Held(_)) => "held",
                    Some(Refreshed::Google(_)) => "google",
                    Some(Refreshed::Cursor(_)) => "cursor",
                },
            )
            .finish()
    }
}

/// A held login's account and the cache it is refreshed through.
struct HeldBinding {
    logins: Arc<HeldLogins>,
    config: CredentialsConfig,
    account: Account,
}

impl HeldBinding {
    /// The login's current credential (refreshed first when due) and its
    /// generation.
    async fn current(self: &Arc<Self>) -> Result<(UpstreamCredential, u64), InjectionError> {
        let snapshot = self
            .logins
            .current(&self.config, &self.account)
            .await
            .map_err(|failure| InjectionError::held(&self.account, &failure))?;
        let mut credential = credential_from_payload(&self.account, &snapshot.payload)?;
        credential.refreshed = Some(Refreshed::Held(self.clone()));
        credential.placeholder = HeldLoginShape::of(self.account.agent, &snapshot.payload)
            .map(|shape| PlaceholderDescriptor::of_held(&shape, &snapshot.payload));
        Ok((credential, snapshot.generation))
    }
}

/// A Google login's account and the cache its access token is refreshed
/// through.
struct GoogleBinding {
    logins: Arc<GoogleLogins>,
    account: String,
    login: GoogleLogin,
}

impl GoogleBinding {
    /// The login's current credential (refreshed first when due) and its
    /// generation.
    async fn current(self: &Arc<Self>) -> Result<(UpstreamCredential, u64), InjectionError> {
        let access = self.logins.current(&self.account, &self.login).await.map_err(|failure| {
            InjectionError::google(self.login.agent(), &self.account, &failure)
        })?;
        let agent = self.login.agent();
        let mut credential = google_credential(&self.account, agent, &access.access_token)?;
        credential.google_scopes = access.granted_scopes.clone();
        credential.refreshed = Some(Refreshed::Google(self.clone()));
        credential.placeholder = PlaceholderDescriptor::google_login(agent);
        Ok((credential, access.generation))
    }
}

/// A Cursor API key's account and the cache its exchanged access token is
/// kept in (decision Q45). `Debug` is not derived: the key is a secret.
struct CursorBinding {
    exchanges: Arc<CursorExchanges>,
    account: String,
    agent: AgentSoftware,
    api_key: String,
}

impl CursorBinding {
    /// The key's current access token (exchanged first when due) as a
    /// credential, and its generation.
    async fn current(self: &Arc<Self>) -> Result<(UpstreamCredential, u64), InjectionError> {
        let access = self
            .exchanges
            .current(&self.account, &self.api_key)
            .await
            .map_err(|failure| InjectionError::cursor(&self.account, &failure))?;
        let mut credential = cursor_credential(&self.account, self.agent, &access.access_token)?;
        credential.refreshed = Some(Refreshed::Cursor(self.clone()));
        Ok((credential, access.generation))
    }
}

/// The upstream credential of a Cursor access token (an exchanged one, or a
/// login's): `Authorization: Bearer` on Cursor's API host.
fn cursor_credential(
    account: &str,
    agent: AgentSoftware,
    access_token: &str,
) -> Result<UpstreamCredential, InjectionError> {
    UpstreamCredential::new(
        account,
        agent,
        ProviderKind::Cursor,
        &ah_credentials::provider_headers::CredentialInfo::bearer_token(access_token.to_string()),
    )
}

/// Whether a request is `cursor-agent`'s API-key exchange
/// (`POST api2.cursor.sh/auth/exchange_user_api_key`), which the proxy
/// answers itself for a Cursor session (decision Q45).
fn is_cursor_exchange(origin_host: &str, method: &str, path: &str) -> bool {
    crate::mitm::normalize_host(origin_host) == ah_credentials::cursor_login::CURSOR_API_HOST
        && method.eq_ignore_ascii_case("POST")
        && path == ah_credentials::cursor_login::EXCHANGE_PATH
}

/// Error code: a device's `cursor-agent` exchanged an API key other than the
/// remote-mode placeholder. Nothing is forwarded: a real key on a device is
/// a copy remote mode should have removed.
pub const DEVICE_API_KEY_REFUSED: &str = "remote_proxy_device_api_key_refused";

/// The hosts an agy Google access token is presented to: agy's own Cloud
/// Code frontends and its cloud Remote Agents host `aicode.googleapis.com`
/// (its backend-serviced production hosts; RLP-AREQ9), and agy's
/// identity host ([`ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS`]) for the
/// identity requests [`is_identity_request`] admits, never another Google
/// API.
pub fn agy_google_hosts() -> Vec<&'static str> {
    google_login_hosts(AgentSoftware::AntiGravity)
}

/// Gemini CLI's Code Assist host, where its Google login's requests go
/// (`CODE_ASSIST_ENDPOINT` of `packages/core/src/code_assist/server.ts`).
/// Its other production host, `generativelanguage.googleapis.com`, is the
/// Gemini API its API-key accounts use; the Google login's token is never
/// presented there.
const GEMINI_CODE_ASSIST_HOST: &str = "cloudcode-pa.googleapis.com";

/// The hosts the Google access token of `agent`'s login is presented to:
/// the agent's Cloud Code hosts (agy's backend-serviced production hosts;
/// Gemini CLI's [`GEMINI_CODE_ASSIST_HOST`]) and the identity host
/// ([`ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS`]) for the identity
/// requests [`is_identity_request`] admits, never another Google API. Empty
/// for an agent without a Google login.
pub fn google_login_hosts(agent: AgentSoftware) -> Vec<&'static str> {
    let cloud_code = agent
        .provider_model()
        .production_redirect_hosts()
        .filter(|host| !host.forward_only)
        .map(|host| host.host);
    match agent {
        AgentSoftware::AntiGravity => {
            cloud_code.chain(ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS).collect()
        }
        AgentSoftware::Gemini => cloud_code
            .filter(|host| *host == GEMINI_CODE_ASSIST_HOST)
            .chain(ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS)
            .collect(),
        _ => Vec::new(),
    }
}

/// Error code: `[credentials.interventions] substitution = "recorded"` and
/// the session's agent version records no intervention.
pub const INTERVENTION_NOT_RECORDED: &str = "remote_proxy_intervention_not_recorded";

/// Error code: `[credentials.interventions] borrowed-logins = false` and the
/// account is another agent's held login.
pub const BORROWED_LOGIN_DISABLED: &str = "remote_proxy_borrowed_login_disabled";

/// Error code: `[credentials.interventions] answer-auth = false` and the
/// account needs the proxy's answers to the agent's auth requests.
pub const AUTH_ANSWERS_DISABLED: &str = "remote_proxy_auth_answers_disabled";

/// Error code: a request to an identity host
/// ([`ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS`]) that is not an identity
/// lookup. Nothing is forwarded: the host serves every Google API, and the
/// login's token is presented there for the user's identity only.
pub const IDENTITY_PATH_REFUSED: &str = "remote_proxy_identity_path_refused";

/// Whether a request to an identity host is the identity lookup the proxy
/// forwards: `GET` of Google's OAuth 2.0 user info (`/oauth2/v2/userinfo`,
/// which agy 1.4.5 calls before it starts, or `/oauth2/v3/userinfo`), with
/// any query.
pub fn is_identity_request(method: &str, target: &str) -> bool {
    let path = target.split(['?', '#']).next().unwrap_or("");
    method.eq_ignore_ascii_case("GET")
        && matches!(path, "/oauth2/v2/userinfo" | "/oauth2/v3/userinfo")
}

/// The path and the query of a request target (origin-form, or absolute-form
/// as a proxy request may carry it), as URL parsing resolves them.
fn split_target(target: &str) -> (String, Option<String>) {
    match reqwest::Url::parse("https://target.invalid/").and_then(|base| base.join(target)) {
        Ok(url) => (url.path().to_string(), url.query().map(str::to_string)),
        Err(_) => (
            target.split(['?', '#']).next().unwrap_or("").to_string(),
            None,
        ),
    }
}

/// Whether `host` is an identity host.
fn is_identity_host(host: &str) -> bool {
    let host = crate::mitm::normalize_host(host);
    ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS.contains(&host.as_str())
}

/// The upstream credential of a Google access token of `agent`'s login:
/// `Authorization: Bearer`, for [`google_login_hosts`].
fn google_credential(
    account: &str,
    agent: AgentSoftware,
    access_token: &str,
) -> Result<UpstreamCredential, InjectionError> {
    let hosts = google_login_hosts(agent);
    if hosts.is_empty() {
        return Err(InjectionError::ProviderNotRouted {
            account: account.to_string(),
            provider: ProviderKind::Google.name(),
        });
    }
    Ok(UpstreamCredential {
        account_name: account.to_string(),
        agent,
        provider: ProviderKind::Google,
        auth_mode: AuthMode::OAuthSubscription,
        headers: vec![(
            "authorization".to_string(),
            format!("Bearer {access_token}"),
        )],
        hosts,
        refreshed: None,
        placeholder: None,
        mirror_request_header: false,
        google_scopes: None,
    })
}

impl UpstreamCredential {
    /// Build a credential for `account_name` from its provider mapping.
    /// Fails when the remote proxy routes none of the provider's hosts for
    /// the agent.
    pub fn new(
        account_name: impl Into<String>,
        agent: AgentSoftware,
        provider: ProviderKind,
        credential: &ah_credentials::provider_headers::CredentialInfo,
    ) -> Result<Self, InjectionError> {
        Self::for_audience(
            account_name,
            agent,
            provider,
            CredentialAudience::Provider(provider),
            credential,
        )
    }

    /// Build a credential whose headers follow `provider`'s mapping and
    /// which is presented to `audience`'s hosts only. Fails when the remote
    /// proxy routes none of them for the agent.
    pub fn for_audience(
        account_name: impl Into<String>,
        agent: AgentSoftware,
        provider: ProviderKind,
        audience: CredentialAudience,
        credential: &ah_credentials::provider_headers::CredentialInfo,
    ) -> Result<Self, InjectionError> {
        let account_name = account_name.into();
        let hosts = audience.hosts(agent);
        if hosts.is_empty() {
            return Err(InjectionError::ProviderNotRouted {
                account: account_name,
                provider: provider.name(),
            });
        }
        let mut headers: Vec<(String, String)> =
            provider_headers(provider.name(), credential).into_iter().collect();
        headers.sort();
        Ok(Self {
            account_name,
            agent,
            provider,
            auth_mode: credential.auth_mode,
            headers,
            hosts,
            refreshed: None,
            placeholder: None,
            mirror_request_header: audience == CredentialAudience::OpenCodeGateway,
            google_scopes: None,
        })
    }

    /// Whether serving this credential needs the proxy to answer the
    /// agent's own auth requests: a login the proxy refreshes for the
    /// device (held or Google, whose placeholder names its token host) or a
    /// Cursor account (its key exchange is answered for the device).
    pub fn needs_auth_answers(&self) -> bool {
        self.refreshed.is_some() || self.provider == ProviderKind::Cursor
    }

    /// Whether this is the credential of a login this host holds.
    pub fn is_held(&self) -> bool {
        matches!(self.refreshed, Some(Refreshed::Held(_)))
    }

    /// For a login the proxy refreshes (one this host holds, or a Google
    /// login), the non-secret shape of the placeholder login a device's
    /// agent runs with (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's
    /// agent sees; § Google OAuth logins (agy)).
    pub fn placeholder(&self) -> Option<&PlaceholderDescriptor> {
        self.placeholder.as_ref()
    }

    /// The credential to present for one request, and for a held login the
    /// generation of the token pair it carries: a held login's current
    /// access token (refreshed first when due), else this credential.
    pub async fn for_request(&self) -> Result<(UpstreamCredential, Option<u64>), InjectionError> {
        let (credential, generation) = match &self.refreshed {
            Some(Refreshed::Held(binding)) => binding.current().await?,
            Some(Refreshed::Google(binding)) => binding.current().await?,
            Some(Refreshed::Cursor(binding)) => binding.current().await?,
            None => return Ok((self.clone(), None)),
        };
        Ok((credential, Some(generation)))
    }

    /// An upstream answer with `status` was given to a request this
    /// credential presented at `generation`: a `401` to a held login's
    /// current access token refreshes the login (Q21) before returning.
    pub async fn observe_status(&self, status: u16, generation: Option<u64>) {
        let (401, Some(generation)) = (status, generation) else {
            return;
        };
        match &self.refreshed {
            Some(Refreshed::Held(binding)) => {
                tracing::info!(
                    agent = binding.account.agent.cli_arg(),
                    account = %binding.account.name,
                    "upstream answered 401 to a held login; refreshing it before passing the 401 on"
                );
                binding
                    .logins
                    .upstream_rejected(&binding.config, &binding.account, generation)
                    .await;
            }
            Some(Refreshed::Google(binding)) => {
                tracing::info!(
                    agent = binding.login.agent().cli_arg(),
                    account = %binding.account,
                    "upstream answered 401 to a Google login; refreshing it before passing the \
                     401 on"
                );
                binding
                    .logins
                    .upstream_rejected(&binding.account, &binding.login, generation)
                    .await;
            }
            Some(Refreshed::Cursor(binding)) => {
                tracing::info!(
                    agent = binding.agent.cli_arg(),
                    account = %binding.account,
                    "upstream answered 401 to an exchanged Cursor token; exchanging the API key \
                     again before passing the 401 on"
                );
                binding
                    .exchanges
                    .upstream_rejected(&binding.account, &binding.api_key, generation)
                    .await;
            }
            None => {}
        }
    }

    /// The refusal of a request to `host` that this Google login's granted
    /// scopes cannot serve: agy's Remote Agents host needs
    /// [`ah_credentials::google_login::AGY_AICODE_SCOPE`] (RLP-AREQ9). `None`
    /// when the scopes are unknown (no refresh has named them yet) or
    /// suffice; Google then decides.
    pub fn missing_google_scope(&self, host: &str) -> Option<InjectionError> {
        use ah_credentials::google_login::AGY_AICODE_SCOPE;
        let granted = self.google_scopes.as_deref()?;
        let host = crate::mitm::normalize_host(host);
        if host != ah_domain_types::REMOTE_PROXY_AGY_AICODE_HOST
            || granted.split_whitespace().any(|scope| scope == AGY_AICODE_SCOPE)
        {
            return None;
        }
        Some(InjectionError::GoogleScopeMissing {
            account: self.account_name.clone(),
            message: ah_credentials::google_login::scope_missing_message(
                self.agent,
                &self.account_name,
                AGY_AICODE_SCOPE,
            ),
        })
    }

    /// The registry account the credential belongs to.
    pub fn account_name(&self) -> &str {
        &self.account_name
    }

    /// The agent the account belongs to.
    pub fn agent(&self) -> AgentSoftware {
        self.agent
    }

    /// The provider family the credential is presented to.
    pub fn provider(&self) -> ProviderKind {
        self.provider
    }

    /// Names of the headers the credential is presented in.
    pub fn header_names(&self) -> Vec<&str> {
        self.headers.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// Whether the credential may be presented to `host`.
    pub fn serves_host(&self, host: &str) -> bool {
        let host = crate::mitm::normalize_host(host);
        self.hosts.iter().any(|served| *served == host)
    }

    /// The headers to send upstream in place of the agent's `headers`: the
    /// agent's headers without any credential, plus this credential's.
    ///
    /// A Claude subscription token also needs Anthropic's OAuth beta feature
    /// (`llm_api_proxy::subscription_mode`), which an agent configured with a
    /// placeholder API key did not send; it is merged into the agent's
    /// `anthropic-beta` list.
    ///
    /// OpenCode's gateway key is presented in each of the gateway's
    /// credential headers the request carried, with the shape of that header
    /// (`authorization: Bearer <key>`, `x-api-key: <key>`,
    /// `x-goog-api-key: <key>`), and as `Bearer` when it carried none.
    pub fn apply(&self, headers: &[(String, String)]) -> Vec<(String, String)> {
        let anthropic_oauth = self.provider == ProviderKind::Anthropic
            && self.auth_mode == AuthMode::OAuthSubscription;
        let mut beta_features: Vec<String> = Vec::new();
        let mut forwarded: Vec<(String, String)> = Vec::with_capacity(headers.len() + 2);
        let mut carried: Vec<&'static str> = Vec::new();
        for (name, value) in headers {
            if is_agent_credential_header(name) {
                if let Some(gateway_header) =
                    GATEWAY_KEY_HEADERS.iter().find(|header| header.eq_ignore_ascii_case(name))
                {
                    if !carried.contains(gateway_header) {
                        carried.push(gateway_header);
                    }
                }
                continue;
            }
            if anthropic_oauth && name.eq_ignore_ascii_case("anthropic-beta") {
                beta_features.extend(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|feature| !feature.is_empty())
                        .map(str::to_string),
                );
                continue;
            }
            forwarded.push((name.clone(), value.clone()));
        }
        if anthropic_oauth {
            if !beta_features.iter().any(|feature| feature == ANTHROPIC_OAUTH_BETA_FEATURE) {
                beta_features.push(ANTHROPIC_OAUTH_BETA_FEATURE.to_string());
            }
            forwarded.push(("anthropic-beta".to_string(), beta_features.join(",")));
        }
        if self.mirror_request_header {
            forwarded.extend(self.gateway_headers(&carried));
        } else {
            forwarded.extend(self.headers.iter().cloned());
        }
        forwarded
    }

    /// OpenCode's gateway key in each header of `carried` (the gateway's
    /// credential headers the request carried), else as `Bearer`.
    fn gateway_headers(&self, carried: &[&'static str]) -> Vec<(String, String)> {
        let key = self
            .headers
            .iter()
            .find(|(name, _)| name == "authorization")
            .and_then(|(_, value)| value.strip_prefix("Bearer "))
            .unwrap_or_default();
        let carried = if carried.is_empty() {
            &["authorization"][..]
        } else {
            carried
        };
        carried
            .iter()
            .map(|header| {
                let value = if *header == "authorization" {
                    format!("Bearer {key}")
                } else {
                    key.to_string()
                };
                (header.to_string(), value)
            })
            .collect()
    }
}

/// Why a device's requests cannot be given an upstream credential. The
/// message names accounts and agents only, never credential material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InjectionError {
    /// No account was named and the proxy host has no default for the agent.
    #[error("no account selected for {agent} and the proxy host has no default account for it")]
    NoAccount {
        /// The agent's CLI name.
        agent: String,
    },
    /// The named (or default) account is not in the proxy host's registry.
    #[error("the proxy host has no {agent} account named {account:?}")]
    AccountNotFound {
        /// The agent's CLI name.
        agent: String,
        /// The account name.
        account: String,
    },
    /// The account is not active.
    #[error("the proxy host's account {account:?} is not active")]
    AccountInactive {
        /// The account name.
        account: String,
    },
    /// The account an unnamed session was bound to is gone from the proxy
    /// host's registry ([`Self::AccountNotFound`]) or not active
    /// ([`Self::AccountInactive`]), and no other account the session may use
    /// can serve it (decision Q118). Answered as `remote_proxy_no_account`,
    /// naming the account the session lost.
    #[error(
        "the session's {agent} account {account:?} {lost} on the proxy host, and no other \
         account the session may use can serve it"
    )]
    BoundAccountLost {
        /// The session's agent's CLI name.
        agent: String,
        /// The account the session was bound to.
        account: String,
        /// What happened to it: [`BOUND_ACCOUNT_REMOVED`] or
        /// [`BOUND_ACCOUNT_INACTIVE`].
        lost: &'static str,
    },
    /// The account's credential is encrypted; the service has no passphrase.
    #[error("the proxy host's account {account:?} is encrypted and the proxy cannot unlock it")]
    AccountLocked {
        /// The account name.
        account: String,
    },
    /// The credential rotates on use and this host does not hold it
    /// (decision Q10).
    #[error(
        "the proxy host's account {account:?} holds a credential that rotates on use and that \
         this host does not hold; the remote proxy serves static API keys, long-lived issued \
         tokens, and the Codex ChatGPT and grok logins this host holds"
    )]
    RotatingCredentialUnsupported {
        /// The account name.
        account: String,
    },
    /// The vault records the login as held by this host, but its secret is
    /// missing here (Q76): not served, never reassigned automatically.
    #[error(
        "the proxy host's account {account:?} is held by this host, but its secret is missing \
         there; sign in again on the proxy host (`ah credentials reauth`), or hand a login over \
         to it"
    )]
    HeldCredentialMissing {
        /// The account name.
        account: String,
    },
    /// The stored payload has no credential the proxy can present.
    #[error(
        "the proxy host's account {account:?} has no credential the proxy can present{}",
        unsupported_detail(.held.as_deref())
    )]
    UnsupportedCredential {
        /// The account name.
        account: String,
        /// What the account holds that is not served, when it is known: the
        /// credential's kind, never a value (OpenCode's member ids,
        /// [`ah_credentials::provider_headers::describe_unserved_opencode_credential`]).
        held: Option<String>,
    },
    /// The remote proxy routes none of the provider's hosts for the agent.
    #[error("the remote proxy routes no {provider} host for account {account:?}")]
    ProviderNotRouted {
        /// The account name.
        account: String,
        /// The provider family name.
        provider: &'static str,
    },
    /// The request's host is not one the credential belongs to.
    #[error("account {account:?} is not presented to {host}")]
    HostNotServed {
        /// The account name.
        account: String,
        /// The requested host.
        host: String,
    },
    /// The registry or the credential file cannot be read.
    #[error("the proxy host's credential store cannot be read")]
    CredentialStoreUnavailable,
    /// No stored credential of any agent belongs to the requested host, so
    /// the proxy has nothing to present there ([`has_injection_rule`]).
    #[error("the remote proxy has no credential injection rule for {host}")]
    NoInjectionRule {
        /// The requested host.
        host: String,
    },
    /// A held login's refresh was rejected; a new login is needed on the
    /// proxy host.
    #[error("{message}")]
    HeldNeedsLogin {
        /// The account name.
        account: String,
        /// Names the agent, the account, the reason and the fix.
        message: String,
    },
    /// The provider reported refresh-token reuse for a held login.
    #[error("{message}")]
    HeldReuseDetected {
        /// The account name.
        account: String,
        /// Names the agent, the account and the fix.
        message: String,
    },
    /// The provider refused this host as an untrusted device of a held
    /// login's account. Not an expired login: a new login does not repair it.
    #[error("{message}")]
    HeldTrustedDeviceRequired {
        /// The account name.
        account: String,
        /// Names the agent, the account and the refusal.
        message: String,
    },
    /// A held login cannot be refreshed now; retry later.
    #[error("{message}")]
    HeldRefreshUnavailable {
        /// The account name.
        account: String,
        /// Seconds until the next attempt.
        retry_after_secs: u64,
        /// Names the agent, the account and the reason.
        message: String,
    },
    /// Google rejected the refresh of a Google login (decision Q32).
    #[error("{message}")]
    GoogleNeedsLogin {
        /// The account name.
        account: String,
        /// Names the account, the reason and the fix.
        message: String,
    },
    /// A Google login's granted scopes lack one the requested host needs
    /// (agy's Remote Agents need `auth/aicode`; RLP-AREQ9). The login keeps
    /// serving its other hosts.
    #[error("{message}")]
    GoogleScopeMissing {
        /// The account name.
        account: String,
        /// Names the account, the scope and the fix.
        message: String,
    },
    /// A Google login cannot be refreshed now; retry later.
    #[error("{message}")]
    GoogleRefreshUnavailable {
        /// The account name.
        account: String,
        /// Seconds until the next attempt.
        retry_after_secs: u64,
        /// Names the account and the reason.
        message: String,
    },
    /// Cursor refused the proxy host's API key at the exchange (decision
    /// Q45).
    #[error("{message}")]
    CursorKeyRejected {
        /// The account name.
        account: String,
        /// Names the account, the reason and the fix.
        message: String,
    },
    /// A Cursor API key cannot be exchanged now; retry later.
    #[error("{message}")]
    CursorExchangeUnavailable {
        /// The account name.
        account: String,
        /// Seconds until the next attempt.
        retry_after_secs: u64,
        /// Names the account and the reason.
        message: String,
    },
    /// A Cursor login's access token has expired (decision Q46).
    #[error("{message}")]
    CursorLoginExpired {
        /// The account name.
        account: String,
        /// Names the account and the fix.
        message: String,
    },
    /// `[credentials.interventions] substitution = "recorded"`, and the
    /// session's agent version records no source study or blessing (ACS-M2
    /// of `specs/3rd-Party-Agents/Credential-Switching.md`).
    #[error(
        "the proxy host substitutes credentials only for agent versions with a recorded source \
         study or blessing, and {agent} {version} has none"
    )]
    InterventionNotRecorded {
        /// The agent's CLI name.
        agent: String,
        /// The version its credential shim reported, or `(unknown version)`.
        version: String,
    },
    /// `[credentials.interventions] borrowed-logins = false`, and the
    /// account is another agent's held login (a Codex or grok login for an
    /// OpenCode or Goose session, decisions Q39 and Q57).
    #[error(
        "the proxy host's account {account:?} is a held {owner} login, which this host's \
         configuration does not lend to {agent} sessions (borrowed-logins = false)"
    )]
    BorrowedLoginDisabled {
        /// The account name.
        account: String,
        /// The account's own agent.
        owner: String,
        /// The session's agent.
        agent: String,
    },
    /// `[credentials.interventions] answer-auth = false`, and the account
    /// needs the proxy to answer the agent's auth requests (a held login, a
    /// Google login, a Cursor account).
    #[error(
        "the proxy host's account {account:?} needs the proxy to answer the agent's own auth \
         requests, which this host's configuration turns off (answer-auth = false)"
    )]
    AuthAnswersDisabled {
        /// The account name.
        account: String,
    },
    /// No account passes the five-hour admission gate for a non-interactive
    /// opening (`specs/Remote-LLM-Proxy-Account-Selection.md` step 4,
    /// `specs/Credentials-Management.md` § Five-hour admission): answered
    /// `409 remote_proxy_admission_deferred` with `retry_after_ms` and
    /// `cause`, which the device's scheduler treats as `Wait`.
    #[error(
        "no {agent} account of the proxy host can take another session without hitting its \
         five-hour limit; retry in {retry_after_ms} ms"
    )]
    AdmissionDeferred {
        /// The agent's CLI name.
        agent: String,
        /// When an account would admit the session, milliseconds from now.
        retry_after_ms: u64,
        /// Why (`five_hour_admission`).
        cause: &'static str,
    },
    /// The session's repository LLM policy permits no account of the proxy
    /// host for the agent, or not the named one (decision Q36). The message
    /// starts with `disjoint-repository-llm-policy` and names the governed
    /// repositories and the refused accounts.
    #[error("{message}")]
    PolicyRefused {
        /// The diagnosis.
        message: String,
    },
}

impl InjectionError {
    /// The refusal of a held login that cannot be served
    /// (`specs/Remote-LLM-Proxy-Held-Logins.md` § Failure behaviour of held logins).
    pub fn held(account: &Account, failure: &HeldFailure) -> Self {
        let message = failure.message(account.agent, &account.name);
        let account = account.name.clone();
        match failure {
            HeldFailure::NeedsLogin { .. } => Self::HeldNeedsLogin { account, message },
            HeldFailure::ReuseDetected => Self::HeldReuseDetected { account, message },
            HeldFailure::TrustedDeviceRequired { .. } => {
                Self::HeldTrustedDeviceRequired { account, message }
            }
            HeldFailure::RefreshUnavailable { retry_after, .. } => Self::HeldRefreshUnavailable {
                account,
                // Rounded up: an agent that retries at once is refused again.
                retry_after_secs: retry_after.as_secs() + u64::from(retry_after.subsec_nanos() > 0),
                message,
            },
        }
    }

    /// The refusal of a Google login that cannot be served
    /// (`specs/Remote-LLM-Proxy-Google-Logins.md` § Google OAuth logins (agy)).
    pub fn google(agent: AgentSoftware, account: &str, failure: &GoogleFailure) -> Self {
        let message = failure.message(agent, account);
        let account = account.to_string();
        match failure {
            GoogleFailure::NeedsLogin { .. } => Self::GoogleNeedsLogin { account, message },
            GoogleFailure::RefreshUnavailable { retry_after, .. } => {
                Self::GoogleRefreshUnavailable {
                    account,
                    // Rounded up: an agent that retries at once is refused again.
                    retry_after_secs: retry_after.as_secs()
                        + u64::from(retry_after.subsec_nanos() > 0),
                    message,
                }
            }
        }
    }

    /// The refusal of a Cursor account that cannot be served
    /// (`specs/Remote-LLM-Proxy-Cursor.md` § Failures).
    pub fn cursor(account: &str, failure: &CursorFailure) -> Self {
        let message = failure.message(account);
        let account = account.to_string();
        match failure {
            CursorFailure::KeyRejected { .. } => Self::CursorKeyRejected { account, message },
            CursorFailure::LoginExpired => Self::CursorLoginExpired { account, message },
            CursorFailure::ExchangeUnavailable { retry_after, .. } => {
                Self::CursorExchangeUnavailable {
                    account,
                    // Rounded up: an agent that retries at once is refused again.
                    retry_after_secs: retry_after.as_secs()
                        + u64::from(retry_after.subsec_nanos() > 0),
                    message,
                }
            }
        }
    }

    /// The HTTP status the refusal is answered with (decision Q111,
    /// `specs/Remote-LLM-Proxy-Held-Logins.md` § Decisions):
    ///
    /// - `403 Forbidden` for a refusal the proxy decides from the proxy
    ///   host's own registry and configuration, before any upstream contact
    ///   ([`Self::is_final_policy_refusal`]). It is final: retrying changes
    ///   nothing until an operator acts on the proxy host, and an agent
    ///   that takes a `502` for a bad hop and retries it (OpenCode 1.19.4:
    ///   nine `CONNECT`s over 66 s) gives up on a `403` at once (two
    ///   `CONNECT`s in 5 s). RFC 9110 §15.5.4: "understood the request but
    ///   refuses to fulfill it".
    /// - `503 Service Unavailable` with [`InjectionError::retry_after_secs`]
    ///   for a held or Google login that cannot be refreshed now, or a
    ///   Cursor key that cannot be exchanged now: transient.
    /// - `502 Bad Gateway` for a provider's verdict on the account's
    ///   credential, which the proxy relays rather than decides (a refresh
    ///   rejected, reuse detected, a Cursor key rejected or login expired),
    ///   and for the proxy host's own store being unreadable, which a retry
    ///   may find cured.
    pub fn http_status(&self) -> u16 {
        match self {
            // `409 Conflict`: the opening conflicts with the accounts'
            // current five-hour state, and a retry after `retry_after_ms` is a
            // fresh test (`#mas-placement` § Opening protocol).
            Self::AdmissionDeferred { .. } => 409,
            Self::HeldRefreshUnavailable { .. }
            | Self::GoogleRefreshUnavailable { .. }
            | Self::CursorExchangeUnavailable { .. } => 503,
            _ if self.is_final_policy_refusal() => 403,
            Self::HeldNeedsLogin { .. }
            | Self::HeldReuseDetected { .. }
            | Self::HeldTrustedDeviceRequired { .. }
            | Self::GoogleNeedsLogin { .. }
            | Self::CursorKeyRejected { .. }
            | Self::CursorLoginExpired { .. }
            | Self::CredentialStoreUnavailable => 502,
            // The provider granted the login less than the host needs: the
            // fix is a new login, as for a rejected refresh, but the request
            // itself is refused (`403`), not failed upstream.
            Self::GoogleScopeMissing { .. } => 403,
            // Every final kind is matched above; the arm keeps the mapping
            // exhaustive if a variant is added without a classification.
            _ => 502,
        }
    }

    /// Whether this refusal is the proxy's own policy decision, made from
    /// the proxy host's registry and configuration with nothing asked of a
    /// provider (decision Q111): no account, an unknown, inactive, locked or
    /// unsupported one, a rotating login this host does not hold or whose
    /// secret is missing here, a provider the proxy does not route, a host
    /// the account does not serve, a host without an injection rule, and a
    /// repository policy that admits no account.
    pub fn is_final_policy_refusal(&self) -> bool {
        matches!(
            self,
            Self::NoAccount { .. }
                | Self::AccountNotFound { .. }
                | Self::AccountInactive { .. }
                | Self::BoundAccountLost { .. }
                | Self::AccountLocked { .. }
                | Self::RotatingCredentialUnsupported { .. }
                | Self::HeldCredentialMissing { .. }
                | Self::UnsupportedCredential { .. }
                | Self::ProviderNotRouted { .. }
                | Self::HostNotServed { .. }
                | Self::NoInjectionRule { .. }
                | Self::PolicyRefused { .. }
                | Self::InterventionNotRecorded { .. }
                | Self::BorrowedLoginDisabled { .. }
                | Self::AuthAnswersDisabled { .. }
        )
    }

    /// Whether another account may be tried after this refusal when the
    /// proxy chose the account (an account it cannot present now), as
    /// opposed to a refusal that holds for every account.
    fn is_account_specific(&self) -> bool {
        !matches!(
            self,
            Self::CredentialStoreUnavailable
                | Self::PolicyRefused { .. }
                | Self::NoInjectionRule { .. }
                | Self::AdmissionDeferred { .. }
                | Self::NoAccount { .. }
                | Self::BoundAccountLost { .. }
                | Self::InterventionNotRecorded { .. }
        )
    }

    /// The `Retry-After` of the refusal, in seconds.
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::HeldRefreshUnavailable {
                retry_after_secs, ..
            }
            | Self::GoogleRefreshUnavailable {
                retry_after_secs, ..
            }
            | Self::CursorExchangeUnavailable {
                retry_after_secs, ..
            } => Some((*retry_after_secs).max(1)),
            // Rounded up: a retry at once is deferred again.
            Self::AdmissionDeferred { retry_after_ms, .. } => {
                Some(retry_after_ms.div_ceil(1_000).max(1))
            }
            _ => None,
        }
    }

    /// The `retry_after_ms` and `cause` of a deferral, which its answer
    /// carries beside the code (`409 remote_proxy_admission_deferred`).
    pub fn deferral(&self) -> Option<(u64, &'static str)> {
        match self {
            Self::AdmissionDeferred {
                retry_after_ms,
                cause,
                ..
            } => Some((*retry_after_ms, cause)),
            _ => None,
        }
    }

    /// The JSON body `{"error": "<code>", "message": "..."}` of the refusal,
    /// with `retry_after_ms` and `cause` for a deferral.
    pub fn json_body(&self) -> String {
        let mut body = serde_json::json!({ "error": self.code(), "message": self.to_string() });
        if let Some((retry_after_ms, cause)) = self.deferral() {
            body["retry_after_ms"] = retry_after_ms.into();
            body["cause"] = cause.into();
        }
        body.to_string()
    }

    /// The stable, machine-readable code of the refusal.
    pub fn code(&self) -> &'static str {
        match self {
            Self::HeldNeedsLogin { .. } => ah_credentials::held::NEEDS_LOGIN,
            Self::HeldReuseDetected { .. } => ah_credentials::held::REUSE_DETECTED,
            Self::HeldTrustedDeviceRequired { .. } => ah_credentials::held::TRUSTED_DEVICE_REQUIRED,
            Self::HeldRefreshUnavailable { .. } => ah_credentials::held::REFRESH_UNAVAILABLE,
            Self::GoogleNeedsLogin { .. } => ah_credentials::google_login::NEEDS_LOGIN,
            Self::GoogleScopeMissing { .. } => ah_credentials::google_login::SCOPE_MISSING,
            Self::GoogleRefreshUnavailable { .. } => {
                ah_credentials::google_login::REFRESH_UNAVAILABLE
            }
            Self::CursorKeyRejected { .. } => ah_credentials::cursor_login::KEY_REJECTED,
            Self::CursorExchangeUnavailable { .. } => {
                ah_credentials::cursor_login::EXCHANGE_UNAVAILABLE
            }
            Self::CursorLoginExpired { .. } => ah_credentials::cursor_login::LOGIN_EXPIRED,
            Self::NoAccount { .. } | Self::BoundAccountLost { .. } => "remote_proxy_no_account",
            Self::AccountNotFound { .. } => "remote_proxy_account_not_found",
            Self::AccountInactive { .. } => "remote_proxy_account_inactive",
            Self::AccountLocked { .. } => "remote_proxy_account_locked",
            Self::RotatingCredentialUnsupported { .. } => ROTATING_CREDENTIAL_UNSUPPORTED,
            Self::HeldCredentialMissing { .. } => HELD_CREDENTIAL_MISSING,
            Self::UnsupportedCredential { .. } => "remote_proxy_unsupported_credential",
            Self::ProviderNotRouted { .. } => "remote_proxy_provider_not_routed",
            Self::HostNotServed { .. } => "remote_proxy_host_not_served_by_account",
            Self::CredentialStoreUnavailable => "remote_proxy_credential_store_unavailable",
            Self::NoInjectionRule { .. } => "remote_proxy_no_injection_rule",
            Self::InterventionNotRecorded { .. } => INTERVENTION_NOT_RECORDED,
            Self::BorrowedLoginDisabled { .. } => BORROWED_LOGIN_DISABLED,
            Self::AuthAnswersDisabled { .. } => AUTH_ANSWERS_DISABLED,
            Self::PolicyRefused { .. } => {
                ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE
            }
            Self::AdmissionDeferred { .. } => ADMISSION_DEFERRED,
        }
    }
}

/// The code of a non-interactive opening no account admits
/// ([`InjectionError::AdmissionDeferred`]).
pub const ADMISSION_DEFERRED: &str = "remote_proxy_admission_deferred";

/// What one account choice asks the proxy host for
/// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Which account a session
/// gets).
#[derive(Debug, Clone)]
pub struct SelectionRequest {
    /// The agent.
    pub agent: AgentSoftware,
    /// `--account`.
    pub named: Option<String>,
    /// The proxy's affinity record for the session's AH session id.
    pub session_affinity: Option<String>,
    /// The AH session still has a live capture session on the
    /// [`Self::session_affinity`] account: the opening continues a session
    /// live there, which is no new binding
    /// ([`super::selection::OrderInputs::session_affinity_live`]).
    pub session_affinity_live: bool,
    /// The proxy's record of the agent conversation the session continues
    /// (`continues_native_session`, decision Q119).
    pub native_session_affinity: Option<String>,
    /// The affinity record of the parent a fork child names in
    /// `forked_from` (ABG-M1): a new session on that account, never a
    /// continuing one.
    pub forked_from_affinity: Option<String>,
    /// The device's `associated_account` hint.
    pub associated_account: Option<String>,
    /// The session's portable repository LLM policy.
    pub policy: Option<ah_credentials::remote_policy::PortableRepoLlmPolicy>,
    /// Live sessions per session agent and bound account name (every
    /// device); [`live_load`] turns it into the load of each candidate.
    pub live: super::selection::LiveBindings,
    /// Accounts never to choose (a switch's current account).
    pub exclude: Vec<String>,
    /// A runtime switch: alternates only (no affinity, no load fallback,
    /// never a limited account).
    pub alternates_only: bool,
    /// The opening's launch class (`launch_class` of the capture-session
    /// request; interactive when absent): what happens when no account
    /// passes the five-hour admission gate.
    pub launch_class: ah_credentials::LaunchClass,
    /// The strategy that orders the scored selection
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` ASTR-AREQ1): `balanced`
    /// unless the capture-session request or the operator's switch names
    /// another. A strategy replaces only the ordering of step 4
    /// ([`super::selection::order_by_strategy`]).
    pub strategy: ah_domain_types::AccountStrategy,
    /// When each account was last used by a session of this proxy host
    /// ([`CaptureSessions::last_used_by_account`]): what `round-robin` orders
    /// by. Read only for that strategy.
    pub recency: std::collections::HashMap<String, chrono::DateTime<chrono::Utc>>,
}

impl SelectionRequest {
    /// A request for `agent` with nothing named, no hint and no policy.
    pub fn unnamed(agent: AgentSoftware) -> Self {
        Self {
            agent,
            named: None,
            session_affinity: None,
            session_affinity_live: false,
            native_session_affinity: None,
            forked_from_affinity: None,
            associated_account: None,
            policy: None,
            live: super::selection::LiveBindings::new(),
            exclude: Vec::new(),
            alternates_only: false,
            launch_class: ah_credentials::LaunchClass::Interactive,
            strategy: ah_domain_types::AccountStrategy::Balanced,
            recency: std::collections::HashMap::new(),
        }
    }
}

/// The account a choice bound, with its credential.
#[derive(Debug, Clone)]
pub struct SelectedCredential {
    /// The credential (its account name is the bound account).
    pub credential: UpstreamCredential,
    /// Why this account (the wire `selection_reason`).
    pub reason: SelectionReason,
    /// The binding's decision for the observability of `MAS-AREQ7`: the reason
    /// again, whether the weekly reset ordering decided it and the account's
    /// weekly window. Never on the wire.
    pub decision: BindingDecision,
}

impl SelectedCredential {
    /// `credential` bound as `decision` says.
    pub fn new(credential: UpstreamCredential, decision: BindingDecision) -> Self {
        Self {
            credential,
            reason: decision.reason,
            decision,
        }
    }
}

/// A limit an account has just entered, with the sessions live on this host
/// at that instant (OBS-AREQ17 items 3 and 4,
/// [`RemoteAccounts::limit_entry`]).
pub(crate) struct LimitEntry {
    accounts: Arc<RemoteAccounts>,
    agent: AgentSoftware,
    name: String,
    window: &'static str,
    five_hour: ah_account_limits::FiveHourLimitState,
    live: Vec<((AgentSoftware, String), Option<SelectionReason>)>,
    via_detour: bool,
}

impl LimitEntry {
    /// Count the entry: one `account_limit_events_total` by window and cause
    /// (`placed` when at least one live session on the account was bound by
    /// Agent Harbor's choice, `forced` when all of them were forced, `outside`
    /// with none); for a weekly window also the live sessions it interrupts,
    /// under the account's 5-hour state. The sessions are mapped to accounts
    /// exactly as `account_live_sessions` counts them (decision Q39: a
    /// session bound to a held login counts toward the login's account).
    pub(crate) async fn count(self) {
        let mut placed = super::selection::LiveBindings::new();
        let mut forced = super::selection::LiveBindings::new();
        for (key, reason) in self.live {
            // A session whose record has no reason is counted as placed: the
            // conservative reading for the measure (MAS-AREQ2) it feeds.
            let class = if reason.is_some_and(SelectionReason::is_forced) {
                &mut forced
            } else {
                &mut placed
            };
            *class.entry(key).or_insert(0) += 1;
        }
        let source = &self.accounts.source;
        let on_account = |load: std::collections::HashMap<(AgentSoftware, String), u32>| {
            load.get(&(self.agent, self.name.clone())).copied().unwrap_or(0)
        };
        let placed = on_account(source.load_by_account(&placed).await)
            .saturating_add(u32::from(self.via_detour));
        let forced = on_account(source.load_by_account(&forced).await);
        let counters = &self.accounts.selection_counters;
        counters.record_limit_event(
            self.agent.cli_arg(),
            self.window,
            super::selection::LimitCause::of_live(placed, forced),
        );
        if self.window == super::selection::LIMIT_WINDOW_WEEKLY {
            counters.record_interrupted(
                self.agent.cli_arg(),
                &self.name,
                self.five_hour.as_str(),
                placed.saturating_add(forced),
            );
        }
    }
}

/// Record `evaluations` (the gate's decisions on one opening's candidates)
/// as each account's latest admission in the store `dir`
/// (`ah_credentials::account_admissions`). An account `agent_of` cannot
/// place is skipped; a store that cannot be written is logged and never
/// affects the opening.
async fn record_admissions(
    dir: Option<PathBuf>,
    evaluations: &[ah_credentials::AccountEvaluation],
    agent_of: impl Fn(&str) -> Option<AgentSoftware>,
) {
    let Some(dir) = dir else {
        return;
    };
    let at_ms = chrono::Utc::now().timestamp_millis();
    let records: Vec<_> = evaluations
        .iter()
        .filter_map(|evaluation| {
            let agent = agent_of(&evaluation.account_name)?;
            Some((
                ah_account_limits::account_id(agent, &evaluation.account_name),
                ah_credentials::account_admissions::LatestAdmission::of(
                    &evaluation.decision,
                    evaluation.live_sessions,
                    at_ms,
                ),
            ))
        })
        .collect();
    if let Err(error) =
        ah_credentials::account_admissions::record_account_admissions(&dir, records).await
    {
        tracing::warn!(%error, "the accounts' latest admissions were not recorded in the store");
    }
}

/// What [`RegistryCredentialSource`] ranked for one selection request.
enum Ranked {
    /// The named account, permitted by the policy.
    Named {
        config: CredentialsConfig,
        account: Box<Account>,
        /// Its live sessions on this host and its cap in force (OBS-AREQ17).
        load: AccountLoad,
    },
    /// The accounts to try, in order, each with why.
    Order {
        config: CredentialsConfig,
        order: Vec<(Account, BindingDecision)>,
    },
}

/// The accounts an [`UpstreamCredentialSource`] serves, from one read of its
/// registry.
#[derive(Debug, Clone)]
pub struct ServedAccounts {
    /// Every account, as (the account's own agent, name); empty when the
    /// registry could not be read.
    pub accounts: Vec<(AgentSoftware, String)>,
    /// The accounts' standing records (`MAS-AREQ8`), or why the registry could
    /// not be read. The error is kept apart from "no record", which would make
    /// every account read as active.
    pub standings: Result<RecordedStandings, String>,
}

impl Default for ServedAccounts {
    /// No account, and so no record.
    fn default() -> Self {
        Self {
            accounts: Vec::new(),
            standings: Ok(RecordedStandings::default()),
        }
    }
}

impl ServedAccounts {
    /// The answer when the registry could not be read.
    fn unreadable(error: impl std::fmt::Display) -> Self {
        Self {
            accounts: Vec::new(),
            standings: Err(error.to_string()),
        }
    }
}

/// Resolves a device's account selection to an upstream credential.
///
/// Implementations must fail closed: an error is a refusal, never a reason
/// to forward the agent's own credential.
pub trait UpstreamCredentialSource: Send + Sync {
    /// Resolve `selection` (a bound account; without one, the account the
    /// proxy host would select for an unnamed session without policy).
    fn resolve<'a>(
        &'a self,
        selection: &'a AccountSelection,
    ) -> BoxFuture<'a, Result<UpstreamCredential, InjectionError>>;

    /// Choose and resolve the account for `request`
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md`), reading telemetry
    /// from `book`.
    fn select<'a>(
        &'a self,
        request: &'a SelectionRequest,
        book: &'a LimitBook,
    ) -> BoxFuture<'a, Result<SelectedCredential, InjectionError>>;

    /// Every account an unnamed session of `request`'s agent may use under
    /// its policy, whatever its load and limits, as (the account's own
    /// agent, name). The default knows none.
    fn permitted<'a>(
        &'a self,
        _request: &'a SelectionRequest,
        _book: &'a LimitBook,
    ) -> BoxFuture<'a, Result<Vec<(AgentSoftware, String)>, InjectionError>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    /// Every account this source serves, as (the account's own agent, name),
    /// whatever its status: the agents and accounts the metrics export at 0
    /// before their first event (OBS-AREQ17), with their standing records
    /// from the same read. The default knows none.
    fn served_accounts(&self) -> BoxFuture<'_, ServedAccounts> {
        Box::pin(async { ServedAccounts::default() })
    }

    /// The plan of every account this source serves, as this host records
    /// it: the `plan` label of `account_tokens_total` (milestone M6c). The
    /// default knows none, so every account is `unmapped`.
    fn served_plan_tiers(&self) -> BoxFuture<'_, Vec<super::usage_metrics::AccountPlanTier>> {
        Box::pin(async { Vec::new() })
    }

    /// The proxy host's selection and switching settings, read now.
    fn settings(&self) -> SelectionSettings {
        SelectionSettings::default()
    }

    /// The limit view the custodian's sync left in the store, read now
    /// (decision Q86). The default has none.
    fn limit_view(&self) -> Option<ah_credentials::account_limits::view::LimitView> {
        None
    }

    /// The store directory the account health file is kept in
    /// (`ah_credentials::account_health::ACCOUNT_HEALTH_FILE`, decision Q95),
    /// where `ah credentials status` on this host reads it. The default has
    /// none: health is then kept in memory only.
    fn health_store(&self) -> Option<PathBuf> {
        None
    }

    /// The live sessions of `live` (per session agent and bound account
    /// name) per account, as (agent, name) of the account itself: an
    /// OpenCode session bound to a held Codex login counts toward that
    /// login (decision Q39). The default names each by its session's agent.
    fn load_by_account<'a>(
        &'a self,
        live: &'a super::selection::LiveBindings,
    ) -> BoxFuture<'a, std::collections::HashMap<(AgentSoftware, String), u32>> {
        Box::pin(async move {
            let mut load = std::collections::HashMap::new();
            for ((agent, name), count) in live {
                *load.entry((*agent, name.clone())).or_insert(0) += count;
            }
            load
        })
    }
}

/// The stamp [`RegistryCredentialSource::selection_settings`] caches its
/// settings under: the file's modification time and length.
type SettingsStamp = ((Option<std::time::SystemTime>, u64), SelectionSettings);

/// [`UpstreamCredentialSource`] over the proxy host's own `ah-credentials`
/// registry.
///
/// The configuration (registry location and per-agent default accounts) is
/// re-read on every resolution, like the registry itself, so an operator's
/// change to either applies to the next connection without a restart.
///
/// Held logins (module documentation, "Held logins") are refreshed through
/// one [`HeldLogins`] cache shared by every connection.
#[derive(Debug, Clone)]
pub struct RegistryCredentialSource {
    config_file: Option<PathBuf>,
    /// [`SelectionSettings`] of `config_file`, with the modification time and
    /// length they were read at: requests read the settings (ACS-M2's
    /// interventions apply to open tunnels), the file is re-parsed only
    /// when it changed.
    settings_cache: Arc<std::sync::Mutex<Option<SettingsStamp>>>,
    storage_dir: Option<PathBuf>,
    held: Option<Arc<HeldLogins>>,
    google: Option<Arc<GoogleLogins>>,
    cursor: Option<Arc<CursorExchanges>>,
    /// `C-hat` of each account's 5-hour window by account name, for windows
    /// that report only a used percentage
    /// ([`ah_credentials::AdmissionInputs::calibrated_capacity`]). Empty: no
    /// calibration exists, so such a window is gated in percentage points
    /// (capacity 100, the operator's ruling of 2026-11-15).
    five_hour_capacity: Arc<std::collections::HashMap<String, f64>>,
    /// The claim owner's view of the pool members in use (VAR-AREQ3, Q120,
    /// Q122): with it, an account held back only by its tried member's own
    /// fault stays admissible while its pool has an unused, usable member
    /// ([`ah_credentials::pool_admission`]). `None` (no claim owner is
    /// configured on this host) is the selection without the pool.
    pool: Option<Arc<dyn ah_credentials::pool_admission::PoolMemberUse>>,
}

impl RegistryCredentialSource {
    /// A source reading the `[credentials]` table of `config_file` (an
    /// Agent Harbor configuration file: `storage-path`, `default-accounts`)
    /// when given, with the registry directory overridden by `storage_dir`
    /// when given. With neither, the host's standard credentials directory
    /// (`AH_HOME`, else the platform configuration directory) and no default
    /// accounts.
    ///
    /// Held logins are refreshed against the real token endpoints; see
    /// [`RegistryCredentialSource::with_refresh_endpoints`].
    pub fn new(config_file: Option<PathBuf>, storage_dir: Option<PathBuf>) -> Self {
        let (held, google, cursor) = match RefreshEndpoints::new(None) {
            Ok(endpoints) => (
                Some(Arc::new(HeldLogins::new(endpoints.clone()))),
                Some(Arc::new(GoogleLogins::new(endpoints.clone()))),
                Some(Arc::new(CursorExchanges::new(endpoints))),
            ),
            Err(error) => {
                tracing::warn!(%error, "cannot build the held-login refresh client");
                (None, None, None)
            }
        };
        Self {
            config_file,
            settings_cache: Arc::default(),
            storage_dir,
            held,
            google,
            cursor,
            five_hour_capacity: Arc::default(),
            pool: None,
        }
    }

    /// Enable the pool's admission hook (VAR-AREQ3, milestone M27.2) with
    /// the claim owner's view of the members in use. The hook changes only
    /// which accounts are held back before the scored selection; the
    /// selection order is unchanged (Q121).
    pub fn with_pool_admission(
        mut self,
        in_use: Arc<dyn ah_credentials::pool_admission::PoolMemberUse>,
    ) -> Self {
        self.pool = Some(in_use);
        self
    }

    /// Admission reads `capacities` (account name to `C-hat`, in the
    /// account's units) as the calibrated capacity of the accounts' 5-hour
    /// windows, in place of the capacity 100 (percentage points) a
    /// percent-only window is otherwise gated with
    /// (`specs/Credentials-Management.md` § Five-hour admission, "Inputs").
    pub fn with_five_hour_capacity(
        mut self,
        capacities: std::collections::HashMap<String, f64>,
    ) -> Self {
        self.five_hour_capacity = Arc::new(capacities);
        self
    }

    /// Refresh held logins through `endpoints` (for example with the token
    /// endpoint hosts redirected to simulated providers).
    /// The same endpoints refresh agy's Google logins (an override of
    /// `oauth2.googleapis.com` redirects those) and exchange Cursor API keys
    /// (an override of `api2.cursor.sh`).
    pub fn with_refresh_endpoints(mut self, endpoints: RefreshEndpoints) -> Self {
        self.held = Some(Arc::new(HeldLogins::new(endpoints.clone())));
        self.google = Some(Arc::new(GoogleLogins::new(endpoints.clone())));
        self.cursor = Some(Arc::new(CursorExchanges::new(endpoints)));
        self
    }

    /// Load the credentials configuration. Errors name the file, never its
    /// contents.
    pub fn load_config(&self) -> anyhow::Result<CredentialsConfig> {
        let mut config = match &self.config_file {
            Some(path) => read_credentials_config(path)?,
            None => CredentialsConfig::default(),
        };
        if let Some(dir) = &self.storage_dir {
            config.storage_path = Some(dir.clone());
        }
        Ok(config)
    }

    /// Recover the refresh journal of every login this host holds (at
    /// `serve-remote` start; `specs/Remote-LLM-Proxy-Held-Logins.md` § Refreshing a held
    /// login, "Recovery runs under the lock whenever a journal is found").
    /// Failures are logged; the next request for the account retries.
    pub async fn recover_held_logins(&self) {
        let Some(held) = &self.held else {
            return;
        };
        let Ok(config) = self.load_config() else {
            return;
        };
        let Some(this_device) = ah_credentials::held::this_host_device_id(&config) else {
            return;
        };
        let Ok(registry) = ah_credentials::storage::load_registry(&config).await else {
            tracing::warn!("cannot read the registry to recover held-login refresh journals");
            return;
        };
        for account in registry.accounts.iter().filter(|account| {
            account.status == AccountStatus::Active
                && !account.encrypted
                && ah_credentials::held::is_held_by(account, Some(&this_device))
        }) {
            held.recover(&config, account).await;
        }
    }

    /// The proxy host's selection and switching settings
    /// (`[credentials.selection]`, `[credentials.switching]` of the
    /// configuration file), re-read on every call like the rest of it.
    pub fn selection_settings(&self) -> SelectionSettings {
        let Some(path) = self.config_file.as_deref() else {
            return SelectionSettings::default();
        };
        let Ok(metadata) = std::fs::metadata(path) else {
            // Unreadable: `from_file` logs it and reads the strictest
            // interventions; nothing is cached.
            return SelectionSettings::from_file(Some(path));
        };
        let stamp = (metadata.modified().ok(), metadata.len());
        let mut cache = self.settings_cache.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some((cached, settings)) = cache.as_ref() {
            if *cached == stamp {
                return settings.clone();
            }
        }
        let settings = SelectionSettings::from_file(Some(path));
        *cache = Some((stamp, settings.clone()));
        settings
    }

    fn config_or_unavailable(&self) -> Result<CredentialsConfig, InjectionError> {
        self.load_config().map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "cannot load the credentials configuration");
            InjectionError::CredentialStoreUnavailable
        })
    }

    async fn resolve_selection(
        &self,
        selection: &AccountSelection,
    ) -> Result<UpstreamCredential, InjectionError> {
        let Some(account_name) = &selection.account else {
            // A session recorded before proxy-side selection: the account
            // the proxy would choose now.
            return self
                .select_impl(
                    &SelectionRequest::unnamed(selection.agent),
                    &LimitBook::default(),
                )
                .await
                .map(|selected| selected.credential);
        };
        let config = self.config_or_unavailable()?;
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.map_err(|_| InjectionError::CredentialStoreUnavailable)?;
        // The session's agent's own account, else a held login of a family
        // that serves it (decision Q39).
        let borrowed = self.selection_settings().interventions.borrowed_logins;
        let all = registry.all_accounts().await;
        let account = named_serving_account(&all, selection.agent, borrowed, account_name)?;
        self.resolve_account(config, account).await
    }

    /// Choose the account of `request` and resolve it
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Which account a
    /// session gets): a named account (checked against the policy), else
    /// the accounts [`super::selection::candidate_order`] ranks, in order,
    /// until one can be presented.
    async fn select_impl(
        &self,
        request: &SelectionRequest,
        book: &LimitBook,
    ) -> Result<SelectedCredential, InjectionError> {
        let agent = request.agent;
        let (config, order) = match self.ranked(request, book, true).await? {
            Ranked::Named {
                config,
                account,
                load,
            } => {
                // A named account is ranked by nobody, but its weekly window
                // is still the one the binding metric buckets by.
                let weekly = ah_credentials::weekly_expiry(
                    &ah_credentials::LimitSnapshotSource::account_limits(
                        &book.snapshots(),
                        &account,
                    ),
                    chrono::Utc::now(),
                );
                let credential = self.resolve_account(config, *account).await?;
                return Ok(SelectedCredential::new(
                    credential,
                    BindingDecision::unranked(SelectionReason::Named, weekly).with_load(load),
                ));
            }
            Ranked::Order { config, order } => (config, order),
        };
        let mut last_error = None;
        for (account, decision) in order {
            let name = account.name.clone();
            match self.resolve_account(config.clone(), account).await {
                Ok(credential) => return Ok(SelectedCredential::new(credential, decision)),
                Err(error) if error.is_account_specific() => {
                    tracing::info!(
                        agent = agent.cli_arg(),
                        account = %name,
                        code = error.code(),
                        "skipped an account the proxy cannot present now"
                    );
                    last_error = Some(error);
                }
                Err(error) => return Err(error),
            }
        }
        Err(last_error.unwrap_or_else(|| InjectionError::NoAccount {
            agent: agent.cli_arg().to_string(),
        }))
    }

    /// Every account an unnamed session of `request`'s agent under its
    /// policy may use (any load, limited or not), as (account agent, name).
    async fn permitted_impl(
        &self,
        request: &SelectionRequest,
        book: &LimitBook,
    ) -> Result<Vec<(AgentSoftware, String)>, InjectionError> {
        let unnamed = SelectionRequest {
            policy: request.policy.clone(),
            ..SelectionRequest::unnamed(request.agent)
        };
        // Every account the session may use, whatever the gate says now: the
        // wait-out's earliest release reads them all.
        match self.ranked(&unnamed, book, false).await? {
            Ranked::Order { order, .. } => {
                Ok(order.into_iter().map(|(account, _)| (account.agent, account.name)).collect())
            }
            Ranked::Named { account, .. } => Ok(vec![(account.agent, account.name)]),
        }
    }

    /// The named account of `request` (checked against the policy), else the
    /// accounts [`super::selection::candidate_order`] ranks for it, in order.
    /// With `gated` the scored selection passes the five-hour admission
    /// stage ([`super::selection::candidate_order_admitted`]), the closed-state
    /// rows it leaves are kept in `book`, and a non-interactive opening that
    /// nothing admits is [`InjectionError::AdmissionDeferred`].
    async fn ranked(
        &self,
        request: &SelectionRequest,
        book: &LimitBook,
        gated: bool,
    ) -> Result<Ranked, InjectionError> {
        let agent = request.agent;
        let config = self.config_or_unavailable()?;
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.map_err(|_| InjectionError::CredentialStoreUnavailable)?;
        let all = registry.all_accounts().await;
        let policy_error = |message: String| InjectionError::PolicyRefused { message };
        // The policy over the proxy host's own accounts (Q35); one that
        // restricts nothing is no policy.
        let policy = match request.policy.as_ref().filter(|policy| policy.restricts()) {
            None => None,
            Some(policy) => {
                let configured: Vec<ConfiguredAccount> =
                    all.iter().map(ConfiguredAccount::from_account).collect();
                Some(policy.evaluate(&configured))
            }
        };

        // The session's agent's accounts, and for OpenCode the held logins of
        // the ChatGPT and grok families, which serve it too (decision Q39).
        let borrowed = self.selection_settings().interventions.borrowed_logins;
        let serving = serving_accounts(&all, agent, borrowed);
        if let Some(name) = &request.named {
            let account = named_serving_account(&all, agent, borrowed, name)?;
            match &policy {
                Some(Err(error)) => return Err(policy_error(error.to_string())),
                Some(Ok(policy)) if !policy.permits_account(&account) => {
                    return Err(policy_error(
                        NoPermittedAccountError::new(&agent, [name.clone()], policy).to_string(),
                    ));
                }
                _ => {}
            }
            // OBS-AREQ17: a named binding counts over the cap like any other.
            let load = AccountLoad {
                live: live_load(std::slice::from_ref(&account), &all, &request.live)
                    .get(&account.name)
                    .copied()
                    .unwrap_or(0),
                cap: book.bound(account.agent, &account.name).unwrap_or_else(|| {
                    self.selection_settings().weights_for(&agent).max_concurrent_per_account
                }),
            };
            return Ok(Ranked::Named {
                config,
                account: Box::new(account),
                load,
            });
        }

        // An account the store lists from the vault without a secret of it
        // (a metadata entry: every credential is held by another device) is
        // never a candidate (`specs/Vault-Account-Registry.md` § The vault is
        // the account registry); named, it is refused as inactive.
        let agent_accounts: Vec<Account> =
            serving.into_iter().filter(|account| !account.is_metadata_entry()).collect();
        let no_account = || InjectionError::NoAccount {
            agent: agent.cli_arg().to_string(),
        };
        let any_active = agent_accounts.iter().any(|account| {
            account.status == AccountStatus::Active
                && !account.encrypted
                && !request.exclude.contains(&account.name)
        });
        if !any_active {
            return Err(no_account());
        }
        let policy = match policy {
            None => None,
            Some(Ok(policy)) => Some(policy),
            Some(Err(error)) => return Err(policy_error(error.to_string())),
        };
        let settings = self.selection_settings();
        let rotation = ah_credentials::load_rotation_state(&config).await.unwrap_or_default();
        let now = chrono::Utc::now();
        // What every other device knows (decision Q86): the custodian's sync
        // leaves the merged windows and load reports in the store.
        let view = read_view(&config, now);
        let snapshots = book.snapshots_with_view(view.as_ref());
        // Limits and load are per account, whichever agent's session met them
        // or runs on it (decision Q39: the provider meters the account), and
        // whichever device's credential of it met them (Q86).
        // Account health (decision Q95): a successful verification the
        // registry recorded after an account's 401s began (`ah credentials
        // verify`, a re-authentication) ends the episode; an unhealthy
        // account is then held back like a limited one, with no reset to
        // wait for.
        for account in &agent_accounts {
            if let (Some(at), Some(ah_credentials::VerifyResult::Success)) = (
                account.telemetry.last_verified,
                account.telemetry.last_verify_result.as_ref(),
            ) {
                book.health().record_verified(account.agent, &account.name, at);
            }
        }
        // Each held account with its cause: a usage limit is the account's,
        // shared by every member (Q86); an unhealthy account without one is
        // held for its tried credential's own authentication fault (Q95).
        let holds: std::collections::BTreeMap<String, HoldCause> = agent_accounts
            .iter()
            .filter_map(|account| {
                if account_limited_until(view.as_ref(), book, account.agent, &account.name, now)
                    .is_some()
                {
                    Some((account.name.clone(), HoldCause::SharedLimit))
                } else if book.is_unhealthy(account.agent, &account.name) {
                    Some((account.name.clone(), HoldCause::TriedMember))
                } else {
                    None
                }
            })
            .collect();
        // The pool's admission hook (VAR-AREQ3, Q120; `held_after_pool`).
        let (limited, pooled) =
            super::selection::held_after_pool(&agent_accounts, &holds, self.pool.as_deref());
        for (name, verdict) in pooled.iter().flat_map(|pooled| &pooled.verdicts) {
            match verdict {
                PoolVerdict::Kept { member_id } => tracing::info!(
                    account = %name,
                    member = %member_id,
                    "remote proxy: the account's pool keeps it admissible"
                ),
                PoolVerdict::Held { skipped } => tracing::debug!(
                    account = %name,
                    skipped = ?skipped
                        .iter()
                        .map(|m| (m.member_id.as_str(), m.reason.as_str()))
                        .collect::<Vec<_>>(),
                    "remote proxy: no usable pool member keeps the account admissible"
                ),
            }
        }
        // An account its organization refused (spec § The organization
        // refusal) is no last resort: unlike a limited one it never serves
        // again by itself, so neither the load fallback nor an affinity or
        // associated-account hint may bind a session to it.
        let mut exclude = request.exclude.clone();
        exclude.extend(
            agent_accounts
                .iter()
                .filter(|account| book.health().needs_operator(account.agent, &account.name))
                .map(|account| account.name.clone()),
        );
        let mut live = live_load(&agent_accounts, &all, &request.live);
        // This host's own live sessions, before the other devices' load: what
        // `account_live_sessions` exports, for the over-cap count (OBS-AREQ17).
        let local_live = live.clone();
        add_other_devices_load(&mut live, &agent_accounts, view.as_ref(), now);
        // The operator's overdue-boost `N`, `τ` and `B` for this agent
        // (`MAS-AREQ7`); the per-account targets reach the candidates through
        // `overdue`.
        let weights = settings.weights_for(&agent);
        let inputs = OrderInputs {
            agent,
            accounts: &agent_accounts,
            policy: policy.as_ref(),
            default_account: config.default_account_for_agent(agent.cli_arg()),
            session_affinity: request.session_affinity.as_deref(),
            session_affinity_live: request.session_affinity_live,
            native_session_affinity: request.native_session_affinity.as_deref(),
            forked_from_affinity: request.forked_from_affinity.as_deref(),
            associated_account: request.associated_account.as_deref(),
            exclude: &exclude,
            alternates_only: request.alternates_only,
            live: &live,
            limited: &limited,
            limits: &snapshots,
            weights: &weights,
            overdue: &settings.overdue,
            rotation: &rotation,
            now,
        };
        // The reset ordering's population at this opening (OBS-AREQ17): only
        // the admission-gated ranking of an opening measures it.
        let mut reset_order = super::selection::ResetOrderFacts::default();
        let mut bounds: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
        let order = if gated {
            let admission = ah_credentials::AdmissionInputs {
                gate_states: book.gate_states(
                    agent_accounts.iter().map(|account| (account.agent, account.name.as_str())),
                ),
                // A percent-only window is gated in points (C-hat = 100, the
                // operator's ruling of 2026-11-15); a capacity this source was
                // given replaces that (none in production).
                calibrated_capacity: (*self.five_hour_capacity).clone(),
                // No `burn_hint` is read yet: the candidate is rung 4.
                candidate: None,
                // While an account's gate cannot read its binding window the
                // shipped cap of 2 bounds the configured one (`OD-10`, the
                // manager's decision of 2026-11-15): such an account is not
                // widened. An account with no binding window takes the
                // configured cap (the library decides, by the reason).
                no_telemetry_cap: Some(ah_credentials::SHIPPED_MAX_CONCURRENT_PER_ACCOUNT),
                ..ah_credentials::AdmissionInputs::new(request.launch_class)
            };
            let admitted = candidate_order_admitted(&inputs, &admission)
                .map_err(|error| policy_error(error.to_string()))?;
            let agent_of = |name: &str| {
                agent_accounts.iter().find(|account| account.name == name).map(|a| a.agent)
            };
            book.store_gate_states(&admitted.gate_states, agent_of);
            book.store_bounds(&admitted.bounds, agent_of);
            // Each tested account's latest admission, for `ah credentials
            // status` on this host (`MAS-AREQ9` Observation): the gate's own
            // decision, deferred openings included.
            record_admissions(config.storage_dir().ok(), &admitted.evaluations, agent_of).await;
            bounds.extend(admitted.bounds.iter().cloned());
            if let Some(wait) = admitted.deferred {
                return Err(InjectionError::AdmissionDeferred {
                    agent: agent.cli_arg().to_string(),
                    retry_after_ms: u64::try_from(wait.retry_after_ms).unwrap_or(1).max(1),
                    cause: wait.cause,
                });
            }
            reset_order = admitted.reset_order;
            admitted.ranked
        } else {
            candidate_order_explained(&inputs).map_err(|error| policy_error(error.to_string()))?
        };
        // ASTR-AREQ1: a strategy other than `balanced` replaces only the
        // ordering of the scored step; what the scored selection admitted and
        // excluded is unchanged.
        let order = {
            let headroom = |name: &str| {
                agent_accounts.iter().find(|account| account.name == name).and_then(|account| {
                    super::selection::binding_headroom(
                        &ah_credentials::LimitSnapshotSource::account_limits(&snapshots, account),
                    )
                })
            };
            super::selection::order_by_strategy(
                order,
                request.strategy,
                &super::selection::StrategyReadings {
                    headroom: &headroom,
                    last_used: &request.recency,
                },
            )
        };
        let order = order
            .into_iter()
            .filter_map(|ranked| {
                agent_accounts
                    .iter()
                    .find(|account| account.name == ranked.name)
                    .map(|account| {
                        let load = AccountLoad {
                            live: local_live.get(&account.name).copied().unwrap_or(0),
                            cap: bounds
                                .get(&account.name)
                                .copied()
                                .or_else(|| book.bound(account.agent, &account.name))
                                .unwrap_or(weights.max_concurrent_per_account),
                        };
                        (
                            account.clone(),
                            BindingDecision::of_admitted(&ranked, &reset_order).with_load(load),
                        )
                    })
            })
            .collect();
        Ok(Ranked::Order { config, order })
    }

    /// The credential of the registry `account`: refusals for its status,
    /// its encryption, a rotating login this host does not hold; a held or
    /// Google login refreshed through the shared caches.
    async fn resolve_account(
        &self,
        config: CredentialsConfig,
        account: Account,
    ) -> Result<UpstreamCredential, InjectionError> {
        let this_device = ah_credentials::held::this_host_device_id(&config);
        let held_here = ah_credentials::held::is_held_by(&account, this_device.as_deref());
        if account.is_metadata_entry() {
            return Err(InjectionError::AccountInactive {
                account: account.name,
            });
        }
        // A held login whose refresh was rejected is `expired`; its own code
        // says why, rather than "inactive".
        if let Some(failure) = HeldFailure::recorded(&account).filter(|_| held_here) {
            return Err(InjectionError::held(&account, &failure));
        }
        if account.status != AccountStatus::Active {
            return Err(InjectionError::AccountInactive {
                account: account.name,
            });
        }
        if account.encrypted {
            return Err(InjectionError::AccountLocked {
                account: account.name,
            });
        }
        if let Some(refusal) = vault_view_refusal(&account, this_device.as_deref()) {
            return Err(refusal);
        }
        let held_by_view = held_here_in_vault(&account, this_device.as_deref());
        if (held_here || held_by_view) && !key_file_present(&config, &account) {
            // Q76: held here and the secret is gone. An interrupted handover
            // or intake explains it (its journal's recovery decides); else
            // it is `secret_missing`, which only the operator repairs.
            let journaled = ah_credentials::vault_account::handover::read_handover_journal(
                &config,
                &account.name,
                account.agent,
            )
            .await
            .map_or(true, |journal| journal.is_some())
                || ah_credentials::vault_account::handover::read_intake_journal(
                    &config,
                    &account.name,
                    account.agent,
                )
                .await
                .map_or(true, |journal| journal.is_some());
            return Err(if journaled {
                InjectionError::AccountInactive {
                    account: account.name,
                }
            } else {
                InjectionError::HeldCredentialMissing {
                    account: account.name,
                }
            });
        }
        // The storage error is dropped on purpose: it can quote the file.
        let payload = ah_credentials::storage::read_account_credentials(&config, &account, None)
            .await
            .map_err(|_| InjectionError::CredentialStoreUnavailable)?;
        // Decision Q32: a Google login's refresh token does not rotate, so
        // the rotation guard below does not apply to it, whatever kind an
        // earlier release recorded for the account.
        // `answer-auth = false`: the accounts whose agent the proxy answers
        // on its auth hosts (a Google login, a Cursor account, a held login)
        // are not served.
        let answers_auth = self.selection_settings().interventions.answer_auth;
        let auth_answers_disabled = |account: &Account| InjectionError::AuthAnswersDisabled {
            account: account.name.clone(),
        };
        match GoogleLogin::of(account.agent, &payload) {
            Some(Ok(_)) if !answers_auth => return Err(auth_answers_disabled(&account)),
            Some(Ok(login)) => return self.resolve_google(account.name, login).await,
            Some(Err(unsupported)) => {
                tracing::info!(
                    account = %account.name,
                    agent = account.agent.cli_arg(),
                    auth_method = %unsupported.auth_method,
                    "a Google login of this auth_method (agy) or type (Gemini CLI) is not served"
                );
                return Err(InjectionError::UnsupportedCredential {
                    account: account.name,
                    held: None,
                });
            }
            None => {}
        }
        // Decisions Q45 and Q46: a Cursor API key is exchanged here, and a
        // Cursor login's access token is presented as stored; `cursor-agent`
        // never sends a refresh grant, so the refresh token a login carries
        // is never presented and the rotation guard below does not apply.
        if let Some(cursor) = CursorCredential::of(account.agent, &payload) {
            if !answers_auth {
                return Err(auth_answers_disabled(&account));
            }
            return self.resolve_cursor(account, cursor).await;
        }
        if CredentialKind::rotates_on_use(account.credential_kind, &payload) {
            let holdable = HeldLoginShape::of(account.agent, &payload).is_some();
            if held_here && holdable && !answers_auth {
                return Err(auth_answers_disabled(&account));
            }
            return match (&self.held, held_here && holdable) {
                (Some(held), true) => self.resolve_held(held, config, account).await,
                (None, true) => Err(InjectionError::held(
                    &account,
                    &HeldFailure::RefreshUnavailable {
                        retry_after: ah_credentials::held::TRANSIENT_RETRY_INTERVAL,
                        reason: "the refresh client is unavailable".into(),
                    },
                )),
                (_, false) => Err(InjectionError::RotatingCredentialUnsupported {
                    account: account.name,
                }),
            };
        }
        credential_from_payload(&account, &payload)
    }

    /// The credential of a Google login: its current access token, refreshed
    /// first when due (so a dead login fails the capture session).
    async fn resolve_google(
        &self,
        account: String,
        login: GoogleLogin,
    ) -> Result<UpstreamCredential, InjectionError> {
        let Some(logins) = &self.google else {
            return Err(InjectionError::google(
                login.agent(),
                &account,
                &GoogleFailure::RefreshUnavailable {
                    retry_after: ah_credentials::held::TRANSIENT_RETRY_INTERVAL,
                    reason: "the refresh client is unavailable".into(),
                },
            ));
        };
        let binding = Arc::new(GoogleBinding {
            logins: logins.clone(),
            account,
            login,
        });
        binding.current().await.map(|(credential, _)| credential)
    }

    /// The credential of a Cursor account: an API key's exchanged access
    /// token (exchanged first when due, so a refused key fails the capture
    /// session), or a login's stored access token while it has not expired.
    async fn resolve_cursor(
        &self,
        account: Account,
        cursor: CursorCredential,
    ) -> Result<UpstreamCredential, InjectionError> {
        if let Some(token) = cursor.login_token_at(chrono::Utc::now()) {
            let token = token.map_err(|failure| InjectionError::cursor(&account.name, &failure))?;
            return cursor_credential(&account.name, account.agent, token);
        }
        let CursorCredential::ApiKey(api_key) = cursor else {
            return Err(InjectionError::UnsupportedCredential {
                account: account.name,
                held: None,
            });
        };
        let Some(exchanges) = &self.cursor else {
            return Err(InjectionError::cursor(
                &account.name,
                &CursorFailure::ExchangeUnavailable {
                    retry_after: ah_credentials::held::TRANSIENT_RETRY_INTERVAL,
                    reason: "the exchange client is unavailable".into(),
                },
            ));
        };
        let binding = Arc::new(CursorBinding {
            exchanges: exchanges.clone(),
            account: account.name,
            agent: account.agent,
            api_key,
        });
        binding.current().await.map(|(credential, _)| credential)
    }

    /// The credential of a login this host holds: the cache is brought in
    /// line with the registry entry and the key file (this is a new
    /// connection), then the current token pair is looked up, refreshed
    /// first when due.
    async fn resolve_held(
        &self,
        held: &Arc<HeldLogins>,
        config: CredentialsConfig,
        account: Account,
    ) -> Result<UpstreamCredential, InjectionError> {
        held.sync(&config, &account)
            .await
            .map_err(|failure| InjectionError::held(&account, &failure))?;
        let binding = Arc::new(HeldBinding {
            logins: held.clone(),
            config,
            account,
        });
        binding.current().await.map(|(credential, _)| credential)
    }
}

/// The accounts that may serve a session of `agent` ([`accounts_serving`]),
/// without the held logins of another agent's family unless `borrowed`
/// (`[credentials.interventions] borrowed-logins`).
fn serving_accounts(accounts: &[Account], agent: AgentSoftware, borrowed: bool) -> Vec<Account> {
    let mut serving = accounts_serving(accounts, agent);
    if !borrowed {
        serving.retain(|account| account.agent == agent);
    }
    serving
}

/// The account named `name` among those that may serve a session of
/// `agent` ([`serving_accounts`]); a borrowed login `borrowed` excludes is
/// refused as such rather than as unknown.
fn named_serving_account(
    accounts: &[Account],
    agent: AgentSoftware,
    borrowed: bool,
    name: &str,
) -> Result<Account, InjectionError> {
    if let Some(account) = serving_accounts(accounts, agent, borrowed)
        .into_iter()
        .find(|account| account.name == name)
    {
        return Ok(account);
    }
    match accounts_serving(accounts, agent)
        .into_iter()
        .find(|account| account.name == name)
    {
        Some(account) => Err(InjectionError::BorrowedLoginDisabled {
            account: account.name,
            owner: account.agent.cli_arg().to_string(),
            agent: agent.cli_arg().to_string(),
        }),
        None => Err(InjectionError::AccountNotFound {
            agent: agent.cli_arg().to_string(),
            account: name.to_string(),
        }),
    }
}

/// Whether a key file of `account` (plain or encrypted) is in the store.
fn key_file_present(config: &CredentialsConfig, account: &Account) -> bool {
    [false, true].iter().any(|encrypted| {
        ah_credentials::storage::credential_file_path(
            config,
            &account.name,
            &account.agent,
            *encrypted,
        )
        .is_ok_and(|path| path.is_file())
    })
}

/// Whether the store's view of the vault records a non-reusable credential
/// of `account` as held by this host (`this_device`) for the proxy to serve:
/// active, held (not handed over), `serves = "llm-proxy"`.
fn held_here_in_vault(account: &Account, this_device: Option<&str>) -> bool {
    use ah_credentials::vault_account::{CredentialReuse, EntryState, HolderCustody, HolderServes};
    let Some(this_device) = this_device else {
        return false;
    };
    account.credentials.iter().any(|credential| {
        credential.in_vault
            && credential.kind == CredentialReuse::NonReusable
            && credential.state == EntryState::Active
            && credential.holder.as_ref().is_some_and(|holder| {
                holder.device == this_device
                    && holder.custody.unwrap_or(HolderCustody::Held) == HolderCustody::Held
                    && holder.serves_or_default() == HolderServes::LlmProxy
            })
    })
}

/// Why the store's view of the vault (`specs/Vault-Account-Registry.md`
/// § When the vault and the secrets disagree, Q76 per credential) keeps this
/// host from serving the login `account` stores, if it does. The proxy
/// never opens the vault (Q75): it reads what the custodian's last sync
/// recorded in `accounts.toml`, at every connection, so a change the sync
/// brings applies to the next connection.
///
/// The login is the credential whose secret the view places in this store
/// (`key_path`). Refused:
///
/// - a credential retired or removed (by itself or by its account), or one
///   whose identity, read from its claims, is another account's than the
///   one it is recorded under (`account_identity_mismatch`): inactive;
/// - a non-reusable credential the vault records as held by another device,
///   or handed over from here (`handover-pending`), even while a holder
///   record of this host's says otherwise (two claims; the earlier keeps
///   it, Q71): not held here;
/// - a credential held here for the custodian's own agents
///   (`serves = "device"`, the Free login of the migration): listed, never
///   served.
///
/// `None` when the view says nothing (an account the vault does not record
/// yet) or allows it.
pub(crate) fn vault_view_refusal(
    account: &Account,
    this_device: Option<&str>,
) -> Option<InjectionError> {
    use ah_credentials::vault_account::{
        CredentialReuse, EntryState, HolderCustody, HolderServes, IdentitySource,
    };
    let view = account.vault.as_ref()?;
    let inactive = || InjectionError::AccountInactive {
        account: account.name.clone(),
    };
    let not_held = || InjectionError::RotatingCredentialUnsupported {
        account: account.name.clone(),
    };
    // An account merged into another (Q82 rule 5) keeps its entry here, with
    // the key file where it is, and is served under its old name; its
    // credential's own state decides.
    if view.state != EntryState::Active && view.merged_into.is_none() {
        return Some(inactive());
    }
    let local = account
        .credentials
        .iter()
        .find(|credential| credential.in_vault && credential.secret_here())?;
    if local.state != EntryState::Active {
        return Some(inactive());
    }
    let claimed = view.identity.as_ref().filter(|identity| {
        identity.source == IdentitySource::Claims && !identity.provider_account_sha256.is_empty()
    });
    if claimed.is_some_and(|identity| {
        !local.provider_account_sha256.is_empty()
            && local.provider_account_sha256 != identity.provider_account_sha256
    }) {
        return Some(inactive());
    }
    if local.kind == CredentialReuse::Reusable {
        return None;
    }
    let holder = local.holder.as_ref()?;
    if Some(holder.device.as_str()) != this_device
        || holder.custody.unwrap_or(HolderCustody::Held) != HolderCustody::Held
        || holder.serves_or_default() != HolderServes::LlmProxy
    {
        return Some(not_held());
    }
    None
}

/// The hosts an endpoint-bound key of `agent` may be presented on: the
/// endpoint's host, when it is one of the agent's own backend-serviced
/// production hosts (`ah_credentials::endpoint_keys`, G9).
fn endpoint_hosts(agent: AgentSoftware, host: &str) -> Vec<&'static str> {
    agent
        .provider_model()
        .production_redirect_hosts()
        .filter(|provider_host| !provider_host.forward_only && provider_host.host == host)
        .map(|provider_host| provider_host.host)
        .collect()
}

/// Every host an endpoint-bound key (a Goose provider key, a Qwen Code key)
/// can be presented on ([`endpoint_hosts`]), for [`has_injection_rule`].
fn endpoint_key_hosts() -> Vec<&'static str> {
    use ah_credentials::endpoint_keys::{GooseProvider, QWEN_ENDPOINTS, qwen_endpoint_host};
    GooseProvider::ALL
        .iter()
        .flat_map(|provider| endpoint_hosts(AgentSoftware::Goose, provider.host()))
        .chain(
            QWEN_ENDPOINTS.iter().flat_map(|endpoint| {
                endpoint_hosts(AgentSoftware::Qwen, qwen_endpoint_host(endpoint))
            }),
        )
        .collect()
}

/// G9 (decisions Q53 and Q54): the credential of a Goose or Qwen Code
/// account, an API key presented on its provider's or endpoint's host only,
/// with the descriptor that points the device's agent there. `None` for
/// another agent.
fn endpoint_key_credential(
    account: &Account,
    payload: &serde_json::Value,
) -> Option<Result<UpstreamCredential, InjectionError>> {
    use ah_credentials::endpoint_keys::{goose_key, is_model_id, qwen_key};
    use ah_credentials::provider_headers::CredentialInfo;
    let unsupported = || InjectionError::UnsupportedCredential {
        account: account.name.clone(),
        held: None,
    };
    let (provider, key, host, placeholder) = match account.agent {
        AgentSoftware::Goose => {
            let Some(key) = goose_key(payload) else {
                return Some(Err(unsupported()));
            };
            let placeholder = PlaceholderDescriptor::GooseKey {
                provider: key.provider.id().to_string(),
                model: key.model.filter(|model| is_model_id(model)),
            };
            (
                key.provider.header_provider(),
                key.key,
                key.provider.host(),
                placeholder,
            )
        }
        AgentSoftware::Qwen => {
            let key = match qwen_key(payload) {
                Ok(key) => key,
                Err(error) => {
                    tracing::info!(
                        account = %account.name,
                        reason = %error,
                        "a Qwen Code account the remote proxy does not serve"
                    );
                    return Some(Err(unsupported()));
                }
            };
            let host = key.host();
            let placeholder = PlaceholderDescriptor::QwenKey {
                base_url: key.base_url.to_string(),
                model: key.model.filter(|model| is_model_id(model)),
            };
            (ProviderKind::OpenAi, key.key, host, placeholder)
        }
        _ => return None,
    };
    let hosts = endpoint_hosts(account.agent, host);
    if hosts.is_empty() {
        return Some(Err(InjectionError::ProviderNotRouted {
            account: account.name.clone(),
            provider: provider.name(),
        }));
    }
    let mut headers: Vec<(String, String)> =
        provider_headers(provider.name(), &CredentialInfo::api_key(key))
            .into_iter()
            .collect();
    headers.sort();
    Some(Ok(UpstreamCredential {
        account_name: account.name.clone(),
        agent: account.agent,
        provider,
        auth_mode: AuthMode::ApiKey,
        headers,
        hosts,
        refreshed: None,
        placeholder: Some(placeholder),
        mirror_request_header: false,
        google_scopes: None,
    }))
}

/// The upstream credential a stored `account` payload presents.
fn credential_from_payload(
    account: &Account,
    payload: &serde_json::Value,
) -> Result<UpstreamCredential, InjectionError> {
    if let Some(credential) = endpoint_key_credential(account, payload) {
        return credential;
    }
    // G9 (decision Q55): a Copilot account is a GitHub token Copilot CLI
    // presents itself; one it would refuse (a classic or an expiring token)
    // is not served either.
    if account.agent == AgentSoftware::Copilot
        && ah_credentials::copilot_login::stored_token(payload)
            .is_none_or(|token| ah_credentials::copilot_login::servable_token(&token).is_err())
    {
        return Err(InjectionError::UnsupportedCredential {
            account: account.name.clone(),
            held: None,
        });
    }
    let Some((provider, credential)) = credential_info_from_stored(account.agent, payload) else {
        // Say what the account holds (a kind, never a value), so the refusal
        // is not only the code: an OpenCode coding-plan key is the common one.
        let held = (account.agent == AgentSoftware::Opencode)
            .then(|| {
                ah_credentials::provider_headers::describe_unserved_opencode_credential(payload)
            })
            .flatten();
        return Err(InjectionError::UnsupportedCredential {
            account: account.name.clone(),
            held,
        });
    };
    let audience = CredentialAudience::of_stored(account.agent, provider, payload);
    let mut upstream = UpstreamCredential::for_audience(
        account.name.clone(),
        account.agent,
        provider,
        audience,
        &credential,
    )?;
    upstream.placeholder = opencode_placeholder(account.agent, provider, audience, payload)
        .or_else(|| amp_placeholder(account.agent, payload))
        .or_else(|| claude_oauth_token_placeholder(account.agent, provider, credential.auth_mode))
        .or_else(|| {
            // The device's Copilot runs with the placeholder token; the
            // descriptor names the session-scoped host its relay forwards.
            (account.agent == AgentSoftware::Copilot).then_some(PlaceholderDescriptor::Copilot {})
        });
    Ok(upstream)
}

/// The descriptor of a Claude account that is a static subscription token
/// (a minted setup token, or a stored key with the OAuth prefix): the
/// device's Claude Code runs on it in subscription mode, as the token would
/// put it (`CLAUDE_CODE_OAUTH_TOKEN`), rather than as a third-party API
/// credential (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the
/// device's agent sees). A rotating claude.ai login reaches here only when
/// it is held, and its descriptor then comes from its shape
/// ([`HeldBinding::current`]); an Anthropic API key gets none, so the device
/// keeps API-key mode, which is what that account bills as.
fn claude_oauth_token_placeholder(
    agent: AgentSoftware,
    provider: ProviderKind,
    auth_mode: AuthMode,
) -> Option<PlaceholderDescriptor> {
    (agent == AgentSoftware::Claude
        && provider == ProviderKind::Anthropic
        && auth_mode == AuthMode::OAuthSubscription)
        .then_some(PlaceholderDescriptor::ClaudeOauthToken {})
}

/// The descriptor of an Amp account (`specs/Remote-LLM-Proxy-Coverage.md`
/// G6): the device's Amp runs with the placeholder `AMP_API_KEY` whatever
/// the account is, and the descriptor names the session-scoped hosts its
/// relay forwards here. A held OAuth login's descriptor comes from its
/// shape ([`HeldBinding::current`]); this is the API key's.
fn amp_placeholder(
    agent: AgentSoftware,
    payload: &serde_json::Value,
) -> Option<PlaceholderDescriptor> {
    (agent == AgentSoftware::Amp).then(|| PlaceholderDescriptor::Amp {
        oauth: ah_credentials::amp_login::stored_workos_client(payload).is_some(),
    })
}

/// The placeholder a device's OpenCode runs with for an OpenCode account
/// presented as `provider` to `audience` (`specs/Remote-LLM-Proxy-Coverage.md`
/// G5): its gateway's entry for a Zen or Go key, the Copilot entry for the
/// Copilot login, and the provider's entry (`openai`, `anthropic`; a
/// `google` key is refused earlier as `remote_proxy_provider_not_routed`)
/// for a provider API key, so the device's OpenCode runs with that
/// provider's entry alone and its model policy knows the provider (decision
/// Q106 as amended on 2026-11-02). Before the amendment a provider key sent
/// no descriptor: the device's OpenCode was given the placeholder API key of
/// every provider, chose its model from its environment and configuration,
/// and a Zen choice was refused on `opencode.ai`.
fn opencode_placeholder(
    agent: AgentSoftware,
    provider: ProviderKind,
    audience: CredentialAudience,
    payload: &serde_json::Value,
) -> Option<PlaceholderDescriptor> {
    use ah_credentials::opencode_login::{
        COPILOT_PROVIDER, PROVIDER_KEY_PROVIDERS, stored_gateway,
    };
    if agent != AgentSoftware::Opencode {
        return None;
    }
    let provider_id = match (audience, provider) {
        (CredentialAudience::OpenCodeGateway, _) => {
            // A key stored as `OPENCODE_API_KEY` (or bare) is Zen's.
            stored_gateway(payload)
                .map_or(ah_credentials::opencode_login::ZEN_PROVIDER, |gateway| {
                    gateway.provider_id()
                })
        }
        (CredentialAudience::Provider(ProviderKind::GitHub), _) => COPILOT_PROVIDER,
        // The proxy's provider names are OpenCode's provider ids for the
        // keys an OpenCode account may hold (`opencode_provider_key_info`).
        (CredentialAudience::Provider(kind), _)
            if PROVIDER_KEY_PROVIDERS.contains(&kind.name()) =>
        {
            kind.name()
        }
        _ => return None,
    };
    Some(PlaceholderDescriptor::OpencodeKey {
        provider: provider_id.to_string(),
    })
}

/// The limit view the custodian's sync left in the store `config` names
/// (decision Q86), read at each selection; `None` when there is none (the
/// proxy then selects on its own book and load). The proxy never opens the
/// vault (Q75): the view carries no secret.
fn read_view(
    config: &CredentialsConfig,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<ah_credentials::account_limits::view::LimitView> {
    let dir = config.storage_dir().ok()?;
    ah_credentials::account_limits::view::read_limit_view(&dir, now).0
}

/// What `serve-remote` does with a fault once the decision rule
/// ([`crate::proxy::decide_rate_limit_action`]) has decided
/// ([`remote_limit_action`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteLimitAction {
    /// Hold the request until the reset and replay it on the same account.
    Hold,
    /// Re-bind the session to the permitted alternate and replay on it.
    Switch,
    /// Pass the provider's answer on to the agent, for this cause.
    PassOn(PassOnCause),
}

/// Decision Q114 (`specs/Remote-LLM-Proxy-Account-Selection.md` § Runtime
/// switching and wait-out, "wait out, park"): turn the decision rule's
/// `decision` into what `serve-remote` can do, given the time this request
/// was already held (`held`), the agent's hold limit, whether a permitted
/// alternate exists and whether the session is named.
///
/// The proxy cannot park the device's session `Dormant`, so a wait-out is
/// carried out only as a hold, and only when `held` plus the wait fits
/// `hold_limit`. A wait-out it cannot hold switches when an alternate exists,
/// whatever the reset is against the wait-out threshold: the agent would
/// otherwise see the limit (Claude Code ends its turn on it) while a free
/// account is idle. The provider's `429` reaches the agent only when neither
/// a hold nor an alternate is available. A named session never has an
/// alternate (decision Q37); its `named` flag only names the cause.
///
/// The same function decides the switch before sending of
/// [`ConnectionInjection::skip_known_limited`] (`held` zero, an alternate
/// assumed), so the two paths cannot disagree.
pub(crate) fn remote_limit_action(
    decision: &crate::proxy::RateLimitDecision,
    held: std::time::Duration,
    hold_limit: std::time::Duration,
    has_permitted_alternate: bool,
    named: bool,
) -> RemoteLimitAction {
    use crate::proxy::RateLimitDecision;
    let without_alternate = if named {
        PassOnCause::Named
    } else {
        PassOnCause::NoPermittedAlternate
    };
    match decision {
        RateLimitDecision::WaitOut { wait, .. } => {
            if held.saturating_add(*wait) <= hold_limit {
                RemoteLimitAction::Hold
            } else if has_permitted_alternate {
                RemoteLimitAction::Switch
            } else {
                RemoteLimitAction::PassOn(without_alternate)
            }
        }
        // The rule switches only with an alternate; checked again so a
        // switch never happens without one.
        RateLimitDecision::SwitchAccount { .. } if has_permitted_alternate => {
            RemoteLimitAction::Switch
        }
        RateLimitDecision::SwitchAccount { .. } | RateLimitDecision::FailClosed => {
            RemoteLimitAction::PassOn(without_alternate)
        }
        RateLimitDecision::NotACredentialFault => {
            RemoteLimitAction::PassOn(PassOnCause::NotClassified)
        }
    }
}

/// Until when (Unix ms) `name` of `agent` is held back at `now`: by this
/// proxy's own book, or by an account-wide plan window the limit view shows
/// limited with a reset still to come (another device's credential of the
/// account met the limit; Q86).
///
/// Precedence is symmetric per `(window_kind, "")`: for each account-wide plan
/// window, whichever source (`LimitBook` or `LimitView`) has the strictly later
/// observation timestamp wins — so a newer `LimitView` `ok`/`warning` reading
/// clears a stale local per-window hold just as a newer local `allowed` reading
/// overrides a stale `LimitView` limit, and a newer reading with an earlier
/// reset supersedes the older reset timestamp. Non-plan (`overage`) and
/// model-scoped (`!scope.is_empty()`) windows are ignored. Windowless local
/// holds (`HoldKey::Windowless`) have no window key in `LimitView` and stand
/// until they expire or a newer local inference `2xx` clears them.
pub(crate) fn account_limited_until(
    view: Option<&ah_credentials::account_limits::view::LimitView>,
    book: &LimitBook,
    agent: AgentSoftware,
    name: &str,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<i64> {
    let now_ms = now.timestamp_millis();
    let account_id = ah_account_limits::account_id(agent, name);

    let mut view_by_kind: std::collections::HashMap<
        ah_account_limits::WindowKind,
        &ah_credentials::account_limits::view::ViewWindow,
    > = std::collections::HashMap::new();
    if let Some(view) = view {
        for window in view.windows.iter().filter(|w| w.account_id == account_id) {
            if !window.scope.is_empty() {
                continue;
            }
            let Ok(kind) = ah_account_limits::WindowKind::parse(&window.window_kind) else {
                continue;
            };
            if kind == ah_account_limits::WindowKind::Overage {
                continue;
            }
            view_by_kind
                .entry(kind)
                .and_modify(|existing| {
                    if window.observed_at_ms > existing.observed_at_ms {
                        *existing = window;
                    }
                })
                .or_insert(window);
        }
    }

    // Reconcile every account-wide plan window in a single unified pass so one
    // consistent observation timestamp decides between `LimitBook` and
    // `LimitView` (preventing both sides from mutually suppressing each other).
    let local_state = book.account_plan_window_states(agent, name, now_ms);
    let mut max_until = local_state.windowless_until_ms;
    let mut consider = |until: i64| {
        if until > now_ms {
            max_until = Some(max_until.map_or(until, |current| current.max(until)));
        }
    };

    let mut kinds: std::collections::HashSet<ah_account_limits::WindowKind> =
        local_state.plan_windows.keys().copied().collect();
    kinds.extend(view_by_kind.keys().copied());

    for kind in kinds {
        match (local_state.plan_windows.get(&kind), view_by_kind.get(&kind)) {
            (Some(state), None) => {
                if let Some(until) = state.hold_until_ms {
                    consider(until);
                }
            }
            (None, Some(vw)) => {
                if vw.limits_at(now_ms) {
                    if let Some(reset_ms) = vw.reset_at_ms {
                        consider(reset_ms);
                    }
                }
            }
            (Some(state), Some(vw)) => {
                if vw.observed_at_ms > state.observed_at_ms {
                    // LimitView is strictly newer: view decides this window.
                    if vw.limits_at(now_ms) {
                        if let Some(reset_ms) = vw.reset_at_ms {
                            consider(reset_ms);
                        }
                    }
                } else if state.observed_at_ms > vw.observed_at_ms {
                    // LimitBook is strictly newer: book decides this window.
                    if let Some(until) = state.hold_until_ms {
                        consider(until);
                    }
                } else {
                    // Exact timestamp tie: keep whichever side holds.
                    if let Some(until) = state.hold_until_ms {
                        consider(until);
                    }
                    if vw.limits_at(now_ms) {
                        if let Some(reset_ms) = vw.reset_at_ms {
                            consider(reset_ms);
                        }
                    }
                }
            }
            (None, None) => {}
        }
    }

    max_until
}

/// Add to `live` (the proxy's own live load of `candidates`, by name) the
/// sessions other devices report for the same accounts in a fresh limit
/// view (Q86): a workstation's local-mode sessions with its own credential
/// of the account. The proxy's own reports are left out (its count is
/// live), as is a stale view's load.
fn add_other_devices_load(
    live: &mut ah_credentials::LiveSessionCounts,
    candidates: &[Account],
    view: Option<&ah_credentials::account_limits::view::LimitView>,
    now: chrono::DateTime<chrono::Utc>,
) {
    let Some(view) = view else {
        return;
    };
    let others = view.other_load(now, |report| {
        report.reporter == ah_account_limits::PROXY_LOAD_REPORTER
            || report.device_id.starts_with("proxy:")
    });
    for account in candidates {
        if let Some(sessions) =
            others.get(&ah_account_limits::account_id(account.agent, &account.name))
        {
            *live.entry(account.name.clone()).or_insert(0) += sessions;
        }
    }
}

/// The live load of each of `candidates` (the accounts serving one agent),
/// by name: every live session bound to that account, whichever agent's
/// session it is. A binding names an account by name for its session's
/// agent ([`accounts_serving`] over `all`), so an OpenCode session bound to
/// a held Codex login counts toward that login, and so does a Codex session
/// (decision Q39: selection counts load per account across both agents).
pub fn live_load(
    candidates: &[Account],
    all: &[Account],
    live: &super::selection::LiveBindings,
) -> ah_credentials::LiveSessionCounts {
    let mut load = ah_credentials::LiveSessionCounts::new();
    for ((session_agent, name), count) in live {
        let Some(bound) = accounts_serving(all, *session_agent)
            .into_iter()
            .find(|account| &account.name == name)
        else {
            continue;
        };
        if candidates
            .iter()
            .any(|candidate| candidate.agent == bound.agent && candidate.name == bound.name)
        {
            *load.entry(bound.name).or_insert(0) += count;
        }
    }
    load
}

impl UpstreamCredentialSource for RegistryCredentialSource {
    fn resolve<'a>(
        &'a self,
        selection: &'a AccountSelection,
    ) -> BoxFuture<'a, Result<UpstreamCredential, InjectionError>> {
        Box::pin(self.resolve_selection(selection))
    }

    fn select<'a>(
        &'a self,
        request: &'a SelectionRequest,
        book: &'a LimitBook,
    ) -> BoxFuture<'a, Result<SelectedCredential, InjectionError>> {
        Box::pin(self.select_impl(request, book))
    }

    fn permitted<'a>(
        &'a self,
        request: &'a SelectionRequest,
        book: &'a LimitBook,
    ) -> BoxFuture<'a, Result<Vec<(AgentSoftware, String)>, InjectionError>> {
        Box::pin(self.permitted_impl(request, book))
    }

    fn served_accounts(&self) -> BoxFuture<'_, ServedAccounts> {
        Box::pin(async move {
            let config = match self.load_config() {
                Ok(config) => config,
                Err(error) => return ServedAccounts::unreadable(format!("{error:#}")),
            };
            let registry = AccountRegistry::new(config);
            if let Err(error) = registry.load().await {
                return ServedAccounts::unreadable(error);
            }
            let accounts = registry.all_accounts().await;
            let standings = RecordedStandings::new(accounts.iter().map(|account| {
                (
                    account.agent.cli_arg().to_string(),
                    account.name.clone(),
                    ah_credentials::standing::standing_of(account),
                )
            }));
            ServedAccounts {
                accounts: accounts
                    .into_iter()
                    .map(|account| (account.agent, account.name))
                    .collect(),
                standings: Ok(standings),
            }
        })
    }

    /// Each registry account's limit provider (from its registry metadata,
    /// as the account-limits import names it) and its recorded plan tier
    /// (`ah_credentials::account_limits::account_plan_tier`: the telemetry's,
    /// else the stored credential's), read now. An account whose credential
    /// file could not be read is left out, and so keeps the plan it was last
    /// resolved to ([`super::usage_metrics::UsageCounters::set_plans`]): a
    /// passing I/O error must not relabel its counter as `unmapped`, which
    /// would start four series and drop the fit's increment over the change.
    /// A registry or configuration that cannot be read leaves every account
    /// out, for the same reason.
    fn served_plan_tiers(&self) -> BoxFuture<'_, Vec<super::usage_metrics::AccountPlanTier>> {
        Box::pin(async move {
            let Ok(config) = self.load_config() else {
                return Vec::new();
            };
            let registry = AccountRegistry::new(config.clone());
            if registry.load().await.is_err() {
                return Vec::new();
            }
            let mut plans = Vec::new();
            for account in registry.all_accounts().await {
                let plan_tier = match ah_credentials::account_limits::account_plan_tier(
                    &config, &account,
                )
                .await
                {
                    Ok(plan_tier) => plan_tier,
                    Err(error) => {
                        tracing::debug!(
                            account = %account.name,
                            %error,
                            "the account's credential could not be read; its token \
                             counter keeps the plan it had"
                        );
                        continue;
                    }
                };
                let limit_provider = ah_account_limits::limit_provider_for(
                    account.agent,
                    ah_credentials::account_limits::registry_shape(&account),
                );
                plans.push(super::usage_metrics::AccountPlanTier {
                    agent: account.agent,
                    limit_provider: limit_provider.as_str().to_string(),
                    plan_tier,
                    account: account.name,
                });
            }
            plans
        })
    }

    fn settings(&self) -> SelectionSettings {
        self.selection_settings()
    }

    fn limit_view(&self) -> Option<ah_credentials::account_limits::view::LimitView> {
        let config = self.load_config().ok()?;
        read_view(&config, chrono::Utc::now())
    }

    fn health_store(&self) -> Option<PathBuf> {
        self.load_config().ok()?.storage_dir().ok()
    }

    fn load_by_account<'a>(
        &'a self,
        live: &'a super::selection::LiveBindings,
    ) -> BoxFuture<'a, std::collections::HashMap<(AgentSoftware, String), u32>> {
        Box::pin(async move {
            let mut load = std::collections::HashMap::new();
            let Ok(config) = self.load_config() else {
                return load;
            };
            let registry = AccountRegistry::new(config);
            if registry.load().await.is_err() {
                return load;
            }
            let all = registry.all_accounts().await;
            for ((agent, name), count) in live {
                if let Some(account) =
                    accounts_serving(&all, *agent).into_iter().find(|account| &account.name == name)
                {
                    *load.entry((account.agent, account.name.clone())).or_insert(0) += count;
                }
            }
            load
        })
    }
}

/// Read the `[credentials]` table of an Agent Harbor configuration file.
/// A file without the table yields the defaults.
fn read_credentials_config(path: &Path) -> anyhow::Result<CredentialsConfig> {
    use anyhow::Context as _;
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read credentials configuration {}", path.display()))?;
    let document: toml::Table = toml::from_str(&text)
        .map_err(|_| anyhow::anyhow!("{} is not valid TOML", path.display()))?;
    match document.get("credentials") {
        Some(table) => table.clone().try_into().map_err(|_| {
            anyhow::anyhow!(
                "the [credentials] table of {} is not a valid credentials configuration",
                path.display()
            )
        }),
        None => Ok(CredentialsConfig::default()),
    }
}

/// What an operator-initiated switch did ([`RemoteAccounts::operator_switch`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OperatorSwitched {
    /// The account the session was on.
    pub(crate) previous: String,
    /// The account its next request uses.
    pub(crate) account: String,
}

/// Why an operator-initiated switch moved nothing
/// ([`RemoteAccounts::operator_switch`]); the first three are the `409`
/// reasons of `POST /api/v1/sessions/{id}/account-switch`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OperatorSwitchRefusal {
    /// The session was launched with a named account.
    Pinned,
    /// No permitted alternate that is not limited.
    NoAlternate,
    /// The named target cannot be the session's account.
    TargetNotPermitted,
    /// The host could not decide (its credential store is unavailable).
    Failed,
}

/// What account selection and runtime switching share across the
/// connections of one `serve-remote` process: the credential source, the
/// limit book and the capture-session table (for the live load and the
/// affinity records).
pub(crate) struct RemoteAccounts {
    pub(crate) source: Arc<dyn UpstreamCredentialSource>,
    pub(crate) book: Arc<LimitBook>,
    pub(crate) sessions: Arc<CaptureSessions>,
    /// Held from an unnamed capture session's selection until it is issued,
    /// so the next selection counts it in the live load (the per-account cap
    /// under concurrent openings).
    pub(crate) selection_turn: tokio::sync::Mutex<()>,
    /// How a switched session's new account reaches its agent: through the
    /// agent's own login where its measured strategy allows (a shim writes
    /// it), else by substitution (ACS-AREQ1,
    /// `specs/3rd-Party-Agents/Credential-Switching-Shim.md`).
    pub(crate) coordinator: super::switch_coordinator::SwitchCoordinator,
    /// What the admin surface reports of the exchanges served
    /// (`super::observability`).
    pub(crate) traffic: super::observability::TrafficCounters,
    /// The new bindings made, by decision reason and the days to the
    /// account's weekly reset (`MAS-AREQ7`, `super::observability`).
    pub(crate) bindings: super::observability::BindingCounters,
    /// The selection and admission counters of OBS-AREQ17 (EWS11,
    /// `super::observability::SelectionCounters`).
    pub(crate) selection_counters: super::observability::SelectionCounters,
    /// Where the usage record of every inference request goes
    /// (`super::usage_feed`, LRC-AREQ1): the server, when the proxy verifies
    /// tokens with one. Set once; unset, no record is emitted.
    pub(crate) usage: std::sync::OnceLock<Arc<dyn super::usage_feed::UsageSink>>,
    /// The holder of the latest request bodies of each capture session, for
    /// the on-demand context breakdown (`crate::context_breakdown`,
    /// LRC-AREQ4). Set once, when the proxy answers the hub's asks; unset, no
    /// body is kept.
    pub(crate) context: std::sync::OnceLock<Arc<crate::context_breakdown::ContextHolder>>,
    /// The cold-cache loss counters and the account cache ledger they derive
    /// from (`crate::cold_cache_loss`, LOSS-AREQ3). Every inference exchange
    /// of every capture session is recorded in it; `serve-remote` opens it on
    /// a file in its state directory so a restart rebuilds the counters.
    pub(crate) cold_cache: Arc<crate::cold_cache_loss::ColdCacheFeed>,
    /// The usage metrics of every upstream response relayed or replayed
    /// (`super::usage_metrics`, EWS12).
    pub(crate) usage_metrics: super::usage_metrics::UsageCounters,
}

impl RemoteAccounts {
    /// Choose the account of a new capture session for `request` (decision
    /// Q34's order, amended by Q119 and ABG-M1: named, the proxy's affinity
    /// record for the AH session, its record of the agent conversation the
    /// launch continues, the affinity record of the parent a fork child
    /// names in `forked_from`, the device's hint, selection).
    pub(crate) async fn select_for(
        &self,
        request: &CaptureSessionRequest,
        agent: AgentSoftware,
    ) -> Result<SelectedCredential, InjectionError> {
        let session_affinity = self.sessions.affinity(agent, &request.ah_session_id);
        let now = chrono::Utc::now();
        // A reopening of an AH session whose capture session is still live on
        // its affinity account continues that session: no new binding, so no
        // concurrency bound or gate refuses it (`MAS-INV5`).
        let session_affinity_live = session_affinity.as_deref().is_some_and(|account| {
            self.sessions.is_live_on(agent, &request.ah_session_id, account, now)
        });
        let selection = SelectionRequest {
            agent,
            named: request.account.clone(),
            session_affinity,
            session_affinity_live,
            native_session_affinity: request
                .continues_native_session
                .as_deref()
                .and_then(|conversation| self.sessions.native_affinity(agent, conversation)),
            forked_from_affinity: request
                .forked_from
                .as_deref()
                .and_then(|parent| self.sessions.affinity(agent, parent)),
            associated_account: request.associated_account.clone(),
            policy: request.llm_policy.clone(),
            live: self.sessions.live_bindings(now),
            exclude: Vec::new(),
            alternates_only: false,
            launch_class: request.launch_class.unwrap_or(ah_credentials::LaunchClass::Interactive),
            strategy: request.strategy(),
            recency: self.sessions.last_used_by_account(),
        };
        let selected = self.source.select(&selection, &self.book).await;
        self.record_admission(agent, request.account.is_some(), &selected);
        selected
    }

    /// The limit `window` (a limit-event label) that `name` of `agent` (the
    /// account's own agent) has just entered, with what holds at this instant:
    /// the sessions live on this host and the reasons they were bound for, and
    /// the account's 5-hour state (AL48-SEL, read from the snapshot the
    /// selection reads). [`LimitEntry::count`] records it.
    ///
    /// `via_detour` says the response that showed the limit answered a request
    /// detoured to this account (decision Q95): that request's session is
    /// bound to another account, and it is counted as one placed session here.
    pub(crate) fn limit_entry(
        self: &Arc<Self>,
        agent: AgentSoftware,
        name: &str,
        window: &'static str,
        via_detour: bool,
    ) -> LimitEntry {
        let five_hour = ah_credentials::LimitSnapshotSource::five_hour_limit(
            &self.book.snapshots(),
            &ah_account_limits::account_id(agent, name),
        );
        LimitEntry {
            accounts: Arc::clone(self),
            agent,
            name: name.to_string(),
            window,
            five_hour,
            live: self.sessions.live_reasons(chrono::Utc::now()),
            via_detour,
        }
    }

    /// [`Self::limit_entry`], counted now.
    pub(crate) async fn note_limit_entry(
        self: &Arc<Self>,
        agent: AgentSoftware,
        name: &str,
        window: &'static str,
        via_detour: bool,
    ) {
        self.limit_entry(agent, name, window, via_detour).count().await;
    }

    /// Count the admission decision of one capture-session opening of `agent`
    /// (OBS-AREQ17, `admission_decisions_total`): the decision of the account
    /// it bound ([`BindingDecision::admission_decision`]), `deferred` for the
    /// `409` wait, `denied` for an unnamed opening refused otherwise. A named
    /// opening is bound (or refused) without admission (`MAS-INV5`) and counts
    /// nothing; so do affinity and associated bindings.
    fn record_admission(
        &self,
        agent: AgentSoftware,
        named: bool,
        selected: &Result<SelectedCredential, InjectionError>,
    ) {
        use super::selection::{AdmissionCause, AdmissionDecision, AdmissionWindow};
        let decision = match selected {
            Ok(selected) => selected
                .decision
                .admission_decision()
                .map(|(decision, cause)| (decision, cause, selected.decision.admission_window())),
            Err(InjectionError::AdmissionDeferred { cause, .. }) => Some((
                AdmissionDecision::Deferred,
                AdmissionCause::of_deferral(cause),
                AdmissionWindow::of_deferral(cause),
            )),
            // An opening whose candidates are all at the cap is bound by the
            // load fallback, so no refusal is the cap's in today's code.
            Err(_) if !named => Some((
                AdmissionDecision::Denied,
                AdmissionCause::Other,
                AdmissionWindow::None,
            )),
            Err(_) => None,
        };
        if let Some((decision, cause, window)) = decision {
            self.selection_counters
                .record_admission(agent.cli_arg(), decision, cause, window);
        }
    }

    /// Count a new binding of `credential`'s account (`MAS-AREQ7`) and record
    /// it as that account's latest binding in the proxy's store
    /// (`ah_credentials::account_bindings`), where `ah credentials status` on
    /// this host reads whether the weekly reset ordering decided it, and from
    /// which the limit outbox uploads it to the hub (milestone EWS10,
    /// `crate::remote::limit_outbox::LimitObservationOutbox`). A store
    /// that cannot be written is logged and never affects the session.
    pub(crate) async fn record_binding(
        &self,
        credential: &UpstreamCredential,
        decision: &BindingDecision,
    ) {
        let agent = credential.agent();
        self.bindings.record(agent.cli_arg(), credential.account_name(), decision);
        // OBS-AREQ17 item 1: counted at the same point and under the same
        // agent as `account_bindings_total`, so the four outcomes add up to it.
        self.selection_counters
            .record_reset_order(agent.cli_arg(), decision.reset_order);
        // OBS-AREQ17 item 2: a binding made while the account already held as
        // many live sessions as its cap, by the binding's reason.
        if decision.load.is_some_and(AccountLoad::at_or_over_cap) {
            self.selection_counters.record_over_cap(agent.cli_arg(), decision.reason);
        }
        let Some(dir) = self.source.health_store() else {
            return;
        };
        let binding = ah_account_limits::LatestBinding {
            reason: decision.reason.as_str().to_string(),
            reset_ordering_decided: decision.reset_ordering_decided,
            at_ms: chrono::Utc::now().timestamp_millis(),
        };
        let id = ah_account_limits::account_id(agent, credential.account_name());
        if let Err(error) =
            ah_credentials::account_bindings::record_account_binding(&dir, &id, binding).await
        {
            tracing::warn!(%error, "the account's latest binding was not recorded in the store");
            return;
        }
        self.book.report_binding_recorded();
    }

    /// Report this proxy's live load per account, as `schedule` decides
    /// (decision Q86): its open capture sessions bound to each account, as
    /// `load` observations of the reporter [`ah_account_limits::PROXY_LOAD_REPORTER`]
    /// through the limit reporter (sink (c), the server's ingest). A
    /// remote-mode session is counted here only, never by the device that
    /// launched it. Nothing is sent without a reporter.
    pub(crate) async fn report_load(&self, schedule: &mut ah_account_limits::LoadReportSchedule) {
        let now = chrono::Utc::now();
        let live = self.sessions.live_bindings(now);
        let by_account = self.source.load_by_account(&live).await;
        let mut agents = std::collections::HashMap::new();
        let counts: std::collections::HashMap<String, u32> = by_account
            .into_iter()
            .map(|((agent, name), count)| {
                let id = ah_account_limits::account_id(agent, &name);
                agents.insert(id.clone(), agent);
                (id, count)
            })
            .collect();
        let now_ms = now.timestamp_millis();
        let observations: Vec<ah_account_limits::WindowObservation> = schedule
            .due(&counts, now_ms)
            .into_iter()
            .filter_map(|(account_id, sessions)| {
                let agent = agents.get(&account_id).copied().or_else(|| {
                    let (agent, _) = account_id.split_once(':')?;
                    agent.parse::<AgentSoftware>().ok()
                })?;
                let observed = ah_account_limits::ObservedAccount {
                    account_id,
                    agent: agent.cli_arg().to_string(),
                    limit_provider: ah_account_limits::limit_provider_for(agent, None),
                };
                Some(ah_account_limits::load_observation(
                    &observed,
                    ah_account_limits::PROXY_LOAD_REPORTER,
                    sessions,
                    ah_account_limits::LimitSource::ProxyHeader,
                    super::selection::LIMIT_BOOK_DEVICE,
                    now_ms,
                ))
            })
            .collect();
        self.book.report(observations);
    }

    /// The credential of `session`'s bound account
    /// ([`Self::bound_credential`]). A session recorded before proxy-side
    /// selection (no bound account) is bound now.
    pub(crate) async fn credential_for(
        &self,
        session: &CaptureSession,
    ) -> Result<UpstreamCredential, InjectionError> {
        if session.binding().account.is_some() {
            return self.bound_credential(session).await;
        }
        let agent = session.agent();
        let selected = self
            .source
            .select(
                &SelectionRequest {
                    live: self.sessions.live_bindings(chrono::Utc::now()),
                    policy: session.llm_policy().cloned(),
                    ..SelectionRequest::unnamed(agent)
                },
                &self.book,
            )
            .await?;
        let account = selected.credential.account_name().to_string();
        self.sessions.rebind_session(session, &account, selected.reason);
        Ok(selected.credential)
    }

    /// The credential of the account `session` is bound to now.
    ///
    /// Decision Q118 (`specs/Remote-LLM-Proxy-Account-Selection.md` § Which
    /// account a session gets): when that account was removed from the
    /// proxy host's registry or is not active, an unnamed session is moved
    /// to the account a new session of its AH session would get without it
    /// ([`Self::rebind_lost`]), so its agent is served without a relaunch;
    /// a named session (`--account`) is never moved, and its refusal stands.
    pub(crate) async fn bound_credential(
        &self,
        session: &CaptureSession,
    ) -> Result<UpstreamCredential, InjectionError> {
        let selection = session.selection();
        let error = match self.source.resolve(&selection).await {
            Ok(credential) => return Ok(credential),
            Err(error) => error,
        };
        match (&selection.account, lost_binding(&error)) {
            (Some(lost), Some((reason, how))) if !session.is_named() => {
                self.rebind_lost(session, lost, reason, how).await
            }
            _ => Err(error),
        }
    }

    /// Move `session` off `lost`, the account it was bound to, which can no
    /// longer serve it (`reason`, `how`): to the account the scored
    /// selection chooses for an unnamed session of its agent under its
    /// policy, without `lost` and without any hint (decision Q118). With
    /// none, [`InjectionError::BoundAccountLost`] names the cause.
    ///
    /// Unlike [`Self::alternate_for`] a limited account is not ruled out:
    /// the session has no account to stay on, and a limited one serves it
    /// once its window resets (the limit's own hold, switch and `429`
    /// apply), as it would serve a new session of the same AH session.
    ///
    /// Serialized with the selections of new sessions, so connections of
    /// one session that meet the loss together move it once, and the move
    /// counts in the live load of the next selection.
    async fn rebind_lost(
        &self,
        session: &CaptureSession,
        lost: &str,
        reason: SwitchReason,
        how: &'static str,
    ) -> Result<UpstreamCredential, InjectionError> {
        let _turn = self.selection_turn.lock().await;
        // Another connection of the session moved it while this one waited:
        // its account serves this connection too, unless that account has
        // been lost in turn, in which case the session moves off it here,
        // still under the turn (no other connection can move it meanwhile).
        let selection = session.selection();
        let (lost, reason, how) = if selection.account.as_deref() == Some(lost) {
            (lost.to_string(), reason, how)
        } else {
            let error = match self.source.resolve(&selection).await {
                Ok(credential) => return Ok(credential),
                Err(error) => error,
            };
            match (selection.account, lost_binding(&error)) {
                (Some(now_lost), Some((reason, how))) => (now_lost, reason, how),
                _ => return Err(error),
            }
        };
        let agent = session.agent();
        let request = SelectionRequest {
            policy: session.llm_policy().cloned(),
            live: self.sessions.live_bindings(chrono::Utc::now()),
            exclude: vec![lost.clone()],
            ..SelectionRequest::unnamed(agent)
        };
        let lost_error = || InjectionError::BoundAccountLost {
            agent: agent.cli_arg().to_string(),
            account: lost.to_string(),
            lost: how,
        };
        let selected = match self.source.select(&request, &self.book).await {
            Ok(selected) => selected,
            // No account, or none of the others can be presented now: the
            // loss is the cause the agent is told.
            Err(InjectionError::NoAccount { .. }) => return Err(lost_error()),
            Err(error) if error.is_account_specific() => return Err(lost_error()),
            // A refusal that holds for every account (the policy, the
            // store) names its own cause.
            Err(error) => return Err(error),
        };
        self.rebind(session, selected.credential.account_name(), &lost, reason);
        Ok(selected.credential)
    }

    /// Re-bind `session` from `from` to `to`: the durable binding, the AH
    /// session's affinity record and the `account_switched` event (decision
    /// Q37), counted by the switch coordinator (`specs/Remote-LLM-Proxy.md`
    /// § Switching counters).
    fn rebind(&self, session: &CaptureSession, to: &str, from: &str, reason: SwitchReason) {
        // The affinity record first, `session.json` after (ABG-M1).
        self.sessions.rebind_session(session, to, SelectionReason::Switched);
        self.coordinator.record_switch(session.agent(), reason);
        session.record_event(&AccountEventLine {
            at: chrono::Utc::now(),
            event: "account_switched".to_string(),
            account: to.to_string(),
            from_account: Some(from.to_string()),
            reason: reason.as_str().to_string(),
            reset_at_ms: None,
            wait_seconds: None,
        });
    }

    /// A permitted alternate for `session`, away from every account in
    /// `tried` (the current one and those this request was sent on): the
    /// scored selection under the session's policy, never a limited account
    /// (decisions Q37, Q94). `None` for a named session or when none exists.
    async fn alternate_for(
        &self,
        session: &CaptureSession,
        tried: &[String],
    ) -> Option<SelectedCredential> {
        if session.is_named() {
            return None;
        }
        let agent = session.agent();
        let request = SelectionRequest {
            policy: session.llm_policy().cloned(),
            live: self.sessions.live_bindings(chrono::Utc::now()),
            exclude: tried.to_vec(),
            alternates_only: true,
            ..SelectionRequest::unnamed(agent)
        };
        match self.source.select(&request, &self.book).await {
            Ok(selected) => Some(selected),
            Err(error) => {
                // At info (decision Q114): without an alternate a limit the
                // hold cannot serve reaches the agent, and this line says
                // why. The code is a fixed selection code; no credential.
                tracing::info!(
                    device_id = %session.device_id(),
                    ah_session_id = %session.ah_session_id(),
                    capture_session_id = %session.id(),
                    agent = agent.cli_arg(),
                    tried = tried.len(),
                    code = error.code(),
                    "no permitted alternate account"
                );
                None
            }
        }
    }

    /// The operator-initiated switch of `session`
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Operator-initiated
    /// switch): move it to `target`, or, with none, to the account `strategy`
    /// chooses under the session's policy, excluding the current and the
    /// limited accounts. Performed before any fault, for the session's next
    /// request: every connection of the session reads its binding again at its
    /// next request ([`ConnectionInjection::current_credential`]) while a
    /// request in flight finishes on the old account. Re-bound as a fault's
    /// switch is: the durable binding, the AH session's affinity record, the
    /// `account_switched` event (reason `operator`) and the switch counter.
    ///
    /// Refused, with nothing moved: a session launched with a named account
    /// ([`OperatorSwitchRefusal::Pinned`]); no permitted alternate that is
    /// not limited ([`OperatorSwitchRefusal::NoAlternate`]); a target the
    /// policy does not permit, that is limited or unhealthy, that the host
    /// cannot present, or that already is the session's account
    /// ([`OperatorSwitchRefusal::TargetNotPermitted`]).
    ///
    /// Serialized with the selections of new sessions and the other moves of
    /// sessions (the selection turn), so the switch counts in the live load of
    /// the next selection and two switches of one session do not interleave.
    pub(crate) async fn operator_switch(
        &self,
        session: &CaptureSession,
        target: Option<&str>,
        strategy: ah_domain_types::AccountStrategy,
    ) -> Result<OperatorSwitched, OperatorSwitchRefusal> {
        if session.is_named() {
            return Err(OperatorSwitchRefusal::Pinned);
        }
        let _turn = self.selection_turn.lock().await;
        let agent = session.agent();
        let now = chrono::Utc::now();
        // A session recorded before proxy-side selection has no account yet:
        // it is bound now, so there is an account to move away from.
        if session.binding().account.is_none() {
            self.credential_for(session).await.map_err(|_| OperatorSwitchRefusal::Failed)?;
        }
        let Some(previous) = session.binding().account else {
            return Err(OperatorSwitchRefusal::Failed);
        };
        let selected = match target {
            Some(target) => {
                if target == previous {
                    return Err(OperatorSwitchRefusal::TargetNotPermitted);
                }
                // A named choice is checked against the session's policy and
                // resolved to a credential by the one selection path.
                let request = SelectionRequest {
                    named: Some(target.to_string()),
                    policy: session.llm_policy().cloned(),
                    ..SelectionRequest::unnamed(agent)
                };
                let selected =
                    self.source.select(&request, &self.book).await.map_err(
                        |error| match error {
                            InjectionError::CredentialStoreUnavailable => {
                                OperatorSwitchRefusal::Failed
                            }
                            _ => OperatorSwitchRefusal::TargetNotPermitted,
                        },
                    )?;
                // A target that is limited or unhealthy cannot continue the
                // session, as an alternate never is.
                let account = selected.credential.account_name();
                let credential_agent = selected.credential.agent();
                if self.book.is_unhealthy(credential_agent, account)
                    || account_limited_until(
                        self.source.limit_view().as_ref(),
                        &self.book,
                        credential_agent,
                        account,
                        now,
                    )
                    .is_some()
                {
                    return Err(OperatorSwitchRefusal::TargetNotPermitted);
                }
                selected
            }
            None => {
                let request = SelectionRequest {
                    policy: session.llm_policy().cloned(),
                    live: self.sessions.live_bindings(now),
                    exclude: vec![previous.clone()],
                    alternates_only: true,
                    strategy,
                    recency: self.sessions.last_used_by_account(),
                    ..SelectionRequest::unnamed(agent)
                };
                self.source.select(&request, &self.book).await.map_err(|error| match error {
                    InjectionError::CredentialStoreUnavailable => OperatorSwitchRefusal::Failed,
                    _ => OperatorSwitchRefusal::NoAlternate,
                })?
            }
        };
        let account = selected.credential.account_name().to_string();
        self.rebind(session, &account, &previous, SwitchReason::Operator);
        Ok(OperatorSwitched { previous, account })
    }

    /// When every account `session` may use is limited at `now_ms`, the
    /// earliest time (Unix ms) one of them is released; `None` when one is
    /// not limited, when the session is named (its own account's answer
    /// stands), or when the accounts cannot be read (decision Q94).
    async fn earliest_release(&self, session: &CaptureSession, now_ms: i64) -> Option<i64> {
        if session.is_named() {
            return None;
        }
        let request = SelectionRequest {
            policy: session.llm_policy().cloned(),
            ..SelectionRequest::unnamed(session.agent())
        };
        let permitted = self.source.permitted(&request, &self.book).await.ok()?;
        // Another device's limit of an account holds here too (Q86).
        let view = self.source.limit_view();
        let now = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms)?;
        let mut earliest: Option<i64> = None;
        for (agent, name) in &permitted {
            // An unhealthy account (decision Q95) serves no retry and has no
            // reset: it neither holds the earliest release back nor names it.
            if self.book.is_unhealthy(*agent, name) {
                continue;
            }
            let until = account_limited_until(view.as_ref(), &self.book, *agent, name, now)?;
            earliest = Some(earliest.map_or(until, |earliest| earliest.min(until)));
        }
        earliest
    }
}

/// The agent's own conversation id a request of `agent` names in its headers
/// (decision Q119), uncanonicalized; `None` for an agent that names none or
/// a request without it:
///
/// - Claude Code: `X-Claude-Code-Session-Id`, its session id, the one
///   `--session-id`, `--resume` and `--fork-session` speak of (a fork's
///   requests name the fork's new id; its sub-agents share the session's);
/// - Codex: `thread-id`, the thread id `codex resume|fork <id>` names, else
///   `session-id` (`build_session_headers` in
///   `third-party/codex/codex-rs/codex-api/src/requests/headers.rs`, sent on
///   HTTP requests and on the Responses WebSocket handshake alike).
pub(crate) fn agent_conversation_id(
    agent: AgentSoftware,
    headers: &[(String, String)],
) -> Option<&str> {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
            .filter(|value| !value.is_empty())
    };
    match agent {
        AgentSoftware::Claude => header("x-claude-code-session-id"),
        AgentSoftware::Codex => header("thread-id").or_else(|| header("session-id")),
        _ => None,
    }
}

/// The upstream rewriting of one authenticated connection: the capture
/// session its requests are attributed to, and the credential of the
/// account the session is bound to.
///
/// The credential is looked up again for every request: a held login's
/// current access token ([`UpstreamCredential::for_request`]), and the
/// session's account itself, which a runtime switch on any of the
/// session's connections may have changed.
pub(crate) struct ConnectionInjection {
    credential: std::sync::Mutex<UpstreamCredential>,
    session: Arc<CaptureSession>,
    accounts: Arc<RemoteAccounts>,
    /// The account a held request waits on (for `limit_wait_completed`).
    holding: std::sync::Mutex<Option<String>>,
    /// The credentials of the accounts a request was detoured to
    /// ([`ReplayDecision::Detour`], decision Q95), by account name: looked
    /// up again by the detoured attempt and by the hooks that observe its
    /// answer. At most one per account the session may use.
    detours: std::sync::Mutex<std::collections::HashMap<String, UpstreamCredential>>,
}

impl ConnectionInjection {
    pub(crate) fn new(
        credential: UpstreamCredential,
        session: Arc<CaptureSession>,
        accounts: Arc<RemoteAccounts>,
    ) -> Self {
        Self {
            credential: std::sync::Mutex::new(credential),
            session,
            accounts,
            holding: std::sync::Mutex::new(None),
            detours: std::sync::Mutex::default(),
        }
    }

    fn credential(&self) -> UpstreamCredential {
        self.credential.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }

    /// The credential an attempt was sent with: the detour's (`detour`
    /// names its account), else the connection's.
    fn attempt_credential(&self, detour: Option<&str>) -> UpstreamCredential {
        detour
            .and_then(|account| {
                self.detours
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(account)
                    .cloned()
            })
            .unwrap_or_else(|| self.credential())
    }

    /// Record the finished inference exchange in the account cache ledger and
    /// count it if it was a cold-cache loss (LOSS-AREQ3,
    /// `crate::cold_cache_loss`).
    ///
    /// The turn belongs to the AH session, which outlives the capture
    /// sessions a relay reopens and the accounts a runtime switch moves it
    /// between, so a switch shows up as the account changing within one
    /// session. The account is the one the last attempt was presented as (a
    /// detour's, decision Q95), the one whose cache the provider served. The
    /// upstream partition fingerprint is the account itself: two accounts of
    /// one organization may share a cache, but nothing here says so, and
    /// naming them apart errs toward the `account_switch` cause the ledger
    /// records, never toward inventing a loss. A ledger write that fails is
    /// logged and never affects the exchange.
    fn record_cold_cache(
        &self,
        capture: &MitmCapture,
        request_body: &[u8],
        response_body: &[u8],
        detour: Option<&str>,
    ) {
        let credential = self.attempt_credential(detour);
        let account = credential.account_name();
        let resolved = crate::account_cache::ResolvedCredential {
            id: account.to_string(),
            upstream_account_fingerprint: format!("{}:{account}", credential.agent().cli_arg()),
            source: crate::account_cache::CredentialSource::Launcher,
            rewritten_headers: Vec::new(),
        };
        let record = self.session.record();
        let exchange = crate::account_cache::ObservedExchange {
            session_id: &record.ah_session_id,
            credential: &resolved,
            origin_host: &capture.origin_host,
            method: &capture.method,
            // The path without its query: the ledger names the dialect by it
            // and keeps nothing else of the target.
            path: capture.path.split(['?', '#']).next().unwrap_or(""),
            status: capture.status,
            request_body,
            response_body,
            retry_after: None,
            latency_ms: capture.timing.latency_ms,
        };
        if let Err(error) = self.accounts.cold_cache.record(exchange) {
            tracing::warn!(%error, "cannot record the exchange in the account cache ledger");
        }
    }

    /// The account an attempt is presented as: a detour's, else the
    /// session's bound one now.
    fn attempt_identity(&self, detour: Option<&str>) -> crate::mitm::AttemptAccount {
        let credential = self.attempt_credential(detour);
        crate::mitm::AttemptAccount {
            agent: credential.agent().cli_arg().to_string(),
            account: credential.account_name().to_string(),
        }
    }

    /// Count one upstream response in the usage metrics (EWS12), under the
    /// account `attempt` was sent on.
    fn record_usage_metrics(
        &self,
        origin_host: &str,
        path: &str,
        status: u16,
        request_body: &[u8],
        response_body: &[u8],
        attempt: &crate::mitm::AttemptAccount,
    ) {
        self.accounts.usage_metrics.record(&super::usage_metrics::UsageExchange {
            agent: &attempt.agent,
            account: &attempt.account,
            origin_host,
            path: path.split(['?', '#']).next().unwrap_or(""),
            status,
            request_body,
            response_body,
        });
    }

    fn set_credential(&self, credential: UpstreamCredential) {
        *self.credential.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = credential;
    }

    /// The credential of the session's bound account now: the cached one,
    /// or, after a switch made on another connection, the new account's.
    async fn current_credential(&self) -> Result<UpstreamCredential, InjectionError> {
        let cached = self.credential();
        let bound = self.session.binding().account;
        if bound.as_deref().is_none_or(|bound| bound == cached.account_name()) {
            return Ok(cached);
        }
        // Decision Q118: an account removed or made inactive since moves an
        // unnamed session here too.
        let fresh = self.accounts.bound_credential(&self.session).await?;
        self.set_credential(fresh.clone());
        Ok(fresh)
    }

    /// A refusal answered inside the tunnel: the error's status, its
    /// `Retry-After` and the JSON body `{"error", "message"}`.
    fn refusal(&self, error: &InjectionError) -> UpstreamRefusal {
        tracing::info!(
            capture_session_id = %self.session.id(),
            code = error.code(),
            error = %error,
            "refused a proxied request"
        );
        UpstreamRefusal {
            status: error.http_status(),
            retry_after_secs: error.retry_after_secs(),
            content_type: "application/json",
            body: error.json_body(),
        }
    }

    /// The `403` [`super::path_policy::PATH_REFUSED`] refusal of a request
    /// outside its host's allowlist (decision Q42). The log names the path,
    /// never the query or the body, which can carry identifiers.
    fn path_refusal(&self, origin_host: &str, method: &str, path: &str) -> UpstreamRefusal {
        tracing::info!(
            capture_session_id = %self.session.id(),
            host = %origin_host,
            method = %method,
            path = %path,
            code = super::path_policy::PATH_REFUSED,
            "refused a request outside the injected host's allowlist; nothing was forwarded"
        );
        UpstreamRefusal {
            status: 403,
            retry_after_secs: None,
            content_type: "application/json",
            body: super::path_policy::refusal_body(origin_host, method, path),
        }
    }

    /// Decision Q45: the answer to a device's Cursor API-key exchange
    /// (`POST api2.cursor.sh/auth/exchange_user_api_key`). Nothing is
    /// forwarded:
    ///
    /// - for a session whose account is not a Cursor account, the request is
    ///   refused like any path outside the allowlist;
    /// - an exchange of anything but the remote-mode placeholder key is
    ///   refused `403` [`DEVICE_API_KEY_REFUSED`];
    /// - otherwise the session's account must be servable now (an API key is
    ///   exchanged on this host first when due, so a refused key answers its
    ///   own code here), and the answer is `cursor-agent`'s exchange shape
    ///   with placeholders: an unsigned JWT-shaped access token whose `exp`
    ///   is a year ahead (the CLI exchanges again only within 300 seconds of
    ///   it) and the placeholder refresh token, which the CLI never presents.
    async fn answer_cursor_exchange(
        &self,
        origin_host: &str,
        method: &str,
        path: &str,
        headers: &[(String, String)],
    ) -> UpstreamRefusal {
        if self.credential().provider() != ProviderKind::Cursor {
            return self.path_refusal(origin_host, method, path);
        }
        if !self.accounts.source.settings().interventions.answer_auth {
            return self.refusal(&InjectionError::AuthAnswersDisabled {
                account: self.credential().account_name().to_string(),
            });
        }
        let presented = headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .and_then(|(_, value)| {
                let (scheme, token) = value.trim().split_once(' ')?;
                scheme.eq_ignore_ascii_case("bearer").then(|| token.trim())
            });
        if presented != Some(ah_credentials::cursor_login::PLACEHOLDER_API_KEY) {
            tracing::info!(
                capture_session_id = %self.session.id(),
                code = DEVICE_API_KEY_REFUSED,
                "refused a Cursor API-key exchange that does not carry the placeholder; nothing \
                 was forwarded"
            );
            return UpstreamRefusal {
                status: 403,
                retry_after_secs: None,
                content_type: "application/json",
                body: serde_json::json!({
                    "error": DEVICE_API_KEY_REFUSED,
                    "message": "the remote LLM proxy exchanges only the remote-mode placeholder \
                                API key; the proxy host holds the account's credential. Remove \
                                the Cursor API key from the device's environment and arguments",
                })
                .to_string(),
            };
        }
        // As for a forwarded request: an expired or evicted session serves
        // nothing more.
        if let Err(error) = self.session.touch() {
            return UpstreamRefusal {
                status: 502,
                retry_after_secs: None,
                content_type: "application/json",
                body: serde_json::json!({ "error": error.code(), "message": error.to_string() })
                    .to_string(),
            };
        }
        let current = match self.current_credential().await {
            Ok(current) => current,
            Err(error) => return self.refusal(&error),
        };
        if let Err(error) = current.for_request().await {
            return self.refusal(&error);
        }
        let now = chrono::Utc::now();
        tracing::info!(
            capture_session_id = %self.session.id(),
            account = %current.account_name(),
            "answered a Cursor API-key exchange with a placeholder token"
        );
        UpstreamRefusal {
            status: 200,
            retry_after_secs: None,
            content_type: "application/json",
            body: serde_json::json!({
                "accessToken": ah_credentials::held_placeholder::placeholder_access_token(now),
                "refreshToken": ah_credentials::held_placeholder::PLACEHOLDER_REFRESH_TOKEN,
            })
            .to_string(),
        }
    }

    /// The headers of a request presented with `credential`: the agent's
    /// `headers` with the credential applied, and the credential's version.
    async fn headers_with(
        &self,
        credential: &UpstreamCredential,
        origin_host: &str,
        headers: &[(String, String)],
    ) -> Result<UpstreamHeaders, UpstreamRefusal> {
        // The listener checked the CONNECT / base-URL host already and the
        // tunnel is bound to it; this re-check keeps the rule local to the
        // credential (and covers a switched or detoured account).
        if !credential.serves_host(origin_host) {
            return Err(self.refusal(&InjectionError::HostNotServed {
                account: credential.account_name().to_string(),
                host: origin_host.to_string(),
            }));
        }
        // RLP-AREQ9: a Google login known to lack the host's scope is refused
        // here with the fix, rather than forwarded to a refusal agy answers
        // by signing its placeholder login out.
        if let Some(error) = credential.missing_google_scope(origin_host) {
            return Err(self.refusal(&error));
        }
        // ACS-M2, read at every request so that an edit of the proxy host's
        // configuration applies to open tunnels too. Under `substitution =
        // "recorded"` every request the proxy presents a credential in is a
        // substitution (the device's agent holds a placeholder), so a
        // session whose agent version records no source study or blessing is
        // served nothing.
        let interventions = self.accounts.source.settings().interventions;
        if !interventions.borrowed_logins && credential.agent() != self.session.agent() {
            return Err(self.refusal(&InjectionError::BorrowedLoginDisabled {
                account: credential.account_name().to_string(),
                owner: credential.agent().cli_arg().to_string(),
                agent: self.session.agent().cli_arg().to_string(),
            }));
        }
        if !interventions.answer_auth && credential.needs_auth_answers() {
            return Err(self.refusal(&InjectionError::AuthAnswersDisabled {
                account: credential.account_name().to_string(),
            }));
        }
        if interventions.substitution_recorded_only {
            if let Err(version) = self
                .accounts
                .coordinator
                .intervention_recorded(self.session.id(), self.session.agent())
            {
                return Err(self.refusal(&InjectionError::InterventionNotRecorded {
                    agent: self.session.agent().cli_arg().to_string(),
                    version: version.unwrap_or_else(|| "(unknown version)".to_string()),
                }));
            }
        }
        let (presented, credential_generation) =
            credential.for_request().await.map_err(|error| self.refusal(&error))?;
        Ok(UpstreamHeaders {
            headers: presented.apply(headers),
            credential_generation,
        })
    }

    fn event(&self, event: &str, account: &str, reason: &str) -> AccountEventLine {
        AccountEventLine {
            at: chrono::Utc::now(),
            event: event.to_string(),
            account: account.to_string(),
            from_account: None,
            reason: reason.to_string(),
            reset_at_ms: None,
            wait_seconds: None,
        }
    }

    /// Move the session from `from` to the account of `credential`: the
    /// durable binding, the AH session's affinity record, this connection's
    /// credential and the `account_switched` event (decision Q37), counted
    /// by the switch coordinator (`specs/Remote-LLM-Proxy.md` § Switching
    /// counters).
    fn switch_to(&self, credential: UpstreamCredential, from: &str, reason: SwitchReason) {
        let to = credential.account_name().to_string();
        self.set_credential(credential);
        self.accounts.rebind(&self.session, &to, from, reason);
    }

    /// The session was just switched to `to`'s account by a fault to a
    /// pending request: ask the switch coordinator how the agent gets the
    /// new account (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`
    /// § Sequence). `Some` is M1's retryable answer or M1′'s `401` for the
    /// request (the shim acknowledged writing the new login); `None` serves
    /// the request by substitution. A session without a shim is substituted
    /// without asking anything.
    async fn coordinate_switch(
        &self,
        to: &UpstreamCredential,
        retry_of: Option<&str>,
    ) -> Option<LocalAnswer> {
        use super::switch_coordinator::SwitchAnswer;
        let coordinator = &self.accounts.coordinator;
        if !coordinator.has_shim(self.session.id()) {
            coordinator.substitute_without_shim(self.session.agent());
            return None;
        }
        // A held login's placeholder is known once its current credential
        // was looked up.
        let placeholder = match to.placeholder() {
            Some(placeholder) => Some(placeholder.clone()),
            None => to
                .for_request()
                .await
                .ok()
                .and_then(|(current, _)| current.placeholder().cloned()),
        };
        let account = to.account_name().to_string();
        match coordinator
            .on_switch(
                self.session.id(),
                self.session.agent(),
                &account,
                placeholder.as_ref(),
                retry_of,
                chrono::Utc::now(),
            )
            .await
        {
            SwitchAnswer::Retryable(answer) => {
                self.session
                    .record_event(&self.event("switch_ordered", &account, "native_file"));
                Some(LocalAnswer {
                    status: answer.status,
                    content_type: answer.content_type,
                    body: answer.body,
                })
            }
            // M1′ (decision Q1): the shim acknowledged the new login, so the
            // request is answered with the measured `401`. It is this
            // proxy's own answer, never an upstream status: it reaches no
            // health record (decision Q95 counts provider `401`s, which only
            // `decide_replay` and `observe_upstream_status` see).
            SwitchAnswer::CredentialError(answer) => {
                self.session.record_event(&self.event(
                    "switch_ordered",
                    &account,
                    "native_file_credential_error",
                ));
                Some(LocalAnswer {
                    status: answer.status,
                    content_type: answer.content_type,
                    body: answer.body,
                })
            }
            // Another request pending on the old account met the same switch:
            // answered as the first was, without a new order.
            SwitchAnswer::Reanswer {
                answer,
                credential_error,
            } => {
                self.session.record_event(&self.event(
                    "switch_answered",
                    &account,
                    if credential_error {
                        "native_file_credential_error"
                    } else {
                        "native_file"
                    },
                ));
                Some(LocalAnswer {
                    status: answer.status,
                    content_type: answer.content_type,
                    body: answer.body,
                })
            }
            SwitchAnswer::Substitute(reason) => {
                self.session.record_event(&self.event(
                    "switch_substituted",
                    &account,
                    reason.as_str(),
                ));
                None
            }
        }
    }

    /// Decision Q119: record the agent conversation this request names
    /// ([`agent_conversation_id`]) against the account the session is bound
    /// to, so a later launch that continues the conversation
    /// (`continues_native_session`) lands on the account that holds its
    /// prompt cache. A request that names no conversation records nothing.
    fn observe_conversation(&self, headers: &[(String, String)]) {
        let Some(conversation) = agent_conversation_id(self.session.agent(), headers) else {
            return;
        };
        if let Some(account) = self.session.binding().account {
            self.accounts.sessions.note_conversation(&self.session, conversation, &account);
        }
    }

    /// Step 4 of the shim's sequence: the first request after an ordered
    /// switch that carries the account identity tells whether the agent
    /// adopted the new login (`switch_adopted`) or kept the old one
    /// (`switch_not_adopted`, with the agent version, which is substituted
    /// from then on). Either way the request is sent with the session's
    /// current credential, so a request that kept the old identity is
    /// served by substitution.
    fn observe_switch_adoption(&self, headers: &[(String, String)], body: &[u8]) {
        use super::switch_coordinator::Adoption;
        match self.accounts.coordinator.observe_request(self.session.id(), headers, body) {
            Some(Adoption::Adopted { account }) => {
                self.session
                    .record_event(&self.event("switch_adopted", &account, "native_file"));
            }
            Some(Adoption::NotAdopted { account, version }) => {
                let reason = format!("agent_version {version}");
                self.session.record_event(&self.event("switch_not_adopted", &account, &reason));
            }
            None => {}
        }
    }

    /// Decision Q94: `current` is an account the limit book holds as limited
    /// (a request of this or another session met its limit) and the decision
    /// rule would switch away from it rather than wait it out: switch to a
    /// permitted alternate before anything is sent, so the request costs the
    /// limited account no upstream attempt. Decision Q114: so does a reset
    /// within the wait-out threshold that the agent's hold limit cannot wait
    /// for ([`remote_limit_action`]). Otherwise `current` unchanged (a reset
    /// the hold can wait for is still waited out on it, and with no
    /// alternate its own answer decides).
    async fn skip_known_limited(&self, current: UpstreamCredential) -> UpstreamCredential {
        use crate::proxy::decide_rate_limit_action;
        if self.session.is_named() {
            return current;
        }
        let now_time = chrono::Utc::now();
        let now = now_time.timestamp_millis();
        let account = current.account_name().to_string();
        // Decision Q95: an unhealthy account (401s persisted, or a second
        // channel confirmed them) has no reset to wait for; the session moves
        // to a permitted alternate before anything is sent. With none, its
        // own answer decides (and a success heals it, unless its organization
        // refused it).
        if self.accounts.book.is_unhealthy(current.agent(), &account) {
            return match self
                .accounts
                .alternate_for(&self.session, std::slice::from_ref(&account))
                .await
            {
                Some(alternate) => {
                    tracing::info!(
                        capture_session_id = %self.session.id(),
                        from = %account,
                        to = %alternate.credential.account_name(),
                        "the session's account is unhealthy; switched before sending"
                    );
                    self.switch_to(
                        alternate.credential.clone(),
                        &account,
                        SwitchReason::AccountUnhealthy,
                    );
                    alternate.credential
                }
                None => current,
            };
        }
        // Known limited by this proxy's book, or by another device whose
        // credential of the account met the limit (the limit view, Q86).
        let view = self.accounts.source.limit_view();
        let Some(until) = account_limited_until(
            view.as_ref(),
            &self.accounts.book,
            current.agent(),
            &account,
            now_time,
        ) else {
            return current;
        };
        let fault = ah_credentials::UpstreamFault::TimeBoundedLimit(ah_credentials::LimitReset {
            reset_at_ms: u64::try_from(until).unwrap_or(0),
            exhausted: Vec::new(),
            source: ah_credentials::ResetSource::CachedTelemetry,
        });
        let settings = self.accounts.source.settings();
        let policy =
            RateLimitWaitPolicy::for_agent(Some(self.session.agent()), settings.wait_out_up_to);
        let now_ms = u64::try_from(now).unwrap_or(0);
        // Asked as if an alternate exists: whether one does is looked up only
        // when the answer is a switch.
        let decision = decide_rate_limit_action(&fault, now_ms, &policy, true);
        if remote_limit_action(
            &decision,
            std::time::Duration::ZERO,
            policy.client_hold_limit,
            true,
            false,
        ) != RemoteLimitAction::Switch
        {
            return current;
        }
        match self.accounts.alternate_for(&self.session, std::slice::from_ref(&account)).await {
            Some(alternate) => {
                tracing::info!(
                    capture_session_id = %self.session.id(),
                    from = %account,
                    to = %alternate.credential.account_name(),
                    "the session's account is known to be limited; switched before sending"
                );
                self.switch_to(
                    alternate.credential.clone(),
                    &account,
                    SwitchReason::KnownLimited,
                );
                alternate.credential
            }
            None => current,
        }
    }

    /// Count, and log at info, one provider `429` passed on to the agent for
    /// `cause` (decision Q114; `specs/Remote-LLM-Proxy.md` § Switching
    /// counters). The log names the capture session and the account the
    /// session is bound to, never a credential.
    fn count_passed_on(&self, cause: PassOnCause) {
        let agent = self.session.agent();
        self.accounts.coordinator.record_passed_on(agent, cause);
        tracing::info!(
            capture_session_id = %self.session.id(),
            agent = agent.cli_arg(),
            account = %self.credential().account_name(),
            cause = cause.as_str(),
            "passed a 429 on to the agent"
        );
    }

    /// The provider's answer passed on to the agent. A `429` when every
    /// account the session may use is limited names the earliest of their
    /// resets, the soonest the agent's retry can be served, everywhere the
    /// agent reads a reset ([`earliest_reset_rewrite`], decision Q94).
    ///
    /// Decision Q114: every `429` passed on is counted by `cause` and logged
    /// at info; `cause` is ignored for other statuses.
    async fn pass_on(
        &self,
        status: u16,
        headers: &[(String, String)],
        body: &[u8],
        now_ms: u64,
        cause: PassOnCause,
    ) -> ReplayDecision {
        if status != 429 {
            return ReplayDecision::PassOn;
        }
        self.count_passed_on(cause);
        let now = i64::try_from(now_ms).unwrap_or(i64::MAX);
        match self.accounts.earliest_release(&self.session, now).await {
            Some(until) => ReplayDecision::PassOnRewritten(earliest_reset_rewrite(
                headers,
                body,
                now_ms,
                u64::try_from(until).unwrap_or(0),
            )),
            None => ReplayDecision::PassOn,
        }
    }

    /// Send this one request once more on `alternate`, leaving the session's
    /// binding and affinity alone (decision Q95's detour): logged as
    /// `request_detoured` from `from` with `reason`.
    fn detour_to(
        &self,
        alternate: SelectedCredential,
        from: String,
        reason: &str,
    ) -> ReplayDecision {
        let to = alternate.credential.account_name().to_string();
        self.detours
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(to.clone(), alternate.credential);
        let mut line = self.event("request_detoured", &to, reason);
        line.from_account = Some(from);
        self.session.record_event(&line);
        ReplayDecision::Detour { account: to }
    }

    /// The RAR5 decision on a fault the provider answered to `account`
    /// (`specs/Remote-LLM-Proxy-Account-Selection.md` § Runtime switching
    /// and wait-out). `history` is the request's: the accounts it was sent
    /// on (this one is noted here), its replays and its holds.
    ///
    /// Decision Q94: the roll-over continues while an account the session
    /// may use is neither limited nor tried by this request. Each account
    /// gets at most one attempt per request (a wait-out hold, on an account
    /// whose reset is near, is the one replay on the same account), and the
    /// replays stay within [`replay_bound`] of the accounts tried.
    ///
    /// Decision Q95 (spec § Account health): a `401` is recorded as health
    /// evidence and moves the session only once the account is unhealthy;
    /// until then the request alone is detoured once
    /// ([`ReplayDecision::Detour`]) and a detour's own fault is passed on.
    ///
    /// Decision Q114: a wait-out is held only when the agent's hold limit
    /// can serve it, and otherwise switches to a permitted alternate
    /// ([`remote_limit_action`]); every `429` passed on is counted by cause.
    async fn decide_replay(
        &self,
        ctx: UpstreamResponseContext<'_>,
        headers: &[(String, String)],
        body: &[u8],
        history: &mut ReplayHistory,
    ) -> ReplayDecision {
        use crate::proxy::{RateLimitDecision, WaitOutCause, decide_rate_limit_action};
        use ah_credentials::UpstreamFault;
        use ah_credentials::account_health::HealthTransition;
        let status = ctx.status;
        // The account this attempt was sent on: a detour's, else the
        // connection's.
        let credential = self.attempt_credential(history.detour.as_deref());
        // The account's own agent keys its limits: a held login of a family
        // (decision Q39) is one account whichever agent's session met them.
        let account_agent = credential.agent();
        let account = credential.account_name().to_string();
        history.note(&account);
        let started_at =
            ObservationTime::from_parts(ctx.started_at_ms, Some(ctx.started_at_instant));
        let recorded_at =
            ObservationTime::from_parts(ctx.observed_at_ms, Some(ctx.observed_at_instant));
        let now_ms = u64::try_from(recorded_at.timestamp_ms).unwrap_or(0);
        // Decision Q95: every provider 401 to the account's credential is
        // evidence about the account's health, recorded before anything else
        // decides (the Q21 pass-on below included). A 401 the proxy answers
        // itself (device token, guest key) never reaches here.
        //
        // The organization refusal (a 401 or a 403, spec § The organization
        // refusal) is no transient fault: the account is unhealthy at its
        // first one, so the decision below switches the session and replays
        // the request on an alternate instead of detouring or passing it on.
        let organization_refused =
            ah_credentials::account_health::is_organization_refusal(status, body);
        let health = if organization_refused {
            Some(self.accounts.book.health().record_organization_refusal(
                account_agent,
                &account,
                &self.accounts.source.settings().health,
            ))
        } else {
            (status == 401).then(|| {
                self.accounts.book.health().record_auth_failure(
                    account_agent,
                    &account,
                    body,
                    &self.accounts.source.settings().health,
                )
            })
        };
        if health == Some(HealthTransition::BecameSuspect) {
            self.session.record_event(&self.event(
                "account_suspect",
                &account,
                &ah_credentials::account_health::auth_failure_class(body),
            ));
        }
        // Q21: a login the proxy refreshes was refreshed by the status
        // observer; its 401 is passed on for the agent to retry. Not the
        // organization refusal, which no refresh changes: the agent's retry
        // would meet it again, and the session must move.
        if status == 401 && credential.refreshed.is_some() && !organization_refused {
            return ReplayDecision::PassOn;
        }
        let agent = self.session.agent();
        let header_map: std::collections::HashMap<String, String> =
            headers.iter().cloned().collect();
        let cached = ah_credentials::LimitSnapshotSource::exhausted_window(
            &self.accounts.book.snapshots(),
            &ah_account_limits::account_id(account_agent, &account),
            now_ms as i64,
        );
        let fault = ah_credentials::classify_upstream_fault(
            status,
            &header_map,
            &String::from_utf8_lossy(body),
            now_ms,
            cached.as_ref(),
        );
        let backoff_until =
            now_ms as i64 + i64::try_from(BACKOFF_WITHOUT_RESET.as_millis()).unwrap_or(i64::MAX);
        match &fault {
            UpstreamFault::TimeBoundedLimit(reset) => {
                self.accounts.book.mark_time_bounded_limit(
                    account_agent,
                    &account,
                    reset,
                    headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
                    started_at,
                    recorded_at,
                );
                // OBS-AREQ17 item 4: a limit entered with this answer (the
                // repeats while it holds enter nothing).
                let window = reset.limiting_window().map(super::selection::limit_event_window_of);
                if let Some(label) = self.accounts.book.limit_entry_of_answer(
                    account_agent,
                    &account,
                    window,
                    reset.reset_at_ms as i64,
                    now_ms as i64,
                ) {
                    self.accounts
                        .note_limit_entry(account_agent, &account, label, history.detour.is_some())
                        .await;
                }
            }
            // Decision Q95: a 401 is not held back here; account health
            // (recorded above) decides whether it marks the account.
            UpstreamFault::AuthFailure { status: 401 } => {}
            // The organization refusal's 403 form: the health mark (above)
            // holds the account back until an operator verifies it; a
            // back-off on top would outlast that verification.
            UpstreamFault::AuthFailure { .. } if organization_refused => {}
            // An account-level 403 (suspended, out of credit) names its cause
            // in the body: held back as before.
            UpstreamFault::LimitWithoutReset => {
                self.accounts.book.mark_windowless_limited_for_request(
                    account_agent,
                    &account,
                    backoff_until,
                    started_at,
                    recorded_at,
                );
                // OBS-AREQ17 item 4: a limit that names no window.
                if let Some(label) = self.accounts.book.limit_entry_of_answer(
                    account_agent,
                    &account,
                    None,
                    backoff_until,
                    now_ms as i64,
                ) {
                    self.accounts
                        .note_limit_entry(account_agent, &account, label, history.detour.is_some())
                        .await;
                }
            }
            // An account fault, not a limit: held back, not a limit event.
            UpstreamFault::AuthFailure { .. } => {
                self.accounts.book.mark_windowless_limited_for_request(
                    account_agent,
                    &account,
                    backoff_until,
                    started_at,
                    recorded_at,
                );
            }
            UpstreamFault::Overload { .. } | UpstreamFault::Other => {
                // Passed on untouched; a 429 among them is still counted
                // (decision Q114), so a limit the classifier missed shows.
                if status == 429 {
                    self.count_passed_on(PassOnCause::NotClassified);
                }
                return ReplayDecision::PassOn;
            }
        }
        // One detour per request (decision Q95): the detour's own fault was
        // recorded and marked above, and its answer goes to the agent. Except
        // the organization refusal, which the agent cannot get past: the
        // detour's account is now unhealthy, the session's own only suspect,
        // so the request is detoured once more, within the replay bound.
        if let Some(refused) = history.detour.clone() {
            if organization_refused && history.replays < replay_bound(history.tried.len()) {
                if let Some(alternate) =
                    self.accounts.alternate_for(&self.session, &history.tried).await
                {
                    return self.detour_to(alternate, refused, "organization_refused");
                }
            }
            return self.pass_on(status, headers, body, now_ms, PassOnCause::Detour).await;
        }
        // The safety bound, checked after the account is marked: the mark
        // keeps concurrent requests off it however this one ends.
        if history.replays >= replay_bound(history.tried.len()) {
            return self.pass_on(status, headers, body, now_ms, PassOnCause::ReplayBound).await;
        }
        // Another connection of the session switched it away from `account`
        // while this request was in flight: replay on the account the session
        // is bound to now (it was chosen inside the policy), rather than
        // switching a second time and moving the session again.
        let moved_on = self.session.binding().account.is_some_and(|bound| {
            bound != account
                && !history.tried.contains(&bound)
                && !ah_credentials::held::account_agents_serving(agent).into_iter().any(|serving| {
                    self.accounts.book.is_limited(serving, &bound, now_ms as i64)
                        || self.accounts.book.is_unhealthy(serving, &bound)
                })
        });
        if moved_on {
            return ReplayDecision::Replay {
                after: std::time::Duration::ZERO,
            };
        }
        // Decision Q95: a 401 to an account that is not (yet) unhealthy moves
        // nothing. The session keeps its account and its affinity; this one
        // request is sent once more on a permitted alternate, so the agent
        // does not see a fault that may be transient. With no alternate (a
        // named session, a single account) the 401 goes to the agent.
        if status == 401 && !self.accounts.book.is_unhealthy(account_agent, &account) {
            let Some(alternate) = self.accounts.alternate_for(&self.session, &history.tried).await
            else {
                // A 401 is not counted (`pass_on` counts only a 429).
                return self
                    .pass_on(
                        status,
                        headers,
                        body,
                        now_ms,
                        PassOnCause::NoPermittedAlternate,
                    )
                    .await;
            };
            return self.detour_to(alternate, account, "suspect_401");
        }
        let settings = self.accounts.source.settings();
        let policy = RateLimitWaitPolicy::for_agent(Some(agent), settings.wait_out_up_to);
        let alternate = self.accounts.alternate_for(&self.session, &history.tried).await;
        let decision = decide_rate_limit_action(&fault, now_ms, &policy, alternate.is_some());
        // Decision Q114: what serve-remote can carry out of that decision
        // (a wait-out the hold cannot serve switches when it can).
        let action = remote_limit_action(
            &decision,
            history.held,
            policy.client_hold_limit,
            alternate.is_some(),
            self.session.is_named(),
        );
        // A wait-out the proxy holds, or one it can neither hold nor avoid,
        // is logged against the capture session with its cause.
        if let RateLimitDecision::WaitOut {
            wait,
            reset_at_ms,
            cause,
            ..
        } = &decision
        {
            let reason = match (action, cause) {
                (RemoteLimitAction::PassOn(passed_on), _) => Some(passed_on.as_str()),
                (RemoteLimitAction::Hold, WaitOutCause::WithinThreshold) => {
                    Some("within_threshold")
                }
                (RemoteLimitAction::Hold, WaitOutCause::NoPermittedAlternate) => {
                    Some("no_permitted_alternate")
                }
                (RemoteLimitAction::Switch, _) => None,
            };
            if let Some(reason) = reason {
                let mut line = self.event("waiting_for_limit_reset", &account, reason);
                line.reset_at_ms = Some(*reset_at_ms);
                line.wait_seconds = Some(wait.as_secs());
                self.session.record_event(&line);
            }
        }
        match action {
            RemoteLimitAction::Hold => {
                let after = match decision {
                    RateLimitDecision::WaitOut { wait, .. } => wait,
                    _ => std::time::Duration::ZERO,
                };
                *self.holding.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) =
                    Some(account);
                ReplayDecision::Replay { after }
            }
            // The proxy cannot park the device's session (Q37): the
            // provider's answer goes to the agent.
            // Not reached (an overload or other answer returned above), and
            // passed on untouched like one.
            RemoteLimitAction::PassOn(PassOnCause::NotClassified) => {
                if status == 429 {
                    self.count_passed_on(PassOnCause::NotClassified);
                }
                ReplayDecision::PassOn
            }
            RemoteLimitAction::PassOn(cause) => {
                self.pass_on(status, headers, body, now_ms, cause).await
            }
            RemoteLimitAction::Switch => {
                let Some(alternate) = alternate else {
                    // Not reachable: `remote_limit_action` switches only
                    // with an alternate.
                    return self
                        .pass_on(
                            status,
                            headers,
                            body,
                            now_ms,
                            PassOnCause::NoPermittedAlternate,
                        )
                        .await;
                };
                let reason = match decision {
                    RateLimitDecision::SwitchAccount { reason } => reason,
                    // Decision Q114: a wait-out the hold cannot serve.
                    _ => ah_domain_types::AccountLineageReason::RateLimit,
                };
                let to = alternate.credential.clone();
                self.switch_to(
                    alternate.credential,
                    &account,
                    match reason {
                        // Decision Q95: only an unhealthy account's 401 gets
                        // here (a suspect one's was detoured above); the
                        // organization refusal marked it unhealthy too, as a
                        // 401 or a 403.
                        ah_domain_types::AccountLineageReason::AuthFailure
                            if status == 401 || organization_refused =>
                        {
                            SwitchReason::AccountUnhealthy
                        }
                        ah_domain_types::AccountLineageReason::AuthFailure => {
                            SwitchReason::AuthFailure
                        }
                        _ => SwitchReason::RateLimit,
                    },
                );
                // ACS-AREQ1: the coordinator decides how the new account
                // reaches the agent. M1 and M1′ answer this request themselves,
                // once the session's shim acknowledged the new native login;
                // anything else replays it with the new credential.
                if let Some(answer) =
                    self.coordinate_switch(&to, history.request_fingerprint.as_deref()).await
                {
                    return ReplayDecision::Answer(answer);
                }
                ReplayDecision::Replay {
                    after: std::time::Duration::ZERO,
                }
            }
        }
    }
}

impl UpstreamRequestHooks for ConnectionInjection {
    fn rewrite_upstream_url(&self, url: &mut reqwest::Url) {
        strip_query_credentials(url);
    }

    /// The capture session's Manager feed stage: in fleet mode this proxy's
    /// interception answers a baseline's feed turns (`specs/Active-Proxy.md`
    /// § "Journal-feed turns (Manager proxy-fed baseline)"). The stage runs
    /// after [`Self::observe_agent_request`], so an answered turn still
    /// records its conversation's account (decision Q119).
    fn manager_feed(&self) -> Option<Arc<crate::manager_feed::FeedStage>> {
        self.session.manager_feed()
    }

    /// The capture session's prefix-normalization stage: in fleet mode this
    /// proxy's interception rewrites a Manager fork's prefix details
    /// (`specs/Active-Proxy.md` § "Prefix normalization (Manager forks)").
    fn prefix_normalization(&self) -> Option<Arc<crate::prefix_normalization::PrefixNormalizer>> {
        self.session.prefix_normalization()
    }

    /// Step 4 of the shim's sequence, once per request the agent sent (never
    /// for a replay, a detour or an overload retry, which carry the headers
    /// the agent sent before the switch): whether a switched session adopted
    /// its new login.
    fn observe_agent_request(&self, _origin_host: &str, headers: &[(String, String)], body: &[u8]) {
        self.observe_switch_adoption(headers, body);
        self.observe_conversation(headers);
        // LRC-AREQ4: the request in flight is kept aside, in memory only,
        // until its usage completes.
        if let Some(holder) = self.accounts.context.get() {
            holder.hold_in_flight(self.session.id(), body);
        }
    }

    /// RLP-AREQ9: a gRPC request is streamed unless its path is one the
    /// allowlist decides by the body ([`super::path_policy::rpc_reads_body`]).
    /// Nothing else this connection does before forwarding reads the body:
    /// the cursor exchange and the identity rule ([`Self::answer_locally`])
    /// decide by method, path and headers; switch adoption
    /// ([`Self::observe_agent_request`]) ignores a request whose body it
    /// cannot fingerprint, and the in-flight context hold keeps only JSON
    /// bodies. A streamed request is not replayed on a `401`, `403` or `429`
    /// ([`Self::replays_on`]): its answer is passed on, and its status still
    /// observed.
    fn streams_request_body(&self, origin_host: &str, _method: &str, path: &str) -> bool {
        !super::path_policy::rpc_reads_body(origin_host, path)
    }

    /// Decision Q42: a request outside its host's allowlist
    /// ([`super::path_policy`]) is refused before any credential is looked
    /// up. The identity host keeps its own, stricter rule
    /// ([`is_identity_request`], in [`Self::answer_locally`]).
    fn refuse_upstream_request(
        &self,
        origin_host: &str,
        method: &str,
        upstream_url: &reqwest::Url,
    ) -> Option<UpstreamRefusal> {
        if is_identity_host(origin_host)
            || super::path_policy::is_allowed(origin_host, method, upstream_url.path())
        {
            return None;
        }
        // Decision Q45: a Cursor session's API-key exchange is answered by
        // [`Self::answer_locally`], never forwarded.
        if is_cursor_exchange(origin_host, method, upstream_url.path())
            && self.credential().provider() == ProviderKind::Cursor
        {
            return None;
        }
        Some(self.path_refusal(origin_host, method, upstream_url.path()))
    }

    /// On an identity host only the identity lookup is forwarded
    /// ([`is_identity_request`]); everything else is refused here, before
    /// any credential is looked up. A request that names an operation in its
    /// query or body (Amp's `/api/internal`) is refused unless the operation
    /// is allowed too ([`super::path_policy::rpc_allowed`]), and so is a
    /// request that asks for another method in a header
    /// ([`super::path_policy::overrides_method`]), which would make an allowed
    /// `GET` another operation upstream.
    fn answer_locally<'a>(
        &'a self,
        origin_host: &'a str,
        method: &'a str,
        target: &'a str,
        headers: &'a [(String, String)],
        body: &'a [u8],
    ) -> BoxFuture<'a, Option<UpstreamRefusal>> {
        Box::pin(async move {
            let (path, query) = split_target(target);
            if super::path_policy::overrides_method(headers)
                || !super::path_policy::rpc_allowed(origin_host, &path, query.as_deref(), body)
            {
                return Some(self.path_refusal(origin_host, method, &path));
            }
            if is_cursor_exchange(origin_host, method, &path) {
                return Some(
                    self.answer_cursor_exchange(origin_host, method, &path, headers).await,
                );
            }
            if !is_identity_host(origin_host) || is_identity_request(method, target) {
                return None;
            }
            tracing::info!(
                capture_session_id = %self.session.id(),
                host = %origin_host,
                method = %method,
                path = %target.split(['?', '#']).next().unwrap_or(""),
                code = IDENTITY_PATH_REFUSED,
                "refused a request to an identity host that is not an identity lookup"
            );
            Some(UpstreamRefusal {
                status: 403,
                retry_after_secs: None,
                content_type: "application/json",
                body: serde_json::json!({
                    "error": IDENTITY_PATH_REFUSED,
                    "message": "the remote LLM proxy forwards only the user-info lookup to this \
                                host",
                })
                .to_string(),
            })
        })
    }

    fn rewrite_upstream_headers<'a>(
        &'a self,
        origin_host: &'a str,
        headers: &'a [(String, String)],
    ) -> BoxFuture<'a, Result<UpstreamHeaders, UpstreamRefusal>> {
        Box::pin(async move {
            // Every request a tunnel carries (HTTP/1.1, each HTTP/2 stream, a
            // WebSocket upgrade) uses the session: one that expired or was
            // evicted while the tunnel was open carries nothing more.
            self.session.touch().map_err(|error| UpstreamRefusal {
                status: 502,
                retry_after_secs: None,
                content_type: "application/json",
                body: serde_json::json!({ "error": error.code(), "message": error.to_string() })
                    .to_string(),
            })?;
            let current = self.current_credential().await.map_err(|error| self.refusal(&error))?;
            let current = self.skip_known_limited(current).await;
            self.headers_with(&current, origin_host, headers).await
        })
    }

    /// Decision Q95: the one detoured attempt of a request whose account
    /// answered a `401` but is not unhealthy, on the alternate
    /// [`ConnectionInjection::decide_replay`] chose. The session's binding
    /// is not touched.
    fn rewrite_upstream_headers_on_detour<'a>(
        &'a self,
        origin_host: &'a str,
        headers: &'a [(String, String)],
        detour: &'a str,
    ) -> BoxFuture<'a, Result<UpstreamHeaders, UpstreamRefusal>> {
        Box::pin(async move {
            let credential = self
                .detours
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(detour)
                .cloned();
            match credential {
                Some(credential) => self.headers_with(&credential, origin_host, headers).await,
                // Not reachable (the decision stores it first); the
                // connection's own account is the safe answer.
                None => self.rewrite_upstream_headers(origin_host, headers).await,
            }
        })
    }

    fn observe_upstream_status<'a>(
        &'a self,
        _origin_host: &'a str,
        status: u16,
        attempt: UpstreamAttempt<'a>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let credential = self.attempt_credential(attempt.detour);
            credential.observe_status(status, attempt.credential_generation).await;
            // Decision Q95: a successful answer heals a suspect or unhealthy
            // account. A 401 that cannot be replayed (a refused WebSocket
            // upgrade) is recorded here; a replayable one is recorded with
            // its body's error code by the replay decision.
            let health = self.accounts.book.health();
            if status < 400 {
                health.record_success(credential.agent(), credential.account_name());
            } else if status == 401 && !attempt.replayable {
                health.record_auth_failure(
                    credential.agent(),
                    credential.account_name(),
                    b"",
                    &self.accounts.source.settings().health,
                );
            }
        })
    }

    fn observe_upstream_response(
        &self,
        ctx: UpstreamResponseContext<'_>,
        headers: &[(String, String)],
    ) {
        // Recorded under the account's own agent: its limits are the
        // account's, whichever agent's session met them (decision Q39).
        let credential = self.attempt_credential(ctx.detour);
        let account = credential.account_name().to_string();
        // RUM-AREQ4: the API-key rate-limit headroom the response reports.
        self.accounts.usage_metrics.observe_rate_limits(
            credential.agent().cli_arg(),
            &account,
            headers,
            chrono::Utc::now(),
        );
        let observed_at =
            ObservationTime::from_parts(ctx.observed_at_ms, Some(ctx.observed_at_instant));
        let started_at =
            ObservationTime::from_parts(ctx.started_at_ms, Some(ctx.started_at_instant));
        let observations = self.accounts.book.observe_response(
            credential.agent(),
            &account,
            ResponseObservationContext {
                status: ctx.status,
                is_inference: ctx.is_inference,
                started_at,
                observed_at,
            },
            headers.iter().map(|(name, value)| (name.as_str(), value.as_str())),
        );
        // OBS-AREQ17 item 4: the windows this response shows entering a limit.
        // The hook is synchronous, so the sessions live at this instant are
        // read now and counted by a task (the account mapping is async).
        for label in self.accounts.book.limit_entries_of_readings(
            credential.agent(),
            &account,
            &observations,
            observed_at.timestamp_ms,
        ) {
            let entry = self.accounts.limit_entry(
                credential.agent(),
                &account,
                label,
                ctx.detour.is_some(),
            );
            match tokio::runtime::Handle::try_current() {
                Ok(runtime) => {
                    runtime.spawn(entry.count());
                }
                Err(_) => tracing::warn!(
                    account = %account,
                    window = label,
                    "remote proxy: a limit entry outside a runtime is not counted"
                ),
            }
        }
        // Sink (c), milestone AL17: every proxied response's windows reach
        // the server, except those of a response that refused the
        // credential (AL-INVALID-FIX), as on every other sink.
        if !crate::account_limits::response_refuses_credential(ctx.status) {
            self.accounts.book.report(observations);
        }
        if ctx.status < 400 {
            let held = self.holding.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
            if let Some(held) = held {
                self.session.record_event(&self.event(
                    "limit_wait_completed",
                    &held,
                    "resumed_same_account",
                ));
            }
        }
    }

    fn replays_on(&self, status: u16) -> bool {
        matches!(status, 401 | 403 | 429)
    }

    fn replay_decision<'a>(
        &'a self,
        _origin_host: &'a str,
        ctx: UpstreamResponseContext<'a>,
        headers: &'a [(String, String)],
        body: &'a [u8],
        history: &'a mut ReplayHistory,
    ) -> BoxFuture<'a, ReplayDecision> {
        Box::pin(self.decide_replay(ctx, headers, body, history))
    }

    /// A replayed or detoured fault answer is an upstream response of the
    /// account it was sent on (RUM-AREQ2); it carries no usage, so it counts
    /// one `absent` exchange there and no token.
    fn record_replayed_fault(
        &self,
        origin_host: &str,
        path: &str,
        status: u16,
        request_body: &[u8],
        attempt: Option<&crate::mitm::AttemptAccount>,
    ) {
        // The attempt's account was read before the decision; a decision that
        // switched the session must not move the fault to the new account.
        let attempt = attempt.cloned().unwrap_or_else(|| self.attempt_identity(None));
        self.record_usage_metrics(origin_host, path, status, request_body, &[], &attempt);
    }

    fn attempt_account(&self, detour: Option<&str>) -> Option<crate::mitm::AttemptAccount> {
        Some(self.attempt_identity(detour))
    }

    /// The exchange is logged against the account its last attempt was
    /// presented as: a detour's account (decision Q95), not the session's.
    fn record_exchange(&self, capture: &MitmCapture, detour: Option<&str>, login_rejected: bool) {
        self.accounts.traffic.record_exchange(capture);
        self.session.record_exchange(
            capture,
            self.attempt_credential(detour).account_name(),
            login_rejected,
        );
    }

    /// LRC-AREQ1: the request's usage record, with no body, for the hub to
    /// forward on the session's event stream; attributed to the account its
    /// last attempt was presented as, like the log line above.
    fn record_usage(
        &self,
        capture: &MitmCapture,
        request_body: &[u8],
        response_body: &[u8],
        detour: Option<&str>,
    ) {
        self.record_cold_cache(capture, request_body, response_body, detour);
        // A proxy-made answer (a switch's local answer) is not an upstream
        // response: the fault it replaced was counted by the replay loop.
        // MAS-AREQ10: an inference request the provider answered (not a
        // proxy-made answer) moves the session's live-load clock; nothing
        // else does (a bind, an auth answer, a local refusal).
        if !capture.local_answer {
            self.session.note_inference_at(chrono::Utc::now());
            self.record_usage_metrics(
                capture.origin_host.as_str(),
                &capture.path,
                capture.status,
                request_body,
                response_body,
                &self.attempt_identity(detour),
            );
        }
        let sink = self.accounts.usage.get();
        let holder = self.accounts.context.get();
        let record = self.session.record();
        let attempt = self.attempt_identity(detour);
        let account = attempt.account.clone();
        let call = crate::mitm::llm_api_call_data_with(capture, request_body, response_body, None);
        let event = ah_llm_usage::usage_event(
            &ah_llm_usage::CapturedUsage {
                request_id: &call.usage_facts.request_id,
                role: &call.usage_facts.role,
                model: &call.model,
                raw_usage_json: &call.raw_usage_json,
                input_tokens: call.input_tokens,
                output_tokens: call.output_tokens,
                estimated: call.usage_facts.estimated,
                account: account.as_bytes(),
                window_headers_json: &call.usage_facts.window_headers_json,
                session_id: record.ah_session_id.as_bytes(),
                provider_host: &call.provider_host,
                started_at_ns: call.request_started_at_ns,
                completed_at_ns: call.received_at_ns,
                first_usage_at_ns: call.usage_facts.first_usage_at_ns,
                context_window_tokens: crate::mitm::effective_window_of(
                    capture,
                    &String::from_utf8_lossy(&call.model),
                ),
            },
            ah_llm_usage::UsageSource::RemoteProxy,
        );
        // M6c: the request's tokens per account, counted here, where its one
        // usage record is made, never where the record is posted (a re-post
        // is the same request); a proxy-made answer served no tokens. The
        // record is read as the plan-cost oracle reads it, so both count the
        // same tokens.
        if !capture.local_answer {
            let served = ah_llm_usage::usage_record(&event);
            self.accounts.usage_metrics.record_served(
                &attempt.agent,
                &account,
                served.usage.as_ref(),
            );
        }
        if sink.is_none() && holder.is_none() {
            return;
        }
        // LRC-AREQ4: a `main` request that completed with usage is the one a
        // context breakdown describes; its body stays in this process's memory.
        if let Some(holder) = holder {
            let user_agent = capture
                .usage_headers
                .request
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
                .map_or("", |(_, value)| value.as_str());
            holder.hold_completed(&crate::context_breakdown::HoldCompleted {
                session: &record.capture_session_id,
                record: &event,
                body: request_body,
                path: &capture.path,
                user_agent,
            });
        }
        if let Some(sink) = sink {
            sink.emit(super::usage_feed::usage_item(&record, Some(event)));
        }
    }
}

/// Anthropic's aggregate unified-limit reset (Unix seconds). Claude Code
/// reads it, with `anthropic-ratelimit-unified-representative-claim`, for the
/// reset time it shows on a usage limit ("You've hit your limit · resets
/// …"; `V4n` and `QIs` in its 2.1.300 bundle).
/// <https://docs.anthropic.com/en/api/rate-limits#response-headers>
const ANTHROPIC_UNIFIED_RESET: &str = "anthropic-ratelimit-unified-reset";

/// The millisecond `Retry-After` the Anthropic and OpenAI SDKs read before
/// `Retry-After` itself (`retryRequest` in the Anthropic TypeScript SDK).
const RETRY_AFTER_MS: &str = "retry-after-ms";

/// Decision Q94: the changes that make a passed-on `429` name `until_ms`
/// (Unix ms, the earliest reset among the accounts a session may use) as its
/// reset everywhere an agent reads one, instead of the reset of the account
/// that answered last. Each is rewritten only where the answer carries it,
/// so nothing a provider did not send is invented:
///
/// - `Retry-After` (RFC 9110 §10.2.3,
///   <https://www.rfc-editor.org/rfc/rfc9110#section-10.2.3>), always set:
///   the delay in whole seconds, rounded up and at least one, as a retry
///   sooner than the reset would only be limited again; `retry-after-ms`
///   too when present, since the SDKs prefer it;
/// - [`ANTHROPIC_UNIFIED_RESET`], the reset Claude Code shows;
/// - the `resets_at` (Unix seconds) and `resets_in_seconds` of OpenAI's
///   `usage_limit_reached` error body; Codex shows `resets_at`
///   (`codex-rs/codex-api/src/api_bridge.rs`, `UsageLimitReachedError`).
///
/// The per-window headers (`anthropic-ratelimit-unified-<window>-*`,
/// `x-codex-*`) still describe the windows of the account that answered:
/// they are that account's usage, not a promise of when a retry is served.
fn earliest_reset_rewrite(
    headers: &[(String, String)],
    body: &[u8],
    now_ms: u64,
    until_ms: u64,
) -> crate::mitm::PassOnRewrite {
    use http::{HeaderName, HeaderValue};
    let delay_ms = until_ms.saturating_sub(now_ms);
    let delay_secs = delay_ms.div_ceil(1000).max(1);
    let reset_secs = until_ms.div_ceil(1000);
    let carries =
        |name: &str| headers.iter().any(|(present, _)| present.eq_ignore_ascii_case(name));
    let mut rewrite = crate::mitm::PassOnRewrite {
        headers: vec![(http::header::RETRY_AFTER, HeaderValue::from(delay_secs))],
        body: usage_limit_body_with_reset(body, reset_secs, delay_secs),
    };
    if carries(RETRY_AFTER_MS) {
        rewrite.headers.push((
            HeaderName::from_static(RETRY_AFTER_MS),
            HeaderValue::from(delay_secs.saturating_mul(1000)),
        ));
    }
    if carries(ANTHROPIC_UNIFIED_RESET) {
        rewrite.headers.push((
            HeaderName::from_static(ANTHROPIC_UNIFIED_RESET),
            HeaderValue::from(reset_secs),
        ));
    }
    rewrite
}

/// OpenAI's `usage_limit_reached` error `body` with its `resets_at` set to
/// `reset_secs` and its `resets_in_seconds` to `delay_secs`, each only when
/// present; `None` for any other body or when neither is present.
fn usage_limit_body_with_reset(body: &[u8], reset_secs: u64, delay_secs: u64) -> Option<Vec<u8>> {
    let mut document = serde_json::from_slice::<serde_json::Value>(body).ok()?;
    {
        let error = document.get_mut("error")?.as_object_mut()?;
        if error.get("type").and_then(serde_json::Value::as_str) != Some("usage_limit_reached") {
            return None;
        }
        let mut changed = false;
        if error.contains_key("resets_at") {
            error.insert("resets_at".into(), reset_secs.into());
            changed = true;
        }
        if error.contains_key("resets_in_seconds") {
            error.insert("resets_in_seconds".into(), delay_secs.into());
            changed = true;
        }
        if !changed {
            return None;
        }
    }
    serde_json::to_vec(&document).ok()
}

/// What the refusal of an account the proxy cannot present adds to its
/// message: the kind of credential it holds, what the proxy serves for the
/// agent, and what the operator can do instead.
fn unsupported_detail(held: Option<&str>) -> String {
    match held {
        Some(held) => format!(
            ": it holds {held}, which the proxy does not present. For OpenCode the proxy serves \
             OpenCode Zen and Go keys, OpenAI, Anthropic and Google API keys, a GitHub Copilot \
             login, and held ChatGPT and SuperGrok logins. Launch this account on this device \
             instead (list opencode in llm-proxy.direct-agents), or add a served key as an \
             OpenCode account"
        ),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::provider_headers::CredentialInfo;

    /// Decision Q119: each agent's conversation header, matched without
    /// regard to case; Codex's thread id before its session id; nothing for
    /// a blank header or an agent that names no conversation.
    #[test]
    fn a_request_names_its_agent_conversation() {
        let headers = |pairs: &[(&str, &str)]| -> Vec<(String, String)> {
            pairs
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect()
        };
        let claude = headers(&[("X-Claude-Code-Session-Id", " conv-a "), ("thread-id", "t")]);
        assert_eq!(
            agent_conversation_id(AgentSoftware::Claude, &claude),
            Some("conv-a")
        );
        let codex = headers(&[("session-id", "s"), ("thread-id", "t")]);
        assert_eq!(
            agent_conversation_id(AgentSoftware::Codex, &codex),
            Some("t")
        );
        let codex = headers(&[("Session-Id", "s")]);
        assert_eq!(
            agent_conversation_id(AgentSoftware::Codex, &codex),
            Some("s")
        );
        let blank = headers(&[("x-claude-code-session-id", "  ")]);
        assert_eq!(agent_conversation_id(AgentSoftware::Claude, &blank), None);
        assert_eq!(agent_conversation_id(AgentSoftware::Claude, &codex), None);
        assert_eq!(
            agent_conversation_id(AgentSoftware::Opencode, &claude),
            None,
            "an agent without a known conversation header names none"
        );
    }

    /// Decision Q114 against the real decision rule and Claude Code's real
    /// hold limit (328 s) with the default 15-minute threshold: what
    /// `serve-remote` does with a time-bounded limit resetting `reset_in`
    /// from now, after `held` of holds, with or without a permitted
    /// alternate, for an unnamed or a named session.
    #[test]
    fn a_wait_out_the_hold_cannot_serve_switches_when_an_alternate_exists() {
        use crate::proxy::decide_rate_limit_action;
        use std::time::Duration;
        let now_ms: u64 = 1_800_000_000_000;
        let policy = RateLimitWaitPolicy::for_agent(
            Some(AgentSoftware::Claude),
            crate::rate_limit_wait::DEFAULT_WAIT_OUT_SESSION_LIMIT_UP_TO,
        );
        assert_eq!(policy.client_hold_limit, Duration::from_secs(328));
        assert_eq!(policy.wait_out_up_to, Duration::from_secs(15 * 60));
        let limit = |reset_in: u64| {
            ah_credentials::UpstreamFault::TimeBoundedLimit(ah_credentials::LimitReset {
                reset_at_ms: now_ms + reset_in * 1000,
                exhausted: Vec::new(),
                source: ah_credentials::ResetSource::WindowHeaders,
            })
        };
        let act =
            |fault: &ah_credentials::UpstreamFault, held: u64, alternate: bool, named: bool| {
                let decision = decide_rate_limit_action(fault, now_ms, &policy, alternate);
                remote_limit_action(
                    &decision,
                    Duration::from_secs(held),
                    policy.client_hold_limit,
                    alternate,
                    named,
                )
            };
        use RemoteLimitAction::{Hold, PassOn, Switch};

        // Within the threshold and the hold: waited out on the account,
        // with or without an alternate (the warm prompt cache, RAR-AREQ8).
        assert_eq!(act(&limit(60), 0, true, false), Hold);
        assert_eq!(act(&limit(60), 0, false, false), Hold);
        assert_eq!(
            act(&limit(328), 0, true, false),
            Hold,
            "the hold limit itself"
        );
        // Within the threshold, beyond the hold (the fleet issue: ~10 min):
        // switched when an alternate exists, passed on only without one.
        assert_eq!(act(&limit(600), 0, true, false), Switch);
        assert_eq!(act(&limit(329), 0, true, false), Switch);
        assert_eq!(
            act(&limit(600), 0, false, false),
            PassOn(PassOnCause::NoPermittedAlternate)
        );
        // The request's earlier holds count against the hold limit.
        assert_eq!(act(&limit(60), 300, true, false), Switch);
        assert_eq!(
            act(&limit(60), 300, false, false),
            PassOn(PassOnCause::NoPermittedAlternate)
        );
        // Beyond the threshold: switched; without an alternate passed on.
        assert_eq!(act(&limit(7200), 0, true, false), Switch);
        assert_eq!(
            act(&limit(7200), 0, false, false),
            PassOn(PassOnCause::NoPermittedAlternate)
        );
        // A named session never has an alternate (Q37): a near reset is
        // still held, a reset beyond the hold reaches the agent as `named`.
        assert_eq!(act(&limit(60), 0, false, true), Hold);
        assert_eq!(act(&limit(600), 0, false, true), PassOn(PassOnCause::Named));
        assert_eq!(
            act(&limit(7200), 0, false, true),
            PassOn(PassOnCause::Named)
        );
        // Not a limit: passed on untouched; a limit without a reset and no
        // alternate fails closed and is passed on.
        assert_eq!(
            act(
                &ah_credentials::UpstreamFault::Overload { retry_after: None },
                0,
                true,
                false
            ),
            PassOn(PassOnCause::NotClassified)
        );
        assert_eq!(
            act(
                &ah_credentials::UpstreamFault::LimitWithoutReset,
                0,
                false,
                false
            ),
            PassOn(PassOnCause::NoPermittedAlternate)
        );
        assert_eq!(
            act(
                &ah_credentials::UpstreamFault::LimitWithoutReset,
                0,
                true,
                false
            ),
            Switch
        );
        // A switch the rule asks for is never made without an alternate.
        assert_eq!(
            remote_limit_action(
                &crate::proxy::RateLimitDecision::SwitchAccount {
                    reason: ah_domain_types::AccountLineageReason::RateLimit,
                },
                Duration::ZERO,
                policy.client_hold_limit,
                false,
                false,
            ),
            PassOn(PassOnCause::NoPermittedAlternate)
        );
    }

    /// Decision Q94: the passed-on `429` names the earliest reset in the
    /// `Retry-After` always, and in the Anthropic aggregate reset, the
    /// SDKs' `retry-after-ms` and OpenAI's `usage_limit_reached` body only
    /// where the answer carries them.
    #[test]
    fn the_last_429_names_the_earliest_reset_wherever_the_agent_reads_one() {
        let now_ms = 1_000_000_000_500;
        let until_ms = now_ms + 7_199_600; // 7199.6 s ahead
        let value = |rewrite: &crate::mitm::PassOnRewrite, name: &str| {
            rewrite
                .headers
                .iter()
                .find(|(present, _)| present.as_str() == name)
                .map(|(_, value)| value.to_str().expect("ascii").to_string())
        };

        let anthropic = earliest_reset_rewrite(
            &headers(&[
                ("Retry-After", "9000"),
                ("anthropic-ratelimit-unified-reset", "1000000009500"),
                ("anthropic-ratelimit-unified-status", "rejected"),
            ]),
            br#"{"type":"error","error":{"type":"rate_limit_error"}}"#,
            now_ms,
            until_ms,
        );
        assert_eq!(value(&anthropic, "retry-after").as_deref(), Some("7200"));
        assert_eq!(
            value(&anthropic, ANTHROPIC_UNIFIED_RESET),
            Some(until_ms.div_ceil(1000).to_string())
        );
        assert_eq!(value(&anthropic, RETRY_AFTER_MS), None, "not invented");
        assert_eq!(anthropic.body, None, "an Anthropic body names no reset");

        let openai = earliest_reset_rewrite(
            &headers(&[("retry-after-ms", "9000000")]),
            br#"{"error":{"type":"usage_limit_reached","resets_at":1,"resets_in_seconds":9,"plan_type":"pro"}}"#,
            now_ms,
            until_ms,
        );
        assert_eq!(value(&openai, RETRY_AFTER_MS).as_deref(), Some("7200000"));
        assert_eq!(value(&openai, ANTHROPIC_UNIFIED_RESET), None);
        let body: serde_json::Value =
            serde_json::from_slice(&openai.body.expect("rewritten body")).expect("json");
        assert_eq!(body["error"]["resets_at"], until_ms.div_ceil(1000));
        assert_eq!(body["error"]["resets_in_seconds"], 7_200);
        assert_eq!(body["error"]["plan_type"], "pro", "the rest is kept");

        let only_in = earliest_reset_rewrite(
            &[],
            br#"{"error":{"type":"usage_limit_reached","resets_in_seconds":9}}"#,
            now_ms,
            until_ms,
        );
        let body: serde_json::Value =
            serde_json::from_slice(&only_in.body.expect("rewritten body")).expect("json");
        assert_eq!(body["error"]["resets_in_seconds"], 7_200);
        assert!(body["error"].get("resets_at").is_none(), "not invented");

        let other = earliest_reset_rewrite(
            &[],
            br#"{"error":{"type":"rate_limit_exceeded","resets_in_seconds":9}}"#,
            now_ms,
            now_ms,
        );
        assert_eq!(other.body, None, "only a usage limit's body is rewritten");
        assert_eq!(
            value(&other, "retry-after").as_deref(),
            Some("1"),
            "a reset already passed still asks for a second"
        );
    }

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
    }

    /// Decision Q86: a window the limit view shows limited with a future
    /// reset holds the account back however old the view is, unless this
    /// proxy's own book has a later reading of the same window that does not
    /// hold it (the later observation wins); a reset that passed holds
    /// nothing; the book's own limit holds whatever the view says.
    #[test]
    fn the_limit_view_holds_an_account_unless_the_book_read_the_window_later() {
        use ah_credentials::account_limits::view::{LimitView, ViewWindow};
        let now = chrono::DateTime::<chrono::Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let now_ms = now.timestamp_millis();
        let reset_s = 1_800_000_000_i64 + 3_600;
        let view_window = |account: &str, observed_at_ms: i64, reset_at_ms: i64| ViewWindow {
            account_id: format!("claude:{account}"),
            window_kind: "rolling_5h".into(),
            scope: String::new(),
            status: "limited".into(),
            used_percent: Some(100.0),
            reset_at_ms: Some(reset_at_ms),
            observed_at_ms,
            device_id: "laptop-a".into(),
        };
        // A week-old view: the limit holds.
        let mut view = LimitView::new(now - chrono::Duration::days(7));
        view.windows = vec![
            view_window("a", now_ms - 60_000, reset_s * 1000),
            view_window("b", now_ms - 60_000, now_ms - 1),
            view_window("c", now_ms - 60_000, reset_s * 1000),
        ];
        let book = LimitBook::default();
        // The book read `c`'s 5-hour window later, allowed.
        book.observe_headers(
            AgentSoftware::Claude,
            "c",
            [
                ("anthropic-ratelimit-unified-5h-status", "allowed"),
                ("anthropic-ratelimit-unified-5h-utilization", "0.25"),
                (
                    "anthropic-ratelimit-unified-5h-reset",
                    reset_s.to_string().as_str(),
                ),
            ],
            now_ms,
        );
        book.mark_limited(AgentSoftware::Claude, "d", now_ms + 5_000);
        let until = |name: &str| {
            account_limited_until(Some(&view), &book, AgentSoftware::Claude, name, now)
        };
        assert_eq!(
            until("a"),
            Some(reset_s * 1000),
            "another device's limit holds"
        );
        assert_eq!(until("b"), None, "a reset that passed holds nothing");
        assert_eq!(until("c"), None, "the book's later reading wins");
        assert_eq!(
            until("d"),
            Some(now_ms + 5_000),
            "the book's own limit holds"
        );
        assert_eq!(
            account_limited_until(None, &book, AgentSoftware::Claude, "a", now),
            None,
            "without a view, only the book"
        );
    }

    /// Symmetric Q86 reconciliation between `LimitView` and `LimitBook`:
    /// - A strictly newer `LimitView` `ok` reading clears a stale local
    ///   per-window hold (and updates `snapshots_with_view` so selection
    ///   agrees).
    /// - Equal or older `LimitView` timestamps do NOT clear a local hold.
    /// - A strictly newer `LimitView` `limited` reading supersedes an older
    ///   local hold's reset (including shortening it); conversely, a strictly
    ///   newer local `limited` reading supersedes a stale `LimitView` reset.
    /// - Partial multi-window recovery across `LimitBook` and `LimitView`
    ///   keeps the still-limited window and shortens to it.
    /// - Non-plan (`overage`) and model-scoped (`!scope.is_empty()`) `LimitView`
    ///   windows never hold the account.
    /// - Windowless local holds are unaffected by `LimitView` window rows.
    /// - Q95 `AccountHealthMonitor::is_unhealthy` and agent namespaces remain
    ///   isolated.
    #[test]
    fn account_limited_until_reconciles_limit_view_and_limit_book_symmetrically() {
        use ah_account_limits::WindowKind;
        use ah_credentials::account_limits::view::{LimitView, ViewWindow};

        let now = chrono::DateTime::<chrono::Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let now_ms = now.timestamp_millis();
        let five_h_ms = now_ms + 5 * 3600 * 1000;
        let one_day_ms = now_ms + 86_400 * 1000;
        let three_day_ms = now_ms + 3 * 86_400 * 1000;

        let vw = |agent: &str,
                  account: &str,
                  kind: &str,
                  scope: &str,
                  status: &str,
                  reset_at_ms: Option<i64>,
                  observed_at_ms: i64| ViewWindow {
            account_id: format!("{agent}:{account}"),
            window_kind: kind.into(),
            scope: scope.into(),
            status: status.into(),
            used_percent: Some(if status == "limited" { 100.0 } else { 15.0 }),
            reset_at_ms,
            observed_at_ms,
            device_id: "peer-host".into(),
        };

        let book = LimitBook::default();
        let t_old = now_ms - 60_000;
        let t_new = now_ms - 10_000;

        // 1. Local 5h hold cleared by strictly newer LimitView `ok`.
        book.mark_window_limited(
            AgentSoftware::Claude,
            "cleared-by-view",
            WindowKind::Rolling5h,
            five_h_ms,
            ObservationTime::from_ms(t_old),
        );
        // Also populate book.windows with the stale limited reading so we
        // verify snapshots_with_view reconciles it too.
        let five_h_s = (five_h_ms / 1000).to_string();
        book.observe_headers(
            AgentSoftware::Claude,
            "cleared-by-view",
            [
                ("anthropic-ratelimit-unified-5h-status", "rejected"),
                ("anthropic-ratelimit-unified-5h-reset", five_h_s.as_str()),
            ],
            t_old,
        );

        // 2. Exact boundary: LimitView `ok` at same timestamp does NOT clear.
        book.mark_window_limited(
            AgentSoftware::Claude,
            "boundary",
            WindowKind::Rolling5h,
            five_h_ms,
            ObservationTime::from_ms(t_old),
        );

        // 3. Partial recovery via LimitView: book holds 5h + 7d; view clears 7d.
        book.mark_window_limited(
            AgentSoftware::Claude,
            "partial",
            WindowKind::Rolling5h,
            five_h_ms,
            ObservationTime::from_ms(t_old),
        );
        book.mark_window_limited(
            AgentSoftware::Claude,
            "partial",
            WindowKind::Weekly,
            three_day_ms,
            ObservationTime::from_ms(t_old),
        );

        // 4. Newer LimitView `limited` with earlier reset shortens local 7d hold.
        book.mark_window_limited(
            AgentSoftware::Claude,
            "shortened-by-view",
            WindowKind::Weekly,
            three_day_ms,
            ObservationTime::from_ms(t_old),
        );

        // 5. Newer local `limited` with earlier reset supersedes stale LimitView 7d.
        let one_day_s = (one_day_ms / 1000).to_string();
        book.observe_headers(
            AgentSoftware::Claude,
            "shortened-by-book",
            [
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                ("anthropic-ratelimit-unified-7d-reset", one_day_s.as_str()),
            ],
            t_new,
        );

        // 6. Windowless local hold stays held even when LimitView says 5h ok.
        book.mark_windowless_limited(
            AgentSoftware::Claude,
            "windowless",
            now_ms + 300_000,
            ObservationTime::from_ms(t_old),
        );

        // 7. Unhealthy account whose quota hold is cleared by LimitView stays unhealthy.
        book.mark_window_limited(
            AgentSoftware::Claude,
            "unhealthy",
            WindowKind::Rolling5h,
            five_h_ms,
            ObservationTime::from_ms(t_old),
        );
        book.health().record_organization_refusal(
            AgentSoftware::Claude,
            "unhealthy",
            &ah_credentials::account_health::HealthSettings::default(),
        );

        // 8. Namespace isolation: codex:cleared-by-view stays held.
        book.mark_window_limited(
            AgentSoftware::Codex,
            "cleared-by-view",
            WindowKind::Rolling5h,
            five_h_ms,
            ObservationTime::from_ms(t_old),
        );

        let mut view = LimitView::new(now);
        view.windows = vec![
            vw(
                "claude",
                "cleared-by-view",
                "rolling_5h",
                "",
                "ok",
                Some(five_h_ms),
                t_new,
            ),
            vw(
                "claude",
                "boundary",
                "rolling_5h",
                "",
                "ok",
                Some(five_h_ms),
                t_old,
            ),
            vw(
                "claude",
                "partial",
                "weekly",
                "",
                "ok",
                Some(three_day_ms),
                t_new,
            ),
            vw(
                "claude",
                "shortened-by-view",
                "weekly",
                "",
                "limited",
                Some(one_day_ms),
                t_new,
            ),
            vw(
                "claude",
                "shortened-by-book",
                "weekly",
                "",
                "limited",
                Some(three_day_ms),
                t_old,
            ),
            vw(
                "claude",
                "windowless",
                "rolling_5h",
                "",
                "ok",
                Some(five_h_ms),
                t_new,
            ),
            vw(
                "claude",
                "unhealthy",
                "rolling_5h",
                "",
                "ok",
                Some(five_h_ms),
                t_new,
            ),
            // Non-plan overage + model-scoped windows in LimitView must be ignored.
            vw(
                "claude",
                "non-plan-only",
                "overage",
                "",
                "limited",
                Some(three_day_ms),
                t_new,
            ),
            vw(
                "claude",
                "non-plan-only",
                "weekly",
                "opus",
                "limited",
                Some(three_day_ms),
                t_new,
            ),
        ];

        let until = |agent: AgentSoftware, name: &str| {
            account_limited_until(Some(&view), &book, agent, name, now)
        };
        assert_eq!(
            until(AgentSoftware::Claude, "cleared-by-view"),
            None,
            "strictly newer LimitView ok clears stale local window hold"
        );
        // Verify snapshots_with_view also reflects the LimitView clearing.
        let cleared_acct =
            ah_credentials::Account::new("cleared-by-view".into(), AgentSoftware::Claude);
        let merged_limits = ah_credentials::LimitSnapshotSource::account_limits(
            &book.snapshots_with_view(Some(&view)),
            &cleared_acct,
        );
        assert_eq!(
            merged_limits.limited_until(now),
            None,
            "snapshots_with_view must agree with account_limited_until"
        );

        assert_eq!(
            until(AgentSoftware::Claude, "boundary"),
            Some(five_h_ms),
            "equal-timestamp LimitView ok must not clear local hold"
        );
        assert_eq!(
            until(AgentSoftware::Claude, "partial"),
            Some(five_h_ms),
            "LimitView clearing weekly shortens hold to local 5h window"
        );
        assert_eq!(
            until(AgentSoftware::Claude, "shortened-by-view"),
            Some(one_day_ms),
            "newer LimitView limited with earlier reset supersedes older local hold"
        );
        assert_eq!(
            until(AgentSoftware::Claude, "shortened-by-book"),
            Some(one_day_ms),
            "newer local limited with earlier reset supersedes older LimitView hold"
        );
        assert_eq!(
            until(AgentSoftware::Claude, "windowless"),
            Some(now_ms + 300_000),
            "LimitView window rows do not clear windowless holds"
        );
        assert_eq!(
            until(AgentSoftware::Claude, "non-plan-only"),
            None,
            "overage and model-scoped LimitView rows must not hold account"
        );
        assert_eq!(
            until(AgentSoftware::Claude, "unhealthy"),
            None,
            "quota hold cleared by LimitView"
        );
        assert!(
            book.is_unhealthy(AgentSoftware::Claude, "unhealthy"),
            "Q95 unhealthy state stays independent of quota clearing"
        );
        assert_eq!(
            until(AgentSoftware::Codex, "cleared-by-view"),
            Some(five_h_ms),
            "agent namespaces remain isolated"
        );
    }

    /// Unified single-pass reconciliation + `snapshots_with_view` edge cases:
    /// 1. When `book` holds `weekly` (`+3d` at `t1`), later sees `weekly`
    ///    `limited` without a reset at `t2 > t_mid > t1`, and `LimitView` has
    ///    `weekly` `limited` (`+1d` at `t_mid`), `account_limited_until` MUST
    ///    keep the account held rather than letting both sides suppress each
    ///    other.
    /// 2. When `LimitView` has a `limited` window for an account absent from
    ///    `book.windows` (e.g. after proxy restart), `snapshots_with_view`
    ///    synthesizes it so selection's `LimitSnapshotSource` agrees with
    ///    `account_limited_until`.
    #[test]
    fn account_limited_until_and_snapshots_cover_view_only_and_resetless_limited_edge_cases() {
        use ah_credentials::account_limits::view::{LimitView, ViewWindow};

        let now = chrono::DateTime::<chrono::Utc>::from_timestamp(1_800_000_000, 0).unwrap();
        let now_ms = now.timestamp_millis();
        let one_day_ms = now_ms + 86_400 * 1000;
        let three_day_ms = now_ms + 3 * 86_400 * 1000;
        let three_day_s = (three_day_ms / 1000).to_string();

        let t1 = now_ms - 60_000;
        let t_mid = now_ms - 30_000;
        let t2 = now_ms - 10_000;

        let book = LimitBook::default();

        // Case 1: t1 (7d limited, reset=+3d) -> t2 (7d limited, reset=None)
        // vs LimitView at t_mid (7d limited, reset=+1d).
        book.observe_headers(
            AgentSoftware::Claude,
            "resetless",
            [
                ("anthropic-ratelimit-unified-7d-status", "rejected"),
                ("anthropic-ratelimit-unified-7d-reset", three_day_s.as_str()),
            ],
            t1,
        );
        book.observe_headers(
            AgentSoftware::Claude,
            "resetless",
            [("anthropic-ratelimit-unified-7d-status", "rejected")],
            t2,
        );

        let mut view = LimitView::new(now);
        view.windows = vec![
            ViewWindow {
                account_id: "claude:resetless".into(),
                window_kind: "weekly".into(),
                scope: String::new(),
                status: "limited".into(),
                used_percent: Some(100.0),
                reset_at_ms: Some(one_day_ms),
                observed_at_ms: t_mid,
                device_id: "peer-host".into(),
            },
            // Case 2: view-only limited window (absent from book.windows).
            ViewWindow {
                account_id: "claude:view-only".into(),
                window_kind: "weekly".into(),
                scope: String::new(),
                status: "limited".into(),
                used_percent: Some(100.0),
                reset_at_ms: Some(three_day_ms),
                observed_at_ms: t2,
                device_id: "peer-host".into(),
            },
        ];

        assert_eq!(
            account_limited_until(Some(&view), &book, AgentSoftware::Claude, "resetless", now),
            Some(three_day_ms),
            "book at t2 > t_mid keeps its active hold; neither side drops the limit to None"
        );

        // Case 2: snapshots_with_view synthesizes view-only account-wide plan windows.
        let view_only_acct =
            ah_credentials::Account::new("view-only".into(), AgentSoftware::Claude);
        let merged = book.snapshots_with_view(Some(&view));
        let view_only_limits =
            ah_credentials::LimitSnapshotSource::account_limits(&merged, &view_only_acct);
        assert_eq!(
            view_only_limits.limited_until(now),
            Some(chrono::DateTime::<chrono::Utc>::from_timestamp_millis(three_day_ms).unwrap()),
            "snapshots_with_view must include LimitView-only limited windows"
        );
    }

    #[test]
    fn apply_drops_every_agent_credential_and_adds_the_account_headers() {
        let credential = UpstreamCredential::new(
            "acct",
            AgentSoftware::Gemini,
            ProviderKind::Google,
            &CredentialInfo::api_key("injected-google"),
        )
        .expect("credential");
        let forwarded = credential.apply(&headers(&[
            ("Authorization", "Bearer agent"),
            ("X-Api-Key", "agent"),
            ("x-goog-api-key", "agent"),
            ("ChatGPT-Account-Id", "agent"),
            ("OpenAI-Organization", "agent"),
            ("content-type", "application/json"),
        ]));
        assert!(
            !forwarded.iter().any(|(_, value)| value.contains("agent")),
            "{forwarded:?}"
        );
        assert!(forwarded.contains(&("content-type".into(), "application/json".into())));
        assert!(forwarded.contains(&("x-goog-api-key".into(), "injected-google".into())));
        assert!(forwarded.contains(&("x-api-key".into(), "injected-google".into())));
    }

    #[test]
    fn apply_adds_the_oauth_beta_for_claude_subscription_tokens() {
        let credential = UpstreamCredential::new(
            "setup",
            AgentSoftware::Claude,
            ProviderKind::Anthropic,
            &CredentialInfo::oauth_subscription("sk-ant-oat01-fake"),
        )
        .expect("credential");
        let forwarded = credential.apply(&headers(&[
            ("x-api-key", "ah-proxy-managed"),
            (
                "anthropic-beta",
                "claude-code-20250219, fine-grained-tool-streaming-2025-05-14",
            ),
        ]));
        let beta: Vec<&str> = forwarded
            .iter()
            .filter(|(name, _)| name == "anthropic-beta")
            .map(|(_, value)| value.as_str())
            .collect();
        assert_eq!(
            beta,
            vec!["claude-code-20250219,fine-grained-tool-streaming-2025-05-14,oauth-2025-04-20"]
        );
        assert!(forwarded.contains(&("authorization".into(), "Bearer sk-ant-oat01-fake".into())));
        assert!(!forwarded.iter().any(|(name, _)| name == "x-api-key"));

        // An API key gets no beta header.
        let key = UpstreamCredential::new(
            "key",
            AgentSoftware::Claude,
            ProviderKind::Anthropic,
            &CredentialInfo::api_key("sk-ant-api03-fake"),
        )
        .expect("credential");
        assert!(!key.apply(&[]).iter().any(|(name, _)| name == "anthropic-beta"));
    }

    #[test]
    fn strip_query_credentials_removes_only_key_parameters() {
        let mut url = reqwest::Url::parse(
            "https://generativelanguage.googleapis.com/v1/m?alt=sse&key=k&KEY=x",
        )
        .expect("url");
        assert!(strip_query_credentials(&mut url));
        assert_eq!(url.query(), Some("alt=sse"));
        // Percent-encoded names, duplicates and empty values are all the
        // same parameter to a server that decodes the query.
        let mut encoded = reqwest::Url::parse(
            "https://generativelanguage.googleapis.com/v1/m?%6Bey=a&k%65y=b&key&key=&alt=sse&keys=x",
        )
        .expect("url");
        assert!(strip_query_credentials(&mut encoded));
        assert_eq!(encoded.query(), Some("alt=sse&keys=x"));
        let mut only = reqwest::Url::parse("https://example.com/v1?key=k").expect("url");
        assert!(strip_query_credentials(&mut only));
        assert_eq!(only.as_str(), "https://example.com/v1");
        let mut none = reqwest::Url::parse("https://example.com/v1?alt=sse").expect("url");
        assert!(!strip_query_credentials(&mut none));
        assert_eq!(none.query(), Some("alt=sse"));
    }

    #[test]
    fn injection_hosts_keep_each_provider_on_its_own_hosts() {
        assert_eq!(
            injection_hosts(AgentSoftware::Claude, ProviderKind::Anthropic),
            vec!["api.anthropic.com"]
        );
        assert_eq!(
            injection_hosts(AgentSoftware::Codex, ProviderKind::OpenAi),
            vec!["api.openai.com", "chatgpt.com"]
        );
        assert_eq!(
            injection_hosts(AgentSoftware::Grok, ProviderKind::OpenAi),
            vec!["api.x.ai", "cli-chat-proxy.grok.com"]
        );
        // OpenCode talks to both Anthropic and OpenAI: each key stays on its
        // own provider's host.
        assert_eq!(
            injection_hosts(AgentSoftware::Opencode, ProviderKind::Anthropic),
            vec!["api.anthropic.com"]
        );
        assert_eq!(
            injection_hosts(AgentSoftware::Opencode, ProviderKind::OpenAi),
            vec!["api.openai.com", "chatgpt.com"]
        );
        // OpenCode's Copilot login goes to Copilot's API only.
        assert_eq!(
            injection_hosts(AgentSoftware::Opencode, ProviderKind::GitHub),
            vec!["api.githubcopilot.com"]
        );
        // OpenCode's own key goes to its gateway only, and only OpenCode
        // presents it.
        assert_eq!(
            CredentialAudience::OpenCodeGateway.hosts(AgentSoftware::Opencode),
            vec![OPENCODE_GATEWAY_HOST]
        );
        for agent in AgentSoftware::all() {
            if *agent != AgentSoftware::Opencode {
                assert!(
                    CredentialAudience::OpenCodeGateway.hosts(*agent).is_empty(),
                    "{agent:?}"
                );
            }
        }
        // A `copilot` account's GitHub token goes to Copilot's API only (G9,
        // decision Q55).
        assert_eq!(
            injection_hosts(AgentSoftware::Copilot, ProviderKind::GitHub),
            vec!["api.githubcopilot.com"]
        );
        // Every injection host is one the remote proxy intercepts.
        let intercepted = ah_domain_types::remote_proxy_intercept_hosts();
        for agent in AgentSoftware::all() {
            for provider in [
                ProviderKind::OpenAi,
                ProviderKind::Anthropic,
                ProviderKind::Google,
                ProviderKind::Cursor,
            ] {
                for host in injection_hosts(*agent, provider) {
                    assert!(intercepted.contains(&host), "{agent:?} {host}");
                }
            }
        }
    }

    /// Pinned: which intercepted hosts the proxy can inject for, so adding an
    /// intercepted host (or an injection rule) is an explicit decision here.
    #[test]
    fn intercepted_hosts_without_injection_rule_are_pinned() {
        let uncovered: Vec<&str> = ah_domain_types::remote_proxy_intercept_hosts()
            .into_iter()
            .filter(|host| !has_injection_rule(host))
            .collect();
        assert_eq!(
            uncovered,
            vec![
                // The token endpoint hosts of the logins the proxy refreshes:
                // it answers them itself and presents no credential there
                // (`super::super::auth_host`). agy's Cloud Code hosts have
                // the Google login's rule (decision Q32).
                "auth.openai.com",
                "auth.x.ai",
                "authapi.ampcode.com",
                "oauth2.googleapis.com",
                // Claude Code's claude.ai token host (G2, Q40): the held
                // login is never presented there.
                "platform.claude.com",
            ]
        );
        assert!(!has_injection_rule("platform.claude.com"));
        // Amp accounts are storable (G6): Amp's API has the rule of an Amp
        // account's key or access token.
        assert!(AgentSoftware::Amp.supports_credentials());
        assert!(has_injection_rule("ampcode.com"));
        assert!(!has_injection_rule("static.ampcode.com"));
        // OpenCode accounts are storable (G5): its gateway and Copilot's API
        // have rules.
        assert!(AgentSoftware::Opencode.supports_credentials());
        assert!(has_injection_rule(OPENCODE_GATEWAY_HOST));
        assert!(has_injection_rule("api.githubcopilot.com"));
        assert!(has_injection_rule("API.Anthropic.com"));
        assert!(!has_injection_rule("example.com"));
        assert_eq!(
            agy_google_hosts(),
            vec![
                "cloudcode-pa.googleapis.com",
                "daily-cloudcode-pa.googleapis.com",
                "businessaicode.googleapis.com",
                "aicode.googleapis.com",
                "www.googleapis.com",
            ],
            "an agy Google access token goes to agy's Cloud Code hosts, its Remote Agents \
             host (RLP-AREQ9) and its identity host"
        );
        // Decision Q48: Gemini CLI's Google login goes to its Code Assist host
        // and the identity host, never to the Gemini API its keys use.
        assert_eq!(
            google_login_hosts(AgentSoftware::Gemini),
            vec!["cloudcode-pa.googleapis.com", "www.googleapis.com"]
        );
        assert!(has_injection_rule("aicode.googleapis.com"));
        assert!(
            !google_login_hosts(AgentSoftware::Gemini).contains(&"aicode.googleapis.com"),
            "agy's Remote Agents host is agy's own"
        );
        assert!(google_login_hosts(AgentSoftware::Codex).is_empty());
        assert_eq!(
            injection_hosts(AgentSoftware::Gemini, ProviderKind::Google),
            vec!["generativelanguage.googleapis.com"],
            "a Gemini API key goes to the Gemini API only"
        );
        assert!(is_identity_request("GET", "/oauth2/v2/userinfo?alt=json"));
        assert!(is_identity_request("get", "/oauth2/v3/userinfo"));
        for (method, target) in [
            ("POST", "/oauth2/v2/userinfo"),
            ("GET", "/drive/v3/files"),
            ("GET", "/oauth2/v3/tokeninfo?access_token=x"),
            ("GET", "/oauth2/v2/userinfo/../../drive/v3/files"),
        ] {
            assert!(!is_identity_request(method, target), "{method} {target}");
        }
    }

    /// Decision Q42: every intercepted host with an injection rule has a
    /// path allowlist (the identity host has its own, stricter rule), and
    /// every allowlist is of such a host, so a host cannot gain an injection
    /// rule without one.
    #[test]
    fn every_injected_host_has_a_path_allowlist() {
        let injected: Vec<&str> = ah_domain_types::remote_proxy_intercept_hosts()
            .into_iter()
            .filter(|host| has_injection_rule(host))
            .collect();
        assert!(injected.contains(&"api.anthropic.com"));
        for host in &injected {
            assert_eq!(
                super::super::path_policy::has_policy(host),
                !is_identity_host(host),
                "{host}"
            );
        }
        for (host, _, _) in super::super::path_policy::KNOWN_MINTING {
            assert!(injected.contains(host), "{host} is an injected host");
        }
        assert_eq!(
            split_target("/api/internal?getUserInfo&x=1"),
            (
                "/api/internal".to_string(),
                Some("getUserInfo&x=1".to_string())
            )
        );
        assert_eq!(
            split_target("https://ampcode.com/api/../api/internal?createAccessToken"),
            (
                "/api/internal".to_string(),
                Some("createAccessToken".to_string())
            )
        );
    }

    #[test]
    fn opencode_own_key_is_presented_to_the_gateway_only() {
        let own = serde_json::json!({ "OPENCODE_API_KEY": "fake-opencode-key" });
        let (provider, info) =
            credential_info_from_stored(AgentSoftware::Opencode, &own).expect("mapped");
        let audience = CredentialAudience::of_stored(AgentSoftware::Opencode, provider, &own);
        assert_eq!(audience, CredentialAudience::OpenCodeGateway);
        let credential = UpstreamCredential::for_audience(
            "oc",
            AgentSoftware::Opencode,
            provider,
            audience,
            &info,
        )
        .expect("credential");
        assert!(credential.serves_host(OPENCODE_GATEWAY_HOST));
        assert!(!credential.serves_host("api.openai.com"));
        assert!(!credential.serves_host("api.anthropic.com"));
        assert!(credential.apply(&[]).contains(&(
            "authorization".to_string(),
            "Bearer fake-opencode-key".to_string()
        )));

        // A provider key in the same payload wins, as in the shared mapping,
        // and belongs to that provider's host, never the gateway.
        let both = serde_json::json!({
            "OPENCODE_API_KEY": "fake-opencode-key",
            "ANTHROPIC_API_KEY": "fake-anthropic-key",
        });
        let (provider, info) =
            credential_info_from_stored(AgentSoftware::Opencode, &both).expect("mapped");
        let audience = CredentialAudience::of_stored(AgentSoftware::Opencode, provider, &both);
        assert_eq!(
            audience,
            CredentialAudience::Provider(ProviderKind::Anthropic)
        );
        let credential = UpstreamCredential::for_audience(
            "oc",
            AgentSoftware::Opencode,
            provider,
            audience,
            &info,
        )
        .expect("credential");
        assert!(credential.serves_host("api.anthropic.com"));
        assert!(!credential.serves_host(OPENCODE_GATEWAY_HOST));

        // Another agent's generic key is never OpenCode's gateway key.
        assert_eq!(
            CredentialAudience::of_stored(AgentSoftware::Codex, ProviderKind::OpenAi, &own),
            CredentialAudience::Provider(ProviderKind::OpenAi)
        );
    }

    #[test]
    fn upstream_credential_debug_redacts_values() {
        let credential = UpstreamCredential::new(
            "acct",
            AgentSoftware::Codex,
            ProviderKind::OpenAi,
            &CredentialInfo::api_key("sk-secret-value"),
        )
        .expect("credential");
        let debug = format!("{credential:?}");
        assert!(!debug.contains("sk-secret-value"), "{debug}");
        assert!(debug.contains("authorization"), "{debug}");
    }

    /// Decision Q99: a Claude account that is a static subscription token
    /// (a minted setup token, or a stored key with the OAuth prefix) is
    /// described to the device as `claude-oauth-token`, so its Claude Code
    /// runs in subscription mode; an Anthropic API key is not described, so
    /// the device keeps API-key mode. The bearer the device sends is replaced
    /// by the account's token either way.
    #[test]
    fn a_claude_setup_token_is_described_as_a_subscription_token() {
        let mut account = Account::new("setup".to_string(), AgentSoftware::Claude);
        account.status = AccountStatus::Active;
        for payload in [
            serde_json::json!({ "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-fake-setup", "token_kind": "setup-token" }),
            serde_json::json!({ "api_key": "sk-ant-oat01-fake-prefixed" }),
        ] {
            let credential = credential_from_payload(&account, &payload).expect("credential");
            assert_eq!(
                credential.placeholder(),
                Some(&PlaceholderDescriptor::ClaudeOauthToken {}),
                "{payload}"
            );
            let applied = credential.apply(&headers(&[
                ("authorization", "Bearer ah-proxy-managed"),
                ("anthropic-beta", "oauth-2025-04-20"),
            ]));
            assert!(
                applied.iter().any(|(name, value)| name == "authorization"
                    && value.starts_with("Bearer sk-ant-oat01-fake")),
                "{applied:?}"
            );
            assert!(!applied.iter().any(|(_, value)| value.contains("ah-proxy-managed")));
        }
        let key = serde_json::json!({ "api_key": "sk-ant-api03-fake-key" });
        let credential = credential_from_payload(&account, &key).expect("key");
        assert!(credential.placeholder().is_none());
    }

    /// OpenCode's gateway takes its key in the header of the protocol the
    /// request speaks; the proxy replaces exactly the credential headers the
    /// request carried (G5).
    #[test]
    fn opencode_gateway_key_follows_the_header_shape_of_the_request() {
        let payload = serde_json::json!({ "opencode-go": { "type": "api", "key": "fake-go" } });
        let mut account = Account::new("go".to_string(), AgentSoftware::Opencode);
        account.status = AccountStatus::Active;
        let credential = credential_from_payload(&account, &payload).expect("credential");
        assert!(credential.serves_host(OPENCODE_GATEWAY_HOST));
        assert_eq!(
            credential.placeholder(),
            Some(&PlaceholderDescriptor::OpencodeKey {
                provider: "opencode-go".into()
            })
        );
        type Headers = &'static [(&'static str, &'static str)];
        let shapes: [(Headers, Headers); 5] = [
            (
                &[("Authorization", "Bearer ah-proxy-managed")],
                &[("authorization", "Bearer fake-go")],
            ),
            (
                &[("x-api-key", "ah-proxy-managed")],
                &[("x-api-key", "fake-go")],
            ),
            (
                &[("X-Goog-Api-Key", "ah-proxy-managed")],
                &[("x-goog-api-key", "fake-go")],
            ),
            // None: Bearer.
            (&[], &[("authorization", "Bearer fake-go")]),
            // Both: both replaced, nothing of the agent's forwarded.
            (
                &[
                    ("x-api-key", "real-key-left-on-the-device"),
                    ("authorization", "Bearer ah-proxy-managed"),
                ],
                &[
                    ("x-api-key", "fake-go"),
                    ("authorization", "Bearer fake-go"),
                ],
            ),
        ];
        for (sent, expected) in shapes {
            let mut request = headers(sent);
            request.push(("content-type".to_string(), "application/json".to_string()));
            let applied = credential.apply(&request);
            let credentials: Vec<(String, String)> = applied
                .iter()
                .filter(|(name, _)| is_agent_credential_header(name))
                .cloned()
                .collect();
            assert_eq!(credentials, headers(expected), "{sent:?}");
            assert!(
                applied.contains(&("content-type".to_string(), "application/json".to_string()))
            );
        }
        // A provider key of an OpenCode account keeps its provider's shape,
        // and names the provider in its descriptor (Q106 as amended).
        let anthropic = serde_json::json!({ "anthropic": { "type": "api", "key": "fake-a" } });
        let credential = credential_from_payload(&account, &anthropic).expect("anthropic");
        assert_eq!(
            credential.placeholder(),
            Some(&PlaceholderDescriptor::OpencodeKey {
                provider: "anthropic".into()
            })
        );
        assert_eq!(
            credential.apply(&headers(&[("authorization", "Bearer x")])),
            headers(&[("x-api-key", "fake-a")])
        );
    }

    /// ACS-AREQ1 (`specs/3rd-Party-Agents/Credential-Switching-Shim.md`
    /// § Sequence): a switched OpenCode session with a shim is answered by
    /// M1 (the shim wrote the new account's placeholder login, the request
    /// gets the measured `503`), and the next request's identity is logged as
    /// adopted. Without a shim the request is substituted and nothing is
    /// recorded.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_switched_session_with_a_shim_is_answered_by_m1_and_its_adoption_logged() {
        use super::super::switch_coordinator::SwitchCoordinator;
        use crate::remote::auth::{AuthenticatedDevice, DeviceIdentity};
        use ah_credentials::held_placeholder::PlaceholderDescriptor;
        use ah_credentials::switch_shim::{
            ConfigRoot, LineShimChannel, NativeLoginWriter, ShimEndpoint, ShimKey,
            serve_shim_channel,
        };

        let state = tempfile::tempdir().expect("state");
        let sessions = Arc::new(
            CaptureSessions::open(
                state.path(),
                super::super::capture::CaptureSessionLimits::default(),
            )
            .expect("sessions"),
        );
        let device = AuthenticatedDevice {
            identity: DeviceIdentity {
                device_id: "device-a".to_string(),
            },
            token_sha256: "aa".to_string(),
            capture_session_id: None,
        };
        let request = CaptureSessions::parse_request(
            serde_json::json!({"ah_session_id": "01J-acs", "agent": "opencode"})
                .to_string()
                .as_bytes(),
        )
        .expect("request");
        let session = sessions
            .issue(&device, &request, "account-a", SelectionReason::Named)
            .expect("session");
        let accounts = Arc::new(RemoteAccounts {
            source: Arc::new(RegistryCredentialSource::new(None, None)),
            book: Arc::default(),
            sessions: sessions.clone(),
            selection_turn: tokio::sync::Mutex::new(()),
            coordinator: SwitchCoordinator::default(),
            traffic: Default::default(),
            bindings: Default::default(),
            selection_counters: Default::default(),
            usage: std::sync::OnceLock::new(),
            context: std::sync::OnceLock::new(),
            cold_cache: Default::default(),
            usage_metrics: Default::default(),
        });
        let credential = |name: &str, account_id: &str| {
            let mut credential = UpstreamCredential::new(
                name,
                AgentSoftware::Opencode,
                ProviderKind::OpenAi,
                &CredentialInfo::api_key("fake-upstream-key"),
            )
            .expect("credential");
            credential.placeholder = Some(PlaceholderDescriptor::CodexChatgpt {
                account_id: Some(account_id.to_string()),
                plan_type: None,
            });
            credential
        };
        let injection = ConnectionInjection::new(
            credential("account-a", "acct-a"),
            session.clone(),
            accounts.clone(),
        );
        let events = state
            .path()
            .join(super::super::capture::CAPTURE_SESSIONS_DIR)
            .join(session.id())
            .join("events.jsonl");
        let events_text = || std::fs::read_to_string(&events).unwrap_or_default();

        assert_eq!(
            injection.coordinate_switch(&credential("account-b", "acct-b"), None).await,
            None
        );
        assert!(!events_text().contains("switch_"), "{}", events_text());

        let home = tempfile::tempdir().expect("home");
        let key = ShimKey::generate();
        let (proxy_side, shim_side) = tokio::net::UnixStream::pair().expect("pair");
        let (root, shim_key, shim_session) = (
            home.path().to_path_buf(),
            key.clone(),
            session.id().to_string(),
        );
        let _shim = tokio::spawn(async move {
            let mut writer = NativeLoginWriter::new(&root, shim_session, shim_key)?;
            let (reader, output) = shim_side.into_split();
            serve_shim_channel(reader, output, &mut writer).await
        });
        let (reader, writer) = proxy_side.into_split();
        assert!(!accounts.coordinator.attach(Arc::new(LineShimChannel::new(
            ShimEndpoint {
                session: session.id().to_string(),
                key,
                agent: AgentSoftware::Opencode,
                version: Some("1.19.0".to_string()),
                root: ConfigRoot::Home,
            },
            reader,
            writer,
        ))));

        let answer = injection
            .coordinate_switch(&credential("account-b", "acct-b"), None)
            .await
            .expect("M1 answers the request");
        assert_eq!(answer.status, 503);
        assert_eq!(answer.content_type, "application/json");
        let auth: serde_json::Value = serde_json::from_slice(
            &std::fs::read(home.path().join(".local/share/opencode/auth.json")).expect("auth"),
        )
        .expect("json");
        assert_eq!(auth["openai"]["accountId"], "acct-b");
        assert!(
            events_text().contains("\"switch_ordered\""),
            "{}",
            events_text()
        );

        injection.observe_switch_adoption(&headers(&[("ChatGPT-Account-Id", "acct-b")]), b"");
        assert!(
            events_text().contains("\"switch_adopted\""),
            "{}",
            events_text()
        );
        assert!(!events_text().contains("fake-upstream-key"));
    }
    /// Decision Q111: every refusal the proxy decides from its own registry
    /// is a final `403`; the transient kinds keep `503` with `Retry-After`,
    /// and a provider's verdict on the account's credential (and the store
    /// being unreadable) keeps `502`. Every variant is listed, so a new one
    /// must be classified here.
    #[test]
    fn policy_refusals_are_final_403_and_provider_verdicts_stay_502() {
        let account = || "acct".to_string();
        let message = || "why".to_string();
        let expected: Vec<(InjectionError, u16)> = vec![
            (
                InjectionError::NoAccount {
                    agent: "codex".into(),
                },
                403,
            ),
            (
                InjectionError::AccountNotFound {
                    agent: "codex".into(),
                    account: account(),
                },
                403,
            ),
            (InjectionError::AccountInactive { account: account() }, 403),
            (InjectionError::AccountLocked { account: account() }, 403),
            (
                InjectionError::RotatingCredentialUnsupported { account: account() },
                403,
            ),
            (
                InjectionError::HeldCredentialMissing { account: account() },
                403,
            ),
            (
                InjectionError::UnsupportedCredential {
                    account: account(),
                    held: None,
                },
                403,
            ),
            (
                InjectionError::ProviderNotRouted {
                    account: account(),
                    provider: "openai",
                },
                403,
            ),
            (
                InjectionError::HostNotServed {
                    account: account(),
                    host: "opencode.ai".into(),
                },
                403,
            ),
            (
                InjectionError::NoInjectionRule {
                    host: "x.test".into(),
                },
                403,
            ),
            (InjectionError::PolicyRefused { message: message() }, 403),
            (InjectionError::CredentialStoreUnavailable, 502),
            (
                InjectionError::HeldNeedsLogin {
                    account: account(),
                    message: message(),
                },
                502,
            ),
            (
                InjectionError::HeldTrustedDeviceRequired {
                    account: account(),
                    message: message(),
                },
                502,
            ),
            (
                InjectionError::HeldReuseDetected {
                    account: account(),
                    message: message(),
                },
                502,
            ),
            (
                InjectionError::GoogleNeedsLogin {
                    account: account(),
                    message: message(),
                },
                502,
            ),
            (
                InjectionError::CursorKeyRejected {
                    account: account(),
                    message: message(),
                },
                502,
            ),
            (
                InjectionError::CursorLoginExpired {
                    account: account(),
                    message: message(),
                },
                502,
            ),
            (
                InjectionError::HeldRefreshUnavailable {
                    account: account(),
                    retry_after_secs: 7,
                    message: message(),
                },
                503,
            ),
            (
                InjectionError::GoogleRefreshUnavailable {
                    account: account(),
                    retry_after_secs: 7,
                    message: message(),
                },
                503,
            ),
            (
                InjectionError::CursorExchangeUnavailable {
                    account: account(),
                    retry_after_secs: 7,
                    message: message(),
                },
                503,
            ),
        ];
        for (error, status) in &expected {
            assert_eq!(error.http_status(), *status, "{} ({error})", error.code());
            assert_eq!(
                error.is_final_policy_refusal(),
                *status == 403,
                "{} is final exactly when it is a 403",
                error.code()
            );
            assert_eq!(
                error.retry_after_secs().is_some(),
                *status == 503,
                "{} carries Retry-After exactly when it is a 503",
                error.code()
            );
        }
        // The list names every variant once (the discriminants are distinct).
        let codes: std::collections::BTreeSet<&str> =
            expected.iter().map(|(error, _)| error.code()).collect();
        assert_eq!(codes.len(), expected.len());
    }

    /// Decision Q106 as amended: an OpenCode account that is a provider API
    /// key carries an `opencode-key` descriptor naming the key's provider,
    /// and the key is presented on that provider's hosts, never on the
    /// gateway. A Zen key keeps the gateway's descriptor. A Google key is
    /// not served to OpenCode at all (the remote proxy routes no Google host
    /// for it, `remote_proxy_provider_not_routed`, as before), so no
    /// descriptor question arises for it.
    #[test]
    fn opencode_provider_key_account_carries_a_descriptor_naming_its_provider() {
        let mut google = Account::new("google-key".to_string(), AgentSoftware::Opencode);
        google.status = AccountStatus::Active;
        assert!(matches!(
            credential_from_payload(
                &google,
                &serde_json::json!({ "google": { "type": "api", "key": "AIza-fake" } })
            ),
            Err(InjectionError::ProviderNotRouted {
                provider: "google",
                ..
            })
        ));
        for (payload, provider_id, served, not_served) in [
            (
                serde_json::json!({ "openai": { "type": "api", "key": "sk-fake-openai" } }),
                "openai",
                "api.openai.com",
                OPENCODE_GATEWAY_HOST,
            ),
            (
                serde_json::json!({ "anthropic": { "type": "api", "key": "sk-ant-fake" } }),
                "anthropic",
                "api.anthropic.com",
                "api.openai.com",
            ),
            (
                serde_json::json!({ "opencode": { "type": "api", "key": "fake-zen" } }),
                "opencode",
                OPENCODE_GATEWAY_HOST,
                "api.openai.com",
            ),
        ] {
            let mut account = Account::new(format!("{provider_id}-key"), AgentSoftware::Opencode);
            account.status = AccountStatus::Active;
            let credential = credential_from_payload(&account, &payload).expect("credential");
            assert_eq!(
                credential.placeholder(),
                Some(&PlaceholderDescriptor::OpencodeKey {
                    provider: provider_id.into()
                }),
                "{provider_id}"
            );
            assert_eq!(
                credential.placeholder().and_then(|d| d.opencode_provider()),
                Some(provider_id)
            );
            assert!(
                credential.serves_host(served),
                "{provider_id} serves {served}"
            );
            assert!(
                !credential.serves_host(not_served),
                "{provider_id} does not serve {not_served}"
            );
            credential
                .placeholder()
                .expect("descriptor")
                .validate_for(AgentSoftware::Opencode)
                .expect("a served provider id validates on the device");
        }
    }

    /// A credential source whose registry is a fixed table, for the
    /// decision-Q118 tests below. Justification: the property under test is
    /// how [`RemoteAccounts::bound_credential`] reacts to each refusal the
    /// registry can give for a bound account (removed, inactive, locked)
    /// and to what selection then offers (another account, none, a policy
    /// refusal); the real registry, its files and its selection are covered
    /// end to end by `tests/remote_account_loss.rs` against `serve-remote`.
    struct TableSource {
        /// The answer for each bound account; an account missing here is
        /// `AccountNotFound`.
        resolved: std::collections::HashMap<String, Result<(), InjectionError>>,
        /// What a selection gets: the first of these not excluded, else
        /// `NoAccount`; `Err` answers every selection.
        selectable: Result<Vec<String>, InjectionError>,
        /// The selection requests seen.
        requests: std::sync::Mutex<Vec<SeenSelection>>,
    }

    /// What [`TableSource`] saw of one selection request: its excluded
    /// accounts, its affinity hint and whether it asked for alternates only.
    type SeenSelection = (Vec<String>, Option<String>, bool);

    fn claude_credential(name: &str) -> UpstreamCredential {
        UpstreamCredential::new(
            name,
            AgentSoftware::Claude,
            ProviderKind::Anthropic,
            &CredentialInfo::api_key("fake-upstream-key"),
        )
        .expect("credential")
    }

    impl UpstreamCredentialSource for TableSource {
        fn resolve<'a>(
            &'a self,
            selection: &'a AccountSelection,
        ) -> BoxFuture<'a, Result<UpstreamCredential, InjectionError>> {
            Box::pin(async move {
                let name = selection.account.clone().unwrap_or_default();
                match self.resolved.get(&name) {
                    Some(Ok(())) => Ok(claude_credential(&name)),
                    Some(Err(error)) => Err(error.clone()),
                    None => Err(InjectionError::AccountNotFound {
                        agent: "claude".into(),
                        account: name,
                    }),
                }
            })
        }

        fn select<'a>(
            &'a self,
            request: &'a SelectionRequest,
            _book: &'a LimitBook,
        ) -> BoxFuture<'a, Result<SelectedCredential, InjectionError>> {
            Box::pin(async move {
                self.requests.lock().expect("requests").push((
                    request.exclude.clone(),
                    request.session_affinity.clone(),
                    request.alternates_only,
                ));
                let names = self.selectable.clone()?;
                names
                    .into_iter()
                    .find(|name| !request.exclude.contains(name))
                    .map(|name| {
                        SelectedCredential::new(
                            claude_credential(&name),
                            BindingDecision::unranked(SelectionReason::Policy, None),
                        )
                    })
                    .ok_or(InjectionError::NoAccount {
                        agent: "claude".into(),
                    })
            })
        }
    }

    /// A Claude capture session bound to `account-a` (`reason` says how),
    /// and the accounts of `source` around it.
    fn session_bound_to_a(
        state: &Path,
        reason: SelectionReason,
        source: TableSource,
    ) -> (Arc<CaptureSession>, RemoteAccounts) {
        use crate::remote::auth::{AuthenticatedDevice, DeviceIdentity};
        let sessions = Arc::new(
            CaptureSessions::open(
                state,
                super::super::capture::CaptureSessionLimits::default(),
            )
            .expect("sessions"),
        );
        let device = AuthenticatedDevice {
            identity: DeviceIdentity {
                device_id: "device-a".to_string(),
            },
            token_sha256: "aa".to_string(),
            capture_session_id: None,
        };
        let request = CaptureSessions::parse_request(
            serde_json::json!({"ah_session_id": "01J-q118", "agent": "claude"})
                .to_string()
                .as_bytes(),
        )
        .expect("request");
        let session = sessions.issue(&device, &request, "account-a", reason).expect("session");
        sessions.record_affinity(AgentSoftware::Claude, "01J-q118", "account-a");
        let accounts = RemoteAccounts {
            source: Arc::new(source),
            book: Arc::default(),
            sessions,
            selection_turn: tokio::sync::Mutex::new(()),
            coordinator: super::super::switch_coordinator::SwitchCoordinator::default(),
            traffic: Default::default(),
            bindings: Default::default(),
            selection_counters: Default::default(),
            usage: std::sync::OnceLock::new(),
            context: std::sync::OnceLock::new(),
            cold_cache: Default::default(),
            usage_metrics: Default::default(),
        };
        (session, accounts)
    }

    fn table(
        a: Option<Result<(), InjectionError>>,
        selectable: Result<Vec<String>, InjectionError>,
    ) -> TableSource {
        let mut resolved: std::collections::HashMap<_, _> = [
            ("account-b".to_string(), Ok(())),
            ("account-c".to_string(), Ok(())),
        ]
        .into();
        if let Some(a) = a {
            resolved.insert("account-a".to_string(), a);
        }
        TableSource {
            resolved,
            selectable,
            requests: std::sync::Mutex::default(),
        }
    }

    fn events_of(state: &Path, session: &CaptureSession) -> Vec<serde_json::Value> {
        std::fs::read_to_string(
            state
                .join(super::super::capture::CAPTURE_SESSIONS_DIR)
                .join(session.id())
                .join("events.jsonl"),
        )
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
    }

    /// Decision Q118: an unnamed session whose account was removed from the
    /// registry, or is not active, is moved to the account selection gives
    /// it without that one: the binding (durably), the affinity record, an
    /// `account_switched` event with the reason, and the switch counter.
    #[tokio::test]
    async fn an_unnamed_session_leaves_a_removed_or_inactive_account() {
        let inactive = InjectionError::AccountInactive {
            account: "account-a".into(),
        };
        for (a, reason) in [
            (None, "account_removed"),
            (Some(Err(inactive)), "account_inactive"),
        ] {
            let state = tempfile::tempdir().expect("state");
            let source = table(a, Ok(vec!["account-a".into(), "account-b".into()]));
            let (session, accounts) =
                session_bound_to_a(state.path(), SelectionReason::Policy, source);
            let credential = accounts.credential_for(&session).await.expect("served");
            assert_eq!(credential.account_name(), "account-b", "{reason}");
            assert_eq!(session.binding().account.as_deref(), Some("account-b"));
            assert_eq!(session.binding().reason, Some(SelectionReason::Switched));
            assert_eq!(
                accounts.sessions.affinity(AgentSoftware::Claude, "01J-q118").as_deref(),
                Some("account-b")
            );
            let events = events_of(state.path(), &session);
            assert!(
                events.iter().any(|event| event["event"] == "account_switched"
                    && event["account"] == "account-b"
                    && event["from_account"] == "account-a"
                    && event["reason"] == reason),
                "{events:?}"
            );
            assert_eq!(accounts.coordinator.counts().switches.len(), 1, "{reason}");
            assert_eq!(accounts.coordinator.counts().switches[0].1.as_str(), reason);
            // The next request is served on the new binding without moving.
            let again = accounts.credential_for(&session).await.expect("served again");
            assert_eq!(again.account_name(), "account-b");
            assert_eq!(accounts.coordinator.counts().switches[0].2, 1, "moved once");
        }
    }

    /// ABG-M1 (`specs/Remote-LLM-Proxy-Account-Selection.md` § Affinity):
    /// the AH session's affinity record is the binding's authority. A switch
    /// from `account-a` to `account-b` (here: `account-a` was removed) is
    /// interrupted after its first durable write; the restarted proxy
    /// reloads the capture session, and a reopened capture session of the
    /// same AH session is answered from the affinity record (step 2): both
    /// are on one account. Control: the uninterrupted switch reloads
    /// `account-b` both ways.
    #[tokio::test]
    async fn a_crash_between_the_binding_writes_reloads_the_affinity_records_account() {
        use super::super::capture::simulated_crash;
        use crate::remote::auth::{AuthenticatedDevice, DeviceIdentity};
        for interrupted in [true, false] {
            let state = tempfile::tempdir().expect("state");
            let source = table(None, Ok(vec!["account-a".into(), "account-b".into()]));
            let (session, accounts) =
                session_bound_to_a(state.path(), SelectionReason::Policy, source);
            if interrupted {
                simulated_crash::after_binding_writes(1);
            }
            let served =
                accounts.credential_for(&session).await.map(|c| c.account_name().to_string());
            simulated_crash::restart();
            assert_eq!(
                served.as_deref().ok(),
                Some("account-b"),
                "the switch served"
            );
            let id = session.id().to_string();
            drop(session);
            drop(accounts);

            let restarted = CaptureSessions::open(
                state.path(),
                super::super::capture::CaptureSessionLimits::default(),
            )
            .expect("sessions");
            let device = AuthenticatedDevice {
                identity: DeviceIdentity {
                    device_id: "device-a".to_string(),
                },
                token_sha256: "aa".to_string(),
                capture_session_id: None,
            };
            let reloaded = restarted.bind(&id, &device).expect("reloaded").binding().account;
            // What step 2 answers a new capture session of the AH session.
            let reopened = restarted.affinity(AgentSoftware::Claude, "01J-q118");
            assert_eq!(
                reloaded, reopened,
                "interrupted={interrupted}: the reloaded capture session and a reopened one \
                 are on one account"
            );
            if !interrupted {
                assert_eq!(reloaded.as_deref(), Some("account-b"));
            }
        }
    }

    /// Decision Q118: a connection that waited for the selection turn while
    /// another moved the session finds the session's new account lost in
    /// turn; the session moves off that one too, from it, once.
    #[tokio::test]
    async fn a_session_moved_onto_an_account_lost_since_moves_again() {
        let state = tempfile::tempdir().expect("state");
        // `account-a` (the current binding) and `account-x` (the account
        // this connection saw lost) are both gone; `account-b` serves.
        let source = table(None, Ok(vec!["account-a".into(), "account-b".into()]));
        let (session, accounts) =
            session_bound_to_a(state.path(), SelectionReason::Switched, source);
        let credential = accounts
            .rebind_lost(
                &session,
                "account-x",
                SwitchReason::AccountRemoved,
                BOUND_ACCOUNT_REMOVED,
            )
            .await
            .expect("served");
        assert_eq!(credential.account_name(), "account-b");
        assert_eq!(session.binding().account.as_deref(), Some("account-b"));
        let events = events_of(state.path(), &session);
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(events[0]["from_account"], "account-a");
        assert_eq!(events[0]["reason"], "account_removed");
        assert_eq!(accounts.coordinator.counts().switches[0].2, 1);
    }

    /// Decision Q118: what selection is asked for when a session leaves a
    /// lost account.
    #[tokio::test]
    async fn the_new_account_is_selected_without_the_lost_one_or_a_hint() {
        let state = tempfile::tempdir().expect("state");
        let source = Arc::new(table(None, Ok(vec!["account-b".into()])));
        let (session, mut accounts) = session_bound_to_a(
            state.path(),
            SelectionReason::Policy,
            table(None, Ok(Vec::new())),
        );
        accounts.source = source.clone();
        accounts.credential_for(&session).await.expect("served");
        assert_eq!(
            *source.requests.lock().expect("requests"),
            vec![(vec!["account-a".to_string()], None, false)]
        );
    }

    /// Decision Q118 with step 1 of § Which account a session gets: a
    /// named session is never moved, and its own refusal stands; neither is
    /// any session over a refusal other than a removal or inactivity.
    #[tokio::test]
    async fn a_named_session_or_another_refusal_is_not_moved() {
        let locked = InjectionError::AccountLocked {
            account: "account-a".into(),
        };
        let cases = [
            (
                SelectionReason::Named,
                None,
                "remote_proxy_account_not_found",
            ),
            (
                SelectionReason::Named,
                Some(Err(InjectionError::AccountInactive {
                    account: "account-a".into(),
                })),
                "remote_proxy_account_inactive",
            ),
            (
                SelectionReason::Policy,
                Some(Err(locked)),
                "remote_proxy_account_locked",
            ),
        ];
        for (reason, a, code) in cases {
            let state = tempfile::tempdir().expect("state");
            let source = table(a, Ok(vec!["account-b".into()]));
            let (session, accounts) = session_bound_to_a(state.path(), reason, source);
            let error = accounts.credential_for(&session).await.expect_err("refused");
            assert_eq!(error.code(), code);
            assert_eq!(error.http_status(), 403);
            assert_eq!(session.binding().account.as_deref(), Some("account-a"));
            assert!(events_of(state.path(), &session).is_empty(), "{code}");
            assert!(accounts.coordinator.counts().switches.is_empty());
        }
    }

    /// Decision Q118: with no other account, the refusal is the final
    /// `403` `remote_proxy_no_account`, naming the account the session
    /// lost and what happened to it; a refusal of every account (the
    /// policy) names its own cause. The binding is kept.
    #[tokio::test]
    async fn with_no_other_account_the_loss_is_named() {
        let policy = InjectionError::PolicyRefused {
            message: "no account is permitted".into(),
        };
        let cases = [
            (
                None,
                Ok(Vec::new()),
                "remote_proxy_no_account",
                "was removed",
            ),
            (
                Some(Err(InjectionError::AccountInactive {
                    account: "account-a".into(),
                })),
                Ok(vec!["account-a".to_string()]),
                "remote_proxy_no_account",
                "is not active",
            ),
            (
                None,
                Err(policy.clone()),
                ah_credentials::config::DISJOINT_REPOSITORY_LLM_POLICY_CODE,
                "no account is permitted",
            ),
        ];
        for (a, selectable, code, says) in cases {
            let state = tempfile::tempdir().expect("state");
            let (session, accounts) =
                session_bound_to_a(state.path(), SelectionReason::Policy, table(a, selectable));
            let error = accounts.credential_for(&session).await.expect_err("refused");
            assert_eq!(error.code(), code);
            assert_eq!(error.http_status(), 403);
            let message = error.to_string();
            assert!(message.contains(says), "{message}");
            if code == "remote_proxy_no_account" {
                assert!(message.contains("\"account-a\""), "{message}");
            }
            assert_eq!(session.binding().account.as_deref(), Some("account-a"));
            assert!(accounts.coordinator.counts().switches.is_empty());
        }
    }
}

#[cfg(test)]
mod trusted_device_tests {
    use super::*;

    /// CLD-M1 (operator decision 2026-11-26): a held login refused as an
    /// untrusted device is refused with its own code, not as a needs-login.
    #[test]
    fn a_trusted_device_refusal_has_its_own_code() {
        let account = Account::new("work".to_string(), AgentSoftware::Claude);
        let error = InjectionError::held(
            &account,
            &HeldFailure::TrustedDeviceRequired {
                refusal: "untrusted_device".into(),
            },
        );
        assert!(matches!(
            error,
            InjectionError::HeldTrustedDeviceRequired { .. }
        ));
        assert_eq!(error.code(), ah_credentials::held::TRUSTED_DEVICE_REQUIRED);
        assert_ne!(error.code(), ah_credentials::held::NEEDS_LOGIN);
        assert!(
            error.to_string().contains("not an expired login"),
            "{error}"
        );
    }
}
