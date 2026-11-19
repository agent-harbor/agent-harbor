// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M2: a global shortcut that cannot be registered degrades; it never
//! ends the process (specs/Slint-Tier1-Launcher-PRD.md, the hotkey-failure
//! requirement under "Platform hotkey diagnostics").
//!
//! Mocks: one. `FakeRegistrar` stands in for the OS hotkey manager
//! (`GlobalHotKeyManager`), behind the `HotKeyRegistrar` seam. It is faked
//! because a conflict, a permission refusal and a missing manager cannot be
//! produced on demand on a real desktop (and the real manager needs the main
//! thread of a GUI session), yet each is a case the requirement names. The
//! fake only decides which hotkeys fail and with what `RegistrarError`; it
//! records what was registered so the tests can see that the other
//! shortcuts stayed registered. Everything downstream of the registrar is
//! real: the tray update channel, `TrayModel`, the menu entries
//! (`tray_menu_entries`) and the click mapping (`action_for_tray_input`).
//! The native menu and status item need a display and are covered by the live
//! pass (STL-M17); the real `GlobalHotKeyManager` error mapping is covered
//! here by constructing the library's own error values.
//!
//! The expected wording (shortcut name, hotkey, reason) is taken from the
//! requirement ("explain registration failures, conflicts, and permission
//! problems"), not from the code.

use std::{cell::RefCell, collections::HashMap, sync::mpsc};

use ah_background::{
    TrayAction, TrayInput, action_for_tray_input,
    shortcuts::{
        HotKeyRegistrar, RegistrarError, ShortcutFailure, ShortcutFailureKind, ShortcutKind,
        ShortcutRegistration, UnavailableRegistrar, register_startup_shortcuts,
    },
    tray::{
        TRAY_MENU_NEW_CHAT_ID, TRAY_MENU_NEW_TASK_ID, TRAY_MENU_OPEN_APP_ID, TRAY_MENU_QUIT_ID,
        TrayMenuEntry, TrayModel, TrayUpdate, tray_menu_entries,
    },
    tray_activity::TraySettings,
};
use global_hotkey::hotkey::{Code, HotKey, Modifiers};

fn coding() -> HotKey {
    HotKey::new(Some(Modifiers::SUPER | Modifiers::SHIFT), Code::Space)
}

fn chat() -> HotKey {
    HotKey::new(Some(Modifiers::SUPER | Modifiers::SHIFT), Code::KeyC)
}

fn hold_to_talk() -> HotKey {
    HotKey::new(Some(Modifiers::SUPER | Modifiers::SHIFT), Code::KeyV)
}

fn requested() -> Vec<(ShortcutKind, HotKey)> {
    vec![
        (ShortcutKind::Coding, coding()),
        (ShortcutKind::WebChat, chat()),
        (ShortcutKind::HoldToTalk, hold_to_talk()),
    ]
}

/// Refuses the hotkeys it was told to, accepts the rest.
struct FakeRegistrar {
    refuse: HashMap<u32, RegistrarError>,
    registered: RefCell<Vec<u32>>,
}

impl FakeRegistrar {
    fn refusing(refusals: Vec<(HotKey, RegistrarError)>) -> Self {
        Self {
            refuse: refusals.into_iter().map(|(hotkey, err)| (hotkey.id(), err)).collect(),
            registered: RefCell::new(Vec::new()),
        }
    }
}

impl HotKeyRegistrar for FakeRegistrar {
    fn register(&self, hotkey: HotKey) -> Result<(), RegistrarError> {
        if let Some(err) = self.refuse.get(&hotkey.id()) {
            return Err(err.clone());
        }
        self.registered.borrow_mut().push(hotkey.id());
        Ok(())
    }

    fn unregister(&self, _hotkey: HotKey) {}
}

fn conflict() -> RegistrarError {
    RegistrarError::new(ShortcutFailureKind::Conflict, "HotKey already registered")
}

fn permission_denied() -> RegistrarError {
    RegistrarError::new(
        ShortcutFailureKind::PermissionDenied,
        "Accessibility permission was not granted",
    )
}

struct Run {
    outcome: ShortcutRegistration,
    diagnostics: Vec<String>,
    model: TrayModel,
}

/// The startup sequence of the run loop up to the tray: register, then build
/// the tray model from the updates that registration queued for it.
fn start(registrar: &dyn HotKeyRegistrar) -> Run {
    let (tray_tx, tray_rx) = mpsc::channel::<TrayUpdate>();
    let mut diagnostics = Vec::new();
    let outcome = register_startup_shortcuts(registrar, &requested(), &tray_tx, &mut |line| {
        diagnostics.push(line)
    });
    drop(tray_tx);
    let mut model = TrayModel::new(false, TraySettings::default());
    for update in tray_rx.try_iter() {
        model.apply(update, 1_800_000_000_000);
    }
    Run {
        outcome,
        diagnostics,
        model,
    }
}

