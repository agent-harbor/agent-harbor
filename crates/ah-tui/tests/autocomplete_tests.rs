// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Autocomplete-specific ViewModel tests ensuring keyboard navigation, ghost text,
//! and input interactions.

mod common;

use ah_tui::settings::{KeyboardOperation, Settings};
use ah_tui::view_model::autocomplete::{LocalAutocompleteBackend, MenuContext, Trigger};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, MouseAction, ViewModel};

/// Helper to get a mutable reference to the `LocalAutocompleteBackend` from an
/// `InlineAutocomplete` instance, panicking if the backend is not a local one.
fn local_backend(
    autocomplete: &mut ah_tui::view_model::autocomplete::InlineAutocomplete,
) -> &mut LocalAutocompleteBackend {
    autocomplete
        .backend_mut()
        .as_any_mut()
        .downcast_mut::<LocalAutocompleteBackend>()
        .expect("test uses local backend")
}
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::io::Write;
use tempfile::TempDir;

struct PathFixture {
    _tmp: TempDir,
    root: std::path::PathBuf,
}

impl PathFixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path().to_path_buf();

        std::fs::create_dir(root.join("test-dir")).expect("create test-dir");
        std::fs::write(root.join("test-file"), b"").expect("create test-file");
        std::fs::write(root.join("test-another"), b"").expect("create test-another");
        std::fs::write(root.join(".hidden-file"), b"").expect("create hidden file");

        std::fs::write(root.join("test-dir").join("child"), b"").expect("create nested child");

        Self { _tmp: tmp, root }
    }

    fn typed_prefix(&self, suffix: &str) -> String {
        // We type absolute paths to exercise the `/` provider.
        format!("{}/{}", self.root.display(), suffix.trim_start_matches('/'))
    }
}

async fn prepare_autocomplete(vm: &mut ViewModel, trigger_char: char, query: &str) {
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description = tui_textarea::TextArea::default();

    // For testing, populate the cache synchronously (only needed for '@').
    {
        let local = local_backend(&mut vm.autocomplete);
        let mut cache_state = local.cache_state.lock().unwrap();
        if trigger_char == '@' {
            let files = vec!["src/main.rs".to_string(), "Cargo.toml".to_string()];
            cache_state.files_index = Some(std::sync::Arc::new(
                ah_tui::view_model::autocomplete::WorkspaceIndex::build_for_test(files),
            ));
            cache_state.files_refresh_in_progress = false;
            cache_state.files_last_update = Some(std::time::Instant::now());
        }
    }

    // Input the trigger character and query
    let text = format!("{}{}", trigger_char, query);
    for ch in text.chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    // Wait for autocomplete to populate (in real usage this would be async)
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
}

async fn prepare_path_autocomplete(vm: &mut ViewModel, _fixture: &PathFixture, typed: &str) {
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description = tui_textarea::TextArea::default();

    for ch in typed.chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
}

async fn prepare_command_palette(vm: &mut ViewModel, commands: Vec<String>, query: &str) {
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description = tui_textarea::TextArea::default();

    vm.autocomplete.set_path_commands_for_test(commands);
    vm.autocomplete.set_shell_commands_for_test(Vec::new());

    {
        let local = local_backend(&mut vm.autocomplete);
        let mut state = local.cache_state.lock().unwrap();
        state.commands_refresh_in_progress = true;
        state.shell_refresh_in_progress = true;
    }

    let text = format!("`{}", query);
    for ch in text.chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    settle_command_palette(vm).await;
}

async fn settle_command_palette(vm: &mut ViewModel) {
    const STEP_MS: u64 = 10;
    const MAX_WAIT_MS: u64 = 250;

    let mut waited = 0u64;
    loop {
        if vm.autocomplete.tick() {
            break;
        }

        if waited >= MAX_WAIT_MS {
            vm.autocomplete.tick();
            break;
        }

        tokio::time::sleep(std::time::Duration::from_millis(STEP_MS)).await;
        waited += STEP_MS;
    }
}

/// Verifies autocomplete navigation wraps around at list boundaries.
#[tokio::test]
async fn autocomplete_navigation_does_not_wrap_for_keyboard_operations() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix("t").as_str()).await;

    let state = vm.autocomplete.menu_state().expect("menu should be open after preparation");
    assert_eq!(
        state.selected_index, 0,
        "initial selection should be first item"
    );

    let dummy_key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &dummy_key),
        "MoveToNextLine should be handled by autocomplete"
    );
    let state = vm.autocomplete.menu_state().expect("menu should remain open after moving next");
    assert_eq!(state.selected_index, 1, "selection should advance");
    assert!(
        state.results.len() >= 3,
        "expected at least three autocomplete entries"
    );

    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToNextField, &dummy_key),
        "MoveToNextField should also advance selection"
    );
    let state = vm.autocomplete.menu_state().expect("menu remains open after MoveToNextField");
    assert_eq!(
        state.selected_index, 2,
        "selection should move to third item"
    );

    // Next move should NOT wrap; it should stay on the last entry
    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &dummy_key),
        "MoveToNextLine should still be consumed by autocomplete at end"
    );
    let state = vm.autocomplete.menu_state().expect("menu remains open after wrapping");
    assert_eq!(
        state.selected_index, 2,
        "selection should not wrap past last item"
    );

    // Previous movement should move selection backwards (no wrapping)
    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToPreviousField, &dummy_key),
        "MoveToPreviousField should move selection backwards"
    );
    let state = vm.autocomplete.menu_state().expect("menu remains open after previous movement");
    assert_eq!(
        state.selected_index, 1,
        "selection should move back to second item"
    );

    // Move to first item, then ensure it doesn't wrap backwards
    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToPreviousField, &dummy_key),
        "MoveToPreviousField should move selection backwards again"
    );
    let state = vm.autocomplete.menu_state().expect("menu remains open after previous movement");
    assert_eq!(
        state.selected_index, 0,
        "selection should now be first item"
    );

    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToPreviousField, &dummy_key),
        "MoveToPreviousField should be consumed at start"
    );
    let state = vm.autocomplete.menu_state().expect("menu remains open after start");
    assert_eq!(
        state.selected_index, 0,
        "selection should not wrap past first item"
    );
}

