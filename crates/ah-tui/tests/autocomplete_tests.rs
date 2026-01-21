// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Autocomplete-specific ViewModel tests ensuring keyboard navigation, ghost text,
//! and input interactions.

mod common;

use ah_tui::settings::{KeyboardOperation, Settings};
use ah_tui::view_model::autocomplete::{MenuContext, Trigger};
use ah_tui::view_model::task_entry::CardFocusElement;
use ah_tui::view_model::{DashboardFocusState, MouseAction, ViewModel};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

async fn prepare_autocomplete(vm: &mut ViewModel, trigger_char: char, query: &str) {
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description = tui_textarea::TextArea::default();

    // For testing, populate the cache synchronously
    {
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
        if trigger_char == '/' {
            let workflows = vec![
                "test-workflow".to_string(),
                "test-another".to_string(),
                "test-command".to_string(),
            ];
            cache_state.workflows = Some(workflows);
            cache_state.workflows_refresh_in_progress = false;
            cache_state.workflows_last_update = Some(std::time::Instant::now());
        } else if trigger_char == '@' {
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

/// Verifies autocomplete navigation wraps around at list boundaries.
#[tokio::test]
async fn autocomplete_navigation_does_not_wrap_for_keyboard_operations() {
    let mut vm = common::build_view_model();
    prepare_autocomplete(&mut vm, '/', "test").await;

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
    prepare_autocomplete(&mut vm, '/', "test").await;

    // Verify autocomplete is open with some query
    assert!(vm.autocomplete.is_open());
    let initial_query = vm.autocomplete.get_query().to_string();
    assert_eq!(initial_query, "test"); // Should be "test" since we typed "/test"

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

    // Populate cache with known workflow items
    {
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
        cache_state.workflows = Some(vec!["test-workflow".to_string()]);
        cache_state.workflows_refresh_in_progress = false;
        cache_state.workflows_last_update = Some(std::time::Instant::now());
    }

    // Type "hello/test" (no whitespace before '/'): should NOT trigger dropdown
    for ch in "hello/test".chars() {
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

    assert!(
        vm.autocomplete.menu_state().is_none(),
        "workspace terms dropdown should not open for tokens starting with backtick"
    );
    assert!(
        vm.autocomplete.ghost_state().is_none(),
        "workspace terms ghost text should not appear for tokens starting with backtick"
    );
}

#[tokio::test]
async fn esc_dismisses_dropdown_without_changing_text() {
    let mut vm = common::build_view_model();
    prepare_autocomplete(&mut vm, '/', "test").await;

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
    prepare_autocomplete(&mut vm, '/', "test").await;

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
        text, "/test ",
        "space should be inserted and no suggestion should be auto-accepted"
    );
}

#[tokio::test]
async fn mouse_selection_commits_autocomplete_entry() {
    // Arrange: Set up the view model with a known set of workflow items
    let mut vm = common::build_view_model();

    // Set focus to the draft card's description field
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    // Get mutable reference to the description text area and clear it
    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    // Populate cache with three known workflow items - all starting with "test-"
    // to ensure reliable fuzzy matching for our query
    {
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
        cache_state.workflows = Some(vec![
            "test-build".to_string(),
            "test-deploy".to_string(),
            "test-integration".to_string(),
        ]);
        cache_state.workflows_refresh_in_progress = false;
        cache_state.workflows_last_update = Some(std::time::Instant::now());
    }

    // Type the trigger character '/' followed by query "test" to open autocomplete
    let input_text = "/test";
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
        "autocomplete should be in workflow trigger mode"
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

    // Verify the replacement is one of our known workflows
    assert!(
        actual_text == "/test-build"
            || actual_text == "/test-deploy"
            || actual_text == "/test-integration",
        "the replacement should be one of the known workflow commands, found: {actual_text}"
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
    prepare_autocomplete(&mut vm, '/', "t").await;

    // Verify autocomplete menu opens with single character after slash
    let state = vm.autocomplete.menu_state().expect("menu should open after single character");
    assert_eq!(state.context, MenuContext::Trigger(Trigger::Slash));
    assert!(
        !state.results.is_empty(),
        "should have results for single character 't'"
    );

    // Verify the query is just "t"
    assert_eq!(vm.autocomplete.get_query(), "t");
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
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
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
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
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
async fn at_autocomplete_appears_after_first_character_even_if_index_build_completes_later() {
    use std::sync::Arc;

    let mut vm = common::build_view_model();
    vm.focus_element = DashboardFocusState::DraftTask(0);
    vm.draft_cards[0].focus_element = CardFocusElement::TaskDescription;

    let card = vm.draft_cards.get_mut(0).expect("draft card must exist");
    card.description = tui_textarea::TextArea::default();

    // Start with no index available.
    {
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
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
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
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
        let mut cache_state = vm.autocomplete.cache_state.lock().unwrap();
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
    prepare_autocomplete(&mut vm, '/', "t").await;

    // Single character should trigger immediately (no debouncing)
    let state = vm.autocomplete.menu_state().expect("menu should open immediately");
    assert!(
        !state.results.is_empty(),
        "should have immediate results for single character"
    );

    // Now test that longer queries still work with debouncing
    let card = vm.draft_cards.get_mut(0).expect("draft card");
    card.description.insert_char('e'); // Now "te"
    vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);

    // "te" should still trigger immediately (since len <= 2)
    let state = vm.autocomplete.menu_state().expect("menu should still be open for 'te'");
    assert!(
        !state.results.is_empty(),
        "should have results for two characters"
    );

    // Add more characters to trigger debouncing
    card.description.insert_char('s'); // Now "tes"
    vm.autocomplete.after_textarea_change(&card.description, &mut vm.needs_redraw);

    // "tes" should still work (debouncing applies to queries > 2 chars, but we allow <= 2)
    let state = vm.autocomplete.menu_state().expect("menu should be open for 'tes'");
    assert!(
        !state.results.is_empty(),
        "should have results for three characters"
    );
}
