// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M4: `background.quick-launch-shortcuts` is read at startup, and off
//! means no global shortcut is registered while the launcher stays reachable
//! from the tray (specs/Slint-Tier1-Launcher-PRD.md, "Quick-launch mode").
//!
//! Mocks: one. `CountingRegistrar` stands in for the OS hotkey manager
//! (`GlobalHotKeyManager`) behind the `HotKeyRegistrar` seam. The real manager
//! needs the main thread of a GUI session and registers system-wide hotkeys,
//! which a test must not do; the fake only records every `register` call so
//! "no shortcut is registered" is observable. Everything else is real: the
//! configuration reader (`quick_launch_from`, over the JSON the real loader
//! produces), the startup selection (`requested_shortcuts`, the function the
//! run loop uses), the tray update channel, `TrayModel`, the menu entries and
//! the click mapping. The running loop itself needs a display and is covered
//! by the live pass (STL-M17).

use std::{cell::RefCell, sync::mpsc};

use ah_background::{
    TrayAction, TrayInput, action_for_tray_input,
    shortcuts::{
        HotKeyRegistrar, QUICK_LAUNCH_SHORTCUTS_KEY, RegistrarError, ShortcutKind,
        quick_launch_from, register_startup_shortcuts, requested_shortcuts,
    },
    tray::{
        TRAY_MENU_NEW_CHAT_ID, TRAY_MENU_NEW_TASK_ID, TrayMenuEntry, TrayModel, TrayUpdate,
        tray_menu_entries,
    },
    tray_activity::TraySettings,
};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};

fn all() -> Vec<(ShortcutKind, HotKey)> {
    let chord = Modifiers::SUPER | Modifiers::SHIFT;
    vec![
        (ShortcutKind::Coding, HotKey::new(Some(chord), Code::Space)),
        (ShortcutKind::WebChat, HotKey::new(Some(chord), Code::KeyC)),
        (
            ShortcutKind::HoldToTalk,
            HotKey::new(Some(chord), Code::KeyV),
        ),
    ]
}

#[derive(Default)]
struct CountingRegistrar {
    registered: RefCell<Vec<u32>>,
}

impl HotKeyRegistrar for CountingRegistrar {
    fn register(&self, hotkey: HotKey) -> Result<(), RegistrarError> {
        self.registered.borrow_mut().push(hotkey.id());
        Ok(())
    }

    fn unregister(&self, _hotkey: HotKey) {}
}

#[test]
fn test_quick_launch_off_registers_no_global_shortcuts() {
    // The configuration the loader produces for `background.quick-launch-shortcuts = false`.
    let config = serde_json::json!({ "background": { "quick-launch-shortcuts": false } });
    let quick_launch = quick_launch_from(&config);
    assert!(!quick_launch, "the saved false is read");

    let registrar = CountingRegistrar::default();
    let (tray_tx, tray_rx) = mpsc::channel::<TrayUpdate>();
    let mut diagnostics = Vec::new();
    let outcome = register_startup_shortcuts(
        &registrar,
        &requested_shortcuts(quick_launch, all()),
        &tray_tx,
        &mut |line| diagnostics.push(line),
    );
    drop(tray_tx);

    assert!(
        registrar.registered.borrow().is_empty(),
        "off registers nothing with the OS: {:?}",
        registrar.registered.borrow()
    );
    assert!(outcome.registered.is_empty() && outcome.failures.is_empty());
    assert!(
        diagnostics.is_empty(),
        "off is a configuration, not a fault: {diagnostics:?}"
    );

    // The tray still opens the launcher, and lists no failed shortcut.
    let mut model = TrayModel::new(false, TraySettings::default());
    for update in tray_rx.try_iter() {
        model.apply(update, 1_800_000_000_000);
    }
    assert!(model.menu_sections().shortcut_failures.is_empty());
    let entries = tray_menu_entries(&model.menu_sections());
    for (id, action) in [
        (TRAY_MENU_NEW_TASK_ID, TrayAction::NewTask),
        (TRAY_MENU_NEW_CHAT_ID, TrayAction::NewChat),
    ] {
        let enabled = entries.iter().any(|entry| {
            matches!(entry, TrayMenuEntry::Item { id: have, enabled: true, .. } if have == id)
        });
        assert!(enabled, "the menu keeps an enabled {id:?} row");
        assert_eq!(
            action_for_tray_input(&TrayInput::MenuItem { id: id.to_owned() }),
            Some(action)
        );
    }
}

#[test]
fn test_quick_launch_on_or_unset_registers_every_shortcut() {
    for config in [
        serde_json::json!({}),
        serde_json::json!({ "background": { "quick-launch-shortcuts": true } }),
    ] {
        let quick_launch = quick_launch_from(&config);
        assert!(quick_launch, "{config}: on by default and when set");
        let registrar = CountingRegistrar::default();
        let (tray_tx, _tray_rx) = mpsc::channel::<TrayUpdate>();
        let outcome = register_startup_shortcuts(
            &registrar,
            &requested_shortcuts(quick_launch, all()),
            &tray_tx,
            &mut |_| {},
        );
        assert_eq!(outcome.registered.len(), 3);
        assert_eq!(registrar.registered.borrow().len(), 3);
    }
}

#[test]
fn the_key_is_the_resident_mode_key() {
    assert_eq!(
        QUICK_LAUNCH_SHORTCUTS_KEY,
        ah_core::resident::ResidentMode::QuickLaunchShortcuts.config_key()
    );
}
