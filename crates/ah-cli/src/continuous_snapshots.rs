// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether a launch takes **continuous** filesystem snapshots — one after
//! every file-changing tool call, through the agent's snapshot hook — and
//! whether a given `ah agent fs snapshot` invocation may take one.
//!
//! Continuous snapshotting is **opt-in**
//! (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous snapshots are
//! opt-in"). It is separate from the provider `--fs-snapshots` selects for
//! *preparing* an isolated working copy, which keeps defaulting to `auto`:
//!
//! - A launch snapshots continuously only when `--fs-snapshots` names a
//!   **provider** (`zfs`, `btrfs`, `git`, an `agentharborfs*` spelling), or —
//!   when the flag is absent or `auto` — the `fs-snapshots` configuration key
//!   (or `AH_FS_SNAPSHOTS`) names one. `auto` selects a provider for workspace
//!   preparation and does not opt in, so an orchestrator that forwards the
//!   default `auto` never turns snapshots on behind the user's back.
//!   `disable` always means off.
//! - The launcher tells its agent the outcome in [`CONTINUOUS_SNAPSHOTS_ENV`]
//!   (`on`/`off`). A snapshot hook left in a settings file by an older build
//!   still runs `ah agent fs snapshot`; under a launch that said `off` it takes
//!   nothing.
//! - `ah agent fs snapshot` takes a snapshot only with an opt-in signal of its
//!   own ([`snapshot_command_decision`]).
//!
//! The decisions are pure functions over injected inputs so the rules are
//! unit-tested directly; [`configured_fs_snapshots`] is the one piece of
//! process state, set once by the `ah` entry point from the loaded
//! configuration.

use std::sync::OnceLock;

use clap::ValueEnum as _;

use crate::tui::FsSnapshotsType;

/// `on`/`off`: whether the launch that started this agent opted into
/// continuous snapshots. Exported by `ah agent start` to the agent's
/// environment (and so to every hook the agent runs).
pub const CONTINUOUS_SNAPSHOTS_ENV: &str = "AH_CONTINUOUS_SNAPSHOTS";

/// The `fs-snapshots` value the configuration layers resolved to (files,
/// `AH_FS_SNAPSHOTS`, and the global `--fs-snapshots` flag unless it says
/// `auto`; [`opt_in_selector_from_layers`]), as the `ah` entry point loaded
/// it. Unset in a library caller that never loaded configuration.
static CONFIGURED_FS_SNAPSHOTS: OnceLock<Option<String>> = OnceLock::new();

/// Record the configured `fs-snapshots` value. The first call wins; the `ah`
/// entry point makes it once, after loading the configuration.
pub fn set_configured_fs_snapshots(value: Option<String>) {
    let _ = CONFIGURED_FS_SNAPSHOTS.set(value);
}

/// The `fs-snapshots` value that can opt a launch in, from the configuration
/// layers' change history for the key (`Provenance::changes["fs-snapshots"]`,
/// lowest precedence first): the last value any layer set, except an `auto`
/// set by the command-line flags layer.
///
/// That exception is what makes a configured provider an opt-in at all. Every
/// direct launcher and `ah agent start` declares its own `--fs-snapshots` with
/// the default `auto`, and clap propagates that default into the global
/// `--fs-snapshots` the flags layer is built from, so the flags layer says
/// `auto` on every launch whether or not anyone typed it. Taken as the
/// winner, it would mask the configuration file and `AH_FS_SNAPSHOTS`, and the
/// configured opt-in would never fire. `auto` on the flag defers to the
/// configuration (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Continuous
/// snapshots are opt-in": "when the flag is absent or `auto` — the
/// `fs-snapshots` configuration key (or `AH_FS_SNAPSHOTS`) naming one"), so
/// dropping it loses nothing; a provider or `disable` on the flag still
/// outranks every file, as `specs/Configuration.md` ranks CLI flags.
pub fn opt_in_selector_from_layers(
    changes: &[(config_core::provenance::Scope, serde_json::Value)],
) -> Option<String> {
    changes
        .iter()
        .rev()
        .filter_map(|(scope, value)| Some((*scope, value.as_str()?)))
        .find(|(scope, value)| {
            !(*scope == config_core::provenance::Scope::Flags
                && parse_selector(value) == Some(FsSnapshotsType::Auto))
        })
        .map(|(_, value)| value.to_string())
}

/// The configured `fs-snapshots` selector, when one was set and parses.
pub fn configured_fs_snapshots() -> Option<FsSnapshotsType> {
    CONFIGURED_FS_SNAPSHOTS
        .get()
        .and_then(|value| value.as_deref())
        .and_then(parse_selector)
}

/// Parse an `fs-snapshots` spelling (case-insensitive, aliases included).
pub fn parse_selector(value: &str) -> Option<FsSnapshotsType> {
    FsSnapshotsType::from_str(value.trim(), true).ok()
}

/// Whether `selector` names a provider, i.e. opts into continuous snapshots.
pub fn names_a_provider(selector: FsSnapshotsType) -> bool {
    !matches!(selector, FsSnapshotsType::Auto | FsSnapshotsType::Disable)
}

