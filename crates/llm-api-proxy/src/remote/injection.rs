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
//! agy's Google-account login carries a refresh token, but Google's do not
//! rotate, so it is served without custody (decision Q32,
//! [`ah_credentials::google_login`]): the proxy refreshes its access token
//! itself, keeps it in memory, and presents it on agy's Cloud Code hosts as
//! `Authorization: Bearer`, looked up per request like a held login's, with
//! the same `401` rule. An agy login of another `auth_method` is
//! `remote_proxy_unsupported_credential`.
//!
//! Credential values are never logged or formatted: [`UpstreamCredential`]
//! redacts them in `Debug`, and error messages carry account and agent names
//! only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_credentials::google_login::{GoogleFailure, GoogleLogin, GoogleLogins};
use ah_credentials::held::{HeldFailure, HeldLoginShape, HeldLogins, RefreshEndpoints};
use ah_credentials::held_placeholder::PlaceholderDescriptor;
use ah_credentials::provider_headers::{
    AuthMode, ProviderKind, credential_info_from_stored, opencode_provider_key_info,
    provider_headers,
};
use ah_credentials::{Account, AccountRegistry, AccountStatus, CredentialKind, CredentialsConfig};
use ah_domain_types::AgentSoftware;
use futures::future::BoxFuture;

use super::capture::CaptureSession;
use crate::account_cache::ACCOUNT_BOUND_HEADERS;
use crate::mitm::{MitmCapture, UpstreamHeaders, UpstreamRefusal, UpstreamRequestHooks};
use crate::subscription_mode::ANTHROPIC_OAUTH_BETA_FEATURE;

/// Error code of a refused rotating credential (decision Q10).
pub const ROTATING_CREDENTIAL_UNSUPPORTED: &str = "remote_proxy_rotating_credential_unsupported";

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
        ProviderKind::GitHub | ProviderKind::OpenRouter => &[],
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
    pub const ALL: [Self; 7] = [
        Self::Provider(ProviderKind::OpenAi),
        Self::Provider(ProviderKind::Anthropic),
        Self::Provider(ProviderKind::Google),
        Self::Provider(ProviderKind::GitHub),
        Self::Provider(ProviderKind::Cursor),
        Self::Provider(ProviderKind::OpenRouter),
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
/// credential instead. Today these are OpenCode's gateway (`opencode.ai`:
/// the registry stores no OpenCode accounts, so the proxy never holds
/// OpenCode's own key). agy's Cloud Code hosts have a rule for agy's Google
/// login ([`agy_google_hosts`], decision Q32); Gemini CLI's OAuth login is
/// not presented there. The rule set follows the registry:
/// once OpenCode accounts become storable, `opencode.ai` gains a rule for
/// OpenCode's own key ([`CredentialAudience::OpenCodeGateway`]) without a
/// change here.
pub fn has_injection_rule(host: &str) -> bool {
    let host = crate::mitm::normalize_host(host);
    agy_google_hosts().contains(&host.as_str())
        || AgentSoftware::credential_capable_variants().iter().any(|agent| {
            CredentialAudience::ALL
                .iter()
                .any(|audience| audience.hosts(*agent).contains(&host.as_str()))
        })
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
    /// For a login the proxy refreshes, the non-secret shape the device's
    /// placeholder login is written from.
    placeholder: Option<PlaceholderDescriptor>,
}

/// The cache a refreshed login's current token comes from.
#[derive(Clone)]
enum Refreshed {
    /// A rotating login this host holds.
    Held(Arc<HeldBinding>),
    /// A Google login served without custody.
    Google(Arc<GoogleBinding>),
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
        let access = self
            .logins
            .current(&self.account, &self.login)
            .await
            .map_err(|failure| InjectionError::google(&self.account, &failure))?;
        let mut credential = google_credential(&self.account, &access.access_token)?;
        credential.refreshed = Some(Refreshed::Google(self.clone()));
        credential.placeholder = Some(PlaceholderDescriptor::agy_google());
        Ok((credential, access.generation))
    }
}

