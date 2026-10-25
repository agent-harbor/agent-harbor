// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! API-key accounts bound to one provider endpoint: Goose's and Qwen Code's
//! (`specs/Remote-LLM-Proxy-Goose-Qwen-Copilot.md`, decisions Q53 and Q54;
//! `specs/Remote-LLM-Proxy-Coverage.md` G9).
//!
//! Both agents can talk to several providers with one API key each, and the
//! key alone does not say where it belongs: an OpenAI-compatible key of
//! Alibaba Model Studio (DashScope) and one of OpenAI look alike. So an
//! account of these agents stores the key **with its endpoint**, and the
//! remote LLM proxy presents it on that endpoint's host only:
//!
//! - **Goose** ([`GooseKey`]): `{"GOOSE_PROVIDER": "<provider>",
//!   "<PROVIDER>_API_KEY": "<key>", "GOOSE_MODEL"?: "<model>"}` for one of
//!   Goose's API-key providers ([`GooseProvider`]: OpenAI, Anthropic,
//!   Google, xAI, OpenRouter), each on its default host. Goose 1.50.1 reads
//!   the key from `<PROVIDER>_API_KEY` (environment first, then its secret
//!   store) and the host from `<PROVIDER>_HOST`
//!   (`crates/goose/src/providers/*_def.rs` at tag `v1.50.1`).
//! - **Qwen Code** ([`QwenKey`]): `{"OPENAI_API_KEY": "<key>",
//!   "OPENAI_BASE_URL": "<one of QWEN_ENDPOINTS>", "OPENAI_MODEL"?: "<model>"}`.
//!   Qwen Code 0.23.4 in its `openai` auth type sends the key as
//!   `Authorization: Bearer` to the base URL; without a base URL it uses
//!   DashScope's ([`QWEN_DEFAULT_BASE_URL`]).
//!
//! The device's agent runs with the remote-mode placeholder as its key and
//! is pointed at the account's provider or endpoint by the account's
//! placeholder descriptor
//! ([`crate::held_placeholder::PlaceholderDescriptor::GooseKey`],
//! [`crate::held_placeholder::PlaceholderDescriptor::QwenKey`]).
//!
//! Nothing here logs or formats a key: [`GooseKey`] and [`QwenKey`] redact
//! it in `Debug`.

use serde_json::{Value, json};

use crate::provider_headers::{ProviderKind, json_string_at};

/// The Goose setting naming its provider.
pub const GOOSE_PROVIDER_KEY: &str = "GOOSE_PROVIDER";
/// The Goose setting naming its model.
pub const GOOSE_MODEL_KEY: &str = "GOOSE_MODEL";

/// One of Goose's API-key providers the remote LLM proxy serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GooseProvider {
    /// `openai`: `OPENAI_API_KEY`, `Authorization: Bearer` on
    /// `api.openai.com`.
    OpenAi,
    /// `anthropic`: `ANTHROPIC_API_KEY`, `x-api-key` on `api.anthropic.com`.
    Anthropic,
    /// `google`: `GOOGLE_API_KEY`, `x-goog-api-key` on the Gemini API.
    Google,
    /// `xai`: `XAI_API_KEY`, `Authorization: Bearer` on `api.x.ai`.
    Xai,
    /// `openrouter`: `OPENROUTER_API_KEY`, `Authorization: Bearer` on
    /// `openrouter.ai`.
    OpenRouter,
}

impl GooseProvider {
    /// Every served provider, in the order an unlabelled payload is read.
    pub const ALL: [Self; 5] = [
        Self::OpenAi,
        Self::Anthropic,
        Self::Google,
        Self::Xai,
        Self::OpenRouter,
    ];

