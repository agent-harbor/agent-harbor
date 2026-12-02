// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[telemetry.otel]` — OpenTelemetry (OTLP) export configuration.
//!
//! These types describe the configuration table of
//! [OpenTelemetry-Observability-Export](../../../specs/OpenTelemetry-Observability-Export.md)
//! § "Turnkey Vendor Presets & Configuration". The exporter itself lives in the
//! `ah-otel` crate; this module only parses and **validates** the table.
//!
//! # Configuration keys
//!
//! ```toml
//! [telemetry.otel]
//! enabled = true
//! preset = "custom"                  # langfuse | datadog | grafana | honeycomb | custom
//! protocol = "otlp-http"             # otlp-http | otlp-grpc
//! endpoint = "http://127.0.0.1:4318"
//! headers_env = { "x-api-key" = "MY_COLLECTOR_KEY" }
//! service_name = "agent-harbor"
//! environment = "production"
//! include_prompts = false
//! max_queue_size = 4096
//! ```
//!
//! # Fail-closed secret handling
//!
//! An observability endpoint is a third-party egress channel, and this table
//! may be committed to a configuration file (a repository's
//! `.agents/config.toml` may set `enabled` and narrow content; the endpoint,
//! preset, protocol, routing keys and credential references are honoured only
//! from trusted layers — `crate::policy_floor::SecurityCriticalKey`'s
//! `telemetry.otel.*` keys, applied by `config_core::otel_floor`). Credentials
//! are therefore accepted **only as references** — the name of an environment
//! variable (`*_env`) or the path of a secret file (`*_file`) — and never as
//! inline values. [`OtelConfig::validate`] rejects, with an error naming the
//! offending key:
//!
//! - any inline credential key (`api_key`, `secret_key`, `headers`, …, or any
//!   unknown key ending in `_key`, `_token`, `_secret` or `_password`);
//! - an `endpoint` that carries URL user-info (`https://user:token@host`);
//! - any other unknown key (a misspelled `*_env` must not silently disable
//!   authentication).
//!
//! The table is still deserialized when it contains such keys, so that the
//! error can name the key and its replacement instead of serde's generic
//! "unknown field".

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// The `[telemetry]` table. Only the `otel` sub-table exists today.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TelemetryConfig {
    /// `[telemetry.otel]`: OTLP span and metric export.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub otel: Option<OtelConfig>,
}

impl TelemetryConfig {
    /// Validate every present sub-table. See [`OtelConfig::validate`].
    pub fn validate(&self) -> Result<(), OtelConfigError> {
        match &self.otel {
            Some(otel) => otel.validate(),
            None => Ok(()),
        }
    }
}

/// Turnkey vendor preset (spec § "Preset Behavior Matrix").
///
/// The preset selects the default protocol and endpoint. Its authentication
/// headers, environment-aware endpoints (`LANGFUSE_HOST`, `DD_SITE`) and
/// vendor attribute mappings are resolved by the exporter
/// (`ah_otel::vendor`).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, schemars::JsonSchema,
)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum OtelPreset {
    /// Langfuse OTLP ingestion.
    Langfuse,
    /// Datadog LLM Observability (local Agent or direct intake).
    Datadog,
    /// Grafana Tempo / Prometheus (local Alloy/Agent or Grafana Cloud).
    Grafana,
    /// Honeycomb.
    Honeycomb,
    /// A user-specified endpoint and protocol with no vendor aliases.
    #[default]
    Custom,
}

impl OtelPreset {
    /// The preset's default wire protocol.
    pub fn default_protocol(self) -> OtelProtocol {
        match self {
            OtelPreset::Grafana => OtelProtocol::OtlpGrpc,
            _ => OtelProtocol::OtlpHttp,
        }
    }

