// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Settings Dialog View Model
//!
//! This module provides the comprehensive state and logic for the settings dialog,
//! including tabbed interface, configuration management, and keyboard shortcut editing.

use crate::l10n::tr;
use crate::settings::{FontStyle, KeyBinding, KeyboardOperation, SelectionDialogStyle, Settings};
use ah_domain_types::{
    AgentChoice, AgentSoftware, DEFAULT_AGENT_UI_STYLE_STR, DEFAULT_ALLOW_NETWORK,
    DEFAULT_OUTPUT_FORMAT_STR, DEFAULT_RECORD_OUTPUT,
};
use ah_l10n::t;
use ratatui::crossterm::event::{KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use tracing::error;

/// The configuration key of the default agent selections: a top-level array
/// of `AgentChoice` entries (`specs/Configuration.md`, `default-agents`).
const DEFAULT_AGENTS_KEY: &str = "default-agents";

/// Configuration scope determines which configuration file to write to
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConfigurationScope {
    /// User-level configuration: ~/.config/agent-harbor/config.toml
    User,
    /// Project-level configuration: <repo>/.agents/config.toml
    Project,
    /// Repo-user configuration (VCS-ignored): <repo>/.agents/config.user.toml
    RepoUser,
    /// System/Global configuration (read-only for users): /etc/agent-harbor/config.toml
    System,
}

/// Which button is currently selected in the save-confirmation popup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveConfirmationSelection {
    Yes,
    No,
}

/// State for the confirmation dialog that appears when saving settings
/// to a particular configuration scope from the footer.
#[derive(Debug, Clone)]
pub struct SaveConfirmationState {
    /// Scope the user is about to save to.
    pub scope: ConfigurationScope,
    /// Currently selected button (Yes/No).
    pub selection: SaveConfirmationSelection,
    /// Final result once the user confirms or cancels.
    /// - Some(true): user chose Yes
    /// - Some(false): user chose No / Esc
    /// - None: dialog still awaiting a decision
    pub completed: Option<bool>,
}

impl ConfigurationScope {
    /// Get human-readable name for the scope, in the interface language
    pub fn display_name(&self) -> String {
        match self {
            ConfigurationScope::User => tr(&t!("User", ctx = "configuration scope")),
            ConfigurationScope::Project => tr(&t!("Project", ctx = "configuration scope")),
            ConfigurationScope::RepoUser => tr(&t!("Repo-User", ctx = "configuration scope")),
            ConfigurationScope::System => {
                tr(&t!("System (Read-Only)", ctx = "configuration scope"))
            }
        }
    }

    /// The configuration scope a save into this scope writes (`None` for the
    /// read-only system scope).
    pub fn write_scope(&self) -> Option<config_core::Scope> {
        match self {
            ConfigurationScope::User => Some(config_core::Scope::User),
            ConfigurationScope::Project => Some(config_core::Scope::Repo),
            ConfigurationScope::RepoUser => Some(config_core::Scope::RepoUser),
            ConfigurationScope::System => None,
        }
    }

    /// Check if this scope is writable
    pub fn is_writable(&self) -> bool {
        !matches!(self, ConfigurationScope::System)
    }

    /// Get the configuration file path for this scope
    pub fn config_path(&self, project_root: Option<&PathBuf>) -> Option<PathBuf> {
        match self {
            // The RESOLVED user file (`AH_HOME`, `AH_USER_CONFIG_LOCATION`, the
            // system `user-config-location` key, or the per-platform default;
            // Self-Hosted-Fleet M8), so every caller of this path — not only
            // the dialog's own load/save — agrees with the loader.
            ConfigurationScope::User => Some(config_core::paths::resolve_user_config_path(
                &config_core::paths::system_config_path(),
            )),
            ConfigurationScope::Project => {
                project_root.map(|root| root.join(".agents").join("config.toml"))
            }
            ConfigurationScope::RepoUser => {
                project_root.map(|root| root.join(".agents").join("config.user.toml"))
            }
            ConfigurationScope::System => Some(PathBuf::from("/etc/agent-harbor/config.toml")),
        }
    }
}

/// Tab selection in the settings dialog
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    /// General UI and TUI options
    General,
    /// Keyboard shortcuts configuration
    KeyboardShortcuts,
    /// Agent execution environment settings
    AgentSettings,
    /// Active agents and models selection
    ActiveAgents,
    /// Per-scope Extensions default-set editor (EX17): the TUI mirror of the WebUI
    /// per-scope Extensions default editors, driven by the `extensions_defaults`
    /// view-model (scope picker + enabled set + disabled badges).
    Extensions,
    /// Commercial team-management surface (Org-Team OT7): the TUI mirror of the
    /// WebUI `<PlatformOnly feature="teams">` team admin. Lists the org's teams
    /// with per-team roster expansion + create/rename/delete/add/role/remove
    /// admin actions, driven by the `team_management` view-model. Degrades to a
    /// concise notice when the admin-gated endpoints are unavailable.
    Teams,
}

impl SettingsTab {
    /// Get human-readable tab name, in the interface language
    pub fn display_name(&self) -> String {
        let msg = match self {
            SettingsTab::General => t!("General", ctx = "settings tab"),
            SettingsTab::KeyboardShortcuts => t!("Keyboard Shortcuts", ctx = "settings tab"),
            SettingsTab::AgentSettings => t!("Agent Settings", ctx = "settings tab"),
            SettingsTab::ActiveAgents => t!("Active Agents", ctx = "settings tab"),
            SettingsTab::Extensions => t!("Extensions", ctx = "settings tab"),
            SettingsTab::Teams => t!("Teams", ctx = "settings tab"),
        };
        tr(&msg)
    }

    /// Get a label that fits inside a tab cell of `cell_width` columns.
    ///
    /// The settings dialog remains usable at an 80-column terminal width,
    /// where the full labels no longer fit after adding the Extensions and Teams
    /// tabs. Reserve one blank column on either side whenever possible so
    /// adjacent labels stay visually distinct.
    pub fn display_name_for_width(&self, cell_width: u16) -> String {
        use unicode_width::UnicodeWidthStr;
        let available_width = cell_width.saturating_sub(2) as usize;
        let compact_name = match self {
            SettingsTab::General => t!("General", ctx = "settings tab, compact"),
            SettingsTab::KeyboardShortcuts => t!("Shortcuts", ctx = "settings tab, compact"),
            SettingsTab::AgentSettings => t!("Agent", ctx = "settings tab, compact"),
            SettingsTab::ActiveAgents => t!("Active", ctx = "settings tab, compact"),
            SettingsTab::Extensions => t!("Extension", ctx = "settings tab, compact"),
            SettingsTab::Teams => t!("Teams", ctx = "settings tab, compact"),
        };
        // Three-letter abbreviations for the narrowest cells.
        let minimal_name = match self {
            SettingsTab::General => t!("Gen", ctx = "settings tab, minimal"),
            SettingsTab::KeyboardShortcuts => t!("Key", ctx = "settings tab, minimal"),
            SettingsTab::AgentSettings => t!("Agt", ctx = "settings tab, minimal"),
            SettingsTab::ActiveAgents => t!("Act", ctx = "settings tab, minimal"),
            SettingsTab::Extensions => t!("Ext", ctx = "settings tab, minimal"),
            SettingsTab::Teams => t!("Tms", ctx = "settings tab, minimal"),
        };

        // Display width, not bytes, so translated labels fit too (the same
        // for ASCII English).
        [self.display_name(), tr(&compact_name), tr(&minimal_name)]
            .into_iter()
            .find(|name| UnicodeWidthStr::width(name.as_str()) <= available_width)
            .unwrap_or_default()
    }

    /// Get all tabs in order
    pub fn all() -> Vec<SettingsTab> {
        vec![
            SettingsTab::General,
            SettingsTab::KeyboardShortcuts,
            SettingsTab::AgentSettings,
            SettingsTab::ActiveAgents,
            SettingsTab::Extensions,
            SettingsTab::Teams,
        ]
    }

    /// Get next tab (wraps around)
    pub fn next(&self) -> SettingsTab {
        match self {
            SettingsTab::General => SettingsTab::KeyboardShortcuts,
            SettingsTab::KeyboardShortcuts => SettingsTab::AgentSettings,
            SettingsTab::AgentSettings => SettingsTab::ActiveAgents,
            SettingsTab::ActiveAgents => SettingsTab::Extensions,
            SettingsTab::Extensions => SettingsTab::Teams,
            SettingsTab::Teams => SettingsTab::General,
        }
    }

    /// Get previous tab (wraps around)
    pub fn previous(&self) -> SettingsTab {
        match self {
            SettingsTab::General => SettingsTab::Teams,
            SettingsTab::KeyboardShortcuts => SettingsTab::General,
            SettingsTab::AgentSettings => SettingsTab::KeyboardShortcuts,
            SettingsTab::ActiveAgents => SettingsTab::AgentSettings,
            SettingsTab::Extensions => SettingsTab::ActiveAgents,
            SettingsTab::Teams => SettingsTab::Extensions,
        }
    }
}

/// Keyboard shortcut editing state
#[derive(Debug, Clone, PartialEq)]
pub enum ShortcutEditingState {
    /// Not editing any shortcut
    NotEditing,
    /// Waiting for user to press key combination (operation, is_adding_additional)
    CapturingKeys {
        operation: KeyboardOperation,
        is_adding: bool,
    },
}

/// General settings tab state
#[derive(Debug, Clone)]
pub struct GeneralTabState {
    /// Currently selected field index
    pub selected_field: usize,
    /// Total number of fields
    pub field_count: usize,
    /// Theme name (editable)
    pub theme: String,
    /// Font style selection
    pub font_style: FontStyle,
    /// High contrast mode toggle
    pub high_contrast: bool,
    /// Whether inline workspace term completions should open the suggestions menu
    pub workspace_terms_menu: bool,
    /// Activity lines per card
    pub activity_lines: u16,
    /// Default card height
    pub card_height: u16,
    /// Selection dialog style
    pub dialog_style: SelectionDialogStyle,
    /// Word wrap toggle
    pub word_wrap: bool,
    /// Scroll offset for long lists
    pub scroll_offset: usize,
}

impl Default for GeneralTabState {
    fn default() -> Self {
        Self {
            selected_field: 0,
            // Keep this in sync with the fields rendered in `render_general_tab`
            // (crates/ah-tui/src/view/dialogs.rs).
            field_count: 8,
            theme: "catppuccin-mocha".to_string(),
            font_style: FontStyle::Unicode,
            high_contrast: false,
            workspace_terms_menu: true,
            activity_lines: 10,
            card_height: 20,
            dialog_style: SelectionDialogStyle::Modal,
            word_wrap: true,
            scroll_offset: 0,
        }
    }
}

impl GeneralTabState {
    /// Move to the previous field
    pub fn previous_field(&mut self) {
        if self.selected_field > 0 {
            self.selected_field -= 1;
        } else {
            self.selected_field = self.field_count - 1; // Wrap to last field
        }
    }

    /// Move to the next field
    pub fn next_field(&mut self) {
        if self.selected_field < self.field_count - 1 {
            self.selected_field += 1;
        } else {
            self.selected_field = 0; // Wrap to first field
        }
    }
}

/// Keyboard shortcuts tab state
#[derive(Debug, Clone)]
pub struct KeyboardShortcutsTabState {
    /// Currently selected operation index
    pub selected_operation: usize,
    /// Total number of operations
    pub operation_count: usize,
    /// Editing state for keyboard shortcuts
    pub editing_state: ShortcutEditingState,
    /// Modified keybindings (operation -> bindings)
    pub modified_bindings: HashMap<KeyboardOperation, Vec<KeyBinding>>,
    /// Scroll offset for operation list
    pub scroll_offset: usize,
    /// Search filter for operations
    pub search_filter: String,
}

impl Default for KeyboardShortcutsTabState {
    fn default() -> Self {
        Self {
            selected_operation: 0,
            operation_count: 0,
            editing_state: ShortcutEditingState::NotEditing,
            modified_bindings: HashMap::new(),
            scroll_offset: 0,
            search_filter: String::new(),
        }
    }
}

/// Agent settings tab state
#[derive(Debug, Clone)]
pub struct AgentSettingsTabState {
    /// Currently selected field index
    pub selected_field: usize,
    /// Total number of fields
    pub field_count: usize,
    /// Sandbox profile selection
    pub sandbox_profile: String,
    /// Working copy mode
    pub working_copy_mode: String,
    /// FS snapshots provider
    pub fs_snapshots_provider: String,
    /// Output format mode (text, basic-text, json, stream-json)
    pub output_format: String,
    /// Agent UI style (native, ah)
    pub agent_ui_style: String,
    /// Network permissions toggle
    pub allow_network: bool,
    /// Record sessions toggle
    pub record_sessions: bool,
    /// Non-interactive arena mode toggle
    pub arena_non_interactive: bool,
    /// MCP config path
    pub mcp_config_path: Option<String>,
    /// Whether MCP config path is being edited
    pub mcp_config_path_editing: bool,
    /// Buffer for editing MCP config path
    pub mcp_config_path_buffer: String,
    /// Scroll offset
    pub scroll_offset: usize,
}

