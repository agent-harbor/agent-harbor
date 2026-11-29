// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Turnkey vendor presets: endpoints, authentication headers and vendor
//! attribute mappings (OpenTelemetry export, milestone M4).
//!
//! Spec: `specs/OpenTelemetry-Observability-Export.md` § "Preset Behavior
//! Matrix". [`resolve_preset`] turns a validated `[telemetry.otel]` table into
//! the endpoint, protocol and request headers of its preset, reading every
//! credential from the environment or a secret file (never from the table);
//! [`VendorProfile`] holds the preset's span attribute mappings and whether
//! metric points carry `trace_id` exemplars. The emitter applies the mapping
//! **before** the scrubber runs, so a vendor alias is shielded exactly like
//! the attribute it copies.
//!
//! Vendor documentation the presets follow:
//!
//! - Langfuse OTLP ingestion — `POST <host>/api/public/otel/v1/traces`, HTTP
//!   only, `Authorization: Basic base64(public_key:secret_key)`, and the
//!   `langfuse.*` attribute namespace:
//!   <https://langfuse.com/integrations/native/opentelemetry>.
//! - Datadog OTLP ingestion — the Agent's OTLP receiver on `:4318` / `:4317`,
//!   or the agentless intake `https://otlp.<DD_SITE>` with the `dd-api-key`
//!   header: <https://docs.datadoghq.com/opentelemetry/setup/otlp_ingest/>
//!   and LLM Observability over OpenTelemetry:
//!   <https://docs.datadoghq.com/llm_observability/instrumentation/otel_instrumentation/>.
//! - Grafana — Alloy / the Agent on `:4317`, Grafana Cloud's OTLP gateway with
//!   `Authorization: Basic base64(instance_id:token)`, and multi-tenant
//!   Tempo/Mimir with `X-Scope-OrgID`:
//!   <https://grafana.com/docs/grafana-cloud/send-data/otlp/send-data-otlp/>
//!   and <https://grafana.com/docs/tempo/latest/operations/manage-advanced-systems/multitenancy/>;
//!   exemplars: <https://grafana.com/docs/grafana/latest/fundamentals/exemplars/>
//!   and the OTLP `Exemplar` message.
//! - Honeycomb — `https://api.honeycomb.io` with `x-honeycomb-team` and, for
//!   Honeycomb Classic, `x-honeycomb-dataset`:
//!   <https://docs.honeycomb.io/send-data/opentelemetry/>; BubbleUp:
//!   <https://docs.honeycomb.io/investigate/analyze/identify-outliers/>.

use std::path::Path;

use ah_config_types::telemetry::{OtelConfig, OtelPreset, OtelProtocol};
use base64::Engine as _;

use crate::pipeline::SettingsError;
use crate::shield::{ATTR_COMPLETION, ATTR_PROMPT, EVENT_CONTENT_COMPLETION, EVENT_CONTENT_PROMPT};
use crate::span::{Attribute, AttributeValue, SpanRecord};

/// Default environment variable of Langfuse's public key.
pub const LANGFUSE_PUBLIC_KEY_ENV: &str = "LANGFUSE_PUBLIC_KEY";
/// Default environment variable of Langfuse's secret key.
pub const LANGFUSE_SECRET_KEY_ENV: &str = "LANGFUSE_SECRET_KEY";
/// Environment variable naming a self-hosted Langfuse (`https://host`).
pub const LANGFUSE_HOST_ENV: &str = "LANGFUSE_HOST";
/// Default environment variable of Datadog's API key.
pub const DD_API_KEY_ENV: &str = "DD_API_KEY";
/// Environment variable naming the Datadog site (`datadoghq.eu`, …).
pub const DD_SITE_ENV: &str = "DD_SITE";
/// Environment variable of the Grafana Cloud instance / tenant id.
pub const GRAFANA_INSTANCE_ID_ENV: &str = "GRAFANA_INSTANCE_ID";
/// Default environment variable of Honeycomb's API key.
pub const HONEYCOMB_API_KEY_ENV: &str = "HONEYCOMB_API_KEY";

