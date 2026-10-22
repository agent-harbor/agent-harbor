// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Custom LLM providers: self-hosted models in the routing vocabulary (SDS7,
//! `SDS-AREQ3`; `specs/Sensitive-Data-Sources.md` § "Configuration" and § "as
//! implemented (SDS7)").
//!
//! ```toml
//! [llm-providers.home-llm]            # a self-hosted model is a custom provider
//! base-url = "http://inference.local:18081/v1"
//! api = "openai-compatible"
//! ```
//!
//! A custom provider is named `custom:<id>` wherever the routing vocabulary
//! names a provider (`[repo.llm-policy] allowed-providers`,
//! `[data-sources.<source>] allowed-providers`) and, because a URL has no
//! accounts of its own, also as its own single account (`allowed-accounts =
//! ["custom:home-llm"]`). [`UpstreamLlmProvider`] stays the closed set of
//! hosted providers an account resolves to from its agent software; a custom
//! provider is the open extension next to it ([`ProviderToken`]).
//!
//! Only a layer that may widen a data-source key defines one
//! ([`data_source_layer_may_widen`]: the user's, the organization's, the
//! system's, the environment's and the command line's, never a repository or
//! workspace layer): a provider a repository defined would be an endpoint
//! chosen by the repository. A definition from another layer is ignored and
//! reported.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::llm_policy::UpstreamLlmProvider;
use crate::policy_floor::{ConfigScopeTier, ScopeRef, data_source_layer_may_widen};

/// The prefix of a custom provider token (`custom:home-llm`).
pub const CUSTOM_PROVIDER_PREFIX: &str = "custom:";

/// The longest accepted custom provider id.
pub const MAX_CUSTOM_PROVIDER_ID_LEN: usize = 64;

/// The wire protocol a custom provider speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum CustomLlmProviderApi {
    /// The OpenAI chat-completions / responses API.
    OpenaiCompatible,
    /// The Anthropic messages API.
    AnthropicCompatible,
}

/// `[llm-providers.<id>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CustomLlmProviderConfig {
    /// The LLM API's base URL (`http://` or `https://`, no credentials, query
    /// or fragment).
    pub base_url: String,
    /// The protocol it speaks.
    pub api: CustomLlmProviderApi,
}

/// A provider as the routing vocabulary names it: one of the hosted providers,
/// or a custom one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProviderToken {
    /// A hosted provider (`anthropic`).
    Known(UpstreamLlmProvider),
    /// `custom:<id>`.
    Custom(String),
}

impl ProviderToken {
    /// Parse a provider token: a hosted provider id (trimmed, ASCII
    /// case-insensitive) or `custom:<id>`.
    ///
    /// # Errors
    ///
    /// An unknown provider, or a custom id that is not valid
    /// ([`validate_custom_provider_id`]).
    pub fn parse(raw: &str) -> Result<Self, String> {
        let token = raw.trim().to_ascii_lowercase();
        if let Some(id) = token.strip_prefix(CUSTOM_PROVIDER_PREFIX) {
            validate_custom_provider_id(id)?;
            return Ok(Self::Custom(id.to_string()));
        }
        UpstreamLlmProvider::from_id(&token).map(Self::Known).ok_or_else(|| {
            format!(
                "unknown LLM provider {raw:?}: the providers are {} and custom:<id>",
                UpstreamLlmProvider::ALL.iter().map(|p| p.id()).collect::<Vec<_>>().join(", ")
            )
        })
    }

    /// The canonical spelling (`anthropic`, `custom:home-llm`).
    pub fn id(&self) -> String {
        match self {
            Self::Known(provider) => provider.id().to_string(),
            Self::Custom(id) => format!("{CUSTOM_PROVIDER_PREFIX}{id}"),
        }
    }
}

impl fmt::Display for ProviderToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id())
    }
}

/// Whether `id` may name a custom provider: 1 to
/// [`MAX_CUSTOM_PROVIDER_ID_LEN`] lowercase letters, digits and `-`, starting
/// with a letter or digit, and not a hosted provider's id (which would make
/// `custom:anthropic` read as Anthropic in a diagnostic).
///
/// # Errors
///
/// When it may not, naming the rule.
pub fn validate_custom_provider_id(id: &str) -> Result<(), String> {
    let valid = !id.is_empty()
        && id.len() <= MAX_CUSTOM_PROVIDER_ID_LEN
        && id.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !valid {
        return Err(format!(
            "{id:?} is not a custom provider id (1 to {MAX_CUSTOM_PROVIDER_ID_LEN} lowercase \
             letters, digits and `-`)"
        ));
    }
    if UpstreamLlmProvider::from_id(id).is_some() {
        return Err(format!(
            "{id:?} is a hosted provider's id; a custom provider needs another name"
        ));
    }
    Ok(())
}

/// Validate a custom provider's base URL: `http://` or `https://`, a host, and
/// no user information, query or fragment, so no credential can be written
/// into the routing vocabulary.
///
/// The errors never repeat the URL: a rejected URL is exactly the one that
/// may carry a key (`?api_key=…`, `user:key@host`), and these errors are
/// logged.
///
/// # Errors
///
/// When the URL breaks one of those rules.
pub fn validate_custom_provider_base_url(raw: &str) -> Result<(), String> {
    let rest = raw
        .strip_prefix("https://")
        .or_else(|| raw.strip_prefix("http://"))
        .ok_or_else(|| {
            "a custom provider's base-url must start with http:// or https://".to_string()
        })?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() {
        return Err("a custom provider's base-url has no host".to_string());
    }
    if authority.contains('@') {
        return Err(
            "a custom provider's base-url must not carry credentials; keep the key in the \
             credential store"
                .to_string(),
        );
    }
    if raw.contains(['?', '#']) {
        return Err(
            "a custom provider's base-url must not contain a query or a fragment; keep any key \
             in the credential store"
                .to_string(),
        );
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(
            "a custom provider's base-url must not contain whitespace or control characters"
                .to_string(),
        );
    }
    Ok(())
}