    /// Goose's name of the provider (`GOOSE_PROVIDER`, `--provider`).
    pub fn id(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
            Self::Xai => "xai",
            Self::OpenRouter => "openrouter",
        }
    }

    /// The provider Goose calls `id`, when it is served.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.id().eq_ignore_ascii_case(id.trim()))
    }

    /// The variable (and secret-store key) Goose reads the key from.
    pub fn key_env(self) -> &'static str {
        match self {
            Self::OpenAi => "OPENAI_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Google => "GOOGLE_API_KEY",
            Self::Xai => "XAI_API_KEY",
            Self::OpenRouter => "OPENROUTER_API_KEY",
        }
    }

    /// The variable Goose reads the provider's host from, and the default
    /// value (Goose's own). A remote-mode launch sets it to the default, so
    /// a host the device's Goose configuration names cannot take the
    /// session around the proxy.
    pub fn host_env(self) -> (&'static str, &'static str) {
        match self {
            Self::OpenAi => ("OPENAI_HOST", "https://api.openai.com"),
            Self::Anthropic => ("ANTHROPIC_HOST", "https://api.anthropic.com"),
            Self::Google => ("GOOGLE_HOST", "https://generativelanguage.googleapis.com"),
            Self::Xai => ("XAI_HOST", "https://api.x.ai/v1"),
            Self::OpenRouter => ("OPENROUTER_HOST", "https://openrouter.ai"),
        }
    }

    /// The host the key is presented to.
    pub fn host(self) -> &'static str {
        match self {
            Self::OpenAi => "api.openai.com",
            Self::Anthropic => "api.anthropic.com",
            Self::Google => "generativelanguage.googleapis.com",
            Self::Xai => "api.x.ai",
            Self::OpenRouter => ah_domain_types::REMOTE_PROXY_OPENROUTER_HOST,
        }
    }

    /// The header shape the key is presented in
    /// ([`crate::provider_headers::provider_headers`]): `x-api-key` for
    /// Anthropic, `x-goog-api-key` for Google, `Authorization: Bearer`
    /// otherwise.
    pub fn header_provider(self) -> ProviderKind {
        match self {
            Self::OpenAi | Self::Xai => ProviderKind::OpenAi,
            Self::Anthropic => ProviderKind::Anthropic,
            Self::Google => ProviderKind::Google,
            Self::OpenRouter => ProviderKind::OpenRouter,
        }
    }
}

/// Every variable a Goose provider's host is read from
/// ([`GooseProvider::host_env`]), plus OpenAI's alternative base URL and
/// path variables, which a remote-mode launch overrides or removes.
pub const GOOSE_HOST_ENVS: [&str; 5] = [
    "OPENAI_HOST",
    "ANTHROPIC_HOST",
    "GOOGLE_HOST",
    "XAI_HOST",
    "OPENROUTER_HOST",
];

/// A Goose API-key account. `Debug` redacts the key.
#[derive(Clone, PartialEq, Eq)]
pub struct GooseKey {
    /// The provider the key belongs to.
    pub provider: GooseProvider,
    /// The key.
    pub key: String,
    /// The model recorded with the account, when one was.
    pub model: Option<String>,
}

impl std::fmt::Debug for GooseKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GooseKey")
            .field("provider", &self.provider)
            .field("key", &"<redacted>")
            .field("model", &self.model)
            .finish()
    }
}

impl GooseKey {
    /// The account payload `ah credentials add goose` / `import goose`
    /// store.
    pub fn payload(&self) -> Value {
        let mut payload = json!({
            GOOSE_PROVIDER_KEY: self.provider.id(),
            self.provider.key_env(): self.key,
        });
        if let Some(model) = &self.model {
            payload[GOOSE_MODEL_KEY] = Value::String(model.clone());
        }
        payload
    }
}

/// The Goose key a stored account payload holds: the key of the provider
/// it names (`GOOSE_PROVIDER`), else the first served provider's key found.
/// `None` when it holds no served key, or names a provider the proxy does
/// not serve (`databricks`, `ollama`, …).
pub fn goose_key(payload: &Value) -> Option<GooseKey> {
    let model = json_string_at(payload, &[GOOSE_MODEL_KEY]);
    let named = json_string_at(payload, &[GOOSE_PROVIDER_KEY]);
    let candidates: Vec<GooseProvider> = match named.as_deref() {
        Some(name) => vec![GooseProvider::from_id(name)?],
        None => GooseProvider::ALL.to_vec(),
    };
    candidates.into_iter().find_map(|provider| {
        json_string_at(payload, &[provider.key_env()]).map(|key| GooseKey {
            provider,
            key,
            model: model.clone(),
        })
    })
}

/// The base URL Qwen Code uses when none is configured: DashScope's
/// OpenAI-compatible endpoint (`DEFAULT_DASHSCOPE_BASE_URL` of Qwen Code
/// 0.23.4).
pub const QWEN_DEFAULT_BASE_URL: &str = "https://dashscope.aliyuncs.com/compatible-mode/v1";

/// The OpenAI-compatible base URLs a Qwen Code key is served on: DashScope's
/// Beijing (default), Singapore and US regions, the Qwen Coding Plan's two
/// endpoints, and OpenAI's API (Qwen Code 0.23.4's `DEFAULT_OPENAI_BASE_URL`).
/// A key is presented only on its endpoint's host.
pub const QWEN_ENDPOINTS: [&str; 6] = [
    QWEN_DEFAULT_BASE_URL,
    "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
    "https://dashscope-us.aliyuncs.com/compatible-mode/v1",
    "https://coding.dashscope.aliyuncs.com/v1",
    "https://coding-intl.dashscope.aliyuncs.com/v1",
    "https://api.openai.com/v1",
];

