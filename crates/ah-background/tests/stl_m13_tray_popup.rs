// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M13: the tray opens the Fleet popup
//! (specs/Fleet-Balance/Fleet-Popup.md § Opening and closing, § Window).
//!
//! What is real and what is not:
//! - The menu, the click mapping, the popup controller, the popup window
//!   (`ui/fleet_popup.slint`) and the anchoring function are the production
//!   code. The window runs on Slint's own testing backend
//!   (`init_no_event_loop`), which has no window server: key events and the
//!   window's deactivation (`WindowEvent::WindowActiveChanged(false)`, what
//!   the winit backend dispatches when the window manager takes focus away)
//!   are dispatched to the real window, and Slint's mock clock drives its
//!   timers.
//! - The monitors of the anchoring test are data: the function is pure, and
//!   the arrangements (a top bar, a bottom taskbar, a side panel, mixed
//!   scales) are the inputs a real desktop would hand it.
//! - The hotkey registrar is a recording stand-in for the OS hotkey manager
//!   (`HotKeyRegistrar` is the OS boundary): a headless test host cannot
//!   register or press a global shortcut, and the assertion is precisely
//!   what is registered. Parsing, the request list, the press mapping and the
//!   toggle are the production code.
//! - The Linux StatusNotifierItem path (Activate, ContextMenu) is tested
//!   end to end in `linux_sni_tray.rs`.

use std::{cell::RefCell, rc::Rc, sync::mpsc, time::Duration};

use ah_background::{
    FleetPopupController, MonitorArea, PopupInput, PopupTarget, ScreenPoint, ScreenRect,
    TrayAnchor, anchor_popup, apply_tray_popup_action,
    shortcuts::{
        HotKeyRegistrar, POPUP_HOTKEY_ENV_VAR, RegistrarError, ShortcutKind, parse_popup_hotkey,
        popup_hotkey_activates, register_startup_shortcuts, with_popup_hotkey,
    },
    tray::{
        TRAY_MENU_FLEET_OVERVIEW_ID, TrayAction, TrayInput, TrayMenuEntry, TrayMenuSections,
        TrayMouseButton, TrayMouseButtonState, TrayUpdate, action_for_tray_input,
        menu_opens_on_left_click, tray_menu_entries,
    },
};
use global_hotkey::{HotKeyState, hotkey::HotKey};
use slint::{
    ComponentHandle,
    platform::{Key, WindowEvent},
};

const NOW_MS: i64 = 1_800_000_000_000;

fn input() -> PopupInput {
    PopupInput::without_reads(NOW_MS)
}

fn window(controller: &FleetPopupController) -> ah_background::FleetPopupWindow {
    controller
        .window_weak()
        .and_then(|weak| weak.upgrade())
        .expect("the popup window")
}

fn first_item(entries: &[TrayMenuEntry]) -> (&str, &str, bool) {
    entries
        .iter()
        .find_map(|entry| match entry {
            TrayMenuEntry::Item {
                id, label, enabled, ..
            } => Some((id.as_str(), label.as_str(), *enabled)),
            TrayMenuEntry::Separator => None,
        })
        .expect("the menu has items")
}

#[test]
fn test_tray_menu_first_item_is_fleet_overview() {
    i_slint_backend_testing::init_no_event_loop();
    let full = TrayMenuSections {
        listening: Some(ah_background::tray::ListeningMenu {
            enabled: true,
            phrase: "Harbor, please".to_owned(),
            managed: false,
        }),
        ..TrayMenuSections::default()
    };
    for sections in [TrayMenuSections::default(), full] {
        let entries = tray_menu_entries(&sections);
        assert!(
            matches!(entries.first(), Some(TrayMenuEntry::Item { .. })),
            "the menu starts with an item, not a separator: {entries:?}"
        );
        let (id, label, enabled) = first_item(&entries);
        assert_eq!(label, "Fleet overview…");
        assert_eq!(id, TRAY_MENU_FLEET_OVERVIEW_ID);
        assert!(enabled);
    }

    // Its action opens the popup.
    let action = action_for_tray_input(&TrayInput::MenuItem {
        id: TRAY_MENU_FLEET_OVERVIEW_ID.to_owned(),
    })
    .expect("the item maps to an action");
    assert_eq!(action, TrayAction::OpenPopup(TrayAnchor::default()));
    let controller = FleetPopupController::new(Duration::from_secs(300));
    let open = apply_tray_popup_action(&controller, &action, &input())
        .expect("a popup action")
        .expect("opened");
    assert!(open && controller.is_visible());
    // Choosing it again while open leaves it open (it opens, never toggles).
    let open = apply_tray_popup_action(&controller, &action, &input())
        .expect("a popup action")
        .expect("opened");
    assert!(open && controller.is_visible());

    // The primary click toggles the popup on every platform; the secondary
    // click is the menu, which the platform opens (Fleet-Popup.md's table).
    let click = |button, state| TrayInput::IconClick { button, state };
    assert_eq!(
        action_for_tray_input(&click(TrayMouseButton::Left, TrayMouseButtonState::Up)),
        Some(TrayAction::TogglePopup(TrayAnchor::default()))
    );
    assert_eq!(
        action_for_tray_input(&click(TrayMouseButton::Right, TrayMouseButtonState::Up)),
        None
    );
    assert!(!menu_opens_on_left_click());
}

