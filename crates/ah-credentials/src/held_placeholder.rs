// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The placeholder login a device's agent runs with while the remote LLM
//! proxy holds the real login (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the
//! device's agent sees, decisions Q20 and Q27).
//!
//! The proxy host is the only holder of a Codex ChatGPT or `grok login` OIDC
//! login ([`crate::held`]). A device whose agent uses such a login runs the
//! agent with a **placeholder** in the agent's own login format: it starts the
//! agent in the right mode (Codex in ChatGPT mode rather than API-key mode),
//! carries no secret, and refreshes only through the proxy:
//!
//! - its refresh token is [`PLACEHOLDER_REFRESH_TOKEN`], which the proxy
//!   answers itself on the intercepted token endpoint hosts and never
//!   forwards;
//! - its access (and id) tokens are unsigned JWT-shaped placeholders whose
//!   `exp` is [`PLACEHOLDER_LIFETIME`] ahead, so neither agent refreshes
//!   proactively during a session.
//!
//! The proxy describes the login's non-secret shape in the capture-session
//! answer ([`PlaceholderDescriptor`]); this module turns a descriptor into
//! the agent's native login file ([`PlaceholderDescriptor::native_login`])
//! and builds the answer the proxy gives a placeholder refresh
//! ([`refresh_answer`]), so the device and the proxy cannot disagree on the
//! format. Nothing here reads or produces a real token.
//!
//! agy's and Gemini CLI's Google logins are not held (they do not rotate;
//! [`crate::google_login`], decisions Q32 and Q48), but the device's agent
//! runs with a placeholder of the same kind for the same reason, so their
//! shapes ([`PlaceholderDescriptor::AgyGoogle`],
//! [`PlaceholderDescriptor::GeminiGoogle`]) live here too.

use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::held::{GROK_ISSUER, HeldLoginShape, jwt_exp};
use crate::types::AgentSoftware;

/// The refresh token of every placeholder login. The proxy answers a refresh
/// grant carrying it and never forwards it. The same literal as the
/// placeholder API key a remote-mode launch hands other agents
/// (`ah_agents::llm_credentials::PROXY_PLACEHOLDER_API_KEY`).
pub const PLACEHOLDER_REFRESH_TOKEN: &str = "ah-proxy-managed";

/// The Codex `tokens.account_id` of a placeholder login whose held login
/// records none. Codex's recovery after a `401` reloads `auth.json` only when
/// the stored account id matches the one it holds
/// (`reload_if_account_id_matches`), so the placeholder always carries one.
/// A held login that records its ChatGPT account id hands that id on instead
/// ([`PlaceholderDescriptor::CodexChatgpt::account_id`]).
pub const CODEX_PLACEHOLDER_ACCOUNT_ID: &str = "ah-proxy-managed";

/// The `user_id` of a grok placeholder entry. grok 1.0.52 refuses an
/// `auth.json` entry without one ("missing field `user_id`", after which it
/// reports "Not signed in"), but sends it nowhere, so the placeholder carries
/// a placeholder rather than the held login's principal (decision Q27,
/// settled by the real-binary check of `held_login_remote_launch_e2e`).
pub const GROK_PLACEHOLDER_USER_ID: &str = "ah-proxy-managed";

/// How far ahead the placeholder tokens expire: one year, so an agent never
/// refreshes proactively during a session (Codex refreshes five minutes
/// before the access token's `exp`, grok 300 seconds before `expires_at`).
pub const PLACEHOLDER_LIFETIME: Duration = Duration::from_secs(365 * 24 * 60 * 60);

/// The `iss` claim of the placeholder tokens: marks them as Agent Harbor's.
const PLACEHOLDER_ISSUER: &str = "agent-harbor-llm-proxy-placeholder";

/// The literal signature segment of the placeholder tokens. Codex requires
/// three non-empty segments and never checks the signature
/// (`codex-rs/login/src/token_data.rs`, `decode_jwt_payload`).
const PLACEHOLDER_SIGNATURE: &str = "ah-proxy-managed";

/// The non-secret shape of a held login, sent to the device in the
/// capture-session `201` answer (`"placeholder": {...}`), from which the
/// device writes the placeholder login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "shape", deny_unknown_fields)]
pub enum PlaceholderDescriptor {
    /// A Codex ChatGPT login
    /// (`{"shape": "codex-chatgpt", "plan_type": "plus", "account_id": "…"}`).
    #[serde(rename = "codex-chatgpt")]
    CodexChatgpt {
        /// The held login's ChatGPT account (workspace) id, `tokens.account_id`.
        /// Codex selects its workspace by this id: before a model request it
        /// looks the id up in the backend's account list
        /// (`GET /backend-api/wham/accounts/check`, workspace routing
        /// discovery) and fails with "selected workspace missing from routing
        /// discovery" when the list, which the backend answers for the held
        /// login, does not name it. It is a workspace identifier, not a
        /// credential, and the proxy sends it upstream as `ChatGPT-Account-ID`
        /// anyway.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        account_id: Option<String>,
        /// The `chatgpt_plan_type` of the held login's id token, when it has
        /// one: Codex selects plan-dependent behaviour (model defaults, the
        /// workspace features) from it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plan_type: Option<String>,
    },
    /// A `grok login` OIDC login
    /// (`{"shape": "grok-oidc", "issuer": "https://auth.x.ai", "client_id": "…"}`).
    #[serde(rename = "grok-oidc")]
    GrokOidc {
        /// The OIDC issuer (always `https://auth.x.ai` for a held login).
        issuer: String,
        /// The OAuth client id the login was issued to.
        client_id: String,
    },
    /// An agy Google-account login the proxy serves and refreshes
    /// (`{"shape": "agy-google", "auth_method": "consumer"}`; decision Q32).
    #[serde(rename = "agy-google")]
    AgyGoogle {
        /// The login's `auth_method` (always `consumer`, the one served).
        auth_method: String,
    },
    /// A Gemini CLI "Sign in with Google" login the proxy serves and
    /// refreshes (`{"shape": "gemini-google"}`; decision Q48). The device's
    /// Gemini CLI runs with a placeholder `oauth_creds.json` in a
    /// session-scoped home.
    #[serde(rename = "gemini-google")]
    GeminiGoogle {},
    /// An OpenCode login the proxy presents without custody: a Zen or Go key,
    /// the Copilot login, or a provider API key (`{"shape": "opencode-key",
    /// "provider": "opencode"}`; `specs/Remote-LLM-Proxy-Coverage.md` G5).
    /// The device's OpenCode runs with a placeholder entry for that provider
    /// alone, so it uses that provider's models, and the launch's model
    /// policy follows the provider (decision Q106).
    #[serde(rename = "opencode-key")]
    OpencodeKey {
        /// The provider id OpenCode files the login under: `opencode` (Zen),
        /// `opencode-go` (Go), `github-copilot`, or `openai`, `anthropic` or
        /// `google` for a provider API key
        /// ([`crate::opencode_login::PROVIDER_KEY_PROVIDERS`]).
        provider: String,
    },
    /// An Amp account (`{"shape": "amp", "oauth": true}`;
    /// `specs/Remote-LLM-Proxy-Coverage.md` G6): an API key, or an OAuth
    /// (WorkOS) login this host holds. The device's Amp runs with the
    /// remote-mode placeholder in `AMP_API_KEY`, which takes precedence over
    /// its saved accounts, so it never refreshes and nothing is written for
    /// it; the descriptor tells the device's relay to forward Amp's
    /// session-scoped hosts.
    #[serde(rename = "amp")]
    Amp {
        /// Whether the account is an OAuth login (held, refreshed by the
        /// proxy on `authapi.ampcode.com`) rather than an API key.
        #[serde(default)]
        oauth: bool,
    },
    /// Claude Code's claude.ai subscription login held by this host
    /// (`{"shape": "claude-ai-oauth", "scopes": [...], "subscription_type":
    /// "max"}`; `specs/Remote-LLM-Proxy-Coverage.md` G2, decision Q40). The
    /// device's Claude Code runs with a placeholder `claudeAiOauth` in
    /// `.credentials.json` of a session-scoped `CLAUDE_SECURESTORAGE_CONFIG_DIR`,
    /// so it runs in subscription mode and its refresh (at `expiresAt` minus
    /// five minutes, or after a `401`) goes to `platform.claude.com`, which
    /// the proxy answers.
    #[serde(rename = "claude-ai-oauth")]
    ClaudeAiOauth {
        /// The held login's scopes (Claude Code gates its subscription
        /// features, inference among them, on `user:inference` being one).
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scopes: Vec<String>,
        /// The held login's `subscriptionType` (`pro`, `max`, `team`,
        /// `enterprise`), which selects Claude Code's plan-dependent defaults.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subscription_type: Option<String>,
        /// The held login's `rateLimitTier`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rate_limit_tier: Option<String>,
    },
    /// A static Claude subscription token the proxy presents without custody
    /// (`{"shape": "claude-oauth-token"}`): a minted setup token, or a stored
    /// key with the OAuth token prefix. The device's Claude Code runs with
    /// [`PLACEHOLDER_REFRESH_TOKEN`] in `CLAUDE_CODE_OAUTH_TOKEN`, which puts
    /// it in subscription mode exactly as the token itself would (Claude Code
    /// 2.1.300: a claude.ai bearer with no refresh token, so it never
    /// refreshes and contacts no token host), instead of the remote-mode
    /// placeholder in `ANTHROPIC_AUTH_TOKEN`, which Claude Code treats as a
    /// third-party API credential: it labels the session "API Usage Billing"
    /// and disables the claude.ai connectors of any login it also finds
    /// (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the device's
    /// agent sees). No file is written and nothing names the account.
    #[serde(rename = "claude-oauth-token")]
    ClaudeOauthToken {},
    /// A Goose API-key account (`{"shape": "goose-key", "provider":
    /// "anthropic", "model": "…"}`; `specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`
    /// § Goose, decision Q53). The device's Goose runs that provider, with
    /// the remote-mode placeholder as its key and the provider's default
    /// host; no login file is written.
    #[serde(rename = "goose-key")]
    GooseKey {
        /// Goose's provider id ([`crate::endpoint_keys::GooseProvider::id`]).
        provider: String,
        /// The model recorded with the account, used when the launch names
        /// none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// A Qwen Code API-key account (`{"shape": "qwen-key", "base_url":
    /// "https://dashscope.aliyuncs.com/compatible-mode/v1", "model": "…"}`;
    /// § Qwen Code, decision Q54). The device's Qwen Code runs in its
    /// `openai` auth type against that base URL with the placeholder key.
    #[serde(rename = "qwen-key")]
    QwenKey {
        /// The endpoint ([`crate::endpoint_keys::QWEN_ENDPOINTS`]).
        base_url: String,
        /// The model recorded with the account, used when the launch names
        /// none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// A GitHub Copilot CLI account (`{"shape": "copilot"}`; § GitHub
    /// Copilot CLI, decision Q55): the device's Copilot runs with
    /// [`crate::copilot_login::PLACEHOLDER_TOKEN`], and its relay forwards
    /// Copilot's session-scoped API host.
    #[serde(rename = "copilot")]
    Copilot {},
}

/// The most scopes a Claude placeholder carries, and the longest scope.
const MAX_CLAUDE_SCOPES: usize = 32;
const MAX_CLAUDE_SCOPE_BYTES: usize = 64;

/// Whether `scope` is a plain OAuth scope name (`user:inference`): short,
/// `[A-Za-z0-9:._-]`.
fn is_scope_name(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= MAX_CLAUDE_SCOPE_BYTES
        && scope
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'.' | b'_' | b'-'))
}

