// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Extension-point catalog and **tier gating** (X3).
//!
//! The host defines a short catalog of extension points, each carrying a **tier**
//! — OSS core or commercial platform (`specs/Public/Plugin-Framework.md`
//! §"Extension Points", §"Targeting is explicit"). The tier is the single fact
//! that decides whether a contribution is admitted on a given deployment:
//!
//! - `panel`, `inbox-item`, `slot` are **OSS** — admitted everywhere.
//! - `activity-feed` is **commercial** — admitted only on a deployment whose
//!   platform exposes the feed, exactly as the WebUI gates `commercialAnalytics` /
//!   `promptFeed` (`webui/app/src/routes/(app)/analytics/index.tsx`).
//!
//! The gate is **structural**, not cosmetic. [`DeploymentTier::admit_plugins`]
//! filters a commercial plugin out of the loaded set on an OSS deployment, so it
//! is never even iterated on the render/fetch path — mirroring the way X2's
//! `CapabilityBroker::enabled_plugins` makes cross-tenant plugins structurally
//! absent. A commercial contribution on OSS is therefore never loaded, fetched, or
//! rendered — not merely hidden.

use crate::capabilities::TenancyScope;
use serde_json::Value;

/// The tier a surface (and thus a contribution targeting it) belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tier {
    /// OSS core — present on every deployment.
    Oss,
    /// Commercial platform — present only where the platform enables it.
    Commercial,
}

/// The host's extension-point catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionPoint {
    Panel,
    InboxItem,
    ActivityFeed,
    Slot,
}

impl ExtensionPoint {
    /// The tier of this extension point. Only `activity-feed` is commercial.
    pub fn tier(self) -> Tier {
        match self {
            ExtensionPoint::ActivityFeed => Tier::Commercial,
            ExtensionPoint::Panel | ExtensionPoint::InboxItem | ExtensionPoint::Slot => Tier::Oss,
        }
    }

    /// The manifest `contributes` key that targets this extension point.
    pub fn manifest_key(self) -> &'static str {
        match self {
            ExtensionPoint::Panel => "panels",
            ExtensionPoint::InboxItem => "inboxItems",
            ExtensionPoint::ActivityFeed => "activityFeed",
            ExtensionPoint::Slot => "slots",
        }
    }

    /// Parse the extension point a manifest `contributes` key targets.
    pub fn from_manifest_key(key: &str) -> Option<Self> {
        match key {
            "panels" => Some(ExtensionPoint::Panel),
            "inboxItems" => Some(ExtensionPoint::InboxItem),
            "activityFeed" => Some(ExtensionPoint::ActivityFeed),
            "slots" => Some(ExtensionPoint::Slot),
            _ => None,
        }
    }

    /// Every extension point, for iteration.
    pub fn all() -> [ExtensionPoint; 4] {
        [
            ExtensionPoint::Panel,
            ExtensionPoint::InboxItem,
            ExtensionPoint::ActivityFeed,
            ExtensionPoint::Slot,
        ]
    }
}

/// The set of extension points a plugin's manifest targets, derived from its
/// `contributes` object. This is what makes "targeting explicit": a plugin that
/// targets *any* commercial-tier point is a commercial plugin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginTargets {
    pub panel: bool,
    pub inbox_item: bool,
    pub activity_feed: bool,
    pub slot: bool,
}

impl PluginTargets {
    /// Derive the targets from a manifest `contributes` object. A key is counted
    /// as targeted when it is present with a non-empty array value.
    pub fn from_contributes(contributes: &Value) -> Self {
        let mut t = PluginTargets::default();
        let Some(obj) = contributes.as_object() else {
            return t;
        };
        let has = |key: &str| {
            obj.get(key)
                .map(|v| match v {
                    Value::Array(a) => !a.is_empty(),
                    Value::Null => false,
                    _ => true,
                })
                .unwrap_or(false)
        };
        t.panel = has("panels");
        t.inbox_item = has("inboxItems");
        t.activity_feed = has("activityFeed");
        t.slot = has("slots");
        t
    }

    /// Derive the targets from a full manifest (reads its `contributes` field).
    pub fn from_manifest(manifest: &Value) -> Self {
        manifest.get("contributes").map(Self::from_contributes).unwrap_or_default()
    }

    /// Whether the plugin targets any extension point.
    pub fn any(&self) -> bool {
        self.panel || self.inbox_item || self.activity_feed || self.slot
    }

    /// The extension points targeted, in catalog order.
    pub fn points(&self) -> Vec<ExtensionPoint> {
        let mut out = Vec::new();
        if self.panel {
            out.push(ExtensionPoint::Panel);
        }
        if self.inbox_item {
            out.push(ExtensionPoint::InboxItem);
        }
        if self.activity_feed {
            out.push(ExtensionPoint::ActivityFeed);
        }
        if self.slot {
            out.push(ExtensionPoint::Slot);
        }
        out
    }

    /// Whether the plugin targets **any** commercial-tier extension point — the
    /// definition of a commercial plugin.
    pub fn is_commercial(&self) -> bool {
        self.points().iter().any(|p| p.tier() == Tier::Commercial)
    }
}