#[test]
fn test_popup_closes_on_esc_second_click_and_focus_loss() {
    i_slint_backend_testing::init_no_event_loop();
    let controller = FleetPopupController::new(Duration::from_secs(300));
    let anchor = TrayAnchor::default();

    // Esc.
    assert!(controller.toggle(&input(), &anchor).expect("open"));
    assert!(controller.is_visible());
    window(&controller).window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Escape.into(),
    });
    assert!(!controller.is_visible(), "Esc closes the popup");

    // A second click on the icon.
    assert!(controller.toggle(&input(), &anchor).expect("open"));
    assert!(controller.is_visible());
    assert!(!controller.toggle(&input(), &anchor).expect("close"));
    assert!(!controller.is_visible(), "a second click closes the popup");

    // Focus loss.
    assert!(controller.toggle(&input(), &anchor).expect("open"));
    window(&controller)
        .window()
        .dispatch_event(WindowEvent::WindowActiveChanged(false));
    assert!(!controller.is_visible(), "focus loss closes the popup");
    // A click on the icon is what took the focus away: it arrives right
    // after and is the second click, so the popup stays closed.
    assert!(!controller.toggle(&input(), &anchor).expect("stay closed"));
    assert!(!controller.is_visible());
    // A later click opens it again.
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(1));
    assert!(controller.toggle(&input(), &anchor).expect("open"));
    assert!(controller.is_visible());

    // Focus loss while a row (not the window's key scope) has the focus.
    window(&controller).window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Tab.into(),
    });
    window(&controller)
        .window()
        .dispatch_event(WindowEvent::WindowActiveChanged(false));
    assert!(
        !controller.is_visible(),
        "focus loss on a row closes the popup"
    );

    // After an action has started: the handler runs, then the popup closes.
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(1));
    let chosen: Rc<RefCell<Vec<PopupTarget>>> = Rc::default();
    controller.on_target({
        let chosen = Rc::clone(&chosen);
        move |target| chosen.borrow_mut().push(target)
    });
    assert!(controller.toggle(&input(), &anchor).expect("open"));
    let wake = controller
        .targets()
        .iter()
        .position(|target| *target == PopupTarget::WakeDaemon)
        .expect("the empty popup has the Wake button");
    window(&controller).invoke_activate(wake as i32);
    assert_eq!(*chosen.borrow(), vec![PopupTarget::WakeDaemon]);
    assert!(!controller.is_visible(), "an action closes the popup");
}

/// A 1920×1080 monitor at scale 1 with a 25 px top bar, a 2560×1440 monitor
/// at scale 2 to its right with a 48 px bottom taskbar, and a 1920×1080
/// monitor under the first with a 64 px left side panel.
fn monitors() -> Vec<MonitorArea> {
    let rect = |x, y, width, height| ScreenRect {
        x,
        y,
        width,
        height,
    };
    vec![
        MonitorArea {
            bounds: rect(0, 0, 1920, 1080),
            work_area: rect(0, 25, 1920, 1055),
            scale: 1.0,
        },
        MonitorArea {
            bounds: rect(1920, 0, 2560, 1440),
            work_area: rect(1920, 0, 2560, 1392),
            scale: 2.0,
        },
        MonitorArea {
            bounds: rect(0, 1080, 1920, 1080),
            work_area: rect(64, 1080, 1856, 1080),
            scale: 1.0,
        },
    ]
}