/// The hosts an agy Google access token is presented to: agy's own Cloud
/// Code frontends (its backend-serviced production hosts), and agy's
/// identity host ([`ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS`]) for the
/// identity requests [`is_identity_request`] admits, never another Google
/// API.
pub fn agy_google_hosts() -> Vec<&'static str> {
    AgentSoftware::AntiGravity
        .provider_model()
        .production_redirect_hosts()
        .filter(|host| !host.forward_only)
        .map(|host| host.host)
        .chain(ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS)
        .collect()
}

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

/// Whether `host` is an identity host.
fn is_identity_host(host: &str) -> bool {
    let host = crate::mitm::normalize_host(host);
    ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS.contains(&host.as_str())
}

/// The upstream credential of an agy Google access token: `Authorization:
/// Bearer`, for [`agy_google_hosts`].
fn google_credential(
    account: &str,
    access_token: &str,
) -> Result<UpstreamCredential, InjectionError> {
    let hosts = agy_google_hosts();
    if hosts.is_empty() {
        return Err(InjectionError::ProviderNotRouted {
            account: account.to_string(),
            provider: ProviderKind::Google.name(),
        });
    }
    Ok(UpstreamCredential {
        account_name: account.to_string(),
        agent: AgentSoftware::AntiGravity,
        provider: ProviderKind::Google,
        auth_mode: AuthMode::OAuthSubscription,
        headers: vec![(
            "authorization".to_string(),
            format!("Bearer {access_token}"),
        )],
        hosts,
        refreshed: None,
        placeholder: None,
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
        })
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
                    agent = AgentSoftware::AntiGravity.cli_arg(),
                    account = %binding.account,
                    "upstream answered 401 to a Google login; refreshing it before passing the \
                     401 on"
                );
                binding
                    .logins
                    .upstream_rejected(&binding.account, &binding.login, generation)
                    .await;
            }
            None => {}
        }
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
    pub fn apply(&self, headers: &[(String, String)]) -> Vec<(String, String)> {
        let anthropic_oauth = self.provider == ProviderKind::Anthropic
            && self.auth_mode == AuthMode::OAuthSubscription;
        let mut beta_features: Vec<String> = Vec::new();
        let mut forwarded: Vec<(String, String)> = Vec::with_capacity(headers.len() + 2);
        for (name, value) in headers {
            if is_agent_credential_header(name) {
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
        forwarded.extend(self.headers.iter().cloned());
        forwarded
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
    /// The stored payload has no credential the proxy can present.
    #[error("the proxy host's account {account:?} has no credential the proxy can present")]
    UnsupportedCredential {
        /// The account name.
        account: String,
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
    pub fn google(account: &str, failure: &GoogleFailure) -> Self {
        let message = failure.message(account);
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

    /// The HTTP status the refusal is answered with: `503` for a held or
    /// Google login that cannot be refreshed now (with
    /// [`InjectionError::retry_after_secs`]), `502` for everything else.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::HeldRefreshUnavailable { .. } | Self::GoogleRefreshUnavailable { .. } => 503,
            _ => 502,
        }
    }

    /// The `Retry-After` of the refusal, in seconds.
    pub fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::HeldRefreshUnavailable {
                retry_after_secs, ..
            }
            | Self::GoogleRefreshUnavailable {
                retry_after_secs, ..
            } => Some((*retry_after_secs).max(1)),
            _ => None,
        }
    }

    /// The JSON body `{"error": "<code>", "message": "..."}` of the refusal.
    pub fn json_body(&self) -> String {
        serde_json::json!({ "error": self.code(), "message": self.to_string() }).to_string()
    }

    /// The stable, machine-readable code of the refusal.
    pub fn code(&self) -> &'static str {
        match self {
            Self::HeldNeedsLogin { .. } => ah_credentials::held::NEEDS_LOGIN,
            Self::HeldReuseDetected { .. } => ah_credentials::held::REUSE_DETECTED,
            Self::HeldRefreshUnavailable { .. } => ah_credentials::held::REFRESH_UNAVAILABLE,
            Self::GoogleNeedsLogin { .. } => ah_credentials::google_login::NEEDS_LOGIN,
            Self::GoogleRefreshUnavailable { .. } => {
                ah_credentials::google_login::REFRESH_UNAVAILABLE
            }
            Self::NoAccount { .. } => "remote_proxy_no_account",
            Self::AccountNotFound { .. } => "remote_proxy_account_not_found",
            Self::AccountInactive { .. } => "remote_proxy_account_inactive",
            Self::AccountLocked { .. } => "remote_proxy_account_locked",
            Self::RotatingCredentialUnsupported { .. } => ROTATING_CREDENTIAL_UNSUPPORTED,
            Self::UnsupportedCredential { .. } => "remote_proxy_unsupported_credential",
            Self::ProviderNotRouted { .. } => "remote_proxy_provider_not_routed",
            Self::HostNotServed { .. } => "remote_proxy_host_not_served_by_account",
            Self::CredentialStoreUnavailable => "remote_proxy_credential_store_unavailable",
            Self::NoInjectionRule { .. } => "remote_proxy_no_injection_rule",
        }
    }
}

