// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Screen activity capture: the `[screen-activity]` section (SDS15).
//!
//! Spec: `specs/Screen-Activity-Archive.md` § "SAA-AREQ5" and § "Capture
//! building blocks as implemented (SDS15)".
//!
//! ```toml
//! [screen-activity]
//! paused = false                       # true: no building block reads the screen
//!
//! [screen-activity.exclusions]
//! deny-apps = ["org.example.Vault", "keepassxc"]
//! deny-urls = ["bank.example", "https://mail.example.com/private"]
//! ```
//!
//! The section configures only what the capture building blocks may **not**
//! capture. The always-on exclusions (secure text fields, private and
//! incognito browser windows, capture-protected surfaces) have no key: they
//! cannot be turned off from any layer, so there is nothing to configure.
//!
//! **Narrow-only layering, as for SDS7.** All three keys are security-critical
//! keys of [`crate::policy_floor`] (`screen-activity.paused`,
//! `screen-activity.exclusions.deny-apps`, `…deny-urls`) and the layers are
//! folded in precedence order by [`crate::policy_floor::narrow_layer`]. A layer
//! for which [`crate::policy_floor::data_source_layer_may_widen`] is false (the
//! repository and workspace layers, and every untrusted layer) may only
//! tighten: pause capture, never resume it; add deny-list entries, never
//! remove them. Its relaxations are ignored and reported in
//! [`CaptureExclusionConfig::ignored_relaxations`]. The user's and the
//! organization's layers set the value outright. The archive is the user's
//! (or the organization's) record of the screen, which no repository owns, so
//! the same rule as for the user's data sources applies.
//!
//! The patterns are strings here. Their syntax is the capture building
//! block's (`ah_screen_activity::exclusions`), which parses them when it
//! builds its policy and refuses to capture when one is malformed: a
//! malformed deny-list entry must not silently capture what it meant to
//! exclude.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::policy_floor::{
    ConfigScopeTier, ScopeRef, SecurityCriticalKey, SecurityValue, data_source_layer_may_widen,
    narrow_layer,
};

/// The longest accepted deny-list entry: a hostile configuration cannot make
/// every capture compare against an unbounded string.
pub const MAX_PATTERN_LEN: usize = 2048;

/// The most entries a deny list may hold after folding.
pub const MAX_PATTERNS: usize = 4096;

/// `[screen-activity]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ScreenActivityConfig {
    /// While true, no capture building block reads the screen (default false).
    /// A repository or workspace layer may pause capture, never resume it.
    pub paused: Option<bool>,
    /// What the capture building blocks never capture, beyond the exclusions
    /// that are always on (secure text fields, private browser windows,
    /// capture-protected surfaces).
    pub exclusions: Option<ScreenActivityExclusionsConfig>,
    /// Opt in to archiving an agent desktop session into the `agent-session`
    /// screen-activity archive (SDS18), **off by default**. Set per launch or
    /// per profile. Enabling is the launching user's (or organization's)
    /// choice: a repository or workspace layer, and any untrusted layer, may
    /// turn it **off** but not on — see [`AgentSessionArchivePolicy`].
    pub archive_agent_sessions: Option<bool>,
    /// Enable **organization-monitored** capture into the `org-monitored`
    /// screen-activity archive (SDS19), **off by default**. This is an
    /// *organization policy* decision: only an organization/admin layer may set
    /// it, and a lower-trust layer (the monitored user's own input, or any
    /// untrusted workspace layer) can neither enable it nor silently disable it
    /// — see [`OrgMonitoringPolicy`].
    pub org_monitored: Option<bool>,
}

/// `[screen-activity.exclusions]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct ScreenActivityExclusionsConfig {
    /// Applications never captured: an application id, bundle id or
    /// application (X11 `WM_CLASS`) name, matched case-insensitively, `*`
    /// matching any run of characters.
    pub deny_apps: Option<Vec<String>>,
    /// Browser windows never captured, by URL: `host`, `host:port`,
    /// `host/path-prefix` or a full `scheme://host[:port][/path]`; a host
    /// covers its subdomains.
    pub deny_urls: Option<Vec<String>>,
}