/// Verifies caret movement to line start closes autocomplete menu.
#[tokio::test]
async fn caret_movement_closes_autocomplete_menu() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix("t").as_str()).await;

    // Verify autocomplete is open with some query
    assert!(vm.autocomplete.is_open());
    let initial_query = vm.autocomplete.get_query().to_string();
    assert!(
        !initial_query.is_empty(),
        "query should be non-empty for absolute path prefix"
    );

    // Simulate moving caret to beginning of line (should close autocomplete)
    let home_key = KeyEvent::new(KeyCode::Home, KeyModifiers::empty());
    vm.handle_keyboard_operation(KeyboardOperation::MoveToBeginningOfLine, &home_key);

    // Autocomplete should be closed
    assert!(
        !vm.autocomplete.is_open(),
        "autocomplete should be closed after moving caret to start"
    );
}

/// Verifies mouse click commits selected autocomplete entry.
#[tokio::test]
async fn autocomplete_trigger_requires_whitespace_token_boundary() {
    let mut vm = common::build_view_model();

    // Set focus to the draft card's description field
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    let fixture = PathFixture::new();
    let typed = fixture.typed_prefix("t");

    // Type "hello<ABS_PATH>" (no whitespace before '/'): should NOT trigger dropdown.
    let input = format!("hello{typed}");
    for ch in input.chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "trigger should not activate unless preceded by whitespace or start of input"
    );
}

#[test]
fn workspace_terms_autocomplete_does_not_trigger_after_backtick() {
    let mut vm = common::build_view_model_with_terms(vec!["helloWorld".to_string()]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Typing `h would previously trigger workspace-terms completion for "helloWorld".
    vm.handle_char_input('`');
    vm.handle_char_input('h');

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open for backtick trigger");
    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::Backtick),
        "backtick trigger should activate command palette, not workspace terms"
    );
}

#[tokio::test]
async fn command_palette_opens_and_lists_workflows() {
    let mut vm = common::build_view_model();
    let commands = vec!["alpha".to_string(), "bravo".to_string(), "git".to_string()];

    vm.autocomplete.set_shell_contextual_completions_for_test(Vec::new());
    prepare_command_palette(&mut vm, commands, "a").await;

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open after backtick trigger");
    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::Backtick),
        "command palette should use the backtick trigger context"
    );

    let labels: Vec<_> = state.results.iter().map(|m| m.item.label.as_str()).collect();
    assert!(
        labels.contains(&"alpha"),
        "command palette should list matching cached commands after first query character"
    );
}

#[tokio::test]
async fn command_palette_commit_wraps_selection_in_backticks() {
    let mut vm = common::build_view_model();
    let commands = vec!["bravo".to_string(), "alpha".to_string(), "git".to_string()];

    vm.autocomplete.set_shell_contextual_completions_for_test(Vec::new());

    prepare_command_palette(&mut vm, commands, "br").await;

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open for backtick trigger");
    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::Backtick),
        "backtick trigger should drive command palette context"
    );

    vm.perform_mouse_action(MouseAction::AutocompleteSelect(0));

    // Palette should close because no further subcommands exist for "bravo".
    assert!(
        !vm.autocomplete.is_open(),
        "command palette should close when no subcommands remain"
    );

    let card = vm.draft_cards.first().expect("draft card should exist");
    let text = card.description.lines().join("\n");
    assert_eq!(text, "`bravo`");
}

#[tokio::test]
async fn command_palette_provides_subcommands_for_known_commands() {
    let mut vm = common::build_view_model();
    let commands = vec!["git".to_string()];

    prepare_command_palette(&mut vm, commands, "git ch").await;

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open for subcommand suggestions");

    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::Backtick),
        "backtick trigger should drive command palette context"
    );

    let labels: Vec<_> = state.results.iter().map(|m| m.item.label.as_str()).collect();
    assert!(
        labels.contains(&"checkout"),
        "subcommand suggestions should include checkout for git"
    );
}

#[tokio::test]
async fn command_palette_stays_open_for_subcommands_after_accept() {
    let mut vm = common::build_view_model();
    let commands = vec!["git".to_string()];

    vm.autocomplete.set_shell_contextual_completions_for_test(Vec::new());

    prepare_command_palette(&mut vm, commands, "git").await;

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open for backtick trigger");
    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::Backtick),
        "backtick trigger should drive command palette context"
    );

    // Accept the top-level command.
    vm.perform_mouse_action(MouseAction::AutocompleteSelect(0));
    settle_command_palette(&mut vm).await;

    // After acceptance, palette should stay open and show subcommands.
    assert!(
        vm.autocomplete.is_open(),
        "command palette should stay open after accepting a command to list subcommands"
    );

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should still have a menu state");
    let labels: Vec<_> = state.results.iter().map(|m| m.item.label.as_str()).collect();
    assert!(
        labels.contains(&"checkout"),
        "subcommand suggestions should be visible after accepting the base command"
    );
}

