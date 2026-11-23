// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X6 — Extras marketplace packaging: the extra bundle (`ah-extra.json`) and
//! per-plugin manifest (`ah-plugin.json`), with **install-time version-
//! compatibility checks** and **capability-grant** flow.
//!
//! Installing an extra installs each part into the right place; this module owns
//! the plugin part of that flow (the agent-skill/asset parts are enumerated but
//! delegated to `ah-agents`). Two things gate an install:
//!
//! 1. **Version compatibility.** A plugin declares the protocol version it was
//!    built against and the service interfaces it `provides`/`consumes`. The host
//!    exposes what it can satisfy ([`HostContract`]). If the plugin needs a
//!    protocol major the host does not speak, a protocol minor newer than the
//!    host's, or a *known* interface at a major/minor the host cannot broker, the
//!    install is **rejected** ([`InstallError`]) — the plugin is never enabled.
//! 2. **Capability grants.** The capabilities a plugin requests are surfaced for
//!    an explicit grant decision ([`InstallPlan::requested_capabilities`]); only
//!    an approved install is recorded into the [`CapabilityBroker`], and only the
//!    approved grants are honored at call time. Declining aborts the install.
//!
//! Enable/disable are the presence/absence of a `(tenant, plugin)` install row in
//! the broker, so a disabled plugin is *structurally* unable to authorize any
//! capability — the same isolation invariant X2 established.

use crate::capabilities::{CapabilityBroker, CapabilityGrants, TenantId};
use crate::messages::{PROTOCOL_MAJOR, PROTOCOL_MINOR};
use crate::plugin_options::{OptionDeclError, declared_options};
use crate::services::{InterfaceVersion, VersionReq};
use serde_json::Value;
use std::collections::BTreeMap;

// ---------------------------------------------------------------------------
// What the host can satisfy.
// ---------------------------------------------------------------------------

/// The contract surface a host build can satisfy at install time: the protocol
/// version it speaks and the service interfaces it can broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostContract {
    /// The host's protocol major.
    pub protocol_major: u32,
    /// The host's highest protocol minor.
    pub protocol_minor: u32,
    /// Host-brokered service interfaces: name → the highest version the host can
    /// broker (same major, at-least this minor).
    pub interfaces: BTreeMap<String, InterfaceVersion>,
}

impl HostContract {
    /// The frozen v1 host contract: protocol 1.2, brokering the two promoted
    /// service interfaces at their frozen versions.
    pub fn v1() -> Self {
        let mut interfaces = BTreeMap::new();
        interfaces.insert("forge.provider".to_string(), InterfaceVersion::new(1, 2));
        interfaces.insert("ci.provider".to_string(), InterfaceVersion::new(1, 0));
        Self {
            protocol_major: PROTOCOL_MAJOR,
            protocol_minor: PROTOCOL_MINOR,
            interfaces,
        }
    }
}

// ---------------------------------------------------------------------------
// Errors, plan, and the extra envelope.
// ---------------------------------------------------------------------------

/// Why an install was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InstallError {
    /// The plugin needs a protocol version the host cannot satisfy (wrong major,
    /// or a minor newer than the host understands).
    #[error("plugin `{plugin}` requires protocol {required} but host speaks {host}")]
    IncompatibleProtocol {
        plugin: String,
        required: String,
        host: String,
    },
    /// The plugin needs a *known* host-brokered interface at a version the host
    /// cannot satisfy.
    #[error(
        "plugin `{plugin}` requires interface `{interface}` {required} but host brokers {host}"
    )]
    IncompatibleInterface {
        plugin: String,
        interface: String,
        required: String,
        host: String,
    },
    /// The manifest is malformed (no id).
    #[error("plugin manifest is missing a string `id`")]
    MalformedManifest,
    /// A requested capability grant was declined, so the install was aborted.
    #[error("install of `{plugin}` aborted: capability `{capability}` was not granted")]
    CapabilityDenied { plugin: String, capability: String },
    /// The manifest's `options` declaration is invalid (an unknown type,
    /// `secret-ref`, a duplicate key, a `default` invalid for its type, ...;
    /// `specs/Plugin-Framework.md` § Plugin Options). The error names the
    /// option.
    #[error(transparent)]
    InvalidOptions(#[from] OptionDeclError),
}

/// The parsed extra bundle (`ah-extra.json`): a marketplace entry that may bundle
/// plugins, agent skills/plugin files, and assets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraBundle {
    pub id: String,
    pub version: String,
    /// Relative dirs of the plugins this extra bundles.
    pub plugins: Vec<String>,
    /// Agent skill/plugin-file parts installed into the agent adapter layer.
    pub agent_skills: Vec<String>,
    /// Supporting asset parts (icons, docs, default config).
    pub assets: Vec<String>,
}