impl Default for AgentSettingsTabState {
    fn default() -> Self {
        Self {
            selected_field: 0,
            field_count: 9, // sandbox, working_copy, fs_snapshots, output_format, agent_ui_style, allow_network, record_sessions, arena_non_interactive, mcp_config_path
            sandbox_profile: "local".to_string(),
            working_copy_mode: "isolated".to_string(),
            fs_snapshots_provider: "auto".to_string(),
            // Default to native agent UI style (agents run with their native TUI)
            output_format: DEFAULT_OUTPUT_FORMAT_STR.to_string(),
            agent_ui_style: DEFAULT_AGENT_UI_STYLE_STR.to_string(),
            allow_network: DEFAULT_ALLOW_NETWORK,
            record_sessions: DEFAULT_RECORD_OUTPUT,
            arena_non_interactive: false,
            mcp_config_path: None,
            mcp_config_path_editing: false,
            mcp_config_path_buffer: String::new(),
            scroll_offset: 0,
        }
    }
}

impl AgentSettingsTabState {
    /// Create new state initialized from Settings
    pub fn from_settings(settings: &crate::Settings) -> Self {
        Self {
            selected_field: 0,
            field_count: 9, // sandbox, working_copy, fs_snapshots, output_format, agent_ui_style, allow_network, record_sessions, arena_non_interactive, mcp_config_path
            sandbox_profile: "local".to_string(),
            working_copy_mode: "in-place".to_string(),
            fs_snapshots_provider: "disable".to_string(),
            output_format: settings.output_format(),
            agent_ui_style: settings.agent_ui_style(),
            allow_network: settings.allow_network(),
            record_sessions: settings.record_output(),
            arena_non_interactive: settings.arena_non_interactive(),
            mcp_config_path: settings.mcp_config_path(),
            mcp_config_path_editing: false,
            mcp_config_path_buffer: String::new(),
            scroll_offset: 0,
        }
    }

    /// Move to the previous field
    pub fn previous_field(&mut self) {
        if self.selected_field > 0 {
            self.selected_field -= 1;
        } else {
            self.selected_field = self.field_count - 1; // Wrap to last field
        }
    }

    /// Move to the next field
    pub fn next_field(&mut self) {
        if self.selected_field < self.field_count - 1 {
            self.selected_field += 1;
        } else {
            self.selected_field = 0; // Wrap to first field
        }
    }
}

/// Row type for the Active Agents tab list.
///
/// This allows the UI to present a hierarchical view:
/// - A single global toggle affecting all agents/models
/// - Per-agent group headers (software + version)
/// - Individual model choices under each agent group
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveAgentsRow {
    /// Global row that toggles all agents and models
    AllAgentsToggle,
    /// Header row for a specific agent software + version
    AgentGroup {
        software: AgentSoftware,
        version: String,
    },
    /// Row for a specific agent/model choice, referencing its index in available_agents
    AgentModel { index: usize },
}

/// Active agents tab state
#[derive(Debug, Clone, Default)]
pub struct ActiveAgentsTabState {
    /// Currently selected row index within the hierarchical list
    pub selected_agent: usize,
    /// List of available agent choices (flat source of truth)
    pub available_agents: Vec<AgentChoice>,
    /// Set of enabled agent choices
    pub enabled_agents: Vec<AgentChoice>,
    /// Experimental agents toggle states
    pub experimental_toggles: HashMap<AgentSoftware, bool>,
    /// Scroll offset
    pub scroll_offset: usize,
}

impl ActiveAgentsTabState {
    /// Build the hierarchical row list for the Active Agents tab.
    ///
    /// Rows are ordered as:
    /// - Global "all agents" toggle
    /// - For each (software, version) group in the order they first appear
    ///   in available_agents:
    ///     - Agent group header
    ///     - One row per model belonging to that group
    pub fn rows(&self) -> Vec<ActiveAgentsRow> {
        let mut rows = Vec::new();

        if self.available_agents.is_empty() {
            return rows;
        }

        // Always start with a global toggle row
        rows.push(ActiveAgentsRow::AllAgentsToggle);

        use std::collections::HashMap as StdHashMap;

        // Group indices by (software, version) while preserving first-seen order
        let mut groups: StdHashMap<(AgentSoftware, String), Vec<usize>> = StdHashMap::new();
        let mut group_order: Vec<(AgentSoftware, String)> = Vec::new();

        for (idx, choice) in self.available_agents.iter().enumerate() {
            let key = (choice.agent.software, choice.agent.version.clone());
            if !groups.contains_key(&key) {
                group_order.push(key.clone());
            }
            groups.entry(key).or_default().push(idx);
        }

        for (software, version) in &group_order {
            rows.push(ActiveAgentsRow::AgentGroup {
                software: *software,
                version: version.clone(),
            });

            if let Some(indices) = groups.get(&((*software), (*version).clone())) {
                for index in indices {
                    rows.push(ActiveAgentsRow::AgentModel { index: *index });
                }
            }
        }

        rows
    }

    /// Number of rows currently visible in the Active Agents tab
    pub fn row_count(&self) -> usize {
        self.rows().len()
    }

    /// Return true if all available agents are currently enabled
    pub fn all_agents_enabled(&self) -> bool {
        if self.available_agents.is_empty() {
            return false;
        }
        self.available_agents.iter().all(|choice| self.enabled_agents.contains(choice))
    }

    /// Return true if at least one agent is enabled
    pub fn any_agents_enabled(&self) -> bool {
        !self.enabled_agents.is_empty()
    }

    /// Return (all_enabled, any_enabled) for a specific (software, version) group
    pub fn group_enabled_state(&self, software: &AgentSoftware, version: &str) -> (bool, bool) {
        let mut any = false;
        let mut all = true;
        let mut found_any = false;

        for choice in &self.available_agents {
            if &choice.agent.software == software && choice.agent.version == version {
                found_any = true;
                let enabled = self.enabled_agents.contains(choice);
                any |= enabled;
                if !enabled {
                    all = false;
                }
            }
        }

        if !found_any {
            (false, false)
        } else {
            (all, any)
        }
    }
}

/// Extensions settings tab state (EX17).
///
/// Wraps the framework-agnostic [`ExtensionsDefaultEditorState`] view-model (scope
/// picker + enabled set + EX16 disabled badges) with the ratatui-facing cursor
/// state and the accumulated fragment-key projection the keybindings produce. A
/// user disable is tracked as an overlay set rather than mutating the loaded EX16
/// `state`, so the removed-from-catalog remediation is never clobbered.
#[derive(Debug, Clone, Default)]
pub struct ExtensionsTabState {
    /// The per-scope default editor view-model (scope + entries + effective set).
    pub editor: crate::view_model::extensions_defaults::ExtensionsDefaultEditorState,
    /// Currently selected row within the enabled-set list.
    pub selected_row: usize,
    /// Extensions the user turned OFF for the selected scope (overlay over the loaded
    /// enablement, so the EX16 disabled state is preserved).
    pub disabled_by_user: std::collections::BTreeSet<String>,
    /// The `extensions.<name>.enabled` / `extensions.<name>.options.<key>` fragment writes
    /// the keybindings produced for an ADD (mirrors `fragment_edits_for_add`).
    pub pending_edits: Vec<(String, String)>,
    /// The `extensions.<name>.enabled` keys a REMOVE cleared (mirrors
    /// `fragment_key_for_remove`).
    pub pending_removes: Vec<String>,
    /// The gating notice when the Extensions defaults surface is unavailable (no live
    /// server / org, or the endpoint is gated). Mirrors `TeamsTabState::notice`.
    pub notice: Option<String>,
    /// A transient one-line status / action-feedback message (load / save errors,
    /// "updated"). Mirrors `TeamsTabState::status`.
    pub status: Option<String>,
}

impl ExtensionsTabState {
    /// Number of navigable rows (the enabled + disabled entries for the scope).
    pub fn row_count(&self) -> usize {
        self.editor.entries.len()
    }

    /// Whether the tab is currently gated to the unavailable notice.
    pub fn is_gated(&self) -> bool {
        self.notice.is_some()
    }

    /// Whether there are accumulated fragment-key edits awaiting a PUT.
    pub fn has_pending(&self) -> bool {
        !self.pending_edits.is_empty() || !self.pending_removes.is_empty()
    }

    /// Gate the tab: hide the enabled set and show the unavailable notice, and drop
    /// any accumulated edits (they cannot be persisted without a live surface).
    /// Mirrors `TeamsTabState::apply_gated`.
    pub fn apply_gated(&mut self) {
        self.editor.entries.clear();
        self.editor.effective.clear();
        self.selected_row = 0;
        self.disabled_by_user.clear();
        self.pending_edits.clear();
        self.pending_removes.clear();
        self.notice =
            Some(crate::view_model::extensions_defaults::EXTRAS_UNAVAILABLE_NOTICE.to_string());
    }

    /// Replace the enabled set + effective union from a fresh server read, mapping
    /// each REST entry (with its EX16 disabled state + options) into the view-model
    /// and clearing the per-session overlay + pending edits. Mirrors
    /// `TeamsTabState::apply_teams`.
    pub fn apply_defaults(
        &mut self,
        scope: crate::view_model::extensions_defaults::ExtensionDefaultsScope,
        resp: ah_rest_api_contract::ExtensionDefaultsResponse,
    ) {
        use crate::view_model::extensions_defaults::entry_from_rest;

        self.editor.scope = Some(scope);
        self.editor.entries = resp.enabled.into_iter().map(entry_from_rest).collect();
        self.editor.effective =
            resp.effective.unwrap_or_default().into_iter().map(|e| e.name).collect();
        self.selected_row = 0;
        self.disabled_by_user.clear();
        self.pending_edits.clear();
        self.pending_removes.clear();
        self.notice = None;
        self.status = None;
    }

    /// Drain the accumulated fragment-key edits into the structured
    /// [`ExtensionsEdits`](crate::view_model::extensions_defaults::ExtensionsEdits) a PUT takes,
    /// returning `None` when nothing is pending. Mirrors the Teams tab's
    /// `take_pending_team_intent` drain.
    pub fn take_pending_intent(
        &mut self,
    ) -> Option<crate::view_model::extensions_defaults::ExtensionsEdits> {
        if !self.has_pending() {
            return None;
        }
        let intent = crate::view_model::extensions_defaults::pending_edits_to_intent(
            &self.pending_edits,
            &self.pending_removes,
        );
        self.pending_edits.clear();
        self.pending_removes.clear();
        if intent.is_empty() {
            None
        } else {
            Some(intent)
        }
    }

    /// The currently selected entry, if any.
    pub fn selected_entry(
        &self,
    ) -> Option<&crate::view_model::extensions_defaults::ExtensionDefaultEntry> {
        self.editor.entries.get(self.selected_row)
    }

    /// Whether the row for `name` is effectively enabled (loaded-enabled AND not
    /// turned off by the user in this session).
    pub fn is_row_enabled(&self, name: &str) -> bool {
        self.editor
            .entries
            .iter()
            .find(|e| e.name == name)
            .map(|e| !e.is_disabled() && !self.disabled_by_user.contains(name))
            .unwrap_or(false)
    }

    /// Move the row cursor up (bounded at the top).
    pub fn select_previous_row(&mut self) {
        if self.selected_row > 0 {
            self.selected_row -= 1;
        }
    }

    /// Move the row cursor down (bounded at the last row).
    pub fn select_next_row(&mut self) {
        if self.selected_row + 1 < self.row_count() {
            self.selected_row += 1;
        }
    }

    /// Toggle the selected Extension's enablement for the scope, recording the
    /// `extensions.<name>.enabled` (+ `extensions.<name>.options.<key>` on enable)
    /// fragment-key projection the edit writes. EX16 disabled rows (removed from
    /// the catalog) are not user-toggleable and are left untouched.
    ///
    /// Returns true when a toggle was applied.
    pub fn toggle_selected(&mut self) -> bool {
        use crate::view_model::extensions_defaults::{
            fragment_edits_for_add, fragment_key_for_remove,
        };

        let Some(entry) = self.editor.entries.get(self.selected_row) else {
            return false;
        };
        if entry.is_disabled() {
            // A removed-from-catalog Extension surfaces remediation; it is not a
            // user-toggleable enablement row.
            return false;
        }
        let name = entry.name.clone();
        let options = entry.options.clone();

        if self.disabled_by_user.contains(&name) {
            // Re-enable → record the add projection (enablement + option keys).
            self.disabled_by_user.remove(&name);
            for edit in fragment_edits_for_add(&name, &options) {
                self.pending_edits.push(edit);
            }
        } else {
            // Disable → record the remove projection (clears the enablement key).
            self.disabled_by_user.insert(name.clone());
            self.pending_removes.push(fragment_key_for_remove(&name));
        }
        true
    }