/// Langfuse: the session a trace belongs to (from `ah.campaign_id`).
pub const LANGFUSE_SESSION_ID: &str = "langfuse.session.id";
/// Langfuse: trace tags (from `ah.role` and `ah.milestone_id`).
pub const LANGFUSE_TRACE_TAGS: &str = "langfuse.trace.tags";
/// Langfuse: total cost in USD (from `ah.cost.usd`).
pub const LANGFUSE_COST_TOTAL: &str = "langfuse.cost.total";
/// Langfuse: a generation's input (the shielded prompt). Content.
pub const LANGFUSE_OBSERVATION_INPUT: &str = "langfuse.observation.input";
/// Langfuse: a generation's output (the pre-rehydration completion). Content.
pub const LANGFUSE_OBSERVATION_OUTPUT: &str = "langfuse.observation.output";
/// Datadog: the LLM Observability application (from `service_name`).
pub const DD_ML_APP: &str = "dd.llmobs.ml_app";
/// Datadog: the session (from `ah.campaign_id`).
pub const DD_SESSION_ID: &str = "dd.session_id";
/// Datadog: the agent's role (from `ah.role`).
pub const DD_AGENT_ROLE: &str = "dd.llmobs.agent_role";

/// The high-cardinality dimensions the Honeycomb preset keeps flat for
/// BubbleUp (spec § "Preset Behavior Matrix").
pub const HONEYCOMB_BUBBLE_UP_DIMENSIONS: &[&str] = &[
    "ah.campaign_id",
    "ah.milestone_id",
    "ah.session_id",
    "ah.cost.miss_reason",
    "ah.active_proxy.rule_id",
    "ah.snapshot_provider",
];

/// A preset's attribute mappings and metric decorations, applied by the
/// emitter to every span before it is scrubbed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum VendorProfile {
    /// `custom`: pure `gen_ai.*` / `ah.*` conventions, no aliases.
    #[default]
    Generic,
    /// `langfuse`.
    Langfuse,
    /// `datadog`, with the LLM Observability application name.
    Datadog {
        /// `dd.llmobs.ml_app` (the configured `service_name`).
        ml_app: String,
    },
    /// `grafana`: `trace_id` exemplars on metric points.
    Grafana,
    /// `honeycomb`.
    Honeycomb,
}

impl VendorProfile {
    /// The profile of `config`'s preset.
    pub fn from_config(config: &OtelConfig) -> Self {
        match config.effective_preset() {
            OtelPreset::Langfuse => VendorProfile::Langfuse,
            OtelPreset::Datadog => VendorProfile::Datadog {
                ml_app: config.effective_service_name().to_string(),
            },
            OtelPreset::Grafana => VendorProfile::Grafana,
            OtelPreset::Honeycomb => VendorProfile::Honeycomb,
            OtelPreset::Custom => VendorProfile::Generic,
        }
    }

    /// The preset this profile belongs to.
    pub fn preset(&self) -> OtelPreset {
        match self {
            VendorProfile::Generic => OtelPreset::Custom,
            VendorProfile::Langfuse => OtelPreset::Langfuse,
            VendorProfile::Datadog { .. } => OtelPreset::Datadog,
            VendorProfile::Grafana => OtelPreset::Grafana,
            VendorProfile::Honeycomb => OtelPreset::Honeycomb,
        }
    }

    /// Whether metric points carry the `trace_id` / `span_id` of the trace
    /// they were measured in as an OTLP exemplar (Grafana: Prometheus panels
    /// jump to the Tempo trace).
    pub fn exemplars(&self) -> bool {
        matches!(self, VendorProfile::Grafana)
    }