#[tokio::test]
async fn command_palette_offers_nested_subcommands_on_deeper_tokens() {
    let mut vm = common::build_view_model();
    let (mut log_file, log_path) = common::create_test_log("command_palette_nested_subcommands");
    let commands = vec!["git".to_string()];

    prepare_command_palette(&mut vm, commands, "git remote ").await;

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open for nested subcommands");

    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::Backtick),
        "backtick trigger should drive command palette context"
    );

    let labels: Vec<_> = state.results.iter().map(|m| m.item.label.as_str()).collect();
    writeln!(log_file, "git-remote-labels={labels:?}").ok();

    assert!(
        labels.contains(&"add"),
        "nested subcommands should include git remote add (log: {})",
        log_path.display()
    );
    assert!(
        labels.contains(&"remove"),
        "nested subcommands should include git remote remove (log: {})",
        log_path.display()
    );
    assert!(
        !labels.contains(&"checkout"),
        "nested suggestions should filter to the active command path (log: {})",
        log_path.display()
    );
}

#[tokio::test]
async fn command_palette_stays_open_for_nested_subcommands_after_accept() {
    let mut vm = common::build_view_model();
    let (mut log_file, log_path) = common::create_test_log("command_palette_nested_acceptance");
    let commands = vec!["docker".to_string()];

    vm.autocomplete.set_shell_contextual_completions_for_test(Vec::new());

    prepare_command_palette(&mut vm, commands, "docker").await;

    let initial_state =
        vm.autocomplete.menu_state().expect("command palette should open for docker");
    let docker_idx = initial_state
        .results
        .iter()
        .position(|m| m.item.label == "docker")
        .expect("docker command should be suggested");
    vm.perform_mouse_action(MouseAction::AutocompleteSelect(docker_idx));
    settle_command_palette(&mut vm).await;

    assert!(
        vm.autocomplete.is_open(),
        "palette should stay open after accepting docker to show its subcommands (log: {})",
        log_path.display()
    );

    let docker_state = vm.autocomplete.menu_state().expect("docker subcommands should be visible");
    let docker_labels: Vec<_> =
        docker_state.results.iter().map(|m| m.item.label.as_str()).collect();
    writeln!(log_file, "docker-subcommands={docker_labels:?}").ok();

    let compose_idx = docker_state
        .results
        .iter()
        .position(|m| m.item.label == "compose")
        .expect("compose should be available as a docker subcommand");
    vm.perform_mouse_action(MouseAction::AutocompleteSelect(compose_idx));
    settle_command_palette(&mut vm).await;

    assert!(
        vm.autocomplete.is_open(),
        "palette should stay open after accepting docker compose to show nested subcommands (log: {})",
        log_path.display()
    );

    let compose_state = vm
        .autocomplete
        .menu_state()
        .expect("compose nested subcommands should be visible");
    let compose_labels: Vec<_> =
        compose_state.results.iter().map(|m| m.item.label.as_str()).collect();
    writeln!(log_file, "compose-subcommands={compose_labels:?}").ok();

    assert!(
        compose_labels.contains(&"up"),
        "compose nested suggestions should include 'up' (log: {})",
        log_path.display()
    );

    let up_idx = compose_state
        .results
        .iter()
        .position(|m| m.item.label == "up")
        .expect("compose subcommand 'up' should be suggested");
    vm.perform_mouse_action(MouseAction::AutocompleteSelect(up_idx));
    settle_command_palette(&mut vm).await;

    assert!(
        !vm.autocomplete.is_open(),
        "palette should close when no deeper subcommands exist (log: {})",
        log_path.display()
    );
}

#[tokio::test]
async fn command_palette_uses_shell_contextual_completions() {
    let mut vm = common::build_view_model();
    vm.autocomplete.set_path_commands_for_test(vec!["git".to_string()]);
    vm.autocomplete
        .set_shell_contextual_completions_for_test(vec!["add".to_string(), "list".to_string()]);

    prepare_command_palette(&mut vm, vec!["git".to_string()], "git worktree ").await;

    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open for contextual shell completions");
    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::Backtick),
        "backtick trigger should drive command palette context"
    );

    let labels: Vec<_> = state.results.iter().map(|m| m.item.label.as_str()).collect();
    assert!(
        labels.contains(&"add"),
        "contextual shell completions should be surfaced for nested commands"
    );
    assert!(
        labels.contains(&"list"),
        "contextual shell completions should include all provided candidates"
    );
}

