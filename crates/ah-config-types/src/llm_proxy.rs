// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `[llm-proxy]` section: a **remote** LLM API proxy the device's agents
//! route through (`specs/Remote-LLM-Proxy-Launch.md` § "Client side";
//! `specs/Configuration.md` § "`[llm-proxy]` Section"; milestone M4 of
//! `milestones/2026-10-16-Remote-LLM-Proxy.milestones.org`).
//!
//! ```toml
//! [llm-proxy]
//! url = "https://proxy.example.com:18443"
//! server = "home"     # the Agent Harbor server that vouches for the proxy
//! # ca-sha256 = "…"   # optional pin of the proxy CA's SHA-256 fingerprint
//! ```
//!
//! - `url` is the proxy's `https://` origin (`llm-api-proxy serve-remote`
//!   terminates TLS on its own listener, so plain `http://` is refused).
//! - `server` names the Agent Harbor server (a `[servers.<name>]` catalog
//!   entry or a server URL) that issues this device's proxy token and reports
//!   the proxy's CA fingerprint. Unset, the server `ah login` resolves is used.
//! - `ca-sha256` optionally pins the proxy CA's fingerprint: the lowercase hex
//!   SHA-256 of its DER certificate. A pin never replaces the server's report;
//!   it must agree with it (decision Q14), so a pin can only add a refusal.
//! - `allow-plain-http` (default `false`) lets `ah` request a proxy token from
//!   a server whose URL is plain `http://` to a non-loopback host (decision
//!   Q29); it does not take part in selecting remote mode.
//! - `direct-agents` and `unserved-agents` scope remote mode per agent
//!   (decision Q31, `specs/Remote-LLM-Proxy-Launch.md` § "Which agents remote mode
//!   applies to"): a listed agent always launches directly, and with
//!   `unserved-agents = "direct"` an agent the proxy has no account for
//!   falls back to a direct launch. Neither selects remote mode, and every
//!   such launch is announced by the launcher; [`LlmProxyConfig::launches_directly`]
//!   and [`UnservedAgents`] carry the decision.
//!
//! The section only carries and validates values. Whether a launch uses the
//! remote proxy at all is [`select_llm_proxy_mode`] (decision Q5): remote mode
//! is active when `[llm-proxy] url` is set in any configuration layer, or when
//! the existing `--llm-api-proxy-url` is given while the section configures a
//! trust anchor (`server` or `ca-sha256`); the flag's URL then overrides
//! `url`. A bare `--llm-api-proxy-url` keeps its `/prepare-session`
//! behaviour. No new launch flag exists for the section (the spec defines
//! none beyond `--llm-api-proxy-url`).
//!
//! Validation happens twice, from one set of rules: the JSON schema
//! (`config-core`'s `SchemaRoot`, used to validate every configuration layer)
//! carries the `url` and `ca-sha256` patterns and `deny_unknown_fields`, and
//! deserialising the section runs [`LlmProxyUrl::parse`] and
//! [`parse_ca_sha256`], which are stricter than the patterns (port range,
//! host syntax).

use std::fmt;
use std::net::Ipv6Addr;

use serde::{Deserialize, Deserializer, Serialize};

/// JSON-schema pattern of `llm-proxy.url`: an `https://` origin with an
/// optional trailing `/` and nothing else (no user info, path, query or
/// fragment). [`LlmProxyUrl::parse`] checks the host and port in full.
pub const LLM_PROXY_URL_PATTERN: &str = r"^https://[^/?#@\s]+/?$";

/// JSON-schema pattern of `llm-proxy.ca-sha256`: 64 hexadecimal digits.
pub const CA_SHA256_PATTERN: &str = r"^[0-9A-Fa-f]{64}$";