    /// Add this vendor's aliases to `span`. Never removes an `ah.*` /
    /// `gen_ai.*` attribute and never overwrites an alias the span already
    /// set; the one rewrite is Honeycomb's, which renders each bubble-up
    /// dimension as a string column ([`HONEYCOMB_BUBBLE_UP_DIMENSIONS`]).
    /// Runs before the scrubber, so every alias is shielded
    /// (and a content alias is dropped unless its content class is opted
    /// into) like the attribute it copies.
    pub fn map_span(&self, span: &mut SpanRecord) {
        match self {
            VendorProfile::Generic | VendorProfile::Grafana => {}
            VendorProfile::Langfuse => map_langfuse(span),
            VendorProfile::Datadog { ml_app } => {
                set_if_absent(span, DD_ML_APP, AttributeValue::String(ml_app.clone()));
                copy_string(span, "ah.campaign_id", DD_SESSION_ID);
                copy_string(span, "ah.role", DD_AGENT_ROLE);
            }
            VendorProfile::Honeycomb => map_honeycomb(span),
        }
    }
}

fn set_if_absent(span: &mut SpanRecord, key: &str, value: AttributeValue) {
    if span.attribute(key).is_none() {
        span.attributes.push(Attribute {
            key: key.to_string(),
            value,
        });
    }
}

fn string_attribute(span: &SpanRecord, key: &str) -> Option<String> {
    match span.attribute(key) {
        Some(AttributeValue::String(value)) if !value.is_empty() => Some(value.clone()),
        _ => None,
    }
}

fn copy_string(span: &mut SpanRecord, from: &str, to: &str) {
    if let Some(value) = string_attribute(span, from) {
        set_if_absent(span, to, AttributeValue::String(value));
    }
}

fn map_langfuse(span: &mut SpanRecord) {
    copy_string(span, "ah.campaign_id", LANGFUSE_SESSION_ID);
    let tags: Vec<String> = ["ah.role", "ah.milestone_id"]
        .iter()
        .filter_map(|key| string_attribute(span, key))
        .collect();
    if !tags.is_empty() {
        set_if_absent(span, LANGFUSE_TRACE_TAGS, AttributeValue::StringArray(tags));
    }
    if let Some(AttributeValue::F64(cost)) = span.attribute("ah.cost.usd").cloned() {
        set_if_absent(span, LANGFUSE_COST_TOTAL, AttributeValue::F64(cost));
    }
    // Langfuse renders a generation's input and output from span
    // attributes; the proxy records them as content events. Copy the event
    // text onto the span: both stay content (`ContentKind::Prompt`), so the
    // scrubber drops them unless `include_prompts` is set, and scans them
    // when it is.
    for (event_name, attribute, alias) in [
        (
            EVENT_CONTENT_PROMPT,
            ATTR_PROMPT,
            LANGFUSE_OBSERVATION_INPUT,
        ),
        (
            EVENT_CONTENT_COMPLETION,
            ATTR_COMPLETION,
            LANGFUSE_OBSERVATION_OUTPUT,
        ),
    ] {
        let text = span
            .events
            .iter()
            .filter(|event| event.name == event_name)
            .flat_map(|event| &event.attributes)
            .find(|attr| attr.key == attribute)
            .map(|attr| attr.value.clone());
        if let Some(text) = text {
            set_if_absent(span, alias, text);
        }
    }
}

fn map_honeycomb(span: &mut SpanRecord) {
    // BubbleUp compares the values of one column across events. Every
    // dimension is made a top-level string column of the span, and copied
    // onto each span event, which Honeycomb stores as an event (row) of its
    // own that would otherwise not carry it.
    let mut dimensions = Vec::new();
    for key in HONEYCOMB_BUBBLE_UP_DIMENSIONS {
        let rendered = match span.attribute(key) {
            Some(AttributeValue::String(value)) => value.clone(),
            Some(AttributeValue::I64(value)) => value.to_string(),
            Some(AttributeValue::F64(value)) => value.to_string(),
            Some(AttributeValue::Bool(value)) => value.to_string(),
            Some(AttributeValue::StringArray(values)) => values.join(","),
            None => continue,
        };
        span.set_attribute(*key, rendered.clone());
        dimensions.push(Attribute::new(*key, rendered));
    }
    for event in &mut span.events {
        for dimension in &dimensions {
            if !event.attributes.iter().any(|attr| attr.key == dimension.key) {
                event.attributes.push(dimension.clone());
            }
        }
    }
}