#[tokio::test]
async fn command_palette_prefers_shell_commands_when_available() {
    let mut vm = common::build_view_model();
    let (mut log_file, log_path) =
        common::create_test_log("command_palette_prefers_shell_commands_when_available");

    vm.autocomplete.set_shell_commands_for_test(vec!["shell-cmd".to_string()]);
    vm.autocomplete.set_path_commands_for_test(vec!["path-only".to_string()]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description = tui_textarea::TextArea::default();

    for ch in "`sh".chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    settle_command_palette(&mut vm).await;
    let state = vm
        .autocomplete
        .menu_state()
        .expect("command palette should open for shell-backed commands");
    let labels: Vec<_> = state.results.iter().map(|m| m.item.label.as_str()).collect();
    writeln!(log_file, "labels={labels:?}").ok();

    assert!(
        labels.contains(&"shell-cmd"),
        "shell completions should be preferred when available (log: {})",
        log_path.display()
    );
}

#[tokio::test]
async fn esc_dismisses_dropdown_without_changing_text() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix("t").as_str()).await;

    let card = vm.draft_cards.first().expect("draft card should exist");
    let before = card.description.lines().join("\n");
    assert!(vm.autocomplete.is_open(), "menu should be open before Esc");

    let esc = KeyEvent::new(KeyCode::Esc, KeyModifiers::empty());
    assert!(
        vm.handle_key_event(esc),
        "Esc should be handled while menu is open"
    );

    let card = vm.draft_cards.first().expect("draft card should exist");
    let after = card.description.lines().join("\n");
    assert_eq!(after, before, "Esc should not modify typed text");
    assert!(
        !vm.autocomplete.is_open(),
        "menu should be closed after Esc"
    );
}

#[tokio::test]
async fn space_closes_dropdown_and_inserts_space_without_accepting() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();
    let typed = fixture.typed_prefix("t");
    prepare_path_autocomplete(&mut vm, &fixture, typed.as_str()).await;

    assert!(
        vm.autocomplete.is_open(),
        "menu should be open before space"
    );
    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    assert!(
        vm.handle_key_event(space),
        "space should be handled as character input"
    );

    assert!(
        !vm.autocomplete.is_open(),
        "menu should be closed after space"
    );
    let card = vm.draft_cards.first().expect("draft card should exist");
    let text = card.description.lines().join("\n");
    assert_eq!(
        text,
        format!("{typed} "),
        "space should be inserted and no suggestion should be auto-accepted"
    );
}

#[tokio::test]
async fn mouse_selection_commits_autocomplete_entry() {
    // Arrange: Set up the view model with a known filesystem fixture
    let mut vm = common::build_view_model();

    // Set focus to the draft card's description field
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Get mutable reference to the description text area and clear it
    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    let fixture = PathFixture::new();

    // Type an absolute path prefix ending with "/t" to open autocomplete
    let input_text = fixture.typed_prefix("t");
    for ch in input_text.chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    // Wait for any async operations to complete
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    // Assert: Verify autocomplete menu is open with expected state
    let menu_state = vm
        .autocomplete
        .menu_state()
        .expect("autocomplete menu should be open after typing trigger and query");

    assert_eq!(
        menu_state.context,
        MenuContext::Trigger(Trigger::Slash),
        "autocomplete should be in absolute path trigger mode"
    );

    assert!(
        menu_state.results.len() >= 2,
        "autocomplete should have at least 2 matching results for 'test'"
    );

    // Capture the second item (index 1) that will be selected
    let selected_item = &menu_state.results[1].item;
    let expected_replacement = selected_item.replacement.clone();

    // Act: Perform mouse action to select the second item (index 1)
    vm.perform_mouse_action(MouseAction::AutocompleteSelect(1));

    // Assert: Verify autocomplete menu closed after selection
    assert!(
        !vm.autocomplete.is_open(),
        "autocomplete menu should close after mouse selection commits the entry"
    );

    // Verify the selected item replaced the typed trigger and query
    let card = vm.draft_cards.first().expect("draft card should exist");
    let actual_text = card.description.lines().join("\n");

    assert_eq!(
        actual_text, expected_replacement,
        "the selected autocomplete item should replace the typed trigger and query"
    );

    assert!(
        actual_text.starts_with(fixture.root.to_string_lossy().as_ref()),
        "the replacement should be an absolute path under the fixture root: {actual_text}"
    );
}