/// The `[llm-proxy]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct LlmProxyConfig {
    /// The remote LLM proxy's `https://` origin (`llm-api-proxy
    /// serve-remote`). Setting it turns remote mode on for agent launches.
    ///
    /// Key: `llm-proxy.url`
    #[serde(
        default,
        deserialize_with = "deserialize_url",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(regex(pattern = r"^https://[^/?#@\s]+/?$"))]
    pub url: Option<String>,

    /// The Agent Harbor server that issues this device's proxy token and
    /// vouches for the proxy's CA fingerprint: a `[servers.<name>]` catalog
    /// name or a server URL. Default: the server `ah login` resolves.
    ///
    /// Key: `llm-proxy.server`
    #[serde(
        default,
        deserialize_with = "deserialize_server",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(length(min = 1))]
    pub server: Option<String>,

    /// Optional pin of the proxy CA certificate's fingerprint (hex SHA-256 of
    /// its DER encoding). It must agree with the fingerprint the server
    /// reports; any disagreement fails the launch.
    ///
    /// Key: `llm-proxy.ca-sha256`
    #[serde(
        default,
        deserialize_with = "deserialize_ca_sha256",
        skip_serializing_if = "Option::is_none"
    )]
    #[schemars(regex(pattern = r"^[0-9A-Fa-f]{64}$"))]
    pub ca_sha256: Option<String>,

    /// Allow requesting a device or service proxy token from a server whose
    /// URL is plain `http://` to a non-loopback host (decision Q29 of
    /// `specs/Remote-LLM-Proxy-Trust.md` § Device authentication). The issue
    /// response carries the token, so this is only for a network that
    /// protects the traffic itself. Setting it alone does not turn remote
    /// mode on.
    ///
    /// Key: `llm-proxy.allow-plain-http`
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_plain_http: bool,

    /// For a hub this configuration starts (`ah server start`): commit each
    /// usage record the remote proxy posts as a database row before answering
    /// the post, so a hub restart, or a session no recorder reads, loses none
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ7). Off by default. The server
    /// takes it only from the layers its operator controls, as
    /// `allow-plain-http` (`specs/Configuration.md` § "`[llm-proxy]` Section
    /// (server)"). A device's own launches ignore it.
    ///
    /// Key: `llm-proxy.persist-usage`
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persist_usage: bool,

    /// With `persist-usage` on, how many days a stored usage record is kept
    /// after it was written (at least 1; the server's default, 30, when
    /// unset).
    ///
    /// Key: `llm-proxy.usage-retention-days`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_retention_days: Option<std::num::NonZeroU32>,

    /// The root of the local capture directories, one per session
    /// (`<root>/<agent>/<session>/`; `specs/LLM-Request-Capture.md`
    /// LRC-AREQ8). An absolute path; unset, the user's cache directory
    /// (`~/.cache/agent-harbor/request-capture` on Linux). `ah` exports it as
    /// `AH_REQUEST_CAPTURE_ROOT` at startup, so every process that finds a
    /// session's directory reads the same one. Taken only from the layers
    /// the operator controls.
    ///
    /// Key: `llm-proxy.capture-dir`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(regex(pattern = r"^(/|[A-Za-z]:[\\/]|\\\\)"))]
    pub capture_dir: Option<String>,

    /// The cap, in bytes, on the request bodies a session's local capture
    /// directory keeps for the recorder's fallback (LRC-AREQ8); past it the
    /// oldest are evicted first, each logged. At least 1; 2 GiB when unset.
    ///
    /// Key: `llm-proxy.capture-max-bytes`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_max_bytes: Option<std::num::NonZeroU64>,

    /// The cap, in bytes, on every session's local capture directory under
    /// the root together (LRC-AREQ9); past it each launch removes the oldest
    /// closed sessions' directories first, each logged, and never a live
    /// one. At least 1; 10 GiB when unset.
    ///
    /// Key: `llm-proxy.capture-total-max-bytes`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_total_max_bytes: Option<std::num::NonZeroU64>,

    /// How many days a closed session's local capture directory is kept
    /// after its last write; the next launch removes it (LRC-AREQ8). At
    /// least 1; 30 when unset.
    ///
    /// Key: `llm-proxy.capture-retention-days`
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture_retention_days: Option<std::num::NonZeroU32>,

    /// Keep each request's whole body in the session's `requests.jsonl`, for
    /// `capture-agent-request-fixtures from-log`
    /// (`specs/Agent-Request-Fixtures.md`; LRC-AREQ8), and write the
    /// per-request `plaintext/` files. Off by default: an ordinary session
    /// writes the request's metadata there, no body, and no per-request file.
    /// `AH_REQUEST_FIXTURES=1` turns it on for one launch. Refused under a
    /// third-party grant, like every raw-body sink.
    ///
    /// Key: `llm-proxy.request-fixtures`
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub request_fixtures: bool,

    /// Agents that launch directly, with the device's own login and the
    /// local capture proxy, even when remote mode is on (decision Q31). The
    /// names are those `--agent` takes (`agy`, `cursor-cli`, …), stored in
    /// their canonical form; an unknown name is refused, a retired one
    /// ([`RETIRED_AGENT_NAMES`]) is dropped. Setting the key alone does not
    /// turn remote mode on.
    ///
    /// Key: `llm-proxy.direct-agents`
    #[serde(
        default,
        deserialize_with = "deserialize_direct_agents",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub direct_agents: Vec<String>,

    /// What a remote-mode launch without `--account` does when the proxy
    /// answers that it has no account for the agent
    /// (`remote_proxy_no_account`): fail (the default) or launch directly
    /// (decision Q31). No other refusal is affected.
    ///
    /// Key: `llm-proxy.unserved-agents`
    #[serde(default, skip_serializing_if = "UnservedAgents::is_default")]
    pub unserved_agents: UnservedAgents,
}

/// `llm-proxy.unserved-agents`: what a remote-mode launch does when the proxy
/// serves no account of the agent (decision Q31).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum UnservedAgents {
    /// The launch fails, as for every other refusal (the default).
    #[default]
    Fail,
    /// The launch falls back to a direct launch with the device's own login,
    /// announced on stderr.
    Direct,
}

impl UnservedAgents {
    fn is_default(&self) -> bool {
        *self == Self::Fail
    }
}

impl LlmProxyConfig {
    /// Whether `agent` is listed in `direct-agents` (decision Q31): it then
    /// launches directly even in remote mode.
    pub fn launches_directly(&self, agent: ah_domain_types::AgentSoftware) -> bool {
        self.direct_agents.iter().any(|name| name == agent.cli_arg())
    }
}