/// The provider a launch snapshots continuously with, or `None` when it does
/// not. `flag` is the launch's own `--fs-snapshots` (default `auto`),
/// `configured` the configuration's, and `forced` an orchestrator's override
/// (`--continuous-snapshots on|off`).
pub fn launch_continuous_provider(
    flag: FsSnapshotsType,
    configured: Option<FsSnapshotsType>,
    forced: Option<bool>,
) -> Option<FsSnapshotsType> {
    let chosen = match flag {
        FsSnapshotsType::Disable => return None,
        FsSnapshotsType::Auto => configured.filter(|selector| names_a_provider(*selector)),
        named => Some(named),
    };
    match forced {
        Some(false) => None,
        // Forced on without a named provider: snapshot with whatever the
        // snapshot command selects (auto-detection).
        Some(true) => Some(chosen.unwrap_or(FsSnapshotsType::Auto)),
        None => chosen,
    }
}

/// The value of [`CONTINUOUS_SNAPSHOTS_ENV`] for a launch decision.
pub fn env_value(provider: Option<FsSnapshotsType>) -> &'static str {
    if provider.is_some() { "on" } else { "off" }
}

/// Parse an `on`/`off` value of [`CONTINUOUS_SNAPSHOTS_ENV`]. Anything else is
/// "not said".
pub fn parse_env_value(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "1" | "true" | "yes" => Some(true),
        "off" | "0" | "false" | "no" => Some(false),
        _ => None,
    }
}

/// Inputs to [`snapshot_command_decision`].
#[derive(Debug, Clone, Default)]
pub struct SnapshotCommandSignals {
    /// `--fs-snapshots` on the snapshot command's own command line.
    pub flag: Option<FsSnapshotsType>,
    /// [`CONTINUOUS_SNAPSHOTS_ENV`] as inherited from the launch.
    pub launch_env: Option<bool>,
    /// A sandbox context file is present (a sandbox prepared a provider
    /// workspace for this process tree).
    pub sandbox_context: bool,
    /// `AH_SNAPSHOT_PROVIDER` names a provider (set inside a branch or
    /// sandbox to the provider that created it).
    pub branch_provider: bool,
    /// The configured `fs-snapshots` selector.
    pub configured: Option<FsSnapshotsType>,
}

/// What `ah agent fs snapshot` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnapshotCommandDecision {
    /// Take a snapshot; `Some` names the provider the command line selected.
    Take(Option<FsSnapshotsType>),
    /// Take nothing, for the stated reason.
    Skip(&'static str),
}

