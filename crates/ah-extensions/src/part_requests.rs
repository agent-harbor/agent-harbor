// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Derive the EX18 *requested* capability envelope of every closed part type
//! from an already-captured Extension manifest.
//!
//! This extends the EX10 closed part registry (`PartType`) in ONE place instead
//! of teaching each CLI/REST/UI caller to parse capabilities, per the EX18
//! implementation note. Nothing here authenticates a publisher, approves a
//! request, or asserts that a runtime exists: it turns declared manifest facts
//! into the canonical *maximum* a part could ask for. Binding those requests to
//! an account-authenticated signature is
//! [`crate::market::VerifiedArtifact::part_envelopes`]'s job.
//!
//! See [Extensions](https://github.com/agent-harbor/agent-harbor/blob/dev/specs/Public/Extensions.md#capability-bearing-parts-and-grants).

use anyhow::{Result, bail};

use ah_domain_types::McpTransportType;
use ah_domain_types::active_proxy::AmbientFacility;

use crate::capability::{
    CapabilityName as N, CapabilityRequest, CapabilityScope as S, PartType, validate_identifier,
};
use crate::schema::{Credential, Extension, InjectTarget, McpServer};

/// One capability-bearing part of an Extension together with the complete set of
/// requests derived from its declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartRequests {
    /// Closed part discriminator; a type change is an identity change.
    pub part_type: PartType,
    /// Part identifier, unique within `part_type` for this Extension.
    pub part_id: String,
    /// Canonical registry-v1 requests, before any approval or runtime term.
    pub requests: Vec<CapabilityRequest>,
}

fn request(name: N, scope: S, required: bool, reason: &str) -> CapabilityRequest {
    CapabilityRequest {
        name,
        scope,
        required,
        reason: reason.to_string(),
    }
}

/// Reject a part identifier that cannot address a grant unambiguously.
///
/// A part whose identifier is not a portable token could not be keyed in the
/// `extensions` fragment without inventing an escaping scheme, and two different
/// declarations could then collapse onto one stored grant. Refusing is the
/// fail-closed choice: silently skipping the part would install capability-
/// bearing content that no grant gate can ever address.
fn part_id(kind: &str, value: &str) -> Result<String> {
    if validate_identifier(value).is_err() {
        bail!(
            "{kind} part identifier '{value}' is not a portable grant identifier (ASCII \
             alphanumerics, '.', '_' and '-', starting alphanumeric); it cannot be addressed by a \
             per-part capability grant"
        );
    }
    Ok(value.to_string())
}

