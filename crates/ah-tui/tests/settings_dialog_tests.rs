// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests for Settings Dialog functionality
//!
//! These tests verify the complete functionality of the settings dialog including:
//! - State initialization
//! - Tab navigation
//! - Field navigation
//! - Configuration scope management
//! - Path resolution

mod common;

use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_tui::settings::{FontStyle, KeyboardOperation, SelectionDialogStyle, Settings};
use ah_tui::view_model::settings_dialog::{
    ActiveAgentsRow, ConfigurationScope, SettingsDialogState, SettingsTab,
};
use ah_tui::view_model::{
    ActiveAgentsTabState, AgentSettingsTabState, ExtensionsTabState, GeneralTabState,
    KeyboardShortcutsTabState,
};
use std::io::Write;
use std::path::PathBuf;
use tempfile::tempdir;

/// Helper to create a default settings object for testing
fn create_test_settings() -> Settings {
    Settings::default()
}

/// Verifies that the settings dialog initializes with the General tab active and User scope as default.
#[test]
fn test_settings_dialog_initialization() {
    let (mut log, log_path) = common::create_test_log("settings_init");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let state = SettingsDialogState::new(&settings, None);

    writeln!(log, "Initialized settings dialog state").expect("write log");
    writeln!(log, "Current tab: {:?}", state.active_tab).expect("write log");
    writeln!(log, "Current scope: {:?}", state.config_scope).expect("write log");

    // Verify initial state
    assert_eq!(
        state.active_tab,
        SettingsTab::General,
        "Should start on General tab (log: {log_hint})"
    );
    assert_eq!(
        state.config_scope,
        ConfigurationScope::User,
        "Should default to User scope (log: {log_hint})"
    );
}

/// Verifies that forward tab navigation cycles through all tabs and wraps from the last tab back to General.
#[test]
fn test_tab_navigation_forward() {
    let (mut log, log_path) = common::create_test_log("tab_nav_forward");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    writeln!(log, "Starting tab: {:?}", state.active_tab).expect("write log");

    // Navigate through all tabs forward
    state.next_tab();
    writeln!(log, "After next_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::KeyboardShortcuts,
        "Should move to Keyboard tab (log: {log_hint})"
    );

    state.next_tab();
    writeln!(log, "After next_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::AgentSettings,
        "Should move to Agent tab (log: {log_hint})"
    );

    state.next_tab();
    writeln!(log, "After next_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::ActiveAgents,
        "Should move to ActiveAgents tab (log: {log_hint})"
    );

    state.next_tab();
    writeln!(log, "After next_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::Extensions,
        "Should move to Extensions tab (log: {log_hint})"
    );

    state.next_tab();
    writeln!(log, "After next_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::Teams,
        "Should move to Teams tab (log: {log_hint})"
    );

    // Wrap around to first tab
    state.next_tab();
    writeln!(log, "After next_tab (wrap): {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::General,
        "Should wrap to General tab (log: {log_hint})"
    );
}

/// Verifies that backward tab navigation cycles through all tabs in reverse and wraps from General to ActiveAgents.
#[test]
fn test_tab_navigation_backward() {
    let (mut log, log_path) = common::create_test_log("tab_nav_backward");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    writeln!(log, "Starting tab: {:?}", state.active_tab).expect("write log");

    // Navigate backward (should wrap to last tab)
    state.previous_tab();
    writeln!(log, "After previous_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::Teams,
        "Should wrap to Teams tab (log: {log_hint})"
    );

    state.previous_tab();
    writeln!(log, "After previous_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::Extensions,
        "Should move to Extensions tab (log: {log_hint})"
    );

    state.previous_tab();
    writeln!(log, "After previous_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::ActiveAgents,
        "Should move to ActiveAgents tab (log: {log_hint})"
    );

    state.previous_tab();
    writeln!(log, "After previous_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::AgentSettings,
        "Should move to AgentSettings tab (log: {log_hint})"
    );

    state.previous_tab();
    writeln!(log, "After previous_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::KeyboardShortcuts,
        "Should move to KeyboardShortcuts tab (log: {log_hint})"
    );

    state.previous_tab();
    writeln!(log, "After previous_tab: {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::General,
        "Should move to General tab (log: {log_hint})"
    );
}

/// Verifies that navigating down within a tab changes the selected field or switches tabs appropriately.
#[test]
fn test_field_navigation() {
    let (mut log, log_path) = common::create_test_log("field_nav");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    writeln!(
        log,
        "Initial selected_field: {}",
        state.general.selected_field
    )
    .expect("write log");
    let initial = state.general.selected_field;

    // Navigate down
    state.navigate_down();
    writeln!(log, "After navigate_down: {}", state.general.selected_field).expect("write log");
    assert!(
        state.general.selected_field != initial || state.active_tab != SettingsTab::General,
        "Should change field or tab (log: {log_hint})"
    );
}

/// Verifies that User, Project, and RepoUser scopes are writable while System scope is read-only.
#[test]
fn test_scope_writability() {
    let (mut log, _log_path) = common::create_test_log("scope_writable");

    writeln!(log, "Testing scope writability").expect("write log");

    assert!(
        ConfigurationScope::User.is_writable(),
        "User scope should be writable"
    );
    assert!(
        ConfigurationScope::Project.is_writable(),
        "Project scope should be writable"
    );
    assert!(
        ConfigurationScope::RepoUser.is_writable(),
        "RepoUser scope should be writable"
    );
    assert!(
        !ConfigurationScope::System.is_writable(),
        "System scope should NOT be writable"
    );
}

/// Verifies that each configuration scope returns the correct human-readable display name.
#[test]
fn test_scope_display_names() {
    let (mut log, _log_path) = common::create_test_log("scope_display");

    writeln!(log, "Testing scope display names").expect("write log");

    assert_eq!(ConfigurationScope::User.display_name(), "User");
    assert_eq!(ConfigurationScope::Project.display_name(), "Project");
    assert_eq!(ConfigurationScope::RepoUser.display_name(), "Repo-User");
    assert_eq!(
        ConfigurationScope::System.display_name(),
        "System (Read-Only)"
    );
}

/// Sets/removes environment variables for one test and restores them on
/// drop, holding [`ENV_LOCK`] from before the first change until after the
/// last restore. nextest runs every test in its own process, but a plain
/// `cargo test` runs this binary's tests on threads of one process: without
/// the lock, two guards' saves and restores could interleave and leave
/// `AH_HOME` unset for the rest of the process, so that a later save resolved
/// past the isolated home (`tests/support/user_config_home.rs`).
struct EnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

/// Serializes every [`EnvGuard`] of this binary.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

impl EnvGuard {
    fn new(vars: &[(&'static str, Option<&std::ffi::OsStr>)]) -> Self {
        let lock = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let saved = vars.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
        for (key, value) in vars {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
        Self { saved, _lock: lock }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in &self.saved {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

/// Verifies that the User scope resolves its config path the way the loader
/// does (Self-Hosted-Fleet M8): `user-config-location = "xdg"` (here through
/// `AH_USER_CONFIG_LOCATION`) puts it at `$XDG_CONFIG_HOME/agent-harbor/config.toml`
/// on every OS, rather than at a hard-coded `$HOME/.config` path.
#[test]
fn test_config_path_resolution_user() {
    let (mut log, log_path) = common::create_test_log("config_path_user");
    let log_hint = log_path.display().to_string();

    let temp = tempdir().expect("create temp dir");
    let xdg = temp.path().join("xdg");
    let appdata = temp.path().join("appdata");
    let _env = EnvGuard::new(&[
        ("AH_HOME", None),
        ("AH_USER_CONFIG_LOCATION", Some(std::ffi::OsStr::new("xdg"))),
        ("XDG_CONFIG_HOME", Some(xdg.as_os_str())),
        // With `AH_HOME` unset, keep the Windows default inside the test's
        // directory as well.
        ("APPDATA", Some(appdata.as_os_str())),
    ]);

    let path = ConfigurationScope::User.config_path(None);
    writeln!(log, "User config path: {:?}", path).expect("write log");

    assert_eq!(
        path,
        Some(xdg.join("agent-harbor").join("config.toml")),
        "User scope must resolve through user-config-location (log: {log_hint})"
    );
}

/// Self-Hosted-Fleet **M8**, User scope: a save from the Settings dialog lands
/// in the RESOLVED user file (here an explicit `AH_USER_CONFIG_LOCATION`
/// path, as a dotfiles setup would use), commits through the compare-and-swap
/// path, and keeps every key the dialog does not own.
#[test]
fn test_settings_dialog_user_scope_saves_to_resolved_path() {
    let (mut log, log_path) = common::create_test_log("user_scope_resolved_path");
    let log_hint = log_path.display().to_string();

    let temp = tempdir().expect("create temp dir");
    let resolved = temp.path().join("dotfiles").join("agent-harbor.toml");
    let home = temp.path().join("home");
    let appdata = temp.path().join("appdata");
    let _env = EnvGuard::new(&[
        ("AH_HOME", None),
        ("AH_USER_CONFIG_LOCATION", Some(resolved.as_os_str())),
        ("HOME", Some(home.as_os_str())),
        ("XDG_CONFIG_HOME", Some(temp.path().join("xdg").as_os_str())),
        ("APPDATA", Some(appdata.as_os_str())),
    ]);
    std::fs::create_dir_all(resolved.parent().unwrap()).expect("mkdir dotfiles");
    std::fs::write(
        &resolved,
        "[servers.hub]\nurl = \"https://hub.example.com\"\napi_key_file = \"/keys/hub\"\n",
    )
    .expect("seed resolved user config");

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);
    state.config_scope = ConfigurationScope::User;
    state.general.theme = "user-scope-theme".to_string();
    assert_eq!(state.resolved_config_path(), Some(resolved.clone()));

    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let contents = std::fs::read_to_string(&resolved).expect("read resolved config");
    writeln!(log, "Resolved config after save:\n{contents}").expect("write log");
    let doc: toml::Value = contents.parse().expect("saved config parses");
    assert_eq!(
        doc.get("general").and_then(|g| g.get("theme")).and_then(|v| v.as_str()),
        Some("user-scope-theme"),
        "the dialog's key must land in the resolved file (log: {log_hint})"
    );
    assert_eq!(
        doc.get("servers")
            .and_then(|s| s.get("hub"))
            .and_then(|h| h.get("api_key_file"))
            .and_then(|v| v.as_str()),
        Some("/keys/hub"),
        "[servers.hub] must survive a User-scope save (log: {log_hint})"
    );
    assert!(
        !temp.path().join("xdg").join("agent-harbor").join("config.toml").exists()
            && !home.join(".config").join("agent-harbor").join("config.toml").exists(),
        "nothing may be written at a per-platform path (log: {log_hint})"
    );
}

/// Clearing a dialog-owned optional setting persists: the save REMOVES the
/// key instead of leaving the previous value in the file (the patch-based save
/// must not regress the old whole-file rewrite, which dropped it implicitly).
#[test]
fn test_settings_dialog_save_removes_cleared_owned_keys() {
    let (mut log, log_path) = common::create_test_log("save_removes_cleared_keys");
    let log_hint = log_path.display().to_string();

    let temp = tempdir().expect("create temp dir");
    let project_root = temp.path().to_path_buf();
    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");
    std::fs::create_dir_all(config_path.parent().unwrap()).expect("mkdir .agents");
    std::fs::write(
        &config_path,
        "[agent]\nmcp-config-path = \"/old/mcp.json\"\nkeep = 1\n\n\
         [default-agents]\nagents = [{ software = \"claude\" }]\n",
    )
    .expect("seed config");

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));
    state.config_scope = ConfigurationScope::Project;
    state.agent.mcp_config_path = None;
    state.active_agents.enabled_agents.clear();
    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let contents = std::fs::read_to_string(&config_path).expect("read config");
    writeln!(log, "Config after save:\n{contents}").expect("write log");
    let doc: toml::Value = contents.parse().expect("saved config parses");
    let agent = doc.get("agent").expect("[agent] stays");
    assert!(
        agent.get("mcp-config-path").is_none(),
        "a cleared MCP config path must be removed (log: {log_hint})"
    );
    assert_eq!(
        agent.get("keep").and_then(|v| v.as_integer()),
        Some(1),
        "a foreign key next to it must survive (log: {log_hint})"
    );
    assert!(
        doc.get("default-agents").is_none(),
        "clearing every default agent must remove `default-agents` entirely, \
         not leave an empty `[default-agents]` table (log: {log_hint})"
    );
    assert_saved_layer_loads(&contents, &log_hint);
}

/// The saved file must load as a configuration layer: a key the schema
/// rejects drops the whole layer (`specs/Configuration.md`, "A layer that
/// does not load"), so one bad key from the dialog would make the next start
/// ignore every setting in the file.
fn assert_saved_layer_loads(contents: &str, log_hint: &str) -> config_core::loader::Layer {
    match config_core::loader::parse_layer(contents, config_core::Scope::User) {
        Ok(layer) => layer,
        Err(faults) => {
            panic!("the saved configuration does not load: {faults:?} (log: {log_hint})")
        }
    }
}

/// FSA2w: the dialog saves `default-agents` as the top-level array the
/// loader reads (`specs/Configuration.md`: "`default-agents`: array" of
/// `AgentChoice`), and replaces the `[default-agents] agents = [...]` table
/// it used to write, which the schema rejects. Before the fix a save with an
/// agent selected wrote that table, and clearing the agents later left an
/// empty `[default-agents]` table, also rejected (both shapes were in a user
/// file a test overwrote on eli-pc). The loader now reads those legacy
/// shapes too, so the test checks the saved file's own shape as well as that
/// it loads. The selection must also read back as the same `AgentChoice`
/// list.
#[test]
fn test_settings_dialog_saves_default_agents_as_the_array_the_loader_reads() {
    let (mut log, log_path) = common::create_test_log("save_default_agents_array");
    let log_hint = log_path.display().to_string();

    let temp = tempdir().expect("create temp dir");
    let project_root = temp.path().to_path_buf();
    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");
    std::fs::create_dir_all(config_path.parent().unwrap()).expect("mkdir .agents");
    // A file in the shape the dialog used to write.
    std::fs::write(
        &config_path,
        "[default-agents]\nagents = [{ software = \"codex\" }]\n",
    )
    .expect("seed config");

    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 2,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };
    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));
    state.config_scope = ConfigurationScope::Project;
    state.active_agents.enabled_agents = vec![agent_choice.clone()];
    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let contents = std::fs::read_to_string(&config_path).expect("read config");
    writeln!(log, "Config after save:\n{contents}").expect("write log");
    // The file itself holds the array: the loader also reads the legacy
    // table (`config_core::loader::unwrap_legacy_default_agents_table`), so
    // loading alone would not tell the two shapes apart.
    let doc: toml::Value = contents.parse().expect("saved config parses");
    assert!(
        doc.get("default-agents").is_some_and(toml::Value::is_array),
        "`default-agents` must be saved as a top-level array, not the legacy \
         `[default-agents] agents = [...]` table (log: {log_hint})"
    );
    let layer = assert_saved_layer_loads(&contents, &log_hint);
    let saved: Vec<AgentChoice> =
        serde_json::from_value(layer.json.get("default-agents").cloned().unwrap_or_default())
            .unwrap_or_else(|error| {
                panic!("`default-agents` must be an AgentChoice array: {error} (log: {log_hint})")
            });
    assert_eq!(
        saved,
        vec![agent_choice],
        "the selection must read back as saved (log: {log_hint})"
    );

