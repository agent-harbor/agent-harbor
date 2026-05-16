// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_tier1::{DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, LauncherController};
use slint::platform::{Key, WindowEvent};

#[test]
fn synthetic_hotkey_shows_window_and_dismisses_it() {
    i_slint_backend_testing::init_no_event_loop();

    let controller = LauncherController::new().expect("create launcher");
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

fn controller_window_size(controller: &LauncherController) -> slint::PhysicalSize {
    controller.window().size()
}