fn items(model: &TrayModel) -> Vec<(String, String, bool)> {
    tray_menu_entries(&model.menu_sections())
        .into_iter()
        .filter_map(|entry| match entry {
            TrayMenuEntry::Item {
                id, label, enabled, ..
            } => Some((id, label, enabled)),
            TrayMenuEntry::Separator => None,
        })
        .collect()
}

fn failure_for(outcome: &ShortcutRegistration, kind: ShortcutKind) -> &ShortcutFailure {
    outcome
        .failures
        .iter()
        .find(|failure| failure.shortcut == kind)
        .unwrap_or_else(|| panic!("no failure reported for {kind:?}"))
}

#[test]
fn test_hotkey_registration_failure_keeps_tray_and_reports() {
    let registrar = FakeRegistrar::refusing(vec![(coding(), conflict())]);
    let run = start(&registrar);

    // The sequence returned: registration did not end the run loop, so the
    // tray model exists and carries the failure.
    assert_eq!(run.outcome.failures.len(), 1);
    assert_eq!(run.outcome.failures[0].shortcut, ShortcutKind::Coding);
    assert_eq!(
        run.model.menu_sections().shortcut_failures,
        run.outcome.failures,
        "the tray model received the failure"
    );
    // A diagnostic was written for it.
    assert_eq!(run.diagnostics.len(), 1, "{:?}", run.diagnostics);
    assert_eq!(run.diagnostics[0], run.outcome.failures[0].diagnostic());
    // And the tray's fixed entries are all still there.
    let ids: Vec<String> = items(&run.model).into_iter().map(|(id, _, _)| id).collect();
    for id in [
        TRAY_MENU_NEW_TASK_ID,
        TRAY_MENU_NEW_CHAT_ID,
        TRAY_MENU_OPEN_APP_ID,
        TRAY_MENU_QUIT_ID,
    ] {
        assert!(ids.iter().any(|have| have == id), "menu lacks {id:?}");
    }
}

#[test]
fn test_one_failed_shortcut_leaves_the_other_shortcuts_registered() {
    let registrar = FakeRegistrar::refusing(vec![(chat(), conflict())]);
    let run = start(&registrar);

    assert_eq!(
        run.outcome.registered,
        vec![
            (ShortcutKind::Coding, coding()),
            (ShortcutKind::HoldToTalk, hold_to_talk()),
        ],
        "the shortcuts after the failed one are still attempted and registered"
    );
    assert_eq!(
        *registrar.registered.borrow(),
        vec![coding().id(), hold_to_talk().id()]
    );
    assert_eq!(run.outcome.failures.len(), 1);
    assert_eq!(run.outcome.failures[0].shortcut, ShortcutKind::WebChat);
}

#[test]
fn test_all_shortcuts_failing_still_yields_a_tray_with_each_failure() {
    let registrar = FakeRegistrar::refusing(vec![
        (coding(), conflict()),
        (chat(), conflict()),
        (hold_to_talk(), permission_denied()),
    ]);
    let run = start(&registrar);

    assert!(run.outcome.registered.is_empty());
    assert_eq!(run.outcome.failures.len(), 3);
    assert_eq!(run.diagnostics.len(), 3, "one diagnostic per shortcut");
    let disabled: Vec<_> = items(&run.model)
        .into_iter()
        .filter(|(id, _, enabled)| id.is_empty() && !enabled)
        .collect();
    assert_eq!(disabled.len(), 3, "one disabled item per failed shortcut");
    // The launcher and Quit remain.
    let ids: Vec<String> = items(&run.model).into_iter().map(|(id, _, _)| id).collect();
    assert!(ids.contains(&TRAY_MENU_NEW_TASK_ID.to_owned()));
    assert!(ids.contains(&TRAY_MENU_QUIT_ID.to_owned()));
}

#[test]
fn test_missing_hotkey_manager_fails_every_shortcut_with_its_reason() {
    let registrar = UnavailableRegistrar {
        reason: "failed to create global hotkey manager: no display".to_owned(),
    };
    let run = start(&registrar);

    assert!(run.outcome.registered.is_empty());
    assert_eq!(run.outcome.failures.len(), 3);
    for failure in &run.outcome.failures {
        assert!(
            failure.reason().contains("no display"),
            "{}",
            failure.diagnostic()
        );
    }
    assert_eq!(items(&run.model).iter().filter(|i| !i.2).count(), 3);
}

#[test]
fn test_hotkey_conflict_diagnostic_names_the_shortcut() {
    let registrar = FakeRegistrar::refusing(vec![
        (coding(), conflict()),
        (hold_to_talk(), permission_denied()),
    ]);
    let run = start(&registrar);

    let conflict_line = failure_for(&run.outcome, ShortcutKind::Coding).diagnostic();
    assert!(conflict_line.contains("coding task"), "{conflict_line}");
    assert!(
        conflict_line.contains(&coding().to_string()),
        "names the hotkey: {conflict_line}"
    );
    assert!(
        conflict_line.contains("already in use"),
        "names the reason: {conflict_line}"
    );

    let permission_line = failure_for(&run.outcome, ShortcutKind::HoldToTalk).diagnostic();
    assert!(
        permission_line.contains("hold-to-talk"),
        "{permission_line}"
    );
    assert!(
        permission_line.contains(&hold_to_talk().to_string()),
        "{permission_line}"
    );
    assert!(
        permission_line.contains("permission denied"),
        "{permission_line}"
    );
    assert!(
        permission_line.contains("Accessibility permission was not granted"),
        "keeps the OS detail: {permission_line}"
    );

    // The same lines are what was written.
    assert!(run.diagnostics.contains(&conflict_line));
    assert!(run.diagnostics.contains(&permission_line));
}