    /// The preset's canonical endpoint, when it has one. `custom` has none and
    /// requires an explicit `endpoint`. Environment-aware defaults
    /// (`LANGFUSE_HOST`, Datadog direct intake under `DD_SITE`) are applied by
    /// `ah_otel::vendor::resolve_preset`.
    pub fn default_endpoint(self) -> Option<&'static str> {
        match self {
            OtelPreset::Langfuse => Some("https://cloud.langfuse.com/api/public/otel"),
            OtelPreset::Datadog => Some("http://127.0.0.1:4318"),
            OtelPreset::Grafana => Some("http://127.0.0.1:4317"),
            OtelPreset::Honeycomb => Some("https://api.honeycomb.io"),
            OtelPreset::Custom => None,
        }
    }
}

/// OTLP transport (<https://opentelemetry.io/docs/specs/otlp/>).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "kebab-case")]
pub enum OtelProtocol {
    /// OTLP/HTTP with binary protobuf bodies (`/v1/traces`, `/v1/metrics`).
    OtlpHttp,
    /// OTLP/gRPC (`opentelemetry.proto.collector.*.v1` services).
    OtlpGrpc,
}

/// Default bounded queue capacity (spans).
pub const DEFAULT_MAX_QUEUE_SIZE: usize = 4096;
/// Default maximum spans per export request.
pub const DEFAULT_MAX_EXPORT_BATCH_SIZE: usize = 512;
/// Default delay between scheduled exports.
pub const DEFAULT_SCHEDULED_DELAY_MS: u64 = 2000;
/// Default per-request export timeout.
pub const DEFAULT_EXPORT_TIMEOUT_MS: u64 = 5000;

/// Keys that would carry a credential inline. Each has an `_env` / `_file`
/// reference form; `headers` has `headers_env`.
const INLINE_SECRET_KEYS: &[&str] = &[
    "api_key",
    "secret_key",
    "public_key",
    "headers",
    "token",
    "password",
    "authorization",
];

/// Suffixes that mark an unknown key as an inline credential.
const INLINE_SECRET_SUFFIXES: &[&str] = &["_key", "_token", "_secret", "_password"];

/// The `[telemetry.otel]` table.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize, schemars::JsonSchema)]
pub struct OtelConfig {
    /// Master switch. Export is opt-in (default `false`).
    #[serde(default)]
    pub enabled: bool,
    /// Turnkey preset (default `custom`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<OtelPreset>,
    /// Wire protocol; defaults to the preset's protocol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<OtelProtocol>,
    /// Collector base URL; defaults to the preset's canonical endpoint. For
    /// OTLP/HTTP the signal path (`/v1/traces`, `/v1/metrics`) is appended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,

    /// Environment variable holding the preset's public key (Langfuse).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_env: Option<String>,
    /// Secret file holding the preset's public key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_key_file: Option<String>,
    /// Environment variable holding the preset's secret key (Langfuse).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key_env: Option<String>,
    /// Secret file holding the preset's secret key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_key_file: Option<String>,
    /// Environment variable holding the preset's API key (Datadog, Honeycomb).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Secret file holding the preset's API key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_file: Option<String>,
    /// Tenant identifier (`grafana`): sent as `X-Scope-OrgID`, or as the
    /// user name of Grafana Cloud's Basic authentication when an API key is
    /// configured. Falls back to `GRAFANA_INSTANCE_ID`. Not a credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant_id: Option<String>,
    /// Honeycomb dataset (`honeycomb`): sent as `x-honeycomb-dataset`. Not a
    /// credential.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,
    /// Extra request headers: header name -> environment variable holding its
    /// value (the `custom` preset's authentication).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers_env: BTreeMap<String, String>,

    /// `service.name` resource attribute (default `agent-harbor`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_name: Option<String>,
    /// `deployment.environment.name` resource attribute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,