impl ExtraBundle {
    /// Parse an `ah-extra.json` value. Missing `parts` sections default to empty.
    pub fn parse(extra: &Value) -> Option<Self> {
        let id = extra.get("id")?.as_str()?.to_string();
        let version = extra.get("version").and_then(Value::as_str).unwrap_or("0.0.0").to_string();
        let parts = extra.get("parts");
        let list = |key: &str| -> Vec<String> {
            parts
                .and_then(|p| p.get(key))
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|v| v.as_str()).map(str::to_string).collect())
                .unwrap_or_default()
        };
        Some(Self {
            id,
            version,
            plugins: list("plugins"),
            agent_skills: list("agentSkills"),
            assets: list("assets"),
        })
    }
}

/// An install plan produced by the compatibility check: it carries the grants the
/// plugin will hold once approved, and the human-readable list of capabilities
/// surfaced for the grant decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallPlan {
    pub plugin_id: String,
    /// The capabilities the plugin requested, as grant-prompt labels
    /// (e.g. `"secrets:forge_token"`, `"network:api.github.com"`).
    pub requested_capabilities: Vec<String>,
    /// The concrete grants (snapshotted at install) once approved.
    pub grants: CapabilityGrants,
}

// ---------------------------------------------------------------------------
// Version compatibility.
// ---------------------------------------------------------------------------

/// Parse a plugin's required protocol version from its manifest `protocol` field
/// (`"1"`, `"1.2"`). Absent means "same major as the host" (minor 0).
fn required_protocol(manifest: &Value, host: &HostContract) -> (u32, u32) {
    match manifest.get("protocol").and_then(Value::as_str) {
        Some(s) => InterfaceVersion::parse(s)
            .map(|v| (v.major, v.minor))
            .unwrap_or((host.protocol_major, 0)),
        None => (host.protocol_major, 0),
    }
}

/// The requested capabilities of a manifest, as stable grant-prompt labels.
pub fn requested_capabilities(caps: &Value) -> Vec<String> {
    let mut out = Vec::new();
    let Some(obj) = caps.as_object() else {
        return out;
    };
    if obj
        .get("data")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|v| v == "read"))
    {
        out.push("data.read".to_string());
    }
    if obj.get("timeseries").and_then(Value::as_bool).unwrap_or(false) {
        out.push("timeseries".to_string());
    }
    if let Some(secrets) = obj.get("secrets").and_then(Value::as_array) {
        for s in secrets.iter().filter_map(Value::as_str) {
            out.push(format!("secrets:{s}"));
        }
    }
    if let Some(network) = obj.get("network").and_then(Value::as_array) {
        for h in network.iter().filter_map(Value::as_str) {
            out.push(format!("network:{h}"));
        }
    }
    if obj.get("webhook").and_then(Value::as_bool).unwrap_or(false) {
        out.push("webhook".to_string());
    }
    if obj.get("poll").and_then(Value::as_bool).unwrap_or(false) {
        out.push("poll".to_string());
    }
    // Protocol 1.3: read-only visibility of the tenant's sessions, prompted
    // for on its own (never folded into `data.read`).
    if obj
        .get("sessions")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|v| v == "read"))
    {
        out.push("sessions.read".to_string());
    }
    out
}

/// Check a single interface requirement (`{ interface, version }`) against the
/// host. Only *known* host-brokered interfaces are gated; a plugin-defined
/// interface the host does not know is left to the plugin layer (interface
/// ownership) and never blocks an install.
fn check_interface(
    plugin_id: &str,
    interface: &str,
    version: &str,
    host: &HostContract,
) -> Result<(), InstallError> {
    let Some(host_ver) = host.interfaces.get(interface) else {
        return Ok(()); // plugin-defined / unknown interface: not host-gated
    };
    let req = VersionReq::parse(version).ok_or_else(|| InstallError::IncompatibleInterface {
        plugin: plugin_id.to_string(),
        interface: interface.to_string(),
        required: version.to_string(),
        host: host_ver.to_string(),
    })?;
    if req.matches(*host_ver) {
        Ok(())
    } else {
        Err(InstallError::IncompatibleInterface {
            plugin: plugin_id.to_string(),
            interface: interface.to_string(),
            required: version.to_string(),
            host: host_ver.to_string(),
        })
    }
}