const POPUP: (f32, f32) = (360.0, 560.0);

#[derive(Debug, Clone, Copy)]
enum Side {
    Below,
    Above,
    Right,
}

fn placed(anchor: &TrayAnchor, monitor: usize) -> ScreenRect {
    let monitors = monitors();
    let at = anchor_popup(anchor, &monitors, POPUP).expect("placed");
    let scale = monitors[monitor].scale;
    ScreenRect {
        x: at.x,
        y: at.y,
        width: (f64::from(POPUP.0) * scale).round() as u32,
        height: (f64::from(POPUP.1) * scale).round() as u32,
    }
}

#[test]
fn test_popup_anchors_inside_the_icon_monitor_work_area() {
    let icon = |x, y, width, height| TrayAnchor {
        icon: Some(ScreenRect {
            x,
            y,
            width,
            height,
        }),
        pointer: None,
    };
    // Icons at each edge of each kind of bar, on each monitor.
    let cases = [
        ("top bar, right end", icon(1880, 0, 24, 25), 0, Side::Below),
        ("top bar, left end", icon(0, 0, 24, 25), 0, Side::Below),
        ("top bar, middle", icon(950, 0, 24, 25), 0, Side::Below),
        (
            "taskbar, right end",
            icon(4430, 1392, 48, 48),
            1,
            Side::Above,
        ),
        (
            "taskbar, left end",
            icon(1920, 1392, 48, 48),
            1,
            Side::Above,
        ),
        ("side panel, bottom", icon(8, 2100, 48, 48), 2, Side::Right),
        ("side panel, top", icon(8, 1084, 48, 48), 2, Side::Right),
    ];
    let monitors = monitors();
    for (name, anchor, monitor, side) in cases {
        let popup = placed(&anchor, monitor);
        let work = monitors[monitor].work_area;
        let icon = anchor.icon.expect("icon");
        assert!(
            work.contains_rect(&popup),
            "{name}: {popup:?} inside the work area {work:?}"
        );
        match side {
            Side::Below => assert!(popup.y >= icon.bottom(), "{name}: below {popup:?}"),
            Side::Above => assert!(popup.bottom() <= icon.y, "{name}: above {popup:?}"),
            Side::Right => assert!(popup.x >= icon.right(), "{name}: beside {popup:?}"),
        }
        if !matches!(side, Side::Right) {
            // As near the icon as the work area allows.
            let gap = if matches!(side, Side::Below) {
                popup.y - icon.bottom()
            } else {
                icon.y - popup.bottom()
            };
            assert!(gap <= 25, "{name}: next to the icon ({gap} px away)");
        }
    }

    // The scale of the icon's monitor sizes the popup: 720×1120 on the
    // second monitor, its bottom on the taskbar's top.
    let popup = placed(&icon(4430, 1392, 48, 48), 1);
    assert_eq!(
        (popup.width, popup.height, popup.bottom()),
        (720, 1120, 1392)
    );
    assert_eq!(popup.right(), 4480, "clamped to the right edge");

    // Unreported icon position: at the pointer.
    let pointer = TrayAnchor {
        icon: None,
        pointer: Some(ScreenPoint { x: 1000, y: 30 }),
    };
    let popup = placed(&pointer, 0);
    assert!(monitors[0].work_area.contains_rect(&popup));
    assert!(
        popup.y >= 30 && popup.y <= 31,
        "{popup:?} just below the pointer"
    );
    assert!(
        popup.x <= 1000 && popup.right() >= 1000,
        "{popup:?} under the pointer"
    );
    let pointer = TrayAnchor {
        icon: None,
        pointer: Some(ScreenPoint { x: 3000, y: 1430 }),
    };
    let popup = placed(&pointer, 1);
    assert!(monitors[1].work_area.contains_rect(&popup), "{popup:?}");
    assert!(
        popup.bottom() <= 1430,
        "{popup:?} above a pointer on the taskbar"
    );

    // An icon centre in no monitor (between them) goes to the nearest one.
    let popup = placed(&icon(1900, -40, 10, 10), 0);
    assert!(monitors[0].work_area.contains_rect(&popup), "{popup:?}");

    // Nothing reported: the top-right corner of the first work area.
    let popup = placed(&TrayAnchor::default(), 0);
    assert_eq!((popup.x, popup.y), (1920 - 360, 25));

    // No monitor known: the window manager places it.
    assert_eq!(anchor_popup(&icon(0, 0, 24, 24), &[], POPUP), None);
}

