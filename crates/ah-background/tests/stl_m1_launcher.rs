// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M1: launcher keyboard and window behaviour with no test until now
//! (options shortcut, Esc layering, position across hide/show, prompt across a
//! mode switch).
//!
//! Mocks: the windowing system. These run on Slint's testing backend
//! (`init_no_event_loop`), which has no compositor, so key events are
//! dispatched to the real window (`WindowEvent::KeyPressed`) and handled by
//! the real `launcher.slint` code, but nothing reaches a real OS window.
//! What the testing backend cannot show (a real window manager moving the
//! window and keeping its position, a real Command key) is left to the live
//! pass (STL-M17); the position test counts how often the launcher placed the
//! window instead. The macOS
//! Cmd key is mapped to Slint's `control` modifier by Slint's winit backend
//! (`i-slint-backend-winit` `event_loop.rs`, "mapping command to control"),
//! so the shortcut is asserted with the `control` modifier here; that
//! mapping itself needs a real macOS keyboard.

use ah_background::{LauncherController, LauncherMode};
use slint::platform::{Key, WindowEvent};

fn press(controller: &LauncherController, text: impl Into<slint::SharedString>) {
    controller
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.into() });
}

fn release(controller: &LauncherController, text: impl Into<slint::SharedString>) {
    controller
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text: text.into() });
}

/// The platform shortcut chord: Ctrl+, (Slint reports Cmd as Control on
/// macOS).
fn press_options_shortcut(controller: &LauncherController) {
    press(controller, Key::Control);
    press(controller, ",");
    release(controller, ",");
    release(controller, Key::Control);
}

#[test]
fn test_launcher_options_shortcut_opens_panel() {
    i_slint_backend_testing::init_no_event_loop();
    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");
    assert_eq!(controller.panel_kind_for_test(), "");

    press_options_shortcut(&controller);
    assert_eq!(controller.panel_kind_for_test(), "task-options");
    assert!(controller.is_visible());

    // The same chord toggles it closed.
    controller.invoke_panel_close_for_test();
    assert_eq!(controller.panel_kind_for_test(), "");

    // Chat mode opens its own options.
    controller.show_entry_mode(LauncherMode::WebChat).expect("chat mode");
    press_options_shortcut(&controller);
    assert_eq!(controller.panel_kind_for_test(), "chat-options");
    controller.invoke_panel_close_for_test();

    // The comma alone, or another chord, types text and opens nothing.
    press(&controller, ",");
    release(&controller, ",");
    assert_eq!(controller.panel_kind_for_test(), "");
}

#[test]
fn test_escape_closes_autocomplete_then_picker_then_panel_then_launcher() {
    i_slint_backend_testing::init_no_event_loop();
    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    let layers = |controller: &LauncherController| {
        (
            controller.autocomplete_visible_for_test(),
            controller.panel_kind_for_test(),
            controller.is_visible()
                && controller.animation_phase_for_test()
                    != ah_background::LauncherAnimationPhase::Hiding,
        )
    };

    // Layer 1: an autocomplete over the prompt. Esc closes it and nothing
    // else: the launcher stays.
    controller.set_prompt_text_for_test("open @view");
    controller.invoke_prompt_changed_for_test("open @view");
    assert_eq!(layers(&controller), (true, String::new(), true));
    press(&controller, Key::Escape);
    assert_eq!(
        layers(&controller),
        (false, String::new(), true),
        "first Esc closes the autocomplete only"
    );

    // Opening a panel dismisses an autocomplete (the two never show
    // together, so the PRD's order of the first two layers holds by
    // construction); check that, then the remaining layers: the options
    // panel with its repository picker nested in it.
    controller.invoke_prompt_changed_for_test("open @view");
    assert!(controller.autocomplete_visible_for_test());
    press_options_shortcut(&controller);
    assert_eq!(
        layers(&controller),
        (false, "task-options".to_owned(), true)
    );
    controller.invoke_panel_activate_for_test("repository");
    assert_eq!(layers(&controller), (false, "repository".to_owned(), true));

    // Layer 2: the nested picker goes back to the panel.
    press(&controller, Key::Escape);
    assert_eq!(
        layers(&controller),
        (false, "task-options".to_owned(), true),
        "second Esc closes the picker only"
    );
    // Layer 3: the panel.
    press(&controller, Key::Escape);
    assert_eq!(
        layers(&controller),
        (false, String::new(), true),
        "third Esc closes the panel only"
    );
    // Layer 4: the launcher.
    press(&controller, Key::Escape);
    assert_eq!(
        layers(&controller),
        (false, String::new(), false),
        "fourth Esc dismisses the launcher"
    );
}