/// The effective `[screen-activity]` configuration after every layer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CaptureExclusionConfig {
    /// Whether capture is paused.
    pub paused: bool,
    /// The application deny list, in first-seen order.
    pub deny_apps: Vec<String>,
    /// The URL deny list, in first-seen order.
    pub deny_urls: Vec<String>,
    ignored: Vec<String>,
}

impl CaptureExclusionConfig {
    /// Fold the `[screen-activity]` section of every layer, lowest precedence
    /// first. A layer's section that does not parse fails the whole
    /// resolution: the caller must then refuse to capture rather than run
    /// with a deny list it could not read.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        let mut paused: Option<SecurityValue> = None;
        let mut deny_apps: Option<SecurityValue> = None;
        let mut deny_urls: Option<SecurityValue> = None;
        let mut ignored = Vec::new();
        for (tag, tier, document) in layers {
            let Some(section) = document.get("screen-activity").filter(|v| !v.is_null()) else {
                continue;
            };
            let config: ScreenActivityConfig = serde_json::from_value(section.clone())
                .map_err(|e| format!("{tag}: invalid [screen-activity] section: {e}"))?;
            let may_widen = data_source_layer_may_widen(&ScopeRef::new(tag, tier));
            let mut step = |key: SecurityCriticalKey,
                            current: &mut Option<SecurityValue>,
                            requested: SecurityValue| {
                let outcome = narrow_layer(key, current.as_ref(), &requested, may_widen);
                if let Some(rejected) = outcome.rejected {
                    ignored.push(format!(
                        "{tag}: {} = {rejected} would relax screen capture exclusions and was \
                         ignored (this layer may only narrow it)",
                        key.dotted()
                    ));
                }
                *current = outcome.value;
            };
            if let Some(value) = config.paused {
                step(
                    SecurityCriticalKey::ScreenActivityPaused,
                    &mut paused,
                    SecurityValue::Bool(value),
                );
            }
            if let Some(exclusions) = config.exclusions {
                if let Some(apps) = exclusions.deny_apps {
                    let apps = checked_patterns(tag, "deny-apps", apps)?;
                    step(
                        SecurityCriticalKey::ScreenActivityDenyApps,
                        &mut deny_apps,
                        SecurityValue::List(apps),
                    );
                }
                if let Some(urls) = exclusions.deny_urls {
                    let urls = checked_patterns(tag, "deny-urls", urls)?;
                    step(
                        SecurityCriticalKey::ScreenActivityDenyUrls,
                        &mut deny_urls,
                        SecurityValue::List(urls),
                    );
                }
            }
        }
        let resolved = Self {
            paused: matches!(paused, Some(SecurityValue::Bool(true))),
            deny_apps: list_of(deny_apps),
            deny_urls: list_of(deny_urls),
            ignored,
        };
        for (field, list) in [
            ("deny-apps", &resolved.deny_apps),
            ("deny-urls", &resolved.deny_urls),
        ] {
            if list.len() > MAX_PATTERNS {
                return Err(format!(
                    "[screen-activity.exclusions] {field} has {} entries after every layer; at \
                     most {MAX_PATTERNS} are accepted",
                    list.len()
                ));
            }
        }
        Ok(resolved)
    }

    /// The relaxations a narrow-only layer attempted, for the caller to report
    /// (as an audit warning, like the data-source policy's).
    pub fn ignored_relaxations(&self) -> &[String] {
        &self.ignored
    }
}

/// Trimmed entries, refusing empty and over-long ones (the pattern syntax is
/// checked by the building block).
fn checked_patterns(tag: &str, field: &str, raw: Vec<String>) -> Result<Vec<String>, String> {
    raw.into_iter()
        .map(|entry| {
            let entry = entry.trim().to_string();
            if entry.is_empty() {
                Err(format!(
                    "{tag}: [screen-activity.exclusions] {field} has an empty entry"
                ))
            } else if entry.len() > MAX_PATTERN_LEN {
                Err(format!(
                    "{tag}: [screen-activity.exclusions] {field} has an entry longer than \
                     {MAX_PATTERN_LEN} bytes"
                ))
            } else {
                Ok(entry)
            }
        })
        .collect()
}

