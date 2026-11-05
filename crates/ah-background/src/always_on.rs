// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The tray's always-on listening switch (specs/Slint-Tier1-Launcher-PRD.md
//! "Always-On Leader Keyword").
//!
//! The user's choice is the resident-mode key `background.always-on-voice`
//! in their configuration ([`ah_core::resident::ResidentMode::AlwaysOnVoice`]),
//! so it survives restarts and `ah config` shows it. A system-enforced value
//! pins the switch. `--always-on-audio` / `AH_BACKGROUND_ALWAYS_ON_AUDIO`
//! override the saved choice for one run.

use std::sync::{Arc, Mutex, mpsc};

use crate::{
    AudioEntryCommand, AudioEntryController,
    tray::{ListeningMenu, TrayUpdate},
    write_diagnostic,
};

/// The configuration key that records the choice.
pub const ALWAYS_ON_VOICE_KEY: &str = "background.always-on-voice";

/// What the configuration says about always-on listening.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SavedAlwaysOn {
    /// The recorded choice; `None` when never set (it is off by default).
    pub enabled: Option<bool>,
    /// Enforced by a pin bound below the user scope (on the key or on a table
    /// containing it): the switch cannot change it, and the tray shows it as
    /// managed rather than offering a choice the merge would discard.
    pub managed: bool,
}

/// Read the saved choice from the merged configuration.
pub fn read_saved() -> SavedAlwaysOn {
    let paths = config_core::paths::discover_paths(None);
    match config_core::load_all(&paths, None) {
        Ok(resolved) => saved_from(&resolved.json, &resolved.provenance),
        Err(err) => {
            write_diagnostic(format_args!(
                "ah-background could not read {ALWAYS_ON_VOICE_KEY}: {err:#}"
            ));
            SavedAlwaysOn::default()
        }
    }
}

fn saved_from(
    json: &serde_json::Value,
    provenance: &config_core::provenance::Provenance,
) -> SavedAlwaysOn {
    let pointer = format!("/{}", ALWAYS_ON_VOICE_KEY.replace('.', "/"));
    SavedAlwaysOn {
        enabled: json.pointer(&pointer).and_then(serde_json::Value::as_bool),
        // The switch saves into the user scope, so it is managed exactly when a
        // user-scope write of the key would be refused — a pin on the key or on
        // `[background]`, bound below the user scope (the rule every writer
        // shares, `Provenance::pin_refusing_write`). An exact-key check missed a
        // table pin and offered a choice the merge then discarded.
        managed: provenance
            .pin_refusing_write(ALWAYS_ON_VOICE_KEY, config_core::Scope::User)
            .is_some(),
    }
}

/// Whether to listen at startup: an explicit flag or environment variable
/// wins, then the saved choice; an enforced value wins over both.
pub fn initially_enabled(explicit: Option<bool>, saved: SavedAlwaysOn) -> bool {
    match (saved.managed, explicit, saved.enabled) {
        (true, _, Some(enforced)) => enforced,
        (_, Some(explicit), _) => explicit,
        (_, None, saved) => saved.unwrap_or(false),
    }
}

/// Flips listening from the tray menu.
#[derive(Clone)]
pub struct AlwaysOnSwitch {
    state: Arc<Mutex<ListeningMenu>>,
    audio: AudioEntryController,
    tray: mpsc::Sender<TrayUpdate>,
    save: fn(bool) -> anyhow::Result<()>,
}

impl AlwaysOnSwitch {
    pub fn new(
        menu: ListeningMenu,
        audio: AudioEntryController,
        tray: mpsc::Sender<TrayUpdate>,
    ) -> Self {
        Self::with_saver(menu, audio, tray, save_choice)
    }

    fn with_saver(
        menu: ListeningMenu,
        audio: AudioEntryController,
        tray: mpsc::Sender<TrayUpdate>,
        save: fn(bool) -> anyhow::Result<()>,
    ) -> Self {
        let _ = tray.send(TrayUpdate::Listening(menu.clone()));
        Self {
            state: Arc::new(Mutex::new(menu)),
            audio,
            tray,
            save,
        }
    }

    pub fn toggle(&self) {
        let menu = {
            let mut state = self.state.lock().expect("always-on switch mutex poisoned");
            if state.managed {
                return;
            }
            state.enabled = !state.enabled;
            state.clone()
        };
        self.audio.send(AudioEntryCommand::SetAlwaysOn(menu.enabled));
        let _ = self.tray.send(TrayUpdate::Listening(menu.clone()));
        if let Err(err) = (self.save)(menu.enabled) {
            write_diagnostic(format_args!(
                "ah-background could not save {ALWAYS_ON_VOICE_KEY}: {err:#}"
            ));
        }
    }
}

