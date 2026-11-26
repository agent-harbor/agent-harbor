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
//! - The anchoring test first gives the pure function data monitors (a top
//!   bar, a bottom taskbar, left and right side panels, mixed scales), the
//!   inputs a real desktop would hand it. On Linux it then runs the real
//!   path with nothing faked: a child process (this test binary again) opens
//!   the popup on Slint's winit backend against the test's own Xvfb, whose
//!   root window carries a `_NET_WORKAREA` the test sets, as a window
//!   manager with a right-hand panel would; `open_anchored` asks winit for
//!   the monitors and X11 for the work area, and the child reports where the
//!   window went. A child process because the Slint platform is chosen once
//!   per process and the other tests use the testing backend.
//! - The hotkey registrar is a recording stand-in for the OS hotkey manager
//!   (`HotKeyRegistrar` is the OS boundary): a headless test host cannot
//!   register or press a global shortcut, and the assertion is precisely
//!   what is registered. The events are `GlobalHotKeyEvent` values as the
//!   manager delivers them. Reading `AH_BACKGROUND_POPUP_HOTKEY` (through
//!   the lookup `lib.rs` passes `std::env::var`), the request list, the
//!   event mapping both hotkey paths use and the toggle are the production
//!   code.
//! - The Linux StatusNotifierItem path (Activate, ContextMenu) is tested
//!   end to end in `linux_sni_tray.rs`.

use std::{cell::RefCell, rc::Rc, sync::mpsc, time::Duration};