#[test]
fn test_permission_error_is_reported_as_a_permission_problem_not_a_conflict() {
    let registrar = FakeRegistrar::refusing(vec![(chat(), permission_denied())]);
    let run = start(&registrar);

    let failure = failure_for(&run.outcome, ShortcutKind::WebChat);
    assert_eq!(failure.kind, ShortcutFailureKind::PermissionDenied);
    assert!(!failure.reason().contains("already in use"));
    assert_eq!(
        run.outcome.registered.len(),
        2,
        "the others stay registered"
    );
}

#[test]
fn test_global_hotkey_errors_map_to_conflict_permission_and_other() {
    use global_hotkey::Error;

    let conflict = RegistrarError::from(&Error::AlreadyRegistered(coding()));
    assert_eq!(conflict.kind, ShortcutFailureKind::Conflict);

    // The message carries no hint of the cause: only the error kind says so.
    let denied = RegistrarError::from(&Error::OsError(std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        "operation not allowed",
    )));
    assert_eq!(denied.kind, ShortcutFailureKind::PermissionDenied);

    // A library message that names a permission problem.
    let by_message = RegistrarError::from(&Error::FailedToRegister(
        "Accessibility permission was not granted".to_owned(),
    ));
    assert_eq!(by_message.kind, ShortcutFailureKind::PermissionDenied);

    let other = RegistrarError::from(&Error::FailedToRegister(
        "RegisterEventHotKey failed for Space".to_owned(),
    ));
    assert_eq!(other.kind, ShortcutFailureKind::Other);
    assert!(other.detail.contains("RegisterEventHotKey failed"));
}

#[test]
fn test_menu_shows_each_failed_shortcut_as_a_disabled_item_with_its_reason() {
    let registrar =
        FakeRegistrar::refusing(vec![(coding(), conflict()), (chat(), permission_denied())]);
    let run = start(&registrar);

    let all = items(&run.model);
    let coding_row = all
        .iter()
        .find(|(_, label, _)| label.contains("coding task"))
        .expect("a menu row names the coding shortcut");
    let chat_row = all
        .iter()
        .find(|(_, label, _)| label.contains("web chat"))
        .expect("a menu row names the web chat shortcut");
    assert!(
        !all.iter().any(|(_, label, _)| label.contains("hold-to-talk")),
        "the shortcut that registered is not listed as failed"
    );

    for (id, _, enabled) in [coding_row, chat_row] {
        assert!(!enabled, "a failed shortcut's row is disabled");
        assert_eq!(
            action_for_tray_input(&TrayInput::MenuItem { id: id.clone() }),
            None,
            "the row does nothing when selected"
        );
    }
    assert!(
        coding_row.1.contains(&coding().to_string()),
        "{}",
        coding_row.1
    );
    assert!(coding_row.1.contains("already in use"), "{}", coding_row.1);
    assert!(chat_row.1.contains(&chat().to_string()), "{}", chat_row.1);
    assert!(chat_row.1.contains("permission denied"), "{}", chat_row.1);
}

#[test]
fn test_launcher_stays_reachable_from_the_menu_when_every_shortcut_failed() {
    let registrar = FakeRegistrar::refusing(vec![
        (coding(), conflict()),
        (chat(), conflict()),
        (hold_to_talk(), conflict()),
    ]);
    let run = start(&registrar);

    let all = items(&run.model);
    for (id, expected) in [
        (TRAY_MENU_NEW_TASK_ID, TrayAction::NewTask),
        (TRAY_MENU_NEW_CHAT_ID, TrayAction::NewChat),
        (TRAY_MENU_QUIT_ID, TrayAction::Quit),
    ] {
        let row = all
            .iter()
            .find(|(have, _, _)| have == id)
            .unwrap_or_else(|| panic!("menu lacks {id:?}"));
        assert!(row.2, "{id:?} is enabled");
        assert_eq!(
            action_for_tray_input(&TrayInput::MenuItem { id: id.to_owned() }),
            Some(expected)
        );
    }
}

#[test]
fn test_no_failures_adds_nothing_to_the_menu() {
    let registrar = FakeRegistrar::refusing(Vec::new());
    let run = start(&registrar);

    assert!(run.outcome.failures.is_empty());
    assert!(run.diagnostics.is_empty());
    assert_eq!(run.outcome.registered.len(), 3);
    assert!(run.model.menu_sections().shortcut_failures.is_empty());
    assert!(items(&run.model).iter().all(|(_, _, enabled)| *enabled));
}