    // Clearing the selection removes the key, and the file still loads.
    state.active_agents.enabled_agents.clear();
    state.save_to_scope(&settings).expect("second save_to_scope should succeed");
    let contents = std::fs::read_to_string(&config_path).expect("read config");
    writeln!(log, "Config after clearing:\n{contents}").expect("write log");
    let doc: toml::Value = contents.parse().expect("saved config parses");
    assert!(
        doc.get("default-agents").is_none(),
        "a cleared selection must remove `default-agents` from the file, not \
         leave an empty `[default-agents]` table (log: {log_hint})"
    );
    let layer = assert_saved_layer_loads(&contents, &log_hint);
    assert!(
        layer.json.get("default-agents").is_none(),
        "a cleared selection must leave no `default-agents` (log: {log_hint})"
    );
}

/// FSA2w guard: a User-scope save made through the dashboard view model, as
/// the fuzz and soak tests make with random keys, lands in this test
/// process's own `AH_HOME` (`tests/support/user_config_home.rs`), never in
/// the developer's real configuration. Before the fix nothing redirected it:
/// on eli-pc such a save overwrote
/// `%USERPROFILE%\.config\agent-harbor\config.toml`.
#[test]
fn test_user_scope_saves_from_the_view_model_stay_in_the_test_home() {
    let (mut log, log_path) = common::create_test_log("user_scope_isolated");
    let log_hint = log_path.display().to_string();

    let resolved = ConfigurationScope::User.config_path(None);
    writeln!(log, "User scope resolves to: {resolved:?}").expect("write log");
    let home = common::user_config_home::isolated_ah_home();
    writeln!(log, "isolated AH_HOME: {}", home.display()).expect("write log");
    let expected = home.join("config.toml");
    assert_eq!(
        resolved.as_deref(),
        Some(expected.as_path()),
        "the User scope must resolve inside this process's AH_HOME (log: {log_hint})"
    );

    let mut vm = common::build_view_model();
    vm.open_modal(ah_tui::view_model::ModalState::Settings);
    assert_eq!(vm.modal_state, ah_tui::view_model::ModalState::Settings);
    {
        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        vm.handle_key_event(KeyEvent::new(KeyCode::Enter, KeyModifiers::empty()));
    }
    assert_ne!(
        vm.modal_state,
        ah_tui::view_model::ModalState::Settings,
        "Enter saves and closes the dialog (log: {log_hint})"
    );
    let contents = std::fs::read_to_string(&expected).unwrap_or_else(|error| {
        panic!(
            "the save must land at {}: {error} (log: {log_hint})",
            expected.display()
        )
    });
    writeln!(log, "Saved:\n{contents}").expect("write log");
    assert_saved_layer_loads(&contents, &log_hint);
}

/// FSA2w guard: every ah-tui test binary that builds the dashboard view
/// model or the Settings dialog, itself or through the shared `common` and
/// `support` modules, and so can save to the User scope, compiles in
/// `tests/support/user_config_home.rs` (through `common`, or a `#[path]`
/// include of its own), as do the unit tests (`src/lib.rs`). A new test
/// binary that does neither would save to the developer's real
/// configuration whenever it runs without a temporary `AH_HOME`.
#[test]
fn test_every_test_binary_that_can_save_settings_has_its_own_ah_home() {
    let (mut log, log_path) = common::create_test_log("user_config_home_coverage");
    let log_hint = log_path.display().to_string();
    let crate_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    let lib = std::fs::read_to_string(crate_dir.join("src").join("lib.rs")).expect("read lib.rs");
    assert!(
        lib.contains("tests/support/user_config_home.rs"),
        "src/lib.rs must include user_config_home.rs for the unit tests (log: {log_hint})"
    );

    // What builds a dashboard view model or a Settings dialog. The character
    // before `ViewModel` keeps `AgentSessionViewModel::new` out.
    let reaches_settings = regex::Regex::new(
        r"(^|[^A-Za-z_])ViewModel::new|build_view_model|DashboardModel::new|SettingsDialogState::new|ModalState::Settings|dashboard_loop::",
    )
    .expect("regex");
    let tests_dir = crate_dir.join("tests");
    let includes = |shared: &str| {
        regex::Regex::new(&format!(
            r#"(?m)^\s*(pub\s+)?mod\s+{shared}\s*;|#\[path\s*=\s*"{shared}(\.rs|/mod\.rs)"\]"#
        ))
        .expect("regex")
    };
    let (includes_common, includes_support) = (includes("common"), includes("support"));
    // `common` carries the module; anything else includes it by path.
    let isolated = |source: &str| {
        includes_common.is_match(source) || source.contains("support/user_config_home.rs")
    };
    let mut unisolated = Vec::new();
    let mut checked = 0;
    for entry in std::fs::read_dir(&tests_dir).expect("read tests/") {
        let path = entry.expect("tests/ entry").path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("rs") {
            continue;
        }
        // The binary's own file, then the files of its module directory and
        // of the shared modules it includes.
        let own = std::fs::read_to_string(&path).expect("read test binary");
        let mut stack = vec![path.with_extension("")];
        if includes_common.is_match(&own) {
            stack.push(tests_dir.join("common.rs"));
        }
        if includes_support.is_match(&own) {
            stack.push(tests_dir.join("support"));
        }
        let mut sources = vec![own];
        while let Some(dir) = stack.pop() {
            if dir.is_file() {
                sources.push(std::fs::read_to_string(&dir).expect("read shared module"));
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries {
                let file = entry.expect("module dir entry").path();
                if file.is_dir() {
                    stack.push(file);
                } else if file.extension().and_then(|extension| extension.to_str()) == Some("rs") {
                    sources.push(std::fs::read_to_string(&file).expect("read module"));
                }
            }
        }
        if !sources.iter().any(|source| reaches_settings.is_match(source)) {
            continue;
        }
        checked += 1;
        if !isolated(&sources[0]) {
            unisolated.push(path.file_name().unwrap_or_default().to_string_lossy().into_owned());
        }
    }
    writeln!(log, "binaries that can reach Settings: {checked}").expect("write log");
    writeln!(log, "without an AH_HOME of their own: {unisolated:?}").expect("write log");
    assert!(
        checked > 0,
        "the scan found no test binary (log: {log_hint})"
    );
    assert!(
        unisolated.is_empty(),
        "these test binaries can save Settings to the User scope but do not include \
         tests/support/user_config_home.rs: {unisolated:?}; add `mod common;`, or \
         `#[path = \"support/user_config_home.rs\"] mod user_config_home;` at the top \
         of each (log: {log_hint})"
    );
}

/// Verifies that the Project scope resolves its config path to .agents/config.toml under the project root.
#[test]
fn test_config_path_resolution_project() {
    let (mut log, log_path) = common::create_test_log("config_path_project");
    let log_hint = log_path.display().to_string();

    let scope = ConfigurationScope::Project;
    let project_root = PathBuf::from("/tmp/test-project");
    let path = scope.config_path(Some(&project_root));

    writeln!(log, "Project config path: {:?}", path).expect("write log");

    assert!(
        path.is_some(),
        "Project config path should resolve (log: {log_hint})"
    );
    let path = path.unwrap();
    assert!(
        path.to_string_lossy().contains(".agents"),
        "Should be in .agents directory (log: {log_hint})"
    );
    assert!(
        path.to_string_lossy().ends_with("config.toml"),
        "Should end with config.toml (log: {log_hint})"
    );
}

/// Verifies that the RepoUser scope resolves its config path to .agents/config.user.toml under the project root.
#[test]
fn test_config_path_resolution_repo_user() {
    let (mut log, log_path) = common::create_test_log("config_path_repo_user");
    let log_hint = log_path.display().to_string();

    let scope = ConfigurationScope::RepoUser;
    let project_root = PathBuf::from("/tmp/test-project");
    let path = scope.config_path(Some(&project_root));

    writeln!(log, "Repo-user config path: {:?}", path).expect("write log");

    assert!(
        path.is_some(),
        "Repo-user config path should resolve (log: {log_hint})"
    );
    let path = path.unwrap();
    assert!(
        path.to_string_lossy().contains(".agents"),
        "Should be in .agents directory (log: {log_hint})"
    );
    assert!(
        path.to_string_lossy().ends_with("config.user.toml"),
        "Should end with config.user.toml (log: {log_hint})"
    );
}

/// Verifies that the SettingsTab enum helpers return correct display names and next/previous tab values.
#[test]
fn test_tab_enum_helpers() {
    let (mut log, _log_path) = common::create_test_log("tab_enum");

    writeln!(log, "Testing tab enum helpers").expect("write log");

    let tab = SettingsTab::General;
    assert_eq!(tab.display_name(), "General");
    assert_eq!(tab.next(), SettingsTab::KeyboardShortcuts);
    // The Teams tab (OT7) is the last tab in the cycle, so General wraps to it.
    assert_eq!(tab.previous(), SettingsTab::Teams);

    let tab = SettingsTab::KeyboardShortcuts;
    assert_eq!(tab.display_name(), "Keyboard Shortcuts");
    assert_eq!(tab.next(), SettingsTab::AgentSettings);
    assert_eq!(tab.previous(), SettingsTab::General);

    let tab = SettingsTab::ActiveAgents;
    assert_eq!(tab.next(), SettingsTab::Extensions);

    let tab = SettingsTab::Extensions;
    assert_eq!(tab.display_name(), "Extensions");
    // Extensions now precedes the Teams tab (OT7) in the cycle.
    assert_eq!(tab.next(), SettingsTab::Teams);
    assert_eq!(tab.previous(), SettingsTab::ActiveAgents);

    let tab = SettingsTab::Teams;
    assert_eq!(tab.display_name(), "Teams");
    assert_eq!(tab.next(), SettingsTab::General);
    assert_eq!(tab.previous(), SettingsTab::Extensions);

    assert_eq!(SettingsTab::all().len(), 6);
}

/// Verifies narrow settings dialogs use distinct labels that fit their cells.
#[test]
fn test_settings_tab_labels_fit_narrow_dialog_cells() {
    let (mut log, log_path) = common::create_test_log("tab_labels_narrow");
    let log_hint = log_path.display().to_string();
    // An 80-column terminal gives the six settings tabs cells of 11–12
    // columns after the modal border and padding are removed.
    let narrow_cell_width = 11;
    let available_label_width = usize::from(narrow_cell_width - 2);
    let labels: Vec<_> = SettingsTab::all()
        .into_iter()
        .map(|tab| tab.display_name_for_width(narrow_cell_width))
        .collect();

    writeln!(log, "Narrow tab labels: {labels:?}").expect("write log");
    assert_eq!(
        labels,
        vec![
            "General",
            "Shortcuts",
            "Agent",
            "Active",
            "Extension",
            "Teams"
        ],
        "narrow labels must remain unambiguous (log: {log_hint})"
    );
    assert!(
        labels.iter().all(|label| label.len() <= available_label_width),
        "every label must preserve spacing within its tab cell (log: {log_hint})"
    );
}

/// Verifies that dialog state correctly hydrates general tab fields from a Settings object.
#[test]
fn test_load_from_settings() {
    let (mut log, log_path) = common::create_test_log("load_settings");
    let log_hint = log_path.display().to_string();

    let mut settings = create_test_settings();
    settings.workspace_terms_menu = Some(false);
    let state = SettingsDialogState::new(&settings, None);

    writeln!(log, "Loaded settings into dialog state").expect("write log");
    writeln!(log, "Active tab: {:?}", state.active_tab).expect("write log");

    // Verify dialog initializes on General tab
    assert_eq!(
        state.active_tab,
        SettingsTab::General,
        "Should initialize correctly (log: {log_hint})"
    );

    // Verify general tab state is hydrated from Settings
    assert_eq!(
        state.general.activity_lines as usize,
        settings.activity_rows(),
        "Activity lines should match Settings (log: {log_hint})"
    );
    assert_eq!(
        state.general.font_style,
        settings.font_style(),
        "Font style should match Settings (log: {log_hint})"
    );
    assert_eq!(
        state.general.dialog_style,
        settings.selection_dialog_style(),
        "Dialog style should match Settings (log: {log_hint})"
    );

    assert_eq!(
        state.general.workspace_terms_menu,
        settings.workspace_terms_menu(),
        "Workspace terms menu toggle should match Settings (log: {log_hint})"
    );

    // Agent settings tab should reflect Settings agent defaults when present
    // (we rely on Settings::default() having None for these, so dialog keeps
    // its internal defaults; explicit values are covered in dedicated tests).
}

/// Verifies that apply_changes produces an updated Settings reflecting general tab field modifications.
#[test]
fn test_apply_changes_updates_settings() {
    let (mut log, log_path) = common::create_test_log("apply_changes");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Mutate general tab state to non-default values
    state.general.activity_lines = 7;
    state.general.font_style = FontStyle::Ascii;
    state.general.dialog_style = SelectionDialogStyle::Inline;
    state.general.workspace_terms_menu = false;

    writeln!(log, "Applying settings changes").expect("write log");

    let updated = state.apply_changes(&settings);

    assert_eq!(
        updated.activity_rows(),
        7,
        "Activity rows should reflect dialog changes (log: {log_hint})"
    );
    assert_eq!(
        updated.font_style(),
        FontStyle::Ascii,
        "Font style should reflect dialog changes (log: {log_hint})"
    );
    assert_eq!(
        updated.selection_dialog_style(),
        SelectionDialogStyle::Inline,
        "Dialog style should reflect dialog changes (log: {log_hint})"
    );
    assert!(
        !updated.workspace_terms_menu(),
        "Workspace terms menu should reflect dialog changes (log: {log_hint})"
    );
}

/// Verifies that apply_changes produces an updated Settings reflecting agent settings tab field modifications.
#[test]
fn test_apply_changes_updates_agent_settings_fields() {
    let (mut log, log_path) = common::create_test_log("apply_changes_agent_settings");
    let log_hint = log_path.display().to_string();

    // Start from default settings and a dialog state
    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Mutate agent settings tab to non-default values
    state.agent.sandbox_profile = "remote".to_string();
    state.agent.working_copy_mode = "scratch".to_string();
    state.agent.fs_snapshots_provider = "zfs".to_string();
    // Note: tui_style was discontinued and removed from the dialog
    state.agent.output_format = "json".to_string();
    state.agent.agent_ui_style = "ah".to_string();
    state.agent.allow_network = false;
    state.agent.record_sessions = false;

    writeln!(log, "Applying agent settings changes").expect("write log");

    let updated = state.apply_changes(&settings);

    assert_eq!(
        updated.agent_sandbox_profile.as_deref(),
        Some("remote"),
        "agent_sandbox_profile should reflect dialog changes (log: {log_hint})",
    );
    assert_eq!(
        updated.agent_working_copy_mode.as_deref(),
        Some("scratch"),
        "agent_working_copy_mode should reflect dialog changes (log: {log_hint})",
    );
    assert_eq!(
        updated.agent_harbor_fs_snapshots_provider.as_deref(),
        Some("zfs"),
        "agent_harbor_fs_snapshots_provider should reflect dialog changes (log: {log_hint})",
    );
    // Note: tui_style was discontinued and is no longer in the dialog
    assert_eq!(
        updated.agent_output_format.as_deref(),
        Some("json"),
        "agent_output_format should reflect dialog changes (log: {log_hint})",
    );
    assert_eq!(
        updated.agent_ui_style.as_deref(),
        Some("ah"),
        "agent_ui_style should reflect dialog changes (log: {log_hint})",
    );
    assert_eq!(
        updated.agent_allow_network,
        Some(false),
        "agent_allow_network should reflect dialog changes (log: {log_hint})",
    );
    assert_eq!(
        updated.agent_record_sessions,
        Some(false),
        "agent_record_sessions should reflect dialog changes (log: {log_hint})",
    );
}

/// Verifies that apply_changes updates the default_agents list from the Active Agents tab's enabled agents.
#[test]
fn test_apply_changes_updates_default_agents_from_active_agents_tab() {
    let (mut log, log_path) = common::create_test_log("apply_changes_default_agents");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Configure a single enabled agent in the Active Agents tab state.
    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    state.active_tab = SettingsTab::ActiveAgents;
    state.active_agents.enabled_agents = vec![agent_choice.clone()];

    writeln!(
        log,
        "Applying changes with enabled agent: {:?}",
        agent_choice
    )
    .expect("write log");

    let updated = state.apply_changes(&settings);

    let updated_agents = updated.default_agents.unwrap_or_default();

    assert_eq!(
        updated_agents,
        vec![agent_choice],
        "default_agents should reflect enabled agents from Active Agents tab (log: {log_hint})",
    );
}

/// Verifies that Space toggles an agent's enabled state while Enter does not affect it in the Active Agents tab.
#[test]
fn test_space_toggles_active_agent_but_enter_does_not() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("active_agents_space_vs_enter");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Provide a single available agent and start with nothing enabled.
    let agent_choice = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    state.active_tab = SettingsTab::ActiveAgents;
    state.active_agents.available_agents = vec![agent_choice.clone()];
    state.active_agents.enabled_agents.clear();

    // Press Space: should toggle the agent on.
    let space_event = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled_space = state.handle_key_event(&space_event, &settings);

    writeln!(
        log,
        "After Space: handled_space={}, enabled_agents={:?}",
        handled_space, state.active_agents.enabled_agents
    )
    .expect("write log");

    assert!(
        handled_space,
        "Space should be handled in Active Agents tab (log: {log_hint})"
    );
    assert_eq!(
        state.active_agents.enabled_agents,
        vec![agent_choice.clone()],
        "Space should enable the selected agent (log: {log_hint})"
    );

    // Press Enter: should NOT change the enabled set.
    let enter_event = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled_enter = state.handle_key_event(&enter_event, &settings);

    writeln!(
        log,
        "After Enter: handled_enter={}, enabled_agents={:?}",
        handled_enter, state.active_agents.enabled_agents
    )
    .expect("write log");

    assert_eq!(
        state.active_agents.enabled_agents,
        vec![agent_choice],
        "Enter should not toggle the selected agent in Active Agents tab (log: {log_hint})"
    );
}