    /// Export shielded prompt/completion content events (default `false`).
    #[serde(default)]
    pub include_prompts: bool,
    /// Export shielded tool-call argument bodies (default `false`).
    #[serde(default)]
    pub include_tool_arguments: bool,
    /// Export shielded command argv (default `false`).
    #[serde(default)]
    pub include_command_args: bool,
    /// Export shielded command stdout/stderr (default `false`).
    #[serde(default)]
    pub include_command_output: bool,
    /// Hash credential account names before export (default `false`).
    #[serde(default)]
    pub hash_account_names: bool,

    /// Bounded queue capacity; the oldest span is dropped when full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_queue_size: Option<usize>,
    /// Maximum spans per export request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_export_batch_size: Option<usize>,
    /// Delay between scheduled exports, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_delay_ms: Option<u64>,
    /// Per-request export timeout, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export_timeout_ms: Option<u64>,

    /// Every key this type does not declare. Kept (rather than refused by
    /// serde) so [`Self::validate`] can name an inline secret and its
    /// reference form. A validated config always has this empty.
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schemars(skip)]
    pub unrecognized: BTreeMap<String, serde_json::Value>,
}

/// Why a `[telemetry.otel]` table was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OtelConfigError {
    /// A credential was written inline instead of referenced.
    InlineSecret {
        /// The offending key.
        key: String,
        /// What to write instead.
        replacement: String,
    },
    /// The endpoint URL carries user-info credentials.
    EndpointCredentials,
    /// A key the table does not define.
    UnknownKey(String),
    /// A value is out of range or malformed.
    Invalid {
        /// The offending key.
        key: String,
        /// Why it is invalid.
        reason: String,
    },
}

impl std::fmt::Display for OtelConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OtelConfigError::InlineSecret { key, replacement } => write!(
                f,
                "[telemetry.otel] `{key}` would hold a credential in plaintext; \
                 inline secrets are not allowed, reference it with {replacement}"
            ),
            OtelConfigError::EndpointCredentials => write!(
                f,
                "[telemetry.otel] `endpoint` must not carry user-info credentials \
                 (`scheme://user:secret@host`); use the *_env or *_file keys"
            ),
            OtelConfigError::UnknownKey(key) => {
                write!(f, "[telemetry.otel] unknown key `{key}`")
            }
            OtelConfigError::Invalid { key, reason } => {
                write!(f, "[telemetry.otel] invalid `{key}`: {reason}")
            }
        }
    }
}

impl std::error::Error for OtelConfigError {}

/// Whether `name` is a portable environment variable name
/// (`[A-Za-z_][A-Za-z0-9_]*`).
pub(crate) fn is_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c == '_' || c.is_ascii_alphabetic())
        && chars.all(|c| c == '_' || c.is_ascii_alphanumeric())
}

/// Whether `name` is a valid HTTP field name (RFC 9110 § 5.1 `token`).
fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

impl OtelConfig {
    /// The effective preset (default `custom`).
    pub fn effective_preset(&self) -> OtelPreset {
        self.preset.unwrap_or_default()
    }

    /// The effective protocol: explicit, else the preset's default.
    pub fn effective_protocol(&self) -> OtelProtocol {
        self.protocol.unwrap_or_else(|| self.effective_preset().default_protocol())
    }

    /// The effective endpoint: explicit, else the preset's canonical one.
    pub fn effective_endpoint(&self) -> Option<&str> {
        self.endpoint.as_deref().or_else(|| self.effective_preset().default_endpoint())
    }

    /// The effective `service.name`.
    pub fn effective_service_name(&self) -> &str {
        self.service_name.as_deref().unwrap_or("agent-harbor")
    }

    /// Effective queue capacity.
    pub fn effective_max_queue_size(&self) -> usize {
        self.max_queue_size.unwrap_or(DEFAULT_MAX_QUEUE_SIZE)
    }

    /// Effective export batch size.
    pub fn effective_max_export_batch_size(&self) -> usize {
        self.max_export_batch_size.unwrap_or(DEFAULT_MAX_EXPORT_BATCH_SIZE)
    }