fn save_choice(enabled: bool) -> anyhow::Result<()> {
    let paths = config_core::paths::discover_paths(None);
    // A pin set after the switch was built (the tray reads `managed` once)
    // still refuses the write rather than recording a value the merge discards.
    config_core::load_all(&paths, None)?.provenance.refuse_pinned_write(
        "save",
        ALWAYS_ON_VOICE_KEY,
        config_core::Scope::User,
    )?;
    config_core::writer::write_config_key(
        &paths.user,
        ALWAYS_ON_VOICE_KEY,
        toml::Value::Boolean(enabled),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_the_resident_mode_key() {
        assert_eq!(
            ALWAYS_ON_VOICE_KEY,
            ah_core::resident::ResidentMode::AlwaysOnVoice.config_key()
        );
    }

    fn pinned(pin: &str, scope: config_core::Scope) -> config_core::provenance::Provenance {
        let mut provenance = config_core::provenance::Provenance::default();
        provenance.pinned_by.insert(pin.to_owned(), scope);
        provenance
    }

    #[test]
    fn reads_the_choice_and_its_pin() {
        let json = serde_json::json!({ "background": { "always-on-voice": true } });
        assert_eq!(
            saved_from(&json, &Default::default()),
            SavedAlwaysOn {
                enabled: Some(true),
                managed: false
            }
        );
        assert!(
            saved_from(
                &json,
                &pinned(ALWAYS_ON_VOICE_KEY, config_core::Scope::System)
            )
            .managed
        );
        assert_eq!(
            saved_from(&serde_json::json!({}), &Default::default()).enabled,
            None
        );
    }

    /// A pin on the `[background]` table manages the switch as a pin on the
    /// key does (the exact-key check missed it and let the tray offer a choice
    /// the merge discarded); a pin the user scope itself bound does not.
    #[test]
    fn a_table_pin_below_the_user_scope_manages_the_switch() {
        let json = serde_json::json!({});
        assert!(saved_from(&json, &pinned("background", config_core::Scope::System)).managed);
        assert!(saved_from(&json, &pinned("background", config_core::Scope::DbTeam)).managed);
        assert!(!saved_from(&json, &pinned("background", config_core::Scope::User)).managed);
        assert!(!saved_from(&json, &pinned("ui", config_core::Scope::System)).managed);
    }

    #[test]
    fn startup_precedence() {
        let saved_on = SavedAlwaysOn {
            enabled: Some(true),
            managed: false,
        };
        assert!(!initially_enabled(None, SavedAlwaysOn::default()));
        assert!(initially_enabled(None, saved_on));
        assert!(!initially_enabled(Some(false), saved_on));
        let enforced_off = SavedAlwaysOn {
            enabled: Some(false),
            managed: true,
        };
        assert!(!initially_enabled(Some(true), enforced_off));
    }

    static SAVED: Mutex<Vec<bool>> = Mutex::new(Vec::new());

    fn record(enabled: bool) -> anyhow::Result<()> {
        SAVED.lock().unwrap().push(enabled);
        Ok(())
    }

    #[test]
    fn toggling_drives_the_listener_the_menu_and_the_saved_choice() {
        let (audio_tx, audio_rx) = mpsc::channel();
        let (tray_tx, tray_rx) = mpsc::channel();
        let menu = ListeningMenu {
            enabled: false,
            phrase: "Harbor, please".to_owned(),
            managed: false,
        };
        let switch = AlwaysOnSwitch::with_saver(
            menu.clone(),
            AudioEntryController::from_sender_for_test(audio_tx),
            tray_tx,
            record,
        );
        assert_eq!(tray_rx.recv().unwrap(), TrayUpdate::Listening(menu));

        switch.toggle();
        assert_eq!(
            audio_rx.recv().unwrap(),
            AudioEntryCommand::SetAlwaysOn(true)
        );
        assert!(matches!(
            tray_rx.recv().unwrap(),
            TrayUpdate::Listening(ListeningMenu { enabled: true, .. })
        ));
        switch.toggle();
        assert_eq!(
            audio_rx.recv().unwrap(),
            AudioEntryCommand::SetAlwaysOn(false)
        );
        assert_eq!(*SAVED.lock().unwrap(), vec![true, false]);
    }

    #[test]
    fn a_managed_switch_does_not_move() {
        let (audio_tx, audio_rx) = mpsc::channel();
        let (tray_tx, _tray_rx) = mpsc::channel();
        let switch = AlwaysOnSwitch::with_saver(
            ListeningMenu {
                enabled: true,
                phrase: "Harbor, please".to_owned(),
                managed: true,
            },
            AudioEntryController::from_sender_for_test(audio_tx),
            tray_tx,
            |_| panic!("a managed choice is never saved"),
        );
        switch.toggle();
        assert!(audio_rx.try_recv().is_err());
    }
}
