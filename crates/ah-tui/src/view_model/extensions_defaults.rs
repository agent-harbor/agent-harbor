// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX17 — the TUI mirror of the WebUI per-scope Extensions **default editors**.
//!
//! Mirrors `webui/app/src/routes/(app)/settings.tsx` `ExtensionsDefaultEditors`: a
//! `tenant`/`team`/`workspace`/`repo` scope picker over a scope's enabled set, with
//! per-scope option overrides, the EX16 disabled-badge surfacing (never silently
//! dropping a removed Extension), and the fragment-key projection an add/remove writes
//! into the `extensions` config fragment (`extensions.<name>.enabled`,
//! `extensions.<name>.options.<key>`). This is the framework-agnostic view-model the
//! TUI Agent Settings Tab default-set editor renders; it holds no ratatui state so
//! it is unit-testable in isolation (see the tests at the bottom).
//!
//! See `specs/TUI-PRD.md` §"Agent Settings Tab" and
//! `specs/Extensions-Marketplace-WebUI.md` §"Per-Workspace / Per-Repository
//! Default Editors".

use ah_rest_api_contract::{
    ExtensionDefaultsResponse, ExtensionEnablementState, ExtensionOptionsScope,
    ExtensionsWithEntry, SetExtensionDefaultsRequest,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

use crate::view_model::settings_dialog::ExtensionsTabState;

/// The scope a default-set edit lands in — the EX11 `extensions` fragment tiers.
/// Matches the REST client `ExtensionOptionsScope` (`org|team|workspace|repo`); the
/// TUI PRD calls the top tier `tenant`, the REST projection calls it `org` — the
/// same top scope. We serialize as the REST `org` spelling for the shared client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtensionDefaultsScope {
    /// The org / tenant scope (the top tier).
    Org,
    /// The team scope.
    Team,
    /// The workspace scope.
    Workspace,
    /// The repository scope (propagates to every workspace including the repo).
    Repo,
}

impl ExtensionDefaultsScope {
    /// The REST `scope=` query value (`org|team|workspace|repo`).
    pub fn as_query(&self) -> &'static str {
        match self {
            ExtensionDefaultsScope::Org => "org",
            ExtensionDefaultsScope::Team => "team",
            ExtensionDefaultsScope::Workspace => "workspace",
            ExtensionDefaultsScope::Repo => "repo",
        }
    }

    /// A human-readable label for the scope picker.
    pub fn label(&self) -> &'static str {
        match self {
            ExtensionDefaultsScope::Org => "Org",
            ExtensionDefaultsScope::Team => "Team",
            ExtensionDefaultsScope::Workspace => "Workspace",
            ExtensionDefaultsScope::Repo => "Repo",
        }
    }

    /// All scopes in picker order.
    pub fn all() -> [ExtensionDefaultsScope; 4] {
        [
            ExtensionDefaultsScope::Org,
            ExtensionDefaultsScope::Team,
            ExtensionDefaultsScope::Workspace,
            ExtensionDefaultsScope::Repo,
        ]
    }

    /// The next scope in the picker (wraps).
    pub fn next(&self) -> ExtensionDefaultsScope {
        match self {
            ExtensionDefaultsScope::Org => ExtensionDefaultsScope::Team,
            ExtensionDefaultsScope::Team => ExtensionDefaultsScope::Workspace,
            ExtensionDefaultsScope::Workspace => ExtensionDefaultsScope::Repo,
            ExtensionDefaultsScope::Repo => ExtensionDefaultsScope::Org,
        }
    }

    /// The previous scope in the picker (wraps).
    pub fn previous(&self) -> ExtensionDefaultsScope {
        match self {
            ExtensionDefaultsScope::Org => ExtensionDefaultsScope::Repo,
            ExtensionDefaultsScope::Team => ExtensionDefaultsScope::Org,
            ExtensionDefaultsScope::Workspace => ExtensionDefaultsScope::Team,
            ExtensionDefaultsScope::Repo => ExtensionDefaultsScope::Workspace,
        }
    }

    /// The shared REST-client scope enum (`org|team|workspace|repo`) this picker
    /// tier maps to for the `GET`/`PUT /api/v1/extensions/defaults` seam.
    pub fn to_rest(&self) -> ExtensionOptionsScope {
        match self {
            ExtensionDefaultsScope::Org => ExtensionOptionsScope::Org,
            ExtensionDefaultsScope::Team => ExtensionOptionsScope::Team,
            ExtensionDefaultsScope::Workspace => ExtensionOptionsScope::Workspace,
            ExtensionDefaultsScope::Repo => ExtensionOptionsScope::Repo,
        }
    }
}