/// Verifies that keyboard shortcuts tab navigation moves from the last
/// operation into the footer scope selector instead of wrapping, and
/// that Up from the first operation stays on the first row.
#[test]
fn test_keyboard_shortcuts_navigation_wraps_between_first_and_last_operations() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("keyboard_shortcuts_wrap_navigation");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Ensure keyboard tab has operations initialized.
    assert!(
        state.keyboard.operation_count > 1,
        "Keyboard Shortcuts tab should have multiple operations for wrap-around test (log: {log_hint})",
    );

    state.active_tab = SettingsTab::KeyboardShortcuts;

    let max_ops = state.keyboard.operation_count;
    state.keyboard.selected_operation = max_ops - 1;

    // Down from the last operation should move focus to the footer
    // scope selector rather than wrapping to the first operation.
    let down_event = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    let handled_down = state.handle_key_event(&down_event, &settings);

    writeln!(
        log,
        "After Down from last: handled={}, selected_operation={}, scope_selector_focused={}",
        handled_down, state.keyboard.selected_operation, state.scope_selector_focused
    )
    .expect("write log");

    assert!(
        handled_down,
        "Down key should be handled in Keyboard Shortcuts tab (log: {log_hint})",
    );
    assert!(
        state.scope_selector_focused,
        "Down from last operation should move focus to footer scope selector (log: {log_hint})",
    );

    // When scope selector is focused, Up should move focus back into
    // the shortcuts list rather than wrapping.
    state.scope_selector_focused = false;
    state.keyboard.selected_operation = 0;

    // Up from the first operation should stay on the first row.
    let up_event = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
    let handled_up = state.handle_key_event(&up_event, &settings);

    writeln!(
        log,
        "After Up from first: handled={}, selected_operation={}",
        handled_up, state.keyboard.selected_operation
    )
    .expect("write log");

    assert!(
        handled_up,
        "Up key should be handled in Keyboard Shortcuts tab (log: {log_hint})",
    );
    assert_eq!(
        state.keyboard.selected_operation, 0,
        "Up from first operation should remain on first row (log: {log_hint})",
    );
}

/// Verifies that Active Agents tab navigation moves from the last row
/// into the footer scope selector instead of wrapping, and that Up from
/// the first row stays on the first row.
#[test]
fn test_active_agents_navigation_wraps_between_first_and_last_rows() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("active_agents_wrap_navigation");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Provide multiple available agents so the Active Agents tab has several rows
    // (global toggle, group header, and per-model rows).
    let agent_choice_1 = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let agent_choice_2 = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "haiku".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Haiku".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    state.active_tab = SettingsTab::ActiveAgents;
    state.active_agents.available_agents = vec![agent_choice_1, agent_choice_2];

    let row_count = state.active_agents.row_count();
    writeln!(
        log,
        "Active Agents row_count={}, initial_selected={}",
        row_count, state.active_agents.selected_agent
    )
    .expect("write log");

    assert!(
        row_count > 1,
        "Active Agents tab should have multiple rows for wrap-around test (log: {log_hint})"
    );

    // Start at the last row and press Down to move focus to the footer
    // scope selector rather than wrapping to the first row.
    state.active_agents.selected_agent = row_count - 1;
    let down_event = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    let handled_down = state.handle_key_event(&down_event, &settings);

    writeln!(
        log,
        "After Down from last: handled={}, selected_agent={}, scope_selector_focused={}",
        handled_down, state.active_agents.selected_agent, state.scope_selector_focused
    )
    .expect("write log");

    assert!(
        handled_down,
        "Down key should be handled in Active Agents tab (log: {log_hint})"
    );
    assert!(
        state.scope_selector_focused,
        "Down from last row should move focus to footer scope selector (log: {log_hint})"
    );

    // When the footer scope selector is focused, Up should move focus
    // back into the list rather than wrapping.
    state.scope_selector_focused = false;
    state.active_agents.selected_agent = 0;

    // From the first row, press Up and stay on the first row.
    let up_event = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
    let handled_up = state.handle_key_event(&up_event, &settings);

    writeln!(
        log,
        "After Up from first: handled={}, selected_agent={}",
        handled_up, state.active_agents.selected_agent
    )
    .expect("write log");

    assert!(
        handled_up,
        "Up key should be handled in Active Agents tab (log: {log_hint})"
    );
    assert_eq!(
        state.active_agents.selected_agent, 0,
        "Up from first row should remain on first row (log: {log_hint})"
    );
}

/// Verifies that apply_changes includes newly captured keyboard shortcut bindings in the updated keymap.
#[test]
fn test_apply_changes_updates_keymap_for_modified_shortcuts() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("apply_changes_keymap");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Work in Keyboard Shortcuts tab on the second operation
    // (MoveToEndOfLine in keyboard_operations_for_tab).
    state.active_tab = SettingsTab::KeyboardShortcuts;
    state.keyboard.selected_operation = 1;

    // Start capture in replace mode and capture a Home key binding.
    state.start_shortcut_capture(false);
    let event = KeyEvent::new(KeyCode::Home, KeyModifiers::empty());
    let handled = state.capture_key_event(event);

    writeln!(
        log,
        "Captured shortcut for MoveToEndOfLine, handled={handled}, modified_bindings={:?}",
        state.keyboard.modified_bindings
    )
    .expect("write log");

    assert!(
        handled,
        "Key capture should be handled when editing shortcut (log: {log_hint})"
    );

    let updated = state.apply_changes(&settings);
    let updated_keymap = updated.keymap();

    let bindings = updated_keymap.get_bindings_display(KeyboardOperation::MoveToEndOfLine);

    writeln!(log, "Updated bindings for MoveToEndOfLine: {bindings:?}").expect("write log");

    assert!(
        bindings.contains(&"Home".to_string()),
        "Keymap should include newly captured 'Home' binding (log: {log_hint})"
    );
}

/// Verifies that keyboard shortcut capture supports both "add" mode (appends) and "replace" mode (overwrites).
#[test]
fn test_keyboard_shortcut_capture_add_and_replace() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("kbd_capture_add_replace");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Work in Keyboard Shortcuts tab on the first operation (MoveToBeginningOfLine)
    state.active_tab = SettingsTab::KeyboardShortcuts;
    state.keyboard.selected_operation = 0;

    // Start capture in "add" mode
    state.start_shortcut_capture(true);

    // Capture a Ctrl+Enter binding
    let event = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
    let handled = state.capture_key_event(event);

    writeln!(
        log,
        "After add capture: handled={}, editing_state={:?}, bindings={:?}",
        handled, state.keyboard.editing_state, state.keyboard.modified_bindings
    )
    .expect("write log");

    assert!(handled, "Capture event should be handled (log: {log_hint})");
    assert!(
        matches!(
            state.keyboard.editing_state,
            ah_tui::view_model::settings_dialog::ShortcutEditingState::NotEditing
        ),
        "Editing state should reset to NotEditing after capture (log: {log_hint})"
    );

    let ops = state
        .keyboard
        .modified_bindings
        .get(&KeyboardOperation::MoveToBeginningOfLine)
        .cloned()
        .unwrap_or_default();

    assert_eq!(
        ops.len(),
        1,
        "Should have exactly one binding after first capture (log: {log_hint})"
    );
    assert!(
        ops[0].ctrl && ops[0].key == "Enter",
        "First binding should be Ctrl+Enter (log: {log_hint})"
    );

    // Now start capture in "replace" mode and capture a plain Enter binding
    state.start_shortcut_capture(false);
    let event_replace = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    let handled_replace = state.capture_key_event(event_replace);

    writeln!(
        log,
        "After replace capture: handled={}, bindings={:?}",
        handled_replace, state.keyboard.modified_bindings
    )
    .expect("write log");

    assert!(
        handled_replace,
        "Replace capture event should be handled (log: {log_hint})"
    );

    let ops_after = state
        .keyboard
        .modified_bindings
        .get(&KeyboardOperation::MoveToBeginningOfLine)
        .cloned()
        .unwrap_or_default();

    assert_eq!(
        ops_after.len(),
        1,
        "Replace should leave exactly one binding (log: {log_hint})"
    );
    assert!(
        !ops_after[0].ctrl && ops_after[0].key == "Enter",
        "Binding should now be plain Enter (log: {log_hint})"
    );
}

/// Verifies that capturing a conflicting shortcut moves the binding from the old operation to the new one.
#[test]
fn test_keyboard_shortcut_conflict_moves_binding_to_new_operation() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("kbd_capture_conflict");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    state.active_tab = SettingsTab::KeyboardShortcuts;

    // First operation (index 0): capture a binding
    state.keyboard.selected_operation = 0;
    state.start_shortcut_capture(true);
    let event = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
    state.capture_key_event(event);

    // Second operation (index 1): capture the same binding; it should move
    // from the first operation to the second.
    state.keyboard.selected_operation = 1;
    state.start_shortcut_capture(true);
    let event_same = KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL);
    state.capture_key_event(event_same);

    writeln!(
        log,
        "Modified bindings after conflict test: {:?}",
        state.keyboard.modified_bindings
    )
    .expect("write log");

    let op0_bindings = state
        .keyboard
        .modified_bindings
        .get(&KeyboardOperation::MoveToBeginningOfLine)
        .cloned()
        .unwrap_or_default();
    let op1_bindings = state
        .keyboard
        .modified_bindings
        .get(&KeyboardOperation::MoveToEndOfLine)
        .cloned()
        .unwrap_or_default();

    assert!(
        op0_bindings.is_empty(),
        "Original operation should no longer have the binding (log: {log_hint})"
    );
    assert_eq!(
        op1_bindings.len(),
        1,
        "New operation should have exactly one binding (log: {log_hint})"
    );
}

