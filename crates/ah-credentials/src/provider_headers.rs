// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The mapping from a stored account credential to the provider request
//! headers that present it upstream.
//!
//! Two consumers need exactly the same mapping:
//!
//! - `ah` (`ah-cli`'s `agent start`) configures a local `llm-api-proxy`
//!   session (`/prepare-session`) with the headers of the account it selected
//!   and of its switching alternates.
//! - The remote proxy (`llm-api-proxy serve-remote`,
//!   `specs/Remote-LLM-Proxy.md`) injects the headers of an account from its
//!   own host's registry in place of whatever the agent sent.
//!
//! The mapping used to live privately in `ah-cli`. It is here so both use one
//! definition: a provider whose header shape changes is then fixed once, and
//! the remote proxy can never present a credential differently from a local
//! launch. This crate sits below both consumers (`ah-agents` and
//! `llm-api-proxy` depend on it, never the reverse), so the move adds no
//! dependency edge.
//!
//! The mapping has two steps:
//!
//! 1. [`credential_info_from_stored`]: the stored JSON payload of an account
//!    for an agent → the provider family ([`ProviderKind`]) and the credential
//!    ([`CredentialInfo`]: token, [`AuthMode`], optional ChatGPT account id).
//! 2. [`provider_headers`]: provider family name + credential → the
//!    account-bound request headers (`x-api-key`, `x-goog-api-key`,
//!    `authorization`, `chatgpt-account-id`).
//!
//! Neither step logs, formats or stores credential values; [`CredentialInfo`]
//! redacts its token in `Debug`.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::types::AgentSoftware;

/// Prefix of an Anthropic OAuth (subscription) access token. Standard API
/// keys start with `sk-ant-api03-` instead.
///
/// `llm-api-proxy`'s `subscription_mode::is_anthropic_oauth_token` uses this
/// constant, so the classification of a stored Claude token and the proxy's
/// subscription-mode detection are one rule.
pub const ANTHROPIC_OAUTH_TOKEN_PREFIX: &str = "sk-ant-oat01-";

/// Whether `token` is an Anthropic OAuth (subscription) access token.
pub fn is_anthropic_oauth_token(token: &str) -> bool {
    token.starts_with(ANTHROPIC_OAUTH_TOKEN_PREFIX)
}

/// Authentication mode for provider credentials.
///
/// This determines how the proxy authenticates requests to the upstream provider.
/// Different auth modes require different header construction and may enable
/// special features like tool name transformation or User-Agent spoofing.
///
/// Note: This mirrors `llm_api_proxy::AuthMode` but is defined below both
/// `ah-agents` (which re-exports it as `ah_agents::traits::AuthMode`) and
/// `llm-api-proxy` to avoid a dependency cycle between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    /// Standard API key authentication (default).
    /// For Anthropic: uses `x-api-key` header.
    /// For OpenAI: uses `Authorization: Bearer` header.
    #[default]
    ApiKey,

    /// OAuth/subscription token authentication.
    /// For Anthropic (Claude Code OAuth): uses `Authorization: Bearer` with special beta headers.
    /// For OpenAI (ChatGPT subscription): routes to `chatgpt.com/backend-api/codex/responses`.
    OAuthSubscription,

    /// Opaque bearer-token authentication on the provider's native transport.
    ///
    /// This is intentionally distinct from `OAuthSubscription`: Cursor and
    /// GitHub Copilot bearer tokens must keep their provider-specific endpoints
    /// and must not be routed through Claude Code or Codex subscription handling.
    BearerToken,
}

/// Credential information for proxy authentication.
///
/// This structure contains the token and authentication mode needed
/// to configure the LLM API proxy for a specific credential. `Debug` redacts
/// the token and the ChatGPT account id.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialInfo {
    /// The authentication token (API key, OAuth token, or provider-native bearer token)
    pub token: String,

    /// The authentication mode to use with this token
    pub auth_mode: AuthMode,

    /// Optional ChatGPT account ID (for OpenAI subscription mode)
    pub chatgpt_account_id: Option<String>,
}

impl std::fmt::Debug for CredentialInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialInfo")
            .field("token", &"<redacted>")
            .field("auth_mode", &self.auth_mode)
            .field(
                "chatgpt_account_id",
                &self.chatgpt_account_id.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl CredentialInfo {
    /// Create a new CredentialInfo with API key authentication
    pub fn api_key(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            auth_mode: AuthMode::ApiKey,
            chatgpt_account_id: None,
        }
    }

    /// Create a new CredentialInfo with OAuth subscription authentication
    pub fn oauth_subscription(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            auth_mode: AuthMode::OAuthSubscription,
            chatgpt_account_id: None,
        }
    }

    /// Create a new CredentialInfo with provider-native bearer authentication.
    pub fn bearer_token(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            auth_mode: AuthMode::BearerToken,
            chatgpt_account_id: None,
        }
    }

    /// Set the ChatGPT account ID for OpenAI subscription mode
    pub fn with_chatgpt_account_id(mut self, account_id: impl Into<String>) -> Self {
        self.chatgpt_account_id = Some(account_id.into());
        self
    }

    /// Check if this is an OAuth subscription credential
    pub fn is_oauth(&self) -> bool {
        self.auth_mode == AuthMode::OAuthSubscription
    }
}

/// The upstream provider family a credential is presented to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    /// OpenAI and OpenAI-compatible endpoints (Codex, Qwen, Goose, Grok, …).
    OpenAi,
    /// Anthropic (Claude).
    Anthropic,
    /// Google Gemini.
    Google,
    /// GitHub (Copilot).
    GitHub,
    /// Cursor.
    Cursor,
    /// OpenRouter.
    OpenRouter,
    /// Amp's own API (`ampcode.com`): the Amp account's API key or OAuth
    /// access token, as `Authorization: Bearer`. Amp's servers choose the
    /// model provider.
    Amp,
}

impl ProviderKind {
    /// The provider name `llm-api-proxy` sessions and [`provider_headers`]
    /// use.
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::GitHub => "github",
            Self::Cursor => "cursor",
            Self::OpenRouter => "openrouter",
            Self::Amp => "amp",
        }
    }

    /// The upstream provider repository policy names this proxy provider by
    /// (`allowed-providers`). OpenRouter is an aggregator whose upstream is a
    /// per-model fact, so it is `Openrouter`, permitted only where the policy
    /// names it.
    ///
    /// Amp's servers pick the upstream per model, so an Amp account has
    /// none a policy can name.
    pub fn upstream_provider(self) -> Option<crate::config::UpstreamLlmProvider> {
        use crate::config::UpstreamLlmProvider as P;
        Some(match self {
            Self::OpenAi => P::Openai,
            Self::Anthropic => P::Anthropic,
            Self::Google => P::Google,
            Self::GitHub => P::Github,
            Self::Cursor => P::Cursor,
            Self::OpenRouter => P::Openrouter,
            Self::Amp => return None,
        })
    }

    /// The provider's default API base URL.
    pub fn base_url(self) -> &'static str {
        match self {
            Self::OpenAi => "https://api.openai.com/v1",
            Self::Anthropic => "https://api.anthropic.com",
            Self::Google => "https://generativelanguage.googleapis.com/v1beta",
            Self::GitHub => "https://api.github.com",
            Self::Cursor => "https://api2.cursor.sh",
            Self::OpenRouter => "https://openrouter.ai/api/v1",
            Self::Amp => "https://ampcode.com",
        }
    }

    /// The provider an agent talks to when its credential does not say
    /// otherwise.
    pub fn default_for_agent(agent_software: AgentSoftware) -> Self {
        match agent_software {
            AgentSoftware::Codex
            | AgentSoftware::Opencode
            | AgentSoftware::Qwen
            | AgentSoftware::Goose
            | AgentSoftware::Grok
            | AgentSoftware::AntiGravity => Self::OpenAi,
            AgentSoftware::Claude => Self::Anthropic,
            AgentSoftware::Gemini => Self::Google,
            AgentSoftware::Copilot => Self::GitHub,
            AgentSoftware::CursorCli | AgentSoftware::Cursor => Self::Cursor,
            AgentSoftware::Amp => Self::Amp,
            _ => Self::OpenRouter,
        }
    }
}

