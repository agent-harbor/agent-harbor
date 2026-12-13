// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! UI-related configuration types

use ah_domain_types::{AgentChoice, ExperimentalFeature};
use serde::{Deserialize, Serialize};

// Import SplitMode for the configuration
use ah_domain_types::SplitMode;

/// Root-level UI configuration that gets flattened into the main config.
/// This contains all top-level keys related to UI and general application settings.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct UiRoot {
    /// Default UI to launch with bare `ah`
    pub ui: Option<Ui>,
    /// Alternative way to specify default UI (for backward compatibility)
    pub ui_default: Option<String>,
    /// Enable/disable site automation
    pub browser_automation: Option<bool>,
    /// Preferred agent browser profile name
    pub browser_profile: Option<String>,
    /// Optional default ChatGPT username
    pub chatgpt_username: Option<String>,
    /// Default Codex workspace
    pub codex_workspace: Option<String>,
    /// Remote server reference or URL
    pub remote_server: Option<String>,
    /// TUI symbol style - auto-detected based on terminal capabilities
    #[serde(rename = "tui-font-style")]
    pub tui_font_style: Option<String>,
    /// TUI font name for advanced terminal font customization
    #[serde(rename = "tui-font")]
    pub tui_font: Option<String>,
    /// Log level
    pub log_level: Option<String>,
    /// Terminal multiplexer
    pub terminal_multiplexer: Option<String>,
    /// Editor
    pub editor: Option<String>,
    /// The language of Agent Harbor's own interface: a BCP 47 tag, or `auto`
    /// (the default: the OS locale). Environment `AH_LOCALE`. Not the language
    /// agents answer in (`agent-config.agents.<agent>.language`).
    /// See `specs/Localization.md` § "Locale negotiation and fallback".
    pub locale: Option<String>,
    /// `[l10n]`: where the `files` catalog provider reads from.
    /// See `specs/Localization.md` § "Catalog providers selected at build time".
    pub l10n: Option<L10nSection>,
    /// WebUI service base URL
    pub service_base_url: Option<String>,
    /// Default agent selections for task creation
    pub default_agents: Option<Vec<AgentChoice>>,
    /// Experimental features to enable (can be overridden by CLI)
    pub experimental_features: Option<Vec<ExperimentalFeature>>,
    /// Default split mode for TUI task launches
    pub default_split_mode: Option<SplitMode>,
    /// Editor command template with `{file}`/`{line}`/`{col}` placeholders
    /// (`editor.open-command`; Session-Viewer-UI-Extensions M5).
    pub editor_open_command: Option<String>,
    /// Where the editor opens under an external multiplexer
    /// (`editor.placement`): `existing`/`new-pane`/`new-window`/
    /// `split-horizontal`/`split-vertical`.
    pub editor_placement: Option<String>,
    /// `[session-viewer]` configuration section (Session-Viewer-UI-Extensions M5).
    pub session_viewer: Option<SessionViewer>,
    /// Deprecated alias of `workspace-tools.terminal` (`tui-user-shell`):
    /// the terminal workspace tool's command when `workspace-tools.terminal`
    /// is unset; an explicit `workspace-tools.terminal` wins. See
    /// `specs/Configuration.md` § `[workspace-tools]` Section and
    /// [`crate::workspace_tools`].
    pub tui_user_shell: Option<String>,
    /// M13 — the OS account agent sessions are spawned as
    /// (`agent-session-user`).
    ///
    /// The **first and most authoritative** of the three identity
    /// sources: when any layer sets it, the requesting user and the
    /// workspace owner are not consulted at all. Set it system-wide, or
    /// narrow it to one workspace/repo through the normal layer
    /// precedence.
    ///
    /// The value is an OS account name — `alice` or `DOMAIN\alice` on
    /// Windows, a passwd entry name on Unix. Security-critical: it
    /// selects the identity an agent runs as, so `ah config
    /// --explain-security` lists it and repo-scoped settings are
    /// reported as coming from an untrusted scope.
    pub agent_session_user: Option<String>,

    /// Where the **user**-scope configuration file is resolved from
    /// (`user-config-location`): `"platform"` (default), `"xdg"`, or an
    /// explicit path (`"~/…"` or absolute). Honored **only** at system scope
    /// and through the `AH_USER_CONFIG_LOCATION` environment variable; a value
    /// in any other layer is ignored. See `specs/Configuration.md`
    /// §"Choosing the user configuration location". Present in the schema so a
    /// system file that sets it still loads under `deny_unknown_fields`.
    pub user_config_location: Option<String>,
}