    /// Record a per-task/​per-scope option override for the selected Extension,
    /// writing the `extensions.<name>.options.<key>` fragment-key projection.
    /// Returns true when applied.
    pub fn set_selected_option(&mut self, key: &str, value: &str) -> bool {
        let Some(entry) = self.editor.entries.get_mut(self.selected_row) else {
            return false;
        };
        entry.options.insert(key.to_string(), value.to_string());
        let name = entry.name.clone();
        self.pending_edits.push((
            format!("extensions.{name}.options.{key}"),
            value.to_string(),
        ));
        true
    }
}

/// Comprehensive settings dialog state
#[derive(Debug, Clone)]
pub struct SettingsDialogState {
    /// Currently active tab
    pub active_tab: SettingsTab,
    /// Configuration scope (which file to write to)
    pub config_scope: ConfigurationScope,
    /// Whether the scope selector at the bottom is focused
    pub scope_selector_focused: bool,
    /// General tab state
    pub general: GeneralTabState,
    /// Keyboard shortcuts tab state
    pub keyboard: KeyboardShortcutsTabState,
    /// Agent settings tab state
    pub agent: AgentSettingsTabState,
    /// Active agents tab state
    pub active_agents: ActiveAgentsTabState,
    /// Extensions default-set editor tab state (EX17)
    pub extras: ExtensionsTabState,
    /// Commercial team-management tab state (OT7). Holds the org's teams +
    /// roster + gating notice; REST access goes through the injectable
    /// `team_management::TeamApi` seam performed by the TUI loop / tests.
    pub teams: crate::view_model::team_management::TeamsTabState,
    /// The most recent Teams-tab admin action produced by a keybinding, awaiting
    /// the loop to perform it via `team_management::perform_team_intent`. Drained
    /// by the caller each turn (`take_pending_team_intent`).
    pub pending_team_intent: Option<crate::view_model::team_management::TeamIntent>,
    /// Whether the live dashboard loop has already loaded the Teams tab's team
    /// list for the current visit to that tab (OT7). The loop lazily lists teams
    /// the first time the tab is shown and resets this on every tab switch, so
    /// re-entering the tab re-fetches. Not persisted to config.
    pub teams_synced: bool,
    /// Whether the live dashboard loop has already loaded the Extensions tab's per-scope
    /// defaults for the current visit to that tab (EX17). Mirrors `teams_synced`:
    /// the loop lazily loads the effective set the first time the tab is shown and
    /// resets this on every tab switch, so re-entering re-fetches. Not persisted.
    pub extras_synced: bool,
    /// Whether there are unsaved changes
    pub has_unsaved_changes: bool,
    /// Project root directory (needed for project/repo-user scopes)
    pub project_root: Option<PathBuf>,
    /// Optional save confirmation dialog state when committing settings
    /// to a configuration scope from the footer.
    pub save_confirmation: Option<SaveConfirmationState>,
    /// The dialog values the last [`Self::save_to_scope`] did not write
    /// because a pin bound below the selected scope covers them
    /// (`specs/Configuration.md` §"Admin-enforced values"). Shown in the dialog
    /// — each names the key, the scope, the pinning scope and the pinned path —
    /// until the next save; a save that leaves any out keeps the dialog open.
    pub unsaved_pinned: Vec<config_core::provenance::PinnedWrite>,
}

impl SettingsDialogState {
    /// Create new settings dialog state from current settings
    pub fn new(settings: &Settings, project_root: Option<PathBuf>) -> Self {
        let mut state = Self {
            active_tab: SettingsTab::General,
            config_scope: ConfigurationScope::User,
            scope_selector_focused: false,
            general: GeneralTabState::default(),
            keyboard: KeyboardShortcutsTabState::default(),
            agent: AgentSettingsTabState::from_settings(settings),
            active_agents: ActiveAgentsTabState::default(),
            extras: ExtensionsTabState::default(),
            teams: crate::view_model::team_management::TeamsTabState::default(),
            pending_team_intent: None,
            teams_synced: false,
            extras_synced: false,
            has_unsaved_changes: false,
            project_root,
            save_confirmation: None,
            unsaved_pinned: Vec::new(),
        };

        // Initialize state from settings
        state.load_from_settings(settings);
        state
    }

    /// Load settings into dialog state
    pub fn load_from_settings(&mut self, settings: &Settings) {
        // Load general settings from Settings struct where available
        // Theme, high_contrast, card_height and word_wrap are driven by TuiConfig
        // and persisted via the TOML that this dialog writes, but they do not yet
        // have direct representations in Settings. For now we synchronize only the
        // fields that are plumbed through Settings and used by the TUI at runtime.

        // Activity lines (number of activity rows shown for tasks)
        self.general.activity_lines = settings.activity_rows() as u16;

        // Font style used for symbols and icons
        self.general.font_style = settings.font_style();

        // Selection dialog style preference
        self.general.dialog_style = settings.selection_dialog_style();

        // Workspace terms autocomplete menu toggle
        self.general.workspace_terms_menu = settings.workspace_terms_menu();

        // Load active agents
        if let Some(agents) = &settings.default_agents {
            self.active_agents.enabled_agents = agents.clone();
        }

        // Load agent settings from TOML config
        self.load_agent_settings_from_toml();
        // Load agent execution defaults into Agent Settings tab when available.
        // These correspond to the [agent] section written by build_toml_content().
        if let Some(profile) = &settings.agent_sandbox_profile {
            self.agent.sandbox_profile = profile.clone();
        }
        if let Some(mode) = &settings.agent_working_copy_mode {
            self.agent.working_copy_mode = mode.clone();
        }
        if let Some(provider) = &settings.agent_harbor_fs_snapshots_provider {
            self.agent.fs_snapshots_provider = provider.clone();
        }
        // Note: tui_style was discontinued and has no effect
        if let Some(format) = &settings.agent_output_format {
            self.agent.output_format = format.clone();
        }
        if let Some(allow) = settings.agent_allow_network {
            self.agent.allow_network = allow;
        }
        if let Some(record) = settings.agent_record_sessions {
            self.agent.record_sessions = record;
        }
        if let Some(non_interactive) = settings.agent_arena_non_interactive {
            self.agent.arena_non_interactive = non_interactive;
        }

        // Initialize keyboard shortcuts tab operation count based on the
        // operations currently exposed in the Settings dialog.
        self.keyboard.operation_count = Self::keyboard_operations_for_tab().len();

        self.has_unsaved_changes = false;
    }

    /// Load agent settings from TOML configuration files
    fn load_agent_settings_from_toml(&mut self) {
        use std::fs;

        // Try to load from the current config scope, using the resolved user
        // path so the dialog reads from the same file it writes (M8).
        if let Some(config_path) = self.resolved_config_path() {
            if config_path.exists() {
                match fs::read_to_string(&config_path) {
                    Ok(content) => {
                        match toml::from_str::<toml::Value>(&content) {
                            Ok(toml_value) => {
                                self.load_agent_settings_from_toml_value(&toml_value);
                            }
                            Err(e) => {
                                // Log error but don't fail - use defaults
                                error!(
                                    "Failed to parse TOML config at {}: {}",
                                    config_path.display(),
                                    e
                                );
                            }
                        }
                    }
                    Err(e) => {
                        // Log error but don't fail - use defaults
                        error!(
                            "Failed to read TOML config at {}: {}",
                            config_path.display(),
                            e
                        );
                    }
                }
            }
        }
    }