/// The exact DNS host and TCP port an `http`/`sse` MCP server reaches.
///
/// Deliberately a strict parser rather than a general URL library: a request is
/// an authorization input, so anything ambiguous (userinfo, IP literals, IPv6
/// brackets, a missing host) must fail closed instead of being normalized into
/// a potentially broader endpoint. Default ports follow RFC 9110 §4.2.
fn endpoint(url: &str) -> Result<(String, u16)> {
    let (scheme_port, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (443u16, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (80u16, rest)
    } else {
        bail!("MCP server URL '{url}' must use an explicit http:// or https:// scheme");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') || authority.contains('[') {
        bail!(
            "MCP server URL '{url}' must name a bare DNS authority (no credentials, no IPv6 \
             literal)"
        );
    }
    match authority.split_once(':') {
        Some((host, port)) => {
            let port: u16 = port
                .parse()
                .map_err(|_| anyhow::anyhow!("MCP server URL '{url}' has a non-numeric port"))?;
            Ok((host.to_string(), port))
        }
        None => Ok((authority.to_string(), scheme_port)),
    }
}

/// Requests implied by one `[[credentials]]` entry.
///
/// `secret.use` is the brokered authority to *use* the named secret. An
/// `env:`/`file:` injection additionally materializes the plaintext inside the
/// sandbox, which registry v1 models as the separate, never-implied
/// `secret.plaintext.read`; a `keychain:` target hands over a store entry and
/// therefore does not request plaintext.
fn credential_requests(credential: &Credential) -> Result<PartRequests> {
    let id = part_id("credential", &credential.name)?;
    let mut requests = vec![request(
        N::SecretUse,
        S::Named { id: id.clone() },
        true,
        "Declared credential is resolved and injected by this Extension",
    )];
    if matches!(
        credential.inject_as,
        InjectTarget::Env(_) | InjectTarget::File(_)
    ) {
        requests.push(request(
            N::PlaintextRead,
            S::Named { id: id.clone() },
            true,
            "Credential is injected as plaintext into the agent sandbox",
        ));
    }
    Ok(PartRequests {
        part_type: PartType::Credential,
        part_id: id,
        requests,
    })
}

/// Requests implied by one `[[mcp_servers]]` entry.
///
/// A remote transport requests exactly the endpoint it reaches. A local
/// transport spawns a process from the host's ambient environment, which is the
/// `process.ambient` facility set — not `process.execute`, because the manifest
/// declares a command string, never a verified executable digest.
fn mcp_requests(server: &McpServer) -> Result<PartRequests> {
    let id = part_id("MCP server", &server.name)?;
    let mut requests = Vec::new();
    match server.transport_type {
        McpTransportType::Http | McpTransportType::Sse => {
            let url = server.url.as_deref().ok_or_else(|| {
                anyhow::anyhow!("MCP server '{id}' declares a remote transport without a url")
            })?;
            let (host, port) = endpoint(url)?;
            requests.push(request(
                N::NetworkConnect,
                S::NetworkEndpoint { host, port },
                true,
                "Declared MCP endpoint this server reaches",
            ));
        }
        McpTransportType::Stdio | McpTransportType::Local => {
            requests.push(request(
                N::ProcessAmbient,
                S::Ambient {
                    facility: AmbientFacility::ChildProcesses,
                },
                true,
                "Local MCP transport launches the declared command",
            ));
            if server.env.as_ref().is_some_and(|env| !env.is_empty()) {
                requests.push(request(
                    N::ProcessAmbient,
                    S::Ambient {
                        facility: AmbientFacility::Environment,
                    },
                    true,
                    "Declared environment is handed to the MCP server process",
                ));
            }
        }
    }
    Ok(PartRequests {
        part_type: PartType::McpServer,
        part_id: id,
        requests,
    })
}

/// Every capability-bearing part of `extra`, in closed-registry order.
///
/// Skills and other non-part payload carry no request here; they are governed by
/// the package subject (`PartType::Payload` / `package`) used by
/// [`crate::update_policy`]. Derivation fails closed: an unaddressable part
/// identifier or an unparseable endpoint aborts rather than yielding an Extension
/// with silently ungated content.
pub fn derive_part_requests(extra: &Extension) -> Result<Vec<PartRequests>> {
    let manifest = &extra.manifest;
    let mut parts = Vec::new();
    for credential in &manifest.credentials {
        parts.push(credential_requests(credential)?);
    }
    for server in &manifest.mcp_servers {
        parts.push(mcp_requests(server)?);
    }
    for plugin in &manifest.plugins {
        let id = part_id("agent-native plugin", &plugin.name)?;
        parts.push(PartRequests {
            part_type: PartType::AgentNative,
            part_id: id,
            requests: vec![request(
                N::PackagedCodeExecute,
                S::PackagedCode {},
                true,
                "Third-party agent loads this packaged plugin",
            )],
        });
    }
    for ui in &manifest.ui_plugins {
        let id = part_id("UI plugin", &ui.path)?;
        parts.push(PartRequests {
            part_type: PartType::UiPlugin,
            part_id: id.clone(),
            requests: vec![
                request(
                    N::PackagedCodeExecute,
                    S::PackagedCode {},
                    true,
                    "Plugin Host loads this packaged UI plugin",
                ),
                request(
                    N::UiViewRead,
                    S::Named { id },
                    false,
                    "Optional read access to the plugin's own data view",
                ),
            ]
            .into_iter()
            // The intent forms its `ah-plugin.json` requests (INT-AREQ5).
            .chain(extra.ui_plugin_intent_requests(&ui.path).iter().cloned())
            .collect(),
        });
    }
    for part in extra.active_proxy_inspection() {
        // Already-captured typed requests; never re-parsed from the source tree.
        parts.push(PartRequests {
            part_type: PartType::ActiveProxy,
            part_id: part_id("Active Proxy plugin", &part.id)?,
            requests: part.requests.clone(),
        });
    }
    Ok(parts)
}