/// Verifies workspace terms menu tracks selection with ghost text.
#[test]
fn workspace_terms_menu_tracks_selected_item() {
    let mut vm = common::build_view_model_with_terms(vec![
        "helloWorld".to_string(),
        "helloWarehouse".to_string(),
    ]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    for ch in ['h', 'e', 'l'] {
        vm.handle_char_input(ch);
    }

    let menu_state = vm.autocomplete.menu_state().expect("workspace terms menu should open");
    assert_eq!(menu_state.context, MenuContext::WorkspaceTerms);
    assert!(
        menu_state.results.len() >= 2,
        "terms menu should expose all available completions"
    );

    let ghost = vm
        .autocomplete
        .ghost_state()
        .expect("ghost text should reflect current selection");
    assert_eq!(ghost.completion_extension(), "loWorld");

    vm.autocomplete.select_next();
    let ghost = vm
        .autocomplete
        .ghost_state()
        .expect("ghost text should refresh after selection changes");
    assert_eq!(ghost.completion_extension(), "loWarehouse");
}

/// Verifies workspace terms menu respects disabled preference.
#[test]
fn workspace_terms_selection_resets_to_first_item_on_typing() {
    let mut vm = common::build_view_model_with_terms(vec![
        "helloWorld".to_string(),
        "helloWarehouse".to_string(),
        "helloUniverse".to_string(),
    ]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    for ch in ['h', 'e', 'l'] {
        vm.handle_char_input(ch);
    }

    let menu_state = vm.autocomplete.menu_state().expect("workspace terms menu should open");
    assert_eq!(menu_state.selected_index, 0);
    assert!(menu_state.results.len() >= 2);

    // Move selection down, then type another character.
    vm.autocomplete.select_next();
    let menu_state = vm.autocomplete.menu_state().expect("menu should remain open");
    assert_eq!(menu_state.selected_index, 1);

    vm.handle_char_input('l'); // now "hell"
    let menu_state = vm.autocomplete.menu_state().expect("menu should remain open");
    assert_eq!(
        menu_state.selected_index, 0,
        "selection should reset to the top candidate when prefix changes"
    );
}

#[test]
fn workspace_terms_menu_can_be_disabled() {
    let settings = Settings {
        workspace_terms_menu: Some(false),
        ..Default::default()
    };
    let mut vm =
        common::build_view_model_with_terms_and_settings(vec!["helloWorld".to_string()], settings);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    for ch in ['h', 'e', 'l'] {
        vm.handle_char_input(ch);
    }

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "terms menu should remain hidden when the preference is disabled"
    );
    let ghost = vm.autocomplete.ghost_state().expect("ghost text should still be available");
    assert_eq!(ghost.completion_extension(), "loWorld");
}

#[test]
fn workspace_terms_menu_setting_can_be_applied_at_runtime() {
    let mut vm = common::build_view_model_with_terms(vec![
        "helloWorld".to_string(),
        "helloWarehouse".to_string(),
    ]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    for ch in ['h', 'e', 'l'] {
        vm.handle_char_input(ch);
    }

    assert!(
        vm.autocomplete.menu_state().is_some(),
        "workspace terms menu should open by default"
    );

    let mut needs_redraw = false;
    vm.autocomplete.set_workspace_terms_menu_enabled(false, &mut needs_redraw);

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "workspace terms menu should hide immediately when disabled at runtime"
    );
    assert!(
        needs_redraw,
        "disabling an open workspace terms menu should request a redraw"
    );
    assert!(
        vm.autocomplete.ghost_state().is_some(),
        "ghost text should remain available after disabling the menu"
    );
}

/// Test that autocomplete triggers immediately after typing a single character after '/'
#[tokio::test]
async fn autocomplete_triggers_after_single_character_slash() {
    let mut vm = common::build_view_model();
    // Spec requirement: dropdown appears immediately after typing a single '/'.
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;
    vm.draft_cards[0].description = tui_textarea::TextArea::default();
    vm.handle_char_input('/');
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    let state = vm.autocomplete.menu_state().expect("menu should open after '/'");
    assert_eq!(state.context, MenuContext::Trigger(Trigger::Slash));
    assert!(!state.results.is_empty(), "should have results for '/'");

    // Query is empty when only '/' was typed.
    assert_eq!(vm.autocomplete.get_query(), "");
}

/// Test that autocomplete triggers immediately after typing a single character after '@'
#[tokio::test]
async fn autocomplete_triggers_after_single_character_at() {
    let mut vm = common::build_view_model();
    prepare_autocomplete(&mut vm, '@', "s").await;

    // Verify autocomplete menu opens with single character after at
    let state = vm.autocomplete.menu_state().expect("menu should open after single character");
    assert_eq!(state.context, MenuContext::Trigger(Trigger::At));
    assert!(
        !state.results.is_empty(),
        "should have results for single character 's'"
    );

    // Verify the query is just "s"
    assert_eq!(vm.autocomplete.get_query(), "s");
}

#[tokio::test]
async fn at_autocomplete_does_not_open_without_any_query_characters() {
    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    {
        let local = local_backend(&mut vm.autocomplete);
        let mut cache_state = local.cache_state.lock().unwrap();
        cache_state.files_index = Some(std::sync::Arc::new(
            ah_tui::view_model::autocomplete::WorkspaceIndex::build_for_test(vec![
                "src/main.rs".to_string(),
                "src/".to_string(),
            ]),
        ));
        cache_state.files_refresh_in_progress = false;
        cache_state.files_last_update = Some(std::time::Instant::now());
    }

    // Type only '@' — dropdown should not appear until at least 1 char is typed after it.
    card.description.insert_char('@');
    vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "dropdown must not show until at least 1 character is typed after '@'"
    );
}

#[tokio::test]
async fn at_mode_treats_slash_as_query_character_not_a_new_trigger() {
    let mut vm = common::build_view_model();
    prepare_autocomplete(&mut vm, '@', "sr/ma").await;

    let state = vm.autocomplete.menu_state().expect("menu should open after typing query");
    assert_eq!(
        state.context,
        MenuContext::Trigger(Trigger::At),
        "typing '/' inside an '@' query must not switch providers"
    );
}

#[tokio::test]
async fn at_directory_completion_inserts_trailing_slash_and_does_not_add_space() {
    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    // Seed file candidates, including a directory entry with a trailing slash.
    {
        let local = local_backend(&mut vm.autocomplete);
        let mut cache_state = local.cache_state.lock().unwrap();
        cache_state.files_index = Some(std::sync::Arc::new(
            ah_tui::view_model::autocomplete::WorkspaceIndex::build_for_test(vec![
                "src/".to_string(),
                "src/main.rs".to_string(),
            ]),
        ));
        cache_state.files_refresh_in_progress = false;
        cache_state.files_last_update = Some(std::time::Instant::now());
    }

    // Type "@sr" to open `@` menu and prefer "src/".
    for ch in "@sr".chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    assert!(vm.autocomplete.is_open(), "menu should be open");

    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
    assert!(vm.handle_key_event(tab), "Tab should accept selection");

    let card = vm.draft_cards.first().expect("draft card should exist");
    let text = card.description.lines().join("\n");
    assert_eq!(
        text, "@src/",
        "directory selection must insert trailing slash"
    );
}