/// The served endpoint `base_url` names (compared without a trailing `/`,
/// the scheme and host case-insensitively), as its canonical spelling.
pub fn qwen_endpoint(base_url: &str) -> Option<&'static str> {
    let trimmed = base_url.trim().trim_end_matches('/');
    QWEN_ENDPOINTS.into_iter().find(|endpoint| {
        let (origin, path) = split_origin(endpoint);
        let (given_origin, given_path) = split_origin(trimmed);
        origin.eq_ignore_ascii_case(given_origin) && path == given_path
    })
}

/// `https://host` and the path of a URL without a query.
fn split_origin(url: &str) -> (&str, &str) {
    let after_scheme = url.find("://").map_or(0, |index| index + 3);
    match url[after_scheme..].find('/') {
        Some(index) => url.split_at(after_scheme + index),
        None => (url, ""),
    }
}

/// The host of a served Qwen endpoint.
pub fn qwen_endpoint_host(endpoint: &str) -> &str {
    let (origin, _) = split_origin(endpoint);
    origin.split_once("://").map_or(origin, |(_, host)| host)
}

/// The variable naming the base URL in a stored Qwen Code account.
pub const QWEN_BASE_URL_KEY: &str = "OPENAI_BASE_URL";
/// The variable naming the model in a stored Qwen Code account.
pub const QWEN_MODEL_KEY: &str = "OPENAI_MODEL";

/// A Qwen Code API-key account. `Debug` redacts the key.
#[derive(Clone, PartialEq, Eq)]
pub struct QwenKey {
    /// The key.
    pub key: String,
    /// The served endpoint ([`QWEN_ENDPOINTS`]).
    pub base_url: &'static str,
    /// The model recorded with the account, when one was.
    pub model: Option<String>,
}

impl std::fmt::Debug for QwenKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QwenKey")
            .field("key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .finish()
    }
}

impl QwenKey {
    /// The account payload `ah credentials add qwen` / `import qwen` store.
    pub fn payload(&self) -> Value {
        let mut payload = json!({
            "OPENAI_API_KEY": self.key,
            QWEN_BASE_URL_KEY: self.base_url,
        });
        if let Some(model) = &self.model {
            payload[QWEN_MODEL_KEY] = Value::String(model.clone());
        }
        payload
    }

    /// The host the key is presented to.
    pub fn host(&self) -> &'static str {
        let (origin, _) = split_origin(self.base_url);
        origin.split_once("://").map_or(origin, |(_, host)| host)
    }
}

/// Why a stored Qwen Code payload is not served.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QwenKeyError {
    /// The payload holds no API key (a Qwen OAuth login, for instance).
    #[error("the account holds no Qwen Code API key")]
    NoKey,
    /// The base URL is not one of [`QWEN_ENDPOINTS`].
    #[error(
        "the base URL {0:?} is not an endpoint the remote LLM proxy serves for Qwen Code (one of: \
         {endpoints})",
        endpoints = QWEN_ENDPOINTS.join(", ")
    )]
    UnservedEndpoint(String),
}

/// The Qwen Code key a stored account payload (or Qwen Code's
/// `settings.json` `security.auth` table) holds, with its endpoint: the
/// base URL it names, else [`QWEN_DEFAULT_BASE_URL`].
pub fn qwen_key(payload: &Value) -> Result<QwenKey, QwenKeyError> {
    let key = crate::provider_headers::qwen_credential_info(payload)
        .map(|info| info.token)
        .ok_or(QwenKeyError::NoKey)?;
    let named = json_string_at(payload, &[QWEN_BASE_URL_KEY])
        .or_else(|| json_string_at(payload, &["baseUrl"]))
        .or_else(|| json_string_at(payload, &["security", "auth", "baseUrl"]));
    let base_url = match named {
        Some(named) => qwen_endpoint(&named).ok_or(QwenKeyError::UnservedEndpoint(named))?,
        None => QWEN_DEFAULT_BASE_URL,
    };
    let model = json_string_at(payload, &[QWEN_MODEL_KEY])
        .or_else(|| json_string_at(payload, &["model", "name"]));
    Ok(QwenKey {
        key,
        base_url,
        model,
    })
}