/// Parse one `direct-agents` entry: an agent name `--agent` accepts (any of
/// its spellings), returned in its canonical form
/// ([`ah_domain_types::AgentSoftware::cli_arg`]).
pub fn parse_direct_agent(value: &str) -> Result<String, LlmProxyConfigError> {
    value
        .trim()
        .parse::<ah_domain_types::AgentSoftware>()
        .map(|agent| agent.cli_arg().to_string())
        .map_err(|_| LlmProxyConfigError::UnknownDirectAgent {
            value: value.to_string(),
        })
}

/// Agent names `--agent` no longer takes because their service was retired
/// (specs/Cloud-Environments.md § What this replaces, CENV-AREQ6). A
/// `direct-agents` entry naming one is dropped rather than refused: the
/// fleet's generated configurations list every agent name, and refusing one
/// would stop every `ah` command on a host until its configuration is
/// regenerated. The entry already had no effect, since no launch can select
/// a retired agent.
pub const RETIRED_AGENT_NAMES: &[&str] = &["cloud-jules"];

fn deserialize_direct_agents<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let names = Option::<Vec<String>>::deserialize(deserializer)?.unwrap_or_default();
    let mut agents: Vec<String> = Vec::with_capacity(names.len());
    for name in names {
        if RETIRED_AGENT_NAMES
            .iter()
            .any(|retired| retired.eq_ignore_ascii_case(name.trim()))
        {
            continue;
        }
        let agent = parse_direct_agent(&name).map_err(serde::de::Error::custom)?;
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    Ok(agents)
}

/// A refused `[llm-proxy]` value or `--llm-api-proxy-url` value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmProxyConfigError {
    /// `url` is not an `https://` origin.
    InvalidUrl {
        /// The rejected value.
        value: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// `ca-sha256` is not 64 hex digits.
    InvalidCaSha256,
    /// `server` is empty or holds whitespace or control characters.
    InvalidServer,
    /// `--llm-api-proxy-url` selected the remote proxy (the `[llm-proxy]`
    /// section is configured) but is not an `https://` proxy origin. It is
    /// refused rather than treated as a `/prepare-session` URL, so a launch
    /// the configuration routes through the remote proxy never silently
    /// takes another path.
    InvalidFlagUrl {
        /// The rejected value.
        value: String,
        /// Why it was rejected.
        reason: &'static str,
    },
    /// A `direct-agents` entry is not an agent name.
    UnknownDirectAgent {
        /// The rejected value.
        value: String,
    },
}

impl fmt::Display for LlmProxyConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUrl { value, reason } => write!(
                f,
                "llm-proxy url {value:?} is not an https:// proxy origin: {reason}"
            ),
            // The value is not echoed: a mistyped pin is harmless, but the
            // field sits next to secrets in operators' minds and logs.
            Self::InvalidCaSha256 => f.write_str(
                "llm-proxy ca-sha256 must be the 64 hexadecimal digits of the proxy CA's \
                 SHA-256 fingerprint",
            ),
            Self::InvalidServer => f.write_str(
                "llm-proxy server must be a non-empty [servers.<name>] catalog name or server URL",
            ),
            Self::InvalidFlagUrl { value, reason } => write!(
                f,
                "--llm-api-proxy-url {value:?} must be the remote LLM proxy's https:// origin \
                 because the [llm-proxy] section is configured: {reason}"
            ),
            Self::UnknownDirectAgent { value } => write!(
                f,
                "llm-proxy direct-agents entry {value:?} is not an agent name (use the names \
                 --agent takes, for example \"agy\" or \"cursor-cli\")"
            ),
        }
    }
}

impl std::error::Error for LlmProxyConfigError {}

/// A validated remote proxy origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LlmProxyUrl {
    origin: String,
    host: String,
    port: u16,
}

impl LlmProxyUrl {
    /// Parse an `https://host[:port][/]` origin.
    ///
    /// The scheme must be lowercase `https`. The host is a DNS name (labels of
    /// letters, digits and `-`, 1-63 characters each, 253 in total), an IPv4
    /// address, or a bracketed IPv6 address; it is lowercased. The port
    /// defaults to 443. User info, a path other than `/`, a query and a
    /// fragment are refused: the proxy is addressed by its origin alone, and
    /// the client derives every request path itself.
    pub fn parse(value: &str) -> Result<Self, LlmProxyConfigError> {
        let invalid = |reason| LlmProxyConfigError::InvalidUrl {
            value: value.to_string(),
            reason,
        };
        if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid("contains whitespace or control characters"));
        }
        let rest = value
            .strip_prefix("https://")
            .ok_or_else(|| invalid("the scheme must be https"))?;
        let authority = rest.strip_suffix('/').unwrap_or(rest);
        if authority.is_empty() {
            return Err(invalid("the host is missing"));
        }
        if authority.contains(['/', '?', '#']) {
            return Err(invalid(
                "a path, query or fragment is not allowed; give the origin only",
            ));
        }
        if authority.contains('@') {
            return Err(invalid("user info is not allowed"));
        }
        let (host, port) = if let Some(bracketed) = authority.strip_prefix('[') {
            let (address, after) =
                bracketed.split_once(']').ok_or_else(|| invalid("unterminated IPv6 address"))?;
            address.parse::<Ipv6Addr>().map_err(|_| invalid("invalid IPv6 address"))?;
            let port = match after {
                "" => None,
                other => Some(other.strip_prefix(':').ok_or_else(|| invalid("invalid port"))?),
            };
            (format!("[{}]", address.to_ascii_lowercase()), port)
        } else {
            let (host, port) = match authority.rsplit_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            };
            if !is_dns_name_or_ipv4(host) {
                return Err(invalid("invalid host name"));
            }
            (host.to_ascii_lowercase(), port)
        };
        let port = match port {
            None => 443,
            Some(port) => {
                if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) || port.len() > 5 {
                    return Err(invalid("invalid port"));
                }
                match port.parse::<u16>() {
                    Ok(0) | Err(_) => return Err(invalid("port out of range")),
                    Ok(port) => port,
                }
            }
        };
        let origin = if port == 443 {
            format!("https://{host}")
        } else {
            format!("https://{host}:{port}")
        };
        Ok(Self { origin, host, port })
    }

    /// The normalised origin, `https://host[:port]` (no trailing slash; the
    /// default port 443 is omitted).
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// The lowercase host; an IPv6 address keeps its brackets.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The host without IPv6 brackets: the name the proxy's TLS certificate
    /// and its CA's name constraints must cover.
    pub fn bare_host(&self) -> &str {
        self.host.trim_start_matches('[').trim_end_matches(']')
    }

    /// The port.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl fmt::Display for LlmProxyUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.origin)
    }
}