    /// Load agent settings from parsed TOML value
    fn load_agent_settings_from_toml_value(&mut self, toml_value: &toml::Value) {
        if let Some(agent_table) = toml_value.get("agent") {
            if let Some(agent_table) = agent_table.as_table() {
                // Load sandbox profile
                if let Some(sandbox_profile) = agent_table.get("sandbox-profile") {
                    if let Some(s) = sandbox_profile.as_str() {
                        self.agent.sandbox_profile = s.to_string();
                    }
                }

                // Load working copy mode
                if let Some(working_copy_mode) = agent_table.get("working-copy-mode") {
                    if let Some(s) = working_copy_mode.as_str() {
                        self.agent.working_copy_mode = s.to_string();
                    }
                }

                // Load fs snapshots provider
                if let Some(fs_snapshots_provider) = agent_table.get("fs-snapshots-provider") {
                    if let Some(s) = fs_snapshots_provider.as_str() {
                        self.agent.fs_snapshots_provider = s.to_string();
                    }
                }

                // Load output format
                if let Some(output_format) = agent_table.get("output-format") {
                    if let Some(s) = output_format.as_str() {
                        self.agent.output_format = s.to_string();
                    }
                }

                // Load agent UI style (with backward compatibility for output-flavor)
                if let Some(ui_style) =
                    agent_table.get("agent-ui-style").or_else(|| agent_table.get("output-flavor"))
                {
                    if let Some(s) = ui_style.as_str() {
                        self.agent.agent_ui_style = s.to_string();
                    }
                }

                // Load allow network
                if let Some(allow_network) = agent_table.get("allow-network") {
                    if let Some(b) = allow_network.as_bool() {
                        self.agent.allow_network = b;
                    }
                }

                // Load record sessions
                if let Some(record_sessions) = agent_table.get("record-sessions") {
                    if let Some(b) = record_sessions.as_bool() {
                        self.agent.record_sessions = b;
                    }
                }

                // Load arena non-interactive mode
                if let Some(arena_ni) = agent_table.get("arena-non-interactive") {
                    if let Some(b) = arena_ni.as_bool() {
                        self.agent.arena_non_interactive = b;
                    }
                }

                // Load MCP config path
                if let Some(mcp_config_path) = agent_table.get("mcp-config-path") {
                    if let Some(s) = mcp_config_path.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            self.agent.mcp_config_path = Some(trimmed.to_string());
                        } else {
                            self.agent.mcp_config_path = None;
                        }
                    }
                }
            }
        }
    }

    /// Operations currently exposed in the Keyboard Shortcuts tab.
    ///
    /// NOTE: This is intentionally limited to the subset rendered in the
    /// keyboard shortcuts UI. Additional operations can be added here as the
    /// dialog grows more capable.
    fn keyboard_operations_for_tab() -> &'static [KeyboardOperation] {
        use crate::settings::KeyboardOperation::*;

        const OPS: &[KeyboardOperation] = &[
            MoveToBeginningOfLine,
            MoveToEndOfLine,
            DeleteCharacterForward,
            ActivateCurrentItem,
            DraftNewTask,
        ];

        OPS
    }

    /// Convert a KeyboardOperation into a stable configuration key name.
    ///
    /// We intentionally use kebab-case derived from the Rust variant name so
    /// that multi-word operations like `MoveToBeginningOfLine` become
    /// `move-to-beginning-of-line` in the `[keyboard]` TOML section.
    fn keyboard_operation_config_key(operation: &KeyboardOperation) -> String {
        let name = format!("{:?}", operation);
        Self::camel_case_to_kebab_case(&name)
    }

    /// Convert a CamelCase or SCREAMING_SNAKE_CASE identifier into kebab-case.
    fn camel_case_to_kebab_case(name: &str) -> String {
        let mut result = String::with_capacity(name.len());
        let mut prev_was_separator = false;

        for (i, ch) in name.chars().enumerate() {
            if ch == '_' {
                if !prev_was_separator && !result.is_empty() {
                    result.push('-');
                }
                prev_was_separator = true;
                continue;
            }

            let is_upper = ch.is_uppercase();

            if is_upper {
                if i != 0 && !prev_was_separator {
                    result.push('-');
                }
                for lc in ch.to_lowercase() {
                    result.push(lc);
                }
            } else {
                result.push(ch);
            }

            prev_was_separator = false;
        }

        result
    }

    /// Resolve the KeyboardOperation corresponding to the currently selected
    /// row in the Keyboard Shortcuts tab, if any.
    fn operation_for_selected_index(&self) -> Option<KeyboardOperation> {
        Self::keyboard_operations_for_tab()
            .get(self.keyboard.selected_operation)
            .copied()
    }

    /// Check if current scope is writable
    pub fn is_scope_writable(&self) -> bool {
        self.config_scope.is_writable()
    }

    /// Returns true if a save confirmation dialog is currently active and
    /// waiting for the user's decision.
    pub fn is_save_confirmation_active(&self) -> bool {
        matches!(
            self.save_confirmation,
            Some(SaveConfirmationState {
                completed: None,
                ..
            })
        )
    }

    /// Consume the current confirmation result (if any) and clear the
    /// confirmation state. Returns Some(true) for Yes, Some(false) for No,
    /// or None if no decision has been made.
    pub fn take_save_confirmation_result(&mut self) -> Option<bool> {
        if let Some(state) = self.save_confirmation.as_ref() {
            if let Some(result) = state.completed {
                self.save_confirmation = None;
                return Some(result);
            }
        }
        None
    }

    /// Navigate to next tab
    pub fn next_tab(&mut self) {
        self.active_tab = self.active_tab.next();
        // Re-fetch the Teams / Extensions tab's live state the next time it is shown.
        self.teams_synced = false;
        self.extras_synced = false;
    }

    /// Navigate to previous tab
    pub fn previous_tab(&mut self) {
        self.active_tab = self.active_tab.previous();
        // Re-fetch the Teams / Extensions tab's live state the next time it is shown.
        self.teams_synced = false;
        self.extras_synced = false;
    }

    /// Navigate up within the current tab
    pub fn navigate_up(&mut self) {
        if self.scope_selector_focused {
            self.scope_selector_focused = false;
            return;
        }

        match self.active_tab {
            SettingsTab::General => {
                if self.general.selected_field > 0 {
                    self.general.selected_field -= 1;
                }
            }
            SettingsTab::KeyboardShortcuts => {
                if self.keyboard.selected_operation > 0 {
                    self.keyboard.selected_operation -= 1;
                    // Update scroll if needed
                    if self.keyboard.selected_operation < self.keyboard.scroll_offset {
                        self.keyboard.scroll_offset = self.keyboard.selected_operation;
                    }
                }
            }
            SettingsTab::AgentSettings => {
                if self.agent.selected_field > 0 {
                    self.agent.selected_field -= 1;
                }
            }
            SettingsTab::ActiveAgents => {
                if self.active_agents.selected_agent > 0 {
                    self.active_agents.selected_agent -= 1;
                }
            }
            SettingsTab::Extensions => {
                self.extras.select_previous_row();
            }
            SettingsTab::Teams => {
                // Team-list / roster navigation is handled by the Teams
                // view-model's own key handler (`handle_teams_tab_key`).
            }
        }
    }

    /// Navigate down within the current tab
    pub fn navigate_down(&mut self) {
        if self.scope_selector_focused {
            return;
        }

        match self.active_tab {
            SettingsTab::General => {
                if self.general.selected_field + 1 < self.general.field_count {
                    self.general.selected_field += 1;
                } else {
                    self.scope_selector_focused = true;
                }
            }
            SettingsTab::KeyboardShortcuts => {
                if self.keyboard.selected_operation + 1 < self.keyboard.operation_count {
                    self.keyboard.selected_operation += 1;
                    // Update scroll if needed (assuming 20 visible items)
                    if self.keyboard.selected_operation >= self.keyboard.scroll_offset + 20 {
                        self.keyboard.scroll_offset = self.keyboard.selected_operation - 19;
                    }
                }
            }
            SettingsTab::AgentSettings => {
                if self.agent.selected_field + 1 < self.agent.field_count {
                    self.agent.selected_field += 1;
                } else {
                    self.scope_selector_focused = true;
                }
            }
            SettingsTab::ActiveAgents => {
                let row_count = self.active_agents.row_count();
                if row_count > 0 && self.active_agents.selected_agent + 1 < row_count {
                    self.active_agents.selected_agent += 1;
                }
            }
            SettingsTab::Extensions => {
                let row_count = self.extras.row_count();
                if row_count > 0 && self.extras.selected_row + 1 < row_count {
                    self.extras.select_next_row();
                } else {
                    self.scope_selector_focused = true;
                }
            }
            SettingsTab::Teams => {
                // Team-list / roster navigation is handled by the Teams
                // view-model's own key handler (`handle_teams_tab_key`).
            }
        }
    }

    /// Cycle through options for the currently selected field
    pub fn cycle_current_field(&mut self, forward: bool) {
        self.has_unsaved_changes = true;

        match self.active_tab {
            SettingsTab::General => match self.general.selected_field {
                1 => {
                    // Font style cycling
                    self.general.font_style = match self.general.font_style {
                        FontStyle::Unicode if forward => FontStyle::NerdFont,
                        FontStyle::NerdFont if forward => FontStyle::Ascii,
                        FontStyle::Ascii if forward => FontStyle::Unicode,
                        FontStyle::Unicode => FontStyle::Ascii,
                        FontStyle::NerdFont => FontStyle::Unicode,
                        FontStyle::Ascii => FontStyle::NerdFont,
                    };
                }
                2 => {
                    // High contrast toggle
                    self.general.high_contrast = !self.general.high_contrast;
                }
                3 => {
                    // Activity Lines: increment/decrement by 1 (bounded)
                    let delta: i16 = if forward { 1 } else { -1 };
                    let current = self.general.activity_lines as i16;
                    let next = (current + delta).clamp(1, 99);
                    self.general.activity_lines = next as u16;
                }
                4 => {
                    // Card Height: increment/decrement by 1 (bounded)
                    let delta: i16 = if forward { 1 } else { -1 };
                    let current = self.general.card_height as i16;
                    let next = (current + delta).clamp(4, 120);
                    self.general.card_height = next as u16;
                }
                5 => {
                    // Dialog style cycling
                    self.general.dialog_style = match self.general.dialog_style {
                        SelectionDialogStyle::Modal if forward => SelectionDialogStyle::Inline,
                        SelectionDialogStyle::Inline if forward => SelectionDialogStyle::Default,
                        SelectionDialogStyle::Default if forward => SelectionDialogStyle::Modal,
                        SelectionDialogStyle::Modal => SelectionDialogStyle::Default,
                        SelectionDialogStyle::Inline => SelectionDialogStyle::Modal,
                        SelectionDialogStyle::Default => SelectionDialogStyle::Inline,
                    };
                }
                6 => {
                    // Word wrap toggle
                    self.general.word_wrap = !self.general.word_wrap;
                }
                7 => {
                    // Workspace terms menu toggle
                    let _ = forward;
                    self.general.workspace_terms_menu = !self.general.workspace_terms_menu;
                }
                _ => {}
            },
            SettingsTab::AgentSettings => match self.agent.selected_field {
                3 => {
                    // Output format cycling: text -> basic-text -> json -> stream-json
                    self.agent.output_format = match self.agent.output_format.as_str() {
                        "text" if forward => "basic-text".to_string(),
                        "basic-text" if forward => "json".to_string(),
                        "json" if forward => "stream-json".to_string(),
                        "stream-json" if forward => "text".to_string(),
                        "text" => "stream-json".to_string(),
                        "basic-text" => "text".to_string(),
                        "json" => "basic-text".to_string(),
                        "stream-json" => "json".to_string(),
                        _ => DEFAULT_OUTPUT_FORMAT_STR.to_string(),
                    };
                }
                4 => {
                    // Agent UI style cycling: native <-> ah
                    self.agent.agent_ui_style = match self.agent.agent_ui_style.as_str() {
                        "native" => "ah".to_string(),
                        "ah" => "native".to_string(),
                        _ => DEFAULT_AGENT_UI_STYLE_STR.to_string(),
                    };
                }
                5 => {
                    // Allow network toggle
                    self.agent.allow_network = !self.agent.allow_network;
                }
                6 => {
                    // Record sessions toggle
                    self.agent.record_sessions = !self.agent.record_sessions;
                }
                7 => {
                    // Arena non-interactive mode toggle
                    self.agent.arena_non_interactive = !self.agent.arena_non_interactive;
                }
                _ => {}
            },
            SettingsTab::ActiveAgents => {
                // Delegate to the Active Agents toggle logic, which understands the
                // hierarchical row model (all-agents, agent groups, individual models).
                self.toggle_selected_agent();
            }
            _ => {}
        }
    }

    /// Start capturing keyboard shortcut for the selected operation
    pub fn start_shortcut_capture(&mut self, is_adding: bool) {
        if self.active_tab == SettingsTab::KeyboardShortcuts {
            if let Some(operation) = self.operation_for_selected_index() {
                self.keyboard.editing_state = ShortcutEditingState::CapturingKeys {
                    operation,
                    is_adding,
                };
            }
        }
    }

    /// Capture a key event for keyboard shortcut binding
    pub fn capture_key_event(&mut self, event: KeyEvent) -> bool {
        if let ShortcutEditingState::CapturingKeys {
            operation,
            is_adding,
        } = self.keyboard.editing_state
        {
            // Create KeyBinding from the captured event
            let binding = KeyBinding {
                key: format!("{:?}", event.code),
                ctrl: event.modifiers.contains(KeyModifiers::CONTROL),
                alt: event.modifiers.contains(KeyModifiers::ALT),
                shift: event.modifiers.contains(KeyModifiers::SHIFT),
                super_key: event.modifiers.contains(KeyModifiers::SUPER),
            };

            // Enforce uniqueness of a given keybinding across all operations by
            // removing any existing occurrences before assigning it to the
            // currently edited operation.
            for bindings in self.keyboard.modified_bindings.values_mut() {
                bindings.retain(|b| b != &binding);
            }

            // Add or replace binding for the selected operation depending on
            // whether we are adding an additional binding or replacing the
            // existing ones.
            let bindings = self.keyboard.modified_bindings.entry(operation).or_default();

            if is_adding {
                if !bindings.contains(&binding) {
                    bindings.push(binding);
                }
            } else {
                bindings.clear();
                bindings.push(binding);
            }

            self.keyboard.editing_state = ShortcutEditingState::NotEditing;
            self.has_unsaved_changes = true;
            true
        } else {
            false
        }
    }

    /// Apply settings changes and return updated Settings object
    pub fn apply_changes(&self, base_settings: &Settings) -> Settings {
        let mut new_settings = base_settings.clone();

        // Apply general settings that are represented in Settings
        new_settings.active_sessions_activity_rows = Some(self.general.activity_lines as usize);
        new_settings.font_style = Some(self.general.font_style.clone());
        new_settings.selection_dialog_style = Some(self.general.dialog_style.clone());
        new_settings.workspace_terms_menu = Some(self.general.workspace_terms_menu);

        // Apply active agents
        new_settings.default_agents = Some(self.active_agents.enabled_agents.clone());

        // Apply MCP config path
        new_settings.mcp_config_path = self.agent.mcp_config_path.clone();
        // Apply agent execution defaults from Agent Settings tab
        new_settings.agent_sandbox_profile = Some(self.agent.sandbox_profile.clone());
        new_settings.agent_working_copy_mode = Some(self.agent.working_copy_mode.clone());
        new_settings.agent_harbor_fs_snapshots_provider =
            Some(self.agent.fs_snapshots_provider.clone());
        // Note: tui_style was discontinued and has no effect
        new_settings.agent_tui_style = None;
        new_settings.agent_output_format = Some(self.agent.output_format.clone());
        new_settings.agent_ui_style = Some(self.agent.agent_ui_style.clone());
        new_settings.agent_allow_network = Some(self.agent.allow_network);
        new_settings.agent_record_sessions = Some(self.agent.record_sessions);
        new_settings.agent_arena_non_interactive = Some(self.agent.arena_non_interactive);

        // Apply keyboard shortcut overrides into the in-memory keymap so that
        // changes made in the Settings dialog take effect immediately for the
        // current TUI session. The on-disk representation is handled by
        // build_toml_content()/save_to_scope; here we only update the
        // runtime Settings object.
        if !self.keyboard.modified_bindings.is_empty() {
            let mut keymap = base_settings.keymap();

            for (operation, bindings) in &self.keyboard.modified_bindings {
                // Convert dialog KeyBinding representations into KeyMatcher
                // instances understood by the runtime keymap. If a binding
                // cannot be parsed, we skip it rather than failing the entire
                // update.
                let mut matchers = Vec::new();
                for binding in bindings {
                    if let Ok(matcher) = binding.to_matcher() {
                        matchers.push(matcher);
                    }
                }

                if matchers.is_empty() {
                    continue;
                }

                use crate::settings::KeyboardOperation;

                match operation {
                    KeyboardOperation::MoveToBeginningOfLine => {
                        keymap.move_to_beginning_of_line = Some(matchers);
                    }
                    KeyboardOperation::MoveToEndOfLine => {
                        keymap.move_to_end_of_line = Some(matchers);
                    }
                    KeyboardOperation::DeleteCharacterForward => {
                        keymap.delete_character_forward = Some(matchers);
                    }
                    KeyboardOperation::ActivateCurrentItem => {
                        keymap.activate_current_item = Some(matchers);
                    }
                    KeyboardOperation::DraftNewTask => {
                        keymap.draft_new_task = Some(matchers);
                    }
                    // For now, other operations are not surfaced in the
                    // Keyboard Shortcuts tab and therefore are not updated
                    // via this dialog.
                    _ => {}
                }
            }

            new_settings.keymap = Some(keymap);
        }

        new_settings
    }

    /// The configuration file this dialog reads and writes for the current
    /// scope.
    ///
    /// For the **User** scope this is the *resolved* location
    /// (`user-config-location` in the system file, `AH_USER_CONFIG_LOCATION`,
    /// or `AH_HOME`; Self-Hosted-Fleet M8), so the dialog writes exactly where
    /// the loader reads. The other scopes keep their fixed per-scope paths.
    pub fn resolved_config_path(&self) -> Option<PathBuf> {
        self.config_scope.config_path(self.project_root.as_ref())
    }

    /// Save settings to the selected configuration scope.
    ///
    /// The edit is applied as a **patch onto the existing file**: only the keys
    /// this dialog owns are set, so every foreign key (`[servers.*]`, anything
    /// else an operator or another writer put there) survives the save
    /// (Self-Hosted-Fleet M8). Every writable scope commits through the
    /// compare-and-swap path (M9): lossless against a concurrent editor,
    /// comment- and format-preserving, symlink- and mode-preserving, with a
    /// `.toml.backup` of the previous file.
    ///
    /// A dialog value an administrator pinned below the selected scope is not
    /// written (the merge would discard it), and a cleared dialog value such a
    /// pin covers is not removed: the file keeps whatever it had for that key.
    /// Each such value is kept in [`Self::unsaved_pinned`], which the
    /// dialog shows on screen (key, scope, pinning scope and pinned path) until
    /// the next save, and logged; see [`Self::save_to_scope_reporting`].
    pub fn save_to_scope(&mut self, settings: &Settings) -> Result<(), std::io::Error> {
        self.unsaved_pinned.clear();
        let refused = self.save_to_scope_reporting(settings)?;
        for refusal in &refused {
            tracing::warn!(%refusal, "settings value not saved: the admin-enforced value is in effect");
        }
        self.unsaved_pinned = refused;
        Ok(())
    }

    /// [`Self::save_to_scope`] without recording the notice: saves, and returns
    /// one refusal per dialog value a pin bound below the selected scope kept
    /// out of the file (`specs/Configuration.md` §"Admin-enforced values").
    ///
    /// A pinned value is not refused outright — that would block every save
    /// while any value the dialog shows is pinned — but left out: the other
    /// values are written, and the pinned key's existing value in the file (if
    /// any) is left as it is.
    pub fn save_to_scope_reporting(
        &self,
        _settings: &Settings,
    ) -> Result<Vec<config_core::provenance::PinnedWrite>, std::io::Error> {
        let config_path = self.resolved_config_path().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Configuration path not available",
            )
        })?;

        // Validate scope is writable: only the read-only System scope has no
        // scope to write.
        let Some(target) = self.config_scope.write_scope() else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "Cannot write to System scope - it is read-only",
            ));
        };

        // The pins of the discovered file layers, as every command loads them
        // (`discover_paths` resolves the User file exactly as
        // `resolved_config_path` does).
        let paths = config_core::paths::discover_paths(self.project_root.as_deref());
        let pins = config_core::load_all(&paths, None)
            .map_err(|e| std::io::Error::other(format!("{e:#}")))?
            .provenance;
        self.save_unpinned_edits(&config_path, target, &pins)
    }

    /// Write the dialog-owned values `pins` does not refuse in `target` onto
    /// `config_path`, and return the refusals.
    ///
    /// The same rule covers the dialog-owned keys a save **removes** (a cleared
    /// MCP config path, an emptied default-agents list; [`Self::owned_removals`]):
    /// a removal a pin covers is not made — the file keeps the key's value —
    /// and is refused (`delete`) like a pinned edit. The refusals are the
    /// edits' first, then the removals'.
    ///
    /// The refusals are decided once, here, before any write: the patch the
    /// compare-and-swap commit re-applies after a conflict sets and removes
    /// only the keys already allowed, so a retry cannot write or delete a
    /// refused one.
    fn save_unpinned_edits(
        &self,
        config_path: &std::path::Path,
        target: config_core::Scope,
        pins: &config_core::provenance::Provenance,
    ) -> Result<Vec<config_core::provenance::PinnedWrite>, std::io::Error> {
        let edits = self
            .owned_edits()
            .map_err(|e| std::io::Error::other(format!("TOML generation failed: {}", e)))?;
        let (edits, mut refused) = unpinned_edits(edits, pins, target);
        let (removals, refused_removals) = unpinned_removals(self.owned_removals(), pins, target);
        refused.extend(refused_removals);

        // Create parent directory if it doesn't exist
        if let Some(parent) = config_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        // Backup existing file
        if config_path.exists() {
            let backup_path = config_path.with_extension("toml.backup");
            std::fs::copy(config_path, &backup_path)?;
        }

        // Every writable scope commits through the compare-and-swap path
        // (Self-Hosted-Fleet M9): never clobbers a change made by a concurrent
        // editor between the base read and the swap. The patch merges the
        // allowed dialog-owned keys onto whatever is on disk at commit time, so
        // foreign keys and comments survive even under a race — and, being a
        // function of the fixed `edits` / `removals` lists only, it cannot
        // write or delete a refused key on a retry.
        let patch = |base: &str| -> anyhow::Result<String> {
            Self::patched_document(base, config_path, &edits, &removals)
                .map_err(|e| anyhow::anyhow!(e))
        };
        config_core::writer::commit_patch_cas(
            config_path,
            &patch,
            &config_core::writer::CasOptions::default(),
        )
        .map_err(|err| std::io::Error::other(format!("{err:#}")))?;

        Ok(refused)
    }

    /// Apply `edits` (dialog-owned keys) onto the existing TOML document
    /// `base`, remove the dialog-owned keys in `removals`, and render the
    /// result, preserving every other key, comment and the file's formatting.
    ///
    /// This is a pure function of the current file contents and the already
    /// pin-checked `edits` and `removals`, so it is safe to re-apply after a
    /// compare-and-swap conflict (the signature `commit_patch_cas` expects).
    /// `path` only names the file in a parse error.
    fn patched_document(
        base: &str,
        path: &std::path::Path,
        edits: &[(String, toml::Value)],
        removals: &[&str],
    ) -> Result<String, String> {
        let mut document = config_core::writer::parse_config_document(base, path)
            .map_err(|e| format!("failed to parse existing config: {e:#}"))?;
        for (key, value) in edits {
            config_core::writer::set_dotted_item(&mut document, key, value)
                .map_err(|e| format!("{e:#}"))?;
        }
        for key in removals {
            config_core::writer::remove_dotted_item(&mut document, key)
                .map_err(|e| format!("{e:#}"))?;
        }
        Ok(document.to_string())
    }

    /// The dotted keys the Settings dialog OWNS, as typed TOML values.
    ///
    /// Everything not listed here is foreign and is left untouched by a save.
    /// Mirrors the sections the dialog used to write wholesale (`[general]`,
    /// `[agent]`, `default-agents`, `[keyboard]`), but as per-key edits so a
    /// foreign key living inside one of those tables survives too.
    fn owned_edits(&self) -> Result<Vec<(String, toml::Value)>, String> {
        use toml::Value as V;
        let mut edits: Vec<(String, V)> = vec![
            (
                "general.theme".into(),
                V::String(self.general.theme.clone()),
            ),
            (
                "general.font-style".into(),
                V::String(
                    match self.general.font_style {
                        FontStyle::Unicode => "unicode",
                        FontStyle::NerdFont => "nerd-font",
                        FontStyle::Ascii => "ascii",
                    }
                    .into(),
                ),
            ),
            (
                "general.high-contrast".into(),
                V::Boolean(self.general.high_contrast),
            ),
            (
                "general.activity-lines".into(),
                V::Integer(self.general.activity_lines as i64),
            ),
            (
                "general.card-height".into(),
                V::Integer(self.general.card_height as i64),
            ),
            (
                "general.dialog-style".into(),
                V::String(
                    match self.general.dialog_style {
                        SelectionDialogStyle::Modal => "modal",
                        SelectionDialogStyle::Inline => "inline",
                        SelectionDialogStyle::Default => "default",
                    }
                    .into(),
                ),
            ),
            (
                "general.workspace-terms-menu".into(),
                V::Boolean(self.general.workspace_terms_menu),
            ),
            (
                "general.word-wrap".into(),
                V::Boolean(self.general.word_wrap),
            ),
            (
                "agent.sandbox-profile".into(),
                V::String(self.agent.sandbox_profile.clone()),
            ),
            (
                "agent.working-copy-mode".into(),
                V::String(self.agent.working_copy_mode.clone()),
            ),
            (
                "agent.fs-snapshots-provider".into(),
                V::String(self.agent.fs_snapshots_provider.clone()),
            ),
            (
                "agent.output-format".into(),
                V::String(self.agent.output_format.clone()),
            ),
            (
                "agent.agent-ui-style".into(),
                V::String(self.agent.agent_ui_style.clone()),
            ),
            (
                "agent.allow-network".into(),
                V::Boolean(self.agent.allow_network),
            ),
            (
                "agent.record-sessions".into(),
                V::Boolean(self.agent.record_sessions),
            ),
            (
                "agent.arena-non-interactive".into(),
                V::Boolean(self.agent.arena_non_interactive),
            ),
        ];

        if let Some(path) = &self.agent.mcp_config_path {
            edits.push(("agent.mcp-config-path".into(), V::String(path.clone())));
        }

        // `default-agents` is a top-level array of `AgentChoice` entries
        // (`specs/Configuration.md`: "`default-agents`: array"; the schema's
        // `default_agents: Option<Vec<AgentChoice>>`), written as
        // `[[default-agents]]` tables. The dialog used to write it as
        // `[default-agents] agents = [...]`, a table, which the schema
        // rejects, and a rejected key drops the whole layer: one save with an
        // agent selected made the next start ignore the entire user file.
        // Setting the top-level key replaces such a table too.
        if !self.active_agents.enabled_agents.is_empty() {
            let json = serde_json::to_value(&self.active_agents.enabled_agents)
                .map_err(|e| format!("failed to serialize default agents: {e}"))?;
            if let Some(array) = Self::json_to_toml(&json) {
                edits.push((DEFAULT_AGENTS_KEY.into(), array));
            }
        }

        for (operation, bindings) in &self.keyboard.modified_bindings {
            let key = format!(
                "keyboard.{}",
                Self::keyboard_operation_config_key(operation)
            );
            let array = V::Array(bindings.iter().map(|b| V::String(b.to_string())).collect());
            edits.push((key, array));
        }

        Ok(edits)
    }

    /// Dialog-owned keys whose current state is "unset", which a save must
    /// REMOVE from the file. The dialog used to rewrite the whole file and so
    /// dropped these implicitly; as a patch it has to delete them, or clearing
    /// the MCP config path or every default agent would not persist (the old
    /// value would reload on the next start). A save makes only the removals
    /// no pin covers ([`unpinned_removals`]).
    fn owned_removals(&self) -> Vec<&'static str> {
        let mut removals = Vec::new();
        if self.agent.mcp_config_path.is_none() {
            removals.push("agent.mcp-config-path");
        }
        if self.active_agents.enabled_agents.is_empty() {
            // The whole key, whichever shape a file has it in: removing only
            // `default-agents.agents` from the old table left an empty
            // `[default-agents]` table, which the schema rejects as well.
            removals.push(DEFAULT_AGENTS_KEY);
        }
        removals
    }

    /// Convert a JSON value to a TOML value, dropping `null` (TOML has no null).
    ///
    /// Used for `default-agents`, whose entries serialize through
    /// `serde_json` (their `settings` map is `serde_json::Value`).
    fn json_to_toml(value: &serde_json::Value) -> Option<toml::Value> {
        use serde_json::Value as J;
        Some(match value {
            J::Null => return None,
            J::Bool(b) => toml::Value::Boolean(*b),
            J::Number(n) => {
                if let Some(i) = n.as_i64() {
                    toml::Value::Integer(i)
                } else if let Some(f) = n.as_f64() {
                    toml::Value::Float(f)
                } else {
                    return None;
                }
            }
            J::String(s) => toml::Value::String(s.clone()),
            J::Array(items) => {
                toml::Value::Array(items.iter().filter_map(Self::json_to_toml).collect())
            }
            J::Object(map) => {
                let mut table = toml::value::Table::new();
                for (k, v) in map {
                    if let Some(tv) = Self::json_to_toml(v) {
                        table.insert(k.clone(), tv);
                    }
                }
                toml::Value::Table(table)
            }
        })
    }

    /// Cycle configuration scope
    pub fn cycle_scope(&mut self, forward: bool) {
        self.config_scope = match (self.config_scope, forward) {
            (ConfigurationScope::User, true) => ConfigurationScope::Project,
            (ConfigurationScope::Project, true) => ConfigurationScope::RepoUser,
            (ConfigurationScope::RepoUser, true) => ConfigurationScope::System,
            (ConfigurationScope::System, true) => ConfigurationScope::User,
            (ConfigurationScope::User, false) => ConfigurationScope::System,
            (ConfigurationScope::Project, false) => ConfigurationScope::User,
            (ConfigurationScope::RepoUser, false) => ConfigurationScope::Project,
            (ConfigurationScope::System, false) => ConfigurationScope::RepoUser,
        };
    }

    /// Handle keyboard input for settings dialog
    /// Returns true if the event was handled, false otherwise
    pub fn handle_key_event(&mut self, key: &KeyEvent, settings: &Settings) -> bool {
        use ratatui::crossterm::event::KeyCode;

        // If a save confirmation popup is active, restrict input handling to
        // the confirmation dialog until the user chooses Yes/No.
        if self.is_save_confirmation_active() {
            return self.handle_save_confirmation_key(key);
        }

        // If capturing shortcut, handle special key capture logic
        if !matches!(
            self.keyboard.editing_state,
            ShortcutEditingState::NotEditing
        ) {
            return self.handle_shortcut_capture_key(key);
        }

        // If the scope selector in the footer is focused, Enter should open
        // a confirmation popup for writable scopes instead of immediately
        // saving and closing the dialog.
        if self.scope_selector_focused
            && key.code == KeyCode::Enter
            && key.modifiers.is_empty()
            && self.config_scope.is_writable()
        {
            self.save_confirmation = Some(SaveConfirmationState {
                scope: self.config_scope,
                selection: SaveConfirmationSelection::Yes,
                completed: None,
            });
            return true;
        }

        // Tab navigation
        // - Ctrl+Tab / Ctrl+Shift+Tab: global-style navigation
        // - Tab / BackTab (or Shift+Tab) without Ctrl: simple tab cycling as advertised
        if key.code == KeyCode::Tab {
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                if key.modifiers.contains(KeyModifiers::SHIFT) {
                    self.previous_tab();
                } else {
                    self.next_tab();
                }
                return true;
            }

            // Plain Tab without modifiers cycles forward through tabs
            if key.modifiers.is_empty() {
                self.next_tab();
                return true;
            }
        }

        // BackTab is typically generated for Shift+Tab; accept regardless of modifiers
        if key.code == KeyCode::BackTab {
            self.previous_tab();
            return true;
        }

        // Handle tab-specific navigation and actions
        match self.active_tab {
            SettingsTab::General => self.handle_general_tab_key(key),
            SettingsTab::KeyboardShortcuts => self.handle_keyboard_tab_key(key, settings),
            SettingsTab::AgentSettings => self.handle_agent_tab_key(key),
            SettingsTab::ActiveAgents => self.handle_active_agents_tab_key(key),
            SettingsTab::Extensions => self.handle_extras_tab_key(key),
            SettingsTab::Teams => self.handle_teams_tab_key(key),
        }
    }

    /// Handle key events while the save confirmation popup is visible.
    fn handle_save_confirmation_key(&mut self, key: &KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        if let Some(state) = self.save_confirmation.as_mut() {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                    state.selection = SaveConfirmationSelection::No;
                    true
                }
                KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                    state.selection = SaveConfirmationSelection::Yes;
                    true
                }
                KeyCode::Tab => {
                    state.selection = match state.selection {
                        SaveConfirmationSelection::Yes => SaveConfirmationSelection::No,
                        SaveConfirmationSelection::No => SaveConfirmationSelection::Yes,
                    };
                    true
                }
                KeyCode::Enter if key.modifiers.is_empty() => {
                    state.completed =
                        Some(matches!(state.selection, SaveConfirmationSelection::Yes));
                    true
                }
                KeyCode::Esc => {
                    state.completed = Some(false);
                    true
                }
                _ => false,
            }
        } else {
            false
        }
    }

    /// Handle key events in General Options tab
    fn handle_general_tab_key(&mut self, key: &KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        // If scope selector is focused, handle left/right for scope cycling
        if self.scope_selector_focused {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                    self.cycle_scope(false);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                    self.cycle_scope(true);
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    self.scope_selector_focused = false;
                    return true;
                }
                _ => return false,
            }
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                self.general.previous_field();
                true
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                if self.general.selected_field + 1 < self.general.field_count {
                    self.general.next_field();
                } else {
                    // Move focus from the last field to the footer scope selector.
                    self.scope_selector_focused = true;
                }
                true
            }
            KeyCode::Char(' ') if key.modifiers.is_empty() => {
                // Toggle boolean fields or enter edit mode for text fields
                self.toggle_or_edit_general_field();
                true
            }
            KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                // Cycle through enum values backward
                self.cycle_current_field(false);
                true
            }
            KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                // Cycle through enum values forward
                self.cycle_current_field(true);
                true
            }
            _ => false,
        }
    }

    /// Handle key events in Keyboard Shortcuts tab
    fn handle_keyboard_tab_key(&mut self, key: &KeyEvent, _settings: &Settings) -> bool {
        use ratatui::crossterm::event::KeyCode;

        let max_operations = self.keyboard.operation_count;
        if max_operations == 0 {
            return false;
        }

        // When the footer scope selector is focused, arrow keys should
        // cycle scopes instead of navigating the shortcuts list.
        if self.scope_selector_focused {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                    self.cycle_scope(false);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                    self.cycle_scope(true);
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    self.scope_selector_focused = false;
                    return true;
                }
                _ => return false,
            }
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                if self.keyboard.selected_operation > 0 {
                    self.keyboard.selected_operation -= 1;
                } else {
                    // Stay on the first operation when moving up from the top.
                    self.keyboard.selected_operation = 0;
                }
                true
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                if self.keyboard.selected_operation + 1 < max_operations {
                    self.keyboard.selected_operation += 1;
                } else {
                    // Move focus from the last operation to the footer scope selector.
                    self.scope_selector_focused = true;
                }
                true
            }
            KeyCode::Char('a') if key.modifiers.is_empty() => {
                // Add new keyboard shortcut
                self.start_shortcut_capture(true);
                true
            }
            KeyCode::Char('e') | KeyCode::Enter if key.modifiers.is_empty() => {
                // Edit existing keyboard shortcut
                self.start_shortcut_capture(false);
                true
            }
            KeyCode::Char('d') | KeyCode::Delete if key.modifiers.is_empty() => {
                // Delete selected keyboard shortcut
                self.delete_selected_shortcut();
                true
            }
            _ => false,
        }
    }

    /// Handle key events in Agent Settings tab
    fn handle_agent_tab_key(&mut self, key: &KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        // If scope selector is focused, handle left/right for scope cycling
        if self.scope_selector_focused {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                    self.cycle_scope(false);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                    self.cycle_scope(true);
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    self.scope_selector_focused = false;
                    return true;
                }
                _ => return false,
            }
        }

        // Handle MCP config path editing mode
        if self.agent.mcp_config_path_editing {
            match key.code {
                KeyCode::Esc => {
                    // Cancel editing without saving
                    self.agent.mcp_config_path_editing = false;
                    self.agent.mcp_config_path_buffer.clear();
                    return true;
                }
                KeyCode::Enter => {
                    // Save buffer to mcp_config_path
                    let trimmed = self.agent.mcp_config_path_buffer.trim();
                    if trimmed.is_empty() {
                        self.agent.mcp_config_path = None;
                    } else {
                        self.agent.mcp_config_path = Some(trimmed.to_string());
                    }
                    self.agent.mcp_config_path_editing = false;
                    self.agent.mcp_config_path_buffer.clear();
                    self.has_unsaved_changes = true;
                    return true;
                }
                KeyCode::Backspace => {
                    // Remove last character from buffer
                    self.agent.mcp_config_path_buffer.pop();
                    return true;
                }
                KeyCode::Char('u')
                    if key.modifiers.contains(ratatui::crossterm::event::KeyModifiers::CONTROL) =>
                {
                    // Clear the buffer
                    self.agent.mcp_config_path_buffer.clear();
                    return true;
                }
                KeyCode::Char(c)
                    if key.modifiers.is_empty()
                        || key
                            .modifiers
                            .contains(ratatui::crossterm::event::KeyModifiers::SHIFT) =>
                {
                    // Append character to buffer
                    self.agent.mcp_config_path_buffer.push(c);
                    return true;
                }
                _ => return false,
            }
        }

        match key.code {
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                self.agent.previous_field();
                true
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                if self.agent.selected_field + 1 < self.agent.field_count {
                    self.agent.next_field();
                } else {
                    // Move focus from the last field to the footer scope selector.
                    self.scope_selector_focused = true;
                }
                true
            }
            KeyCode::Enter | KeyCode::Char(' ') if key.modifiers.is_empty() => {
                // For MCP config path field (field 8), enter edit mode
                if self.agent.selected_field == 8 {
                    self.agent.mcp_config_path_editing = true;
                    self.agent.mcp_config_path_buffer =
                        self.agent.mcp_config_path.clone().unwrap_or_default();
                    return true;
                }
                // Toggle boolean fields or cycle enum values
                self.cycle_current_field(true);
                true
            }
            KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                // Don't cycle for MCP config path field
                if self.agent.selected_field == 8 {
                    return false;
                }
                // Cycle through enum values backward
                self.cycle_current_field(false);
                true
            }
            KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                // Don't cycle for MCP config path field
                if self.agent.selected_field == 8 {
                    return false;
                }
                // Cycle through enum values forward
                self.cycle_current_field(true);
                true
            }
            _ => false,
        }
    }

    /// Handle key events in Active Agents tab
    fn handle_active_agents_tab_key(&mut self, key: &KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        let row_count = self.active_agents.row_count();
        if row_count == 0 {
            // Nothing to navigate
            return false;
        }

        // When the footer scope selector is focused, arrow keys should
        // cycle scopes instead of navigating the agent rows.
        if self.scope_selector_focused {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                    self.cycle_scope(false);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                    self.cycle_scope(true);
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    self.scope_selector_focused = false;
                    return true;
                }
                _ => return false,
            }
        }

        // Approximate number of visible rows for scrolling purposes. The
        // actual viewport height is determined in the view layer, but
        // keeping a reasonable window here avoids abrupt jumps that hide
        // bottom agents as you move the selection.
        const VISIBLE_ROWS_HINT: usize = 20;

        match key.code {
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                if self.active_agents.selected_agent > 0 {
                    self.active_agents.selected_agent -= 1;
                } else {
                    // Stay on the first row when moving up from the top
                    self.active_agents.selected_agent = 0;
                }

                let sel = self.active_agents.selected_agent;
                let max_offset = row_count.saturating_sub(VISIBLE_ROWS_HINT);
                // Keep the selection roughly centered within the visible
                // window when possible, instead of pinning it to the very
                // top or bottom. This avoids the feeling that the entire
                // upper part of the page disappears as you move towards
                // the bottom.
                let half_window = VISIBLE_ROWS_HINT / 2;
                let desired_offset = sel.saturating_sub(half_window);
                self.active_agents.scroll_offset = desired_offset.min(max_offset);

                true
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                if self.active_agents.selected_agent + 1 < row_count {
                    self.active_agents.selected_agent += 1;
                } else {
                    // Move focus from the last row to the footer scope selector.
                    self.scope_selector_focused = true;
                }

                let sel = self.active_agents.selected_agent;
                let max_offset = row_count.saturating_sub(VISIBLE_ROWS_HINT);
                // Same centering behavior when moving downwards.
                let half_window = VISIBLE_ROWS_HINT / 2;
                let desired_offset = sel.saturating_sub(half_window);
                self.active_agents.scroll_offset = desired_offset.min(max_offset);

                true
            }
            KeyCode::Char(' ') if key.modifiers.is_empty() => {
                // Toggle agent enabled/disabled (Space only). Enter is reserved
                // for applying/saving the dialog at the dashboard level and
                // should not implicitly change the selection here.
                self.toggle_selected_agent();
                true
            }
            _ => false,
        }
    }

    /// Handle key events in the Extensions default-set editor tab (EX17).
    ///
    /// - `Left`/`h`, `Right`/`l`: cycle the scope picker (org → team → workspace →
    ///   repo, wrapping), mirroring the `extensions_defaults` view-model.
    /// - `Up`/`k`, `Down`/`j`: move the enabled-set row cursor.
    /// - `Space`: toggle the selected Extension's enablement for the scope, recording
    ///   the `extensions.<name>.enabled` (+ `extensions.<name>.options.<key>`) fragment-key
    ///   projection.
    fn handle_extras_tab_key(&mut self, key: &KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        // Footer scope selector focus: arrow keys cycle the config scope.
        if self.scope_selector_focused {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                    self.cycle_scope(false);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                    self.cycle_scope(true);
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    self.scope_selector_focused = false;
                    return true;
                }
                _ => return false,
            }
        }

        match key.code {
            KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                // Cycle the Extensions scope picker backward (org|team|workspace|repo).
                self.extras.editor.select_previous_scope();
                self.extras.selected_row = 0;
                true
            }
            KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                self.extras.editor.select_next_scope();
                self.extras.selected_row = 0;
                true
            }
            KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                self.extras.select_previous_row();
                true
            }
            KeyCode::Down | KeyCode::Char('j') if key.modifiers.is_empty() => {
                if self.extras.selected_row + 1 < self.extras.row_count() {
                    self.extras.select_next_row();
                } else {
                    self.scope_selector_focused = true;
                }
                true
            }
            KeyCode::Char(' ') | KeyCode::Enter if key.modifiers.is_empty() => {
                if self.extras.toggle_selected() {
                    self.has_unsaved_changes = true;
                }
                true
            }
            _ => false,
        }
    }

    /// Handle key events in the Teams (commercial team-management) tab (OT7).
    ///
    /// Navigation + admin keybindings are handled by the `team_management`
    /// view-model. When a keybinding produces an async admin action, it is
    /// stashed in `pending_team_intent` for the loop to perform via
    /// `team_management::perform_team_intent` (mirroring the Share popup's
    /// synchronous-key / async-apply split). When the surface is gated
    /// (unavailable / non-admin) the view-model renders a notice instead.
    fn handle_teams_tab_key(&mut self, key: &KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        // When the footer scope selector is focused, arrow keys cycle scopes.
        if self.scope_selector_focused {
            match key.code {
                KeyCode::Left | KeyCode::Char('h') if key.modifiers.is_empty() => {
                    self.cycle_scope(false);
                    return true;
                }
                KeyCode::Right | KeyCode::Char('l') if key.modifiers.is_empty() => {
                    self.cycle_scope(true);
                    return true;
                }
                KeyCode::Up | KeyCode::Char('k') if key.modifiers.is_empty() => {
                    self.scope_selector_focused = false;
                    return true;
                }
                _ => return false,
            }
        }

        if let Some(intent) = self.teams.handle_key(*key) {
            self.pending_team_intent = Some(intent);
        }
        true
    }

    /// Take the pending Teams-tab admin action, if any. The TUI loop drains this
    /// each turn and performs it via `team_management::perform_team_intent`.
    pub fn take_pending_team_intent(
        &mut self,
    ) -> Option<crate::view_model::team_management::TeamIntent> {
        self.pending_team_intent.take()
    }

    /// Take the pending Extensions-tab edit set, if any (EX17). The TUI loop drains this
    /// each turn and persists it via `extensions_defaults::perform_extras_edits`. Mirrors
    /// `take_pending_team_intent`; here the fragment-key projection accumulated on
    /// `self.extras` is drained into the structured PUT edit set.
    pub fn take_pending_extras_intent(
        &mut self,
    ) -> Option<crate::view_model::extensions_defaults::ExtensionsEdits> {
        self.extras.take_pending_intent()
    }

    /// Handle key capture for keyboard shortcuts
    fn handle_shortcut_capture_key(&mut self, key: &KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        // Allow Escape to cancel capture
        if key.code == KeyCode::Esc {
            self.keyboard.editing_state = ShortcutEditingState::NotEditing;
            return true;
        }

        // Use the existing capture_key_event method
        self.capture_key_event(*key)
    }

    /// Toggle or edit the selected field in General tab
    fn toggle_or_edit_general_field(&mut self) {
        match self.general.selected_field {
            2 => {
                // High Contrast
                self.general.high_contrast = !self.general.high_contrast;
            }
            6 => {
                // Word Wrap
                self.general.word_wrap = !self.general.word_wrap;
            }
            7 => {
                // Workspace terms menu
                self.general.workspace_terms_menu = !self.general.workspace_terms_menu;
            }
            _ => {
                // For other fields, would enter edit mode (not implemented yet)
                self.has_unsaved_changes = true;
            }
        }
        self.has_unsaved_changes = true;
    }

    /// Toggle the selected agent's enabled state
    fn toggle_selected_agent(&mut self) {
        let rows = self.active_agents.rows();

        if rows.is_empty() {
            return;
        }

        if let Some(row) = rows.get(self.active_agents.selected_agent) {
            match row {
                ActiveAgentsRow::AllAgentsToggle => {
                    // Toggle all agents on/off.
                    if self.active_agents.all_agents_enabled() {
                        self.active_agents.enabled_agents.clear();
                    } else {
                        self.active_agents.enabled_agents =
                            self.active_agents.available_agents.clone();
                    }
                    self.has_unsaved_changes = true;
                }
                ActiveAgentsRow::AgentGroup { software, version } => {
                    // Toggle all models belonging to this agent group.
                    let (all_enabled, any_enabled) =
                        self.active_agents.group_enabled_state(software, version);

                    let should_enable = !all_enabled || !any_enabled;

                    for choice in &self.active_agents.available_agents {
                        if &choice.agent.software == software && choice.agent.version == *version {
                            if should_enable {
                                if !self.active_agents.enabled_agents.contains(choice) {
                                    self.active_agents.enabled_agents.push(choice.clone());
                                }
                            } else {
                                self.active_agents.enabled_agents.retain(|a| a != choice);
                            }
                        }
                    }

                    self.has_unsaved_changes = true;
                }
                ActiveAgentsRow::AgentModel { index } => {
                    if let Some(agent) = self.active_agents.available_agents.get(*index) {
                        let agent_clone = agent.clone();
                        if self.active_agents.enabled_agents.contains(&agent_clone) {
                            self.active_agents.enabled_agents.retain(|a| a != &agent_clone);
                        } else {
                            self.active_agents.enabled_agents.push(agent_clone);
                        }
                        self.has_unsaved_changes = true;
                    }
                }
            }
        }
    }

    /// Delete the selected keyboard shortcut
    fn delete_selected_shortcut(&mut self) {
        if let Some(operation) = self.operation_for_selected_index() {
            if self.keyboard.modified_bindings.remove(&operation).is_some() {
                self.has_unsaved_changes = true;
            }
        }
    }
}

