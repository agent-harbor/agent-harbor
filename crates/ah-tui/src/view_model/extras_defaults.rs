// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EX17 — the TUI mirror of the WebUI per-scope Extras **default editors**.
//!
//! Mirrors `webui/app/src/routes/(app)/settings.tsx` `ExtrasDefaultEditors`: a
//! `tenant`/`team`/`workspace`/`repo` scope picker over a scope's enabled set, with
//! per-scope option overrides, the EX16 disabled-badge surfacing (never silently
//! dropping a removed Extra), and the fragment-key projection an add/remove writes
//! into the `extensions` config fragment (`extensions.<name>.enabled`,
//! `extensions.<name>.options.<key>`). This is the framework-agnostic view-model the
//! TUI Agent Settings Tab default-set editor renders; it holds no ratatui state so
//! it is unit-testable in isolation (see the tests at the bottom).
//!
//! See `specs/TUI-PRD.md` §"Agent Settings Tab" and
//! `specs/Extras-Marketplace-WebUI.md` §"Per-Workspace / Per-Repository
//! Default Editors".

use ah_rest_api_contract::{
    ExtraDefaultsResponse, ExtraEnablementState, ExtraOptionsScope, ExtrasWithEntry,
    SetExtraDefaultsRequest,
};
use async_trait::async_trait;
use std::collections::BTreeMap;

use crate::view_model::settings_dialog::ExtrasTabState;