/// Whether `host` is a syntactically valid DNS name or dotted IPv4 address.
fn is_dns_name_or_ipv4(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Validate a CA fingerprint pin: 64 hex digits, returned lowercase (the form
/// the proxy and the server report).
pub fn parse_ca_sha256(value: &str) -> Result<String, LlmProxyConfigError> {
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) {
        Ok(value.to_ascii_lowercase())
    } else {
        Err(LlmProxyConfigError::InvalidCaSha256)
    }
}

/// Validate a server reference (catalog name or URL); resolution happens
/// later, through the shared server resolution of `ah-cli`.
pub fn parse_server(value: &str) -> Result<String, LlmProxyConfigError> {
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        Err(LlmProxyConfigError::InvalidServer)
    } else {
        Ok(value.to_string())
    }
}

fn deserialize_url<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|value| LlmProxyUrl::parse(&value).map(|url| url.origin().to_string()))
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn deserialize_server<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|value| parse_server(&value))
        .transpose()
        .map_err(serde::de::Error::custom)
}

fn deserialize_ca_sha256<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .map(|value| parse_ca_sha256(&value))
        .transpose()
        .map_err(serde::de::Error::custom)
}

/// A remote proxy a launch routes through, with its trust anchors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteLlmProxy {
    /// The proxy's origin.
    pub url: LlmProxyUrl,
    /// The server that vouches for it (`None`: the server `ah login`
    /// resolves).
    pub server: Option<String>,
    /// The optional fingerprint pin, lowercase hex.
    pub ca_sha256: Option<String>,
}

/// How a launch reaches its LLM provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LlmProxyMode {
    /// No proxy configuration: the launch's existing behaviour.
    Off,
    /// A bare `--llm-api-proxy-url`: the existing managed-proxy behaviour
    /// (`POST <url>/prepare-session`), unchanged (benchmarks rely on it).
    PrepareSession {
        /// The flag's value, verbatim.
        url: String,
    },
    /// The remote proxy (`specs/Remote-LLM-Proxy.md`).
    Remote(RemoteLlmProxy),
}

/// Decide the launch's proxy mode (decision Q5).
///
/// `section` is the merged `[llm-proxy]` section (any configuration layer may
/// set it) and `llm_api_proxy_url` the existing `--llm-api-proxy-url` flag.
///
/// | `[llm-proxy]`                       | flag  | mode                                       |
/// | ----------------------------------- | ----- | ------------------------------------------ |
/// | `url` set                           | none  | remote, at `url`                           |
/// | any of `url`, `server`, `ca-sha256` | given | remote, at the flag's URL (flag wins)      |
/// | absent, or none of those keys       | given | `/prepare-session` at the flag (unchanged) |
/// | no `url`                            | none  | off                                        |
///
/// This follows `specs/Remote-LLM-Proxy-Launch.md` § "Client side" ("when
/// `[llm-proxy] url` is set (or `--llm-api-proxy-url` is given)") while
/// keeping the bare flag's `/prepare-session` behaviour, which benchmarks
/// rely on: the flag means the remote proxy only where the configuration
/// names a vouching server, a pin or a remote URL for it. The trust anchors
/// (`server`, `ca-sha256`) always come from the section; no flag supplies
/// them. The selection fails closed: once the section selects remote mode, a
/// flag value that is not an `https://` origin is refused
/// ([`LlmProxyConfigError::InvalidFlagUrl`]) instead of falling back to
/// `/prepare-session`. The section's values are re-validated here, so a
/// section built in code is held to the same rules as one deserialised from
/// a file.
pub fn select_llm_proxy_mode(
    section: Option<&LlmProxyConfig>,
    llm_api_proxy_url: Option<&str>,
) -> Result<LlmProxyMode, LlmProxyConfigError> {
    // A section with none of its keys set is no configuration at all.
    let Some(section) = section.filter(|section| {
        section.url.is_some() || section.server.is_some() || section.ca_sha256.is_some()
    }) else {
        return Ok(match llm_api_proxy_url {
            Some(url) => LlmProxyMode::PrepareSession {
                url: url.to_string(),
            },
            None => LlmProxyMode::Off,
        });
    };
    let url = match (llm_api_proxy_url, section.url.as_deref()) {
        // Flag over configuration: the flag's URL replaces `[llm-proxy] url`.
        (Some(flag), _) => LlmProxyUrl::parse(flag).map_err(|error| match error {
            LlmProxyConfigError::InvalidUrl { value, reason } => {
                LlmProxyConfigError::InvalidFlagUrl { value, reason }
            }
            other => other,
        })?,
        (None, Some(url)) => LlmProxyUrl::parse(url)?,
        // Trust anchors without any URL do not select remote mode.
        (None, None) => return Ok(LlmProxyMode::Off),
    };
    Ok(LlmProxyMode::Remote(RemoteLlmProxy {
        url,
        server: section.server.as_deref().map(parse_server).transpose()?,
        ca_sha256: section.ca_sha256.as_deref().map(parse_ca_sha256).transpose()?,
    }))
}