/// A preset's resolved transport: where to export, over which protocol,
/// with which (credential-bearing) headers.
#[derive(Clone, PartialEq, Eq)]
pub struct ResolvedPreset {
    /// Wire protocol.
    pub protocol: OtelProtocol,
    /// Collector base URL.
    pub endpoint: String,
    /// Request headers, names lower-case. Values are credentials: never log
    /// them.
    pub headers: Vec<(String, String)>,
}

impl std::fmt::Debug for ResolvedPreset {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedPreset")
            .field("protocol", &self.protocol)
            .field("endpoint", &self.endpoint)
            .field(
                "headers",
                &self.headers.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .finish()
    }
}

/// Where a credential comes from: its `*_file`, its `*_env`, or the preset's
/// default variable.
struct CredentialRef<'a> {
    /// `api_key`, `public_key`, `secret_key`.
    key: &'a str,
    env: Option<&'a str>,
    file: Option<&'a str>,
    default_env: Option<&'a str>,
}

impl CredentialRef<'_> {
    /// Whether the table references this credential explicitly.
    fn configured(&self) -> bool {
        self.env.is_some() || self.file.is_some()
    }

    /// The credential's value; `Ok(None)` when it is not referenced and the
    /// default variable is unset. An explicitly referenced variable or file
    /// that yields nothing is an error naming it.
    fn read(
        &self,
        env: &dyn Fn(&str) -> Option<String>,
        read_file: &dyn Fn(&Path) -> std::io::Result<String>,
    ) -> Result<Option<String>, SettingsError> {
        if let Some(path) = self.file {
            let value = read_file(Path::new(path)).map_err(|error| SettingsError::SecretFile {
                key: format!("{}_file", self.key),
                path: path.to_string(),
                reason: error.to_string(),
            })?;
            let value = value.trim().to_string();
            if value.is_empty() {
                return Err(SettingsError::SecretFile {
                    key: format!("{}_file", self.key),
                    path: path.to_string(),
                    reason: "the file is empty".into(),
                });
            }
            return Ok(Some(value));
        }
        if let Some(var) = self.env {
            return env(var).filter(|v| !v.trim().is_empty()).map(Some).ok_or_else(|| {
                SettingsError::MissingEnv {
                    key: format!("{}_env", self.key),
                    var: var.to_string(),
                }
            });
        }
        Ok(self.default_env.and_then(env).filter(|v| !v.trim().is_empty()))
    }

    /// [`Self::read`], required: a missing credential is an error naming the
    /// variable that should hold it.
    fn require(
        &self,
        env: &dyn Fn(&str) -> Option<String>,
        read_file: &dyn Fn(&Path) -> std::io::Result<String>,
    ) -> Result<String, SettingsError> {
        self.read(env, read_file)?.ok_or_else(|| SettingsError::MissingEnv {
            key: format!("{}_env", self.key),
            var: self.env.or(self.default_env).unwrap_or_default().to_string(),
        })
    }
}

fn basic_auth(user: &str, password: &str) -> String {
    format!(
        "Basic {}",
        base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
    )
}

/// Whether `endpoint`'s host is the loopback interface (a local Agent or
/// collector).
fn is_loopback_endpoint(endpoint: &str) -> bool {
    let authority = endpoint
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(endpoint)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or("")
    } else {
        authority.rsplit_once(':').map(|(host, _)| host).unwrap_or(authority)
    };
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// An environment-supplied URL must meet the rules a configured `endpoint`
/// meets (`http`/`https`, no user-info).
fn checked_env_url(var: &str, value: &str) -> Result<String, SettingsError> {
    let probe = OtelConfig {
        endpoint: Some(value.trim().to_string()),
        ..OtelConfig::default()
    };
    probe.validate().map_err(|error| SettingsError::InvalidEnv {
        var: var.to_string(),
        reason: error.to_string(),
    })?;
    Ok(value.trim().trim_end_matches('/').to_string())
}