#[tokio::test]
async fn at_accept_does_not_reopen_suggestions_on_space_then_backspace() {
    use std::sync::Arc;

    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    // Seed file candidates.
    {
        let local = local_backend(&mut vm.autocomplete);
        let mut cache_state = local.cache_state.lock().unwrap();
        cache_state.files_index = Some(Arc::new(
            ah_tui::view_model::autocomplete::WorkspaceIndex::build_for_test(vec![
                "src/main.rs".to_string(),
            ]),
        ));
        cache_state.files_refresh_in_progress = false;
        cache_state.files_last_update = Some(std::time::Instant::now());
    }

    // Type "@s" to open `@` menu.
    for ch in "@s".chars() {
        vm.handle_char_input(ch);
    }
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    assert!(vm.autocomplete.is_open(), "menu should be open");

    // Accept the selection (should become "@src/main.rs") and close the menu.
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
    assert!(vm.handle_key_event(tab), "Tab should accept selection");
    assert!(
        !vm.autocomplete.is_open(),
        "menu should close after accepting an @ suggestion"
    );

    // Space then backspace returns to end of the accepted token.
    assert!(
        vm.handle_key_event(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty())),
        "space should be handled"
    );
    assert!(
        vm.handle_key_event(KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty())),
        "backspace should be handled"
    );

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "menu must not reopen for the accepted @ token"
    );
}

#[tokio::test]
async fn at_autocomplete_appears_after_first_character_even_if_index_build_completes_later() {
    use std::sync::Arc;

    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    // Start with no index available.
    {
        let local = local_backend(&mut vm.autocomplete);
        let mut cache_state = local.cache_state.lock().unwrap();
        cache_state.files_index = None;
        cache_state.files_refresh_in_progress = true;
        cache_state.files_last_update = None;
    }

    // Type "@s" (first symbol after '@').
    for ch in "@s".chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "menu should not show until the index is ready"
    );

    // Now "index build completes".
    {
        let local = local_backend(&mut vm.autocomplete);
        let mut cache_state = local.cache_state.lock().unwrap();
        cache_state.files_index = Some(Arc::new(
            ah_tui::view_model::autocomplete::WorkspaceIndex::build_for_test(vec![
                "src/main.rs".to_string(),
                "src/".to_string(),
            ]),
        ));
        cache_state.files_refresh_in_progress = false;
        cache_state.files_last_update = Some(std::time::Instant::now());
    }

    // Tick should refresh and open the dropdown without requiring another keystroke.
    assert!(vm.autocomplete.tick(), "tick should trigger a redraw");
    assert!(
        vm.autocomplete.menu_state().is_some(),
        "menu should appear once the index becomes available"
    );
}

#[tokio::test]
async fn typing_more_characters_resets_autocomplete_selection_to_first_item() {
    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    {
        let local = local_backend(&mut vm.autocomplete);
        let mut cache_state = local.cache_state.lock().unwrap();
        cache_state.files_index = Some(std::sync::Arc::new(
            ah_tui::view_model::autocomplete::WorkspaceIndex::build_for_test(vec![
                "src/main.rs".to_string(),
                "src/lib.rs".to_string(),
                "src/".to_string(),
            ]),
        ));
        cache_state.files_refresh_in_progress = false;
        cache_state.files_last_update = Some(std::time::Instant::now());
    }

    // Type "@s" to open the menu.
    for ch in "@s".chars() {
        vm.handle_char_input(ch);
    }
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    let state = vm.autocomplete.menu_state().expect("menu should be open");
    assert_eq!(state.selected_index, 0);
    assert!(
        state.results.len() >= 2,
        "need multiple results to validate selection reset"
    );

    // Move selection down.
    let down_key = KeyEvent::new(KeyCode::Down, KeyModifiers::empty());
    assert!(
        vm.handle_keyboard_operation(KeyboardOperation::MoveToNextLine, &down_key),
        "Down should be handled by autocomplete"
    );
    let state = vm.autocomplete.menu_state().expect("menu should still be open");
    assert_eq!(state.selected_index, 1, "selection should have moved down");

    // Type another character; selection should reset to the top ranked item.
    vm.handle_char_input('r'); // "@sr"
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    let state = vm.autocomplete.menu_state().expect("menu should still be open");
    assert_eq!(
        state.selected_index, 0,
        "selection should reset to the first item after query changes"
    );
}