use ah_background::{
    FleetPopupController, LauncherMode, MonitorArea, PopupInput, PopupTarget, ScreenPoint,
    ScreenRect, TrayAnchor, anchor_popup, apply_tray_popup_action,
    shortcuts::{
        HotKeyRegistrar, POPUP_HOTKEY_ENV_VAR, RegistrarError, ShortcutCommand, ShortcutKind,
        StartupShortcuts,
    },
    tray::{
        TRAY_MENU_FLEET_OVERVIEW_ID, TrayAction, TrayInput, TrayMenuEntry, TrayMenuSections,
        TrayMouseButton, TrayMouseButtonState, TrayUpdate, action_for_tray_input,
        menu_opens_on_left_click, tray_menu_entries,
    },
};
use global_hotkey::{GlobalHotKeyEvent, HotKeyState, hotkey::HotKey};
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
/// at scale 2 to its right with a 48 px bottom taskbar, a 1920×1080 monitor
/// under the first with a 64 px left side panel, and a 1920×1080 monitor
/// left of the first with a 64 px right side panel.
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
        MonitorArea {
            bounds: rect(-1920, 0, 1920, 1080),
            work_area: rect(-1920, 0, 1856, 1080),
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
    Left,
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
    #[cfg(target_os = "linux")]
    if std::env::var_os(x11::ANCHOR_CHILD_ENV).is_some() {
        x11::open_anchored_on_winit();
        return;
    }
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
        (
            "right side panel, middle",
            icon(-56, 500, 48, 48),
            3,
            Side::Left,
        ),
        ("right side panel, top", icon(-56, 4, 48, 48), 3, Side::Left),
        (
            "right side panel, bottom",
            icon(-56, 1028, 48, 48),
            3,
            Side::Left,
        ),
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
            Side::Left => assert!(popup.right() <= icon.x, "{name}: beside {popup:?}"),
        }
        if matches!(side, Side::Left | Side::Right) {
            // Against the panel.
            let gap = if matches!(side, Side::Right) {
                popup.x - icon.right()
            } else {
                icon.x - popup.right()
            };
            assert!(gap <= 8, "{name}: next to the icon ({gap} px away)");
        } else {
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

    // The production path: `open_anchored` with the monitors and the work
    // area the platform reports.
    #[cfg(target_os = "linux")]
    x11::popup_opens_beside_a_right_panel_of_the_real_work_area();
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

/// The process's shortcuts with `AH_BACKGROUND_POPUP_HOTKEY` set to
/// `value` (and quick-launch off, so only the popup's can be registered),
/// registered as `lib.rs` registers them.
fn register(value: Option<&str>) -> (RecordingRegistrar, StartupShortcuts, Vec<String>) {
    let registrar = RecordingRegistrar::default();
    let mut diagnostics = Vec::new();
    let env = |name: &str| (name == POPUP_HOTKEY_ENV_VAR).then(|| value.map(str::to_owned))?;
    let launcher: HotKey = "ctrl+shift+Space".parse().expect("launcher hotkey");
    let shortcuts = StartupShortcuts::new(
        false,
        vec![(ShortcutKind::Coding, launcher)],
        &env,
        &mut |line| diagnostics.push(line),
    );
    let (tray_tx, _tray_rx) = mpsc::channel::<TrayUpdate>();
    let outcome = shortcuts.register(&registrar, &tray_tx, &mut |line| diagnostics.push(line));
    assert_eq!(outcome.registered, shortcuts.requested());
    // Only the popup's and the quick-launch note are about this test.
    diagnostics.retain(|line| !line.contains("quick-launch"));
    (registrar, shortcuts, diagnostics)
}

fn popup_hotkey(shortcuts: &StartupShortcuts) -> Option<HotKey> {
    shortcuts
        .requested()
        .iter()
        .find(|(kind, _)| *kind == ShortcutKind::FleetPopup)
        .map(|(_, hotkey)| *hotkey)
}

#[test]
fn test_popup_hotkey_toggles_the_popup() {
    i_slint_backend_testing::init_no_event_loop();

    // Unset (or blank): nothing is registered, nothing is said.
    for value in [None, Some(""), Some("  ")] {
        let (registrar, shortcuts, diagnostics) = register(value);
        assert_eq!(popup_hotkey(&shortcuts), None);
        assert!(registrar.registered.borrow().is_empty(), "{value:?}");
        assert!(diagnostics.is_empty(), "{value:?}: {diagnostics:?}");
    }

    // Invalid: a diagnostic naming the variable, nothing registered.
    let (registrar, shortcuts, diagnostics) = register(Some("ctrl+nonsense"));
    assert_eq!(popup_hotkey(&shortcuts), None);
    assert!(registrar.registered.borrow().is_empty());
    assert!(
        diagnostics.len() == 1 && diagnostics[0].contains(POPUP_HOTKEY_ENV_VAR),
        "{diagnostics:?}"
    );

    // Set: registered once even with quick-launch off, and each press toggles
    // the popup.
    let (registrar, shortcuts, diagnostics) = register(Some("ctrl+alt+KeyF"));
    let hotkey: HotKey = "ctrl+alt+KeyF".parse().expect("hotkey");
    assert_eq!(popup_hotkey(&shortcuts), Some(hotkey));
    assert_eq!(*registrar.registered.borrow(), vec![hotkey]);
    assert!(diagnostics.is_empty(), "{diagnostics:?}");

    // With quick-launch on, the launcher's shortcuts are kept beside it.
    let launcher: HotKey = "ctrl+shift+Space".parse().expect("launcher hotkey");
    let both = StartupShortcuts::new(
        true,
        vec![(ShortcutKind::Coding, launcher)],
        &|name| (name == POPUP_HOTKEY_ENV_VAR).then(|| "ctrl+alt+KeyF".to_owned()),
        &mut |line| panic!("no diagnostic expected: {line}"),
    );
    assert_eq!(
        both.requested(),
        [
            (ShortcutKind::Coding, launcher),
            (ShortcutKind::FleetPopup, hotkey)
        ]
    );
    let event = |hotkey: HotKey, state| GlobalHotKeyEvent {
        id: hotkey.id(),
        state,
    };
    assert_eq!(
        both.command_for(event(launcher, HotKeyState::Pressed)),
        Some(ShortcutCommand::OpenLauncher(LauncherMode::CodingTask))
    );

    // The events the OS hotkey manager delivers, through the mapping its
    // handler in `lib.rs` uses, toggle the popup.
    let controller = FleetPopupController::new(Duration::from_secs(300));
    let deliver = |shortcuts: &StartupShortcuts, hotkey: HotKey, state| match shortcuts
        .command_for(event(hotkey, state))
    {
        Some(ShortcutCommand::Popup(action)) => {
            apply_tray_popup_action(&controller, &action, &input())
                .expect("a popup action")
                .expect("toggled");
        }
        Some(other) => panic!("not the popup's: {other:?}"),
        None => {}
    };
    deliver(&shortcuts, hotkey, HotKeyState::Pressed);
    assert!(controller.is_visible(), "the first press opens the popup");
    deliver(&shortcuts, hotkey, HotKeyState::Released);
    assert!(controller.is_visible(), "a release does nothing");
    deliver(&shortcuts, launcher, HotKeyState::Pressed);
    assert!(controller.is_visible(), "another shortcut does nothing");
    deliver(&shortcuts, hotkey, HotKeyState::Pressed);
    assert!(!controller.is_visible(), "the second press closes it");
    // Unset: the same press is nobody's.
    let (_, unset, _) = register(None);
    assert_eq!(unset.command_for(event(hotkey, HotKeyState::Pressed)), None);

    // The Wayland portal path binds the popup's shortcut under its portal id
    // and maps that id's activation to the same toggle.
    #[cfg(target_os = "linux")]
    {
        use ah_background::shortcuts::{portal_shortcut, portal_shortcut_command};
        let (id, _description) = portal_shortcut(ShortcutKind::FleetPopup);
        assert_eq!(
            portal_shortcut_command(id, true),
            Some(ShortcutCommand::Popup(TrayAction::TogglePopup(
                TrayAnchor::default()
            )))
        );
        assert_eq!(portal_shortcut_command(id, false), None);
    }
}

/// The real anchoring path on X11 (see the header).
#[cfg(target_os = "linux")]
mod x11 {
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        time::Duration,
    };

    use ah_background::{
        FleetPopupController, ScreenPoint, ScreenRect, TrayAnchor,
        fleet_popup::work_area::{x11_desktop_work_area, x11_monitor_work_area},
        popup_width,
    };
    use ah_process_output::ReliableOutput;
    use slint::ComponentHandle;
    use x11rb::{
        connection::Connection,
        protocol::xproto::{AtomEnum, ConnectionExt, PropMode},
        wrapper::ConnectionExt as _,
    };

    /// Set in the child: the file it writes `x y width height` of the
    /// popup window to.
    pub const ANCHOR_CHILD_ENV: &str = "AH_STL_M13_ANCHOR_CHILD";
    const TEST_NAME: &str = "test_popup_anchors_inside_the_icon_monitor_work_area";
    /// The Xvfb screen, and a 64 px panel on its right edge.
    const SCREEN: (u32, u32) = (1920, 1080);
    const WORK_AREA: ScreenRect = ScreenRect {
        x: 0,
        y: 0,
        width: 1856,
        height: 1080,
    };
    /// A click on the panel; a StatusNotifierItem host reports only this.
    const POINTER: ScreenPoint = ScreenPoint { x: 1890, y: 540 };

    /// An Xvfb owned by the test (never a display the session has), killed
    /// when dropped.
    pub struct Xvfb {
        child: Child,
        pub display: String,
    }

    impl Drop for Xvfb {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    pub fn start_xvfb() -> Xvfb {
        let screen = format!("{}x{}x24", SCREEN.0, SCREEN.1);
        let mut child = Command::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", &screen])
            // `-noreset`: the root window keeps the properties the test sets
            // after the test's own connection closes.
            .args(["-nolisten", "tcp", "-noreset"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("start Xvfb (the Linux host needs it)");
        // `-displayfd 1` writes the chosen display number to stdout.
        let mut number = String::new();
        BufReader::new(child.stdout.take().expect("xvfb stdout"))
            .read_line(&mut number)
            .expect("read the display number");
        let number = number.trim().to_owned();
        assert!(
            !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()),
            "display {number:?}"
        );
        Xvfb {
            child,
            display: format!(":{number}"),
        }
    }

    /// Sets a CARDINAL[] property on the root window, as a window manager
    /// does for `_NET_WORKAREA` and `_NET_CURRENT_DESKTOP`.
    pub fn set_root_cardinals(display: &str, name: &str, values: &[u32]) {
        let (connection, screen) = x11rb::connect(Some(display)).expect("connect to Xvfb");
        let root = connection.setup().roots[screen].root;
        let atom = connection
            .intern_atom(false, name.as_bytes())
            .expect("intern")
            .reply()
            .expect("atom")
            .atom;
        connection
            .change_property32(PropMode::REPLACE, root, atom, AtomEnum::CARDINAL, values)
            .expect("change property")
            .check()
            .expect("property set");
    }

    /// The parent half: an Xvfb whose window manager reports a right-hand
    /// panel, and the child that opens the popup on it.
    pub fn popup_opens_beside_a_right_panel_of_the_real_work_area() {
        let xvfb = start_xvfb();
        let w = &WORK_AREA;
        set_root_cardinals(&xvfb.display, "_NET_WORKAREA", &[0, 0, w.width, w.height]);
        let scratch = tempfile::tempdir().expect("scratch dir");
        let report = scratch.path().join("anchored");
        let output = Command::new(std::env::current_exe().expect("test binary"))
            .args([TEST_NAME, "--exact", "--nocapture", "--test-threads=1"])
            .env(ANCHOR_CHILD_ENV, &report)
            .env("DISPLAY", &xvfb.display)
            .env("WINIT_X11_SCALE_FACTOR", "1")
            .env_remove("WAYLAND_DISPLAY")
            .reliable_output()
            .expect("run the child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success(),
            "child failed: {}\n{stdout}\n{stderr}",
            output.status
        );
        let numbers: Vec<i64> = std::fs::read_to_string(&report)
            .unwrap_or_else(|err| panic!("no report from the child ({err}):\n{stdout}\n{stderr}"))
            .split_whitespace()
            .map(|n| n.parse().expect("a number"))
            .collect();
        let &[x, y, width, height] = numbers.as_slice() else {
            panic!("ANCHORED x y width height: {numbers:?}");
        };
        let popup = ScreenRect {
            x: x as i32,
            y: y as i32,
            width: width as u32,
            height: height as u32,
        };
        assert!(
            WORK_AREA.contains_rect(&popup),
            "{popup:?} inside the work area {WORK_AREA:?} the window manager reports \
             (not over its right-hand panel)"
        );
        assert!(
            popup.right() <= POINTER.x && POINTER.x - popup.right() <= 64,
            "{popup:?} beside the panel's click at {POINTER:?}\n{stderr}"
        );
    }

    /// The child half: the production `open_anchored` on Slint's winit
    /// backend (X11), reporting where the window is.
    pub fn open_anchored_on_winit() {
        use slint::winit_030::{
            SlintEvent,
            winit::{event_loop::EventLoop, platform::x11::EventLoopBuilderExtX11},
        };

        // As `main.rs` does: Slint's Linux appearance watcher talks D-Bus
        // through zbus, which needs an entered tokio runtime.
        let io_runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("tokio runtime");
        let _io_context = io_runtime.enter();
        let mut event_loop = EventLoop::<SlintEvent>::with_user_event();
        // libtest runs the test on a thread of its own.
        event_loop.with_x11().with_any_thread(true);
        slint::BackendSelector::new()
            .backend_name("winit".into())
            .with_winit_event_loop_builder(event_loop)
            .select()
            .expect("the winit backend");
        let controller = FleetPopupController::new(Duration::from_secs(300));
        let anchor = TrayAnchor {
            icon: None,
            pointer: Some(POINTER),
        };
        controller.open_anchored(&super::input(), &anchor).expect("open the popup");
        // winit creates the window, and the popup is placed, on a later turn
        // of the event loop: report once it has moved (or, after 3 s, where
        // it stands).
        let ticks = std::cell::Cell::new(0);
        let poll = slint::Timer::default();
        poll.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(20),
            move || {
                let window = super::window(&controller);
                let at = window.window().position();
                ticks.set(ticks.get() + 1);
                if (at.x, at.y) == (0, 0) && ticks.get() < 150 {
                    return;
                }
                let scale = window.window().scale_factor();
                let size = |logical: f32| (logical * scale).round() as i64;
                let report = std::env::var_os(ANCHOR_CHILD_ENV).expect("the report path");
                std::fs::write(
                    report,
                    format!(
                        "{} {} {} {}",
                        at.x,
                        at.y,
                        size(popup_width(&window)),
                        size(window.get_popup_height())
                    ),
                )
                .expect("write the report");
                slint::quit_event_loop().expect("quit");
            },
        );
        slint::run_event_loop_until_quit().expect("event loop");
    }

    #[test]
    fn test_x11_work_area_is_read_from_the_root_window() {
        let xvfb = start_xvfb();
        let display = Some(xvfb.display.as_str());
        // No window manager: no work area.
        assert_eq!(x11_desktop_work_area(display).expect("query"), None);

        // Two desktops, the second current: a top bar on the first, a left
        // panel on the second.
        set_root_cardinals(
            &xvfb.display,
            "_NET_WORKAREA",
            &[0, 25, 1920, 1055, 64, 0, 1856, 1080],
        );
        let second = ScreenRect {
            x: 64,
            y: 0,
            width: 1856,
            height: 1080,
        };
        set_root_cardinals(&xvfb.display, "_NET_CURRENT_DESKTOP", &[1]);
        assert_eq!(x11_desktop_work_area(display).expect("query"), Some(second));
        set_root_cardinals(&xvfb.display, "_NET_CURRENT_DESKTOP", &[0]);
        assert_eq!(
            x11_desktop_work_area(display).expect("query"),
            Some(ScreenRect {
                x: 0,
                y: 25,
                width: 1920,
                height: 1055
            })
        );

        // Clipped to each monitor: two 960 px halves of the screen, and a
        // monitor the work area misses (its bounds stand).
        let rect = |x, width| ScreenRect {
            x,
            y: 0,
            width,
            height: 1080,
        };
        assert_eq!(x11_monitor_work_area(rect(0, 960), second), rect(64, 896));
        assert_eq!(
            x11_monitor_work_area(rect(960, 960), second),
            rect(960, 960)
        );
        assert_eq!(
            x11_monitor_work_area(rect(1920, 960), second),
            rect(1920, 960)
        );

        // No X server to reach: an error, which the caller turns into the
        // bounds and a diagnostic.
        assert!(x11_desktop_work_area(Some("no-such-display")).is_err());
    }
}
