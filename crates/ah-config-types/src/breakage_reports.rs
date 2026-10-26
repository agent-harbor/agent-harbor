// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Configuration types for the `[breakage-reports]` section
//! (`specs/Breakage-Ingestion-API.md` § Configuration keys).
//!
//! ```toml
//! [breakage-reports]
//! enabled = false        # send reports to the Agent Harbor maintainers
//! dry-run = false        # build, aggregate and log, never send
//! # endpoint = "https://<hosted ingest origin>/api/v1/breakage-reports"
//! # subsystems = ["account-limits"]
//! ```
//!
//! Every key is **security-critical** (`crate::policy_floor`): `enabled`
//! (`BoolSafe(false)`), `dry-run` (`BoolSafe(true)`), `endpoint`
//! (`TrustedScopesOnly`) and `subsystems` (`GrowIsRelaxing`). Ordinary
//! precedence ranks a repository's `.agents/config.toml` above the user's own
//! file, so without the floor a cloned repository could turn reporting on or
//! point the endpoint (and with it the installation token) at its own server.
//!
//! The generic loader does not apply the floor. [`resolve_breakage_reports`]
//! does, from the per-layer sections ([`BreakageReportsLayer`]), and the
//! client runtime's consent gate (`ah_breakage_report::client::ConsentGate`)
//! is its only caller: no other code reads these keys.
//!
//! An administrator forces reporting off by pinning the key in the system file
//! (`enforced = ["breakage-reports.enabled"]` with `enabled = false`). There is
//! no force-on: an enforced `true` still sends nothing without the operator's
//! consent receipt.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::policy_floor::{
    KeyRequest, PolicyFloorReport, ScopeRef, SecurityCriticalKey, SecurityValue, SessionPolicy,
    apply_policy_floor,
};

/// The section's top-level key.
pub const SECTION: &str = "breakage-reports";

/// The compiled-in ingest endpoint.
///
/// `None` until the hosted ingest origin is decided
/// (`specs/Breakage-Ingestion-API.md` § Open Questions, item 1): with no
/// trusted `endpoint`, nothing is sent.
pub const DEFAULT_ENDPOINT: Option<&str> = None;

/// The `[breakage-reports]` section of one configuration layer.
///
/// Every field is an `Option`: `None` means "this layer did not set it", so a
/// layer takes part in the floor only for the keys it names.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
#[serde(deny_unknown_fields)]
pub struct BreakageReportsConfig {
    /// Send breakage reports to the Agent Harbor maintainers. Off by default.
    /// Set by `ah breakage-reports enable`, which also records consent; `true`
    /// without a consent receipt sends nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Build, aggregate and log reports, but never send them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    /// The ingest endpoint (the report route; registration and deletion are
    /// below it). Honoured only from trusted scopes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Subsystems allowed to report; absent means every registered one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subsystems: Option<Vec<String>>,
}

/// One configuration layer's `[breakage-reports]` section and the scope it
/// came from, lowest precedence first in a slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakageReportsLayer {
    /// The layer's scope, with the trust tier it was loaded at.
    pub scope: ScopeRef,
    /// What the layer set.
    pub section: BreakageReportsConfig,
}

impl BreakageReportsLayer {
    /// The section of a whole layer document (one `config_core::ResolvedLayer`'s
    /// `json`), or `None` when the layer has no `[breakage-reports]` table.
    ///
    /// A malformed section is an error, not an absence: a layer that tried to
    /// set a key and failed must not silently fall back to a lower layer.
    /// The schema gate refuses such a layer at load time anyway.
    pub fn from_layer_document(
        scope: ScopeRef,
        document: &serde_json::Value,
    ) -> Result<Option<Self>, serde_json::Error> {
        let Some(section) = document.get(SECTION) else {
            return Ok(None);
        };
        if section.is_null() {
            return Ok(None);
        }
        let section = BreakageReportsConfig::deserialize(section)?;
        Ok(Some(Self { scope, section }))
    }
}

/// The four keys after the policy floor and the administrator's pins.
#[derive(Debug, Clone)]
pub struct ResolvedBreakageReports {
    /// The effective `enabled` (off unless a trusted scope turned it on).
    pub enabled: bool,
    /// Whether `breakage-reports.enabled` is pinned by an `enforced` entry.
    /// With `enabled == false` this is the administrator's force-off.
    pub enabled_enforced: bool,
    /// The effective `dry-run`.
    pub dry_run: bool,
    /// The effective endpoint, as configured (the client validates it); `None`
    /// when no trusted scope set one and there is no compiled-in default.
    pub endpoint: Option<String>,
    /// The effective subsystem allow-list; `None` is every registered one.
    pub subsystems: Option<Vec<String>>,
    /// The floor's rows, for `ah breakage-reports status` and
    /// `ah config --explain-security` style explanations.
    pub floor: PolicyFloorReport,
}

/// The keys in the order [`resolve_breakage_reports`] evaluates them.
const KEYS: [SecurityCriticalKey; 4] = [
    SecurityCriticalKey::BreakageReportsEnabled,
    SecurityCriticalKey::BreakageReportsDryRun,
    SecurityCriticalKey::BreakageReportsEndpoint,
    SecurityCriticalKey::BreakageReportsSubsystems,
];