/// Test that workspace terms autocomplete triggers immediately after typing a single character
/// Verifies workspace terms autocomplete triggers with single character.
#[test]
fn workspace_terms_autocomplete_triggers_after_single_character() {
    let mut vm = common::build_view_model_with_terms(vec![
        "testFunction".to_string(),
        "testVariable".to_string(),
    ]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Type a single character 't'
    vm.handle_char_input('t');

    // Verify workspace terms menu opens with single character
    let menu_state = vm
        .autocomplete
        .menu_state()
        .expect("workspace terms menu should open with single character");
    assert_eq!(menu_state.context, MenuContext::WorkspaceTerms);
    assert!(
        !menu_state.results.is_empty(),
        "should have results for single character 't'"
    );

    // Verify ghost text appears
    let ghost = vm
        .autocomplete
        .ghost_state()
        .expect("ghost text should appear for single character");
    assert!(
        !ghost.completion_extension().is_empty(),
        "should have completion extension"
    );
}

#[test]
fn workspace_terms_autocomplete_requires_cursor_at_end_of_token() {
    use tui_textarea::CursorMove;

    let mut vm = common::build_view_model_with_terms(vec!["helloWorld".to_string()]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Type enough to open the terms dropdown.
    for ch in ['h', 'e', 'l'] {
        vm.handle_char_input(ch);
    }
    assert!(
        vm.autocomplete.menu_state().is_some(),
        "terms menu should open while typing at end of token"
    );

    // Move the caret into the middle of the token.
    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description.move_cursor(CursorMove::Back);
    vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "terms menu must not be active when cursor is not at end of token"
    );
    assert!(
        vm.autocomplete.ghost_state().is_none(),
        "ghost text must not be shown when cursor is not at end of token"
    );
}

#[test]
fn ghost_is_hidden_after_navigation_until_typing() {
    use tui_textarea::CursorMove;

    let mut vm = common::build_view_model_with_terms(vec!["helloWorld".to_string()]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Type enough to produce a ghost completion.
    for ch in ['h', 'e', 'l'] {
        vm.handle_char_input(ch);
    }
    assert!(
        vm.autocomplete.ghost_state().is_some(),
        "ghost should appear while typing at end of token"
    );

    // Navigation action: move caret left by one.
    {
        let card = vm.draft_cards.get_mut(0).expect("draft card");
        card.description.move_cursor(CursorMove::Back);
        vm.autocomplete.suppress_ghost_until_input(&mut vm.needs_redraw);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    assert!(
        vm.autocomplete.ghost_state().is_none(),
        "ghost must be hidden after navigation"
    );

    // Move caret back to end (still navigation): ghost must remain hidden.
    {
        let card = vm.draft_cards.get_mut(0).expect("draft card");
        card.description.move_cursor(CursorMove::End);
        vm.autocomplete.suppress_ghost_until_input(&mut vm.needs_redraw);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }

    assert!(
        vm.autocomplete.ghost_state().is_none(),
        "ghost must remain hidden until user types"
    );

    // Typing should re-enable the ghost.
    vm.handle_char_input('l'); // "hell"
    assert!(
        vm.autocomplete.ghost_state().is_some(),
        "ghost should reappear after typing resumes"
    );
}

#[test]
fn workspace_terms_autocomplete_matching_is_case_insensitive_prefix_only() {
    // Lowercase prefix should not match.
    let mut vm = common::build_view_model_with_terms(vec!["HelloWorld".to_string()]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;
    vm.handle_char_input('h');
    assert!(
        vm.autocomplete.menu_state().is_some(),
        "case-insensitive prefix matching should match lowercase 'h' to 'HelloWorld'"
    );

    // Uppercase prefix should also match.
    let mut vm = common::build_view_model_with_terms(vec!["helloWorld".to_string()]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;
    vm.handle_char_input('H');
    assert!(
        vm.autocomplete.menu_state().is_some(),
        "case-insensitive prefix matching should match uppercase 'H' to 'helloWorld'"
    );
}

#[test]
fn workspace_terms_suggestions_prioritize_case_sensitive_prefix_matches() {
    // With case-insensitive matching enabled, candidates that match the user's typed casing
    // should sort before those that only match case-insensitively.
    let mut vm = common::build_view_model_with_terms(vec![
        "AgentFS".to_string(),
        "agentfs".to_string(),
        "AgentFile".to_string(),
    ]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Typing uppercase 'A' should prioritize "AgentFS".
    vm.handle_char_input('A');
    let menu = vm.autocomplete.menu_state().expect("terms menu should open");
    assert_eq!(
        menu.results[0].item.label, "AgentFS",
        "uppercase prefix should prioritize candidates that start with uppercase"
    );

    // Reset and type lowercase 'a' should prioritize lowercase candidates.
    let mut vm = common::build_view_model_with_terms(vec![
        "AgentFS".to_string(),
        "agentfs".to_string(),
        "AgentFile".to_string(),
    ]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;
    vm.handle_char_input('a');
    let menu = vm.autocomplete.menu_state().expect("terms menu should open");
    assert_eq!(
        menu.results[0].item.label, "agentfs",
        "lowercase prefix should prioritize candidates that start with lowercase"
    );
}

#[tokio::test]
async fn workspace_terms_tab_accept_replaces_entire_token_including_case() {
    let mut vm = common::build_view_model_with_terms(vec!["AgentFS".to_string()]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    for ch in "agentf".chars() {
        vm.handle_char_input(ch);
    }

    // Ensure the terms menu is open and we have a suggestion to accept.
    assert!(
        vm.autocomplete.is_open(),
        "workspace terms dropdown should be open"
    );

    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
    assert!(
        vm.handle_key_event(tab),
        "Tab should be handled by autocomplete"
    );

    let card = vm.draft_cards.first().expect("draft card should exist");
    let text = card.description.lines().join("\n");
    assert_eq!(
        text, "AgentFS",
        "accepting the suggestion should replace the full token (including case)"
    );
}

/// Test that no autocomplete is triggered when there are zero characters typed
/// Verifies no autocomplete triggers with empty input.
#[test]
fn workspace_terms_no_autocomplete_for_zero_characters() {
    let mut vm = common::build_view_model_with_terms(vec![
        "testFunction".to_string(),
        "testVariable".to_string(),
    ]);
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Don't type anything - should not trigger autocomplete
    assert!(
        vm.autocomplete.menu_state().is_none(),
        "should not open menu with no input"
    );
    assert!(
        vm.autocomplete.ghost_state().is_none(),
        "should not show ghost text with no input"
    );
}

/// Test the boundary between immediate and debounced autocomplete behavior
#[tokio::test]
async fn single_character_autocomplete_immediate_vs_debounced() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();
    let typed = fixture.typed_prefix("t");
    prepare_path_autocomplete(&mut vm, &fixture, typed.as_str()).await;

    // Single character should trigger immediately (no debouncing)
    let state = vm.autocomplete.menu_state().expect("menu should open immediately");
    assert!(
        !state.results.is_empty(),
        "should have immediate results for single character"
    );

    // Now test that longer queries still refresh immediately (path completion is non-debounced).
    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description.insert_char('e');
    vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);

    let state = vm.autocomplete.menu_state().expect("menu should still be open");
    assert!(
        !state.results.is_empty(),
        "should have results after adding another character"
    );

    // Add more characters.
    card.description.insert_char('s');
    vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);

    let state = vm.autocomplete.menu_state().expect("menu should be open");
    assert!(
        !state.results.is_empty(),
        "should have results after adding more characters"
    );
}

#[tokio::test]
async fn absolute_path_completion_double_slash_shows_no_results() {
    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description = tui_textarea::TextArea::default();

    for ch in "//".chars() {
        card.description.insert_char(ch);
        vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);
    }
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "typing '//' should produce no results"
    );
}

#[tokio::test]
async fn absolute_path_completion_excludes_hidden_until_dot_prefix() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();

    // Without dot prefix: hidden file must not appear.
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix("t").as_str()).await;
    let state = vm.autocomplete.menu_state().expect("menu should be open");
    assert!(
        !state.results.iter().any(|r| r.item.replacement.ends_with("/.hidden-file")),
        "hidden entries must be excluded unless the current segment starts with '.'"
    );

    // With dot prefix: hidden file can appear.
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix(".h").as_str()).await;
    let state = vm.autocomplete.menu_state().expect("menu should be open");
    assert!(
        state.results.iter().any(|r| r.item.replacement.ends_with("/.hidden-file")),
        "hidden entry should be included when completing a dot-prefixed segment"
    );
}

