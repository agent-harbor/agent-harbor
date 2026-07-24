// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX17 — the TUI mirror of the WebUI per-scope Extras **default editors**.
//!
//! Mirrors `webui/app/src/routes/(app)/settings.tsx` `ExtrasDefaultEditors`: a
//! `tenant`/`team`/`workspace`/`repo` scope picker over a scope's enabled set, with
//! per-scope option overrides, the EX16 disabled-badge surfacing (never silently
//! dropping a removed Extra), and the fragment-key projection an add/remove writes
//! into the `extras` config fragment (`extras.<name>.enabled`,
//! `extras.<name>.options.<key>`). This is the framework-agnostic view-model the
//! TUI Agent Settings Tab default-set editor renders; it holds no ratatui state so
//! it is unit-testable in isolation (see the tests at the bottom).
//!
//! See `specs/Public/TUI-PRD.md` §"Agent Settings Tab" and
//! `specs/Public/Extras-Marketplace-WebUI.md` §"Per-Workspace / Per-Repository
//! Default Editors".

use std::collections::BTreeMap;

/// The scope a default-set edit lands in — the EX11 `extras` fragment tiers.
/// Matches the REST client `ExtraOptionsScope` (`org|team|workspace|repo`); the
/// TUI PRD calls the top tier `tenant`, the REST projection calls it `org` — the
/// same top scope. We serialize as the REST `org` spelling for the shared client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtraDefaultsScope {
    /// The org / tenant scope (the top tier).
    Org,
    /// The team scope.
    Team,
    /// The workspace scope.
    Workspace,
    /// The repository scope (propagates to every workspace including the repo).
    Repo,
}

impl ExtraDefaultsScope {
    /// The REST `scope=` query value (`org|team|workspace|repo`).
    pub fn as_query(&self) -> &'static str {
        match self {
            ExtraDefaultsScope::Org => "org",
            ExtraDefaultsScope::Team => "team",
            ExtraDefaultsScope::Workspace => "workspace",
            ExtraDefaultsScope::Repo => "repo",
        }
    }

    /// A human-readable label for the scope picker.
    pub fn label(&self) -> &'static str {
        match self {
            ExtraDefaultsScope::Org => "Org",
            ExtraDefaultsScope::Team => "Team",
            ExtraDefaultsScope::Workspace => "Workspace",
            ExtraDefaultsScope::Repo => "Repo",
        }
    }

    /// All scopes in picker order.
    pub fn all() -> [ExtraDefaultsScope; 4] {
        [
            ExtraDefaultsScope::Org,
            ExtraDefaultsScope::Team,
            ExtraDefaultsScope::Workspace,
            ExtraDefaultsScope::Repo,
        ]
    }

    /// The next scope in the picker (wraps).
    pub fn next(&self) -> ExtraDefaultsScope {
        match self {
            ExtraDefaultsScope::Org => ExtraDefaultsScope::Team,
            ExtraDefaultsScope::Team => ExtraDefaultsScope::Workspace,
            ExtraDefaultsScope::Workspace => ExtraDefaultsScope::Repo,
            ExtraDefaultsScope::Repo => ExtraDefaultsScope::Org,
        }
    }

    /// The previous scope in the picker (wraps).
    pub fn previous(&self) -> ExtraDefaultsScope {
        match self {
            ExtraDefaultsScope::Org => ExtraDefaultsScope::Repo,
            ExtraDefaultsScope::Team => ExtraDefaultsScope::Org,
            ExtraDefaultsScope::Workspace => ExtraDefaultsScope::Team,
            ExtraDefaultsScope::Repo => ExtraDefaultsScope::Workspace,
        }
    }
}

/// One enabled-set row's state, mirroring the REST `ExtraEnablementEntry.state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtraEntryState {
    /// The Extra is enabled at this scope.
    Enabled,
    /// The Extra was removed from the offered catalog (EX16): surfaced as a
    /// disabled badge/card with its reason + remediation, never silently dropped.
    Disabled {
        /// Why the Extra was disabled (`extras.<name>.disabled-reason`).
        reason: Option<String>,
        /// The remediation text/markdown to show (`remediation-file` resolved
        /// markdown when present, else the inline `remediation` string).
        remediation: Option<String>,
    },
}