/// Records what the production code asks the OS to register.
#[derive(Default)]
struct RecordingRegistrar {
    registered: RefCell<Vec<HotKey>>,
}

impl HotKeyRegistrar for RecordingRegistrar {
    fn register(&self, hotkey: HotKey) -> Result<(), RegistrarError> {
        self.registered.borrow_mut().push(hotkey);
        Ok(())
    }

    fn unregister(&self, hotkey: HotKey) {
        self.registered.borrow_mut().retain(|have| *have != hotkey);
    }
}

fn register(value: Option<&str>) -> (RecordingRegistrar, Option<HotKey>, Vec<String>) {
    let registrar = RecordingRegistrar::default();
    let mut diagnostics = Vec::new();
    let popup = match parse_popup_hotkey(value) {
        Ok(popup) => popup,
        Err(diagnostic) => {
            diagnostics.push(diagnostic);
            None
        }
    };
    let (tray_tx, _tray_rx) = mpsc::channel::<TrayUpdate>();
    let outcome = register_startup_shortcuts(
        &registrar,
        &with_popup_hotkey(Vec::new(), popup),
        &tray_tx,
        &mut |line| diagnostics.push(line),
    );
    if let Some(popup) = popup {
        assert_eq!(outcome.registered, vec![(ShortcutKind::FleetPopup, popup)]);
    }
    (registrar, popup, diagnostics)
}

#[test]
fn test_popup_hotkey_toggles_the_popup() {
    i_slint_backend_testing::init_no_event_loop();

    // Unset (or blank): nothing is registered, nothing is said.
    for value in [None, Some(""), Some("  ")] {
        let (registrar, popup, diagnostics) = register(value);
        assert_eq!(popup, None);
        assert!(registrar.registered.borrow().is_empty(), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }

    // Invalid: a diagnostic naming the variable, nothing registered.
    let (registrar, popup, diagnostics) = register(Some("ctrl+nonsense"));
    assert_eq!(popup, None);
    assert!(registrar.registered.borrow().is_empty());
    assert!(
        diagnostics.len() == 1 && diagnostics[0].contains(POPUP_HOTKEY_ENV_VAR),
        "{diagnostics:?}"
    );

    // Set: registered once, and each press toggles the popup.
    let (registrar, popup, diagnostics) = register(Some("ctrl+alt+KeyF"));
    let hotkey = popup.expect("parsed");
    assert_eq!(*registrar.registered.borrow(), vec![hotkey]);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    // The launcher's shortcuts are kept when the popup's is added.
    let launcher: HotKey = "ctrl+shift+Space".parse().expect("launcher hotkey");
    assert_eq!(
        with_popup_hotkey(vec![(ShortcutKind::Coding, launcher)], popup),
        vec![
            (ShortcutKind::Coding, launcher),
            (ShortcutKind::FleetPopup, hotkey)
        ]
    );

    let controller = FleetPopupController::new(Duration::from_secs(300));
    let toggle = |id: u32, state: HotKeyState| {
        if popup_hotkey_activates(popup, id, state) {
            let action = TrayAction::TogglePopup(TrayAnchor::default());
            apply_tray_popup_action(&controller, &action, &input())
                .expect("a popup action")
                .expect("toggled");
        }
    };
    toggle(hotkey.id(), HotKeyState::Pressed);
    assert!(controller.is_visible(), "the first press opens the popup");
    toggle(hotkey.id(), HotKeyState::Released);
    assert!(controller.is_visible(), "a release does nothing");
    toggle(launcher.id(), HotKeyState::Pressed);
    assert!(controller.is_visible(), "another shortcut does nothing");
    toggle(hotkey.id(), HotKeyState::Pressed);
    assert!(!controller.is_visible(), "the second press closes it");
    assert!(!popup_hotkey_activates(
        None,
        hotkey.id(),
        HotKeyState::Pressed
    ));
}