/// Resolve `config`'s preset: its endpoint (explicit, else the preset's
/// environment-aware default), protocol and authentication headers, followed
/// by the `headers_env` headers (which never replace a preset header).
///
/// `env` looks up environment variables and `read_file` reads secret files
/// (the process environment and `std::fs::read_to_string` in production).
/// The table must already be validated.
///
/// | Preset | Endpoint default | Headers |
/// | --- | --- | --- |
/// | `langfuse` | `$LANGFUSE_HOST/api/public/otel`, else Langfuse Cloud | `authorization: Basic base64(public:secret)` (required; `LANGFUSE_PUBLIC_KEY` / `LANGFUSE_SECRET_KEY` by default) |
/// | `datadog` | the local Agent (`http://127.0.0.1:4318`); with an API key configured, `https://otlp.$DD_SITE` (`datadoghq.com`) | `dd-api-key` when the intake is direct (a key is configured or the endpoint is not loopback; `DD_API_KEY` by default) |
/// | `grafana` | the local Alloy/Agent (`http://127.0.0.1:4317`, gRPC) | with an API key, `authorization: Basic base64(tenant:key)`; else `x-scope-orgid: tenant` when a tenant is known (`tenant_id`, `GRAFANA_INSTANCE_ID`) |
/// | `honeycomb` | `https://api.honeycomb.io` | `x-honeycomb-team` (required; `HONEYCOMB_API_KEY` by default), `x-honeycomb-dataset` from `dataset` |
/// | `custom` | the configured `endpoint` | `headers_env` only |
pub fn resolve_preset(
    config: &OtelConfig,
    env: &dyn Fn(&str) -> Option<String>,
    read_file: &dyn Fn(&Path) -> std::io::Result<String>,
) -> Result<ResolvedPreset, SettingsError> {
    let api_key = |default_env| CredentialRef {
        key: "api_key",
        env: config.api_key_env.as_deref(),
        file: config.api_key_file.as_deref(),
        default_env,
    };
    let preset = config.effective_preset();
    let protocol = config.effective_protocol();
    let mut headers: Vec<(String, String)> = Vec::new();
    let endpoint = match preset {
        OtelPreset::Langfuse => {
            let public = CredentialRef {
                key: "public_key",
                env: config.public_key_env.as_deref(),
                file: config.public_key_file.as_deref(),
                default_env: Some(LANGFUSE_PUBLIC_KEY_ENV),
            }
            .require(env, read_file)?;
            let secret = CredentialRef {
                key: "secret_key",
                env: config.secret_key_env.as_deref(),
                file: config.secret_key_file.as_deref(),
                default_env: Some(LANGFUSE_SECRET_KEY_ENV),
            }
            .require(env, read_file)?;
            headers.push(("authorization".into(), basic_auth(&public, &secret)));
            match (
                &config.endpoint,
                env(LANGFUSE_HOST_ENV).filter(|h| !h.trim().is_empty()),
            ) {
                (Some(endpoint), _) => endpoint.clone(),
                (None, Some(host)) => {
                    format!(
                        "{}/api/public/otel",
                        checked_env_url(LANGFUSE_HOST_ENV, &host)?
                    )
                }
                (None, None) => preset.default_endpoint().unwrap_or_default().to_string(),
            }
        }
        OtelPreset::Datadog => {
            let key = api_key(Some(DD_API_KEY_ENV));
            let endpoint = match &config.endpoint {
                Some(endpoint) => endpoint.clone(),
                None if key.configured() => {
                    let site = env(DD_SITE_ENV)
                        .map(|site| site.trim().to_ascii_lowercase())
                        .filter(|site| !site.is_empty())
                        .unwrap_or_else(|| "datadoghq.com".to_string());
                    if !site.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
                        return Err(SettingsError::InvalidEnv {
                            var: DD_SITE_ENV.into(),
                            reason: format!("`{site}` is not a Datadog site host name"),
                        });
                    }
                    format!("https://otlp.{site}")
                }
                None => preset.default_endpoint().unwrap_or_default().to_string(),
            };
            // Direct intake needs the key; the local Agent holds its own.
            if key.configured() || !is_loopback_endpoint(&endpoint) {
                headers.push(("dd-api-key".into(), key.require(env, read_file)?));
            }
            endpoint
        }
        OtelPreset::Grafana => {
            let tenant = config.tenant_id.clone().or_else(|| {
                env(GRAFANA_INSTANCE_ID_ENV)
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
            });
            if let Some(key) = api_key(None).read(env, read_file)? {
                let tenant = tenant.ok_or_else(|| SettingsError::MissingEnv {
                    key: "tenant_id".into(),
                    var: GRAFANA_INSTANCE_ID_ENV.into(),
                })?;
                headers.push(("authorization".into(), basic_auth(&tenant, &key)));
            } else if let Some(tenant) = tenant {
                headers.push(("x-scope-orgid".into(), tenant));
            }
            config
                .endpoint
                .clone()
                .unwrap_or_else(|| preset.default_endpoint().unwrap_or_default().to_string())
        }
        OtelPreset::Honeycomb => {
            let key = api_key(Some(HONEYCOMB_API_KEY_ENV)).require(env, read_file)?;
            headers.push(("x-honeycomb-team".into(), key));
            if let Some(dataset) = &config.dataset {
                headers.push(("x-honeycomb-dataset".into(), dataset.clone()));
            }
            config
                .endpoint
                .clone()
                .unwrap_or_else(|| preset.default_endpoint().unwrap_or_default().to_string())
        }
        OtelPreset::Custom => config.endpoint.clone().ok_or(SettingsError::NoEndpoint)?,
    };
    for (header, var) in &config.headers_env {
        let name = header.to_ascii_lowercase();
        let value =
            env(var).filter(|v| !v.is_empty()).ok_or_else(|| SettingsError::MissingEnv {
                key: format!("headers_env.{header}"),
                var: var.clone(),
            })?;
        if !headers.iter().any(|(existing, _)| *existing == name) {
            headers.push((name, value));
        }
    }
    Ok(ResolvedPreset {
        protocol,
        endpoint,
        headers,
    })
}