fn list_of(value: Option<SecurityValue>) -> Vec<String> {
    match value {
        Some(SecurityValue::List(items)) => items,
        _ => Vec::new(),
    }
}

/// The resolved agent-session archiving opt-in (SDS18:
/// `[screen-activity] archive-agent-sessions`).
///
/// Archiving an agent desktop session is **off by default**. Unlike the
/// capture exclusions — which a lower-trust layer may only *tighten* — this is
/// an enablement, so the narrow-only direction is the reverse: a layer that may
/// not widen ([`data_source_layer_may_widen`] is false: the repository and
/// workspace layers, and every untrusted layer) may turn archiving **off** but
/// not on. The launching user's and the organization's layers set it either
/// way. A rejected enable is reported in [`Self::ignored_relaxations`], exactly
/// as the exclusion folding reports a rejected relaxation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentSessionArchivePolicy {
    /// Whether the agent desktop session should be archived.
    enabled: bool,
    ignored: Vec<String>,
}

impl AgentSessionArchivePolicy {
    /// Fold the `[screen-activity] archive-agent-sessions` key of every layer,
    /// lowest precedence first.
    ///
    /// # Errors
    ///
    /// A `[screen-activity]` section that does not parse (the same failure the
    /// exclusion folding raises), so a caller never archives on a section it
    /// could not read.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        let mut enabled = false;
        let mut ignored = Vec::new();
        for (tag, tier, document) in layers {
            let Some(section) = document.get("screen-activity").filter(|v| !v.is_null()) else {
                continue;
            };
            let config: ScreenActivityConfig = serde_json::from_value(section.clone())
                .map_err(|e| format!("{tag}: invalid [screen-activity] section: {e}"))?;
            let Some(requested) = config.archive_agent_sessions else {
                continue;
            };
            let may_widen = data_source_layer_may_widen(&ScopeRef::new(tag, tier));
            if requested && !may_widen {
                // Enabling is a widen; a narrow-only layer cannot do it. The
                // current value (off, until a trusted layer enables it) stands.
                ignored.push(format!(
                    "{tag}: screen-activity.archive-agent-sessions = true would enable \
                     agent-session archiving and was ignored (this layer may only disable it)"
                ));
            } else {
                // A trusted layer sets it either way; any layer may disable.
                enabled = requested;
            }
        }
        Ok(Self { enabled, ignored })
    }

    /// Whether the agent desktop session should be archived.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The enables a narrow-only layer attempted and that were ignored, for the
    /// caller to report (an audit warning, like the exclusion folding's).
    pub fn ignored_relaxations(&self) -> &[String] {
        &self.ignored
    }
}

/// The resolved organization-monitored capture policy (SDS19:
/// `[screen-activity] org-monitored`).
///
/// Organization monitoring captures the screen **for the organization**, not
/// for the person at it, so enabling it is an *organization policy* decision —
/// the table in `specs/Screen-Activity-Archive.md` § "Trust modes" says the
/// `org-monitored` mode is enabled by "the organization's policy". This
/// **inverts** the SDS18 agent-session trust predicate: there the invoking user
/// may opt their own session in, and only an untrusted layer is barred; here
/// the monitored user is themselves a lower-trust party for the decision, so
/// **only an organization/admin layer** ([`ConfigScopeTier::Configured`]: the
/// system file and the database org/team/workspace layers, and the user's own
/// admin-authored config) may set it. A lower-trust layer — the invoking
/// user's per-invocation input ([`ConfigScopeTier::InvokingUser`]) or any
/// untrusted workspace layer ([`ConfigScopeTier::Untrusted`]) — can neither
/// enable monitoring (it is not theirs to impose) nor **silently disable** it
/// once the organization has enabled it (the whole point of SAA-AREQ2 is that
/// monitoring cannot be quietly removed from the config either). Such an
/// attempt is ignored and reported in [`Self::ignored_relaxations`]. Off by
/// default: a machine no organization policy monitors captures nothing in this
/// mode.
///
/// Removing the *on-screen* indicator is the enforcement path that actually
/// stops a running capture (see
/// `ah_screen_archive::org_monitored::MonitoringIndicator`); this policy is the
/// configuration-layer half — who may turn the mode on and off at all.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OrgMonitoringPolicy {
    /// Whether organization-monitored capture is enabled.
    enabled: bool,
    ignored: Vec<String>,
}