    /// Effective scheduled delay in milliseconds.
    pub fn effective_scheduled_delay_ms(&self) -> u64 {
        self.scheduled_delay_ms.unwrap_or(DEFAULT_SCHEDULED_DELAY_MS)
    }

    /// Effective export timeout in milliseconds.
    pub fn effective_export_timeout_ms(&self) -> u64 {
        self.export_timeout_ms.unwrap_or(DEFAULT_EXPORT_TIMEOUT_MS)
    }

    /// Whether any content export is requested. A session that requests
    /// content is the one the fail-closed shield invariant applies to.
    pub fn requests_content(&self) -> bool {
        self.include_prompts
            || self.include_tool_arguments
            || self.include_command_args
            || self.include_command_output
    }

    /// Validate the table, failing closed.
    ///
    /// Runs regardless of `enabled`, so a committed config with an inline
    /// secret is refused even while export is switched off — the secret is in
    /// the repository either way.
    pub fn validate(&self) -> Result<(), OtelConfigError> {
        // An inline secret is reported ahead of any other unknown key: it is
        // the refusal the operator most needs to see.
        let is_inline_secret = |lower: &str| {
            INLINE_SECRET_KEYS.contains(&lower)
                || INLINE_SECRET_SUFFIXES.iter().any(|suffix| lower.ends_with(suffix))
        };
        if let Some(key) =
            self.unrecognized.keys().find(|key| is_inline_secret(&key.to_ascii_lowercase()))
        {
            let lower = key.to_ascii_lowercase();
            let replacement = if lower == "headers" || lower == "authorization" {
                "`headers_env` (header name -> environment variable)".to_string()
            } else {
                format!("`{lower}_env` or `{lower}_file`")
            };
            return Err(OtelConfigError::InlineSecret {
                key: key.clone(),
                replacement,
            });
        }
        if let Some(key) = self.unrecognized.keys().next() {
            return Err(OtelConfigError::UnknownKey(key.clone()));
        }

        if let Some(endpoint) = &self.endpoint {
            validate_endpoint(endpoint)?;
        }
        if self.enabled && self.effective_endpoint().is_none() {
            return Err(OtelConfigError::Invalid {
                key: "endpoint".into(),
                reason: "the `custom` preset requires an explicit endpoint".into(),
            });
        }

        for (key, value) in [
            ("public_key_env", &self.public_key_env),
            ("secret_key_env", &self.secret_key_env),
            ("api_key_env", &self.api_key_env),
        ] {
            if let Some(name) = value {
                if !is_env_var_name(name) {
                    return Err(OtelConfigError::Invalid {
                        key: key.into(),
                        reason: format!("`{name}` is not an environment variable name"),
                    });
                }
            }
        }
        for (key, value) in [
            ("public_key_file", &self.public_key_file),
            ("secret_key_file", &self.secret_key_file),
            ("api_key_file", &self.api_key_file),
        ] {
            if value.as_deref().is_some_and(|path| path.trim().is_empty()) {
                return Err(OtelConfigError::Invalid {
                    key: key.into(),
                    reason: "empty path".into(),
                });
            }
        }
        for (key, value) in [("tenant_id", &self.tenant_id), ("dataset", &self.dataset)] {
            if let Some(value) = value {
                // Sent verbatim as a header value: printable ASCII only, so a
                // value can never split or forge a header.
                if value.trim().is_empty() || !value.bytes().all(|b| (0x20..0x7f).contains(&b)) {
                    return Err(OtelConfigError::Invalid {
                        key: key.into(),
                        reason: "must be non-empty printable ASCII".into(),
                    });
                }
            }
        }
        if self.effective_preset() == OtelPreset::Langfuse
            && self.effective_protocol() == OtelProtocol::OtlpGrpc
        {
            // Langfuse ingests OTLP over HTTP only
            // (<https://langfuse.com/integrations/native/opentelemetry>).
            return Err(OtelConfigError::Invalid {
                key: "protocol".into(),
                reason: "the `langfuse` preset supports only `otlp-http`".into(),
            });
        }
        for (header, env) in &self.headers_env {
            if !is_header_name(header) {
                return Err(OtelConfigError::Invalid {
                    key: "headers_env".into(),
                    reason: format!("`{header}` is not an HTTP header name"),
                });
            }
            if !is_env_var_name(env) {
                return Err(OtelConfigError::Invalid {
                    key: "headers_env".into(),
                    reason: format!("`{env}` (for `{header}`) is not an environment variable name"),
                });
            }
        }

        let queue = self.effective_max_queue_size();
        let batch = self.effective_max_export_batch_size();
        if queue == 0 {
            return Err(OtelConfigError::Invalid {
                key: "max_queue_size".into(),
                reason: "must be at least 1".into(),
            });
        }
        if batch == 0 || batch > queue {
            return Err(OtelConfigError::Invalid {
                key: "max_export_batch_size".into(),
                reason: format!("must be between 1 and max_queue_size ({queue})"),
            });
        }
        if self.effective_scheduled_delay_ms() == 0 {
            return Err(OtelConfigError::Invalid {
                key: "scheduled_delay_ms".into(),
                reason: "must be greater than 0".into(),
            });
        }
        if self.effective_export_timeout_ms() == 0 {
            return Err(OtelConfigError::Invalid {
                key: "export_timeout_ms".into(),
                reason: "must be greater than 0".into(),
            });
        }
        Ok(())
    }
}