/// The OpenCode provider ids an [`PlaceholderDescriptor::OpencodeKey`] may
/// name: the gateways, Copilot, and the providers whose API keys an OpenCode
/// account stores ([`crate::opencode_login::PROVIDER_KEY_PROVIDERS`]).
const OPENCODE_KEY_PROVIDERS: [&str; 6] = [
    crate::opencode_login::ZEN_PROVIDER,
    crate::opencode_login::GO_PROVIDER,
    crate::opencode_login::COPILOT_PROVIDER,
    crate::opencode_login::PROVIDER_KEY_PROVIDERS[0],
    crate::opencode_login::PROVIDER_KEY_PROVIDERS[1],
    crate::opencode_login::PROVIDER_KEY_PROVIDERS[2],
];

/// Why a [`PlaceholderDescriptor`] is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlaceholderError {
    /// The descriptor is for another agent than the one launched.
    #[error("the proxy described a {shape} login, which `{agent}` cannot use")]
    WrongAgent {
        /// The descriptor's shape.
        shape: &'static str,
        /// The agent being launched.
        agent: String,
    },
    /// A field holds a value a placeholder login cannot carry.
    #[error("the placeholder descriptor's {field} is not valid")]
    InvalidField {
        /// The field.
        field: &'static str,
    },
}

/// Whether `value` is a short identifier (`[A-Za-z0-9._-]`, 1-128 bytes).
/// The descriptor's strings end up in a JSON key and in JWT claims of a file
/// the device writes, so nothing else is accepted from the proxy.
fn is_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