/// The presets' default credential variables: what a preset reads when the
/// table names no variable of its own. Not `LANGFUSE_HOST`, `DD_SITE` or
/// `GRAFANA_INSTANCE_ID`, which say where to export, not with what.
pub const DEFAULT_CREDENTIAL_ENV_VARS: [&str; 4] = [
    LANGFUSE_PUBLIC_KEY_ENV,
    LANGFUSE_SECRET_KEY_ENV,
    DD_API_KEY_ENV,
    HONEYCOMB_API_KEY_ENV,
];

/// Every environment variable that can hold a vendor credential for `config`:
/// the presets' defaults ([`DEFAULT_CREDENTIAL_ENV_VARS`], whatever the preset,
/// since an operator's shell commonly holds them for another tool too) and each
/// variable the table names (`public_key_env`, `secret_key_env`, `api_key_env`,
/// the values of `headers_env`). Sorted, without repeats.
///
/// These reach the processes that export, and stop there: where `ah` starts the
/// agent it removes them (specs/OpenTelemetry-Observability-Export.md
/// § "Exporter Lifecycle", "Vendor credentials stop at the exporters"). The
/// `*_file` references are paths, not values, and are not listed.
pub fn credential_env_names(config: Option<&OtelConfig>) -> Vec<String> {
    let mut names: Vec<String> =
        DEFAULT_CREDENTIAL_ENV_VARS.iter().map(|name| (*name).to_string()).collect();
    if let Some(config) = config {
        names.extend(
            [
                &config.public_key_env,
                &config.secret_key_env,
                &config.api_key_env,
            ]
            .into_iter()
            .flatten()
            .cloned(),
        );
        names.extend(config.headers_env.values().cloned());
    }
    names.retain(|name| !name.trim().is_empty());
    names.sort();
    names.dedup();
    names
}