/// Split the dialog's `edits` into those written into `target` and one
/// refusal per edit a pin bound below `target` covers — the key, a table
/// containing it, or a key inside it
/// (`config_core::provenance::Provenance::refuse_pinned_write`, the rule every
/// configuration writer shares). A key under `[general]` is checked by the
/// name the loader reads it as (`config_core::provenance::loaded_key`). Order
/// is kept.
fn unpinned_edits(
    edits: Vec<(String, toml::Value)>,
    pins: &config_core::provenance::Provenance,
    target: config_core::Scope,
) -> (
    Vec<(String, toml::Value)>,
    Vec<config_core::provenance::PinnedWrite>,
) {
    let mut kept = Vec::with_capacity(edits.len());
    let mut refused = Vec::new();
    for (key, value) in edits {
        let loaded = config_core::provenance::loaded_key(&key);
        match pins.refuse_pinned_write("save", loaded, target) {
            Ok(()) => kept.push((key, value)),
            Err(refusal) => refused.push(refusal),
        }
    }
    (kept, refused)
}

/// Split the dialog's `removals` (dialog-owned keys a save deletes from the
/// file) into those made in `target` and one `delete` refusal per removal a pin
/// bound below `target` covers — by the same rule as [`unpinned_edits`]
/// (`config_core::provenance::Provenance::refuse_pinned_write`). A pinned
/// key is neither overwritten nor deleted: the file keeps its value, and the
/// refusal is reported whether or not the file has the key, as for an edit.
/// Order is kept.
fn unpinned_removals(
    removals: Vec<&'static str>,
    pins: &config_core::provenance::Provenance,
    target: config_core::Scope,
) -> (Vec<&'static str>, Vec<config_core::provenance::PinnedWrite>) {
    let mut kept = Vec::with_capacity(removals.len());
    let mut refused = Vec::new();
    for key in removals {
        let loaded = config_core::provenance::loaded_key(key);
        match pins.refuse_pinned_write("delete", loaded, target) {
            Ok(()) => kept.push(key),
            Err(refusal) => refused.push(refusal),
        }
    }
    (kept, refused)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pins(entries: &[(&str, config_core::Scope)]) -> config_core::provenance::Provenance {
        let mut pins = config_core::provenance::Provenance::default();
        for (key, scope) in entries {
            pins.pinned_by.insert((*key).to_owned(), *scope);
        }
        pins
    }

    /// THE RULE every configuration writer shares, for the dialog's per-key
    /// save: an edit a pin bound below the target scope covers — the key, its
    /// table, a `[general]` key by its loaded name, a key inside a written
    /// table — is left out and reported; everything else, and an edit under a
    /// pin bound at or above the target, is kept in order.
    #[test]
    fn unpinned_edits_leaves_out_and_reports_what_a_lower_pin_covers() {
        use toml::Value as V;
        let edits = vec![
            ("general.theme".to_owned(), V::String("dark".into())),
            ("general.font-style".to_owned(), V::String("ascii".into())),
            ("agent.allow-network".to_owned(), V::Boolean(true)),
            ("agent.record-sessions".to_owned(), V::Boolean(false)),
            ("default-agents.agents".to_owned(), V::Array(Vec::new())),
            (
                "keyboard.quit".to_owned(),
                V::Array(vec![V::String("q".into())]),
            ),
        ];
        let pins = pins(&[
            ("theme", config_core::Scope::System),
            ("agent.allow-network", config_core::Scope::DbTeam),
            ("default-agents.agents.0", config_core::Scope::System),
            ("keyboard", config_core::Scope::User),
        ]);

        let (kept, refused) = unpinned_edits(edits.clone(), &pins, config_core::Scope::User);

        let keys: Vec<&str> = refused.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(
            keys,
            ["theme", "agent.allow-network", "default-agents.agents"]
        );
        assert_eq!(
            refused[0].to_string(),
            "Cannot save 'theme' in user scope: it is enforced by the system scope's pin on \
             'theme', which a user value cannot override"
        );
        let kept_keys: Vec<&str> = kept.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            kept_keys,
            [
                "general.font-style",
                "agent.record-sessions",
                "keyboard.quit"
            ]
        );
        // With nothing pinned every edit is kept exactly.
        let (all, none) =
            unpinned_edits(edits.clone(), &Default::default(), config_core::Scope::User);
        assert_eq!(all, edits);
        assert!(none.is_empty());
    }

    /// The file a save over pinned dialog values leaves: the pinned key's
    /// existing value is untouched (not overwritten, not deleted), a pinned key
    /// the file lacks stays absent, every other dialog value is written, every
    /// foreign key survives, and each pinned value is reported. Checked for the
    /// User scope's compare-and-swap commit and the other scopes' atomic write.
    #[test]
    fn a_save_leaves_a_pinned_value_as_it_is_and_writes_the_rest() {
        for (scope, target) in [
            (ConfigurationScope::User, config_core::Scope::User),
            (ConfigurationScope::Project, config_core::Scope::Repo),
            (ConfigurationScope::RepoUser, config_core::Scope::RepoUser),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("config.toml");
            std::fs::write(
                &path,
                "top-level-foreign = \"keep-me\"\n\n[general]\ntheme = \"admin-chosen\"\n\
                 custom-foreign = \"survives\"\n\n[agent]\nallow-network = false\n\n\
                 [servers.prod]\nurl = \"https://prod.example.com\"\n",
            )
            .expect("seed config");
            let mut state = SettingsDialogState::new(&Settings::default(), None);
            state.config_scope = scope;
            state.general.theme = "mine".to_owned();
            state.general.high_contrast = true;
            state.agent.allow_network = true;
            let pins = pins(&[
                ("theme", config_core::Scope::System),
                ("agent.record-sessions", config_core::Scope::System),
            ]);

            let refused = state.save_unpinned_edits(&path, target, &pins).expect("save");

            let doc: toml::Value =
                std::fs::read_to_string(&path).expect("read").parse().expect("parse");
            let general = &doc["general"];
            assert_eq!(general["theme"].as_str(), Some("admin-chosen"), "{scope:?}");
            assert_eq!(general["custom-foreign"].as_str(), Some("survives"));
            assert_eq!(general["high-contrast"].as_bool(), Some(true), "{scope:?}");
            assert_eq!(
                doc["agent"]["allow-network"].as_bool(),
                Some(true),
                "{scope:?}"
            );
            assert!(
                doc["agent"].get("record-sessions").is_none(),
                "{scope:?}: a pinned key the file lacks stays absent"
            );
            assert_eq!(doc["top-level-foreign"].as_str(), Some("keep-me"));
            assert_eq!(
                doc["servers"]["prod"]["url"].as_str(),
                Some("https://prod.example.com")
            );
            let keys: Vec<(&str, config_core::Scope, &str)> = refused
                .iter()
                .map(|r| (r.key.as_str(), r.pin_scope, r.pinned.as_str()))
                .collect();
            assert_eq!(
                keys,
                [
                    ("theme", config_core::Scope::System, "theme"),
                    (
                        "agent.record-sessions",
                        config_core::Scope::System,
                        "agent.record-sessions"
                    ),
                ],
                "{scope:?}"
            );
            assert!(refused.iter().all(|r| r.target == target));
        }
    }

    /// THE RULE for the keys a save removes: a removal a pin bound below the
    /// target scope covers — the key, its table, or a key inside it — is left
    /// out and reported as a `delete` refusal; one under a pin bound at or
    /// above the target, or under no pin, is kept, in order.
    #[test]
    fn unpinned_removals_leaves_out_and_reports_what_a_lower_pin_covers() {
        let removals = vec!["agent.mcp-config-path", "default-agents.agents"];
        let user = config_core::Scope::User;

        for (pinned, scope, refused_keys, kept_keys) in [
            (
                "agent.mcp-config-path",
                config_core::Scope::System,
                vec!["agent.mcp-config-path"],
                vec!["default-agents.agents"],
            ),
            (
                "agent",
                config_core::Scope::System,
                vec!["agent.mcp-config-path"],
                vec!["default-agents.agents"],
            ),
            (
                "default-agents.agents.0",
                config_core::Scope::System,
                vec!["default-agents.agents"],
                vec!["agent.mcp-config-path"],
            ),
            (
                "default-agents",
                config_core::Scope::DbTeam,
                vec!["default-agents.agents"],
                vec!["agent.mcp-config-path"],
            ),
            // A pin bound by the target scope itself or above it does not
            // mask the target's value, so the removal is made.
            (
                "agent.mcp-config-path",
                config_core::Scope::User,
                vec![],
                vec!["agent.mcp-config-path", "default-agents.agents"],
            ),
            (
                "agent.mcp-config-path",
                config_core::Scope::Repo,
                vec![],
                vec!["agent.mcp-config-path", "default-agents.agents"],
            ),
        ] {
            let (kept, refused) =
                unpinned_removals(removals.clone(), &pins(&[(pinned, scope)]), user);
            let keys: Vec<&str> = refused.iter().map(|r| r.key.as_str()).collect();
            assert_eq!(keys, refused_keys, "pin on {pinned} at {scope:?}");
            assert_eq!(kept, kept_keys, "pin on {pinned} at {scope:?}");
            for refusal in &refused {
                assert_eq!(refusal.verb, "delete");
                assert_eq!(refusal.target, user);
                assert_eq!(refusal.pinned, pinned);
                assert_eq!(refusal.pin_scope, scope);
            }
        }

        let (kept, refused) = unpinned_removals(
            removals.clone(),
            &pins(&[("agent.mcp-config-path", config_core::Scope::System)]),
            user,
        );
        assert_eq!(kept, ["default-agents.agents"]);
        assert_eq!(
            refused[0].to_string(),
            "Cannot delete 'agent.mcp-config-path' in user scope: it is enforced by the system \
             scope's pin on 'agent.mcp-config-path', which a user value cannot override"
        );
        // With nothing pinned every removal is kept exactly.
        let (all, none) = unpinned_removals(removals.clone(), &Default::default(), user);
        assert_eq!(all, removals);
        assert!(none.is_empty());
    }

    /// A dialog value cleared while a pin bound below the scope covers it:
    /// the save neither deletes nor overwrites the pinned key — the file keeps
    /// its value — and reports it, for the User scope's compare-and-swap commit
    /// and the other scopes' atomic write. The unpinned removal next to it is
    /// still made, and every foreign key survives. (Passing the dialog's
    /// removals to the write unfiltered deletes `/admin/mcp.json` here and
    /// reports nothing.)
    #[test]
    fn a_save_does_not_delete_a_cleared_pinned_value_and_reports_it() {
        for (scope, target) in [
            (ConfigurationScope::User, config_core::Scope::User),
            (ConfigurationScope::Project, config_core::Scope::Repo),
            (ConfigurationScope::RepoUser, config_core::Scope::RepoUser),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("config.toml");
            std::fs::write(
                &path,
                "[agent]\nmcp-config-path = \"/admin/mcp.json\"\nkeep = 1\n\n\
                 [default-agents]\nagents = [{ software = \"claude\" }]\n",
            )
            .expect("seed config");
            let mut state = SettingsDialogState::new(&Settings::default(), None);
            state.config_scope = scope;
            state.agent.mcp_config_path = None;
            state.active_agents.enabled_agents.clear();
            let pins = pins(&[("agent.mcp-config-path", config_core::Scope::System)]);

            let refused = state.save_unpinned_edits(&path, target, &pins).expect("save");

            let doc: toml::Value =
                std::fs::read_to_string(&path).expect("read").parse().expect("parse");
            assert_eq!(
                doc["agent"].get("mcp-config-path").and_then(toml::Value::as_str),
                Some("/admin/mcp.json"),
                "{scope:?}: the pinned key's value was deleted"
            );
            assert_eq!(doc["agent"]["keep"].as_integer(), Some(1), "{scope:?}");
            assert!(
                doc.get("default-agents").and_then(|d| d.get("agents")).is_none(),
                "{scope:?}: the unpinned removal was not made"
            );
            let reported: Vec<(&str, &str, config_core::Scope, config_core::Scope, &str)> = refused
                .iter()
                .map(|r| {
                    (
                        r.verb,
                        r.key.as_str(),
                        r.target,
                        r.pin_scope,
                        r.pinned.as_str(),
                    )
                })
                .collect();
            assert_eq!(
                reported,
                [(
                    "delete",
                    "agent.mcp-config-path",
                    target,
                    config_core::Scope::System,
                    "agent.mcp-config-path"
                )],
                "{scope:?}: the pinned removal is reported"
            );
        }
    }

    /// Every scope commits through the compare-and-swap writer (Self-Hosted-Fleet
    /// M9), whose patch is re-applied when an editor changes the file inside
    /// the race window. The re-applied patch sets and removes only the keys the
    /// pins allowed: the editor's change is kept, the pinned `theme` keeps its
    /// value and comment, the pinned and cleared `agent.mcp-config-path` is not
    /// deleted, the unpinned values are written, and both pinned keys are
    /// reported. Checked at the User, Project and RepoUser scope.
    #[test]
    fn a_cas_retry_never_writes_or_deletes_a_pinned_key() {
        for (scope, target) in [
            (ConfigurationScope::User, config_core::Scope::User),
            (ConfigurationScope::Project, config_core::Scope::Repo),
            (ConfigurationScope::RepoUser, config_core::Scope::RepoUser),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let path = dir.path().join("config.toml");
            std::fs::write(
                &path,
                "# mine\n[general]\ntheme = \"admin-chosen\" # pinned\n\n\
                 [agent]\nmcp-config-path = \"/admin/mcp.json\"\n",
            )
            .expect("seed config");
            let mut state = SettingsDialogState::new(&Settings::default(), None);
            state.config_scope = scope;
            state.general.theme = "mine".to_owned();
            state.general.high_contrast = true;
            state.agent.mcp_config_path = None;
            let pins = pins(&[
                ("theme", config_core::Scope::System),
                ("agent.mcp-config-path", config_core::Scope::System),
            ]);

            let refused = config_core::writer::test_hooks::with_external_edit_before_publish(
                |file| {
                    let mut text = std::fs::read_to_string(file).expect("read in the race window");
                    text.push_str("\n# from an editor\n[editor]\ntheirs = true\n");
                    std::fs::write(file, text).expect("edit in the race window");
                },
                || state.save_unpinned_edits(&path, target, &pins),
            )
            .expect("save");

            let text = std::fs::read_to_string(&path).expect("read");
            let doc: toml::Value = text.parse().expect("parse");
            assert_eq!(
                doc["general"]["theme"].as_str(),
                Some("admin-chosen"),
                "{scope:?}: the pinned value was overwritten:\n{text}"
            );
            assert_eq!(
                doc["agent"].get("mcp-config-path").and_then(toml::Value::as_str),
                Some("/admin/mcp.json"),
                "{scope:?}: the pinned value was deleted:\n{text}"
            );
            assert_eq!(
                doc["general"]["high-contrast"].as_bool(),
                Some(true),
                "{scope:?}"
            );
            assert_eq!(
                doc["editor"]["theirs"].as_bool(),
                Some(true),
                "{scope:?}: the editor's change was lost:\n{text}"
            );
            for kept in ["# mine", "# pinned", "# from an editor"] {
                assert!(text.contains(kept), "{scope:?}: lost `{kept}`:\n{text}");
            }
            let keys: Vec<&str> = refused.iter().map(|r| r.key.as_str()).collect();
            assert_eq!(keys, ["theme", "agent.mcp-config-path"], "{scope:?}");
        }
    }

    /// With nothing pinned a cleared dialog value is removed from the file
    /// (both removals), as upstream's patch save does.
    #[test]
    fn a_save_with_no_pins_removes_the_cleared_values() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[agent]\nmcp-config-path = \"/old/mcp.json\"\n\n\
             [default-agents]\nagents = [{ software = \"claude\" }]\n",
        )
        .expect("seed config");
        let mut state = SettingsDialogState::new(&Settings::default(), None);
        state.config_scope = ConfigurationScope::User;
        state.agent.mcp_config_path = None;
        state.active_agents.enabled_agents.clear();

        let refused = state
            .save_unpinned_edits(&path, config_core::Scope::User, &Default::default())
            .expect("save");

        assert!(refused.is_empty());
        let doc: toml::Value =
            std::fs::read_to_string(&path).expect("read").parse().expect("parse");
        assert!(doc["agent"].get("mcp-config-path").is_none());
        assert!(doc.get("default-agents").and_then(|d| d.get("agents")).is_none());
    }

    /// A file the save cannot read (here: not UTF-8) fails the save and is
    /// left byte for byte; only a missing file is read as an empty base.
    #[test]
    fn a_save_over_an_unreadable_file_fails_and_leaves_it() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");
        let bytes = [0xff_u8, 0xfe, b'x', b'\n'];
        std::fs::write(&path, bytes).expect("seed config");
        let mut state = SettingsDialogState::new(&Settings::default(), None);
        state.config_scope = ConfigurationScope::Project;

        let result =
            state.save_unpinned_edits(&path, config_core::Scope::Repo, &Default::default());

        assert!(result.is_err(), "{result:?}");
        assert_eq!(std::fs::read(&path).expect("read"), bytes);
    }

    /// A save with nothing pinned writes every dialog value, so the pin check
    /// does not drop what it should keep.
    #[test]
    fn a_save_with_no_pins_writes_every_dialog_value() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[general]\ntheme = \"old\"\n").expect("seed config");
        let mut state = SettingsDialogState::new(&Settings::default(), None);
        state.config_scope = ConfigurationScope::User;
        state.general.theme = "mine".to_owned();

        let refused = state
            .save_unpinned_edits(&path, config_core::Scope::User, &Default::default())
            .expect("save");

        assert!(refused.is_empty());
        let doc: toml::Value =
            std::fs::read_to_string(&path).expect("read").parse().expect("parse");
        assert_eq!(doc["general"]["theme"].as_str(), Some("mine"));
        assert!(doc["agent"].get("record-sessions").is_some());
    }

    /// The scope a save is checked against is the scope it writes: a pin is
    /// refused relative to `user`, `repo` or `repo-user`, and the read-only
    /// system scope writes nothing (so no pin check applies).
    #[test]
    fn a_save_is_checked_against_the_scope_it_writes() {
        assert_eq!(
            ConfigurationScope::User.write_scope(),
            Some(config_core::Scope::User)
        );
        assert_eq!(
            ConfigurationScope::Project.write_scope(),
            Some(config_core::Scope::Repo)
        );
        assert_eq!(
            ConfigurationScope::RepoUser.write_scope(),
            Some(config_core::Scope::RepoUser)
        );
        assert_eq!(ConfigurationScope::System.write_scope(), None);
    }

    /// Verifies settings tab navigation wraps correctly in both directions.
    #[test]
    fn test_tab_navigation() {
        assert_eq!(SettingsTab::General.next(), SettingsTab::KeyboardShortcuts);
        assert_eq!(
            SettingsTab::KeyboardShortcuts.next(),
            SettingsTab::AgentSettings
        );
        assert_eq!(SettingsTab::AgentSettings.next(), SettingsTab::ActiveAgents);
        // ActiveAgents → Extensions (EX17) → Teams (OT7) → wraps to General.
        assert_eq!(SettingsTab::ActiveAgents.next(), SettingsTab::Extensions);
        assert_eq!(SettingsTab::Extensions.next(), SettingsTab::Teams);
        assert_eq!(SettingsTab::Teams.next(), SettingsTab::General);

        assert_eq!(SettingsTab::General.previous(), SettingsTab::Teams);
        assert_eq!(
            SettingsTab::KeyboardShortcuts.previous(),
            SettingsTab::General
        );
    }

    /// Verifies configuration scope write permissions are correctly defined.
    #[test]
    fn test_scope_writable() {
        assert!(ConfigurationScope::User.is_writable());
        assert!(ConfigurationScope::Project.is_writable());
        assert!(ConfigurationScope::RepoUser.is_writable());
        assert!(!ConfigurationScope::System.is_writable());
    }

    /// Verifies up/down navigation within settings dialog fields.
    #[test]
    fn test_settings_dialog_navigation() {
        let settings = Settings::default();
        let mut state = SettingsDialogState::new(&settings, None);

        assert_eq!(state.active_tab, SettingsTab::General);
        assert_eq!(state.general.selected_field, 0);

        state.navigate_down();
        assert_eq!(state.general.selected_field, 1);

        state.navigate_up();
        assert_eq!(state.general.selected_field, 0);
    }

    /// Verifies cycling through field values changes font style and high contrast.
    #[test]
    fn test_cycle_general_fields() {
        let settings = Settings::default();
        let mut state = SettingsDialogState::new(&settings, None);

        state.general.selected_field = 1; // Font style
        state.cycle_current_field(true);
        assert_eq!(state.general.font_style, FontStyle::NerdFont);

        state.general.selected_field = 2; // High contrast
        state.cycle_current_field(true);
        assert!(state.general.high_contrast);
    }
}