/// One parsed contribution entry with its extension point and declared
/// **tenancy scope** (X9b). The scope decides which tier the host runs the
/// contribution in: `shared` (once, tenant-agnostic, its rendered/computed output
/// reused across tenants) or `tenant` (per-tenant, the default).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopedContribution {
    /// The extension point this entry targets.
    pub point: ExtensionPoint,
    /// The contribution `id`, if the entry carried one.
    pub id: Option<String>,
    /// The declared tenancy scope (default [`TenancyScope::Tenant`]).
    pub scope: TenancyScope,
}

/// Parse every contribution in a manifest's `contributes` object, pairing each
/// with its declared `scope` (`"shared"` | `"tenant"`; default `tenant`).
///
/// Additive and forward-compatible: an entry that never sets `scope` is reported
/// at [`TenancyScope::Tenant`], preserving pre-X9b behavior. Entries under unknown
/// `contributes` keys are ignored.
pub fn scoped_contributions(manifest: &Value) -> Vec<ScopedContribution> {
    let Some(contributes) = manifest.get("contributes").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for point in ExtensionPoint::all() {
        let Some(entries) = contributes.get(point.manifest_key()).and_then(Value::as_array) else {
            continue;
        };
        for entry in entries {
            out.push(ScopedContribution {
                point,
                id: entry.get("id").and_then(Value::as_str).map(str::to_string),
                scope: TenancyScope::from_manifest(entry),
            });
        }
    }
    out
}

/// The tier of the running deployment: OSS core, or the commercial platform.
///
/// Mirrors the WebUI's `capabilities().promptFeed === true` gate: on OSS the
/// commercial payload is never fetched and commercial surfaces never rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeploymentTier {
    /// Whether the commercial platform surfaces (activity feed) are enabled.
    commercial: bool,
}

impl DeploymentTier {
    /// An OSS deployment: commercial extension points are never admitted.
    pub fn oss() -> Self {
        Self { commercial: false }
    }

    /// A commercial platform deployment: every tier is admitted.
    pub fn commercial() -> Self {
        Self { commercial: true }
    }

    /// Whether this deployment exposes commercial surfaces.
    pub fn is_commercial(self) -> bool {
        self.commercial
    }

    /// Whether a contribution to `point` may be loaded/fetched/rendered here.
    pub fn admits(self, point: ExtensionPoint) -> bool {
        match point.tier() {
            Tier::Oss => true,
            Tier::Commercial => self.commercial,
        }
    }

    /// Whether a plugin with these `targets` may be loaded at all on this
    /// deployment. A commercial plugin is refused outright on OSS.
    pub fn admits_plugin(self, targets: &PluginTargets) -> bool {
        !targets.is_commercial() || self.commercial
    }

    /// Structurally filter a set of loaded plugin manifests down to the ones this
    /// deployment admits. On OSS, commercial plugins are dropped from the returned
    /// set — so the render/fetch loop never iterates them, never opens a
    /// contribution, and never fetches their data. Each input is
    /// `(plugin_id, manifest_json)`; the output preserves input order.
    pub fn admit_plugins<'a, I>(self, plugins: I) -> Vec<(String, Value)>
    where
        I: IntoIterator<Item = (&'a str, &'a Value)>,
    {
        plugins
            .into_iter()
            .filter(|(_, manifest)| self.admits_plugin(&PluginTargets::from_manifest(manifest)))
            .map(|(id, manifest)| (id.to_string(), manifest.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_activity_feed_is_commercial() {
        assert_eq!(ExtensionPoint::Panel.tier(), Tier::Oss);
        assert_eq!(ExtensionPoint::InboxItem.tier(), Tier::Oss);
        assert_eq!(ExtensionPoint::Slot.tier(), Tier::Oss);
        assert_eq!(ExtensionPoint::ActivityFeed.tier(), Tier::Commercial);
    }

    #[test]
    fn targets_parse_and_classify() {
        let repo_stats =
            json!({ "contributes": { "panels": [{"id":"o"}], "inboxItems": [{"id":"r"}] } });
        let t = PluginTargets::from_manifest(&repo_stats);
        assert!(t.panel && t.inbox_item);
        assert!(!t.is_commercial());

        let work_activity = json!({ "contributes": { "activityFeed": [{"id":"u"}] } });
        assert!(PluginTargets::from_manifest(&work_activity).is_commercial());
    }

    #[test]
    fn oss_deployment_drops_commercial_plugins_structurally() {
        let repo_stats = json!({ "contributes": { "inboxItems": [{"id":"r"}] } });
        let work_activity = json!({ "contributes": { "activityFeed": [{"id":"u"}] } });
        let plugins = vec![
            ("repo-stats", &repo_stats),
            ("work-activity", &work_activity),
        ];

        let oss = DeploymentTier::oss().admit_plugins(plugins.clone());
        assert_eq!(
            oss.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
            vec!["repo-stats"]
        );

        let plat = DeploymentTier::commercial().admit_plugins(plugins);
        assert_eq!(plat.len(), 2);
    }
}
