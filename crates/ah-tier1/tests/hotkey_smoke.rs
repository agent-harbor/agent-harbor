// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_tier1::{DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, LauncherController};
use slint::platform::{Key, WindowEvent};

#[test]
fn synthetic_hotkey_shows_window_and_dismisses_it() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    assert!(!controller.is_visible());

    controller.handle_hotkey_activated().expect("synthetic hotkey shows window");
    assert!(controller.is_visible());

    let size = controller_window_size(&controller);
    assert_eq!(size.width, DEFAULT_WINDOW_WIDTH);
    assert_eq!(size.height, DEFAULT_WINDOW_HEIGHT);

    controller
        .handle_hotkey_activated()
        .expect("second synthetic hotkey hides window");
    assert!(!controller.is_visible());

    controller.show().expect("show before Esc dismissal");
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!controller.is_visible());

    controller.show().expect("show before focus-loss dismissal");
    controller.drive_focus_loss_for_test();
    assert!(!controller.is_visible());
}

#[test]
fn prompt_enter_requests_submit_while_shift_enter_inserts_newline() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    controller.set_prompt_text_for_test("fix tests");
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(
        controller.last_submitted_prompt_for_test().as_deref(),
        Some("fix tests")
    );
    assert_eq!(controller.prompt_text_for_test(), "fix tests");

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });
    controller.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });

    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(
        controller.prompt_text_for_test().replace('\n', ""),
        "fix tests"
    );
    assert!(controller.prompt_text_for_test().contains('\n'));
}

#[test]
fn prompt_enter_accepts_autocomplete_before_submit() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    controller.set_prompt_text_for_test("run /test");
    controller.invoke_prompt_changed_for_test("run /test");
    assert!(controller.autocomplete_visible_for_test());
    assert_eq!(
        controller.autocomplete_row_replacements_for_test()[0],
        "/test-rust"
    );

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });

    assert_eq!(controller.submit_count_for_test(), 0);
    assert_eq!(controller.prompt_text_for_test(), "run /test-rust");

    controller.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Return.into(),
    });

    assert_eq!(controller.submit_count_for_test(), 1);
    assert_eq!(
        controller.last_submitted_prompt_for_test().as_deref(),
        Some("run /test-rust")
    );
}

#[test]
fn autocomplete_callback_wires_file_rows_and_ghost_text() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_prompt_changed_for_test("open @view");

    assert!(controller.autocomplete_visible_for_test());
    assert_eq!(
        controller.autocomplete_row_replacements_for_test()[0],
        "@crates/ah-tier1/src/view_model.rs"
    );
    assert_eq!(
        controller.autocomplete_ghost_text_for_test(),
        "@crates/ah-tier1/src/view_model.rs"
    );

    let accepted = controller.invoke_autocomplete_accept_for_test("open @view");
    assert_eq!(accepted, "open @crates/ah-tier1/src/view_model.rs");
}

#[test]
fn selector_callbacks_refresh_slint_models() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new_for_test().expect("create launcher");

    controller.invoke_agent_filter_changed_for_test("cld");
    assert_eq!(controller.agent_row_ids_for_test(), vec!["claude-code"]);

    controller.invoke_agent_add_highlighted_for_test();
    controller.invoke_agent_adjust_highlighted_count_for_test(1);
    assert_eq!(
        controller.selected_agent_badges_for_test(),
        vec![("claude-code".to_owned(), 2)]
    );
    controller.invoke_agent_adjust_highlighted_count_for_test(-1);
    assert_eq!(
        controller.selected_agent_badges_for_test(),
        vec![("claude-code".to_owned(), 1)]
    );

    controller.invoke_repo_selected_for_test("dotfiles");
    assert_eq!(
        controller.selected_repo_for_test().as_deref(),
        Some("dotfiles")
    );
    assert_eq!(
        controller.selected_repo_validation_for_test().as_deref(),
        Some("checking")
    );
    assert_eq!(
        controller.selected_branch_for_test().as_deref(),
        Some("current")
    );
    assert_eq!(
        controller.selected_branch_validation_for_test().as_deref(),
        Some("checking")
    );

    controller.invoke_branch_selected_for_test("nix");
    assert_eq!(
        controller.selected_branch_for_test().as_deref(),
        Some("nix")
    );

    controller.invoke_branch_selected_for_test("main");
    assert_eq!(
        controller.selected_branch_for_test().as_deref(),
        Some("nix")
    );
}

fn controller_window_size(controller: &LauncherController) -> slint::PhysicalSize {
    controller.window().size()
}