/// Build an install plan for a plugin manifest against a host contract, running
/// every version-compatibility check. On success the plan surfaces the requested
/// capabilities for a grant decision; it does **not** yet enable the plugin — see
/// [`commit_install`]. On any incompatibility it returns an [`InstallError`] and
/// the plugin is never enabled.
pub fn plan_install(host: &HostContract, manifest: &Value) -> Result<InstallPlan, InstallError> {
    let plugin_id = manifest
        .get("id")
        .and_then(Value::as_str)
        .ok_or(InstallError::MalformedManifest)?
        .to_string();

    // Protocol: same major, host minor must be >= required minor.
    let (req_major, req_minor) = required_protocol(manifest, host);
    let compatible_protocol = req_major == host.protocol_major && host.protocol_minor >= req_minor;
    if !compatible_protocol {
        return Err(InstallError::IncompatibleProtocol {
            plugin: plugin_id,
            required: format!("{req_major}.{req_minor}"),
            host: format!("{}.{}", host.protocol_major, host.protocol_minor),
        });
    }

    // Every consumed and provided interface must be satisfiable when the host
    // knows it.
    for key in ["consumes", "provides"] {
        if let Some(arr) = manifest.get(key).and_then(Value::as_array) {
            for entry in arr {
                let Some(interface) = entry.get("interface").and_then(Value::as_str) else {
                    continue;
                };
                let version = entry.get("version").and_then(Value::as_str).unwrap_or("^1");
                check_interface(&plugin_id, interface, version, host)?;
            }
        }
    }

    // The declared options must be valid: a plugin whose settings schema is
    // broken is never enabled, rather than failing when its values resolve.
    declared_options(&plugin_id, manifest)?;

    let caps = manifest.get("capabilities").cloned().unwrap_or(Value::Null);
    Ok(InstallPlan {
        plugin_id,
        requested_capabilities: requested_capabilities(&caps),
        grants: CapabilityGrants::from_manifest(&caps),
    })
}

/// Commit a compatible install for a tenant, prompting for each requested
/// capability via `approve`. If the user declines **any** requested capability,
/// the install is aborted and **nothing** is recorded — a disabled plugin cannot
/// authorize anything. On full approval the grants are snapshotted into the
/// broker (the plugin becomes enabled for the tenant).
pub fn commit_install(
    broker: &mut CapabilityBroker,
    tenant: TenantId,
    plan: &InstallPlan,
    approve: impl Fn(&str) -> bool,
) -> Result<(), InstallError> {
    for capability in &plan.requested_capabilities {
        if !approve(capability) {
            return Err(InstallError::CapabilityDenied {
                plugin: plan.plugin_id.clone(),
                capability: capability.clone(),
            });
        }
    }
    broker.install(tenant, plan.plugin_id.clone(), plan.grants.clone());
    Ok(())
}

/// Disable (uninstall) a plugin for a tenant: drop the install row so the plugin
/// can no longer authorize any capability. Returns whether a row was removed.
pub fn disable(broker: &mut CapabilityBroker, tenant: &TenantId, plugin: &str) -> bool {
    broker.remove(tenant, plugin)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn github_manifest() -> Value {
        json!({
            "id": "github",
            "version": "1.2.0",
            "protocol": "1",
            "provides": [{ "interface": "forge.provider", "version": "1.2", "impl": "GithubForge" }],
            "capabilities": { "network": ["api.github.com"], "secrets": ["forge_token"], "webhook": true }
        })
    }

    #[test]
    fn compatible_plugin_installs_and_records_grants() {
        let host = HostContract::v1();
        let plan = plan_install(&host, &github_manifest()).expect("compatible");
        assert!(plan.requested_capabilities.contains(&"secrets:forge_token".to_string()));

        let mut broker = CapabilityBroker::new();
        commit_install(&mut broker, TenantId::new("t1"), &plan, |_| true).expect("granted");
        assert!(broker.is_enabled(&TenantId::new("t1"), "github"));
    }

    #[test]
    fn incompatible_protocol_is_rejected() {
        let host = HostContract::v1();
        let mut m = github_manifest();
        m["protocol"] = json!("2");
        assert!(matches!(
            plan_install(&host, &m),
            Err(InstallError::IncompatibleProtocol { .. })
        ));
    }

    #[test]
    fn incompatible_interface_major_is_rejected() {
        let host = HostContract::v1();
        let mut m = github_manifest();
        m["provides"] = json!([{ "interface": "forge.provider", "version": "^2" }]);
        assert!(matches!(
            plan_install(&host, &m),
            Err(InstallError::IncompatibleInterface { .. })
        ));
    }

    #[test]
    fn declined_grant_aborts_install() {
        let host = HostContract::v1();
        let plan = plan_install(&host, &github_manifest()).unwrap();
        let mut broker = CapabilityBroker::new();
        let r = commit_install(&mut broker, TenantId::new("t1"), &plan, |c| {
            c != "secrets:forge_token"
        });
        assert!(matches!(r, Err(InstallError::CapabilityDenied { .. })));
        assert!(!broker.is_enabled(&TenantId::new("t1"), "github"));
    }

    #[test]
    fn extra_bundle_parses_parts() {
        let extra = json!({
            "id": "repo-stats",
            "version": "0.3.0",
            "parts": { "plugins": ["."], "agentSkills": ["skills/query"], "assets": ["icon.png"] }
        });
        let b = ExtraBundle::parse(&extra).unwrap();
        assert_eq!(b.plugins, vec!["."]);
        assert_eq!(b.agent_skills, vec!["skills/query"]);
        assert_eq!(b.assets, vec!["icon.png"]);
    }
}