/// [`credential_env_names`] for the table this process hands to what it
/// launches: the `AH_TELEMETRY_OTEL` that `lookup` holds
/// ([`crate::launch::TELEMETRY_OTEL_ENV`]). A variable that is unset or does not
/// parse still gives the presets' defaults: withholding them costs the agent
/// nothing.
pub fn credential_env_names_in(lookup: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    let table = lookup(crate::launch::TELEMETRY_OTEL_ENV)
        .filter(|json| !json.trim().is_empty())
        .and_then(|json| serde_json::from_str::<OtelConfig>(&json).ok());
    credential_env_names(table.as_ref())
}

#[cfg(test)]
mod tests {
    //! No mocks: resolution over explicit environment maps and real
    //! temporary secret files.
    use std::collections::HashMap;

    use super::*;

    fn parse(toml_text: &str) -> OtelConfig {
        let root: ah_config_types::telemetry::TelemetryConfig =
            toml::from_str(toml_text).expect("parses");
        let config = root.otel.expect("otel table");
        config.validate().expect("valid");
        config
    }

    fn resolve(
        config: &OtelConfig,
        vars: &[(&str, &str)],
    ) -> Result<ResolvedPreset, SettingsError> {
        let map: HashMap<String, String> =
            vars.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        resolve_preset(config, &|name| map.get(name).cloned(), &|path| {
            std::fs::read_to_string(path)
        })
    }