/// The scope a default-set edit lands in — the EX11 `extensions` fragment tiers.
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

    /// The shared REST-client scope enum (`org|team|workspace|repo`) this picker
    /// tier maps to for the `GET`/`PUT /api/v1/extensions/defaults` seam.
    pub fn to_rest(&self) -> ExtraOptionsScope {
        match self {
            ExtraDefaultsScope::Org => ExtraOptionsScope::Org,
            ExtraDefaultsScope::Team => ExtraOptionsScope::Team,
            ExtraDefaultsScope::Workspace => ExtraOptionsScope::Workspace,
            ExtraDefaultsScope::Repo => ExtraOptionsScope::Repo,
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
        /// Why the Extra was disabled (`extensions.<name>.disabled-reason`).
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
    /// The per-scope option overrides (`extensions.<name>.options.<key>`).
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

/// The `extensions` config-fragment key/value edits an ENABLE (add) writes at a scope:
/// the `extensions.<name>.enabled = true` key plus one `extensions.<name>.options.<key>`
/// per option override. Mirrors the WebUI `setExtraDefaults({ add: [{ name,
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
/// Mirrors the WebUI `setExtraDefaults({ remove: [name] })` projection.
pub fn fragment_key_for_remove(name: &str) -> String {
    format!("extensions.{name}.enabled")
}

// =============================================================================
// EX17 — the live `ExtrasApi` seam (mirror of `team_management::TeamApi`)
// =============================================================================
//
// The Extras tab loads + persists per-scope defaults against a real server the
// same way the Teams tab loads + edits teams: through an injectable async seam
// backed by `ah_rest_client::RestClient` in production and a fake in tests. Key
// handling stays synchronous (it accumulates the `extensions.<name>.enabled` /
// `.options.<key>` fragment projection into `ExtrasTabState`); the async apply is
// the pair of free functions ([`extras_refresh`] / [`perform_extras_edits`]) the
// dashboard loop and tests drive.

/// The concise gating notice shown when the Extras defaults surface is not
/// available (no live server / org context, or the endpoint is gated). Mirrors
/// the Teams tab's `TEAM_UNAVAILABLE_NOTICE`.
pub const EXTRAS_UNAVAILABLE_NOTICE: &str =
    "Extras defaults require a running server with an org context.";

/// Error surfaced by the [`ExtrasApi`] seam. `Unavailable` is the graceful-gating
/// signal (endpoint gated/absent — 403/404/501 — or no server/org context) and
/// renders as the [`EXTRAS_UNAVAILABLE_NOTICE`]; `Other` is a transient/unexpected
/// failure surfaced on the status line without hiding the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExtrasApiError {
    /// The Extras defaults surface is not available for this deployment / caller.
    Unavailable(String),
    /// A transient / unexpected error performing the request.
    Other(String),
}

/// Map a `RestClientError` to an [`ExtrasApiError`], routing the gating status
/// codes (403 / 404 / 501) and auth failures to `Unavailable` so the tab degrades
/// to its notice instead of erroring.
impl From<ah_rest_client::RestClientError> for ExtrasApiError {
    fn from(err: ah_rest_client::RestClientError) -> Self {
        use ah_rest_client::RestClientError;
        match &err {
            RestClientError::ServerError { status, .. } => {
                let code = status.as_u16();
                if code == 403 || code == 404 || code == 501 {
                    ExtrasApiError::Unavailable(err.to_string())
                } else {
                    ExtrasApiError::Other(err.to_string())
                }
            }
            RestClientError::Auth(_) => ExtrasApiError::Unavailable(err.to_string()),
            _ => ExtrasApiError::Other(err.to_string()),
        }
    }
}

/// The async seam the Extras tab drives. Backed by `ah_rest_client::RestClient` in
/// production (the impl below) and a fake in tests. Each method maps 1:1 onto the
/// typed `ah-rest-client` extras method — no reimplemented HTTP.
#[async_trait]
pub trait ExtrasApi: Send + Sync {
    /// Read a scope's effective enabled set + per-scope option overrides (+ the
    /// computed effective UNION). `scope_key` selects the entity of the finer
    /// scopes: the workspace identity (`ws_<ULID>`) or the repo id (`None` for
    /// org/team, which carry no key).
    async fn get_extra_defaults(
        &self,
        scope: ExtraDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtraDefaultsResponse, ExtrasApiError>;

    /// Add/remove Extras at a scope (removals win), each add carrying its
    /// per-scope option overrides, and return the updated view.
    async fn set_extra_defaults(
        &self,
        add: Vec<ExtrasWithEntry>,
        remove: Vec<String>,
        scope: ExtraDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtraDefaultsResponse, ExtrasApiError>;
}

/// Split a scope key into the `(workspace_id, repo_id)` pair the REST client takes:
/// the key is the workspace identity at `Workspace`, the numeric repo id at `Repo`,
/// and unused at the `Org`/`Team` tiers.
fn split_scope_key(
    scope: ExtraDefaultsScope,
    key: Option<String>,
) -> Result<(Option<String>, Option<i64>), ExtrasApiError> {
    match scope {
        ExtraDefaultsScope::Workspace => Ok((key, None)),
        ExtraDefaultsScope::Repo => match key {
            Some(key) => key
                .parse::<i64>()
                .map(|id| (None, Some(id)))
                .map_err(|_| ExtrasApiError::Other(format!("invalid repo id {key:?}"))),
            None => Ok((None, None)),
        },
        _ => Ok((None, None)),
    }
}

#[async_trait]
impl ExtrasApi for ah_rest_client::RestClient {
    async fn get_extra_defaults(
        &self,
        scope: ExtraDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtraDefaultsResponse, ExtrasApiError> {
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
        add: Vec<ExtrasWithEntry>,
        remove: Vec<String>,
        scope: ExtraDefaultsScope,
        scope_key: Option<String>,
    ) -> Result<ExtraDefaultsResponse, ExtrasApiError> {
        let (workspace_id, repo_id) = split_scope_key(scope, scope_key)?;
        let request = SetExtraDefaultsRequest {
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
/// reconstructed from the accumulated fragment-key projection. This is the Extras
/// analog of `team_management::TeamIntent` — the discrete async action the loop
/// drains and performs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtrasEdits {
    /// Extras to add to (or update in) the scope's enabled set, with options.
    pub add: Vec<ExtrasWithEntry>,
    /// Extra names to remove from the scope's enabled set.
    pub remove: Vec<String>,
}

impl ExtrasEdits {
    /// Whether this edit set carries nothing to apply.
    pub fn is_empty(&self) -> bool {
        self.add.is_empty() && self.remove.is_empty()
    }
}

/// Reconstruct the structured [`ExtrasEdits`] a PUT takes from the accumulated
/// `extensions.<name>.enabled` / `extensions.<name>.options.<key>` fragment-key projection
/// the Extras tab keybindings produce. Adds are grouped by Extra name (first-seen
/// order) with their option overrides; removes are the names whose `enabled` key
/// was cleared. When a name is BOTH re-enabled and removed in the same batch (a
/// toggle-off-then-on), the add supersedes so the PUT reflects the user's final
/// intent — a raw remove would otherwise win server-side (removals win).
pub fn pending_edits_to_intent(
    pending_edits: &[(String, String)],
    pending_removes: &[String],
) -> ExtrasEdits {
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

    let add: Vec<ExtrasWithEntry> = order
        .iter()
        .map(|name| {
            let opts = options.get(name).cloned().unwrap_or_default();
            ExtrasWithEntry {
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
            // The final re-enable supersedes an earlier remove of the same Extra.
            if !added.contains(&name) && !remove.contains(&name) {
                remove.push(name);
            }
        }
    }

    ExtrasEdits { add, remove }
}

/// (Re)load the effective enabled set + options at the tab's current scope into
/// [`ExtrasTabState`], gating on `Unavailable`. Mirrors `teams_refresh`.
pub async fn extras_refresh(state: &mut ExtrasTabState, api: &dyn ExtrasApi) {
    let scope = state.editor.scope.unwrap_or(ExtraDefaultsScope::Org);
    match api.get_extra_defaults(scope, None).await {
        Ok(resp) => state.apply_defaults(scope, resp),
        Err(ExtrasApiError::Unavailable(_)) => state.apply_gated(),
        Err(ExtrasApiError::Other(e)) => {
            state.status = Some(format!("Failed to load Extras defaults: {e}"))
        }
    }
}

/// PUT a drained [`ExtrasEdits`] set to the current scope, then reload the scope so
/// the tab reflects the persisted state. Mirrors `perform_team_intent`.
pub async fn perform_extras_edits(
    state: &mut ExtrasTabState,
    api: &dyn ExtrasApi,
    intent: ExtrasEdits,
) {
    let scope = state.editor.scope.unwrap_or(ExtraDefaultsScope::Org);
    match api.set_extra_defaults(intent.add, intent.remove, scope, None).await {
        Ok(_) => {
            state.status = Some("Extras defaults updated".to_string());
            extras_refresh(state, api).await;
        }
        Err(ExtrasApiError::Unavailable(_)) => state.apply_gated(),
        Err(ExtrasApiError::Other(e)) => {
            state.status = Some(format!("Failed to update Extras defaults: {e}"))
        }
    }
}

/// Convert a REST `ExtraEnablementEntry` into the view-model [`ExtraDefaultEntry`],
/// mapping the EX16 disabled state + its remediation. Used by
/// `ExtrasTabState::apply_defaults`.
pub fn entry_from_rest(entry: ah_rest_api_contract::ExtraEnablementEntry) -> ExtraDefaultEntry {
    let state = match entry.state {
        ExtraEnablementState::Enabled => ExtraEntryState::Enabled,
        ExtraEnablementState::Disabled => ExtraEntryState::Disabled {
            reason: entry.disabled_reason,
            remediation: entry.remediation_markdown.or(entry.remediation),
        },
    };
    ExtraDefaultEntry {
        name: entry.name,
        title: entry.title,
        state,
        options: entry.options.unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view_model::settings_dialog::ExtrasTabState;
    use std::sync::{Arc, Mutex};

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// Build an enabled REST entry (with optional per-scope option overrides) for
    /// the fake seam.
    fn rest_entry(
        name: &str,
        options: Option<BTreeMap<String, String>>,
    ) -> ah_rest_api_contract::ExtraEnablementEntry {
        ah_rest_api_contract::ExtraEnablementEntry {
            name: name.to_string(),
            title: None,
            affects_sessions: None,
            state: ExtraEnablementState::Enabled,
            disabled_reason: None,
            remediation: None,
            remediation_file: None,
            remediation_markdown: None,
            options,
        }
    }

    /// A fake [`ExtrasApi`] serving a scripted in-memory scope + recording calls, so
    /// the Extras tab is exercised without a live server. `unavailable` reports the
    /// surface as gated (drives the notice).
    #[derive(Default, Clone)]
    struct FakeExtrasApi {
        enabled: Arc<Mutex<Vec<ah_rest_api_contract::ExtraEnablementEntry>>>,
        effective: Arc<Mutex<Vec<ah_rest_api_contract::ExtraEnablementEntry>>>,
        calls: Arc<Mutex<Vec<String>>>,
        last_add: Arc<Mutex<Vec<ExtrasWithEntry>>>,
        last_remove: Arc<Mutex<Vec<String>>>,
        unavailable: bool,
    }

    impl FakeExtrasApi {
        fn response(&self, scope: ExtraDefaultsScope) -> ExtraDefaultsResponse {
            ExtraDefaultsResponse {
                scope: scope.to_rest(),
                workspace_id: None,
                repo_id: None,
                enabled: self.enabled.lock().unwrap().clone(),
                effective: Some(self.effective.lock().unwrap().clone()),
            }
        }
    }

    #[async_trait]
    impl ExtrasApi for FakeExtrasApi {
        async fn get_extra_defaults(
            &self,
            scope: ExtraDefaultsScope,
            _scope_key: Option<String>,
        ) -> Result<ExtraDefaultsResponse, ExtrasApiError> {
            self.calls.lock().unwrap().push("get".to_string());
            if self.unavailable {
                return Err(ExtrasApiError::Unavailable("gated".to_string()));
            }
            Ok(self.response(scope))
        }

        async fn set_extra_defaults(
            &self,
            add: Vec<ExtrasWithEntry>,
            remove: Vec<String>,
            scope: ExtraDefaultsScope,
            _scope_key: Option<String>,
        ) -> Result<ExtraDefaultsResponse, ExtrasApiError> {
            self.calls.lock().unwrap().push("set".to_string());
            if self.unavailable {
                return Err(ExtrasApiError::Unavailable("gated".to_string()));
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
        assert_eq!(ExtraDefaultsScope::Org.to_rest(), ExtraOptionsScope::Org);
        assert_eq!(ExtraDefaultsScope::Repo.to_rest(), ExtraOptionsScope::Repo);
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
        // Extra; the add must win so the removals-win server rule doesn't clobber it.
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
        let fake = FakeExtrasApi::default();
        fake.enabled.lock().unwrap().push(rest_entry(
            "figma-wireframing",
            Some(opts(&[("project", "storefront")])),
        ));
        fake.effective.lock().unwrap().push(rest_entry("org-wide-guardrails", None));

        let mut state = ExtrasTabState::default();
        extras_refresh(&mut state, &fake).await;
        assert!(!state.is_gated());
        assert_eq!(state.editor.entries.len(), 1);
        assert_eq!(state.editor.entries[0].name, "figma-wireframing");
        assert!(state.editor.effective.contains(&"org-wide-guardrails".to_string()));

        // Persisting an add reaches the seam and reloads the tab.
        let intent = ExtrasEdits {
            add: vec![ExtrasWithEntry::name("repo-stats")],
            remove: vec![],
        };
        perform_extras_edits(&mut state, &fake, intent).await;
        assert!(fake.calls.lock().unwrap().iter().any(|c| c == "set"));
        assert!(state.editor.entries.iter().any(|e| e.name == "repo-stats"));
    }

    #[tokio::test]
    async fn unavailable_gates_to_notice() {
        let fake = FakeExtrasApi {
            unavailable: true,
            ..Default::default()
        };
        let mut state = ExtrasTabState::default();
        extras_refresh(&mut state, &fake).await;
        assert!(state.is_gated());
        assert_eq!(state.notice.as_deref(), Some(EXTRAS_UNAVAILABLE_NOTICE));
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