#[cfg(test)]
mod tests {
    //! No mocks: the section is parsed from TOML exactly as a configuration
    //! layer is, and the schema check is `config-core`'s own validator over
    //! the real `SchemaRoot`.

    use super::*;

    const PIN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A configuration file with only this section, parsed into the section
    /// type the way the loaders extract it.
    fn section(toml_text: &str) -> Result<Option<LlmProxyConfig>, String> {
        #[derive(Deserialize)]
        struct Root {
            #[serde(rename = "llm-proxy")]
            llm_proxy: Option<LlmProxyConfig>,
        }
        toml::from_str::<Root>(toml_text)
            .map(|root| root.llm_proxy)
            .map_err(|e| e.to_string())
    }

    /// `config-core`'s schema validation of a whole configuration document.
    fn schema_accepts(toml_text: &str) -> bool {
        let value: toml::Value = toml::from_str(toml_text).expect("TOML");
        let json = serde_json::to_value(value).expect("JSON");
        config_core::loader::validate_against_schema(&json).is_ok()
    }

    #[test]
    fn llm_proxy_config_section_validates_and_rejects_unknown_keys() {
        // Vacuity guard: a valid section yields all three values.
        let valid = format!(
            "[llm-proxy]\nurl = \"https://proxy.example.com:18443\"\nserver = \"home\"\n\
             ca-sha256 = \"{}\"\n",
            PIN.to_ascii_uppercase()
        );
        let parsed = section(&valid).expect("valid section").expect("present");
        assert_eq!(
            parsed.url.as_deref(),
            Some("https://proxy.example.com:18443")
        );
        assert_eq!(parsed.server.as_deref(), Some("home"));
        assert_eq!(
            parsed.ca_sha256.as_deref(),
            Some(PIN),
            "the pin is normalised to lowercase"
        );
        assert!(
            schema_accepts(&valid),
            "the schema accepts the valid section"
        );

        // Rejected: an unknown key, a malformed URL, a non-hex pin. Each is
        // refused both by the section type and by the configuration schema.
        let rejected = [
            (
                "unknown key",
                "[llm-proxy]\nurl = \"https://proxy.example.com\"\nca-key = \"x\"\n".to_string(),
            ),
            (
                "malformed URL",
                "[llm-proxy]\nurl = \"proxy.example.com:18443\"\n".to_string(),
            ),
            (
                "plain http URL",
                "[llm-proxy]\nurl = \"http://proxy.example.com:18443\"\n".to_string(),
            ),
            (
                "URL with a path",
                "[llm-proxy]\nurl = \"https://proxy.example.com/v1\"\n".to_string(),
            ),
            (
                "non-hex pin",
                format!(
                    "[llm-proxy]\nurl = \"https://proxy.example.com\"\nca-sha256 = \"{}\"\n",
                    "z".repeat(64)
                ),
            ),
            (
                "short pin",
                format!(
                    "[llm-proxy]\nurl = \"https://proxy.example.com\"\nca-sha256 = \"{}\"\n",
                    &PIN[..63]
                ),
            ),
        ];
        for (what, text) in &rejected {
            assert!(section(text).is_err(), "the section type accepted a {what}");
            assert!(!schema_accepts(text), "the schema accepted a {what}");
        }

        // Negative control: no section at all parses, and remote mode is off.
        let absent = section("ui = \"tui\"\n").expect("no section");
        assert_eq!(absent, None);
        assert!(schema_accepts("ui = \"tui\"\n"));
        assert_eq!(
            select_llm_proxy_mode(absent.as_ref(), None),
            Ok(LlmProxyMode::Off)
        );
    }