/// Verifies that modified keyboard shortcuts are persisted to the TOML config file with correct format.
#[test]
fn test_keyboard_shortcut_persistence_in_toml() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("kbd_capture_persistence");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));

    state.active_tab = SettingsTab::KeyboardShortcuts;
    state.keyboard.selected_operation = 0; // MoveToBeginningOfLine

    // Capture a single shortcut for MoveToBeginningOfLine
    state.start_shortcut_capture(false);
    let event = KeyEvent::new(KeyCode::Home, KeyModifiers::empty());
    state.capture_key_event(event);

    // Save to project scope to generate TOML
    state.config_scope = ConfigurationScope::Project;
    state
        .save_to_scope(&settings)
        .expect("save_to_scope should succeed for keyboard persistence");

    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");

    let contents =
        std::fs::read_to_string(&config_path).expect("should be able to read generated config");

    writeln!(log, "Keyboard config contents:\n{}", contents).expect("write log");

    assert!(
        contents.contains("[keyboard]"),
        "Config should contain [keyboard] section when shortcuts modified (log: {log_hint})"
    );
    assert!(
        contents.contains("move-to-beginning-of-line"),
        "Keyboard section should include move-to-beginning-of-line entry (log: {log_hint})"
    );
    assert!(
        contents.contains("\"Home\""),
        "Keyboard section should persist Home binding as string (log: {log_hint})"
    );
}

/// Verifies that toggling the global "all agents" row enables or disables all available agents at once.
#[test]
fn test_active_agents_all_toggle_row_toggles_all_agents() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("active_agents_all_toggle");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Provide multiple available agents so the hierarchy has meaningful content.
    let agent_choice_1 = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let agent_choice_2 = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Copilot,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Copilot GPT-5".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    state.active_tab = SettingsTab::ActiveAgents;
    state.active_agents.available_agents = vec![agent_choice_1.clone(), agent_choice_2.clone()];
    state.active_agents.enabled_agents.clear();

    // The first row in the hierarchy should be the global all-agents toggle.
    let rows = state.active_agents.rows();
    assert!(
        matches!(rows.first(), Some(ActiveAgentsRow::AllAgentsToggle)),
        "First row should be AllAgentsToggle (log: {log_hint})"
    );

    // Select the global toggle row and press Space: should enable all agents.
    state.active_agents.selected_agent = 0;
    let space_event = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled_space = state.handle_key_event(&space_event, &settings);

    writeln!(
        log,
        "After Space on all toggle: handled={}, enabled_agents={:?}",
        handled_space, state.active_agents.enabled_agents
    )
    .expect("write log");

    assert!(
        handled_space,
        "Space should be handled on all-agents row (log: {log_hint})"
    );
    assert_eq!(
        state.active_agents.enabled_agents.len(),
        2,
        "All agents should be enabled after toggling global row (log: {log_hint})"
    );
    assert!(
        state.active_agents.enabled_agents.contains(&agent_choice_1)
            && state.active_agents.enabled_agents.contains(&agent_choice_2),
        "Both agents should be present in enabled_agents (log: {log_hint})"
    );

    // Press Space again: should disable all agents.
    let handled_space_again = state.handle_key_event(&space_event, &settings);

    writeln!(
        log,
        "After second Space on all toggle: handled={}, enabled_agents={:?}",
        handled_space_again, state.active_agents.enabled_agents
    )
    .expect("write log");

    assert!(
        handled_space_again,
        "Second Space should be handled on all-agents row (log: {log_hint})"
    );
    assert!(
        state.active_agents.enabled_agents.is_empty(),
        "Second toggle on global row should clear all enabled agents (log: {log_hint})"
    );
}

/// Verifies that toggling an agent group row enables or disables only agents within that group.
#[test]
fn test_active_agents_group_row_toggles_only_that_group() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("active_agents_group_toggle");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Two models for the same Claude agent, and one Copilot agent
    let claude_model_1 = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "sonnet".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Sonnet".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let claude_model_2 = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "haiku".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Claude Haiku".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    let copilot_model = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Copilot,
            version: "latest".to_string(),
        },
        model: "gpt-5".to_string(),
        count: 1,
        settings: std::collections::HashMap::new(),
        display_name: Some("Copilot GPT-5".to_string()),
        acp_stdio_launch_command: None,
        tier: None,
    };

    state.active_tab = SettingsTab::ActiveAgents;
    state.active_agents.available_agents = vec![
        claude_model_1.clone(),
        claude_model_2.clone(),
        copilot_model.clone(),
    ];
    state.active_agents.enabled_agents.clear();

    // Find the first Claude group header row in the hierarchy
    let rows = state.active_agents.rows();
    let mut claude_group_row_index = None;

    for (idx, row) in rows.iter().enumerate() {
        if let ActiveAgentsRow::AgentGroup { software, version } = row {
            if *software == AgentSoftware::Claude && version == "latest" {
                claude_group_row_index = Some(idx);
                break;
            }
        }
    }

    let claude_group_row_index = claude_group_row_index
        .expect("Claude group header row should be present in Active Agents rows");

    // Select the group header and toggle it on.
    state.active_agents.selected_agent = claude_group_row_index;
    let space_event = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    let handled_space = state.handle_key_event(&space_event, &settings);

    writeln!(
        log,
        "After Space on Claude group: handled={}, enabled_agents={:?}",
        handled_space, state.active_agents.enabled_agents
    )
    .expect("write log");

    assert!(
        handled_space,
        "Space should be handled on agent group row (log: {log_hint})"
    );

    // Both Claude models should be enabled; Copilot should remain disabled.
    assert!(
        state.active_agents.enabled_agents.contains(&claude_model_1)
            && state.active_agents.enabled_agents.contains(&claude_model_2),
        "Toggling Claude group should enable all Claude models (log: {log_hint})"
    );
    assert!(
        !state.active_agents.enabled_agents.contains(&copilot_model),
        "Toggling Claude group should not affect Copilot model (log: {log_hint})"
    );

    // Toggle the same group off; it should clear only the Claude models.
    let handled_space_again = state.handle_key_event(&space_event, &settings);

    writeln!(
        log,
        "After second Space on Claude group: handled={}, enabled_agents={:?}",
        handled_space_again, state.active_agents.enabled_agents
    )
    .expect("write log");

    assert!(
        handled_space_again,
        "Second Space should be handled on agent group row (log: {log_hint})"
    );
    assert!(
        state
            .active_agents
            .enabled_agents
            .iter()
            .all(|a| a.agent.software != AgentSoftware::Claude),
        "Second toggle on Claude group should clear all Claude models (log: {log_hint})"
    );
}

/// Verifies that save_to_scope writes general settings (theme, high-contrast, activity-lines, etc.) to TOML.
#[test]
fn test_save_to_scope_persists_general_options() {
    let (mut log, log_path) = common::create_test_log("save_scope_general");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));

    // Target the Project scope so config_path is under the temp project root
    state.config_scope = ConfigurationScope::Project;

    // Customize general options
    state.general.theme = "test-theme".to_string();
    state.general.high_contrast = true;
    state.general.activity_lines = 5;
    state.general.card_height = 17;
    state.general.word_wrap = false;
    state.general.workspace_terms_menu = false;

    writeln!(log, "Saving settings to project scope").expect("write log");

    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");

    let contents =
        std::fs::read_to_string(&config_path).expect("should be able to read generated config");

    writeln!(log, "Config contents:\n{}", contents).expect("write log");

    assert!(
        contents.contains("[general]"),
        "Config should contain [general] section (log: {log_hint})"
    );
    assert!(
        contents.contains("theme = \"test-theme\""),
        "Config should persist theme (log: {log_hint})"
    );
    assert!(
        contents.contains("high-contrast = true"),
        "Config should persist high-contrast flag (log: {log_hint})"
    );
    assert!(
        contents.contains("activity-lines = 5"),
        "Config should persist activity-lines (log: {log_hint})"
    );
    assert!(
        contents.contains("card-height = 17"),
        "Config should persist card-height (log: {log_hint})"
    );
    assert!(
        contents.contains("word-wrap = false"),
        "Config should persist word-wrap (log: {log_hint})"
    );
    assert!(
        contents.contains("workspace-terms-menu = false"),
        "Config should persist workspace-terms-menu (log: {log_hint})"
    );
}

/// Self-Hosted-Fleet **M8**: saving from the Settings dialog preserves keys it
/// does not own — `[servers.*]` and any other foreign key stay intact.
///
/// The dialog used to rewrite the whole file from its own fields, which erased
/// everything it did not manage (server catalogs written by `ah servers add`,
/// operator-added keys, keys inside `[general]`/`[agent]` it does not surface).
/// The save is now a patch onto the existing document.
#[test]
fn test_settings_dialog_preserves_foreign_keys() {
    let (mut log, log_path) = common::create_test_log("preserve_foreign_keys");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    // Seed an existing config with foreign keys the dialog does not manage:
    // a `[servers.*]` table, a top-level key, and a foreign key *inside* a
    // table the dialog does write (`[general].custom-foreign`).
    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");
    std::fs::create_dir_all(config_path.parent().unwrap()).expect("mkdir .agents");
    std::fs::write(
        &config_path,
        r#"top-level-foreign = "keep-me"

[general]
custom-foreign = "survives"

[servers.prod]
url = "https://prod.example.com"
token = "secret-token"

[servers.staging]
url = "https://staging.example.com"
"#,
    )
    .expect("seed config");

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));
    state.config_scope = ConfigurationScope::Project;
    state.general.theme = "owned-theme".to_string();

    writeln!(log, "Saving over a config with foreign keys").expect("write log");
    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let contents = std::fs::read_to_string(&config_path).expect("should read merged config");
    writeln!(log, "Merged config:\n{contents}").expect("write log");

    // Parse rather than string-match so table ordering is irrelevant.
    let doc: toml::Value = contents.parse().expect("merged config parses");

    // The dialog's own key was written.
    assert_eq!(
        doc.get("general").and_then(|g| g.get("theme")).and_then(|v| v.as_str()),
        Some("owned-theme"),
        "the dialog's own key must be written (log: {log_hint})"
    );

    // Every foreign key survived.
    assert_eq!(
        doc.get("top-level-foreign").and_then(|v| v.as_str()),
        Some("keep-me"),
        "top-level foreign key must survive (log: {log_hint})"
    );
    assert_eq!(
        doc.get("general")
            .and_then(|g| g.get("custom-foreign"))
            .and_then(|v| v.as_str()),
        Some("survives"),
        "foreign key inside [general] must survive (log: {log_hint})"
    );
    let servers = doc.get("servers").expect("[servers.*] must survive");
    assert_eq!(
        servers.get("prod").and_then(|s| s.get("url")).and_then(|v| v.as_str()),
        Some("https://prod.example.com"),
        "[servers.prod] must survive intact (log: {log_hint})"
    );
    assert_eq!(
        servers.get("prod").and_then(|s| s.get("token")).and_then(|v| v.as_str()),
        Some("secret-token"),
        "[servers.prod].token must survive (log: {log_hint})"
    );
    assert_eq!(
        servers.get("staging").and_then(|s| s.get("url")).and_then(|v| v.as_str()),
        Some("https://staging.example.com"),
        "[servers.staging] must survive (log: {log_hint})"
    );
}

/// Verifies that the dialog state stores and returns the provided project root path correctly.
#[test]
fn test_state_has_project_root() {
    let (mut log, log_path) = common::create_test_log("project_root");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let project_root = PathBuf::from("/tmp/test-project");
    let state = SettingsDialogState::new(&settings, Some(project_root.clone()));

    writeln!(log, "Created state with project root").expect("write log");

    assert!(
        state.project_root.is_some(),
        "Should have project root (log: {log_hint})"
    );
    assert_eq!(
        state.project_root.unwrap(),
        project_root,
        "Should match provided root (log: {log_hint})"
    );
}

/// Verifies that the MCP config path is persisted to the TOML file when set in agent settings.
#[test]
fn test_mcp_config_path_persistence() {
    let (mut log, log_path) = common::create_test_log("mcp_config_path");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));

    // Target the Project scope so config_path is under the temp project root
    state.config_scope = ConfigurationScope::Project;

    // Set MCP config path
    state.agent.mcp_config_path =
        Some("/home/user/.config/agent-harbor/mcp-config.json".to_string());

    writeln!(log, "Saving settings with MCP config path").expect("write log");

    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");

    let contents =
        std::fs::read_to_string(&config_path).expect("should be able to read generated config");

    writeln!(log, "Config contents:\n{}", contents).expect("write log");

    assert!(
        contents.contains("[agent]"),
        "Config should contain [agent] section (log: {log_hint})"
    );
    assert!(
        contents.contains("mcp-config-path = \"/home/user/.config/agent-harbor/mcp-config.json\""),
        "Config should persist mcp-config-path (log: {log_hint})"
    );
}

/// Verifies that the RepoUser scope correctly saves config to .agents/config.user.toml under project root.
#[test]
fn test_save_to_scope_repo_user_scope_persists_under_project_root() {
    let (mut log, log_path) = common::create_test_log("save_scope_repo_user");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));

    // Target the RepoUser scope so config_path is under the temp project root
    state.config_scope = ConfigurationScope::RepoUser;

    // Customize general options
    state.general.theme = "repo-user-theme".to_string();
    state.general.high_contrast = false;
    state.general.activity_lines = 4;

    writeln!(log, "Saving settings to repo-user scope").expect("write log");

    state
        .save_to_scope(&settings)
        .expect("save_to_scope should succeed for repo-user scope");

    let config_path = ConfigurationScope::RepoUser
        .config_path(Some(&project_root))
        .expect("config path should resolve");

    let contents =
        std::fs::read_to_string(&config_path).expect("should be able to read generated config");

    writeln!(log, "Repo-user config contents:\n{}", contents).expect("write log");

    assert!(
        contents.contains("[general]"),
        "Repo-user config should contain [general] section (log: {log_hint})"
    );
    assert!(
        contents.contains("theme = \"repo-user-theme\""),
        "Repo-user config should persist theme (log: {log_hint})"
    );
}