/// One entry of a scope's enabled Extra set with its per-scope option overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraDefaultEntry {
    /// The Extra name.
    pub name: String,
    /// Human-readable title (falls back to the name in the picker).
    pub title: Option<String>,
    /// The enablement state (enabled, or disabled with remediation).
    pub state: ExtraEntryState,
    /// The per-scope option overrides (`extras.<name>.options.<key>`).
    pub options: BTreeMap<String, String>,
}

impl ExtraDefaultEntry {
    /// The label shown in the picker (title, falling back to the name).
    pub fn display_label(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// Whether this entry renders a disabled badge/card (EX16).
    pub fn is_disabled(&self) -> bool {
        matches!(self.state, ExtraEntryState::Disabled { .. })
    }
}

/// A disabled-Extra badge the TUI renders in place of a live row (EX16 mirror of
/// the WebUI `buildDisabledCard`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisabledBadge {
    /// The Extra name.
    pub name: String,
    /// The title (falls back to the name).
    pub title: String,
    /// Why it was disabled, for the badge header.
    pub reason: Option<String>,
    /// The remediation text/markdown rendered under the badge.
    pub remediation: Option<String>,
}

/// The TUI per-scope default-editor state — the scope picker plus the enabled set
/// (with disabled surfacing) and the computed effective UNION.
#[derive(Debug, Clone, Default)]
pub struct ExtrasDefaultEditorState {
    /// The currently selected scope.
    pub scope: Option<ExtraDefaultsScope>,
    /// The Extras enabled AT the selected scope (with per-scope options + state).
    pub entries: Vec<ExtraDefaultEntry>,
    /// The computed effective UNION(org, team, workspace, repo) presented read-only.
    pub effective: Vec<String>,
}

impl ExtrasDefaultEditorState {
    /// Construct a state for a scope with the given enabled set + effective union.
    pub fn new(
        scope: ExtraDefaultsScope,
        entries: Vec<ExtraDefaultEntry>,
        effective: Vec<String>,
    ) -> Self {
        Self {
            scope: Some(scope),
            entries,
            effective,
        }
    }

    /// Cycle the scope picker forward (loads a new scope's set on refresh).
    pub fn select_next_scope(&mut self) {
        self.scope = Some(self.scope.unwrap_or(ExtraDefaultsScope::Org).next());
    }

    /// Cycle the scope picker backward.
    pub fn select_previous_scope(&mut self) {
        self.scope = Some(self.scope.unwrap_or(ExtraDefaultsScope::Org).previous());
    }

    /// The enabled (non-disabled) Extra names at this scope.
    pub fn enabled_names(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|e| !e.is_disabled())
            .map(|e| e.name.as_str())
            .collect()
    }

    /// The disabled badges (EX16) — one per removed-from-catalog Extra still in the
    /// set, surfaced with its remediation instead of being silently dropped.
    pub fn disabled_badges(&self) -> Vec<DisabledBadge> {
        self.entries
            .iter()
            .filter_map(|e| match &e.state {
                ExtraEntryState::Disabled {
                    reason,
                    remediation,
                } => Some(DisabledBadge {
                    name: e.name.clone(),
                    title: e.display_label().to_string(),
                    reason: reason.clone(),
                    remediation: remediation.clone(),
                }),
                ExtraEntryState::Enabled => None,
            })
            .collect()
    }
}

/// The `extras` config-fragment key/value edits an ENABLE (add) writes at a scope:
/// the `extras.<name>.enabled = true` key plus one `extras.<name>.options.<key>`
/// per option override. Mirrors the WebUI `setExtraDefaults({ add: [{ name,
/// options }] })` projection — the single fragment-key write path.
pub fn fragment_edits_for_add(
    name: &str,
    options: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut edits = vec![(format!("extras.{name}.enabled"), "true".to_string())];
    for (key, value) in options {
        edits.push((format!("extras.{name}.options.{key}"), value.clone()));
    }
    edits
}