/// Resolve the section's keys from its per-layer values through
/// [`apply_policy_floor`], honouring the administrator's pins.
///
/// `layers` are lowest precedence first, as `config_core::Resolved::layers`
/// lists them. `enforced` is the set of pinned dotted keys
/// (`config_core::Provenance::enforced`). `config-core` already masks a pinned
/// key out of every higher layer; this function does not rely on that: for a
/// pinned key (or a pinned `breakage-reports` table) only the lowest layer
/// naming it is read, which is the value the pin binds.
pub fn resolve_breakage_reports(
    layers: &[BreakageReportsLayer],
    enforced: &BTreeSet<String>,
) -> ResolvedBreakageReports {
    let pinned =
        |key: SecurityCriticalKey| enforced.contains(key.dotted()) || enforced.contains(SECTION);
    let requests: Vec<KeyRequest> = KEYS
        .iter()
        .map(|&key| {
            let mut history: Vec<(ScopeRef, SecurityValue)> = layers
                .iter()
                .filter_map(|layer| value_of(key, &layer.section).map(|v| (layer.scope.clone(), v)))
                .collect();
            if pinned(key) {
                history.truncate(1);
            }
            KeyRequest { key, history }
        })
        .collect();
    // The grant floor of these keys is `LatticeOnly`, so the session policy
    // changes nothing; no third-party grant is involved in reporting.
    let floor = apply_policy_floor(&requests, SessionPolicy::UNRESTRICTED);

    let effective = |key: SecurityCriticalKey| floor.row(key).and_then(|row| row.effective.clone());
    // A refused or mis-shaped value falls back to the key's safe reading.
    let enabled = matches!(
        effective(SecurityCriticalKey::BreakageReportsEnabled),
        Some(SecurityValue::Bool(true))
    );
    let dry_run = !matches!(
        effective(SecurityCriticalKey::BreakageReportsDryRun),
        None | Some(SecurityValue::Bool(false))
    );
    let endpoint = match effective(SecurityCriticalKey::BreakageReportsEndpoint) {
        Some(SecurityValue::Text(text)) => Some(text),
        Some(_) => None,
        None => DEFAULT_ENDPOINT.map(str::to_string),
    };
    let subsystems = match effective(SecurityCriticalKey::BreakageReportsSubsystems) {
        Some(SecurityValue::List(items)) => Some(items),
        // Any other shape permits nothing rather than everything.
        Some(_) => Some(Vec::new()),
        None => None,
    };
    let refused = floor.first_refusal().is_some();
    ResolvedBreakageReports {
        enabled: enabled && !refused,
        enabled_enforced: pinned(SecurityCriticalKey::BreakageReportsEnabled),
        dry_run: dry_run || refused,
        endpoint,
        subsystems,
        floor,
    }
}

/// The floor's value of `key` in one layer's section, if the layer set it.
fn value_of(key: SecurityCriticalKey, section: &BreakageReportsConfig) -> Option<SecurityValue> {
    match key {
        SecurityCriticalKey::BreakageReportsEnabled => section.enabled.map(SecurityValue::Bool),
        SecurityCriticalKey::BreakageReportsDryRun => section.dry_run.map(SecurityValue::Bool),
        SecurityCriticalKey::BreakageReportsEndpoint => {
            section.endpoint.clone().map(SecurityValue::Text)
        }
        SecurityCriticalKey::BreakageReportsSubsystems => {
            section.subsystems.clone().map(SecurityValue::List)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy_floor::ConfigScopeTier;

    #[test]
    fn test_breakage_reports_defaults_off() {
        let resolved = resolve_breakage_reports(&[], &BTreeSet::new());
        assert!(!resolved.enabled);
        assert!(!resolved.dry_run);
        assert!(!resolved.enabled_enforced);
        assert_eq!(resolved.endpoint.as_deref(), DEFAULT_ENDPOINT);
        assert_eq!(resolved.subsystems, None);
    }

    #[test]
    fn test_breakage_reports_section_parses_and_refuses_unknown_keys() {
        let document = serde_json::json!({
            "breakage-reports": {
                "enabled": true,
                "dry-run": false,
                "endpoint": "https://ingest.example.com/api/v1/breakage-reports",
                "subsystems": ["account-limits"]
            }
        });
        let scope = ScopeRef::new("user", ConfigScopeTier::Configured);
        let layer = BreakageReportsLayer::from_layer_document(scope.clone(), &document)
            .expect("parses")
            .expect("present");
        assert_eq!(layer.section.enabled, Some(true));
        assert_eq!(
            layer.section.subsystems.as_deref(),
            Some(&["account-limits".to_string()][..])
        );
        let unknown = serde_json::json!({ "breakage-reports": { "enable": true } });
        assert!(BreakageReportsLayer::from_layer_document(scope.clone(), &unknown).is_err());
        let absent = serde_json::json!({ "ui": "tui" });
        assert_eq!(
            BreakageReportsLayer::from_layer_document(scope, &absent).expect("parses"),
            None
        );
    }
}