/// The account-bound request headers that present `credential_info` to the
/// provider named `provider_name` ([`ProviderKind::name`]).
///
/// - Anthropic API key: `x-api-key`.
/// - Google API key: `x-goog-api-key` and `x-api-key`.
/// - Everything else: `authorization: Bearer <token>`.
/// - An OAuth credential carrying a ChatGPT account id adds
///   `chatgpt-account-id`.
///
/// Header names are lower case. The values are credential material: callers
/// must not log them.
pub fn provider_headers(
    provider_name: &str,
    credential_info: &CredentialInfo,
) -> HashMap<String, String> {
    let mut headers = HashMap::new();

    match (provider_name, credential_info.auth_mode) {
        ("anthropic", AuthMode::ApiKey) => {
            headers.insert("x-api-key".to_string(), credential_info.token.clone());
        }
        ("google", AuthMode::ApiKey) => {
            headers.insert("x-goog-api-key".to_string(), credential_info.token.clone());
            headers.insert("x-api-key".to_string(), credential_info.token.clone());
        }
        _ => {
            headers.insert(
                "authorization".to_string(),
                format!("Bearer {}", credential_info.token),
            );
        }
    }

    if credential_info.is_oauth() {
        if let Some(account_id) = &credential_info.chatgpt_account_id {
            headers.insert("chatgpt-account-id".to_string(), account_id.clone());
        }
    }

    headers
}

/// The provider family and credential a stored account payload for
/// `agent_software` presents, or `None` when the payload has no credential
/// the proxy can present (or the agent has no proxy mapping).
pub fn credential_info_from_stored(
    agent_software: AgentSoftware,
    credentials: &serde_json::Value,
) -> Option<(ProviderKind, CredentialInfo)> {
    match agent_software {
        AgentSoftware::Claude => claude_credential_info(credentials)
            .map(|credential| (ProviderKind::Anthropic, credential)),
        AgentSoftware::Codex => {
            codex_credential_info(credentials).map(|credential| (ProviderKind::OpenAi, credential))
        }
        AgentSoftware::Gemini => {
            gemini_credential_info(credentials).map(|credential| (ProviderKind::Google, credential))
        }
        AgentSoftware::Opencode => opencode_credential_info(credentials),
        AgentSoftware::Qwen => {
            qwen_credential_info(credentials).map(|credential| (ProviderKind::OpenAi, credential))
        }
        AgentSoftware::Goose => goose_credential_info(credentials),
        AgentSoftware::Grok => {
            grok_credential_info(credentials).map(|credential| (ProviderKind::OpenAi, credential))
        }
        AgentSoftware::AntiGravity => None,
        AgentSoftware::CursorCli | AgentSoftware::Cursor => {
            cursor_credential_info(credentials).map(|credential| (ProviderKind::Cursor, credential))
        }
        AgentSoftware::Copilot => copilot_credential_info(credentials)
            .map(|credential| (ProviderKind::GitHub, credential)),
        AgentSoftware::Amp => {
            amp_credential_info(credentials).map(|credential| (ProviderKind::Amp, credential))
        }
        _ => None,
    }
}

/// An Amp account ([`crate::amp_login`]): its API key, or its OAuth login's
/// current access token, presented as `Authorization: Bearer`. Only an
/// account of Amp's production server is mapped: the proxy presents it on
/// `ampcode.com`, so a self-hosted server's key (`server_url` another
/// server) must never be sent there.
pub fn amp_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    if !crate::amp_login::is_production_server(&crate::amp_login::stored_server_url(credentials)) {
        return None;
    }
    let bearer = crate::amp_login::stored_bearer(credentials)?;
    Some(
        if crate::amp_login::stored_workos_client(credentials).is_some() {
            CredentialInfo::oauth_subscription(bearer)
        } else {
            CredentialInfo::api_key(bearer)
        },
    )
}