    #[test]
    fn proxy_url_parsing_normalises_and_refuses_non_origins() {
        let url = LlmProxyUrl::parse("https://Proxy.Example.COM:18443/").expect("valid");
        assert_eq!(url.origin(), "https://proxy.example.com:18443");
        assert_eq!(url.host(), "proxy.example.com");
        assert_eq!(url.port(), 18443);
        let default_port = LlmProxyUrl::parse("https://proxy.example.com").expect("valid");
        assert_eq!(default_port.port(), 443);
        assert_eq!(default_port.origin(), "https://proxy.example.com");
        let v4 = LlmProxyUrl::parse("https://192.0.2.10:18443").expect("IPv4");
        assert_eq!(v4.bare_host(), "192.0.2.10");
        let v6 = LlmProxyUrl::parse("https://[2001:DB8::1]:18443").expect("IPv6");
        assert_eq!(v6.host(), "[2001:db8::1]");
        assert_eq!(v6.bare_host(), "2001:db8::1");
        assert_eq!(v6.origin(), "https://[2001:db8::1]:18443");
        for bad in [
            "",
            "https://",
            "https:///",
            "HTTPS://proxy.example.com",
            // User info (spelled in pieces so the source holds no address).
            concat!("https://user", "@", "proxy.example.com"),
            "https://proxy.example.com:0",
            "https://proxy.example.com:65536",
            "https://proxy.example.com:",
            "https://proxy.example.com:12a",
            "https://proxy.example.com?x=1",
            "https://proxy.example.com#frag",
            "https://proxy .example.com",
            "https://-proxy.example.com",
            "https://proxy..example.com",
            "https://[2001:db8::1",
            "https://[not-an-address]",
            "https://proxy_example.com",
        ] {
            assert!(LlmProxyUrl::parse(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn schema_patterns_equal_the_published_constants() {
        let schema = serde_json::to_value(schemars::schema_for!(LlmProxyConfig)).expect("schema");
        let text = schema.to_string();
        for pattern in [LLM_PROXY_URL_PATTERN, CA_SHA256_PATTERN] {
            let quoted = serde_json::to_string(pattern).expect("quote");
            assert!(text.contains(&quoted), "the schema lacks {pattern}: {text}");
        }
    }

    /// Decision Q29: `allow-plain-http` is a boolean, off by default, and
    /// setting it alone does not turn remote mode on.
    #[test]
    fn llm_proxy_allow_plain_http_is_a_boolean_that_selects_nothing() {
        let unset = section("[llm-proxy]\nurl = \"https://proxy.example.com\"\n")
            .expect("valid")
            .expect("present");
        assert!(!unset.allow_plain_http, "off by default");
        let text = "[llm-proxy]\nallow-plain-http = true\n";
        let only = section(text).expect("valid").expect("present");
        assert!(only.allow_plain_http);
        assert!(schema_accepts(text), "the schema accepts the key");
        assert_eq!(
            select_llm_proxy_mode(Some(&only), None),
            Ok(LlmProxyMode::Off),
            "the key alone does not select remote mode"
        );
        assert_eq!(
            select_llm_proxy_mode(Some(&only), Some("http://127.0.0.1:18081")),
            Ok(LlmProxyMode::PrepareSession {
                url: "http://127.0.0.1:18081".into()
            }),
            "nor does it turn a bare --llm-api-proxy-url into remote mode"
        );
        let wrong_type = "[llm-proxy]\nallow-plain-http = \"yes\"\n";
        assert!(section(wrong_type).is_err(), "a string is refused");
        assert!(!schema_accepts(wrong_type), "and refused by the schema");
    }

    /// LRC-AREQ7: the hub's `persist-usage` (boolean, off) and
    /// `usage-retention-days` (integer, at least 1, 30 when unset) read from
    /// the `ah` configuration `ah server start` loads, spelled exactly as the
    /// server's own `[llm-proxy]` section spells them; neither selects remote
    /// mode.
    #[test]
    fn llm_proxy_usage_persistence_keys_validate_and_select_nothing() {
        let defaults = section("[llm-proxy]\nurl = \"https://proxy.example.com\"\n")
            .expect("valid")
            .expect("present");
        assert!(!defaults.persist_usage, "off by default");
        assert_eq!(defaults.usage_retention_days, None, "unset by default");

        let text = "[llm-proxy]\npersist-usage = true\nusage-retention-days = 7\n";
        let only = section(text).expect("valid").expect("present");
        assert!(only.persist_usage);
        assert_eq!(only.usage_retention_days.map(u32::from), Some(7));
        assert!(schema_accepts(text), "the schema accepts both keys");
        assert_eq!(
            select_llm_proxy_mode(Some(&only), None),
            Ok(LlmProxyMode::Off),
            "the keys alone do not turn remote mode on"
        );

        for refused in [
            "[llm-proxy]\nusage-retention-days = 0\n",
            "[llm-proxy]\nusage-retention-days = -3\n",
            "[llm-proxy]\npersist-usage = \"yes\"\n",
        ] {
            assert!(section(refused).is_err(), "refused: {refused}");
            assert!(!schema_accepts(refused), "and by the schema: {refused}");
        }
        assert!(
            section("[llm-proxy]\npersist_usage = true\n").is_err(),
            "the key is spelled persist-usage"
        );
    }

    /// LRC-AREQ8: the local capture keys, their defaults (unset, unset,
    /// unset, off) and their refusals; none selects remote mode.
    #[test]
    fn llm_proxy_local_capture_keys_validate_and_select_nothing() {
        let defaults = section("[llm-proxy]\n").expect("valid").expect("present");
        assert_eq!(defaults.capture_dir, None);
        assert_eq!(defaults.capture_max_bytes, None, "2 GiB applies when unset");
        assert_eq!(
            defaults.capture_total_max_bytes, None,
            "10 GiB applies when unset"
        );
        assert_eq!(
            defaults.capture_retention_days, None,
            "30 days apply when unset"
        );
        assert!(!defaults.request_fixtures, "no request bodies by default");

        let text = "[llm-proxy]\ncapture-dir = \"/srv/capture\"\ncapture-max-bytes = 1048576\n\
                    capture-total-max-bytes = 8388608\ncapture-retention-days = 7\n\
                    request-fixtures = true\n";
        let set = section(text).expect("valid").expect("present");
        assert_eq!(set.capture_dir.as_deref(), Some("/srv/capture"));
        assert_eq!(set.capture_max_bytes.map(u64::from), Some(1_048_576));
        assert_eq!(set.capture_total_max_bytes.map(u64::from), Some(8_388_608));
        assert_eq!(set.capture_retention_days.map(u32::from), Some(7));
        assert!(set.request_fixtures);
        assert!(schema_accepts(text), "the schema accepts every key");
        assert_eq!(
            select_llm_proxy_mode(Some(&set), None),
            Ok(LlmProxyMode::Off),
            "the keys do not turn remote mode on"
        );

        for refused in [
            "[llm-proxy]\ncapture-max-bytes = 0\n",
            "[llm-proxy]\ncapture-total-max-bytes = 0\n",
            "[llm-proxy]\ncapture-total-max-bytes = \"10GiB\"\n",
            "[llm-proxy]\ncapture-retention-days = 0\n",
            "[llm-proxy]\nrequest-fixtures = \"yes\"\n",
            "[llm-proxy]\ncapture-max-bytes = \"2GiB\"\n",
        ] {
            assert!(section(refused).is_err(), "refused: {refused}");
            assert!(!schema_accepts(refused), "and by the schema: {refused}");
        }
        assert!(
            !schema_accepts("[llm-proxy]\ncapture-dir = \"relative/dir\"\n"),
            "the schema refuses a relative capture directory"
        );
    }

    /// Decision Q31: `direct-agents` names agents by any spelling `--agent`
    /// takes and stores them canonically, refuses unknown names, and neither
    /// key selects remote mode.
    #[test]
    fn llm_proxy_agent_scope_keys_validate_and_select_nothing() {
        use ah_domain_types::AgentSoftware;
        let text = "[llm-proxy]\nurl = \"https://proxy.example.com\"\n\
                    direct-agents = [\"agy\", \"Cursor-CLI\", \"agy\"]\nunserved-agents = \"direct\"\n";
        let parsed = section(text).expect("valid").expect("present");
        assert_eq!(parsed.direct_agents, vec!["agy", "cursor-cli"]);
        assert_eq!(parsed.unserved_agents, UnservedAgents::Direct);
        assert!(parsed.launches_directly(AgentSoftware::AntiGravity));
        assert!(parsed.launches_directly(AgentSoftware::CursorCli));
        assert!(!parsed.launches_directly(AgentSoftware::Claude));
        assert!(schema_accepts(text), "the schema accepts both keys");

        let defaults = section("[llm-proxy]\nurl = \"https://proxy.example.com\"\n")
            .expect("valid")
            .expect("present");
        assert!(defaults.direct_agents.is_empty());
        assert_eq!(
            defaults.unserved_agents,
            UnservedAgents::Fail,
            "fail by default"
        );

        let unknown = "[llm-proxy]\ndirect-agents = [\"not-an-agent\"]\n";
        let error = section(unknown).expect_err("an unknown agent is refused");
        assert!(error.contains("not-an-agent"), "{error}");
        // A retired agent name is dropped, not refused, so a generated
        // configuration that still lists it keeps loading.
        for retired in RETIRED_AGENT_NAMES {
            let text = format!("[llm-proxy]\ndirect-agents = [\"agy\", \"{retired}\"]\n");
            let parsed = section(&text)
                .expect("a retired agent name is not refused")
                .expect("the section is present");
            assert_eq!(parsed.direct_agents, vec!["agy"], "{retired} is dropped");
            assert!(
                retired.parse::<ah_domain_types::AgentSoftware>().is_err(),
                "{retired} is still an agent name; it is not retired"
            );
        }
        let bad_policy = "[llm-proxy]\nunserved-agents = \"fallback\"\n";
        assert!(section(bad_policy).is_err());
        assert!(!schema_accepts(bad_policy), "and refused by the schema");

        let only =
            section("[llm-proxy]\ndirect-agents = [\"agy\"]\nunserved-agents = \"direct\"\n")
                .expect("valid")
                .expect("present");
        assert_eq!(
            select_llm_proxy_mode(Some(&only), None),
            Ok(LlmProxyMode::Off),
            "the scope keys alone do not turn remote mode on"
        );
    }

    #[test]
    fn mode_selection_follows_decision_q5() {
        let configured = LlmProxyConfig {
            url: Some("https://proxy.example.com:18443".into()),
            server: Some("home".into()),
            ca_sha256: Some(PIN.into()),
            allow_plain_http: false,
            persist_usage: false,
            usage_retention_days: None,
            capture_dir: None,
            capture_max_bytes: None,
            capture_total_max_bytes: None,
            capture_retention_days: None,
            request_fixtures: false,
            direct_agents: Vec::new(),
            unserved_agents: Default::default(),
        };
        // A bare --llm-api-proxy-url keeps /prepare-session.
        assert_eq!(
            select_llm_proxy_mode(None, Some("http://127.0.0.1:18081")),
            Ok(LlmProxyMode::PrepareSession {
                url: "http://127.0.0.1:18081".into()
            })
        );
        assert_eq!(select_llm_proxy_mode(None, None), Ok(LlmProxyMode::Off));
        // A configured URL selects remote mode, with the section's anchors.
        let LlmProxyMode::Remote(remote) =
            select_llm_proxy_mode(Some(&configured), None).expect("remote")
        else {
            panic!("expected remote mode");
        };
        assert_eq!(remote.url.origin(), "https://proxy.example.com:18443");
        assert_eq!(remote.url.port(), 18443);
        assert_eq!(remote.server.as_deref(), Some("home"));
        assert_eq!(remote.ca_sha256.as_deref(), Some(PIN));
        // Without server or pin the section still selects remote mode.
        let url_only = LlmProxyConfig {
            url: configured.url.clone(),
            ..LlmProxyConfig::default()
        };
        let LlmProxyMode::Remote(remote) =
            select_llm_proxy_mode(Some(&url_only), None).expect("remote")
        else {
            panic!("expected remote mode");
        };
        assert_eq!(remote.server, None);
        assert_eq!(remote.ca_sha256, None);
        // Flag over configuration: with a configured URL, the flag's URL
        // replaces it and the trust anchors still come from the section.
        let LlmProxyMode::Remote(remote) =
            select_llm_proxy_mode(Some(&configured), Some("https://Other.Example.com:19443/"))
                .expect("remote at the flag's URL")
        else {
            panic!("expected remote mode");
        };
        assert_eq!(remote.url.origin(), "https://other.example.com:19443");
        assert_eq!(remote.server.as_deref(), Some("home"));
        assert_eq!(remote.ca_sha256.as_deref(), Some(PIN));
        // Fail closed: once the section selects remote mode, a flag that is
        // not an https:// origin is refused, never used for /prepare-session.
        for section in [&configured, &url_only] {
            assert_eq!(
                select_llm_proxy_mode(Some(section), Some("http://127.0.0.1:18081")),
                Err(LlmProxyConfigError::InvalidFlagUrl {
                    value: "http://127.0.0.1:18081".into(),
                    reason: "the scheme must be https",
                })
            );
        }
        // Values built in code are held to the file rules.
        let bad_pin = LlmProxyConfig {
            ca_sha256: Some("abc".into()),
            ..configured.clone()
        };
        assert_eq!(
            select_llm_proxy_mode(Some(&bad_pin), None),
            Err(LlmProxyConfigError::InvalidCaSha256)
        );
        let bad_url = LlmProxyConfig {
            url: Some("http://proxy.example.com".into()),
            ..configured.clone()
        };
        assert!(matches!(
            select_llm_proxy_mode(Some(&bad_url), None),
            Err(LlmProxyConfigError::InvalidUrl { .. })
        ));
        // Trust anchors without a URL: remote mode stays off without the
        // flag, and the flag selects remote mode at its URL with the
        // section's anchors (either anchor alone suffices).
        let server_only = LlmProxyConfig {
            server: Some("home".into()),
            ..LlmProxyConfig::default()
        };
        let pin_only = LlmProxyConfig {
            ca_sha256: Some(PIN.into()),
            ..LlmProxyConfig::default()
        };
        for anchors in [&server_only, &pin_only] {
            assert_eq!(
                select_llm_proxy_mode(Some(anchors), None),
                Ok(LlmProxyMode::Off)
            );
            let LlmProxyMode::Remote(remote) =
                select_llm_proxy_mode(Some(anchors), Some("https://proxy.example.com:18443"))
                    .expect("remote at the flag's URL")
            else {
                panic!("expected remote mode for {anchors:?}");
            };
            assert_eq!(remote.url.origin(), "https://proxy.example.com:18443");
            assert_eq!(remote.server, anchors.server);
            assert_eq!(remote.ca_sha256, anchors.ca_sha256);
            assert!(matches!(
                select_llm_proxy_mode(Some(anchors), Some("http://127.0.0.1:18081")),
                Err(LlmProxyConfigError::InvalidFlagUrl { .. })
            ));
        }
        // A bare flag (no section, or a section with none of its keys) keeps
        // /prepare-session, whatever its scheme.
        for section in [None, Some(&LlmProxyConfig::default())] {
            assert_eq!(
                select_llm_proxy_mode(section, Some("https://127.0.0.1:18081")),
                Ok(LlmProxyMode::PrepareSession {
                    url: "https://127.0.0.1:18081".into()
                })
            );
            assert_eq!(select_llm_proxy_mode(section, None), Ok(LlmProxyMode::Off));
        }
    }
}