/// Verifies that the mcp-config-path key is omitted from TOML when the MCP config path is None.
#[test]
fn test_mcp_config_path_omitted_when_none() {
    let (mut log, log_path) = common::create_test_log("mcp_config_path_none");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));

    // Target the Project scope so config_path is under the temp project root
    state.config_scope = ConfigurationScope::Project;

    // Ensure MCP config path is None
    state.agent.mcp_config_path = None;

    writeln!(log, "Saving settings without MCP config path").expect("write log");

    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");

    let contents =
        std::fs::read_to_string(&config_path).expect("should be able to read generated config");

    writeln!(log, "Config contents:\n{}", contents).expect("write log");

    assert!(
        contents.contains("[agent]"),
        "Config should contain [agent] section (log: {log_hint})"
    );
    assert!(
        !contents.contains("mcp-config-path"),
        "Config should NOT contain mcp-config-path when None (log: {log_hint})"
    );
}

/// Verifies that save_to_scope creates a backup of existing config and uses atomic temp file writes.
#[test]
fn test_save_to_scope_creates_backup_and_uses_temp_file() {
    let (mut log, log_path) = common::create_test_log("save_scope_backup");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));
    state.config_scope = ConfigurationScope::Project;

    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");
    let backup_path = config_path.with_extension("toml.backup");
    let tmp_path = config_path.with_extension("tmp");

    // First save writes initial contents
    state.general.theme = "initial-theme".to_string();
    writeln!(log, "Saving initial settings").expect("write log");
    state.save_to_scope(&settings).expect("initial save_to_scope should succeed");

    let initial_contents =
        std::fs::read_to_string(&config_path).expect("should read initial config");
    assert!(
        initial_contents.contains("theme = \"initial-theme\""),
        "Initial config should contain initial theme (log: {log_hint})"
    );
    assert!(
        !backup_path.exists(),
        "Backup should not exist after first save (log: {log_hint})"
    );

    // Second save should create a backup of the first file and replace it atomically
    state.general.theme = "updated-theme".to_string();
    writeln!(log, "Saving updated settings").expect("write log");
    state.save_to_scope(&settings).expect("second save_to_scope should succeed");

    let updated_contents =
        std::fs::read_to_string(&config_path).expect("should read updated config");
    let backup_contents = std::fs::read_to_string(&backup_path).expect("should read backup config");

    writeln!(log, "Updated config contents:\n{}", updated_contents).expect("write log");
    writeln!(log, "Backup config contents:\n{}", backup_contents).expect("write log");

    assert!(
        updated_contents.contains("theme = \"updated-theme\""),
        "Updated config should contain updated theme (log: {log_hint})"
    );
    assert!(
        backup_contents.contains("theme = \"initial-theme\""),
        "Backup config should contain initial theme (log: {log_hint})"
    );
    assert!(
        !tmp_path.exists(),
        "Temporary .tmp file should not remain after atomic write (log: {log_hint})"
    );
}

/// Verifies that the agent settings tab has exactly 8 navigable fields.
#[test]
fn test_agent_settings_field_count() {
    let (mut log, log_path) = common::create_test_log("agent_field_count");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let state = SettingsDialogState::new(&settings, None);

    writeln!(
        log,
        "Agent settings field count: {}",
        state.agent.field_count
    )
    .expect("write log");

    assert_eq!(
        state.agent.field_count, 9,
        "Agent settings should have 9 fields (sandbox, working_copy, fs_snapshots, output_format, agent_ui_style, allow_network, record_sessions, arena_non_interactive, mcp_config_path) (log: {log_hint})"
    );
}

/// Verifies that save_to_scope fails gracefully when the .agents directory cannot be created (e.g., file exists).
#[test]
fn test_save_to_scope_directory_creation_failure() {
    let (mut log, log_path) = common::create_test_log("save_scope_dir_failure");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root and create a file where the .agents directory should be
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();
    let agents_path = project_root.join(".agents");

    std::fs::write(&agents_path, b"not a directory").expect("create placeholder file");

    let mut state = SettingsDialogState::new(&settings, Some(project_root));
    state.config_scope = ConfigurationScope::Project;

    writeln!(log, "Saving settings with invalid .agents path").expect("write log");

    let result = state.save_to_scope(&settings);

    assert!(
        result.is_err(),
        "save_to_scope should fail when parent directory creation fails (log: {log_hint})"
    );
}

/// Verifies that whitespace-only input for MCP config path is normalized to None.
#[test]
fn test_mcp_config_path_whitespace_handling() {
    let (mut log, log_path) = common::create_test_log("mcp_whitespace");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Navigate to Agent Settings tab
    state.active_tab = SettingsTab::AgentSettings;
    // Select the MCP config path field (index 8)
    state.agent.selected_field = 8;

    // Start editing the MCP config path field
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let enter_event = KeyEvent {
        code: KeyCode::Enter,
        modifiers: KeyModifiers::empty(),
        kind: ratatui::crossterm::event::KeyEventKind::Press,
        state: ratatui::crossterm::event::KeyEventState::empty(),
    };

    // First Enter starts editing
    let handled = state.handle_key_event(&enter_event, &settings);
    assert!(handled, "First Enter key should be handled");
    assert!(
        state.agent.mcp_config_path_editing,
        "Should enter editing mode"
    );

    // Set the buffer to whitespace-only input (regardless of what was initially loaded)
    state.agent.mcp_config_path_buffer = "   \t  \n  ".to_string();

    // Second Enter saves the whitespace
    let handled = state.handle_key_event(&enter_event, &settings);
    assert!(handled, "Second Enter key should be handled");

    writeln!(
        log,
        "MCP config path after saving whitespace: {:?}",
        state.agent.mcp_config_path
    )
    .expect("write log");

    assert_eq!(
        state.agent.mcp_config_path, None,
        "Whitespace-only input should result in None (log: {log_hint})"
    );
    assert!(
        !state.agent.mcp_config_path_editing,
        "Should exit editing mode"
    );
    assert!(
        state.agent.mcp_config_path_buffer.is_empty(),
        "Buffer should be cleared"
    );
    assert!(
        state.has_unsaved_changes,
        "Should mark as having unsaved changes"
    );
}

/// Verifies that save_to_scope returns a PermissionDenied error for the read-only System scope.
#[test]
fn test_save_to_scope_system_scope_permission_denied() {
    let (mut log, log_path) = common::create_test_log("save_scope_system_denied");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    state.config_scope = ConfigurationScope::System;

    writeln!(log, "Attempting to save to System scope").expect("write log");

    let result = state.save_to_scope(&settings);

    assert!(
        result.is_err(),
        "save_to_scope should fail for System scope (log: {log_hint})"
    );

    let err = result.unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::PermissionDenied,
        "System scope should be treated as read-only (log: {log_hint})"
    );
}

/// Verifies that cycle_scope correctly cycles through all configuration scopes in both directions.
#[test]
fn test_cycle_scope_forward_and_backward() {
    let (mut log, log_path) = common::create_test_log("cycle_scope");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    writeln!(log, "Initial scope: {:?}", state.config_scope).expect("write log");

    // Forward cycle: User -> Project -> RepoUser -> System -> User
    assert_eq!(state.config_scope, ConfigurationScope::User);

    state.cycle_scope(true);
    writeln!(log, "After forward 1: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::Project,
        "First forward cycle should move to Project (log: {log_hint})"
    );

    state.cycle_scope(true);
    writeln!(log, "After forward 2: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::RepoUser,
        "Second forward cycle should move to RepoUser (log: {log_hint})"
    );

    state.cycle_scope(true);
    writeln!(log, "After forward 3: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::System,
        "Third forward cycle should move to System (log: {log_hint})"
    );

    state.cycle_scope(true);
    writeln!(log, "After forward 4: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::User,
        "Fourth forward cycle should wrap back to User (log: {log_hint})"
    );

    // Backward cycle: User -> System -> RepoUser -> Project -> User
    state.cycle_scope(false);
    writeln!(log, "After backward 1: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::System,
        "First backward cycle should move to System (log: {log_hint})"
    );

    state.cycle_scope(false);
    writeln!(log, "After backward 2: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::RepoUser,
        "Second backward cycle should move to RepoUser (log: {log_hint})"
    );

    state.cycle_scope(false);
    writeln!(log, "After backward 3: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::Project,
        "Third backward cycle should move to Project (log: {log_hint})"
    );

    state.cycle_scope(false);
    writeln!(log, "After backward 4: {:?}", state.config_scope).expect("write log");
    assert_eq!(
        state.config_scope,
        ConfigurationScope::User,
        "Fourth backward cycle should wrap back to User (log: {log_hint})"
    );
}

/// Verifies that has_unsaved_changes flag is set when modifying general fields or capturing shortcuts.
#[test]
fn test_has_unsaved_changes_flag_on_field_and_shortcut_edits() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("unsaved_changes_flag");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    assert!(
        !state.has_unsaved_changes,
        "New dialog state should start with no unsaved changes (log: {log_hint})"
    );

    // Toggling a general field should mark state as having unsaved changes
    state.active_tab = SettingsTab::General;
    state.general.selected_field = 2; // High contrast toggle
    state.cycle_current_field(true);

    writeln!(
        log,
        "After toggling high_contrast: has_unsaved_changes={}, high_contrast={}",
        state.has_unsaved_changes, state.general.high_contrast
    )
    .expect("write log");

    assert!(
        state.has_unsaved_changes,
        "Toggling a general field should set has_unsaved_changes (log: {log_hint})"
    );

    // Capturing a keyboard shortcut should also mark unsaved changes
    state.active_tab = SettingsTab::KeyboardShortcuts;
    state.keyboard.selected_operation = 0;
    state.has_unsaved_changes = false; // reset flag explicitly

    state.start_shortcut_capture(false);
    let event = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
    let handled = state.capture_key_event(event);

    writeln!(
        log,
        "After capturing shortcut: handled={}, has_unsaved_changes={}, bindings={:?}",
        handled, state.has_unsaved_changes, state.keyboard.modified_bindings
    )
    .expect("write log");

    assert!(
        handled,
        "Shortcut capture should be handled (log: {log_hint})"
    );
    assert!(
        state.has_unsaved_changes,
        "Shortcut capture should set has_unsaved_changes (log: {log_hint})"
    );
}

/// Verifies that MCP config path is correctly loaded from an existing TOML configuration file.
#[test]
fn test_load_mcp_config_path_from_toml() {
    let (mut log, log_path) = common::create_test_log("load_mcp_from_toml");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    // Create a TOML file with MCP config path
    let config_path = project_root.join(".agents").join("config.toml");
    std::fs::create_dir_all(config_path.parent().unwrap()).expect("create config dir");

    let toml_content = r#"[agent]
sandbox-profile = "local"
working-copy-mode = "isolated"
fs-snapshots-provider = "auto"
output-format = "text"
output-flavor = "native"
allow-network = true
record-sessions = true
mcp-config-path = "/home/user/.config/agent-harbor/mcp-config.json"
"#;

    std::fs::write(&config_path, toml_content).expect("write test config");

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));

    // Target the Project scope so it loads from our test config
    state.config_scope = ConfigurationScope::Project;

    // Re-load from settings (which should trigger TOML loading)
    state.load_from_settings(&settings);

    writeln!(
        log,
        "MCP config path after loading: {:?}",
        state.agent.mcp_config_path
    )
    .expect("write log");

    assert_eq!(
        state.agent.mcp_config_path,
        Some("/home/user/.config/agent-harbor/mcp-config.json".to_string()),
        "MCP config path should be loaded from TOML (log: {log_hint})"
    );
}

/// Verifies that MCP config path remains None when the key is absent from the TOML configuration file.
#[test]
fn test_load_mcp_config_path_none_from_toml() {
    let (mut log, log_path) = common::create_test_log("load_mcp_none_from_toml");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    // Create a TOML file without MCP config path
    let config_path = project_root.join(".agents").join("config.toml");
    std::fs::create_dir_all(config_path.parent().unwrap()).expect("create config dir");

    let toml_content = r#"[agent]
sandbox-profile = "local"
working-copy-mode = "isolated"
fs-snapshots-provider = "auto"
output-format = "text"
output-flavor = "native"
allow-network = true
record-sessions = true
"#;

    std::fs::write(&config_path, toml_content).expect("write test config");

    // Create state with Project scope from the start
    let mut state = SettingsDialogState {
        active_tab: SettingsTab::General,
        config_scope: ConfigurationScope::Project, // Set to Project scope first
        scope_selector_focused: false,
        general: GeneralTabState::default(),
        keyboard: KeyboardShortcutsTabState::default(),
        agent: AgentSettingsTabState::default(),
        active_agents: ActiveAgentsTabState::default(),
        extras: ExtensionsTabState::default(),
        teams: Default::default(),
        pending_team_intent: None,
        teams_synced: false,
        extras_synced: false,
        has_unsaved_changes: false,
        project_root: Some(project_root.clone()),
        save_confirmation: None,
        unsaved_pinned: Vec::new(),
    };

    // Load from settings (which should trigger TOML loading from Project scope)
    state.load_from_settings(&settings);

    writeln!(
        log,
        "MCP config path after loading: {:?}",
        state.agent.mcp_config_path
    )
    .expect("write log");

    assert_eq!(
        state.agent.mcp_config_path, None,
        "MCP config path should be None when not present in TOML (log: {log_hint})"
    );
}

/// Verifies that save_to_scope writes all agent settings (sandbox, working-copy, etc.) to the TOML file.
#[test]
fn test_save_to_scope_persists_agent_settings_section() {
    let (mut log, log_path) = common::create_test_log("save_scope_agent");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();

    // Use a temporary project root so we don't touch real user config
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));
    state.config_scope = ConfigurationScope::Project;

    // Customize agent options
    state.agent.sandbox_profile = "remote".to_string();
    state.agent.working_copy_mode = "scratch".to_string();
    state.agent.fs_snapshots_provider = "zfs".to_string();
    // Note: tui_style was discontinued and removed from the dialog
    state.agent.output_format = "json".to_string();
    state.agent.agent_ui_style = "ah".to_string();
    state.agent.allow_network = false;
    state.agent.record_sessions = false;

    writeln!(log, "Saving agent settings to project scope").expect("write log");

    state
        .save_to_scope(&settings)
        .expect("save_to_scope should succeed for agent settings");

    let config_path = ConfigurationScope::Project
        .config_path(Some(&project_root))
        .expect("config path should resolve");

    let contents =
        std::fs::read_to_string(&config_path).expect("should be able to read generated config");

    writeln!(log, "Agent config contents:\n{}", contents).expect("write log");

    assert!(
        contents.contains("[agent]"),
        "Config should contain [agent] section (log: {log_hint})"
    );
    assert!(
        contents.contains("sandbox-profile = \"remote\""),
        "Config should persist sandbox-profile (log: {log_hint})"
    );
    assert!(
        contents.contains("working-copy-mode = \"scratch\""),
        "Config should persist working-copy-mode (log: {log_hint})"
    );
    assert!(
        contents.contains("fs-snapshots-provider = \"zfs\""),
        "Config should persist fs-snapshots-provider (log: {log_hint})"
    );
    // Note: tui_style was discontinued and is no longer persisted
    assert!(
        contents.contains("output-format = \"json\""),
        "Config should persist output-format (log: {log_hint})"
    );
    assert!(
        contents.contains("agent-ui-style = \"ah\""),
        "Config should persist agent-ui-style (log: {log_hint})"
    );
    assert!(
        contents.contains("allow-network = false"),
        "Config should persist allow-network flag (log: {log_hint})"
    );
    assert!(
        contents.contains("record-sessions = false"),
        "Config should persist record-sessions flag (log: {log_hint})"
    );
}