impl PlaceholderDescriptor {
    /// The descriptor of a held login: its shape and the non-secret fields
    /// the placeholder needs (never a token, an e-mail or a user id).
    pub fn of_held(shape: &HeldLoginShape, payload: &Value) -> Self {
        match shape {
            HeldLoginShape::CodexChatgpt => Self::CodexChatgpt {
                account_id: codex_account_id(payload).filter(|id| is_identifier(id)),
                plan_type: codex_plan_type(payload).filter(|plan| is_identifier(plan)),
            },
            HeldLoginShape::GrokOidc { client_id, .. } => Self::GrokOidc {
                issuer: GROK_ISSUER.to_string(),
                client_id: client_id.clone(),
            },
            HeldLoginShape::AmpWorkos { .. } => Self::Amp { oauth: true },
            HeldLoginShape::ClaudeAiOauth { scope } => {
                let oauth = payload.get("claudeAiOauth");
                let text = |field: &str| {
                    oauth
                        .and_then(|oauth| oauth.get(field))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|value| is_identifier(value))
                        .map(str::to_string)
                };
                Self::ClaudeAiOauth {
                    scopes: scope
                        .split_ascii_whitespace()
                        .filter(|scope| is_scope_name(scope))
                        .take(MAX_CLAUDE_SCOPES)
                        .map(str::to_string)
                        .collect(),
                    subscription_type: text("subscriptionType"),
                    rate_limit_tier: text("rateLimitTier"),
                }
            }
        }
    }

    /// The descriptor of an agy Google login the proxy serves
    /// ([`crate::google_login::GoogleLogin`]).
    pub fn agy_google() -> Self {
        Self::AgyGoogle {
            auth_method: crate::google_login::AGY_CONSUMER_AUTH_METHOD.to_string(),
        }
    }

    /// The descriptor of a Gemini CLI Google login the proxy serves
    /// ([`crate::google_login::GoogleLogin`], decision Q48).
    pub fn gemini_google() -> Self {
        Self::GeminiGoogle {}
    }

    /// The descriptor of a Google login of `agent` the proxy serves: agy's
    /// or Gemini CLI's; `None` for another agent.
    pub fn google_login(agent: AgentSoftware) -> Option<Self> {
        match agent {
            AgentSoftware::AntiGravity => Some(Self::agy_google()),
            AgentSoftware::Gemini => Some(Self::gemini_google()),
            _ => None,
        }
    }

    /// Whether this is the placeholder of a Google login (agy's or Gemini
    /// CLI's), whose token endpoint is `oauth2.googleapis.com`.
    pub fn is_google_login(&self) -> bool {
        matches!(self, Self::AgyGoogle { .. } | Self::GeminiGoogle {})
    }

    /// The token endpoint host the agent's own refresh of this placeholder
    /// goes to. The proxy intercepts it and answers the refresh itself, so
    /// it must be among the hosts the proxy's CA permits (decision Q26 as
    /// amended by Q32).
    ///
    /// `None` for an OpenCode key or Copilot login and an Amp API key: they
    /// never refresh. Amp's OAuth login refreshes on WorkOS's host, although
    /// the device's Amp runs with an API-key placeholder and is not expected
    /// to.
    pub fn auth_host(&self) -> Option<&'static str> {
        match self {
            Self::CodexChatgpt { .. } => Some("auth.openai.com"),
            Self::GrokOidc { .. } => Some("auth.x.ai"),
            Self::AgyGoogle { .. } | Self::GeminiGoogle {} => {
                Some(crate::google_login::GOOGLE_TOKEN_HOST)
            }
            Self::Amp { oauth: true } => Some(ah_domain_types::REMOTE_PROXY_AMP_AUTH_HOST),
            Self::ClaudeAiOauth { .. } => Some(ah_domain_types::REMOTE_PROXY_CLAUDE_AUTH_HOST),
            Self::OpencodeKey { .. }
            | Self::Amp { oauth: false }
            | Self::ClaudeOauthToken {}
            | Self::GooseKey { .. }
            | Self::QwenKey { .. }
            | Self::Copilot {} => None,
        }
    }

    /// Every host beyond the provider hosts the proxy must intercept for an
    /// agent running with this placeholder: [`Self::auth_host`], for agy and
    /// Gemini CLI their identity host (`www.googleapis.com`, whose user info
    /// agy needs before it starts and Gemini CLI looks up after sign-in;
    /// [`ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS`]), and for
    /// OpenCode's Copilot login Copilot's API, which is session-scoped
    /// ([`ah_domain_types::REMOTE_PROXY_GITHUB_COPILOT_HOST`]), and for Amp
    /// its API host ([`ah_domain_types::REMOTE_PROXY_AMP_HOST`], also
    /// session-scoped), and for a Goose, Qwen Code or Copilot account the
    /// host its key is presented on (G9; OpenRouter's, DashScope's and
    /// Copilot's are session-scoped). The proxy
    /// refuses the capture session when its CA does not permit one of them
    /// (decision Q26, per host).
    pub fn proxy_hosts(&self) -> Vec<&'static str> {
        let mut hosts: Vec<&'static str> = self.auth_host().into_iter().collect();
        match self {
            Self::AgyGoogle { .. } | Self::GeminiGoogle {} => {
                hosts.extend(ah_domain_types::REMOTE_PROXY_IDENTITY_HOSTS);
            }
            Self::OpencodeKey { provider }
                if provider == crate::opencode_login::COPILOT_PROVIDER =>
            {
                hosts.push(ah_domain_types::REMOTE_PROXY_GITHUB_COPILOT_HOST);
            }
            Self::Amp { .. } => hosts.insert(0, ah_domain_types::REMOTE_PROXY_AMP_HOST),
            Self::GooseKey { provider, .. } => {
                if let Some(provider) = crate::endpoint_keys::GooseProvider::from_id(provider) {
                    hosts.push(provider.host());
                }
            }
            Self::QwenKey { base_url, .. } => {
                if let Some(endpoint) = crate::endpoint_keys::qwen_endpoint(base_url) {
                    hosts.push(crate::endpoint_keys::qwen_endpoint_host(endpoint));
                }
            }
            Self::Copilot {} => hosts.push(ah_domain_types::REMOTE_PROXY_GITHUB_COPILOT_HOST),
            _ => {}
        }
        hosts
    }

    /// The shape's name (`codex-chatgpt`, `grok-oidc`, `agy-google`,
    /// `gemini-google`, `opencode-key`, `amp`, `claude-ai-oauth`,
    /// `claude-oauth-token`, `goose-key`, `qwen-key`, `copilot`).
    pub fn shape(&self) -> &'static str {
        match self {
            Self::CodexChatgpt { .. } => "codex-chatgpt",
            Self::GrokOidc { .. } => "grok-oidc",
            Self::AgyGoogle { .. } => "agy-google",
            Self::GeminiGoogle {} => "gemini-google",
            Self::OpencodeKey { .. } => "opencode-key",
            Self::Amp { .. } => "amp",
            Self::ClaudeAiOauth { .. } => "claude-ai-oauth",
            Self::ClaudeOauthToken {} => "claude-oauth-token",
            Self::GooseKey { .. } => "goose-key",
            Self::QwenKey { .. } => "qwen-key",
            Self::Copilot {} => "copilot",
        }
    }

    /// The OpenCode provider id a device's OpenCode reaches this login
    /// through: `openai` for a held ChatGPT login and `xai` for a held
    /// SuperGrok login (the families of decision Q39), the gateway or Copilot
    /// provider of an OpenCode key; the provider whose models the session
    /// must run (decision Q106). `None` for a login OpenCode cannot use.
    pub fn opencode_provider(&self) -> Option<&str> {
        use crate::opencode_login::{OPENAI_PROVIDER, XAI_PROVIDER};
        match self {
            Self::CodexChatgpt { .. } => Some(OPENAI_PROVIDER),
            Self::GrokOidc { .. } => Some(XAI_PROVIDER),
            Self::OpencodeKey { provider } => Some(provider.as_str()),
            Self::AgyGoogle { .. }
            | Self::GeminiGoogle {}
            | Self::Amp { .. }
            | Self::ClaudeAiOauth { .. }
            | Self::ClaudeOauthToken {}
            | Self::GooseKey { .. }
            | Self::QwenKey { .. }
            | Self::Copilot {} => None,
        }
    }

    /// The agent whose login this is.
    pub fn agent(&self) -> AgentSoftware {
        match self {
            Self::CodexChatgpt { .. } => AgentSoftware::Codex,
            Self::GrokOidc { .. } => AgentSoftware::Grok,
            Self::AgyGoogle { .. } => AgentSoftware::AntiGravity,
            Self::GeminiGoogle {} => AgentSoftware::Gemini,
            Self::OpencodeKey { .. } => AgentSoftware::Opencode,
            Self::Amp { .. } => AgentSoftware::Amp,
            Self::ClaudeAiOauth { .. } | Self::ClaudeOauthToken {} => AgentSoftware::Claude,
            Self::GooseKey { .. } => AgentSoftware::Goose,
            Self::QwenKey { .. } => AgentSoftware::Qwen,
            Self::Copilot {} => AgentSoftware::Copilot,
        }
    }

    /// Whether a device's `agent` can run with this placeholder: the
    /// login's own agent, and OpenCode for a held ChatGPT or grok login,
    /// which serve OpenCode sessions too (decision Q39).
    pub fn serves(&self, agent: AgentSoftware) -> bool {
        self.agent() == agent
            || (crate::held::serves_held_families(agent)
                && matches!(self, Self::CodexChatgpt { .. } | Self::GrokOidc { .. }))
    }

    /// Goose's placeholder login for this held login, at `now`, expiring
    /// `lifetime` later (decision Q57): Goose's provider (`chatgpt_codex`
    /// or `xai_oauth`) and its `tokens.json`, with JWT-shaped placeholder
    /// tokens, [`PLACEHOLDER_REFRESH_TOKEN`] as the refresh token and, for
    /// the ChatGPT login, the held login's account id (else
    /// [`CODEX_PLACEHOLDER_ACCOUNT_ID`]), which Goose sends as
    /// `chatgpt-account-id`. Goose refreshes 60 (ChatGPT) or 120 (xAI)
    /// seconds before `expires_at`, through the proxy. `None` for a login
    /// Goose does not use.
    pub fn goose_tokens_expiring(
        &self,
        now: DateTime<Utc>,
        lifetime: Duration,
    ) -> Option<(&'static str, Value)> {
        let expires = now + chrono_lifetime(lifetime);
        match self {
            Self::CodexChatgpt {
                account_id,
                plan_type,
            } => {
                let account_id = account_id.as_deref().unwrap_or(CODEX_PLACEHOLDER_ACCOUNT_ID);
                let mut auth = json!({ "chatgpt_account_id": account_id });
                if let Some(plan) = plan_type {
                    auth["chatgpt_plan_type"] = Value::String(plan.clone());
                }
                Some((
                    crate::goose_login::CHATGPT_PROVIDER,
                    crate::goose_login::placeholder_tokens(
                        jwt_until(now, expires, json!({})),
                        Some(jwt_until(
                            now,
                            expires,
                            json!({ "https://api.openai.com/auth": auth }),
                        )),
                        Some(account_id),
                        expires,
                    ),
                ))
            }
            Self::GrokOidc { .. } => Some((
                crate::goose_login::XAI_PROVIDER,
                crate::goose_login::placeholder_tokens(
                    jwt_until(now, expires, json!({})),
                    None,
                    None,
                    expires,
                ),
            )),
            _ => None,
        }
    }

    /// Check a descriptor received from the proxy before anything is written
    /// from it: it must serve `agent` ([`Self::serves`]), and its fields must
    /// be what a served login can have (the issuer is `https://auth.x.ai`,
    /// the identifiers short and plain, an OpenCode provider one of those
    /// served).
    pub fn validate_for(&self, agent: AgentSoftware) -> Result<(), PlaceholderError> {
        if !self.serves(agent) {
            return Err(PlaceholderError::WrongAgent {
                shape: self.shape(),
                agent: agent.cli_arg().to_string(),
            });
        }
        match self {
            Self::CodexChatgpt {
                account_id,
                plan_type,
            } => {
                if plan_type.as_deref().is_some_and(|plan| !is_identifier(plan)) {
                    return Err(PlaceholderError::InvalidField { field: "plan_type" });
                }
                if account_id.as_deref().is_some_and(|id| !is_identifier(id)) {
                    return Err(PlaceholderError::InvalidField {
                        field: "account_id",
                    });
                }
            }
            Self::GrokOidc { issuer, client_id } => {
                if issuer.trim_end_matches('/') != GROK_ISSUER {
                    return Err(PlaceholderError::InvalidField { field: "issuer" });
                }
                if !is_identifier(client_id) {
                    return Err(PlaceholderError::InvalidField { field: "client_id" });
                }
            }
            Self::AgyGoogle { auth_method } => {
                if auth_method != crate::google_login::AGY_CONSUMER_AUTH_METHOD {
                    return Err(PlaceholderError::InvalidField {
                        field: "auth_method",
                    });
                }
            }
            Self::OpencodeKey { provider } => {
                if !OPENCODE_KEY_PROVIDERS.contains(&provider.as_str()) {
                    return Err(PlaceholderError::InvalidField { field: "provider" });
                }
            }
            Self::Amp { .. }
            | Self::GeminiGoogle {}
            | Self::Copilot {}
            | Self::ClaudeOauthToken {} => {}
            Self::GooseKey { provider, model } => {
                if crate::endpoint_keys::GooseProvider::from_id(provider).is_none() {
                    return Err(PlaceholderError::InvalidField { field: "provider" });
                }
                if model.as_deref().is_some_and(|model| !crate::endpoint_keys::is_model_id(model)) {
                    return Err(PlaceholderError::InvalidField { field: "model" });
                }
            }
            Self::QwenKey { base_url, model } => {
                if crate::endpoint_keys::qwen_endpoint(base_url) != Some(base_url.as_str()) {
                    return Err(PlaceholderError::InvalidField { field: "base_url" });
                }
                if model.as_deref().is_some_and(|model| !crate::endpoint_keys::is_model_id(model)) {
                    return Err(PlaceholderError::InvalidField { field: "model" });
                }
            }
            Self::ClaudeAiOauth {
                scopes,
                subscription_type,
                rate_limit_tier,
            } => {
                if scopes.len() > MAX_CLAUDE_SCOPES || !scopes.iter().all(|s| is_scope_name(s)) {
                    return Err(PlaceholderError::InvalidField { field: "scopes" });
                }
                if subscription_type.as_deref().is_some_and(|value| !is_identifier(value)) {
                    return Err(PlaceholderError::InvalidField {
                        field: "subscription_type",
                    });
                }
                if rate_limit_tier.as_deref().is_some_and(|value| !is_identifier(value)) {
                    return Err(PlaceholderError::InvalidField {
                        field: "rate_limit_tier",
                    });
                }
            }
        }
        Ok(())
    }

    /// The file name of the agent's login in its configuration directory
    /// (`CODEX_HOME`, `GROK_HOME`; agy's `~/.gemini/antigravity-cli`; Gemini
    /// CLI's `~/.gemini`;
    /// OpenCode's data directory, although OpenCode receives it in
    /// `OPENCODE_AUTH_CONTENT` instead).
    pub fn native_login_file(&self) -> &'static str {
        match self {
            Self::CodexChatgpt { .. } | Self::GrokOidc { .. } | Self::OpencodeKey { .. } => {
                "auth.json"
            }
            Self::AgyGoogle { .. } => "antigravity-oauth-token",
            Self::GeminiGoogle {} => crate::google_login::GEMINI_OAUTH_CREDS_KEY,
            Self::Amp { .. } => "secrets.json",
            // No login file: these run with a placeholder key in the
            // environment.
            Self::GooseKey { .. }
            | Self::QwenKey { .. }
            | Self::Copilot {}
            | Self::ClaudeOauthToken {} => "",
            Self::ClaudeAiOauth { .. } => ".credentials.json",
        }
    }

    /// The placeholder in OpenCode's `auth.json` layout, at `now`, for a
    /// device whose OpenCode runs with this login
    /// ([`crate::opencode_login::AUTH_CONTENT_ENV`] carries it, so nothing is
    /// written to the agent's home; `specs/Remote-LLM-Proxy-Coverage.md` G5):
    ///
    /// - a held **ChatGPT** login: `openai` `{type: "oauth", refresh:
    ///   `[`PLACEHOLDER_REFRESH_TOKEN`]`, access, expires, accountId}`,
    ///   `expires` in milliseconds `lifetime` ahead (OpenCode refreshes on
    ///   the stored `expires`, not on the JWT `exp`), the account id the held
    ///   login's (else [`CODEX_PLACEHOLDER_ACCOUNT_ID`]; OpenCode sends it as
    ///   `ChatGPT-Account-Id`);
    /// - a held **SuperGrok** (grok) login: `xai` `{type: "oauth", refresh,
    ///   access, expires}` alike;
    /// - a **Zen** or **Go** key: `{type: "api", key}` with the placeholder
    ///   key under its provider id;
    /// - the **Copilot** login: `github-copilot` `{type: "oauth", refresh,
    ///   access, expires: 0}` with the placeholder as the token.
    ///
    /// `None` for an agy login, which OpenCode cannot use.
    pub fn opencode_auth_content_expiring(
        &self,
        now: DateTime<Utc>,
        lifetime: Duration,
    ) -> Option<Value> {
        use crate::opencode_login::{COPILOT_PROVIDER, OPENAI_PROVIDER, XAI_PROVIDER};
        let expires = now + chrono_lifetime(lifetime);
        let expires_ms = expires.timestamp_millis();
        Some(match self {
            Self::CodexChatgpt {
                account_id,
                plan_type,
            } => {
                let account_id = account_id.as_deref().unwrap_or(CODEX_PLACEHOLDER_ACCOUNT_ID);
                let mut auth = json!({ "chatgpt_account_id": account_id });
                if let Some(plan) = plan_type {
                    auth["chatgpt_plan_type"] = Value::String(plan.clone());
                }
                json!({
                    OPENAI_PROVIDER: {
                        "type": "oauth",
                        "refresh": PLACEHOLDER_REFRESH_TOKEN,
                        "access": jwt_until(now, expires, json!({ "https://api.openai.com/auth": auth })),
                        "expires": expires_ms,
                        "accountId": account_id,
                    }
                })
            }
            Self::GrokOidc { .. } => json!({
                XAI_PROVIDER: {
                    "type": "oauth",
                    "refresh": PLACEHOLDER_REFRESH_TOKEN,
                    "access": jwt_until(now, expires, json!({})),
                    "expires": expires_ms,
                }
            }),
            Self::OpencodeKey { provider } if provider == COPILOT_PROVIDER => json!({
                COPILOT_PROVIDER: {
                    "type": "oauth",
                    "refresh": PLACEHOLDER_REFRESH_TOKEN,
                    "access": PLACEHOLDER_REFRESH_TOKEN,
                    "expires": 0,
                }
            }),
            Self::OpencodeKey { provider } => json!({
                provider.as_str(): { "type": "api", "key": PLACEHOLDER_REFRESH_TOKEN }
            }),
            Self::AgyGoogle { .. }
            | Self::GeminiGoogle {}
            | Self::Amp { .. }
            | Self::ClaudeAiOauth { .. }
            | Self::ClaudeOauthToken {}
            | Self::GooseKey { .. }
            | Self::QwenKey { .. }
            | Self::Copilot {} => return None,
        })
    }

    /// The placeholder login in the agent's own format, written at `now`:
    ///
    /// - **Codex** `auth.json`: `auth_mode` `chatgpt`, `OPENAI_API_KEY`
    ///   `null`, `tokens.refresh_token` [`PLACEHOLDER_REFRESH_TOKEN`],
    ///   `tokens.account_id` the held login's account id (else
    ///   [`CODEX_PLACEHOLDER_ACCOUNT_ID`]), `last_refresh` `now`, and
    ///   JWT-shaped `id_token` / `access_token` whose `exp` is a year ahead
    ///   (the id token carries the plan type and the account id, and no
    ///   e-mail or user id).
    /// - **Grok** `auth.json`: one `https://auth.x.ai::<client-id>` entry
    ///   with `auth_mode` `oidc`, a JWT-shaped `key`, `refresh_token`
    ///   [`PLACEHOLDER_REFRESH_TOKEN`], `expires_at` a year ahead,
    ///   `create_time` `now`, the issuer and client id, and `user_id`
    ///   [`GROK_PLACEHOLDER_USER_ID`] (grok requires the field; Q27). No
    ///   e-mail, name or principal fields.
    /// - **agy** `StoredToken`: `auth_method` `consumer`, and a `token` with
    ///   a JWT-shaped `access_token`, `token_type` `Bearer`, `refresh_token`
    ///   [`PLACEHOLDER_REFRESH_TOKEN`] and an RFC 3339 `expiry` a year ahead
    ///   (agy refreshes only once `expiry` has passed; Q32).
    /// - **Gemini CLI** `oauth_creds.json`: a JWT-shaped `access_token`,
    ///   `refresh_token` [`PLACEHOLDER_REFRESH_TOKEN`], `token_type`
    ///   `Bearer`, Gemini CLI's `scope` and an `expiry_date` (milliseconds) a
    ///   year ahead (Gemini CLI refreshes five minutes before it; Q48). No
    ///   `id_token`: it would carry the account's identity.
    pub fn native_login(&self, now: DateTime<Utc>) -> Value {
        self.native_login_expiring(now, PLACEHOLDER_LIFETIME)
    }

    /// [`PlaceholderDescriptor::native_login`] whose tokens expire `lifetime`
    /// after `now` instead of a year later. A short lifetime makes the agent
    /// refresh its placeholder at once, which the proxy answers: the
    /// real-binary checks use it to drive the agents' own refresh path.
    pub fn native_login_expiring(&self, now: DateTime<Utc>, lifetime: Duration) -> Value {
        let expires = now + chrono_lifetime(lifetime);
        match self {
            Self::CodexChatgpt {
                account_id,
                plan_type,
            } => {
                let account_id = account_id.as_deref().unwrap_or(CODEX_PLACEHOLDER_ACCOUNT_ID);
                let mut auth = json!({ "chatgpt_account_id": account_id });
                if let Some(plan) = plan_type {
                    auth["chatgpt_plan_type"] = Value::String(plan.clone());
                }
                let id_token =
                    jwt_until(now, expires, json!({ "https://api.openai.com/auth": auth }));
                json!({
                    "auth_mode": "chatgpt",
                    "OPENAI_API_KEY": null,
                    "tokens": {
                        "id_token": id_token,
                        "access_token": jwt_until(now, expires, json!({})),
                        "refresh_token": PLACEHOLDER_REFRESH_TOKEN,
                        "account_id": account_id,
                    },
                    "last_refresh": now.to_rfc3339_opts(SecondsFormat::Micros, true),
                })
            }
            Self::GrokOidc { issuer, client_id } => {
                let issuer = issuer.trim_end_matches('/');
                json!({
                    format!("{issuer}::{client_id}"): {
                        "auth_mode": "oidc",
                        "user_id": GROK_PLACEHOLDER_USER_ID,
                        "key": jwt_until(now, expires, json!({})),
                        "refresh_token": PLACEHOLDER_REFRESH_TOKEN,
                        "expires_at": expires.to_rfc3339_opts(SecondsFormat::Millis, true),
                        "create_time": now.to_rfc3339_opts(SecondsFormat::Millis, true),
                        "oidc_issuer": issuer,
                        "oidc_client_id": client_id,
                    }
                })
            }
            Self::AgyGoogle { auth_method } => json!({
                "auth_method": auth_method,
                "token": {
                    "access_token": jwt_until(now, expires, json!({})),
                    "token_type": "Bearer",
                    "refresh_token": PLACEHOLDER_REFRESH_TOKEN,
                    "expiry": expires.to_rfc3339_opts(SecondsFormat::Secs, true),
                }
            }),
            Self::GeminiGoogle {} => json!({
                "access_token": jwt_until(now, expires, json!({})),
                "refresh_token": PLACEHOLDER_REFRESH_TOKEN,
                "scope": crate::google_login::GEMINI_OAUTH_SCOPES,
                "token_type": "Bearer",
                "expiry_date": expires.timestamp_millis(),
            }),
            Self::OpencodeKey { .. } => {
                self.opencode_auth_content_expiring(now, lifetime).unwrap_or(Value::Null)
            }
            // Amp runs with the placeholder in `AMP_API_KEY`; no login file
            // is written for it.
            Self::Amp { .. } => json!({}),
            // Goose, Qwen Code and Copilot run with a placeholder key in the
            // environment, and Claude Code on a static subscription token
            // with the placeholder in `CLAUDE_CODE_OAUTH_TOKEN`; no login
            // file is written.
            Self::GooseKey { .. }
            | Self::QwenKey { .. }
            | Self::Copilot {}
            | Self::ClaudeOauthToken {} => json!({}),
            Self::ClaudeAiOauth {
                scopes,
                subscription_type,
                rate_limit_tier,
            } => {
                let mut oauth = json!({
                    "accessToken": jwt_until(now, expires, json!({})),
                    "refreshToken": PLACEHOLDER_REFRESH_TOKEN,
                    "expiresAt": expires.timestamp_millis(),
                    "scopes": claude_scopes(scopes),
                });
                if let Some(value) = subscription_type {
                    oauth["subscriptionType"] = Value::String(value.clone());
                }
                if let Some(value) = rate_limit_tier {
                    oauth["rateLimitTier"] = Value::String(value.clone());
                }
                json!({ "claudeAiOauth": oauth })
            }
        }
    }

    /// The proxy's answer, at `now`, to a Google login's token-info lookup
    /// of `access_token`, a placeholder access token of this placeholder
    /// (`POST https://oauth2.googleapis.com/tokeninfo`, which Gemini CLI's
    /// client library sends once at start to check its stored login;
    /// decision Q48): the agent's client id as `azp` and `aud`, its scopes,
    /// and `expires_in`, the seconds left before the placeholder's `exp`.
    /// It names no user. `None` when this is not a Google login's
    /// placeholder, or `access_token` is not a placeholder token.
    pub fn token_info(&self, access_token: &str, now: DateTime<Utc>) -> Option<Value> {
        if !self.is_google_login() || !is_placeholder_token(access_token) {
            return None;
        }
        let agent = self.agent();
        let expires_in = jwt_exp(access_token).map_or(0, |exp| (exp - now).num_seconds().max(0));
        let scope = match self {
            Self::GeminiGoogle {} => crate::google_login::GEMINI_OAUTH_SCOPES,
            _ => "https://www.googleapis.com/auth/cloud-platform",
        };
        let client_id = crate::google_login::default_client_id(agent);
        Some(json!({
            "azp": client_id,
            "aud": client_id,
            "scope": scope,
            "expires_in": expires_in,
            "access_type": "offline",
        }))
    }

    /// The proxy's answer, at `now`, to the agent's refresh grant carrying
    /// this placeholder ([`refresh_answer`]); for a Claude login it also
    /// carries the held login's `scope`, which Claude Code stores as the
    /// login's scopes (an answer without it would leave Claude Code without
    /// `user:inference` and out of subscription mode).
    pub fn refresh_answer(&self, now: DateTime<Utc>) -> Value {
        let mut answer = refresh_answer(now);
        if let Self::ClaudeAiOauth { scopes, .. } = self {
            answer["scope"] = Value::String(
                claude_scopes(scopes)
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        answer
    }
}

/// The scopes of a Claude placeholder: the held login's, else Claude
/// Code's default set ([`crate::claude::CLAUDE_OAUTH_SCOPES`]).
fn claude_scopes(scopes: &[String]) -> Vec<Value> {
    if scopes.is_empty() {
        crate::claude::CLAUDE_OAUTH_SCOPES
            .split_ascii_whitespace()
            .map(|scope| Value::String(scope.to_string()))
            .collect()
    } else {
        scopes.iter().map(|scope| Value::String(scope.clone())).collect()
    }
}

/// [`PLACEHOLDER_LIFETIME`] as a chrono duration.
fn placeholder_lifetime() -> chrono::Duration {
    chrono_lifetime(PLACEHOLDER_LIFETIME)
}

/// `lifetime` as a chrono duration (a year when it does not fit).
fn chrono_lifetime(lifetime: Duration) -> chrono::Duration {
    chrono::Duration::from_std(lifetime).unwrap_or(chrono::Duration::days(365))
}

/// The ChatGPT account id of a Codex login: `tokens.account_id`, else the
/// id token's `chatgpt_account_id` claim.
fn codex_account_id(payload: &Value) -> Option<String> {
    let tokens = payload.get("tokens")?;
    if let Some(id) = tokens.get("account_id").and_then(Value::as_str).map(str::trim) {
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    let claims = jwt_claims(tokens.get("id_token")?.as_str()?)?;
    claims
        .get("https://api.openai.com/auth")?
        .get("chatgpt_account_id")?
        .as_str()
        .map(str::to_string)
}

/// The `chatgpt_plan_type` claim of a Codex login's id token.
fn codex_plan_type(payload: &Value) -> Option<String> {
    let id_token = payload.get("tokens")?.get("id_token")?.as_str()?;
    let claims = jwt_claims(id_token)?;
    claims
        .get("https://api.openai.com/auth")?
        .get("chatgpt_plan_type")?
        .as_str()
        .map(str::to_string)
}

/// The claims of a JWT-shaped token, read without verifying a signature.
fn jwt_claims(token: &str) -> Option<Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// An unsigned JWT-shaped placeholder token issued at `now`, expiring
/// [`PLACEHOLDER_LIFETIME`] later, with `extra` claims merged in. Header
/// `{"alg":"none"}`, a literal non-empty signature segment.
pub fn placeholder_jwt(now: DateTime<Utc>, extra: Value) -> String {
    jwt_until(now, now + placeholder_lifetime(), extra)
}

/// A placeholder token issued at `now` and expiring at `expires`, with
/// `extra` claims merged in.
fn jwt_until(now: DateTime<Utc>, expires: DateTime<Utc>, extra: Value) -> String {
    let encode = |value: &Value| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(value.to_string().as_bytes())
    };
    let mut claims = json!({
        "iss": PLACEHOLDER_ISSUER,
        "iat": now.timestamp(),
        "exp": expires.timestamp(),
    });
    if let (Some(claims), Some(extra)) = (claims.as_object_mut(), extra.as_object()) {
        for (name, value) in extra {
            claims.insert(name.clone(), value.clone());
        }
    }
    format!(
        "{}.{}.{PLACEHOLDER_SIGNATURE}",
        encode(&json!({ "alg": "none", "typ": "JWT" })),
        encode(&claims)
    )
}

/// The placeholder access token issued at `now`.
pub fn placeholder_access_token(now: DateTime<Utc>) -> String {
    placeholder_jwt(now, json!({}))
}

/// Whether `token` is a placeholder token of this module (its `iss` claim).
pub fn is_placeholder_token(token: &str) -> bool {
    token == PLACEHOLDER_REFRESH_TOKEN
        || (jwt_exp(token).is_some()
            && jwt_claims(token)
                .and_then(|claims| claims.get("iss").and_then(Value::as_str).map(str::to_string))
                .is_some_and(|issuer| issuer == PLACEHOLDER_ISSUER))
}

/// The proxy's answer to a refresh grant carrying the placeholder, at `now`:
/// a new placeholder access token, the placeholder refresh token again, and
/// a one-year `expires_in`. There is no `id_token`, which Codex keeps when
/// the answer omits it (`persist_tokens`); grok stores `key`,
/// `refresh_token` and `expires_at` from it.
pub fn refresh_answer(now: DateTime<Utc>) -> Value {
    json!({
        "access_token": placeholder_access_token(now),
        "refresh_token": PLACEHOLDER_REFRESH_TOKEN,
        "token_type": "Bearer",
        "expires_in": PLACEHOLDER_LIFETIME.as_secs(),
    })
}

/// Whether `payload`, an `agent` login (a native login file or a stored
/// registry payload), is placeholder material: its refresh token is
/// [`PLACEHOLDER_REFRESH_TOKEN`]. Such a login is never imported, re-imported
/// from an agent home or projected (`specs/Remote-LLM-Proxy-Placeholder-Logins.md` § What the
/// device's agent sees, "The placeholder is never imported").
pub fn is_placeholder_login(agent: AgentSoftware, payload: &Value) -> bool {
    let is_placeholder = |value: Option<&Value>| {
        value.and_then(Value::as_str).map(str::trim) == Some(PLACEHOLDER_REFRESH_TOKEN)
    };
    match agent {
        AgentSoftware::Codex => {
            is_placeholder(payload.get("tokens").and_then(|tokens| tokens.get("refresh_token")))
        }
        AgentSoftware::Grok => payload.as_object().is_some_and(|entries| {
            entries.values().any(|entry| is_placeholder(entry.get("refresh_token")))
        }),
        AgentSoftware::AntiGravity => {
            is_placeholder(payload.get("token").and_then(|token| token.get("refresh_token")))
        }
        // Gemini CLI's `oauth_creds.json`, or a stored account holding it.
        AgentSoftware::Gemini => {
            is_placeholder(payload.get("refresh_token"))
                || is_placeholder(
                    payload
                        .get(crate::google_login::GEMINI_OAUTH_CREDS_KEY)
                        .and_then(|creds| creds.get("refresh_token")),
                )
        }
        // OpenCode's `auth.json`: any entry whose refresh token or key is the
        // placeholder.
        AgentSoftware::Opencode => payload.as_object().is_some_and(|entries| {
            entries.values().any(|entry| {
                is_placeholder(entry.get("refresh")) || is_placeholder(entry.get("key"))
            })
        }),
        // Amp's `secrets.json` (any value) or a stored account (its key or
        // tokens).
        AgentSoftware::Amp => payload
            .as_object()
            .is_some_and(|entries| entries.values().any(|value| is_placeholder(Some(value)))),
        // A Goose, Qwen Code or Copilot account holding a placeholder key (G9).
        // A Goose key, or one of Goose's `tokens.json` (decision Q57).
        AgentSoftware::Goose => {
            crate::endpoint_keys::goose_key(payload)
                .is_some_and(|key| is_placeholder(Some(&Value::String(key.key))))
                || is_placeholder(payload.get("refresh_token"))
        }
        AgentSoftware::Qwen => crate::provider_headers::qwen_credential_info(payload)
            .is_some_and(|info| is_placeholder(Some(&Value::String(info.token)))),
        AgentSoftware::Copilot => {
            crate::copilot_login::stored_token(payload).is_some_and(|token| {
                is_placeholder(Some(&Value::String(token.clone())))
                    || token.starts_with(crate::copilot_login::PLACEHOLDER_TOKEN_PREFIX)
            })
        }
        // Claude Code's `.credentials.json` (or a stored account), or a
        // setup-token account holding the placeholder a static subscription
        // token is presented with (`CLAUDE_CODE_OAUTH_TOKEN`).
        AgentSoftware::Claude => {
            is_placeholder(payload.get("claudeAiOauth").and_then(|oauth| oauth.get("refreshToken")))
                || is_placeholder(payload.get(crate::login_driver::CLAUDE_SETUP_TOKEN_ENV))
        }
        // cursor-agent's `auth.json` after the proxy answered its exchange
        // (decision Q45; remote launches use the in-memory store, so this is
        // defence in depth), or a stored account of the placeholder key.
        AgentSoftware::CursorCli | AgentSoftware::Cursor => [
            "refreshToken",
            "apiKey",
            "CURSOR_API_KEY",
            "cursorAuth/refreshToken",
            "cursorAuth/apiKey",
        ]
        .iter()
        .any(|key| is_placeholder(payload.get(*key))),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2026-10-22T09:00:00Z")
            .expect("time")
            .with_timezone(&Utc)
    }

    #[test]
    fn agy_placeholder_is_a_consumer_login_a_year_from_expiry() {
        let descriptor = PlaceholderDescriptor::agy_google();
        assert_eq!(
            serde_json::to_value(&descriptor).expect("json"),
            json!({"shape": "agy-google", "auth_method": "consumer"})
        );
        descriptor.validate_for(AgentSoftware::AntiGravity).expect("valid for agy");
        assert!(descriptor.validate_for(AgentSoftware::Codex).is_err());
        assert!(
            PlaceholderDescriptor::AgyGoogle {
                auth_method: "gcp".into()
            }
            .validate_for(AgentSoftware::AntiGravity)
            .is_err()
        );
        assert_eq!(descriptor.auth_host(), Some("oauth2.googleapis.com"));
        assert_eq!(descriptor.native_login_file(), "antigravity-oauth-token");
        let login = descriptor.native_login(now());
        assert_eq!(login["auth_method"], "consumer");
        assert_eq!(login["token"]["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(login["token"]["token_type"], "Bearer");
        assert_eq!(login["token"]["expiry"], "2027-10-22T09:00:00Z");
        assert!(is_placeholder_token(
            login["token"]["access_token"].as_str().expect("access")
        ));
        assert!(is_placeholder_login(AgentSoftware::AntiGravity, &login));
        // The proxy recognises the placeholder as a served Google shape, but
        // its refresh token is the placeholder, never a real one.
        assert!(
            crate::google_login::GoogleLogin::of(AgentSoftware::AntiGravity, &login)
                .is_some_and(|login| login.is_ok())
        );
    }

    /// Decision Q48: Gemini CLI's placeholder is its `oauth_creds.json` with
    /// the placeholder refresh token, a placeholder access token, Gemini
    /// CLI's scopes and an `expiry_date` (milliseconds) a year ahead; it
    /// carries no `id_token` (no identity) and refreshes at
    /// `oauth2.googleapis.com`, which the relay forwards with the identity
    /// host for this session only.
    #[test]
    fn gemini_placeholder_is_an_oauth_creds_file_a_year_from_expiry() {
        let descriptor = PlaceholderDescriptor::gemini_google();
        assert_eq!(
            serde_json::to_value(&descriptor).expect("json"),
            json!({"shape": "gemini-google"})
        );
        assert_eq!(
            serde_json::from_value::<PlaceholderDescriptor>(json!({"shape": "gemini-google"}))
                .expect("parse"),
            descriptor
        );
        assert!(
            serde_json::from_value::<PlaceholderDescriptor>(
                json!({"shape": "gemini-google", "refresh_token": "x"})
            )
            .is_err(),
            "no field is accepted from the proxy"
        );
        descriptor.validate_for(AgentSoftware::Gemini).expect("valid for gemini");
        assert!(descriptor.validate_for(AgentSoftware::AntiGravity).is_err());
        assert!(PlaceholderDescriptor::agy_google().validate_for(AgentSoftware::Gemini).is_err());
        assert!(descriptor.is_google_login());
        assert_eq!(
            PlaceholderDescriptor::google_login(AgentSoftware::Gemini),
            Some(descriptor.clone())
        );
        assert_eq!(descriptor.auth_host(), Some("oauth2.googleapis.com"));
        assert_eq!(
            descriptor.proxy_hosts(),
            vec!["oauth2.googleapis.com", "www.googleapis.com"]
        );
        assert_eq!(descriptor.native_login_file(), "oauth_creds.json");
        assert!(descriptor.opencode_auth_content_expiring(now(), PLACEHOLDER_LIFETIME).is_none());
        let login = descriptor.native_login(now());
        assert_eq!(login["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(login["token_type"], "Bearer");
        assert_eq!(login["scope"], crate::google_login::GEMINI_OAUTH_SCOPES);
        assert_eq!(
            login["expiry_date"],
            (now() + chrono::Duration::days(365)).timestamp_millis()
        );
        assert!(login.get("id_token").is_none());
        assert!(is_placeholder_token(
            login["access_token"].as_str().expect("access")
        ));
        assert!(is_placeholder_login(AgentSoftware::Gemini, &login));
        assert!(is_placeholder_login(
            AgentSoftware::Gemini,
            &json!({ "oauth_creds.json": login.clone() })
        ));
        assert!(!is_placeholder_login(
            AgentSoftware::Gemini,
            &json!({ "refresh_token": "fake-real-refresh" })
        ));
        // A short lifetime (the test seam) makes Gemini CLI refresh at once.
        let expiring = descriptor.native_login_expiring(now(), Duration::from_secs(1));
        assert_eq!(expiring["expiry_date"], now().timestamp_millis() + 1000);

        // The token-info answer: only for a placeholder access token, with
        // Gemini CLI's client and scopes and the placeholder's lifetime left.
        let access = login["access_token"].as_str().expect("access");
        let info = descriptor
            .token_info(access, now() + chrono::Duration::days(1))
            .expect("token info");
        assert_eq!(info["aud"], crate::google_login::GEMINI_CLIENT_ID);
        assert_eq!(info["scope"], crate::google_login::GEMINI_OAUTH_SCOPES);
        assert_eq!(info["expires_in"], 364 * 24 * 60 * 60);
        assert!(info.get("email").is_none(), "it names no user");
        assert!(descriptor.token_info("fake-real-access-token", now()).is_none());
        assert!(
            PlaceholderDescriptor::Amp { oauth: true }.token_info(access, now()).is_none(),
            "only a Google login's placeholder has a token-info answer"
        );
    }

    #[test]
    fn codex_placeholder_is_a_chatgpt_login_that_never_refreshes_proactively() {
        let descriptor = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("workspace-1".into()),
            plan_type: Some("plus".into()),
        };
        let login = descriptor.native_login(now());
        assert_eq!(login["auth_mode"], "chatgpt");
        assert!(login["OPENAI_API_KEY"].is_null());
        assert_eq!(login["tokens"]["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        // The held login's workspace, which Codex's routing discovery looks up.
        assert_eq!(login["tokens"]["account_id"], "workspace-1");
        // Without one, the placeholder still carries an account id (Codex's
        // `401` recovery reloads `auth.json` only when it matches).
        let anonymous = PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: None,
        }
        .native_login(now());
        assert_eq!(
            anonymous["tokens"]["account_id"],
            CODEX_PLACEHOLDER_ACCOUNT_ID
        );
        // The shape the proxy itself recognises as a held Codex login...
        assert_eq!(
            HeldLoginShape::of(AgentSoftware::Codex, &login),
            Some(HeldLoginShape::CodexChatgpt)
        );
        // ...outside the refresh window for a year.
        let shape = HeldLoginShape::CodexChatgpt;
        assert!(!shape.refresh_due(&login, now() + chrono::Duration::days(364)));
        assert!(shape.refresh_due(&login, now() + chrono::Duration::days(366)));
        let id_claims = jwt_claims(login["tokens"]["id_token"].as_str().expect("id")).expect("id");
        assert_eq!(
            id_claims["https://api.openai.com/auth"]["chatgpt_plan_type"],
            "plus"
        );
        assert_eq!(
            id_claims["https://api.openai.com/auth"]["chatgpt_account_id"],
            "workspace-1"
        );
        assert!(id_claims.get("email").is_none());
        assert!(is_placeholder_login(AgentSoftware::Codex, &login));
        assert!(is_placeholder_token(
            login["tokens"]["access_token"].as_str().expect("access")
        ));
        // The descriptor travels as the spec's JSON.
        assert_eq!(
            serde_json::to_value(&descriptor).expect("json"),
            json!({ "shape": "codex-chatgpt", "plan_type": "plus", "account_id": "workspace-1" })
        );
    }

    #[test]
    fn grok_placeholder_is_one_oidc_entry_with_a_placeholder_user_id() {
        let descriptor = PlaceholderDescriptor::GrokOidc {
            issuer: "https://auth.x.ai".into(),
            client_id: "fake-client".into(),
        };
        let login = descriptor.native_login(now());
        let entry = &login["https://auth.x.ai::fake-client"];
        assert_eq!(entry["auth_mode"], "oidc");
        assert_eq!(entry["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(entry["oidc_client_id"], "fake-client");
        // grok refuses an entry without `user_id`; it gets a placeholder.
        assert_eq!(entry["user_id"], GROK_PLACEHOLDER_USER_ID);
        for field in ["principal_type", "principal_id", "team_id", "email"] {
            assert!(entry.get(field).is_none(), "{field}");
        }
        let shape = HeldLoginShape::of(AgentSoftware::Grok, &login).expect("grok shape");
        assert!(!shape.refresh_due(&login, now() + chrono::Duration::days(364)));
        assert!(is_placeholder_login(AgentSoftware::Grok, &login));
        assert_eq!(
            serde_json::from_value::<PlaceholderDescriptor>(json!({
                "shape": "grok-oidc", "issuer": "https://auth.x.ai", "client_id": "fake-client"
            }))
            .expect("parse"),
            descriptor
        );
    }

    #[test]
    fn descriptors_from_the_proxy_are_validated_before_use() {
        let codex = PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: None,
        };
        assert!(codex.validate_for(AgentSoftware::Codex).is_ok());
        assert!(matches!(
            codex.validate_for(AgentSoftware::Grok),
            Err(PlaceholderError::WrongAgent { .. })
        ));
        for (issuer, client_id, field) in [
            ("https://evil.example", "client", "issuer"),
            ("https://auth.x.ai", "a\"b", "client_id"),
            ("https://auth.x.ai", "", "client_id"),
        ] {
            let grok = PlaceholderDescriptor::GrokOidc {
                issuer: issuer.into(),
                client_id: client_id.into(),
            };
            assert_eq!(
                grok.validate_for(AgentSoftware::Grok),
                Err(PlaceholderError::InvalidField { field })
            );
        }
        let plan = PlaceholderDescriptor::CodexChatgpt {
            account_id: None,
            plan_type: Some("plus\n".into()),
        };
        assert!(plan.validate_for(AgentSoftware::Codex).is_err());
        let account = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("../x y".into()),
            plan_type: None,
        };
        assert_eq!(
            account.validate_for(AgentSoftware::Codex),
            Err(PlaceholderError::InvalidField {
                field: "account_id"
            })
        );
        assert!(
            serde_json::from_value::<PlaceholderDescriptor>(json!({ "shape": "other" })).is_err()
        );
    }

    #[test]
    fn descriptor_of_a_held_login_carries_no_secret_or_personal_field() {
        let id_claims = json!({
            "email": "fake-email-claim-value",
            "https://api.openai.com/auth": { "chatgpt_plan_type": "pro", "chatgpt_user_id": "u" },
        });
        let id_token = format!(
            "e30.{}.sig",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(id_claims.to_string())
        );
        let payload = json!({
            "auth_mode": "chatgpt",
            "tokens": {
                "id_token": id_token, "access_token": "a.b.c", "refresh_token": "real-rt",
                "account_id": "workspace-7",
            },
        });
        let descriptor = PlaceholderDescriptor::of_held(&HeldLoginShape::CodexChatgpt, &payload);
        assert_eq!(
            descriptor,
            PlaceholderDescriptor::CodexChatgpt {
                account_id: Some("workspace-7".into()),
                plan_type: Some("pro".into())
            }
        );
        let text = serde_json::to_string(&descriptor).expect("json");
        for secret in ["real-rt", "fake-email-claim-value", "\"u\""] {
            assert!(!text.contains(secret), "{secret}");
        }
        assert!(!is_placeholder_login(AgentSoftware::Codex, &payload));
    }

    #[test]
    fn refresh_answer_is_a_placeholder_pair() {
        let answer = refresh_answer(now());
        assert_eq!(answer["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(answer["token_type"], "Bearer");
        assert!(answer.get("id_token").is_none());
        let access = answer["access_token"].as_str().expect("access");
        assert!(is_placeholder_token(access));
        assert_eq!(
            jwt_exp(access),
            Some(now() + placeholder_lifetime()),
            "exp one year ahead"
        );
        assert!(!is_placeholder_token("e30.e30.sig"));
    }

    /// G5 / Q39: a held ChatGPT or grok login serves an OpenCode session,
    /// whose OpenCode receives the placeholder in its own `auth.json` layout
    /// (`expires` in milliseconds), and OpenCode's static logins get a
    /// placeholder entry of their provider.
    #[test]
    fn opencode_placeholders_follow_opencodes_auth_json_layout() {
        let lifetime = Duration::from_secs(120);
        let chatgpt = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("workspace-1".into()),
            plan_type: Some("plus".into()),
        };
        chatgpt.validate_for(AgentSoftware::Opencode).expect("serves opencode");
        chatgpt.validate_for(AgentSoftware::Codex).expect("serves codex");
        assert!(chatgpt.validate_for(AgentSoftware::Grok).is_err());
        let content = chatgpt.opencode_auth_content_expiring(now(), lifetime).expect("content");
        let entry = &content["openai"];
        assert_eq!(entry["type"], "oauth");
        assert_eq!(entry["refresh"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(entry["accountId"], "workspace-1");
        assert_eq!(
            entry["expires"].as_i64(),
            Some((now() + chrono::Duration::seconds(120)).timestamp_millis())
        );
        assert!(is_placeholder_token(
            entry["access"].as_str().expect("access")
        ));
        assert!(is_placeholder_login(AgentSoftware::Opencode, &content));
        let year = chatgpt
            .opencode_auth_content_expiring(now(), PLACEHOLDER_LIFETIME)
            .expect("content");
        assert_eq!(
            year["openai"]["expires"].as_i64(),
            Some((now() + chrono::Duration::days(365)).timestamp_millis())
        );
        assert_eq!(chatgpt.proxy_hosts(), vec!["auth.openai.com"]);

        let grok = PlaceholderDescriptor::GrokOidc {
            issuer: GROK_ISSUER.into(),
            client_id: crate::opencode_login::SUPERGROK_CLIENT_ID.into(),
        };
        grok.validate_for(AgentSoftware::Opencode).expect("serves opencode");
        let content = grok.opencode_auth_content_expiring(now(), lifetime).expect("content");
        assert_eq!(content["xai"]["refresh"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(content["xai"]["type"], "oauth");
        assert!(content["xai"]["expires"].as_i64().is_some());

        for (provider, hosts) in [
            ("opencode", vec![]),
            ("opencode-go", vec![]),
            ("github-copilot", vec!["api.githubcopilot.com"]),
        ] {
            let key = PlaceholderDescriptor::OpencodeKey {
                provider: provider.into(),
            };
            key.validate_for(AgentSoftware::Opencode).expect("valid");
            assert!(key.validate_for(AgentSoftware::Codex).is_err());
            assert_eq!(key.auth_host(), None);
            assert_eq!(key.proxy_hosts(), hosts);
            let content = key.native_login(now());
            assert!(content.get(provider).is_some(), "{content}");
            assert!(is_placeholder_login(AgentSoftware::Opencode, &content));
            assert_eq!(
                serde_json::from_value::<PlaceholderDescriptor>(
                    json!({"shape": "opencode-key", "provider": provider})
                )
                .expect("parses"),
                key
            );
        }
        assert!(
            PlaceholderDescriptor::OpencodeKey {
                provider: "openrouter".into()
            }
            .validate_for(AgentSoftware::Opencode)
            .is_err()
        );
        assert!(
            PlaceholderDescriptor::agy_google()
                .opencode_auth_content_expiring(now(), lifetime)
                .is_none()
        );
        // A real OpenCode login is not a placeholder.
        assert!(!is_placeholder_login(
            AgentSoftware::Opencode,
            &json!({"opencode": {"type": "api", "key": "fake-zen"}})
        ));
    }

    /// Q106: the provider whose models a device's OpenCode runs is the one its
    /// placeholder login is filed under (the only key of
    /// `OPENCODE_AUTH_CONTENT`): `openai` for a held ChatGPT login, `xai` for
    /// a held SuperGrok login, the key's own for a gateway or Copilot key, and
    /// none for a login OpenCode cannot use.
    #[test]
    fn opencode_provider_is_the_provider_of_the_opencode_login() {
        let mut descriptors = vec![
            PlaceholderDescriptor::CodexChatgpt {
                account_id: None,
                plan_type: None,
            },
            PlaceholderDescriptor::GrokOidc {
                issuer: "https://auth.x.ai".into(),
                client_id: "fake-client".into(),
            },
            PlaceholderDescriptor::agy_google(),
            PlaceholderDescriptor::GeminiGoogle {},
            PlaceholderDescriptor::Amp { oauth: false },
            PlaceholderDescriptor::ClaudeOauthToken {},
            PlaceholderDescriptor::Copilot {},
        ];
        descriptors.extend(OPENCODE_KEY_PROVIDERS.iter().map(|provider| {
            PlaceholderDescriptor::OpencodeKey {
                provider: (*provider).into(),
            }
        }));
        for descriptor in descriptors {
            let content = descriptor.opencode_auth_content_expiring(now(), PLACEHOLDER_LIFETIME);
            let keys: Option<Vec<String>> = content
                .as_ref()
                .map(|content| content.as_object().expect("object").keys().cloned().collect());
            assert_eq!(
                descriptor.opencode_provider().map(|provider| vec![provider.to_string()]),
                keys,
                "{}",
                descriptor.shape()
            );
        }
        assert_eq!(
            PlaceholderDescriptor::CodexChatgpt {
                account_id: None,
                plan_type: None
            }
            .opencode_provider(),
            Some("openai")
        );
    }

    /// G6: an Amp account's descriptor names Amp's session-scoped hosts; the
    /// held OAuth login's also its WorkOS token host. Nothing is written
    /// for it on the device.
    #[test]
    fn amp_descriptor_names_the_session_scoped_hosts() {
        let key = PlaceholderDescriptor::Amp { oauth: false };
        assert_eq!(
            serde_json::to_value(&key).expect("json"),
            json!({ "shape": "amp", "oauth": false })
        );
        let parsed: PlaceholderDescriptor =
            serde_json::from_value(json!({ "shape": "amp" })).expect("oauth defaults to false");
        assert_eq!(parsed, key);
        assert_eq!(key.proxy_hosts(), vec!["ampcode.com"]);
        assert_eq!(key.auth_host(), None);
        let held = PlaceholderDescriptor::of_held(
            &HeldLoginShape::AmpWorkos {
                client_id: "client_fake01".into(),
                api_url: "https://authapi.ampcode.com".into(),
            },
            &json!({}),
        );
        assert_eq!(held, PlaceholderDescriptor::Amp { oauth: true });
        assert_eq!(
            held.proxy_hosts(),
            vec!["ampcode.com", "authapi.ampcode.com"]
        );
        for host in held.proxy_hosts() {
            assert!(ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS.contains(&host));
        }
        held.validate_for(AgentSoftware::Amp).expect("valid for amp");
        assert!(held.validate_for(AgentSoftware::Opencode).is_err());
        assert_eq!(
            held.opencode_auth_content_expiring(now(), PLACEHOLDER_LIFETIME),
            None
        );
        assert!(is_placeholder_login(
            AgentSoftware::Amp,
            &json!({ "apiKey@https://ampcode.com/": PLACEHOLDER_REFRESH_TOKEN })
        ));
        assert!(!is_placeholder_login(
            AgentSoftware::Amp,
            &json!({ "apiKey@https://ampcode.com/": "sgamp_user_fakekey0001" })
        ));
    }

    /// Decision Q45: cursor-agent's `auth.json` written from the proxy's
    /// answer to a placeholder exchange, or an account of the placeholder
    /// key, is placeholder material; a real Cursor login is not.
    #[test]
    fn cursor_placeholder_logins_are_recognised() {
        let answered = json!({
            "accessToken": placeholder_access_token(now()),
            "refreshToken": PLACEHOLDER_REFRESH_TOKEN,
            "apiKey": PLACEHOLDER_REFRESH_TOKEN,
        });
        assert!(is_placeholder_login(AgentSoftware::CursorCli, &answered));
        assert!(is_placeholder_login(
            AgentSoftware::CursorCli,
            &json!({ "CURSOR_API_KEY": PLACEHOLDER_REFRESH_TOKEN })
        ));
        assert!(!is_placeholder_login(
            AgentSoftware::CursorCli,
            &json!({ "accessToken": "fake.cursor.token", "refreshToken": "fake-refresh" })
        ));
    }
    /// G2 (Q40): a held Claude login's descriptor carries its scopes and plan
    /// (never a token), names `platform.claude.com`, renders Claude Code's own
    /// `.credentials.json` with the placeholder, and its refresh answer
    /// carries the scopes Claude Code stores.
    #[test]
    fn claude_descriptor_renders_claude_codes_own_login() {
        let login = json!({
            "claudeAiOauth": {
                "accessToken": "sk-ant-oat01-fake-real-access",
                "refreshToken": "sk-ant-ort01-fake-real-refresh",
                "expiresAt": 1_900_000_000_000_i64,
                "scopes": ["user:inference", "user:profile"],
                "subscriptionType": "max",
                "rateLimitTier": "default_claude_max_20x",
            }
        });
        let shape = HeldLoginShape::of(AgentSoftware::Claude, &login).expect("claude shape");
        let descriptor = PlaceholderDescriptor::of_held(&shape, &login);
        let wire = serde_json::to_value(&descriptor).expect("json");
        assert_eq!(
            wire,
            json!({
                "shape": "claude-ai-oauth",
                "scopes": ["user:inference", "user:profile"],
                "subscription_type": "max",
                "rate_limit_tier": "default_claude_max_20x",
            })
        );
        assert!(!wire.to_string().contains("fake-real"));
        assert_eq!(
            serde_json::from_value::<PlaceholderDescriptor>(wire).expect("parse"),
            descriptor
        );
        assert_eq!(descriptor.auth_host(), Some("platform.claude.com"));
        assert_eq!(descriptor.proxy_hosts(), vec!["platform.claude.com"]);
        assert!(
            ah_domain_types::REMOTE_PROXY_SESSION_SCOPED_HOSTS.contains(&"platform.claude.com")
        );
        assert_eq!(descriptor.native_login_file(), ".credentials.json");
        descriptor.validate_for(AgentSoftware::Claude).expect("valid for claude");
        assert!(descriptor.validate_for(AgentSoftware::Opencode).is_err());

        let native = descriptor.native_login(now());
        let oauth = &native["claudeAiOauth"];
        assert_eq!(oauth["refreshToken"], PLACEHOLDER_REFRESH_TOKEN);
        assert!(is_placeholder_token(
            oauth["accessToken"].as_str().expect("access")
        ));
        assert_eq!(
            oauth["expiresAt"],
            (now() + chrono::Duration::days(365)).timestamp_millis()
        );
        assert_eq!(oauth["scopes"], json!(["user:inference", "user:profile"]));
        assert_eq!(oauth["subscriptionType"], "max");
        assert!(is_placeholder_login(AgentSoftware::Claude, &native));
        assert!(!is_placeholder_login(AgentSoftware::Claude, &login));

        let answer = descriptor.refresh_answer(now());
        assert_eq!(answer["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(answer["scope"], "user:inference user:profile");
        // Other shapes keep the shared answer.
        assert!(PlaceholderDescriptor::agy_google().refresh_answer(now()).get("scope").is_none());

        // A descriptor from the proxy is checked before anything is written.
        for bad in [
            json!({ "shape": "claude-ai-oauth", "scopes": ["user:inference\n"] }),
            json!({ "shape": "claude-ai-oauth", "subscription_type": "max plan" }),
            json!({ "shape": "claude-ai-oauth", "rate_limit_tier": "\"" }),
        ] {
            let parsed: PlaceholderDescriptor = serde_json::from_value(bad.clone()).expect("parse");
            assert!(parsed.validate_for(AgentSoftware::Claude).is_err(), "{bad}");
        }
        // Without recorded scopes the placeholder claims Claude Code's own set.
        let bare = PlaceholderDescriptor::ClaudeAiOauth {
            scopes: Vec::new(),
            subscription_type: None,
            rate_limit_tier: None,
        };
        assert!(
            bare.native_login(now())["claudeAiOauth"]["scopes"]
                .as_array()
                .is_some_and(|scopes| scopes.contains(&json!("user:inference")))
        );
    }

    /// A static Claude subscription token (a minted setup token) is described
    /// as `claude-oauth-token`: Claude Code only, no file, no token host (it
    /// never refreshes), and a setup-token account holding its placeholder
    /// is recognised as placeholder material, so it is never imported.
    #[test]
    fn claude_oauth_token_descriptor_is_claude_only_and_writes_nothing() {
        let token: PlaceholderDescriptor =
            serde_json::from_value(json!({ "shape": "claude-oauth-token" })).expect("parse");
        assert_eq!(token, PlaceholderDescriptor::ClaudeOauthToken {});
        assert_eq!(
            serde_json::to_value(&token).expect("json"),
            json!({ "shape": "claude-oauth-token" })
        );
        assert!(token.validate_for(AgentSoftware::Claude).is_ok());
        assert!(token.validate_for(AgentSoftware::Codex).is_err());
        assert!(token.validate_for(AgentSoftware::Opencode).is_err());
        assert_eq!(token.auth_host(), None);
        assert!(token.proxy_hosts().is_empty());
        assert_eq!(token.native_login(now()), json!({}));
        assert_eq!(token.native_login_file(), "");
        assert!(token.opencode_auth_content_expiring(now(), PLACEHOLDER_LIFETIME).is_none());
        // Nothing beyond the shape is accepted from the proxy.
        assert!(
            serde_json::from_value::<PlaceholderDescriptor>(
                json!({ "shape": "claude-oauth-token", "token": "sk-ant-oat01-x" })
            )
            .is_err()
        );
        assert!(is_placeholder_login(
            AgentSoftware::Claude,
            &json!({ "CLAUDE_CODE_OAUTH_TOKEN": PLACEHOLDER_REFRESH_TOKEN })
        ));
        assert!(!is_placeholder_login(
            AgentSoftware::Claude,
            &json!({ "CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-fake-real-token" })
        ));
    }

    /// G9 (decisions Q53-Q55): the Goose, Qwen Code and Copilot descriptors
    /// name the host their key is presented on, carry no login file, and are
    /// checked before the device uses them.
    #[test]
    fn endpoint_key_descriptors_name_their_host_and_are_checked() {
        let goose: PlaceholderDescriptor = serde_json::from_value(
            json!({ "shape": "goose-key", "provider": "openrouter", "model": "anthropic/claude-sonnet-4.5" }),
        )
        .expect("goose");
        assert!(goose.validate_for(AgentSoftware::Goose).is_ok());
        assert!(goose.validate_for(AgentSoftware::Qwen).is_err());
        assert_eq!(goose.proxy_hosts(), vec!["openrouter.ai"]);
        assert_eq!(goose.auth_host(), None);
        let qwen = PlaceholderDescriptor::QwenKey {
            base_url: "https://coding-intl.dashscope.aliyuncs.com/v1".into(),
            model: None,
        };
        assert!(qwen.validate_for(AgentSoftware::Qwen).is_ok());
        assert_eq!(
            qwen.proxy_hosts(),
            vec!["coding-intl.dashscope.aliyuncs.com"]
        );
        assert_eq!(
            serde_json::to_value(&qwen).expect("json"),
            json!({ "shape": "qwen-key", "base_url": "https://coding-intl.dashscope.aliyuncs.com/v1" })
        );
        let copilot = PlaceholderDescriptor::Copilot {};
        assert!(copilot.validate_for(AgentSoftware::Copilot).is_ok());
        assert_eq!(copilot.proxy_hosts(), vec!["api.githubcopilot.com"]);
        assert_eq!(
            serde_json::to_value(&copilot).expect("json"),
            json!({ "shape": "copilot" })
        );
        for descriptor in [&goose, &qwen, &copilot] {
            assert_eq!(descriptor.native_login(now()), json!({}));
            assert!(
                descriptor.opencode_auth_content_expiring(now(), PLACEHOLDER_LIFETIME).is_none()
            );
        }
        for bad in [
            json!({ "shape": "goose-key", "provider": "databricks" }),
            json!({ "shape": "goose-key", "provider": "openai", "model": "gpt 5" }),
            json!({ "shape": "qwen-key", "base_url": "https://example.com/v1" }),
            // Only the canonical spelling travels.
            json!({ "shape": "qwen-key", "base_url": "https://api.openai.com/v1/" }),
        ] {
            let parsed: PlaceholderDescriptor = serde_json::from_value(bad.clone()).expect("parse");
            assert!(parsed.validate_for(parsed.agent()).is_err(), "{bad}");
        }
        // A placeholder key is never imported.
        assert!(is_placeholder_login(
            AgentSoftware::Goose,
            &json!({ "GOOSE_PROVIDER": "openai", "OPENAI_API_KEY": PLACEHOLDER_REFRESH_TOKEN })
        ));
        assert!(is_placeholder_login(
            AgentSoftware::Qwen,
            &json!({ "OPENAI_API_KEY": PLACEHOLDER_REFRESH_TOKEN })
        ));
        assert!(is_placeholder_login(
            AgentSoftware::Copilot,
            &json!({ "COPILOT_GITHUB_TOKEN": crate::copilot_login::PLACEHOLDER_TOKEN })
        ));
        assert!(!is_placeholder_login(
            AgentSoftware::Qwen,
            &json!({ "OPENAI_API_KEY": "fake-real-key" })
        ));
    }

    /// Decision Q57: a held ChatGPT or grok login serves Goose with a placeholder
    /// `tokens.json` of Goose's own provider.
    #[test]
    fn goose_placeholder_tokens_name_the_provider_and_carry_no_secret() {
        let chatgpt = PlaceholderDescriptor::CodexChatgpt {
            account_id: Some("acct-1".into()),
            plan_type: Some("plus".into()),
        };
        assert!(chatgpt.validate_for(AgentSoftware::Goose).is_ok());
        let (provider, tokens) = chatgpt
            .goose_tokens_expiring(now(), PLACEHOLDER_LIFETIME)
            .expect("goose tokens");
        assert_eq!(provider, "chatgpt_codex");
        assert_eq!(tokens["refresh_token"], PLACEHOLDER_REFRESH_TOKEN);
        assert_eq!(tokens["account_id"], "acct-1");
        assert!(is_placeholder_token(
            tokens["access_token"].as_str().expect("access")
        ));
        assert!(is_placeholder_login(AgentSoftware::Goose, &tokens));
        let grok = PlaceholderDescriptor::GrokOidc {
            issuer: GROK_ISSUER.into(),
            client_id: "client".into(),
        };
        let (provider, tokens) =
            grok.goose_tokens_expiring(now(), Duration::from_secs(1)).expect("goose tokens");
        assert_eq!(provider, "xai_oauth");
        assert!(tokens.get("account_id").is_none());
        assert_eq!(tokens["expires_at"], "2026-10-22T09:00:01Z");
        assert!(
            PlaceholderDescriptor::agy_google()
                .goose_tokens_expiring(now(), PLACEHOLDER_LIFETIME)
                .is_none()
        );
        assert!(PlaceholderDescriptor::agy_google().validate_for(AgentSoftware::Goose).is_err());
    }

    /// Decision Q106 as amended: an `opencode-key` descriptor may name a
    /// provider whose API key an OpenCode account stores (`openai`,
    /// `anthropic`, `google`), beside the gateways and Copilot; it then
    /// writes that provider's placeholder entry and names the provider. Any
    /// other id is refused by the device, as before.
    #[test]
    fn opencode_key_descriptor_names_a_provider_key_provider() {
        for provider in crate::opencode_login::PROVIDER_KEY_PROVIDERS {
            let key = PlaceholderDescriptor::OpencodeKey {
                provider: provider.to_string(),
            };
            key.validate_for(AgentSoftware::Opencode).expect(provider);
            assert_eq!(key.opencode_provider(), Some(provider));
            let content = key
                .opencode_auth_content_expiring(now(), PLACEHOLDER_LIFETIME)
                .expect("auth content");
            assert_eq!(content[provider]["type"], "api");
            assert_eq!(content[provider]["key"], PLACEHOLDER_REFRESH_TOKEN);
            assert!(
                key.proxy_hosts().is_empty(),
                "{provider}: no host beyond the provider's"
            );
        }
        for provider in ["xai", "openrouter", "OpenAI", ""] {
            let key = PlaceholderDescriptor::OpencodeKey {
                provider: provider.to_string(),
            };
            assert_eq!(
                key.validate_for(AgentSoftware::Opencode),
                Err(PlaceholderError::InvalidField { field: "provider" }),
                "{provider:?}"
            );
        }
    }
}