/// One enabled-set row's state, mirroring the REST `ExtensionEnablementEntry.state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionEntryState {
    /// The Extension is enabled at this scope.
    Enabled,
    /// The Extension was removed from the offered catalog (EX16): surfaced as a
    /// disabled badge/card with its reason + remediation, never silently dropped.
    Disabled {
        /// Why the Extension was disabled (`extensions.<name>.disabled-reason`).
        reason: Option<String>,
        /// The remediation text/markdown to show (`remediation-file` resolved
        /// markdown when present, else the inline `remediation` string).
        remediation: Option<String>,
    },
}

/// One entry of a scope's enabled Extension set with its per-scope option overrides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtensionDefaultEntry {
    /// The Extension name.
    pub name: String,
    /// Human-readable title (falls back to the name in the picker).
    pub title: Option<String>,
    /// The enablement state (enabled, or disabled with remediation).
    pub state: ExtensionEntryState,
    /// The per-scope option overrides (`extensions.<name>.options.<key>`).
    pub options: BTreeMap<String, String>,
}

impl ExtensionDefaultEntry {
    /// The label shown in the picker (title, falling back to the name).
    pub fn display_label(&self) -> &str {
        self.title.as_deref().unwrap_or(&self.name)
    }

    /// Whether this entry renders a disabled badge/card (EX16).
    pub fn is_disabled(&self) -> bool {
        matches!(self.state, ExtensionEntryState::Disabled { .. })
    }
}

/// A disabled-Extension badge the TUI renders in place of a live row (EX16 mirror of
/// the WebUI `buildDisabledCard`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisabledBadge {
    /// The Extension name.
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
pub struct ExtensionsDefaultEditorState {
    /// The currently selected scope.
    pub scope: Option<ExtensionDefaultsScope>,
    /// The Extensions enabled AT the selected scope (with per-scope options + state).
    pub entries: Vec<ExtensionDefaultEntry>,
    /// The computed effective UNION(org, team, workspace, repo) presented read-only.
    pub effective: Vec<String>,
}

impl ExtensionsDefaultEditorState {
    /// Construct a state for a scope with the given enabled set + effective union.
    pub fn new(
        scope: ExtensionDefaultsScope,
        entries: Vec<ExtensionDefaultEntry>,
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
        self.scope = Some(self.scope.unwrap_or(ExtensionDefaultsScope::Org).next());
    }

    /// Cycle the scope picker backward.
    pub fn select_previous_scope(&mut self) {
        self.scope = Some(self.scope.unwrap_or(ExtensionDefaultsScope::Org).previous());
    }

    /// The enabled (non-disabled) Extension names at this scope.
    pub fn enabled_names(&self) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|e| !e.is_disabled())
            .map(|e| e.name.as_str())
            .collect()
    }

    /// The disabled badges (EX16) — one per removed-from-catalog Extension still in the
    /// set, surfaced with its remediation instead of being silently dropped.
    pub fn disabled_badges(&self) -> Vec<DisabledBadge> {
        self.entries
            .iter()
            .filter_map(|e| match &e.state {
                ExtensionEntryState::Disabled {
                    reason,
                    remediation,
                } => Some(DisabledBadge {
                    name: e.name.clone(),
                    title: e.display_label().to_string(),
                    reason: reason.clone(),
                    remediation: remediation.clone(),
                }),
                ExtensionEntryState::Enabled => None,
            })
            .collect()
    }
}