/// Verifies that Tab navigation in agent settings moves through all fields including Config Path.
#[test]
fn test_agent_settings_tab_navigation_to_config_path() {
    let (mut log, log_path) = common::create_test_log("agent_tab_nav_config_path");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Switch to Agent Settings tab
    state.active_tab = SettingsTab::AgentSettings;

    writeln!(
        log,
        "Initial selected field: {}",
        state.agent.selected_field
    )
    .expect("write log");
    assert_eq!(state.agent.selected_field, 0, "Should start at first field");

    // Navigate through all fields in Agent Execution Settings section (fields 0-7)
    for expected_field in 0..8 {
        assert_eq!(
            state.agent.selected_field, expected_field,
            "Should be at field {} (log: {log_hint})",
            expected_field
        );
        state.agent.next_field();
    }

    writeln!(
        log,
        "After navigating through Agent Execution Settings: field {}",
        state.agent.selected_field
    )
    .expect("write log");

    // Should now be at Config Path field (field 8)
    assert_eq!(
        state.agent.selected_field, 8,
        "Should navigate to Config Path field (8) after Agent Execution Settings (log: {log_hint})"
    );

    // Verify we can navigate further (should wrap around)
    state.agent.next_field();
    assert_eq!(
        state.agent.selected_field, 0,
        "Should wrap around to first field (0) after Config Path (log: {log_hint})"
    );
}

/// Verifies that Shift+Tab navigation from Config Path returns through agent execution fields correctly.
#[test]
fn test_agent_settings_reverse_tab_navigation_from_config_path() {
    let (mut log, log_path) = common::create_test_log("agent_reverse_tab_nav_config_path");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Switch to Agent Settings tab and select Config Path field
    state.active_tab = SettingsTab::AgentSettings;
    state.agent.selected_field = 8; // Config Path field

    writeln!(
        log,
        "Starting at Config Path field: {}",
        state.agent.selected_field
    )
    .expect("write log");
    assert_eq!(
        state.agent.selected_field, 8,
        "Should start at Config Path field"
    );

    // Navigate backward (Shift+Tab)
    state.agent.previous_field();
    writeln!(log, "After previous_field: {}", state.agent.selected_field).expect("write log");

    // Should go to last field in Agent Execution Settings (Arena Mode, field 7)
    assert_eq!(
        state.agent.selected_field, 7,
        "Should navigate back to Arena Mode field (7) from Config Path (log: {log_hint})"
    );

    // Verify we can continue navigating backward through Agent Execution Settings
    for expected_field in (0..7).rev() {
        state.agent.previous_field();
        assert_eq!(
            state.agent.selected_field, expected_field,
            "Should navigate to field {} (log: {log_hint})",
            expected_field
        );
    }

    // Should wrap around to Config Path field
    state.agent.previous_field();
    assert_eq!(
        state.agent.selected_field, 8,
        "Should wrap around to Config Path field (8) (log: {log_hint})"
    );
}

/// Verifies that Down arrow navigation moves through all agent fields and then to scope selector.
#[test]
fn test_agent_settings_down_arrow_navigation() {
    let (mut log, log_path) = common::create_test_log("agent_down_arrow_nav");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Switch to Agent Settings tab
    state.active_tab = SettingsTab::AgentSettings;

    writeln!(
        log,
        "Starting down arrow navigation from field: {}",
        state.agent.selected_field
    )
    .expect("write log");

    assert_eq!(state.agent.selected_field, 0, "Should start at first field");
    assert!(
        !state.scope_selector_focused,
        "Scope selector should not be focused initially"
    );

    // Navigate down through all fields using Down arrow (navigate_down method)
    for expected_field in 1..=8 {
        state.navigate_down();
        writeln!(
            log,
            "After navigate_down: field={}, scope_focused={}",
            state.agent.selected_field, state.scope_selector_focused
        )
        .expect("write log");

        assert_eq!(
            state.agent.selected_field, expected_field,
            "Down arrow should move to field {} (log: {log_hint})",
            expected_field
        );
        assert!(
            !state.scope_selector_focused,
            "Scope selector should not be focused when navigating within fields (log: {log_hint})"
        );
    }

    // One more down arrow should move focus to scope selector (not wrap around)
    state.navigate_down();
    writeln!(
        log,
        "After final navigate_down: field={}, scope_focused={}",
        state.agent.selected_field, state.scope_selector_focused
    )
    .expect("write log");

    assert_eq!(
        state.agent.selected_field, 8,
        "Field should remain at last field (8) (log: {log_hint})"
    );
    assert!(
        state.scope_selector_focused,
        "Scope selector should be focused after navigating past last field (log: {log_hint})"
    );
}

/// Verifies that Up arrow navigation moves backward through agent fields without going past the first field.
#[test]
fn test_agent_settings_up_arrow_navigation() {
    let (mut log, log_path) = common::create_test_log("agent_up_arrow_nav");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Switch to Agent Settings tab and start at last field
    state.active_tab = SettingsTab::AgentSettings;
    state.agent.selected_field = 8; // Start at Config Path field

    writeln!(
        log,
        "Starting up arrow navigation from field: {}",
        state.agent.selected_field
    )
    .expect("write log");

    assert_eq!(state.agent.selected_field, 8, "Should start at last field");
    assert!(
        !state.scope_selector_focused,
        "Scope selector should not be focused initially"
    );

    // Navigate up through all fields using Up arrow (navigate_up method)
    for expected_field in (0..8).rev() {
        state.navigate_up();
        writeln!(
            log,
            "After navigate_up: field={}, scope_focused={}",
            state.agent.selected_field, state.scope_selector_focused
        )
        .expect("write log");

        assert_eq!(
            state.agent.selected_field, expected_field,
            "Up arrow should move to field {} (log: {log_hint})",
            expected_field
        );
        assert!(
            !state.scope_selector_focused,
            "Scope selector should not be focused when navigating within fields (log: {log_hint})"
        );
    }

    // One more up arrow should stay at first field (not wrap around or move focus)
    state.navigate_up();
    writeln!(
        log,
        "After final navigate_up: field={}, scope_focused={}",
        state.agent.selected_field, state.scope_selector_focused
    )
    .expect("write log");

    assert_eq!(
        state.agent.selected_field, 0,
        "Field should remain at first field (0) (log: {log_hint})"
    );
    assert!(
        !state.scope_selector_focused,
        "Scope selector should not be focused when at first field (log: {log_hint})"
    );
}

/// Verifies that focus transitions correctly between agent fields and the scope selector.
#[test]
fn test_agent_settings_scope_selector_focus_transitions() {
    let (mut _log, log_path) = common::create_test_log("agent_scope_focus_transitions");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Switch to Agent Settings tab
    state.active_tab = SettingsTab::AgentSettings;

    // Test transition from last field to scope selector
    state.agent.selected_field = 8; // Config Path field
    assert!(
        !state.scope_selector_focused,
        "Scope selector should not be focused"
    );

    state.navigate_down();
    assert!(
        state.scope_selector_focused,
        "Down arrow from last field should focus scope selector (log: {log_hint})"
    );
    assert_eq!(
        state.agent.selected_field, 8,
        "Field should remain at last field when moving to scope selector (log: {log_hint})"
    );

    // Test transition from scope selector back to last field
    state.navigate_up();
    assert!(
        !state.scope_selector_focused,
        "Up arrow from scope selector should move focus back to fields (log: {log_hint})"
    );
    assert_eq!(
        state.agent.selected_field, 8,
        "Should return to last field (8) when moving focus back from scope selector (log: {log_hint})"
    );
}

/// Verifies that agent settings navigation respects field bounds and prevents out-of-range selection.
#[test]
fn test_agent_settings_navigation_bounds_checking() {
    let (mut _log, log_path) = common::create_test_log("agent_navigation_bounds");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Switch to Agent Settings tab
    state.active_tab = SettingsTab::AgentSettings;

    // Test that we can reach every field index from 0 to field_count-1
    for start_field in 0..state.agent.field_count {
        state.agent.selected_field = start_field;
        assert_eq!(
            state.agent.selected_field, start_field,
            "Should be able to set field to {} (log: {log_hint})",
            start_field
        );
    }

    // Test navigation doesn't go out of bounds
    state.agent.selected_field = 0;
    state.navigate_up(); // Try to go up from first field
    assert_eq!(
        state.agent.selected_field, 0,
        "Up arrow from first field should stay at first field (log: {log_hint})"
    );

    state.agent.selected_field = state.agent.field_count - 1; // Last field
    state.navigate_down(); // This should move to scope selector
    assert_eq!(
        state.agent.selected_field,
        state.agent.field_count - 1,
        "Field should stay at last field when moving to scope selector (log: {log_hint})"
    );
    assert!(
        state.scope_selector_focused,
        "Scope selector should be focused after navigating down from last field (log: {log_hint})"
    );
}