/// The `extras` fragment key a REMOVE clears — the `extras.<name>.enabled` key.
/// Mirrors the WebUI `setExtraDefaults({ remove: [name] })` projection.
pub fn fragment_key_for_remove(name: &str) -> String {
    format!("extras.{name}.enabled")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn scope_picker_cycles_and_maps_to_rest_query() {
        assert_eq!(ExtraDefaultsScope::Org.as_query(), "org");
        assert_eq!(ExtraDefaultsScope::Repo.as_query(), "repo");
        // Forward + backward wrap across the four tiers.
        assert_eq!(ExtraDefaultsScope::Org.next(), ExtraDefaultsScope::Team);
        assert_eq!(ExtraDefaultsScope::Repo.next(), ExtraDefaultsScope::Org);
        assert_eq!(ExtraDefaultsScope::Org.previous(), ExtraDefaultsScope::Repo);
        assert_eq!(ExtraDefaultsScope::all().len(), 4);
    }

    #[test]
    fn enable_writes_enabled_key_plus_option_overrides() {
        let edits =
            fragment_edits_for_add("figma-wireframing", &opts(&[("project", "storefront")]));
        // The one write path: the enablement key AND the option override key.
        assert_eq!(
            edits[0],
            (
                "extras.figma-wireframing.enabled".to_string(),
                "true".to_string()
            )
        );
        assert_eq!(
            edits[1],
            (
                "extras.figma-wireframing.options.project".to_string(),
                "storefront".to_string()
            )
        );
    }

    #[test]
    fn remove_clears_the_enablement_key() {
        assert_eq!(
            fragment_key_for_remove("legacy-linter"),
            "extras.legacy-linter.enabled"
        );
    }

    #[test]
    fn disabled_extra_surfaces_a_badge_and_is_not_in_enabled_names() {
        let state = ExtrasDefaultEditorState::new(
            ExtraDefaultsScope::Org,
            vec![
                ExtraDefaultEntry {
                    name: "figma-wireframing".to_string(),
                    title: Some("Figma Wireframing".to_string()),
                    state: ExtraEntryState::Enabled,
                    options: opts(&[("project", "storefront")]),
                },
                ExtraDefaultEntry {
                    name: "legacy-linter".to_string(),
                    title: Some("Legacy Linter".to_string()),
                    state: ExtraEntryState::Disabled {
                        reason: Some("removed-from-catalog".to_string()),
                        remediation: Some("Install repo-stats instead.".to_string()),
                    },
                    options: BTreeMap::new(),
                },
            ],
            vec![
                "figma-wireframing".to_string(),
                "org-wide-guardrails".to_string(),
            ],
        );

        // The disabled Extra is NOT offered as an enabled row …
        assert_eq!(state.enabled_names(), vec!["figma-wireframing"]);
        // … but it is surfaced as a badge with its remediation (never dropped).
        let badges = state.disabled_badges();
        assert_eq!(badges.len(), 1);
        assert_eq!(badges[0].name, "legacy-linter");
        assert_eq!(badges[0].title, "Legacy Linter");
        assert_eq!(badges[0].reason.as_deref(), Some("removed-from-catalog"));
        assert_eq!(
            badges[0].remediation.as_deref(),
            Some("Install repo-stats instead.")
        );
        // The effective union is presented read-only.
        assert!(state.effective.contains(&"org-wide-guardrails".to_string()));
    }

    #[test]
    fn scope_state_can_cycle_the_picker() {
        let mut state = ExtrasDefaultEditorState::new(ExtraDefaultsScope::Org, vec![], vec![]);
        state.select_next_scope();
        assert_eq!(state.scope, Some(ExtraDefaultsScope::Team));
        state.select_previous_scope();
        assert_eq!(state.scope, Some(ExtraDefaultsScope::Org));
    }
}