/// The `extensions` config-fragment key/value edits an ENABLE (add) writes at a scope:
/// the `extensions.<name>.enabled = true` key plus one `extensions.<name>.options.<key>`
/// per option override. Mirrors the WebUI `setExtensionDefaults({ add: [{ name,
/// options }] })` projection — the single fragment-key write path.
pub fn fragment_edits_for_add(
    name: &str,
    options: &BTreeMap<String, String>,
) -> Vec<(String, String)> {
    let mut edits = vec![(format!("extensions.{name}.enabled"), "true".to_string())];
    for (key, value) in options {
        edits.push((format!("extensions.{name}.options.{key}"), value.clone()));
    }
    edits
}

/// The `extensions` fragment key a REMOVE clears — the `extensions.<name>.enabled` key.
/// Mirrors the WebUI `setExtensionDefaults({ remove: [name] })` projection.
pub fn fragment_key_for_remove(name: &str) -> String {
    format!("extensions.{name}.enabled")
}

// =============================================================================
// EX17 — the live `ExtensionsApi` seam (mirror of `team_management::TeamApi`)
// =============================================================================
//
// The Extensions tab loads + persists per-scope defaults against a real server the
// same way the Teams tab loads + edits teams: through an injectable async seam
// backed by `ah_rest_client::RestClient` in production and a fake in tests. Key
// handling stays synchronous (it accumulates the `extensions.<name>.enabled` /
// `.options.<key>` fragment projection into `ExtensionsTabState`); the async apply is
// the pair of free functions ([`extras_refresh`] / [`perform_extras_edits`]) the
// dashboard loop and tests drive.

/// The concise gating notice shown when the Extensions defaults surface is not
/// available (no live server / org context, or the endpoint is gated). Mirrors
/// the Teams tab's `TEAM_UNAVAILABLE_NOTICE`.
pub const EXTRAS_UNAVAILABLE_NOTICE: &str =
    "Extensions defaults require a running server with an org context.";

/// Error surfaced by the [`ExtensionsApi`] seam. `Unavailable` is the graceful-gating
/// signal (endpoint gated/absent — 403/404/501 — or no server/org context) and
/// renders as the [`EXTRAS_UNAVAILABLE_NOTICE`]; `Other` is a transient/unexpected
/// failure surfaced on the status line without hiding the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtensionsApiError {
    /// The Extensions defaults surface is not available for this deployment / caller.
    Unavailable(String),
    /// A transient / unexpected error performing the request.
    Other(String),
}

/// Map a `RestClientError` to an [`ExtensionsApiError`], routing the gating status
/// codes (403 / 404 / 501) and auth failures to `Unavailable` so the tab degrades
/// to its notice instead of erroring.
impl From<ah_rest_client::RestClientError> for ExtensionsApiError {
    fn from(err: ah_rest_client::RestClientError) -> Self {
        use ah_rest_client::RestClientError;
        match &err {
            RestClientError::ServerError { status, .. } => {
                let code = status.as_u16();
                if code == 403 || code == 404 || code == 501 {
                    ExtensionsApiError::Unavailable(err.to_string())
                } else {
                    ExtensionsApiError::Other(err.to_string())
                }
            }
            RestClientError::Auth(_) => ExtensionsApiError::Unavailable(err.to_string()),
            _ => ExtensionsApiError::Other(err.to_string()),
        }
    }
}