#[tokio::test]
async fn absolute_path_completion_directory_accept_appends_slash_and_keeps_menu_open() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();

    // Open suggestions for children under the fixture root.
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix("t").as_str()).await;
    assert!(vm.autocomplete.is_open(), "menu should be open");

    // Accept the top candidate ("test-dir/"), which should insert a trailing slash.
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
    assert!(vm.handle_key_event(tab), "Tab should accept selection");

    let card = vm.draft_cards.first().expect("draft card should exist");
    let text = card.description.lines().join("\n");
    assert!(
        text.ends_with("/test-dir/"),
        "directory acceptance must append a trailing slash, got: {text}"
    );

    // Menu should remain open and refresh to show children of the selected directory.
    assert!(vm.autocomplete.is_open(), "menu should remain open");
    let state = vm.autocomplete.menu_state().expect("menu should still be open");
    assert!(
        state.results.iter().any(|r| r.item.replacement.ends_with("/child")),
        "menu should refresh to show directory children"
    );
}

#[tokio::test]
async fn absolute_path_completion_file_accept_does_not_append_slash() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();

    // Narrow to a file-only match.
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix("test-f").as_str()).await;
    assert!(vm.autocomplete.is_open(), "menu should be open");

    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
    assert!(vm.handle_key_event(tab), "Tab should accept selection");

    let card = vm.draft_cards.first().expect("draft card should exist");
    let text = card.description.lines().join("\n");
    assert!(
        text.ends_with("/test-file"),
        "file acceptance must not append a trailing slash, got: {text}"
    );
}

#[tokio::test]
async fn absolute_path_file_accept_does_not_reopen_suggestions_on_space_then_backspace() {
    let mut vm = common::build_view_model();
    let fixture = PathFixture::new();

    // Narrow to a file-only match and accept it.
    prepare_path_autocomplete(&mut vm, &fixture, fixture.typed_prefix("test-f").as_str()).await;
    assert!(vm.autocomplete.is_open(), "menu should be open");

    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::empty());
    assert!(vm.handle_key_event(tab), "Tab should accept selection");
    assert!(
        !vm.autocomplete.is_open(),
        "menu should close after accepting a file"
    );

    // Type space (exit the token) then backspace (cursor returns to end of accepted token).
    let space = KeyEvent::new(KeyCode::Char(' '), KeyModifiers::empty());
    assert!(vm.handle_key_event(space), "space should be handled");

    let backspace = KeyEvent::new(KeyCode::Backspace, KeyModifiers::empty());
    assert!(
        vm.handle_key_event(backspace),
        "backspace should be handled"
    );

    // Suggestions must remain hidden for the accepted file token.
    assert!(
        vm.autocomplete.menu_state().is_none(),
        "menu must not reopen for the accepted file token"
    );
}
