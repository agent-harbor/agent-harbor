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

use ah_tui::settings::{FontStyle, SelectionDialogStyle, Settings};
use ah_tui::view_model::settings_dialog::{ConfigurationScope, SettingsDialogState, SettingsTab};
use std::io::Write;
use std::path::PathBuf;
use tempfile::tempdir;

/// Helper to create a default settings object for testing
fn create_test_settings() -> Settings {
    Settings::default()
}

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

    // Wrap around to first tab
    state.next_tab();
    writeln!(log, "After next_tab (wrap): {:?}", state.active_tab).expect("write log");
    assert_eq!(
        state.active_tab,
        SettingsTab::General,
        "Should wrap to General tab (log: {log_hint})"
    );
}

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
        SettingsTab::ActiveAgents,
        "Should wrap to ActiveAgents tab (log: {log_hint})"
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

#[test]
fn test_config_path_resolution_user() {
    let (mut log, log_path) = common::create_test_log("config_path_user");
    let log_hint = log_path.display().to_string();

    let scope = ConfigurationScope::User;
    let path = scope.config_path(None);

    writeln!(log, "User config path: {:?}", path).expect("write log");

    assert!(
        path.is_some(),
        "User config path should resolve (log: {log_hint})"
    );
    let path = path.unwrap();
    assert!(
        path.to_string_lossy().contains(".config/agent-harbor"),
        "Should be in .config/agent-harbor (log: {log_hint})"
    );
    assert!(
        path.to_string_lossy().ends_with("config.toml"),
        "Should end with config.toml (log: {log_hint})"
    );
}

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

#[test]
fn test_tab_enum_helpers() {
    let (mut log, _log_path) = common::create_test_log("tab_enum");

    writeln!(log, "Testing tab enum helpers").expect("write log");

    let tab = SettingsTab::General;
    assert_eq!(tab.display_name(), "General");
    assert_eq!(tab.next(), SettingsTab::KeyboardShortcuts);
    assert_eq!(tab.previous(), SettingsTab::ActiveAgents);

    let tab = SettingsTab::KeyboardShortcuts;
    assert_eq!(tab.display_name(), "Keyboard Shortcuts");
    assert_eq!(tab.next(), SettingsTab::AgentSettings);
    assert_eq!(tab.previous(), SettingsTab::General);
}

#[test]
fn test_load_from_settings() {
    let (mut log, log_path) = common::create_test_log("load_settings");
    let log_hint = log_path.display().to_string();

    let settings = create_test_settings();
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
}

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
}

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
}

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