/// The custom providers the configuration defines.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomLlmProviders {
    providers: BTreeMap<String, CustomLlmProviderConfig>,
    ignored: Vec<String>,
}

impl CustomLlmProviders {
    /// Resolve `[llm-providers]` from configuration layers, lowest precedence
    /// first. A higher layer replaces a provider of the same id; a layer that
    /// may not widen ([`data_source_layer_may_widen`]) defines nothing.
    ///
    /// # Errors
    ///
    /// When an `[llm-providers]` table is malformed: an unknown key, an
    /// invalid id or API, or a base URL that breaks
    /// [`validate_custom_provider_base_url`]. The error names the layer.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        let mut resolved = Self::default();
        for (tag, tier, document) in layers {
            let Some(section) = document.get("llm-providers").filter(|v| !v.is_null()) else {
                continue;
            };
            let providers: BTreeMap<String, CustomLlmProviderConfig> =
                serde_json::from_value(section.clone())
                    .map_err(|e| format!("{tag}: invalid [llm-providers] section: {e}"))?;
            for (id, config) in providers {
                validate_custom_provider_id(&id)
                    .map_err(|e| format!("{tag}: [llm-providers.{id}]: {e}"))?;
                validate_custom_provider_base_url(&config.base_url)
                    .map_err(|e| format!("{tag}: llm-providers.{id}.base-url: {e}"))?;
                if !data_source_layer_may_widen(&ScopeRef::new(tag, tier)) {
                    resolved.ignored.push(format!(
                        "{tag}: [llm-providers.{id}] may not be defined by a repository or \
                         workspace layer and was ignored"
                    ));
                    continue;
                }
                resolved.providers.insert(id, config);
            }
        }
        Ok(resolved)
    }

    /// The provider `id` names, when defined.
    pub fn get(&self, id: &str) -> Option<&CustomLlmProviderConfig> {
        self.providers.get(id)
    }

    /// The defined ids, sorted.
    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.providers.keys().map(String::as_str)
    }

    /// Definitions a layer was not allowed to make.
    pub fn ignored(&self) -> &[String] {
        &self.ignored
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn provider_tokens_parse_hosted_and_custom_providers() {
        assert_eq!(
            ProviderToken::parse(" Anthropic ").unwrap(),
            ProviderToken::Known(UpstreamLlmProvider::Anthropic)
        );
        let custom = ProviderToken::parse("custom:home-llm").unwrap();
        assert_eq!(custom, ProviderToken::Custom("home-llm".into()));
        assert_eq!(custom.id(), "custom:home-llm");
        for bad in [
            "antropic",
            "custom:",
            "custom:Home LLM",
            "custom:-x",
            "custom:openai",
            "custom:a/b",
        ] {
            assert!(ProviderToken::parse(bad).is_err(), "{bad}");
        }
        assert!(validate_custom_provider_id(&"a".repeat(MAX_CUSTOM_PROVIDER_ID_LEN + 1)).is_err());
    }

    #[test]
    fn base_urls_carry_no_credentials() {
        assert!(validate_custom_provider_base_url("http://inference.local:18081/v1").is_ok());
        assert!(validate_custom_provider_base_url("https://llm.example.test").is_ok());
        for bad in [
            "ftp://llm.example.test",
            "https://",
            "https://user:pass@llm.example.test/v1",
            "https://llm.example.test/v1?key=fixture",
            "https://llm.example.test/v1#frag",
            "https://llm.example.test/ v1",
        ] {
            let error = validate_custom_provider_base_url(bad).expect_err(bad);
            // The error is logged, and a rejected URL may carry a key.
            assert!(!error.contains("llm.example.test"), "{error}");
            assert!(
                !error.contains("fixture") && !error.contains("pass"),
                "{error}"
            );
        }
    }

    #[test]
    fn only_the_users_own_layers_define_custom_providers() {
        let definition = json!({"llm-providers": {"home-llm": {
            "base-url": "http://inference.local:18081/v1",
            "api": "openai-compatible"
        }}});
        let user =
            CustomLlmProviders::from_layers([("user", ConfigScopeTier::Configured, &definition)])
                .unwrap();
        assert_eq!(
            user.get("home-llm").map(|p| p.api),
            Some(CustomLlmProviderApi::OpenaiCompatible)
        );
        assert_eq!(user.ids().collect::<Vec<_>>(), vec!["home-llm"]);
        for (tag, tier) in [
            ("repo", ConfigScopeTier::Untrusted),
            ("db-repo", ConfigScopeTier::Configured),
        ] {
            let repo = CustomLlmProviders::from_layers([(tag, tier, &definition)]).unwrap();
            assert!(repo.get("home-llm").is_none(), "{tag}");
            assert_eq!(repo.ignored().len(), 1, "{tag}");
        }
        for bad in [
            json!({"llm-providers": {"home-llm": {"base-url": "http://x", "api": "grpc"}}}),
            json!({"llm-providers": {"Home": {"base-url": "http://x", "api": "openai-compatible"}}}),
            json!({"llm-providers": {"h": {"base-url": "http://k@x", "api": "openai-compatible"}}}),
            json!({"llm-providers": {"h": {"base-url": "http://x", "api": "openai-compatible", "key": "v"}}}),
        ] {
            assert!(
                CustomLlmProviders::from_layers([("user", ConfigScopeTier::Configured, &bad)])
                    .is_err(),
                "{bad}"
            );
        }
    }
}