/// A Claude account: a Claude Code OAuth login, a minted setup token, or an
/// API key (an OAuth-prefixed "key" is a subscription token).
pub fn claude_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    if let Some(token) = json_string_at(credentials, &["claudeAiOauth", "accessToken"]) {
        return Some(CredentialInfo::oauth_subscription(token));
    }
    // An `ah credentials mint` setup-token account (CM1): the token is a
    // subscription OAuth token carried under its environment-variable name.
    if let Some(token) = claude_setup_token(credentials) {
        return Some(CredentialInfo::oauth_subscription(token));
    }

    let token = json_string_at(credentials, &["api_key"])
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .or_else(|| json_string_at(credentials, &["ANTHROPIC_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["primaryApiKey"]))?;

    if is_anthropic_oauth_token(&token) {
        Some(CredentialInfo::oauth_subscription(token))
    } else {
        Some(CredentialInfo::api_key(token))
    }
}

/// A Codex account: an OpenAI API key, or a ChatGPT OAuth login (with its
/// ChatGPT account id when stored).
pub fn codex_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    if let Some(api_key) = json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
    {
        return Some(CredentialInfo::api_key(api_key));
    }

    let auth_mode = json_string_at(credentials, &["auth_mode"]);
    let access_token = json_string_at(credentials, &["oauth", "access_token"])
        .or_else(|| json_string_at(credentials, &["tokens", "access_token"]))
        .or_else(|| json_string_at(credentials, &["access_token"]))
        .or_else(|| json_string_at(credentials, &["accessToken"]));

    let access_token = access_token?;

    if !auth_mode.as_deref().is_some_and(codex_auth_mode_is_chatgpt_subscription) {
        tracing::warn!(
            "Stored Codex OAuth credentials without a known ChatGPT auth_mode cannot be exchanged in the proxy; using subscription token directly"
        );
    }

    let mut credential = CredentialInfo::oauth_subscription(access_token);
    if let Some(account_id) = json_string_at(credentials, &["chatgpt_account_id"])
        .or_else(|| json_string_at(credentials, &["oauth", "chatgpt_account_id"]))
        .or_else(|| json_string_at(credentials, &["oauth", "account_id"]))
        .or_else(|| json_string_at(credentials, &["tokens", "chatgpt_account_id"]))
        .or_else(|| json_string_at(credentials, &["tokens", "account_id"]))
    {
        credential = credential.with_chatgpt_account_id(account_id);
    }
    Some(credential)
}

/// Whether a Codex `auth_mode` names a ChatGPT subscription login.
pub fn codex_auth_mode_is_chatgpt_subscription(auth_mode: &str) -> bool {
    matches!(
        auth_mode,
        "oauth_subscription" | "chatgpt" | "chatgptAuthTokens"
    )
}

/// A Gemini account: a Gemini / Google API key.
pub fn gemini_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    json_string_at(credentials, &["GEMINI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOGLE_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .map(CredentialInfo::api_key)
}

/// An OpenCode account: the first provider key found, OpenAI before
/// Anthropic before Google, then OpenCode's own key (OpenAI-compatible).
///
/// The two halves are also public on their own
/// ([`opencode_provider_key_info`], [`opencode_own_key`]) because the remote
/// proxy must know which half answered: a provider key belongs to that
/// provider's hosts, OpenCode's own key to OpenCode's gateway
/// (`opencode.ai`). The result here is unchanged by the split.
pub fn opencode_credential_info(
    credentials: &serde_json::Value,
) -> Option<(ProviderKind, CredentialInfo)> {
    opencode_provider_key_info(credentials).or_else(|| {
        opencode_own_key(credentials)
            .map(|key| (ProviderKind::OpenAi, CredentialInfo::api_key(key)))
    })
}

/// The coding-plan members of an OpenCode payload that this mapping
/// deliberately does **not** read, and why.
///
/// `ah accounts add` seals a coding-plan key as an OpenCode provider-key
/// member (`specs/Account-Onboarding.md`): `kimi-code` for the Kimi Code
/// membership, `moonshotai` for the Kimi API Platform, `zai-coding-plan` for
/// Z.ai and `minimax` for MiniMax. Each is used against its own
/// Anthropic-compatible base URL, which its recipe records
/// ([`ah_subscriptions::coding_plan::AnthropicCompatibleApi`]):
///
/// | member | base URL |
/// |---|---|
/// | `kimi-code` | `https://api.kimi.ai/coding` (China: `api.kimi.com/coding`) |
/// | `moonshotai` | `https://api.moonshot.ai/anthropic` (China: `api.moonshot.cn/anthropic`) |
///
/// None of them is mapped here, and none may be added to the Anthropic arm
/// below: [`ProviderKind::Anthropic`]'s base URL is `api.anthropic.com`, so
/// a coding-plan key filed under it would be presented to **Anthropic** —
/// sending a Moonshot key to a third party. Presenting these keys through
/// the proxy needs a provider of their own in the proxy's injection rules
/// (`llm_api_proxy::remote::injection`) and in the repository policy's
/// `allowed-providers` vocabulary
/// (`ah_config_types::llm_policy::UpstreamLlmProvider`), both owned by the
/// credential-acquisition campaign (`specs/Credentials-Management.md`); it is
/// a later milestone and a proposal to that campaign, not a change to make
/// here. Until then a coding-plan account is read by the limit collectors
/// (`ah_credentials::account_limits::account_ref`) and by onboarding, and the
/// proxy presents nothing for it.
pub const CODING_PLAN_OPENCODE_MEMBERS: &[&str] = &[
    "kimi-code",
    "moonshotai",
    "zai-coding-plan",
    "minimax-coding-plan",
    "minimax-cn-coding-plan",
    // MiniMax Token Plan accounts sealed before MiniMax Code campaign M22.
    "minimax",
];

/// What an OpenCode account stores that the remote proxy has no credential to
/// present for, named for the operator: the member ids of its payload (the
/// provider ids OpenCode files a login under, such as `zai-coding-plan`),
/// never a key or any other value. `None` when the payload holds a
/// credential the proxy serves ([`opencode_credential_info`]), so a caller
/// asks it only after a refusal, to say why.
///
/// A coding-plan member is named as such: those accounts are what `ah
/// accounts add kimi|zai|minimax` seals ([`CODING_PLAN_OPENCODE_MEMBERS`]),
/// and are refused on purpose.
pub fn describe_unserved_opencode_credential(credentials: &serde_json::Value) -> Option<String> {
    if opencode_credential_info(credentials).is_some() {
        return None;
    }
    let members: Vec<&str> = credentials
        .as_object()
        .map(|object| {
            object
                .iter()
                .filter(|(_, value)| value.is_object())
                .map(|(member, _)| member.as_str())
                // Provider ids are short lowercase words; anything else is
                // not a name an operator should see echoed from a payload.
                .filter(|member| {
                    !member.is_empty()
                        && member.len() <= 48
                        && member
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                })
                .collect()
        })
        .unwrap_or_default();
    let plan: Vec<&str> = members
        .iter()
        .copied()
        .filter(|m| CODING_PLAN_OPENCODE_MEMBERS.contains(m))
        .collect();
    Some(match (plan.as_slice(), members.as_slice()) {
        ([], []) => "no OpenCode login or key it recognises".to_string(),
        ([], members) => format!("an OpenCode login for {}", members.join(", ")),
        (plan, _) => format!("an OpenCode coding-plan key ({})", plan.join(", ")),
    })
}

/// The provider key of an OpenCode account (OpenAI before Anthropic before
/// Google), if it stores one. Never a coding-plan key
/// ([`CODING_PLAN_OPENCODE_MEMBERS`]).
pub fn opencode_provider_key_info(
    credentials: &serde_json::Value,
) -> Option<(ProviderKind, CredentialInfo)> {
    if let Some(key) = json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["openai", "api_key"]))
        .or_else(|| json_string_at(credentials, &["openai", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["openai", "key"]))
        .or_else(|| json_string_at(credentials, &["providers", "openai", "api_key"]))
        .or_else(|| json_string_at(credentials, &["providers", "openai", "key"]))
    {
        return Some((ProviderKind::OpenAi, CredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["ANTHROPIC_API_KEY"])
        .or_else(|| json_string_at(credentials, &["anthropic", "api_key"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "key"]))
        .or_else(|| json_string_at(credentials, &["providers", "anthropic", "api_key"]))
        .or_else(|| json_string_at(credentials, &["providers", "anthropic", "key"]))
    {
        return Some((ProviderKind::Anthropic, CredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["GOOGLE_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GEMINI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["google", "api_key"]))
        .or_else(|| json_string_at(credentials, &["google", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["google", "key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "api_key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "key"]))
        .or_else(|| json_string_at(credentials, &["providers", "google", "api_key"]))
        .or_else(|| json_string_at(credentials, &["providers", "google", "key"]))
    {
        return Some((ProviderKind::Google, CredentialInfo::api_key(key)));
    }

    // OpenCode's GitHub Copilot login: a non-expiring `gho_` GitHub OAuth
    // token, sent to Copilot's API as `Authorization: Bearer`
    // (`plugin/github-copilot/copilot.ts` of OpenCode 1.19.0;
    // `specs/3rd-Party-Agents/OpenCode.md` § Credentials).
    if let Some(token) = json_string_at(credentials, &["github-copilot", "refresh"])
        .or_else(|| json_string_at(credentials, &["github-copilot", "access"]))
    {
        return Some((ProviderKind::GitHub, CredentialInfo::api_key(token)));
    }

    None
}

/// OpenCode's own key: the key of OpenCode's hosted gateway, as OpenCode
/// stores it in `auth.json` (`opencode.key` for OpenCode Zen,
/// `opencode-go.key` for OpenCode Go; `specs/3rd-Party-Agents/OpenCode.md`
/// § Credentials), else `OPENCODE_API_KEY`, else a bare `api_key` /
/// `apiKey`. The gateway speaks the OpenAI-compatible, Anthropic and Gemini
/// protocols; the remote proxy presents the key in whichever of their
/// headers the request carries. It is what an OpenCode account presents when
/// it stores no provider key ([`opencode_provider_key_info`]).
pub fn opencode_own_key(credentials: &serde_json::Value) -> Option<String> {
    json_string_at(credentials, &["opencode", "key"])
        .or_else(|| json_string_at(credentials, &["opencode-go", "key"]))
        .or_else(|| json_string_at(credentials, &["OPENCODE_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
}

/// A Qwen account: an OpenAI-compatible API key.
pub fn qwen_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["QWEN_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .or_else(|| json_string_at(credentials, &["security", "auth", "apiKey"]))
        .map(CredentialInfo::api_key)
}

/// A Goose account: the first provider key found (OpenAI, Anthropic, Google,
/// OpenRouter), then a generic key for the provider Goose is configured for.
pub fn goose_credential_info(
    credentials: &serde_json::Value,
) -> Option<(ProviderKind, CredentialInfo)> {
    if let Some(key) = json_string_at(credentials, &["OPENAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOSE_OPENAI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["openai", "api_key"]))
        .or_else(|| json_string_at(credentials, &["openai", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["openai", "key"]))
    {
        return Some((ProviderKind::OpenAi, CredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["ANTHROPIC_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOSE_ANTHROPIC_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "api_key"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["anthropic", "key"]))
    {
        return Some((ProviderKind::Anthropic, CredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["GOOGLE_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GEMINI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["GOOSE_GOOGLE_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["GOOSE_GEMINI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["google", "api_key"]))
        .or_else(|| json_string_at(credentials, &["google", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["google", "key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "api_key"]))
        .or_else(|| json_string_at(credentials, &["gemini", "key"]))
    {
        return Some((ProviderKind::Google, CredentialInfo::api_key(key)));
    }

    if let Some(key) = json_string_at(credentials, &["OPENROUTER_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GOOSE_OPENROUTER_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["openrouter", "api_key"]))
        .or_else(|| json_string_at(credentials, &["openrouter", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["openrouter", "key"]))
    {
        return Some((ProviderKind::OpenRouter, CredentialInfo::api_key(key)));
    }

    let provider_kind = goose_provider_hint(credentials).unwrap_or(ProviderKind::OpenAi);
    json_string_at(credentials, &["GOOSE_PROVIDER__API_KEY"])
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
        .map(|key| (provider_kind, CredentialInfo::api_key(key)))
}

/// A Grok account: an xAI API key, or an access token (a subscription login),
/// at the top level or inside one keyed entry.
pub fn grok_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    if let Some(key) = json_string_at(credentials, &["XAI_API_KEY"])
        .or_else(|| json_string_at(credentials, &["GROK_CODE_XAI_API_KEY"]))
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["apiKey"]))
    {
        return Some(CredentialInfo::api_key(key));
    }

    if let Some(token) = json_string_at(credentials, &["access_token"])
        .or_else(|| json_string_at(credentials, &["accessToken"]))
        .or_else(|| json_string_at(credentials, &["key"]))
    {
        return Some(CredentialInfo::oauth_subscription(token));
    }

    if let Some(entries) = credentials.as_object() {
        for entry in entries.values() {
            for field in ["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "api_key", "apiKey"] {
                if let Some(key) = entry.get(field).and_then(|value| value.as_str()) {
                    if !key.trim().is_empty() {
                        return Some(CredentialInfo::api_key(key.to_string()));
                    }
                }
            }

            for field in ["key", "access_token", "accessToken"] {
                if let Some(token) = entry.get(field).and_then(|value| value.as_str()) {
                    if !token.trim().is_empty() {
                        return Some(CredentialInfo::oauth_subscription(token.to_string()));
                    }
                }
            }
        }
    }

    None
}

/// A Cursor account: an access token (bearer), else an API key.
pub fn cursor_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    if let Some(token) = json_string_at(credentials, &["accessToken"])
        .or_else(|| json_string_at(credentials, &["access_token"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth", "accessToken"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth/accessToken"]))
        .or_else(|| json_string_at(credentials, &["CURSOR_ACCESS_TOKEN"]))
    {
        return Some(CredentialInfo::bearer_token(token));
    }

    json_string_at(credentials, &["apiKey"])
        .or_else(|| json_string_at(credentials, &["api_key"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth", "apiKey"]))
        .or_else(|| json_string_at(credentials, &["cursorAuth/apiKey"]))
        .map(CredentialInfo::api_key)
}

/// A GitHub Copilot account: an OAuth / GitHub token (bearer): the
/// `COPILOT_GITHUB_TOKEN` that `ah credentials add copilot` / `import
/// copilot` and the Copilot token minting store (G9, decision Q55), else the
/// older spellings and a Copilot CLI `config.json`.
pub fn copilot_credential_info(credentials: &serde_json::Value) -> Option<CredentialInfo> {
    json_string_at(credentials, &[crate::copilot_login::TOKEN_ENV])
        .or_else(|| json_string_at(credentials, &["oauth_token"]))
        .or_else(|| json_string_at(credentials, &["access_token"]))
        .or_else(|| json_string_at(credentials, &["github_token"]))
        .or_else(|| json_string_at(credentials, &["GITHUB_TOKEN"]))
        .or_else(|| copilot_token_from_config(credentials))
        .map(CredentialInfo::bearer_token)
}

/// The token of the logged-in user in a Copilot CLI config payload
/// (`copilot_tokens` keyed by `<host>:<login>`).
fn copilot_token_from_config(credentials: &serde_json::Value) -> Option<String> {
    // Copilot CLI 1.0.40's `copilotTokens` / `lastLoggedInUser` (and
    // 1.0.21's spelling), `github.com` logins only.
    if let Some(token) = crate::copilot_login::config_token(credentials) {
        return Some(token);
    }
    let tokens = credentials.get("copilot_tokens")?.as_object()?;

    if let Some(login) = credentials.get("last_logged_in_user").and_then(|value| value.as_str()) {
        let key = format!("https://github.com:{login}");
        if let Some(token) = tokens
            .get(&key)
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|token| !token.is_empty())
        {
            return Some(token.to_string());
        }
    }

    if let Some(user) = credentials.get("last_logged_in_user").and_then(|value| value.as_object()) {
        if let Some(login) = user.get("login").and_then(|value| value.as_str()) {
            let host = user
                .get("host")
                .and_then(|value| value.as_str())
                .unwrap_or("https://github.com");
            let key = format!("{host}:{login}");
            if let Some(token) = tokens
                .get(&key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                return Some(token.to_string());
            }
        }
    }

    if let Some(token) = credentials
        .get("logged_in_users")
        .and_then(|value| value.as_array())
        .into_iter()
        .flatten()
        .filter_map(|user| user.as_object())
        .find_map(|user| {
            let login = user.get("login").and_then(|value| value.as_str())?;
            let host = user
                .get("host")
                .and_then(|value| value.as_str())
                .unwrap_or("https://github.com");
            let key = format!("{host}:{login}");
            tokens
                .get(&key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|token| !token.is_empty())
                .map(str::to_string)
        })
    {
        return Some(token);
    }

    tokens
        .values()
        .filter_map(|value| value.as_str())
        .map(str::trim)
        .find(|token| !token.is_empty())
        .map(str::to_string)
}

/// The provider a Goose payload names (`GOOSE_PROVIDER` / `provider`).
fn goose_provider_hint(credentials: &serde_json::Value) -> Option<ProviderKind> {
    let provider = json_string_at(credentials, &["GOOSE_PROVIDER"])
        .or_else(|| json_string_at(credentials, &["provider"]))
        .or_else(|| json_string_at(credentials, &["PROVIDER"]))?;

    match provider.to_ascii_lowercase().as_str() {
        "openai" => Some(ProviderKind::OpenAi),
        "anthropic" | "claude" => Some(ProviderKind::Anthropic),
        "google" | "gemini" => Some(ProviderKind::Google),
        "openrouter" => Some(ProviderKind::OpenRouter),
        _ => None,
    }
}

/// The `CLAUDE_CODE_OAUTH_TOKEN` of a setup-token account payload
/// ([`crate::setup_token_credential_json`]), if this is one.
pub fn claude_setup_token(credentials: &serde_json::Value) -> Option<String> {
    json_string_at(credentials, &[crate::login_driver::CLAUDE_SETUP_TOKEN_ENV])
}

/// The non-empty, trimmed string at `path` in `credentials`.
pub fn json_string_at(credentials: &serde_json::Value, path: &[&str]) -> Option<String> {
    let mut value = credentials;
    for segment in path {
        value = value.get(*segment)?;
    }

    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    //! `provider_headers_match_legacy_ah_cli_mapping` compares the shared
    //! mapping with a verbatim copy of the `ah-cli` code it replaced
    //! (`AgentStartArgs::proxy_headers_for_credential` and the per-agent
    //! `*_proxy_credential_info` helpers in `crates/ah-cli/src/agent/start.rs`
    //! as of the remote-proxy M1 commit). Only the type names of the copy are
    //! prefixed with `Legacy` and `Self::` calls became free functions; the
    //! bodies are unchanged. No mocks: both sides run on the same fake
    //! payloads.

    use super::*;
    use serde_json::json;

    // -- Verbatim legacy copy (types renamed) --------------------------------

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum LegacyProxyProviderKind {
        OpenAi,
        Anthropic,
        Google,
        GitHub,
        Cursor,
        OpenRouter,
    }

    impl LegacyProxyProviderKind {
        fn name(self) -> &'static str {
            match self {
                Self::OpenAi => "openai",
                Self::Anthropic => "anthropic",
                Self::Google => "google",
                Self::GitHub => "github",
                Self::Cursor => "cursor",
                Self::OpenRouter => "openrouter",
            }
        }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum LegacyAuthMode {
        ApiKey,
        OAuthSubscription,
        BearerToken,
    }

    #[derive(Debug, Clone)]
    struct LegacyCredentialInfo {
        token: String,
        auth_mode: LegacyAuthMode,
        chatgpt_account_id: Option<String>,
    }

    impl LegacyCredentialInfo {
        fn api_key(token: impl Into<String>) -> Self {
            Self {
                token: token.into(),
                auth_mode: LegacyAuthMode::ApiKey,
                chatgpt_account_id: None,
            }
        }
        fn oauth_subscription(token: impl Into<String>) -> Self {
            Self {
                token: token.into(),
                auth_mode: LegacyAuthMode::OAuthSubscription,
                chatgpt_account_id: None,
            }
        }
        fn bearer_token(token: impl Into<String>) -> Self {
            Self {
                token: token.into(),
                auth_mode: LegacyAuthMode::BearerToken,
                chatgpt_account_id: None,
            }
        }
        fn with_chatgpt_account_id(mut self, account_id: impl Into<String>) -> Self {
            self.chatgpt_account_id = Some(account_id.into());
            self
        }
        fn is_oauth(&self) -> bool {
            self.auth_mode == LegacyAuthMode::OAuthSubscription
        }
    }

    fn legacy_proxy_credential_from_stored_credentials(
        agent_software: AgentSoftware,
        credentials: &serde_json::Value,
    ) -> Option<(LegacyProxyProviderKind, LegacyCredentialInfo)> {
        match agent_software {
            AgentSoftware::Claude => legacy_claude_proxy_credential_info(credentials)
                .map(|credential| (LegacyProxyProviderKind::Anthropic, credential)),
            AgentSoftware::Codex => legacy_codex_proxy_credential_info(credentials)
                .map(|credential| (LegacyProxyProviderKind::OpenAi, credential)),
            AgentSoftware::Gemini => legacy_gemini_proxy_credential_info(credentials)
                .map(|credential| (LegacyProxyProviderKind::Google, credential)),
            AgentSoftware::Opencode => legacy_opencode_proxy_credential_info(credentials),
            AgentSoftware::Qwen => legacy_qwen_proxy_credential_info(credentials)
                .map(|credential| (LegacyProxyProviderKind::OpenAi, credential)),
            AgentSoftware::Goose => legacy_goose_proxy_credential_info(credentials),
            AgentSoftware::Grok => legacy_grok_proxy_credential_info(credentials)
                .map(|credential| (LegacyProxyProviderKind::OpenAi, credential)),
            AgentSoftware::AntiGravity => None,
            AgentSoftware::CursorCli | AgentSoftware::Cursor => {
                legacy_cursor_proxy_credential_info(credentials)
                    .map(|credential| (LegacyProxyProviderKind::Cursor, credential))
            }
            AgentSoftware::Copilot => legacy_copilot_proxy_credential_info(credentials)
                .map(|credential| (LegacyProxyProviderKind::GitHub, credential)),
            _ => None,
        }
    }

    fn legacy_claude_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<LegacyCredentialInfo> {
        if let Some(token) = legacy_json_string_at(credentials, &["claudeAiOauth", "accessToken"]) {
            return Some(LegacyCredentialInfo::oauth_subscription(token));
        }
        if let Some(token) = legacy_claude_setup_token(credentials) {
            return Some(LegacyCredentialInfo::oauth_subscription(token));
        }

        let token = legacy_json_string_at(credentials, &["api_key"])
            .or_else(|| legacy_json_string_at(credentials, &["apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["ANTHROPIC_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["primaryApiKey"]))?;

        if token.starts_with("sk-ant-oat01-") {
            Some(LegacyCredentialInfo::oauth_subscription(token))
        } else {
            Some(LegacyCredentialInfo::api_key(token))
        }
    }

    fn legacy_codex_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<LegacyCredentialInfo> {
        if let Some(api_key) = legacy_json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["apiKey"]))
        {
            return Some(LegacyCredentialInfo::api_key(api_key));
        }

        let auth_mode = legacy_json_string_at(credentials, &["auth_mode"]);
        let access_token = legacy_json_string_at(credentials, &["oauth", "access_token"])
            .or_else(|| legacy_json_string_at(credentials, &["tokens", "access_token"]))
            .or_else(|| legacy_json_string_at(credentials, &["access_token"]))
            .or_else(|| legacy_json_string_at(credentials, &["accessToken"]));

        let access_token = access_token?;

        if !auth_mode.as_deref().is_some_and(legacy_codex_auth_mode_is_chatgpt_subscription) {
            tracing::warn!(
                "Stored Codex OAuth credentials without a known ChatGPT auth_mode cannot be exchanged in the proxy; using subscription token directly"
            );
        }

        let mut credential = LegacyCredentialInfo::oauth_subscription(access_token);
        if let Some(account_id) = legacy_json_string_at(credentials, &["chatgpt_account_id"])
            .or_else(|| legacy_json_string_at(credentials, &["oauth", "chatgpt_account_id"]))
            .or_else(|| legacy_json_string_at(credentials, &["oauth", "account_id"]))
            .or_else(|| legacy_json_string_at(credentials, &["tokens", "chatgpt_account_id"]))
            .or_else(|| legacy_json_string_at(credentials, &["tokens", "account_id"]))
        {
            credential = credential.with_chatgpt_account_id(account_id);
        }
        Some(credential)
    }

    fn legacy_codex_auth_mode_is_chatgpt_subscription(auth_mode: &str) -> bool {
        matches!(
            auth_mode,
            "oauth_subscription" | "chatgpt" | "chatgptAuthTokens"
        )
    }

    fn legacy_gemini_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<LegacyCredentialInfo> {
        legacy_json_string_at(credentials, &["GEMINI_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["GOOGLE_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["apiKey"]))
            .map(LegacyCredentialInfo::api_key)
    }

    fn legacy_opencode_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<(LegacyProxyProviderKind, LegacyCredentialInfo)> {
        if let Some(key) = legacy_json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["openai", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["openai", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["openai", "key"]))
            .or_else(|| legacy_json_string_at(credentials, &["providers", "openai", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["providers", "openai", "key"]))
        {
            return Some((
                LegacyProxyProviderKind::OpenAi,
                LegacyCredentialInfo::api_key(key),
            ));
        }

        if let Some(key) = legacy_json_string_at(credentials, &["ANTHROPIC_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["anthropic", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["anthropic", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["anthropic", "key"]))
            .or_else(|| legacy_json_string_at(credentials, &["providers", "anthropic", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["providers", "anthropic", "key"]))
        {
            return Some((
                LegacyProxyProviderKind::Anthropic,
                LegacyCredentialInfo::api_key(key),
            ));
        }

        if let Some(key) = legacy_json_string_at(credentials, &["GOOGLE_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["GEMINI_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["google", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["google", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["google", "key"]))
            .or_else(|| legacy_json_string_at(credentials, &["gemini", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["gemini", "key"]))
            .or_else(|| legacy_json_string_at(credentials, &["providers", "google", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["providers", "google", "key"]))
        {
            return Some((
                LegacyProxyProviderKind::Google,
                LegacyCredentialInfo::api_key(key),
            ));
        }

        legacy_json_string_at(credentials, &["OPENCODE_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["apiKey"]))
            .map(|key| {
                (
                    LegacyProxyProviderKind::OpenAi,
                    LegacyCredentialInfo::api_key(key),
                )
            })
    }

    fn legacy_qwen_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<LegacyCredentialInfo> {
        legacy_json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["QWEN_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["security", "auth", "apiKey"]))
            .map(LegacyCredentialInfo::api_key)
    }

    fn legacy_goose_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<(LegacyProxyProviderKind, LegacyCredentialInfo)> {
        if let Some(key) = legacy_json_string_at(credentials, &["OPENAI_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["GOOSE_OPENAI_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["openai", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["openai", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["openai", "key"]))
        {
            return Some((
                LegacyProxyProviderKind::OpenAi,
                LegacyCredentialInfo::api_key(key),
            ));
        }

        if let Some(key) = legacy_json_string_at(credentials, &["ANTHROPIC_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["GOOSE_ANTHROPIC_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["anthropic", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["anthropic", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["anthropic", "key"]))
        {
            return Some((
                LegacyProxyProviderKind::Anthropic,
                LegacyCredentialInfo::api_key(key),
            ));
        }

        if let Some(key) = legacy_json_string_at(credentials, &["GOOGLE_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["GEMINI_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["GOOSE_GOOGLE_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["GOOSE_GEMINI_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["google", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["google", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["google", "key"]))
            .or_else(|| legacy_json_string_at(credentials, &["gemini", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["gemini", "key"]))
        {
            return Some((
                LegacyProxyProviderKind::Google,
                LegacyCredentialInfo::api_key(key),
            ));
        }

        if let Some(key) = legacy_json_string_at(credentials, &["OPENROUTER_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["GOOSE_OPENROUTER_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["openrouter", "api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["openrouter", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["openrouter", "key"]))
        {
            return Some((
                LegacyProxyProviderKind::OpenRouter,
                LegacyCredentialInfo::api_key(key),
            ));
        }

        let provider_kind =
            legacy_goose_provider_hint(credentials).unwrap_or(LegacyProxyProviderKind::OpenAi);
        legacy_json_string_at(credentials, &["GOOSE_PROVIDER__API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["apiKey"]))
            .map(|key| (provider_kind, LegacyCredentialInfo::api_key(key)))
    }

    fn legacy_grok_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<LegacyCredentialInfo> {
        if let Some(key) = legacy_json_string_at(credentials, &["XAI_API_KEY"])
            .or_else(|| legacy_json_string_at(credentials, &["GROK_CODE_XAI_API_KEY"]))
            .or_else(|| legacy_json_string_at(credentials, &["api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["apiKey"]))
        {
            return Some(LegacyCredentialInfo::api_key(key));
        }

        if let Some(token) = legacy_json_string_at(credentials, &["access_token"])
            .or_else(|| legacy_json_string_at(credentials, &["accessToken"]))
            .or_else(|| legacy_json_string_at(credentials, &["key"]))
        {
            return Some(LegacyCredentialInfo::oauth_subscription(token));
        }

        if let Some(entries) = credentials.as_object() {
            for entry in entries.values() {
                for field in ["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "api_key", "apiKey"] {
                    if let Some(key) = entry.get(field).and_then(|value| value.as_str()) {
                        if !key.trim().is_empty() {
                            return Some(LegacyCredentialInfo::api_key(key.to_string()));
                        }
                    }
                }

                for field in ["key", "access_token", "accessToken"] {
                    if let Some(token) = entry.get(field).and_then(|value| value.as_str()) {
                        if !token.trim().is_empty() {
                            return Some(LegacyCredentialInfo::oauth_subscription(
                                token.to_string(),
                            ));
                        }
                    }
                }
            }
        }

        None
    }

    fn legacy_cursor_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<LegacyCredentialInfo> {
        if let Some(token) = legacy_json_string_at(credentials, &["accessToken"])
            .or_else(|| legacy_json_string_at(credentials, &["access_token"]))
            .or_else(|| legacy_json_string_at(credentials, &["cursorAuth", "accessToken"]))
            .or_else(|| legacy_json_string_at(credentials, &["cursorAuth/accessToken"]))
            .or_else(|| legacy_json_string_at(credentials, &["CURSOR_ACCESS_TOKEN"]))
        {
            return Some(LegacyCredentialInfo::bearer_token(token));
        }

        legacy_json_string_at(credentials, &["apiKey"])
            .or_else(|| legacy_json_string_at(credentials, &["api_key"]))
            .or_else(|| legacy_json_string_at(credentials, &["cursorAuth", "apiKey"]))
            .or_else(|| legacy_json_string_at(credentials, &["cursorAuth/apiKey"]))
            .map(LegacyCredentialInfo::api_key)
    }

    fn legacy_copilot_proxy_credential_info(
        credentials: &serde_json::Value,
    ) -> Option<LegacyCredentialInfo> {
        legacy_json_string_at(credentials, &["oauth_token"])
            .or_else(|| legacy_json_string_at(credentials, &["access_token"]))
            .or_else(|| legacy_json_string_at(credentials, &["github_token"]))
            .or_else(|| legacy_json_string_at(credentials, &["GITHUB_TOKEN"]))
            .or_else(|| legacy_copilot_token_from_config(credentials))
            .map(LegacyCredentialInfo::bearer_token)
    }

    fn legacy_copilot_token_from_config(credentials: &serde_json::Value) -> Option<String> {
        let tokens = credentials.get("copilot_tokens")?.as_object()?;

        if let Some(login) = credentials.get("last_logged_in_user").and_then(|value| value.as_str())
        {
            let key = format!("https://github.com:{login}");
            if let Some(token) = tokens
                .get(&key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|token| !token.is_empty())
            {
                return Some(token.to_string());
            }
        }

        if let Some(user) =
            credentials.get("last_logged_in_user").and_then(|value| value.as_object())
        {
            if let Some(login) = user.get("login").and_then(|value| value.as_str()) {
                let host = user
                    .get("host")
                    .and_then(|value| value.as_str())
                    .unwrap_or("https://github.com");
                let key = format!("{host}:{login}");
                if let Some(token) = tokens
                    .get(&key)
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|token| !token.is_empty())
                {
                    return Some(token.to_string());
                }
            }
        }

        if let Some(token) = credentials
            .get("logged_in_users")
            .and_then(|value| value.as_array())
            .into_iter()
            .flatten()
            .filter_map(|user| user.as_object())
            .find_map(|user| {
                let login = user.get("login").and_then(|value| value.as_str())?;
                let host = user
                    .get("host")
                    .and_then(|value| value.as_str())
                    .unwrap_or("https://github.com");
                let key = format!("{host}:{login}");
                tokens
                    .get(&key)
                    .and_then(|value| value.as_str())
                    .map(str::trim)
                    .filter(|token| !token.is_empty())
                    .map(str::to_string)
            })
        {
            return Some(token);
        }

        tokens
            .values()
            .filter_map(|value| value.as_str())
            .map(str::trim)
            .find(|token| !token.is_empty())
            .map(str::to_string)
    }

    fn legacy_goose_provider_hint(
        credentials: &serde_json::Value,
    ) -> Option<LegacyProxyProviderKind> {
        let provider = legacy_json_string_at(credentials, &["GOOSE_PROVIDER"])
            .or_else(|| legacy_json_string_at(credentials, &["provider"]))
            .or_else(|| legacy_json_string_at(credentials, &["PROVIDER"]))?;

        match provider.to_ascii_lowercase().as_str() {
            "openai" => Some(LegacyProxyProviderKind::OpenAi),
            "anthropic" | "claude" => Some(LegacyProxyProviderKind::Anthropic),
            "google" | "gemini" => Some(LegacyProxyProviderKind::Google),
            "openrouter" => Some(LegacyProxyProviderKind::OpenRouter),
            _ => None,
        }
    }

    fn legacy_claude_setup_token(credentials: &serde_json::Value) -> Option<String> {
        legacy_json_string_at(credentials, &["CLAUDE_CODE_OAUTH_TOKEN"])
    }

    fn legacy_json_string_at(credentials: &serde_json::Value, path: &[&str]) -> Option<String> {
        let mut value = credentials;
        for segment in path {
            value = value.get(*segment)?;
        }

        value
            .as_str()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    }

    fn legacy_proxy_headers_for_credential(
        provider_name: &str,
        credential_info: &LegacyCredentialInfo,
    ) -> HashMap<String, String> {
        let mut headers = HashMap::new();

        match (provider_name, credential_info.auth_mode) {
            ("anthropic", LegacyAuthMode::ApiKey) => {
                headers.insert("x-api-key".to_string(), credential_info.token.clone());
            }
            ("google", LegacyAuthMode::ApiKey) => {
                headers.insert("x-goog-api-key".to_string(), credential_info.token.clone());
                headers.insert("x-api-key".to_string(), credential_info.token.clone());
            }
            _ => {
                headers.insert(
                    "authorization".to_string(),
                    format!("Bearer {}", credential_info.token),
                );
            }
        }

        if credential_info.is_oauth() {
            if let Some(account_id) = &credential_info.chatgpt_account_id {
                headers.insert("chatgpt-account-id".to_string(), account_id.clone());
            }
        }

        headers
    }

    // -- Cases ---------------------------------------------------------------

    /// One fake stored payload per credential shape each agent's mapping
    /// distinguishes. Every value is a throwaway test string.
    fn cases() -> Vec<(AgentSoftware, serde_json::Value)> {
        vec![
            (
                AgentSoftware::Claude,
                json!({"claudeAiOauth": {"accessToken": "sk-ant-oat01-fake-login", "refreshToken": "fake-refresh"}}),
            ),
            (
                AgentSoftware::Claude,
                json!({"CLAUDE_CODE_OAUTH_TOKEN": "sk-ant-oat01-fake-setup"}),
            ),
            (
                AgentSoftware::Claude,
                json!({"ANTHROPIC_API_KEY": "sk-ant-api03-fake-key"}),
            ),
            (
                AgentSoftware::Claude,
                json!({"api_key": "sk-ant-oat01-fake-oauth-as-key"}),
            ),
            (
                AgentSoftware::Claude,
                json!({"primaryApiKey": "  fake-primary  "}),
            ),
            (
                AgentSoftware::Codex,
                json!({"OPENAI_API_KEY": "sk-fake-openai"}),
            ),
            (
                AgentSoftware::Codex,
                json!({"auth_mode": "chatgpt", "tokens": {"access_token": "fake-access", "account_id": "fake-acct"}}),
            ),
            (
                AgentSoftware::Codex,
                json!({"oauth": {"access_token": "fake-access-2", "chatgpt_account_id": "fake-acct-2"}}),
            ),
            (
                AgentSoftware::Codex,
                json!({"access_token": "fake-access-3"}),
            ),
            (
                AgentSoftware::Gemini,
                json!({"GEMINI_API_KEY": "fake-gemini"}),
            ),
            (AgentSoftware::Gemini, json!({"apiKey": "fake-gemini-2"})),
            (
                AgentSoftware::Opencode,
                json!({"providers": {"anthropic": {"key": "fake-oc-anthropic"}}}),
            ),
            (
                AgentSoftware::Opencode,
                json!({"google": {"api_key": "fake-oc-google"}}),
            ),
            (
                AgentSoftware::Opencode,
                json!({"OPENCODE_API_KEY": "fake-oc-zen"}),
            ),
            (
                AgentSoftware::Opencode,
                json!({"openai": {"key": "fake-oc-openai"}}),
            ),
            (
                AgentSoftware::Qwen,
                json!({"security": {"auth": {"apiKey": "fake-qwen"}}}),
            ),
            (
                AgentSoftware::Goose,
                json!({"GOOSE_OPENROUTER_API_KEY": "fake-goose-or"}),
            ),
            (
                AgentSoftware::Goose,
                json!({"GOOSE_PROVIDER": "gemini", "api_key": "fake-goose-hint"}),
            ),
            (
                AgentSoftware::Goose,
                json!({"ANTHROPIC_API_KEY": "fake-goose-anthropic"}),
            ),
            (AgentSoftware::Grok, json!({"XAI_API_KEY": "xai-fake-key"})),
            (
                AgentSoftware::Grok,
                json!({"accessToken": "fake-grok-session"}),
            ),
            (
                AgentSoftware::Grok,
                json!({"entry-1": {"key": "fake-grok-entry"}}),
            ),
            (
                AgentSoftware::CursorCli,
                json!({"cursorAuth": {"accessToken": "fake-cursor-token"}}),
            ),
            (AgentSoftware::Cursor, json!({"apiKey": "fake-cursor-key"})),
            (
                AgentSoftware::Copilot,
                json!({"copilot_tokens": {"https://github.com:fakeuser": "fake-copilot"}, "last_logged_in_user": "fakeuser"}),
            ),
            (
                AgentSoftware::Copilot,
                json!({"GITHUB_TOKEN": "fake-gh-token"}),
            ),
        ]
    }

    fn header_names_for(provider: &str, auth_mode: AuthMode) -> Vec<&'static str> {
        let mut names = match (provider, auth_mode) {
            ("anthropic", AuthMode::ApiKey) => vec!["x-api-key"],
            ("google", AuthMode::ApiKey) => vec!["x-api-key", "x-goog-api-key"],
            _ => vec!["authorization"],
        };
        names.sort_unstable();
        names
    }

    #[test]
    fn provider_headers_match_legacy_ah_cli_mapping() {
        let cases = cases();
        assert!(cases.len() >= 20, "the case table covers every shape");
        let mut chatgpt_cases = 0;
        for (agent, payload) in &cases {
            let shared = credential_info_from_stored(*agent, payload)
                .unwrap_or_else(|| panic!("{agent:?} case maps to a credential"));
            let legacy = legacy_proxy_credential_from_stored_credentials(*agent, payload)
                .unwrap_or_else(|| panic!("{agent:?} case maps to a legacy credential"));
            assert_eq!(shared.0.name(), legacy.0.name(), "{agent:?} provider");
            assert_eq!(shared.1.token, legacy.1.token, "{agent:?} token");
            assert_eq!(
                format!("{:?}", shared.1.auth_mode),
                format!("{:?}", legacy.1.auth_mode),
                "{agent:?} auth mode"
            );
            assert_eq!(
                shared.1.chatgpt_account_id, legacy.1.chatgpt_account_id,
                "{agent:?} ChatGPT account id"
            );

            let headers = provider_headers(shared.0.name(), &shared.1);
            let legacy_headers = legacy_proxy_headers_for_credential(legacy.0.name(), &legacy.1);
            // Vacuity guard: every case presents a credential.
            assert!(!headers.is_empty(), "{agent:?} yields at least one header");
            assert_eq!(headers, legacy_headers, "{agent:?} headers");
            if headers.contains_key("chatgpt-account-id") {
                chatgpt_cases += 1;
            }

            // Negative control: the same credential presented to a different
            // provider family does not produce this case's header set.
            let other = if shared.0 == ProviderKind::Google {
                "anthropic"
            } else {
                "google"
            };
            if shared.1.auth_mode == AuthMode::ApiKey {
                let other_headers = provider_headers(other, &shared.1);
                let mut names: Vec<&str> = other_headers.keys().map(String::as_str).collect();
                names.sort_unstable();
                assert_ne!(
                    names,
                    header_names_for(shared.0.name(), shared.1.auth_mode),
                    "{agent:?}: a {other} credential must not carry the {} headers",
                    shared.0.name()
                );
            }
        }
        assert!(
            chatgpt_cases >= 2,
            "the Codex ChatGPT cases carry chatgpt-account-id"
        );

        // Agents without a proxy mapping stay unmapped on both sides.
        let agent = AgentSoftware::AntiGravity;
        assert!(credential_info_from_stored(agent, &json!({"api_key": "x"})).is_none());
        assert!(
            legacy_proxy_credential_from_stored_credentials(agent, &json!({"api_key": "x"}))
                .is_none()
        );
        // Amp is mapped for the remote proxy only (G6): its key or OAuth
        // access token goes to Amp's own API, which the local capture proxy
        // never served.
        let (provider, info) =
            credential_info_from_stored(AgentSoftware::Amp, &json!({"api_key": "sgamp_user_x"}))
                .expect("amp api key");
        assert_eq!(provider, ProviderKind::Amp);
        assert_eq!(
            provider_headers(provider.name(), &info)
                .get("authorization")
                .map(String::as_str),
            Some("Bearer sgamp_user_x")
        );
        // A self-hosted server's key is never presented on `ampcode.com`.
        assert!(
            credential_info_from_stored(
                AgentSoftware::Amp,
                &json!({
                    "auth_mode": "api-key",
                    "server_url": "https://amp.example.test/",
                    "api_key": "sgamp_user_x",
                })
            )
            .is_none()
        );
        assert!(
            credential_info_from_stored(
                AgentSoftware::Amp,
                &json!({
                    "auth_mode": "api-key",
                    "server_url": "https://ampcode.com",
                    "api_key": "sgamp_user_x",
                })
            )
            .is_some()
        );
        assert!(
            legacy_proxy_credential_from_stored_credentials(
                AgentSoftware::Amp,
                &json!({"api_key": "x"})
            )
            .is_none()
        );
    }

    #[test]
    fn credential_info_debug_redacts_secrets() {
        let info = CredentialInfo::oauth_subscription("sk-ant-oat01-secret-value")
            .with_chatgpt_account_id("acct-secret");
        let debug = format!("{info:?}");
        assert!(!debug.contains("secret-value"), "{debug}");
        assert!(!debug.contains("acct-secret"), "{debug}");
        assert!(debug.contains("OAuthSubscription"), "{debug}");
    }

    #[test]
    fn anthropic_oauth_prefix_is_the_classification_rule() {
        assert!(is_anthropic_oauth_token("sk-ant-oat01-abc"));
        assert!(!is_anthropic_oauth_token("sk-ant-api03-abc"));
        let (_, info) = credential_info_from_stored(
            AgentSoftware::Claude,
            &json!({"api_key": "sk-ant-oat01-x"}),
        )
        .expect("credential");
        assert_eq!(info.auth_mode, AuthMode::OAuthSubscription);
    }

    /// A refused OpenCode account is described by its kind, from member ids
    /// alone: a coding-plan key (what `ah accounts add kimi|zai|minimax`
    /// seals) by its plan, another unserved login by its provider id, an
    /// empty payload as holding nothing recognisable, and a served account as
    /// nothing to describe. No value of the payload ever appears.
    #[test]
    fn an_unserved_opencode_credential_is_described_by_kind_and_never_by_value() {
        let described =
            |payload: serde_json::Value| describe_unserved_opencode_credential(&payload);
        let plan = described(json!({"zai-coding-plan": {"type": "api", "key": "fake-secret-1"}}))
            .expect("unserved");
        assert!(
            plan.contains("coding-plan") && plan.contains("zai-coding-plan"),
            "{plan}"
        );
        let other = described(json!({"openrouter": {"type": "api", "key": "fake-secret-2"}}))
            .expect("unserved");
        assert!(other.contains("openrouter"), "{other}");
        assert!(described(json!({})).expect("unserved").contains("recognises"));
        // A member id that is not a plain provider id is not echoed.
        let odd =
            described(json!({"bad id\nwith newline": {"key": "fake-secret-3"}})).expect("unserved");
        assert!(!odd.contains("newline"), "{odd}");
        for text in [&plan, &other, &odd] {
            assert!(!text.contains("fake-secret"), "{text}");
        }
        assert_eq!(
            described(json!({"opencode": {"type": "api", "key": "fake-zen"}})),
            None
        );
    }

    /// OpenCode stores its own key as `auth.json` `opencode.key` (Zen) or
    /// `opencode-go.key` (Go), and its Copilot login as a `gho_` token
    /// (`specs/Remote-LLM-Proxy-Coverage.md` G5).
    #[test]
    fn opencode_auth_json_entries_are_read_as_opencode_stores_them() {
        for (payload, key) in [
            (
                json!({"opencode": {"type": "api", "key": "fake-zen"}}),
                "fake-zen",
            ),
            (
                json!({"opencode-go": {"type": "api", "key": "fake-go"}}),
                "fake-go",
            ),
            (json!({"OPENCODE_API_KEY": "fake-env"}), "fake-env"),
        ] {
            assert_eq!(opencode_own_key(&payload).as_deref(), Some(key));
            assert!(opencode_provider_key_info(&payload).is_none());
            let (provider, info) =
                credential_info_from_stored(AgentSoftware::Opencode, &payload).expect("mapped");
            assert_eq!(provider, ProviderKind::OpenAi);
            assert_eq!(info.token, key);
        }
        let copilot = json!({"github-copilot": {
            "type": "oauth", "refresh": "gho_fake", "access": "gho_fake", "expires": 0
        }});
        let (provider, info) = opencode_provider_key_info(&copilot).expect("copilot");
        assert_eq!(provider, ProviderKind::GitHub);
        assert_eq!(
            provider_headers(provider.name(), &info)
                .get("authorization")
                .map(String::as_str),
            Some("Bearer gho_fake")
        );
        let anthropic = json!({"anthropic": {"type": "api", "key": "fake-anthropic"}});
        assert_eq!(
            opencode_provider_key_info(&anthropic).map(|(provider, _)| provider),
            Some(ProviderKind::Anthropic)
        );
    }

    /// A coding-plan key is never presented through this mapping
    /// ([`CODING_PLAN_OPENCODE_MEMBERS`]). It is Anthropic-*compatible*, not
    /// Anthropic: filing one under [`ProviderKind::Anthropic`] would send a
    /// Moonshot or Z.ai key to `api.anthropic.com`.
    #[test]
    fn a_coding_plan_key_is_never_presented_as_another_provider() {
        for member in CODING_PLAN_OPENCODE_MEMBERS {
            let payload = json!({ *member: {"type": "api", "key": "fake-coding-plan"} });
            assert_eq!(
                opencode_provider_key_info(&payload),
                None,
                "{member} must not resolve to a provider"
            );
            assert_eq!(
                credential_info_from_stored(AgentSoftware::Opencode, &payload),
                None,
                "{member} must present no credential to the proxy"
            );
        }
    }
}