/// Refuse a non-HTTP(S) endpoint and any endpoint with URL user-info.
///
/// Parsed by hand to keep this crate free of a URL dependency: the authority
/// is the text between `://` and the next `/`, `?` or `#` (RFC 3986 § 3.2),
/// and user-info is present exactly when the authority contains `@`.
fn validate_endpoint(endpoint: &str) -> Result<(), OtelConfigError> {
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return Err(OtelConfigError::Invalid {
            key: "endpoint".into(),
            reason: "expected an absolute http:// or https:// URL".into(),
        });
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(OtelConfigError::Invalid {
            key: "endpoint".into(),
            reason: format!("unsupported scheme `{scheme}`; expected http or https"),
        });
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return Err(OtelConfigError::EndpointCredentials);
    }
    if authority.is_empty() {
        return Err(OtelConfigError::Invalid {
            key: "endpoint".into(),
            reason: "missing host".into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! No mocks: real TOML deserialization and validation.
    use super::*;

    fn parse(toml_text: &str) -> OtelConfig {
        let root: TelemetryConfig = toml::from_str(toml_text).expect("parses");
        root.otel.expect("otel table")
    }

    #[test]
    fn spec_example_parses_and_validates() {
        let config = parse(
            r#"
            [otel]
            enabled = true
            preset = "langfuse"
            protocol = "otlp-http"
            endpoint = "https://cloud.langfuse.com/api/public/otel"
            public_key_env = "LANGFUSE_PUBLIC_KEY"
            secret_key_env = "LANGFUSE_SECRET_KEY"
            service_name = "agent-harbor"
            environment = "production"
            include_prompts = false
            include_tool_arguments = false
            include_command_args = true
            hash_account_names = true
            max_queue_size = 4096
            max_export_batch_size = 512
            scheduled_delay_ms = 2000
            export_timeout_ms = 5000
            "#,
        );
        config.validate().unwrap();
        assert_eq!(config.effective_preset(), OtelPreset::Langfuse);
        assert_eq!(config.effective_protocol(), OtelProtocol::OtlpHttp);
        assert!(config.include_command_args && config.requests_content());
        assert_eq!(
            config.secret_key_env.as_deref(),
            Some("LANGFUSE_SECRET_KEY")
        );
    }

    #[test]
    fn defaults_are_metadata_only_and_preset_endpoints_resolve() {
        let config = parse("[otel]\nenabled = true\npreset = \"grafana\"");
        config.validate().unwrap();
        assert!(!config.requests_content());
        assert_eq!(config.effective_protocol(), OtelProtocol::OtlpGrpc);
        assert_eq!(config.effective_endpoint(), Some("http://127.0.0.1:4317"));
        assert_eq!(config.effective_max_queue_size(), DEFAULT_MAX_QUEUE_SIZE);
        assert_eq!(config.effective_service_name(), "agent-harbor");
    }

    #[test]
    fn inline_secrets_are_rejected_with_their_reference_form() {
        for (snippet, key) in [
            ("api_key = \"dd-123\"", "api_key"),
            ("secret_key = \"sk-lf-1\"", "secret_key"),
            ("collector_token = \"abc\"", "collector_token"),
            ("headers = { authorization = \"Bearer x\" }", "headers"),
        ] {
            let config = parse(&format!("[otel]\n{snippet}"));
            let error = config.validate().unwrap_err();
            assert!(
                matches!(&error, OtelConfigError::InlineSecret { key: k, .. } if k == key),
                "{snippet}: {error}"
            );
            assert!(error.to_string().contains("_env"), "{error}");
        }
    }

    #[test]
    fn endpoint_userinfo_unknown_keys_and_ranges_are_rejected() {
        let config = parse("[otel]\nendpoint = \"https://user:tok@collector.example/otel\"");
        assert_eq!(config.validate(), Err(OtelConfigError::EndpointCredentials));

        let config = parse("[otel]\nendpoint = \"ftp://collector\"");
        assert!(matches!(
            config.validate(),
            Err(OtelConfigError::Invalid { .. })
        ));

        let config = parse("[otel]\napi_key_envv = \"DD_API_KEY\"");
        assert_eq!(
            config.validate(),
            Err(OtelConfigError::UnknownKey("api_key_envv".into()))
        );

        let config = parse("[otel]\nenabled = true");
        assert!(
            matches!(config.validate(), Err(OtelConfigError::Invalid { key, .. }) if key == "endpoint")
        );

        let config = parse("[otel]\nmax_queue_size = 10\nmax_export_batch_size = 11");
        assert!(
            matches!(config.validate(), Err(OtelConfigError::Invalid { key, .. }) if key == "max_export_batch_size")
        );

        let config = parse("[otel]\nheaders_env = { \"x-key\" = \"not a var\" }");
        assert!(
            matches!(config.validate(), Err(OtelConfigError::Invalid { key, .. }) if key == "headers_env")
        );

        let config = parse("[otel]\napi_key_env = \"1BAD\"");
        assert!(config.validate().is_err());
    }

    #[test]
    fn vendor_keys_are_validated() {
        let config = parse("[otel]\npreset = \"grafana\"\ntenant_id = \"123456\"");
        config.validate().unwrap();
        let config = parse("[otel]\npreset = \"honeycomb\"\ndataset = \"line1\\nX-Evil: 1\"");
        assert!(
            matches!(config.validate(), Err(OtelConfigError::Invalid { key, .. }) if key == "dataset")
        );
        let config = parse("[otel]\npreset = \"langfuse\"\nprotocol = \"otlp-grpc\"");
        assert!(
            matches!(config.validate(), Err(OtelConfigError::Invalid { key, .. }) if key == "protocol")
        );
    }

    #[test]
    fn validated_config_round_trips_through_json() {
        let config = parse(
            "[otel]\nenabled = true\nendpoint = \"http://127.0.0.1:4318\"\nheaders_env = { \"x-api-key\" = \"KEY\" }",
        );
        config.validate().unwrap();
        let json = serde_json::to_string(&config).unwrap();
        let back: OtelConfig = serde_json::from_str(&json).unwrap();
        assert_eq!(back, config);
    }
}