/// EX17 — the Extensions default-set editor tab is wired into the SettingsTab cycle,
/// renders the scope picker + enabled set, and its keybindings edit the
/// `extensions.<name>.enabled` / `extensions.<name>.options.<key>` fragment projection.
#[test]
fn verify_tui_extras_settings_tab_in_cycle() {
    use ah_tui::view::HitTestRegistry;
    use ah_tui::view::Theme;
    use ah_tui::view::dialogs::render_settings_dialog;
    use ah_tui::view_model::MouseAction;
    use ah_tui::view_model::extensions_defaults::{
        ExtensionDefaultEntry, ExtensionDefaultsScope, ExtensionEntryState,
        ExtensionsDefaultEditorState,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::collections::BTreeMap;

    let (mut log, log_path) = common::create_test_log("extras_tab_cycle");
    let log_hint = log_path.display().to_string();

    // (1) The Extensions tab is present in the cycle.
    assert!(
        SettingsTab::all().contains(&SettingsTab::Extensions),
        "Extensions tab must be in SettingsTab::all() (log: {log_hint})"
    );
    assert_eq!(SettingsTab::ActiveAgents.next(), SettingsTab::Extensions);
    // Extensions now precedes the Teams tab (OT7); Teams wraps back to General.
    assert_eq!(SettingsTab::Extensions.next(), SettingsTab::Teams);
    assert_eq!(SettingsTab::Teams.next(), SettingsTab::General);
    assert_eq!(
        SettingsTab::Extensions.previous(),
        SettingsTab::ActiveAgents
    );

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);

    // Cycle forward from General to the Extensions tab (General → Kbd → Agent →
    // ActiveAgents → Extensions).
    for _ in 0..4 {
        state.next_tab();
    }
    assert_eq!(
        state.active_tab,
        SettingsTab::Extensions,
        "Four next_tab steps should land on Extensions (log: {log_hint})"
    );

    // Seed the editor with an enabled Extension carrying an option override plus a
    // removed-from-catalog (EX16) disabled entry.
    let mut opts = BTreeMap::new();
    opts.insert("project".to_string(), "storefront".to_string());
    state.extras.editor = ExtensionsDefaultEditorState::new(
        ExtensionDefaultsScope::Org,
        vec![
            ExtensionDefaultEntry {
                name: "figma-wireframing".to_string(),
                title: Some("Figma Wireframing".to_string()),
                state: ExtensionEntryState::Enabled,
                options: opts,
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
            "org-guardrails".to_string(),
        ],
    );

    // (2) Rendering shows the scope picker + the enabled set.
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
    let mut hit_registry: HitTestRegistry<MouseAction> = HitTestRegistry::new();
    let area = ratatui::layout::Rect::new(0, 0, 120, 40);
    terminal
        .draw(|f| {
            render_settings_dialog(f, area, &state, &Theme::default(), &mut hit_registry);
        })
        .expect("render");
    let buffer = terminal.backend().buffer().clone();
    let mut text = String::new();
    for y in 0..40 {
        for x in 0..120 {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    writeln!(log, "rendered extras tab:\n{text}").expect("write log");
    assert!(
        text.contains("Scope:"),
        "Extensions tab must render the scope picker (log: {log_hint})"
    );
    assert!(
        text.contains("Org"),
        "Scope picker must show the Org scope label (log: {log_hint})"
    );
    assert!(
        text.contains("Figma Wireframing"),
        "Extensions tab must render the enabled set (log: {log_hint})"
    );

    // (3a) The scope picker keybinding cycles the scope (Right / l → Team).
    let right = KeyEvent::new(KeyCode::Right, KeyModifiers::empty());
    assert!(state.handle_key_event(&right, &settings));
    assert_eq!(
        state.extras.editor.scope,
        Some(ExtensionDefaultsScope::Team),
        "Right arrow must advance the Extensions scope picker (log: {log_hint})"
    );
    // Return to the Org scope for the projection assertions.
    let left = KeyEvent::new(KeyCode::Left, KeyModifiers::empty());
    assert!(state.handle_key_event(&left, &settings));
    assert_eq!(state.extras.editor.scope, Some(ExtensionDefaultsScope::Org));

    // (3b) Space on the selected enabled Extension records the remove projection …
    state.extras.selected_row = 0;
    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    assert!(state.handle_key_event(&space, &settings));
    assert!(
        state
            .extras
            .pending_removes
            .contains(&"extensions.figma-wireframing.enabled".to_string()),
        "Disabling must clear the extensions.<name>.enabled key (log: {log_hint})"
    );
    assert!(
        !state.extras.is_row_enabled("figma-wireframing"),
        "Row must read as disabled after toggle-off (log: {log_hint})"
    );

    // (3c) … and toggling it back on records the enabled + option projection.
    assert!(state.handle_key_event(&space, &settings));
    assert!(
        state.extras.pending_edits.contains(&(
            "extensions.figma-wireframing.enabled".to_string(),
            "true".to_string()
        )),
        "Re-enabling must write the extensions.<name>.enabled key (log: {log_hint})"
    );
    assert!(
        state.extras.pending_edits.contains(&(
            "extensions.figma-wireframing.options.project".to_string(),
            "storefront".to_string()
        )),
        "Re-enabling must carry the extensions.<name>.options.<key> override (log: {log_hint})"
    );
    assert!(
        state.has_unsaved_changes,
        "Toggling an Extension must mark unsaved changes (log: {log_hint})"
    );
}

// ---------------------------------------------------------------------------
// OT7 — the commercial team-management tab
// ---------------------------------------------------------------------------

use ah_rest_client::team::{Team, TeamMember};
use ah_tui::view_model::team_management::{
    TEAM_UNAVAILABLE_NOTICE, TeamApi, TeamApiError, TeamIntent, TeamsTabState, perform_team_intent,
    teams_refresh,
};
use std::sync::{Arc, Mutex};

fn ot7_team(id: &str, name: &str, count: i64) -> Team {
    Team {
        id: id.to_string(),
        name: name.to_string(),
        slug: name.to_lowercase().replace(' ', "-"),
        status: "active".to_string(),
        member_count: count,
    }
}

fn ot7_member(user: &str, role: &str) -> TeamMember {
    TeamMember {
        user_id: user.to_string(),
        email: format!("{user}@example.com"),
        name: Some(format!("User {user}")),
        role: role.to_string(),
    }
}

/// A fake [`TeamApi`] serving a scripted in-memory org and recording calls, so
/// the team tab is exercised without a live commercial platform. When
/// `unavailable` is set every call reports the admin-gated surface as
/// unavailable (403/404/501 → `TeamApiError::Unavailable`), driving the notice.
#[derive(Default, Clone)]
struct FakeTeamApi {
    teams: Arc<Mutex<Vec<Team>>>,
    members: Arc<Mutex<Vec<TeamMember>>>,
    calls: Arc<Mutex<Vec<String>>>,
    unavailable: bool,
}

#[async_trait::async_trait]
impl TeamApi for FakeTeamApi {
    async fn list_teams(&self, _org: &str) -> Result<Vec<Team>, TeamApiError> {
        self.calls.lock().unwrap().push("list_teams".to_string());
        if self.unavailable {
            return Err(TeamApiError::Unavailable("gated".to_string()));
        }
        Ok(self.teams.lock().unwrap().clone())
    }
    async fn create_team(&self, _org: &str, name: &str) -> Result<Team, TeamApiError> {
        self.calls.lock().unwrap().push(format!("create_team:{name}"));
        if self.unavailable {
            return Err(TeamApiError::Unavailable("gated".to_string()));
        }
        let t = ot7_team(&format!("team-{name}"), name, 0);
        self.teams.lock().unwrap().push(t.clone());
        Ok(t)
    }
    async fn rename_team(&self, _org: &str, team: &str, name: &str) -> Result<Team, TeamApiError> {
        self.calls.lock().unwrap().push(format!("rename_team:{team}:{name}"));
        let mut teams = self.teams.lock().unwrap();
        if let Some(t) = teams.iter_mut().find(|t| t.id == team) {
            t.name = name.to_string();
            return Ok(t.clone());
        }
        Err(TeamApiError::Other("no such team".to_string()))
    }
    async fn delete_team(&self, _org: &str, team: &str) -> Result<(), TeamApiError> {
        self.calls.lock().unwrap().push(format!("delete_team:{team}"));
        self.teams.lock().unwrap().retain(|t| t.id != team);
        Ok(())
    }
    async fn list_team_members(
        &self,
        _org: &str,
        team: &str,
    ) -> Result<Vec<TeamMember>, TeamApiError> {
        self.calls.lock().unwrap().push(format!("list_team_members:{team}"));
        if self.unavailable {
            return Err(TeamApiError::Unavailable("gated".to_string()));
        }
        Ok(self.members.lock().unwrap().clone())
    }
    async fn add_team_member(
        &self,
        _org: &str,
        team: &str,
        user_id: &str,
        role: Option<&str>,
    ) -> Result<TeamMember, TeamApiError> {
        self.calls.lock().unwrap().push(format!("add_team_member:{team}:{user_id}"));
        let m = ot7_member(user_id, role.unwrap_or("member"));
        self.members.lock().unwrap().push(m.clone());
        Ok(m)
    }
    async fn change_team_member_role(
        &self,
        _org: &str,
        team: &str,
        user: &str,
        role: &str,
    ) -> Result<TeamMember, TeamApiError> {
        self.calls.lock().unwrap().push(format!("change_role:{team}:{user}:{role}"));
        let mut members = self.members.lock().unwrap();
        if let Some(m) = members.iter_mut().find(|m| m.user_id == user) {
            m.role = role.to_string();
            return Ok(m.clone());
        }
        Err(TeamApiError::Other("no such member".to_string()))
    }
    async fn remove_team_member(
        &self,
        _org: &str,
        team: &str,
        user: &str,
    ) -> Result<(), TeamApiError> {
        self.calls.lock().unwrap().push(format!("remove_member:{team}:{user}"));
        self.members.lock().unwrap().retain(|m| m.user_id != user);
        Ok(())
    }
}

/// Render the settings dialog on the Teams tab and return its text buffer.
fn render_teams_tab_text(state: &SettingsDialogState) -> String {
    use ah_tui::view::HitTestRegistry;
    use ah_tui::view::Theme;
    use ah_tui::view::dialogs::render_settings_dialog;
    use ah_tui::view_model::MouseAction;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    let mut terminal = Terminal::new(TestBackend::new(120, 40)).expect("terminal");
    let mut hit_registry: HitTestRegistry<MouseAction> = HitTestRegistry::new();
    let area = ratatui::layout::Rect::new(0, 0, 120, 40);
    terminal
        .draw(|f| {
            render_settings_dialog(f, area, state, &Theme::default(), &mut hit_registry);
        })
        .expect("render");
    let buffer = terminal.backend().buffer().clone();
    let mut text = String::new();
    for y in 0..40 {
        for x in 0..120 {
            text.push_str(buffer[(x, y)].symbol());
        }
        text.push('\n');
    }
    text
}

/// OT7 — the commercial team-management tab lists teams from a fake team API,
/// expands a team into its member roster, performs admin actions (create team /
/// change member role) that invoke the right API call and refresh the model, and
/// degrades to a concise notice when the admin-gated endpoints are unavailable.
#[tokio::test]
async fn verify_tui_team_tab_lists_and_edits() {
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("team_tab_lists_and_edits");
    let log_hint = log_path.display().to_string();

    // (0) The Teams tab is wired into the cycle.
    assert!(
        SettingsTab::all().contains(&SettingsTab::Teams),
        "Teams tab must be in SettingsTab::all() (log: {log_hint})"
    );

    // A fake org with one team + a two-member roster.
    let api = FakeTeamApi::default();
    api.teams.lock().unwrap().push(ot7_team("t-platform", "Platform", 2));
    api.members.lock().unwrap().push(ot7_member("u1", "team_admin"));
    api.members.lock().unwrap().push(ot7_member("u2", "member"));

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);
    state.active_tab = SettingsTab::Teams;
    state.teams = TeamsTabState::new(Some("org1".to_string()));

    // (1) Refresh loads the team list.
    teams_refresh(&mut state.teams, &api).await;
    assert_eq!(
        state.teams.teams.len(),
        1,
        "one team should load (log: {log_hint})"
    );
    assert!(
        !state.teams.is_gated(),
        "should not be gated (log: {log_hint})"
    );

    let text = render_teams_tab_text(&state);
    writeln!(log, "rendered team list:\n{text}").expect("write log");
    assert!(
        text.contains("Team Management"),
        "Teams tab must render its header (log: {log_hint})"
    );
    assert!(
        text.contains("Platform"),
        "Teams tab must render the team name (log: {log_hint})"
    );
    assert!(
        text.contains("2 members"),
        "Teams tab must render the member count (log: {log_hint})"
    );

    // (2) Enter expands the selected team → the roster loads and renders.
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    assert!(state.handle_key_event(&enter, &settings));
    let intent = state.take_pending_team_intent().expect("expand intent");
    assert_eq!(
        intent,
        TeamIntent::Expand("t-platform".to_string()),
        "Enter must request expanding the selected team (log: {log_hint})"
    );
    perform_team_intent(&mut state.teams, &api, intent).await;
    assert_eq!(
        state.teams.members.len(),
        2,
        "roster should load for the expanded team (log: {log_hint})"
    );

    let text = render_teams_tab_text(&state);
    writeln!(log, "rendered roster:\n{text}").expect("write log");
    assert!(
        text.contains("u1@example.com"),
        "expanded roster must render member emails (log: {log_hint})"
    );
    assert!(
        text.contains("team_admin"),
        "expanded roster must render member roles (log: {log_hint})"
    );

    // (3) Admin action: create a team. Press 'c', type a name, Enter.
    let c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::empty());
    assert!(state.handle_key_event(&c, &settings));
    assert!(
        state.teams.input.is_some(),
        "'c' must open the create-team prompt (log: {log_hint})"
    );
    for ch in "payments".chars() {
        let k = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty());
        assert!(state.handle_key_event(&k, &settings));
    }
    assert!(state.handle_key_event(&enter, &settings));
    let intent = state.take_pending_team_intent().expect("create intent");
    assert_eq!(
        intent,
        TeamIntent::CreateTeam("payments".to_string()),
        "Enter must submit the typed team name (log: {log_hint})"
    );
    perform_team_intent(&mut state.teams, &api, intent).await;

    // The create call went to the API and the model refreshed with the new team.
    assert!(
        api.calls.lock().unwrap().iter().any(|c| c == "create_team:payments"),
        "create action must invoke create_team (log: {log_hint})"
    );
    assert!(
        state.teams.teams.iter().any(|t| t.name == "payments"),
        "the team list must refresh to include the new team (log: {log_hint})"
    );

    // (4) Admin action: cycle the selected member's role (team_admin → member).
    // The first member (u1) is selected by default.
    let r = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::empty());
    assert!(state.handle_key_event(&r, &settings));
    let intent = state.take_pending_team_intent().expect("role intent");
    assert_eq!(
        intent,
        TeamIntent::ChangeRole {
            team: "t-platform".to_string(),
            user: "u1".to_string(),
            role: "member".to_string(),
        },
        "'r' must cycle the selected member's role team_admin → member (log: {log_hint})"
    );
    perform_team_intent(&mut state.teams, &api, intent).await;
    assert!(
        api.calls
            .lock()
            .unwrap()
            .iter()
            .any(|c| c == "change_role:t-platform:u1:member"),
        "role change must invoke change_team_member_role (log: {log_hint})"
    );
    // The refreshed roster reflects the new role.
    assert!(
        state.teams.members.iter().any(|m| m.user_id == "u1" && m.role == "member"),
        "the roster must refresh to reflect the changed role (log: {log_hint})"
    );

    // (5) Graceful gating: an unavailable (admin-gated) API renders the notice.
    let gated_api = FakeTeamApi {
        unavailable: true,
        ..Default::default()
    };
    let mut gated = SettingsDialogState::new(&settings, None);
    gated.active_tab = SettingsTab::Teams;
    gated.teams = TeamsTabState::new(Some("org1".to_string()));
    teams_refresh(&mut gated.teams, &gated_api).await;
    assert!(
        gated.teams.is_gated(),
        "an Unavailable response must gate the tab (log: {log_hint})"
    );
    assert_eq!(gated.teams.notice.as_deref(), Some(TEAM_UNAVAILABLE_NOTICE));
    let text = render_teams_tab_text(&gated);
    writeln!(log, "rendered gated notice:\n{text}").expect("write log");
    assert!(
        text.contains("commercial deployment"),
        "gated Teams tab must render the unavailable notice (log: {log_hint})"
    );
}

/// OT7 — the **live dashboard loop** drives the Teams tab through the `TeamApi`
/// seam. This exercises `dashboard_loop::drive_teams_tab_dialog` — the exact
/// function `run_dashboard` calls after each key event / on tick — with an
/// injected fake `TeamApi`, proving that: (1) entering the tab lists teams via
/// the seam, (2) a keybinding-produced `TeamIntent` is drained and performed by
/// the loop (the fake receives the call) and the model refreshes, and (3) with
/// no live team context the loop degrades to the gated notice instead of
/// crashing. Driving the same path through `run_dashboard` needs a PTY (see
/// `dashboard_integration_tests`, which does deliver real keystrokes); this is the
/// smallest real assertion that the intent reaches the seam through the loop.
#[tokio::test]
async fn verify_dashboard_drives_team_intent() {
    use ah_tui::dashboard_loop::{TeamContext, drive_teams_tab_dialog};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("dashboard_drives_team_intent");
    let log_hint = log_path.display().to_string();

    // A fake org served by the injected `TeamApi` seam (no live platform).
    let fake = FakeTeamApi::default();
    fake.teams.lock().unwrap().push(ot7_team("t-platform", "Platform", 2));
    let ctx = TeamContext {
        api: Arc::new(fake.clone()),
        org: "org1".to_string(),
    };

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);
    state.active_tab = SettingsTab::Teams;

    // (1) The loop's first pass over the Teams tab lists teams via the seam.
    let changed = drive_teams_tab_dialog(&mut state, Some(&ctx)).await;
    assert!(
        changed,
        "loop's initial Teams-tab sync must report a change (log: {log_hint})"
    );
    assert!(
        fake.calls.lock().unwrap().iter().any(|c| c == "list_teams"),
        "loop must list teams through the TeamApi seam (log: {log_hint})"
    );
    assert_eq!(
        state.teams.teams.len(),
        1,
        "loop must populate the team list from the seam (log: {log_hint})"
    );
    assert_eq!(
        state.teams.org.as_deref(),
        Some("org1"),
        "loop must scope the tab to the acting org (log: {log_hint})"
    );
    assert!(
        !state.teams.is_gated(),
        "a live team context must not gate the tab (log: {log_hint})"
    );
    assert!(
        state.teams_synced,
        "loop must mark the tab synced after the first load (log: {log_hint})"
    );

    // (2) A keybinding produces a create-team intent (the dialog-level key path,
    // as the ViewModel routes Teams keys to `handle_teams_tab_key`). The loop's
    // next pass drains that pending intent and performs it via the seam.
    let c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::empty());
    assert!(state.handle_key_event(&c, &settings));
    for ch in "payments".chars() {
        let k = KeyEvent::new(KeyCode::Char(ch), KeyModifiers::empty());
        assert!(state.handle_key_event(&k, &settings));
    }
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::empty());
    assert!(state.handle_key_event(&enter, &settings));
    assert!(
        state.pending_team_intent.is_some(),
        "the create-team keybinding must stage a pending TeamIntent (log: {log_hint})"
    );

    let changed = drive_teams_tab_dialog(&mut state, Some(&ctx)).await;
    assert!(
        changed,
        "loop must report a change after performing the intent (log: {log_hint})"
    );
    assert!(
        state.pending_team_intent.is_none(),
        "loop must drain the pending TeamIntent (log: {log_hint})"
    );
    assert!(
        fake.calls.lock().unwrap().iter().any(|c| c == "create_team:payments"),
        "loop must perform the create action through the seam (log: {log_hint})"
    );
    assert!(
        state.teams.teams.iter().any(|t| t.name == "payments"),
        "loop must refresh the team list after the action (log: {log_hint})"
    );
    writeln!(
        log,
        "calls after loop drive: {:?}",
        fake.calls.lock().unwrap()
    )
    .expect("write log");

    // (3) No live team context → the loop degrades to the gated notice.
    let mut gated = SettingsDialogState::new(&settings, None);
    gated.active_tab = SettingsTab::Teams;
    let changed = drive_teams_tab_dialog(&mut gated, None).await;
    assert!(
        changed,
        "loop must report a change when gating the tab (log: {log_hint})"
    );
    assert!(
        gated.teams.is_gated(),
        "no team context must gate the tab, not crash (log: {log_hint})"
    );
    assert_eq!(gated.teams.notice.as_deref(), Some(TEAM_UNAVAILABLE_NOTICE));
}