/// The async seam the Extensions tab drives. Backed by `ah_rest_client::RestClient` in
/// production (the impl below) and a fake in tests. Each method maps 1:1 onto the
/// typed `ah-rest-client` extras method — no reimplemented HTTP.
#[async_trait]
pub trait ExtensionsApi: Send + Sync {
    /// Read a scope's effective enabled set + per-scope option overrides (+ the
    /// computed effective UNION). `scope_key` selects the entity of the finer
    /// scopes: the workspace identity (`ws_<ULID>`) or the repo id (`None` for
    /// org/team, which carry no key).
    async fn get_extra_defaults(
        &self,
        scope: ExtensionDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtensionDefaultsResponse, ExtensionsApiError>;

    /// Add/remove Extensions at a scope (removals win), each add carrying its
    /// per-scope option overrides, and return the updated view.
    async fn set_extra_defaults(
        &self,
        add: Vec<ExtensionsWithEntry>,
        remove: Vec<String>,
        scope: ExtensionDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtensionDefaultsResponse, ExtensionsApiError>;
}

/// Split a scope key into the `(workspace_id, repo_id)` pair the REST client takes:
/// the key is the workspace identity at `Workspace`, the numeric repo id at `Repo`,
/// and unused at the `Org`/`Team` tiers.
fn split_scope_key(
    scope: ExtensionDefaultsScope,
    key: Option<String>,
) -> Result<(Option<String>, Option<i64>), ExtensionsApiError> {
    match scope {
        ExtensionDefaultsScope::Workspace => Ok((key, None)),
        ExtensionDefaultsScope::Repo => match key {
            Some(key) => key
                .parse::<i64>()
                .map(|id| (None, Some(id)))
                .map_err(|_| ExtensionsApiError::Other(format!("invalid repo id {key:?}"))),
            None => Ok((None, None)),
        },
        _ => Ok((None, None)),
    }
}

#[async_trait]
impl ExtensionsApi for ah_rest_client::RestClient {
    async fn get_extra_defaults(
        &self,
        scope: ExtensionDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtensionDefaultsResponse, ExtensionsApiError> {
        let (workspace_id, repo_id) = split_scope_key(scope, scope_key)?;
        Ok(ah_rest_client::RestClient::get_extra_defaults(
            self,
            scope.to_rest(),
            workspace_id.as_deref(),
            repo_id,
        )
        .await?)
    }

    async fn set_extra_defaults(
        &self,
        add: Vec<ExtensionsWithEntry>,
        remove: Vec<String>,
        scope: ExtensionDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtensionDefaultsResponse, ExtensionsApiError> {
        let (workspace_id, repo_id) = split_scope_key(scope, scope_key)?;
        let request = SetExtensionDefaultsRequest {
            scope: scope.to_rest(),
            workspace_id,
            repo_id,
            add,
            remove,
        };
        Ok(ah_rest_client::RestClient::set_extra_defaults(self, &request).await?)
    }
}

/// The structured add/remove edit set a `PUT /api/v1/extensions/defaults` takes,
/// reconstructed from the accumulated fragment-key projection. This is the Extensions
/// analog of `team_management::TeamIntent` — the discrete async action the loop
/// drains and performs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionsEdits {
    /// Extensions to add to (or update in) the scope's enabled set, with options.
    pub add: Vec<ExtensionsWithEntry>,
    /// Extension names to remove from the scope's enabled set.
    pub remove: Vec<String>,
}

impl ExtensionsEdits {
    /// Whether this edit set carries nothing to apply.
    pub fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }
}

/// Reconstruct the structured [`ExtensionsEdits`] a PUT takes from the accumulated
/// `extensions.<name>.enabled` / `extensions.<name>.options.<key>` fragment-key projection
/// the Extensions tab keybindings produce. Adds are grouped by Extension name (first-seen
/// order) with their option overrides; removes are the names whose `enabled` key
/// was cleared. When a name is BOTH re-enabled and removed in the same batch (a
/// toggle-off-then-on), the add supersedes so the PUT reflects the user's final
/// intent — a raw remove would otherwise win server-side (removals win).
pub fn pending_edits_to_intent(
    pending_edits: &[(String, String)],
    pending_removes: &[String],
) -> ExtensionsEdits {
    let mut order: Vec<String> = Vec::new();
    let mut options: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

    fn ensure(
        order: &mut Vec<String>,
        options: &mut BTreeMap<String, BTreeMap<String, String>>,
        name: &str,
    ) {
        if !options.contains_key(name) {
            order.push(name.to_string());
            options.insert(name.to_string(), BTreeMap::new());
        }
    }

    for (key, value) in pending_edits {
        let Some(rest) = key.strip_prefix("extensions.") else {
            continue;
        };
        if let Some(name) = rest.strip_suffix(".enabled") {
            ensure(&mut order, &mut options, name);
        } else if let Some((name, opt_key)) = rest.split_once(".options.") {
            ensure(&mut order, &mut options, name);
            if let Some(opts) = options.get_mut(name) {
                opts.insert(opt_key.to_string(), value.clone());
            }
        }
    }

    let add: Vec<ExtensionsWithEntry> = order
        .iter()
        .map(|name| {
            let opts = options.get(name).cloned().unwrap_or_default();
            ExtensionsWithEntry {
                name: name.clone(),
                version: None,
                options: if opts.is_empty() { None } else { Some(opts) },
            }
        })
        .collect();

    let added: std::collections::BTreeSet<&String> = order.iter().collect();
    let mut remove: Vec<String> = Vec::new();
    for key in pending_removes {
        if let Some(name) = key.strip_prefix("extensions.").and_then(|r| r.strip_suffix(".enabled"))
        {
            let name = name.to_string();
            // The final re-enable supersedes an earlier remove of the same Extension.
            if !added.contains(&name) && !remove.contains(&name) {
                remove.push(name);
            }
        }
    }

    ExtensionsEdits { add, remove }
}

/// (Re)load the effective enabled set + options at the tab's current scope into
/// [`ExtensionsTabState`], gating on `Unavailable`. Mirrors `teams_refresh`.
pub async fn extras_refresh(state: &mut ExtensionsTabState, api: &dyn ExtensionsApi) {
    let scope = state.editor.scope.unwrap_or(ExtensionDefaultsScope::Org);
    match api.get_extra_defaults(scope, None).await {
        Ok(resp) => state.apply_defaults(scope, resp),
        Err(ExtensionsApiError::Unavailable(_)) => state.apply_gated(),
        Err(ExtensionsApiError::Other(e)) => {
            state.status = Some(format!("Failed to load Extensions defaults: {e}"))
        }
    }
}

/// PUT a drained [`ExtensionsEdits`] set to the current scope, then reload the scope so
/// the tab reflects the persisted state. Mirrors `perform_team_intent`.
pub async fn perform_extras_edits(
    state: &mut ExtensionsTabState,
    api: &dyn ExtensionsApi,
    intent: ExtensionsEdits,
) {
    let scope = state.editor.scope.unwrap_or(ExtensionDefaultsScope::Org);
    match api.set_extra_defaults(intent.add, intent.remove, scope, None).await {
        Ok(_) => {
            state.status = Some("Extensions defaults updated".to_string());
            extras_refresh(state, api).await;
        }
        Err(ExtensionsApiError::Unavailable(_)) => state.apply_gated(),
        Err(ExtensionsApiError::Other(e)) => {
            state.status = Some(format!("Failed to update Extensions defaults: {e}"))
        }
    }
}

/// Convert a REST `ExtensionEnablementEntry` into the view-model [`ExtensionDefaultEntry`],
/// mapping the EX16 disabled state + its remediation. Used by
/// `ExtensionsTabState::apply_defaults`.
pub fn entry_from_rest(
    entry: ah_rest_api_contract::ExtensionEnablementEntry,
) -> ExtensionDefaultEntry {
    let state = match entry.state {
        ExtensionEnablementState::Enabled => ExtensionEntryState::Enabled,
        ExtensionEnablementState::Disabled => ExtensionEntryState::Disabled {
            reason: entry.disabled_reason,
            remediation: entry.remediation_markdown.or(entry.remediation),
        },
    };
    ExtensionDefaultEntry {
        name: entry.name,
        title: entry.title,
        state,
        options: entry.options.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_model::settings_dialog::ExtensionsTabState;
    use std::sync::{Arc, Mutex};

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// Build an enabled REST entry (with optional per-scope option overrides) for
    /// the fake seam.
    fn rest_entry(
        name: &str,
        options: Option<BTreeMap<String, String>>,
    ) -> ah_rest_api_contract::ExtensionEnablementEntry {
        ah_rest_api_contract::ExtensionEnablementEntry {
            name: name.to_string(),
            title: None,
            affects_sessions: None,
            state: ExtensionEnablementState::Enabled,
            disabled_reason: None,
            remediation: None,
            remediation_file: None,
            remediation_markdown: None,
            options,
        }
    }

    /// A fake [`ExtensionsApi`] serving a scripted in-memory scope + recording calls, so
    /// the Extensions tab is exercised without a live server. `unavailable` reports the
    /// surface as gated (drives the notice).
    #[derive(Default, Clone)]
    struct FakeExtensionsApi {
        enabled: Arc<Mutex<Vec<ah_rest_api_contract::ExtensionEnablementEntry>>>,
        effective: Arc<Mutex<Vec<ah_rest_api_contract::ExtensionEnablementEntry>>>,
        calls: Arc<Mutex<Vec<String>>>,
        last_add: Arc<Mutex<Vec<ExtensionsWithEntry>>>,
        last_remove: Arc<Mutex<Vec<String>>>,
        unavailable: bool,
    }

    impl FakeExtensionsApi {
        fn response(&self, scope: ExtensionDefaultsScope) -> ExtensionDefaultsResponse {
            ExtensionDefaultsResponse {
                scope: scope.to_rest(),
                workspace_id: None,
                repo_id: None,
                enabled: self.enabled.lock().unwrap().clone(),
                effective: Some(self.effective.lock().unwrap().clone()),
            }
        }
    }

    #[async_trait]
    impl ExtensionsApi for FakeExtensionsApi {
        async fn get_extra_defaults(
            &self,
            scope: ExtensionDefaultsScope,
            _scope_key: Option<String>,
        ) -> Result<ExtensionDefaultsResponse, ExtensionsApiError> {
            self.calls.lock().unwrap().push("get".to_string());
            if self.unavailable {
                return Err(ExtensionsApiError::Unavailable("gated".to_string()));
            }
            Ok(self.response(scope))
        }

        async fn set_extra_defaults(
            &self,
            add: Vec<ExtensionsWithEntry>,
            remove: Vec<String>,
            scope: ExtensionDefaultsScope,
            _scope_key: Option<String>,
        ) -> Result<ExtensionDefaultsResponse, ExtensionsApiError> {
            self.calls.lock().unwrap().push("set".to_string());
            if self.unavailable {
                return Err(ExtensionsApiError::Unavailable("gated".to_string()));
            }
            *self.last_add.lock().unwrap() = add.clone();
            *self.last_remove.lock().unwrap() = remove.clone();
            {
                let mut enabled = self.enabled.lock().unwrap();
                enabled.retain(|e| !remove.contains(&e.name));
                for a in &add {
                    if let Some(existing) = enabled.iter_mut().find(|e| e.name == a.name) {
                        if let Some(o) = &a.options {
                            existing.options = Some(o.clone());
                        }
                    } else {
                        enabled.push(rest_entry(&a.name, a.options.clone()));
                    }
                }
            }
            Ok(self.response(scope))
        }
    }

    #[test]
    fn scope_maps_to_rest_enum() {
        assert_eq!(
            ExtensionDefaultsScope::Org.to_rest(),
            ExtensionOptionsScope::Org
        );
        assert_eq!(
            ExtensionDefaultsScope::Repo.to_rest(),
            ExtensionOptionsScope::Repo
        );
    }

    #[test]
    fn pending_projection_reconstructs_add_with_options_and_remove() {
        let edits = vec![
            (
                "extensions.figma-wireframing.enabled".to_string(),
                "true".to_string(),
            ),
            (
                "extensions.figma-wireframing.options.project".to_string(),
                "storefront".to_string(),
            ),
        ];
        let removes = vec!["extensions.legacy-linter.enabled".to_string()];
        let intent = pending_edits_to_intent(&edits, &removes);
        assert_eq!(intent.add.len(), 1);
        assert_eq!(intent.add[0].name, "figma-wireframing");
        assert_eq!(
            intent.add[0].options.as_ref().unwrap().get("project").map(String::as_str),
            Some("storefront")
        );
        assert_eq!(intent.remove, vec!["legacy-linter".to_string()]);
    }

    #[test]
    fn toggle_off_then_on_supersedes_the_remove() {
        // A toggle-off-then-on records BOTH a remove and a re-enable of the same
        // Extension; the add must win so the removals-win server rule doesn't clobber it.
        let edits = vec![(
            "extensions.figma-wireframing.enabled".to_string(),
            "true".to_string(),
        )];
        let removes = vec!["extensions.figma-wireframing.enabled".to_string()];
        let intent = pending_edits_to_intent(&edits, &removes);
        assert!(intent.remove.is_empty());
        assert_eq!(intent.add.len(), 1);
        assert_eq!(intent.add[0].name, "figma-wireframing");
    }

    #[tokio::test]
    async fn refresh_loads_then_perform_persists() {
        let fake = FakeExtensionsApi::default();
        fake.enabled.lock().unwrap().push(rest_entry(
            "figma-wireframing",
            Some(opts(&[("project", "storefront")])),
        ));
        fake.effective.lock().unwrap().push(rest_entry("org-wide-guardrails", None));

        let mut state = ExtensionsTabState::default();
        extras_refresh(&mut state, &fake).await;
        assert!(!state.is_gated());
        assert_eq!(state.editor.entries.len(), 1);
        assert_eq!(state.editor.entries[0].name, "figma-wireframing");
        assert!(state.editor.effective.contains(&"org-wide-guardrails".to_string()));

        // Persisting an add reaches the seam and reloads the tab.
        let intent = ExtensionsEdits {
            add: vec![ExtensionsWithEntry::name("repo-stats")],
            remove: vec![],
        };
        perform_extras_edits(&mut state, &fake, intent).await;
        assert!(fake.calls.lock().unwrap().iter().any(|c| c == "set"));
        assert!(state.editor.entries.iter().any(|e| e.name == "repo-stats"));
    }

    #[tokio::test]
    async fn unavailable_gates_to_notice() {
        let fake = FakeExtensionsApi {
            unavailable: true,
            ..Default::default()
        };
        let mut state = ExtensionsTabState::default();
        extras_refresh(&mut state, &fake).await;
        assert!(state.is_gated());
        assert_eq!(state.notice.as_deref(), Some(EXTRAS_UNAVAILABLE_NOTICE));
    }

    #[test]
    fn scope_picker_cycles_and_maps_to_rest_query() {
        assert_eq!(ExtensionDefaultsScope::Org.as_query(), "org");
        assert_eq!(ExtensionDefaultsScope::Repo.as_query(), "repo");
        // Forward + backward wrap across the four tiers.
        assert_eq!(
            ExtensionDefaultsScope::Org.next(),
            ExtensionDefaultsScope::Team
        );
        assert_eq!(
            ExtensionDefaultsScope::Repo.next(),
            ExtensionDefaultsScope::Org
        );
        assert_eq!(
            ExtensionDefaultsScope::Org.previous(),
            ExtensionDefaultsScope::Repo
        );
        assert_eq!(ExtensionDefaultsScope::all().len(), 4);
    }

    #[test]
    fn enable_writes_enabled_key_plus_option_overrides() {
        let edits =
            fragment_edits_for_add("figma-wireframing", &opts(&[("project", "storefront")]));
        // The one write path: the enablement key AND the option override key.
        assert_eq!(
            edits[0],
            (
                "extensions.figma-wireframing.enabled".to_string(),
                "true".to_string()
            )
        );
        assert_eq!(
            edits[1],
            (
                "extensions.figma-wireframing.options.project".to_string(),
                "storefront".to_string()
            )
        );
    }

    #[test]
    fn remove_clears_the_enablement_key() {
        assert_eq!(
            fragment_key_for_remove("legacy-linter"),
            "extensions.legacy-linter.enabled"
        );
    }

    #[test]
    fn disabled_extra_surfaces_a_badge_and_is_not_in_enabled_names() {
        let state = ExtensionsDefaultEditorState::new(
            ExtensionDefaultsScope::Org,
            vec![
                ExtensionDefaultEntry {
                    name: "figma-wireframing".to_string(),
                    title: Some("Figma Wireframing".to_string()),
                    state: ExtensionEntryState::Enabled,
                    options: opts(&[("project", "storefront")]),
                },
                ExtensionDefaultEntry {
                    name: "legacy-linter".to_string(),
                    title: Some("Legacy Linter".to_string()),
                    state: ExtensionEntryState::Disabled {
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

        // The disabled Extension is NOT offered as an enabled row …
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
        let mut state =
            ExtensionsDefaultEditorState::new(ExtensionDefaultsScope::Org, vec![], vec![]);
        state.select_next_scope();
        assert_eq!(state.scope, Some(ExtensionDefaultsScope::Team));
        state.select_previous_scope();
        assert_eq!(state.scope, Some(ExtensionDefaultsScope::Org));
    }
}