#[test]
fn test_launcher_position_survives_hide_show() {
    i_slint_backend_testing::init_no_event_loop();
    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("first show places the window");
    assert_eq!(
        controller.launcher_placements_for_test(),
        1,
        "the first show places the window"
    );

    // The user drags it elsewhere (the testing backend keeps no window
    // position, so the placement count is what shows whether the launcher
    // would move it back: the window manager keeps a hidden window's
    // position, the launcher must not overwrite it).
    controller.window().set_position(slint::PhysicalPosition::new(321, 123));

    for round in 1..=3 {
        controller.hide().expect("hide");
        controller.complete_hide_animation_for_test();
        assert!(!controller.is_visible());
        if round % 2 == 0 {
            controller.handle_hotkey_activated().expect("hotkey show");
        } else {
            controller.show().expect("show again");
        }
        assert!(controller.is_visible());
        assert_eq!(
            controller.launcher_placements_for_test(),
            1,
            "show number {} did not place the window again",
            round + 1
        );
    }
}

#[test]
fn test_launcher_prompt_survives_mode_switch() {
    i_slint_backend_testing::init_no_event_loop();
    let controller = LauncherController::new_for_test().expect("create launcher");
    controller.show().expect("show launcher");

    // Coding selections: agents, repository and branch.
    controller.invoke_panel_toggle_for_test("agents");
    controller.invoke_panel_activate_for_test("agent:claude-code");
    controller.invoke_panel_adjust_for_test("agent:claude-code", 1);
    controller.invoke_panel_activate_for_test("agent:codex");
    controller.invoke_panel_toggle_for_test("task-options");
    controller.invoke_panel_activate_for_test("repository");
    controller.invoke_panel_activate_for_test("repo:dotfiles");
    controller.invoke_panel_activate_for_test("branch");
    controller.invoke_panel_activate_for_test("branch:nix");
    controller.invoke_panel_close_for_test();
    let agents = controller.toolbar_summary_for_test().0;
    assert_eq!(agents, "Claude Code ×2");
    assert_eq!(controller.selected_repo_for_test(), "dotfiles");
    assert_eq!(controller.selected_branch_for_test(), "nix");

    let draft = "refactor the tray menu\nand keep the tests";
    controller.set_prompt_text_for_test(draft);

    // Chat, through the real hotkey path, then back to task mode.
    controller.show_entry_mode(LauncherMode::WebChat).expect("chat mode");
    assert_eq!(controller.launcher_mode_for_test(), LauncherMode::WebChat);
    assert_eq!(controller.prompt_text_for_test(), draft, "kept in chat");
    controller.show_entry_mode(LauncherMode::CodingTask).expect("task mode");
    assert_eq!(
        controller.launcher_mode_for_test(),
        LauncherMode::CodingTask
    );

    assert_eq!(
        controller.prompt_text_for_test(),
        draft,
        "kept after return"
    );
    assert_eq!(controller.toolbar_summary_for_test().0, agents);
    assert_eq!(controller.selected_repo_for_test(), "dotfiles");
    assert_eq!(controller.selected_branch_for_test(), "nix");

    // And through the mode control in the window itself.
    let height = controller.window_logical_height_for_test();
    let click = |x: f32, y: f32| {
        let position = slint::LogicalPosition::new(x, y);
        controller.window().dispatch_event(WindowEvent::PointerPressed {
            position,
            button: slint::platform::PointerEventButton::Left,
        });
        controller.window().dispatch_event(WindowEvent::PointerReleased {
            position,
            button: slint::platform::PointerEventButton::Left,
        });
    };
    click(100.0, height - 28.0);
    assert_eq!(controller.launcher_mode_for_test(), LauncherMode::WebChat);
    assert_eq!(
        controller.prompt_text_for_test(),
        draft,
        "kept after the Chat segment"
    );
}