// ---------------------------------------------------------------------------
// EX17 — the Extensions defaults tab wired into the live dashboard loop
// ---------------------------------------------------------------------------

use ah_rest_api_contract::{
    ExtensionDefaultsResponse, ExtensionEnablementEntry, ExtensionEnablementState,
    ExtensionsWithEntry,
};
use ah_tui::view_model::extensions_defaults::{
    EXTRAS_UNAVAILABLE_NOTICE, ExtensionDefaultsScope, ExtensionsApi, ExtensionsApiError,
};

/// Build an enabled REST Extensions entry (with optional per-scope option overrides).
fn ex17_entry(
    name: &str,
    options: Option<std::collections::BTreeMap<String, String>>,
) -> ExtensionEnablementEntry {
    ExtensionEnablementEntry {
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

/// A fake [`ExtensionsApi`] serving a scripted in-memory scope and recording the
/// add/remove edit set the tab PUTs, so the Extensions tab is exercised through the
/// loop's drive function without a live server. `unavailable` reports the surface
/// as gated, driving the notice.
#[derive(Default, Clone)]
struct FakeExtensionsApi {
    enabled: Arc<Mutex<Vec<ExtensionEnablementEntry>>>,
    calls: Arc<Mutex<Vec<String>>>,
    last_add: Arc<Mutex<Vec<ExtensionsWithEntry>>>,
    last_remove: Arc<Mutex<Vec<String>>>,
    unavailable: bool,
}

impl FakeExtensionsApi {
    fn response(&self, scope: ExtensionDefaultsScope) -> ExtensionDefaultsResponse {
        // Snapshot under a single lock: locking `self.enabled` twice in one struct
        // literal would hold the first guard across the second lock (temporaries
        // live to end of statement) and deadlock the non-reentrant mutex.
        let enabled = self.enabled.lock().unwrap().clone();
        ExtensionDefaultsResponse {
            scope: scope.to_rest(),
            workspace_id: None,
            repo_id: None,
            enabled: enabled.clone(),
            effective: Some(enabled),
        }
    }
}

#[async_trait::async_trait]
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
                    enabled.push(ex17_entry(&a.name, a.options.clone()));
                }
            }
        }
        Ok(self.response(scope))
    }
}

/// EX17 — the **live dashboard loop** drives the Extensions tab through the `ExtensionsApi`
/// seam. This exercises `dashboard_loop::drive_extras_tab_dialog` — the exact
/// function `run_dashboard` calls after each key event / on tick — with an injected
/// fake `ExtensionsApi`, proving that: (1) entering the tab loads the per-scope defaults
/// via the seam, (2) keybinding-produced fragment edits (a toggle-off + an option
/// override) are drained and PUT by the loop (the fake receives the add/remove set)
/// and the model reloads, and (3) with no live context the loop degrades to the
/// gated notice instead of crashing. Mirrors `verify_dashboard_drives_team_intent`.
#[tokio::test]
async fn verify_dashboard_drives_extras_intent() {
    use ah_tui::dashboard_loop::{ExtensionsContext, drive_extras_tab_dialog};
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    let (mut log, log_path) = common::create_test_log("dashboard_drives_extras_intent");
    let log_hint = log_path.display().to_string();

    // (0) The Extensions tab is wired into the cycle.
    assert!(
        SettingsTab::all().contains(&SettingsTab::Extensions),
        "Extensions tab must be in SettingsTab::all() (log: {log_hint})"
    );

    // A fake scope served by the injected `ExtensionsApi` seam (no live server).
    let fake = FakeExtensionsApi::default();
    fake.enabled.lock().unwrap().push(ex17_entry("figma-wireframing", None));
    fake.enabled.lock().unwrap().push(ex17_entry("repo-stats", None));
    let ctx = ExtensionsContext {
        api: Arc::new(fake.clone()),
        org: "org1".to_string(),
    };

    let settings = create_test_settings();
    let mut state = SettingsDialogState::new(&settings, None);
    state.active_tab = SettingsTab::Extensions;

    // (1) The loop's first pass over the Extensions tab loads the defaults via the seam.
    let changed = drive_extras_tab_dialog(&mut state, Some(&ctx)).await;
    assert!(
        changed,
        "loop's initial Extensions-tab sync must report a change (log: {log_hint})"
    );
    assert!(
        fake.calls.lock().unwrap().iter().any(|c| c == "get"),
        "loop must load Extensions defaults through the seam (log: {log_hint})"
    );
    assert_eq!(
        state.extras.editor.entries.len(),
        2,
        "loop must populate the enabled set from the seam (log: {log_hint})"
    );
    assert!(
        !state.extras.is_gated(),
        "a live Extensions context must not gate the tab (log: {log_hint})"
    );
    assert!(
        state.extras_synced,
        "loop must mark the tab synced after the first load (log: {log_hint})"
    );

    // (2) Keybindings accumulate the fragment projection: move to `repo-stats` and
    // toggle it OFF (Space), then set a per-scope option override on the selected
    // `figma-wireframing` row. The loop's next pass drains + PUTs both.
    let down = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    assert!(state.handle_key_event(&down, &settings));
    assert_eq!(
        state.extras.selected_row, 1,
        "Down must move the row cursor to repo-stats (log: {log_hint})"
    );
    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    assert!(state.handle_key_event(&space, &settings));
    assert!(
        !state.extras.is_row_enabled("repo-stats"),
        "Space must toggle repo-stats off (log: {log_hint})"
    );

    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::empty());
    assert!(state.handle_key_event(&up, &settings));
    assert_eq!(
        state.extras.selected_row, 0,
        "Up must move the row cursor back to figma-wireframing (log: {log_hint})"
    );
    // Set an option override on the selected figma row (records the
    // `extensions.<name>.options.<key>` fragment edit).
    assert!(state.extras.set_selected_option("project", "storefront"));
    assert!(
        state.extras.has_pending(),
        "the keybinding edits must be pending before the loop persists them (log: {log_hint})"
    );

    let changed = drive_extras_tab_dialog(&mut state, Some(&ctx)).await;
    assert!(
        changed,
        "loop must report a change after persisting the edits (log: {log_hint})"
    );
    assert!(
        !state.extras.has_pending(),
        "loop must drain the pending Extensions edits (log: {log_hint})"
    );
    assert!(
        fake.calls.lock().unwrap().iter().any(|c| c == "set"),
        "loop must PUT the Extensions edits through the seam (log: {log_hint})"
    );

    // The PUT carried the add entry WITH the option override …
    let add = fake.last_add.lock().unwrap().clone();
    let figma = add.iter().find(|e| e.name == "figma-wireframing").unwrap_or_else(|| {
        panic!("PUT must add/update figma-wireframing (log: {log_hint})");
    });
    assert_eq!(
        figma.options.as_ref().and_then(|o| o.get("project")).map(String::as_str),
        Some("storefront"),
        "the add entry must carry the option override (log: {log_hint})"
    );
    // … and the remove of the toggled-off Extension.
    assert!(
        fake.last_remove.lock().unwrap().contains(&"repo-stats".to_string()),
        "the PUT must remove the toggled-off Extension (log: {log_hint})"
    );

    // The model reloaded from the seam: repo-stats is gone, figma keeps the option.
    assert!(
        state.extras.editor.entries.iter().all(|e| e.name != "repo-stats"),
        "loop must reload the enabled set after the PUT (log: {log_hint})"
    );
    let reloaded_figma = state
        .extras
        .editor
        .entries
        .iter()
        .find(|e| e.name == "figma-wireframing")
        .expect("figma still enabled after reload");
    assert_eq!(
        reloaded_figma.options.get("project").map(String::as_str),
        Some("storefront"),
        "the reloaded entry must reflect the persisted option (log: {log_hint})"
    );
    writeln!(
        log,
        "calls after loop drive: {:?}",
        fake.calls.lock().unwrap()
    )
    .expect("write log");

    // (3) No live Extensions context → the loop degrades to the gated notice.
    let mut gated = SettingsDialogState::new(&settings, None);
    gated.active_tab = SettingsTab::Extensions;
    let changed = drive_extras_tab_dialog(&mut gated, None).await;
    assert!(
        changed,
        "loop must report a change when gating the tab (log: {log_hint})"
    );
    assert!(
        gated.extras.is_gated(),
        "no Extensions context must gate the tab, not crash (log: {log_hint})"
    );
    assert_eq!(
        gated.extras.notice.as_deref(),
        Some(EXTRAS_UNAVAILABLE_NOTICE)
    );
}

/// Regression: saving the Settings Dialog over a dotfiles-managed symlink must
/// update the link's target and keep the link (it used to `rename` a temp file
/// over the link, replacing it with a regular file).
#[cfg(unix)]
#[test]
fn test_save_to_scope_writes_through_symlinked_config() {
    let (mut log, _log_path) = common::create_test_log("save_scope_symlink");
    let settings = create_test_settings();
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().join("project");
    let dotfiles = temp_dir.path().join("dotfiles");
    std::fs::create_dir_all(project_root.join(".agents")).expect("mkdir .agents");
    std::fs::create_dir_all(&dotfiles).expect("mkdir dotfiles");
    let source = dotfiles.join("config.toml");
    std::fs::write(&source, "# managed by dotfiles\n").expect("seed source");
    let link = project_root.join(".agents").join("config.toml");
    std::os::unix::fs::symlink(&source, &link).expect("symlink");

    let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));
    state.config_scope = ConfigurationScope::Project;
    state.general.theme = "symlink-theme".to_string();
    state.save_to_scope(&settings).expect("save_to_scope should succeed");

    let link_meta = std::fs::symlink_metadata(&link).expect("link metadata");
    writeln!(
        log,
        "link is symlink: {}",
        link_meta.file_type().is_symlink()
    )
    .expect("log");
    assert!(
        link_meta.file_type().is_symlink(),
        "the settings dialog replaced the symlink with a regular file"
    );
    let contents = std::fs::read_to_string(&source).expect("read source");
    writeln!(log, "source contents:\n{contents}").expect("log");
    assert!(
        contents.contains("symlink-theme"),
        "the link target must be updated"
    );
}

/// Self-Hosted-Fleet M9: a Settings save at the Project and RepoUser scopes
/// (not only User) is a format-preserving patch committed through the
/// compare-and-swap writer. Comments and foreign keys survive, and an edit an
/// editor makes inside the race window is kept and the dialog's keys
/// re-applied on top of it.
#[test]
fn test_settings_dialog_save_keeps_comments_and_a_concurrent_edit() {
    let (mut log, log_path) = common::create_test_log("save_keeps_comments_concurrent_edit");
    let log_hint = log_path.display().to_string();
    let settings = create_test_settings();
    let temp_dir = tempdir().expect("create temp dir");
    let project_root = temp_dir.path().to_path_buf();

    for scope in [ConfigurationScope::Project, ConfigurationScope::RepoUser] {
        let config_path =
            scope.config_path(Some(&project_root)).expect("config path should resolve");
        std::fs::create_dir_all(config_path.parent().unwrap()).expect("mkdir .agents");
        std::fs::write(
            &config_path,
            "# project settings\ntop-level-foreign = \"keep-me\" # trailing\n\n\
             [general]\n# my own key\ncustom-foreign = \"survives\"\n",
        )
        .expect("seed config");

        let mut state = SettingsDialogState::new(&settings, Some(project_root.clone()));
        state.config_scope = scope;
        state.general.theme = "owned-theme".to_string();
        config_core::writer::test_hooks::with_external_edit_before_publish(
            |target| {
                let mut text = std::fs::read_to_string(target).unwrap();
                text.push_str("\n# from an editor\n[editor]\ntheirs = true\n");
                std::fs::write(target, text).unwrap();
            },
            || state.save_to_scope(&settings),
        )
        .expect("save_to_scope should succeed");

        let contents = std::fs::read_to_string(&config_path).expect("read saved config");
        writeln!(log, "{scope:?}:\n{contents}").expect("write log");
        for kept in [
            "# project settings",
            "top-level-foreign = \"keep-me\" # trailing",
            "# my own key",
            "custom-foreign = \"survives\"",
            "# from an editor",
            "theirs = true",
        ] {
            assert!(
                contents.contains(kept),
                "{scope:?} save lost `{kept}` (log: {log_hint})"
            );
        }
        let doc: toml::Value = contents.parse().expect("saved config parses");
        assert_eq!(
            doc.get("general").and_then(|g| g.get("theme")).and_then(|v| v.as_str()),
            Some("owned-theme"),
            "{scope:?}: the dialog's own key is written (log: {log_hint})"
        );
    }
}