    fn header<'a>(resolved: &'a ResolvedPreset, name: &str) -> Option<&'a str> {
        resolved.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    #[test]
    fn the_credential_names_are_the_defaults_and_every_variable_the_table_names() {
        let config = parse(
            "[otel]\nenabled = true\npreset = \"langfuse\"\n\
             public_key_env = \"OUR_LF_PUBLIC\"\nsecret_key_env = \"OUR_LF_SECRET\"\n\
             api_key_env = \"OUR_API_KEY\"\n[otel.headers_env]\nx-team = \"OUR_HEADER\"",
        );
        let names = credential_env_names(Some(&config));
        for name in DEFAULT_CREDENTIAL_ENV_VARS.iter().copied().chain([
            "OUR_LF_PUBLIC",
            "OUR_LF_SECRET",
            "OUR_API_KEY",
            "OUR_HEADER",
        ]) {
            assert!(names.iter().any(|held| held == name), "{name}: {names:?}");
        }
        assert!(!names.iter().any(|name| name == LANGFUSE_HOST_ENV || name == DD_SITE_ENV));
        assert_eq!(credential_env_names(None), {
            let mut defaults: Vec<String> =
                DEFAULT_CREDENTIAL_ENV_VARS.iter().map(|n| n.to_string()).collect();
            defaults.sort();
            defaults
        });
        // The table a launcher hands on, read back from its variable.
        let json = serde_json::to_string(&config).unwrap();
        let in_env = credential_env_names_in(&|name| {
            (name == crate::launch::TELEMETRY_OTEL_ENV).then(|| json.clone())
        });
        assert_eq!(in_env, names);
        let garbled = credential_env_names_in(&|_| Some("not json".into()));
        assert_eq!(garbled, credential_env_names(None));
    }

    #[test]
    fn langfuse_uses_basic_auth_and_langfuse_host() {
        let config = parse("[otel]\nenabled = true\npreset = \"langfuse\"");
        let vars = [
            ("LANGFUSE_PUBLIC_KEY", "pk-lf-1"),
            ("LANGFUSE_SECRET_KEY", "sk-lf-2"),
        ];
        let resolved = resolve(&config, &vars).unwrap();
        assert_eq!(
            resolved.endpoint,
            "https://cloud.langfuse.com/api/public/otel"
        );
        assert_eq!(
            header(&resolved, "authorization"),
            Some("Basic cGstbGYtMTpzay1sZi0y")
        );
        let mut with_host = vars.to_vec();
        with_host.push(("LANGFUSE_HOST", "https://langfuse.internal.example/"));
        let resolved = resolve(&config, &with_host).unwrap();
        assert_eq!(
            resolved.endpoint,
            "https://langfuse.internal.example/api/public/otel"
        );
        let error = resolve(&config, &vars[..1]).unwrap_err();
        assert!(error.to_string().contains("LANGFUSE_SECRET_KEY"), "{error}");
    }

    #[test]
    fn datadog_is_local_agent_unless_a_key_selects_direct_intake() {
        let config = parse("[otel]\nenabled = true\npreset = \"datadog\"");
        let resolved = resolve(&config, &[]).unwrap();
        assert_eq!(resolved.endpoint, "http://127.0.0.1:4318");
        assert!(header(&resolved, "dd-api-key").is_none());

        let config =
            parse("[otel]\nenabled = true\npreset = \"datadog\"\napi_key_env = \"DD_API_KEY\"");
        let resolved = resolve(
            &config,
            &[("DD_API_KEY", "dd-key"), ("DD_SITE", "datadoghq.eu")],
        )
        .unwrap();
        assert_eq!(resolved.endpoint, "https://otlp.datadoghq.eu");
        assert_eq!(header(&resolved, "dd-api-key"), Some("dd-key"));
        let error = resolve(&config, &[]).unwrap_err();
        assert_eq!(
            error,
            SettingsError::MissingEnv {
                key: "api_key_env".into(),
                var: "DD_API_KEY".into()
            }
        );
    }

    #[test]
    fn grafana_prefers_basic_auth_and_falls_back_to_the_scope_header() {
        let config = parse("[otel]\nenabled = true\npreset = \"grafana\"\ntenant_id = \"42\"");
        let resolved = resolve(&config, &[]).unwrap();
        assert_eq!(resolved.protocol, OtelProtocol::OtlpGrpc);
        assert_eq!(header(&resolved, "x-scope-orgid"), Some("42"));

        let config = parse(
            "[otel]\nenabled = true\npreset = \"grafana\"\napi_key_file = \"KEYFILE\"\nendpoint = \"https://otlp-gateway.example/otlp\"",
        );
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("key");
        std::fs::write(&key_path, "glc_token\n").unwrap();
        let mut config = config;
        config.api_key_file = Some(key_path.to_string_lossy().into_owned());
        let resolved = resolve(&config, &[("GRAFANA_INSTANCE_ID", "7")]).unwrap();
        assert_eq!(
            header(&resolved, "authorization"),
            Some(basic_auth("7", "glc_token").as_str())
        );
        assert!(header(&resolved, "x-scope-orgid").is_none());
    }

    #[test]
    fn honeycomb_requires_its_team_key() {
        let config =
            parse("[otel]\nenabled = true\npreset = \"honeycomb\"\ndataset = \"agent-harbor\"");
        let resolved = resolve(&config, &[("HONEYCOMB_API_KEY", "hc-key")]).unwrap();
        assert_eq!(resolved.endpoint, "https://api.honeycomb.io");
        assert_eq!(header(&resolved, "x-honeycomb-team"), Some("hc-key"));
        assert_eq!(
            header(&resolved, "x-honeycomb-dataset"),
            Some("agent-harbor")
        );
        let error = resolve(&config, &[]).unwrap_err();
        assert!(error.to_string().contains("HONEYCOMB_API_KEY"), "{error}");
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback_endpoint("http://127.0.0.1:4318"));
        assert!(is_loopback_endpoint("http://localhost:4318/x"));
        assert!(is_loopback_endpoint("http://[::1]:4317"));
        assert!(!is_loopback_endpoint("https://otlp.datadoghq.com"));
    }

    #[test]
    fn honeycomb_flattens_dimensions_onto_events() {
        let mut span = SpanRecord::root("s", crate::span::SpanKind::Internal);
        span.set_attribute("ah.campaign_id", "c1");
        span.set_attribute("ah.session_id", 7_i64);
        span.add_event("ah.anti_halting.recovery_confirmed", Vec::new());
        VendorProfile::Honeycomb.map_span(&mut span);
        assert_eq!(
            span.attribute("ah.session_id"),
            Some(&AttributeValue::String("7".into()))
        );
        assert!(span.events[0].attributes.iter().any(|a| a.key == "ah.campaign_id"));
    }
}