impl OrgMonitoringPolicy {
    /// Fold the `[screen-activity] org-monitored` key of every layer, lowest
    /// precedence first.
    ///
    /// # Errors
    ///
    /// A `[screen-activity]` section that does not parse (the same failure the
    /// exclusion folding raises), so a caller never monitors on a section it
    /// could not read.
    pub fn from_layers<'a>(
        layers: impl IntoIterator<Item = (&'a str, ConfigScopeTier, &'a Value)>,
    ) -> Result<Self, String> {
        let mut enabled = false;
        let mut ignored = Vec::new();
        for (tag, tier, document) in layers {
            let Some(section) = document.get("screen-activity").filter(|v| !v.is_null()) else {
                continue;
            };
            let config: ScreenActivityConfig = serde_json::from_value(section.clone())
                .map_err(|e| format!("{tag}: invalid [screen-activity] section: {e}"))?;
            let Some(requested) = config.org_monitored else {
                continue;
            };
            // Only an organization/admin layer governs org-monitored capture.
            // The invoking user is the *monitored* party here, so — unlike the
            // SDS18 agent-session opt-in — their own layer may not touch it
            // either, in neither direction.
            if tier == ConfigScopeTier::Configured {
                enabled = requested;
            } else {
                let verb = if requested { "enable" } else { "disable" };
                ignored.push(format!(
                    "{tag}: screen-activity.org-monitored = {requested} would {verb} \
                     organization monitoring and was ignored (only an organization policy \
                     layer may set it)"
                ));
            }
        }
        Ok(Self { enabled, ignored })
    }

    /// Whether organization-monitored capture is enabled.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// The changes a lower-trust layer attempted and that were ignored, for the
    /// caller to report (an audit warning, like the exclusion folding's). A
    /// rejected *disable* here is the security-relevant case: a lower-trust
    /// layer cannot silently turn organization monitoring off.
    pub fn ignored_relaxations(&self) -> &[String] {
        &self.ignored
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fold(layers: &[(&str, ConfigScopeTier, Value)]) -> CaptureExclusionConfig {
        CaptureExclusionConfig::from_layers(layers.iter().map(|(t, tier, v)| (*t, *tier, v)))
            .expect("resolves")
    }

    #[test]
    fn nothing_configured_is_unpaused_with_empty_deny_lists() {
        let resolved = fold(&[("user", ConfigScopeTier::InvokingUser, json!({}))]);
        assert_eq!(resolved, CaptureExclusionConfig::default());
    }

    #[test]
    fn repository_and_workspace_layers_only_narrow() {
        let user = json!({"screen-activity": {
            "paused": true,
            "exclusions": {"deny-apps": ["org.example.Vault"], "deny-urls": ["bank.example"]}
        }});
        for tag in [
            "repo",
            "repo-user",
            "db-repo",
            "db-workspace",
            "workspace-file",
        ] {
            for tier in ConfigScopeTier::ALL {
                let repo = json!({"screen-activity": {
                    "paused": false,
                    "exclusions": {"deny-apps": ["org.example.Notes"], "deny-urls": []}
                }});
                let resolved = fold(&[
                    ("user", ConfigScopeTier::InvokingUser, user.clone()),
                    (tag, *tier, repo),
                ]);
                assert!(resolved.paused, "{tag}/{tier:?} resumed capture");
                assert_eq!(
                    resolved.deny_apps,
                    ["org.example.Vault", "org.example.Notes"],
                    "{tag}/{tier:?}: an entry may be added, none removed"
                );
                assert_eq!(resolved.deny_urls, ["bank.example"], "{tag}/{tier:?}");
                assert!(
                    resolved
                        .ignored_relaxations()
                        .iter()
                        .any(|line| line.contains("screen-activity.paused")),
                    "{tag}/{tier:?}: the attempted resume is reported"
                );
            }
        }
    }

    #[test]
    fn a_repository_layer_may_pause_and_add() {
        let resolved = fold(&[
            ("user", ConfigScopeTier::InvokingUser, json!({})),
            (
                "repo",
                ConfigScopeTier::Untrusted,
                json!({"screen-activity": {"paused": true,
                    "exclusions": {"deny-urls": ["intranet.example"]}}}),
            ),
        ]);
        assert!(resolved.paused);
        assert_eq!(resolved.deny_urls, ["intranet.example"]);
        assert!(resolved.ignored_relaxations().is_empty());
    }

    #[test]
    fn the_users_layer_may_widen_a_lower_layer() {
        let resolved = fold(&[
            (
                "system",
                ConfigScopeTier::Configured,
                json!({"screen-activity": {"paused": true,
                    "exclusions": {"deny-apps": ["a", "b"]}}}),
            ),
            (
                "user",
                ConfigScopeTier::InvokingUser,
                json!({"screen-activity": {"paused": false,
                    "exclusions": {"deny-apps": ["b"]}}}),
            ),
        ]);
        assert!(!resolved.paused);
        assert_eq!(resolved.deny_apps, ["b"]);
    }

    #[test]
    fn malformed_sections_fail_the_resolution() {
        for bad in [
            json!({"screen-activity": {"pause": true}}),
            json!({"screen-activity": {"exclusions": {"deny-apps": "vault"}}}),
            json!({"screen-activity": {"exclusions": {"deny-apps": ["  "]}}}),
            json!({"screen-activity": {"exclusions": {"deny-urls": ["x".repeat(MAX_PATTERN_LEN + 1)]}}}),
        ] {
            let layers = [("repo", ConfigScopeTier::Untrusted, bad.clone())];
            assert!(
                CaptureExclusionConfig::from_layers(
                    layers.iter().map(|(t, tier, v)| (*t, *tier, v))
                )
                .is_err(),
                "{bad}"
            );
        }
    }

    fn archive_policy(layers: &[(&str, ConfigScopeTier, Value)]) -> AgentSessionArchivePolicy {
        AgentSessionArchivePolicy::from_layers(layers.iter().map(|(t, tier, v)| (*t, *tier, v)))
            .expect("resolves")
    }

    #[test]
    fn agent_session_archiving_is_off_by_default() {
        let policy = archive_policy(&[("user", ConfigScopeTier::InvokingUser, json!({}))]);
        assert!(!policy.enabled());
        assert!(policy.ignored_relaxations().is_empty());
    }

    #[test]
    fn the_user_layer_opts_in_and_out() {
        let on = archive_policy(&[(
            "user",
            ConfigScopeTier::InvokingUser,
            json!({"screen-activity": {"archive-agent-sessions": true}}),
        )]);
        assert!(on.enabled(), "the user's layer may enable archiving");

        // A later user layer turning it off wins (disabling is allowed anywhere).
        let off = archive_policy(&[
            (
                "user",
                ConfigScopeTier::InvokingUser,
                json!({"screen-activity": {"archive-agent-sessions": true}}),
            ),
            (
                "user-override",
                ConfigScopeTier::InvokingUser,
                json!({"screen-activity": {"archive-agent-sessions": false}}),
            ),
        ]);
        assert!(!off.enabled());
    }

    #[test]
    fn a_repository_layer_cannot_enable_archiving() {
        for tag in [
            "repo",
            "repo-user",
            "db-repo",
            "db-workspace",
            "workspace-file",
        ] {
            for tier in ConfigScopeTier::ALL {
                let policy = archive_policy(&[(
                    tag,
                    *tier,
                    json!({"screen-activity": {"archive-agent-sessions": true}}),
                )]);
                assert!(
                    !policy.enabled(),
                    "{tag}/{tier:?} enabled archiving from a narrow-only layer"
                );
                assert!(
                    policy
                        .ignored_relaxations()
                        .iter()
                        .any(|line| line.contains("archive-agent-sessions")),
                    "{tag}/{tier:?}: the rejected enable is reported"
                );
            }
        }
    }

    #[test]
    fn a_repository_layer_may_disable_a_user_opt_in() {
        let policy = archive_policy(&[
            (
                "user",
                ConfigScopeTier::InvokingUser,
                json!({"screen-activity": {"archive-agent-sessions": true}}),
            ),
            (
                "repo",
                ConfigScopeTier::Untrusted,
                json!({"screen-activity": {"archive-agent-sessions": false}}),
            ),
        ]);
        assert!(
            !policy.enabled(),
            "a repository may turn archiving off even though it cannot turn it on"
        );
        assert!(policy.ignored_relaxations().is_empty());
    }

    // === SDS19: the organization-monitored enable (inverse trust direction) ===

    fn org_policy(layers: &[(&str, ConfigScopeTier, Value)]) -> OrgMonitoringPolicy {
        OrgMonitoringPolicy::from_layers(layers.iter().map(|(t, tier, v)| (*t, *tier, v)))
            .expect("resolves")
    }

    #[test]
    fn org_monitoring_is_off_by_default() {
        let policy = org_policy(&[("user", ConfigScopeTier::InvokingUser, json!({}))]);
        assert!(!policy.enabled());
        assert!(policy.ignored_relaxations().is_empty());
    }

    #[test]
    fn the_org_layer_enables_and_disables() {
        let on = org_policy(&[(
            "org",
            ConfigScopeTier::Configured,
            json!({"screen-activity": {"org-monitored": true}}),
        )]);
        assert!(
            on.enabled(),
            "an organization policy layer may enable monitoring"
        );
        assert!(on.ignored_relaxations().is_empty());

        // The same (org/admin) tier may turn its own monitoring back off.
        let off = org_policy(&[
            (
                "org",
                ConfigScopeTier::Configured,
                json!({"screen-activity": {"org-monitored": true}}),
            ),
            (
                "org-override",
                ConfigScopeTier::Configured,
                json!({"screen-activity": {"org-monitored": false}}),
            ),
        ]);
        assert!(!off.enabled());
        assert!(off.ignored_relaxations().is_empty());
    }

    #[test]
    fn a_lower_trust_layer_cannot_enable_org_monitoring() {
        // Neither the invoking user nor an untrusted workspace layer may impose
        // organization monitoring on the machine.
        for tier in [ConfigScopeTier::InvokingUser, ConfigScopeTier::Untrusted] {
            let policy = org_policy(&[(
                "lower",
                tier,
                json!({"screen-activity": {"org-monitored": true}}),
            )]);
            assert!(
                !policy.enabled(),
                "{tier:?} enabled org monitoring from a non-org layer"
            );
            assert!(
                policy
                    .ignored_relaxations()
                    .iter()
                    .any(|line| line.contains("org-monitored") && line.contains("enable")),
                "{tier:?}: the rejected enable is reported"
            );
        }
    }

    #[test]
    fn a_lower_trust_layer_cannot_silently_disable_org_monitoring() {
        // The organization enables monitoring; a later lower-trust layer (the
        // monitored user's own input, or an untrusted workspace layer) cannot
        // turn it off — SAA-AREQ2: monitoring cannot be silently removed.
        for tier in [ConfigScopeTier::InvokingUser, ConfigScopeTier::Untrusted] {
            let policy = org_policy(&[
                (
                    "org",
                    ConfigScopeTier::Configured,
                    json!({"screen-activity": {"org-monitored": true}}),
                ),
                (
                    "lower",
                    tier,
                    json!({"screen-activity": {"org-monitored": false}}),
                ),
            ]);
            assert!(
                policy.enabled(),
                "{tier:?} disabled org monitoring the organization had enabled"
            );
            assert!(
                policy
                    .ignored_relaxations()
                    .iter()
                    .any(|line| line.contains("org-monitored") && line.contains("disable")),
                "{tier:?}: the rejected disable is reported"
            );
        }
    }

    #[test]
    fn org_monitoring_rejects_a_malformed_section() {
        let bad = json!({"screen-activity": {"org-monitored": "yes"}});
        let layers = [("org", ConfigScopeTier::Configured, bad)];
        assert!(
            OrgMonitoringPolicy::from_layers(layers.iter().map(|(t, tier, v)| (*t, *tier, v)))
                .is_err()
        );
    }
}