/// Whether one `ah agent fs snapshot` invocation takes a snapshot.
///
/// In order:
///
/// 1. `--fs-snapshots` on its own command line decides: `disable` skips, any
///    other value takes (the hook an opted-in launcher installs carries the
///    provider; an operator typing the flag asked for a snapshot).
/// 2. [`CONTINUOUS_SNAPSHOTS_ENV`] from the launch decides next: `off` skips
///    even when the configuration would opt in — a launch with
///    `--fs-snapshots disable` snapshots nothing, whatever stale hook runs.
/// 3. Otherwise an explicit provider context opts in: a sandbox context, a
///    branch's `AH_SNAPSHOT_PROVIDER`, or a configured provider.
/// 4. Nothing said: skip. Continuous snapshots are off by default.
pub fn snapshot_command_decision(signals: &SnapshotCommandSignals) -> SnapshotCommandDecision {
    match signals.flag {
        Some(FsSnapshotsType::Disable) => {
            return SnapshotCommandDecision::Skip("--fs-snapshots disable");
        }
        Some(FsSnapshotsType::Auto) => return SnapshotCommandDecision::Take(None),
        Some(named) => return SnapshotCommandDecision::Take(Some(named)),
        None => {}
    }
    match signals.launch_env {
        Some(false) => {
            return SnapshotCommandDecision::Skip(
                "the launch did not opt into continuous snapshots (AH_CONTINUOUS_SNAPSHOTS=off)",
            );
        }
        Some(true) => return SnapshotCommandDecision::Take(None),
        None => {}
    }
    if signals.sandbox_context || signals.branch_provider {
        return SnapshotCommandDecision::Take(None);
    }
    match signals.configured {
        Some(FsSnapshotsType::Disable) => {
            SnapshotCommandDecision::Skip("fs-snapshots is configured as disable")
        }
        Some(selector) if names_a_provider(selector) => {
            SnapshotCommandDecision::Take(Some(selector))
        }
        _ => SnapshotCommandDecision::Skip(
            "filesystem snapshots are not enabled: pass --fs-snapshots <provider> or set \
             fs-snapshots in the configuration",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D1: no flag and no configuration means no continuous snapshots; `auto`
    /// does not opt in, a named provider does, `disable` always wins.
    #[test]
    fn continuous_snapshots_are_off_unless_a_provider_is_named() {
        use FsSnapshotsType::*;
        assert_eq!(launch_continuous_provider(Auto, None, None), None);
        assert_eq!(launch_continuous_provider(Auto, Some(Auto), None), None);
        assert_eq!(launch_continuous_provider(Disable, Some(Zfs), None), None);
        assert_eq!(launch_continuous_provider(Zfs, None, None), Some(Zfs));
        assert_eq!(launch_continuous_provider(Auto, Some(Git), None), Some(Git));
        assert_eq!(launch_continuous_provider(Git, Some(Zfs), None), Some(Git));
        assert_eq!(launch_continuous_provider(Zfs, None, Some(false)), None);
        assert_eq!(
            launch_continuous_provider(Auto, None, Some(true)),
            Some(Auto)
        );
        assert_eq!(launch_continuous_provider(Disable, None, Some(true)), None);
    }

    /// D2: a stale hook under a launch that said `off` takes nothing, even
    /// when the configuration names a provider; the opted-in hook's own flag
    /// takes; with no signal at all nothing is taken.
    #[test]
    fn the_snapshot_command_needs_an_opt_in_signal() {
        use FsSnapshotsType::*;
        let stale_hook_under_disable = SnapshotCommandSignals {
            launch_env: Some(false),
            configured: Some(Zfs),
            ..Default::default()
        };
        assert!(matches!(
            snapshot_command_decision(&stale_hook_under_disable),
            SnapshotCommandDecision::Skip(_)
        ));
        assert!(matches!(
            snapshot_command_decision(&SnapshotCommandSignals::default()),
            SnapshotCommandDecision::Skip(_)
        ));
        let opted_in_hook = SnapshotCommandSignals {
            flag: Some(Zfs),
            launch_env: Some(false),
            ..Default::default()
        };
        assert_eq!(
            snapshot_command_decision(&opted_in_hook),
            SnapshotCommandDecision::Take(Some(Zfs))
        );
        let explicit_disable = SnapshotCommandSignals {
            flag: Some(Disable),
            launch_env: Some(true),
            ..Default::default()
        };
        assert!(matches!(
            snapshot_command_decision(&explicit_disable),
            SnapshotCommandDecision::Skip(_)
        ));
        for signals in [
            SnapshotCommandSignals {
                launch_env: Some(true),
                ..Default::default()
            },
            SnapshotCommandSignals {
                sandbox_context: true,
                ..Default::default()
            },
            SnapshotCommandSignals {
                branch_provider: true,
                ..Default::default()
            },
        ] {
            assert_eq!(
                snapshot_command_decision(&signals),
                SnapshotCommandDecision::Take(None),
                "{signals:?}"
            );
        }
        assert_eq!(
            snapshot_command_decision(&SnapshotCommandSignals {
                configured: Some(Git),
                ..Default::default()
            }),
            SnapshotCommandDecision::Take(Some(Git))
        );
        assert!(matches!(
            snapshot_command_decision(&SnapshotCommandSignals {
                configured: Some(Auto),
                ..Default::default()
            }),
            SnapshotCommandDecision::Skip(_)
        ));
    }

    /// D3: the flags layer's `auto` — the launcher's propagated default —
    /// never masks a configured or environment provider; a provider or
    /// `disable` on the flag still wins; with nothing but `auto` there is no
    /// opt-in.
    #[test]
    fn the_flags_layers_auto_does_not_mask_a_configured_provider() {
        use config_core::provenance::Scope;
        use serde_json::json;
        let pick = |changes: &[(Scope, serde_json::Value)]| opt_in_selector_from_layers(changes);
        assert_eq!(
            pick(&[(Scope::User, json!("zfs")), (Scope::Flags, json!("auto"))]).as_deref(),
            Some("zfs")
        );
        assert_eq!(
            pick(&[(Scope::Env, json!("git")), (Scope::Flags, json!("AUTO"))]).as_deref(),
            Some("git")
        );
        assert_eq!(
            pick(&[
                (Scope::User, json!("zfs")),
                (Scope::Flags, json!("disable"))
            ])
            .as_deref(),
            Some("disable")
        );
        assert_eq!(
            pick(&[
                (Scope::User, json!("disable")),
                (Scope::Flags, json!("git"))
            ])
            .as_deref(),
            Some("git")
        );
        assert_eq!(pick(&[(Scope::Flags, json!("auto"))]), None);
        assert_eq!(pick(&[]), None);
        // A file's own `auto` is kept: it is what the user configured, and it
        // does not opt in.
        assert_eq!(
            pick(&[(Scope::System, json!("zfs")), (Scope::User, json!("auto"))]).as_deref(),
            Some("auto")
        );
    }

    #[test]
    fn selector_and_env_spellings_parse() {
        assert_eq!(parse_selector("ZFS"), Some(FsSnapshotsType::Zfs));
        assert_eq!(
            parse_selector("agentfs"),
            Some(FsSnapshotsType::AgentHarborFs)
        );
        assert_eq!(parse_selector("bogus"), None);
        assert_eq!(parse_env_value("off"), Some(false));
        assert_eq!(parse_env_value("on"), Some(true));
        assert_eq!(parse_env_value("maybe"), None);
    }
}