/// Resolves a device's account selection to an upstream credential.
///
/// Implementations must fail closed: an error is a refusal, never a reason
/// to forward the agent's own credential.
pub trait UpstreamCredentialSource: Send + Sync {
    /// Resolve `selection`.
    fn resolve<'a>(
        &'a self,
        selection: &'a AccountSelection,
    ) -> BoxFuture<'a, Result<UpstreamCredential, InjectionError>>;
}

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
    storage_dir: Option<PathBuf>,
    held: Option<Arc<HeldLogins>>,
    google: Option<Arc<GoogleLogins>>,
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
        let (held, google) = match RefreshEndpoints::new(None) {
            Ok(endpoints) => (
                Some(Arc::new(HeldLogins::new(endpoints.clone()))),
                Some(Arc::new(GoogleLogins::new(endpoints))),
            ),
            Err(error) => {
                tracing::warn!(%error, "cannot build the held-login refresh client");
                (None, None)
            }
        };
        Self {
            config_file,
            storage_dir,
            held,
            google,
        }
    }

    /// Refresh held logins through `endpoints` (for example with the token
    /// endpoint hosts redirected to simulated providers).
    /// The same endpoints refresh agy's Google logins (an override of
    /// `oauth2.googleapis.com` redirects those).
    pub fn with_refresh_endpoints(mut self, endpoints: RefreshEndpoints) -> Self {
        self.held = Some(Arc::new(HeldLogins::new(endpoints.clone())));
        self.google = Some(Arc::new(GoogleLogins::new(endpoints)));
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

    async fn resolve_selection(
        &self,
        selection: &AccountSelection,
    ) -> Result<UpstreamCredential, InjectionError> {
        let agent_name = selection.agent.cli_arg().to_string();
        let config = self.load_config().map_err(|error| {
            tracing::warn!(error = %format!("{error:#}"), "cannot load the credentials configuration");
            InjectionError::CredentialStoreUnavailable
        })?;
        let account_name = match &selection.account {
            Some(name) => name.clone(),
            None => config.default_account_for_agent(&agent_name).map(str::to_string).ok_or_else(
                || InjectionError::NoAccount {
                    agent: agent_name.clone(),
                },
            )?,
        };
        let registry = AccountRegistry::new(config.clone());
        registry.load().await.map_err(|_| InjectionError::CredentialStoreUnavailable)?;
        let account = registry
            .find_account_by_name_and_agent(&account_name, &selection.agent)
            .await
            .ok_or_else(|| InjectionError::AccountNotFound {
                agent: agent_name.clone(),
                account: account_name.clone(),
            })?;
        let this_device = ah_credentials::held::this_host_device_id(&config);
        let held_here = ah_credentials::held::is_held_by(&account, this_device.as_deref());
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
        // The storage error is dropped on purpose: it can quote the file.
        let payload = ah_credentials::storage::read_account_credentials(&config, &account, None)
            .await
            .map_err(|_| InjectionError::CredentialStoreUnavailable)?;
        // Decision Q32: a Google login's refresh token does not rotate, so
        // the rotation guard below does not apply to it, whatever kind an
        // earlier release recorded for the account.
        match GoogleLogin::of(account.agent, &payload) {
            Some(Ok(login)) => return self.resolve_google(account.name, login).await,
            Some(Err(unsupported)) => {
                tracing::info!(
                    account = %account.name,
                    auth_method = %unsupported.auth_method,
                    "an agy login of this auth_method is not served"
                );
                return Err(InjectionError::UnsupportedCredential {
                    account: account.name,
                });
            }
            None => {}
        }
        if CredentialKind::rotates_on_use(account.credential_kind, &payload) {
            let holdable = HeldLoginShape::of(account.agent, &payload).is_some();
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

/// The upstream credential a stored `account` payload presents.
fn credential_from_payload(
    account: &Account,
    payload: &serde_json::Value,
) -> Result<UpstreamCredential, InjectionError> {
    let (provider, credential) = credential_info_from_stored(account.agent, payload).ok_or(
        InjectionError::UnsupportedCredential {
            account: account.name.clone(),
        },
    )?;
    let audience = CredentialAudience::of_stored(account.agent, provider, payload);
    UpstreamCredential::for_audience(
        account.name.clone(),
        account.agent,
        provider,
        audience,
        &credential,
    )
}

impl UpstreamCredentialSource for RegistryCredentialSource {
    fn resolve<'a>(
        &'a self,
        selection: &'a AccountSelection,
    ) -> BoxFuture<'a, Result<UpstreamCredential, InjectionError>> {
        Box::pin(self.resolve_selection(selection))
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

/// The upstream rewriting of one authenticated connection: a resolved
/// credential and the capture session its requests are attributed to.
///
/// A held login's credential is looked up again for every request
/// ([`UpstreamCredential::for_request`]), so a token refreshed while the
/// tunnel is open is used by the next request in it.
pub(crate) struct ConnectionInjection {
    credential: UpstreamCredential,
    session: Arc<CaptureSession>,
}

impl ConnectionInjection {
    pub(crate) fn new(credential: UpstreamCredential, session: Arc<CaptureSession>) -> Self {
        Self {
            credential,
            session,
        }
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
}

impl UpstreamRequestHooks for ConnectionInjection {
    fn rewrite_upstream_url(&self, url: &mut reqwest::Url) {
        strip_query_credentials(url);
    }

    /// On an identity host only the identity lookup is forwarded
    /// ([`is_identity_request`]); everything else is refused here, before
    /// any credential is looked up.
    fn answer_locally<'a>(
        &'a self,
        origin_host: &'a str,
        method: &'a str,
        target: &'a str,
        _headers: &'a [(String, String)],
        _body: &'a [u8],
    ) -> BoxFuture<'a, Option<UpstreamRefusal>> {
        Box::pin(async move {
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
            // The listener checked the CONNECT / base-URL host already and
            // the tunnel is bound to it; this re-check keeps the rule local
            // to the credential.
            if !self.credential.serves_host(origin_host) {
                return Err(self.refusal(&InjectionError::HostNotServed {
                    account: self.credential.account_name().to_string(),
                    host: origin_host.to_string(),
                }));
            }
            let (credential, credential_generation) =
                self.credential.for_request().await.map_err(|error| self.refusal(&error))?;
            Ok(UpstreamHeaders {
                headers: credential.apply(headers),
                credential_generation,
            })
        })
    }

    fn observe_upstream_status<'a>(
        &'a self,
        _origin_host: &'a str,
        status: u16,
        credential_generation: Option<u64>,
    ) -> BoxFuture<'a, ()> {
        Box::pin(self.credential.observe_status(status, credential_generation))
    }

    fn record_exchange(&self, capture: &MitmCapture) {
        self.session.record_exchange(capture, self.credential.account_name());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_credentials::provider_headers::CredentialInfo;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect()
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
            vec!["api.openai.com"]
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
        assert!(injection_hosts(AgentSoftware::Copilot, ProviderKind::GitHub).is_empty());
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
                "oauth2.googleapis.com",
                // The registry stores no OpenCode accounts, so the proxy never
                // holds OpenCode's own key.
                OPENCODE_GATEWAY_HOST,
            ]
        );
        assert!(!AgentSoftware::Opencode.supports_credentials());
        assert!(has_injection_rule("API.Anthropic.com"));
        assert!(!has_injection_rule("example.com"));
        assert_eq!(
            agy_google_hosts(),
            vec![
                "cloudcode-pa.googleapis.com",
                "daily-cloudcode-pa.googleapis.com",
                "businessaicode.googleapis.com",
                "www.googleapis.com",
            ],
            "an agy Google access token goes to agy's Cloud Code hosts and its identity host"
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
}