/// Whether `model` can travel in a placeholder descriptor: 1-128 bytes of
/// `[A-Za-z0-9._:/@-]` (provider model ids such as `gpt-5.5`,
/// `claude-sonnet-4-5`, `anthropic/claude-sonnet-4.5`, `qwen3-coder-plus`).
pub fn is_model_id(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/@-".contains(&byte))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goose_keys_are_read_for_their_provider_only() {
        let payload = json!({
            "GOOSE_PROVIDER": "anthropic",
            "OPENAI_API_KEY": "fake-openai",
            "ANTHROPIC_API_KEY": "fake-anthropic",
            "GOOSE_MODEL": "claude-sonnet-4-5",
        });
        let key = goose_key(&payload).expect("anthropic key");
        assert_eq!(key.provider, GooseProvider::Anthropic);
        assert_eq!(key.key, "fake-anthropic");
        assert_eq!(key.model.as_deref(), Some("claude-sonnet-4-5"));
        assert!(!format!("{key:?}").contains("fake-anthropic"));
        assert_eq!(goose_key(&key.payload()), Some(key));

        // A named provider without its key, or one the proxy does not serve,
        // is not a served key, even when another provider's key is there.
        assert!(goose_key(&json!({"GOOSE_PROVIDER": "xai", "OPENAI_API_KEY": "k"})).is_none());
        assert!(
            goose_key(&json!({"GOOSE_PROVIDER": "databricks", "DATABRICKS_TOKEN": "k"})).is_none()
        );
        // Unlabelled: the first served provider's key.
        let bare = goose_key(&json!({"OPENROUTER_API_KEY": "fake-or"})).expect("openrouter");
        assert_eq!(bare.provider, GooseProvider::OpenRouter);
        assert_eq!(bare.provider.host(), "openrouter.ai");
        for provider in GooseProvider::ALL {
            assert_eq!(GooseProvider::from_id(provider.id()), Some(provider));
            assert!(GOOSE_HOST_ENVS.contains(&provider.host_env().0));
            assert!(provider.host_env().1.contains(provider.host()));
        }
    }

    #[test]
    fn qwen_keys_carry_a_served_endpoint() {
        let key = qwen_key(&json!({"OPENAI_API_KEY": "fake-qwen"})).expect("default endpoint");
        assert_eq!(key.base_url, QWEN_DEFAULT_BASE_URL);
        assert_eq!(key.host(), "dashscope.aliyuncs.com");
        assert!(!format!("{key:?}").contains("fake-qwen"));

        let coding = qwen_key(&json!({
            "OPENAI_API_KEY": "fake-qwen",
            "OPENAI_BASE_URL": "HTTPS://Coding-Intl.DashScope.aliyuncs.com/v1/",
            "OPENAI_MODEL": "qwen3-coder-plus",
        }))
        .expect("coding plan");
        assert_eq!(
            coding.base_url,
            "https://coding-intl.dashscope.aliyuncs.com/v1"
        );
        assert_eq!(coding.host(), "coding-intl.dashscope.aliyuncs.com");
        assert_eq!(qwen_key(&coding.payload()), Ok(coding));

        // Qwen Code's settings table.
        let settings = qwen_key(&json!({"security": {"auth": {
            "apiKey": "fake-qwen", "baseUrl": "https://api.openai.com/v1"
        }}}))
        .expect("settings");
        assert_eq!(settings.host(), "api.openai.com");

        assert_eq!(
            qwen_key(&json!({"OPENAI_API_KEY": "k", "OPENAI_BASE_URL": "https://example.com/v1"})),
            Err(QwenKeyError::UnservedEndpoint(
                "https://example.com/v1".into()
            ))
        );
        // A path that is not the endpoint's is another endpoint.
        assert!(qwen_endpoint("https://dashscope.aliyuncs.com/v1").is_none());
        assert_eq!(
            qwen_key(&json!({"access_token": "t", "refresh_token": "r"})),
            Err(QwenKeyError::NoKey)
        );
        for endpoint in QWEN_ENDPOINTS {
            let host = qwen_endpoint_host(endpoint);
            assert!(
                ah_domain_types::REMOTE_PROXY_DASHSCOPE_HOSTS.contains(&host)
                    || host == "api.openai.com",
                "{endpoint}"
            );
        }
    }

    #[test]
    fn model_ids_are_plain() {
        for model in [
            "gpt-5.5",
            "anthropic/claude-sonnet-4.5",
            "qwen3-coder-plus",
            "a:b@c",
        ] {
            assert!(is_model_id(model), "{model}");
        }
        for model in ["", "a b", "x\"y", "a\nb", &"m".repeat(129)] {
            assert!(!is_model_id(model), "{model:?}");
        }
    }
}