/// `[session-viewer]` configuration (Session-Viewer-UI-Extensions
/// M5). See `specs/Clickable-Identifiers.md` § "Configuration".
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub struct SessionViewer {
    /// Master toggle for click-to-open in the terminal viewer (`on`/`off`,
    /// default `on`).
    pub click_to_open: Option<bool>,
    /// In-viewer layout for opened files (`none` = full-screen, else split).
    /// Inherits `default-split-mode` when unset.
    pub file_open_split_mode: Option<SplitMode>,
    /// Status-bar view switcher between session views and opened files.
    pub view_switcher: Option<bool>,
}

/// `[tui]` configuration: the terminal UI's own sections
/// (`specs/Session-Viewer-Status-Bar.md` § Configuration).
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct TuiSection {
    /// `[tui.status-bar]`: the session viewer's status row.
    pub status_bar: Option<StatusBarConfig>,
}

/// `[tui.status-bar]` (`specs/Session-Viewer-Status-Bar.md` § Configuration).
/// The keys live in the user configuration; the viewer reads them from the
/// user file alone.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct StatusBarConfig {
    /// Which figure the `cost` and `cost-rate` widgets show; the cost
    /// popup's **Show real cost** checkbox writes it (default `real`).
    pub cost: Option<StatusBarCost>,
    /// The spending rate's trailing window, 1 to 5 minutes (default `5m`;
    /// `specs/LLM-Request-Capture.md` LRC-AREQ2 "Spending rate").
    pub cost_rate_window: Option<CostRateWindow>,
    /// The blank columns at the two ends of the native views' status row:
    /// `"auto"` (the default) measures them from the third-party agent's own
    /// screen (SVSB-AREQ5); `<n>` sets both ends, `[<left>, <right>]` each,
    /// 0 to 4.
    pub gutter: Option<crate::status_bar_gutter::StatusBarGutter>,
    /// The widgets the status row shows, in order, in every view: widget
    /// names in braces separated by spaces, each optionally with its
    /// priority after a colon (`{cost:80}`, 0 to 99, a higher priority kept
    /// longer); up to two `{spacer}`s split it into the left, centre and
    /// right groups (SVSB-AREQ8, SVSB-AREQ14, SVSB-AREQ15).
    /// Unset: each view's default template.
    pub template: Option<String>,
    /// The native live recorder's template; wins over `template`.
    pub template_native_live: Option<String>,
    /// The native post-record viewer's template; wins over `template`.
    pub template_post_record: Option<String>,
    /// The Agent Activity view's template; wins over `template`.
    pub template_activity: Option<String>,
}

/// `tui.status-bar.cost`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum StatusBarCost {
    /// The real cost (an API-key account's API-equivalent cost, a plan
    /// account's plan cost).
    Real,
    /// The API-equivalent cost at list prices.
    ApiEquivalent,
}

/// `tui.status-bar.cost-rate-window`: whole minutes from 1 to 5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub enum CostRateWindow {
    #[serde(rename = "1m")]
    OneMinute,
    #[serde(rename = "2m")]
    TwoMinutes,
    #[serde(rename = "3m")]
    ThreeMinutes,
    #[serde(rename = "4m")]
    FourMinutes,
    #[serde(rename = "5m")]
    FiveMinutes,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq)]
#[serde(rename_all = "kebab-case")]
pub enum Ui {
    Tui,
    Webui,
}

/// The `[l10n]` section (`specs/Localization.md` § "Catalog providers selected
/// at build time").
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct L10nSection {
    /// A directory of `<locale>/<namespace>.ftl` catalog files the `files`
    /// provider reads when the TUI or the launcher starts. Taken only from the
    /// built-in default (unset) and the system, managed and user files, so a
    /// repository cannot supply the text Agent Harbor's interface shows.
    pub dir: Option<String>,
}
