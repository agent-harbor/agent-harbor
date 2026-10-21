// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Keeps [`ah_recorder::claude_code_settings`]'s enumeration honest against
//! the Claude Code the dev shell actually pins.
//!
//! The enumeration was read out of the 2.1.272 bundle. Prose saying so goes
//! stale silently; this does not. Every source the module claims to cover
//! leaves a literal in the binary — a path, a file name, a preference
//! domain — and this test fails when one of them is no longer there, which
//! is what a renamed or removed source looks like.
//!
//! What it cannot catch is an **added** source: a new file Claude Code
//! starts reading leaves a literal nobody is looking for. Nor can it catch
//! a path already in the binary that merely **switches on** — the remote
//! cache has one, `oe`'s storage-backend branch, which stops writing
//! `remote-settings.json` altogether and whose literals are all present
//! today, so this test stays green the day it becomes reachable (see the
//! module's documentation). Both limits are stated rather than papered
//! over, and are why the module cites the bundle's own function names (`zAe`, `x2t`,
//! `to`, `Pm`, `Nm`, `ame`, and `A5`/`FR`/`Hu`/`FV`/`oe` for the remote
//! cache) — the next person re-deriving the list has the same handholds.
//!
//! The binary is the **pinned** one: the test fails rather than skips when
//! it cannot be found, because a version-drift guard that quietly does not
//! run is worse than none.

#![cfg(unix)]

use std::path::PathBuf;
use std::process::Command;

use ah_recorder::claude_code_settings as settings;

/// Where the binary to read comes from: this variable, else `claude` on
/// `PATH` (the dev shell puts the pinned `claude-code-default` there).
const CLAUDE_BIN_ENV: &str = "AH_S5_CLAUDE_BIN";

/// The real executable behind the `claude` launcher. Nix wraps the binary,
/// so the literals live in the wrapped image beside it rather than in the
/// wrapper.
fn claude_image() -> PathBuf {
    let named = std::env::var_os(CLAUDE_BIN_ENV).map(PathBuf::from);
    let launcher = named.unwrap_or_else(|| {
        let found = Command::new("sh")
            .args(["-c", "command -v claude"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
            .filter(|path| !path.is_empty());
        PathBuf::from(found.unwrap_or_else(|| {
            panic!(
                "`claude` is not on PATH and {CLAUDE_BIN_ENV} is unset, so the settings-source \
                 enumeration cannot be checked against the pinned Claude Code. Run this inside \
                 the dev shell (`./scripts/nix-env.sh -c …`), which pins `claude-code-default`."
            )
        }))
    });
    // A Nix `makeBinaryWrapper` launcher keeps the real image beside it as
    // `.<name>-wrapped`; anything else is already the image.
    let wrapped = launcher
        .parent()
        .zip(launcher.file_name())
        .map(|(dir, name)| dir.join(format!(".{}-wrapped", name.to_string_lossy())));
    match wrapped {
        Some(path) if path.is_file() => path,
        _ => launcher,
    }
}

/// The version the literals below were derived against, for the report.
fn claude_version() -> String {
    Command::new("claude")
        .arg("--version")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

/// Every settings source the module enumerates still has its marker in the
/// pinned Claude Code.
///
/// Each marker is the literal Claude Code must carry to read that source at
/// all: it builds the paths from these strings
/// (`managed-settings.json`, `managed-settings.d`, `settings.local.json`,
/// `cowork_settings.json`, the MDM domain and directory, the per-platform
/// managed directories). A marker that has gone is a source that has moved.
#[test]
fn every_enumerated_settings_source_is_still_in_the_pinned_claude_code() {
    let image = claude_image();
    assert!(
        image.is_file(),
        "{} is not a file; set {CLAUDE_BIN_ENV} to the Claude Code binary to check the \
         settings-source enumeration against it",
        image.display()
    );
    let bytes = std::fs::read(&image).unwrap_or_else(|e| {
        panic!("cannot read {} to check it: {e}", image.display());
    });
    let contains =
        |needle: &str| bytes.windows(needle.len()).any(|window| window == needle.as_bytes());

    // (what the module covers, the literal Claude Code needs to cover it)
    let mut markers: Vec<(&str, String)> = vec![
        (
            "the managed document",
            settings::MANAGED_SETTINGS_FILE.to_string(),
        ),
        (
            "its drop-in directory",
            settings::MANAGED_DROP_IN_DIR.to_string(),
        ),
        (
            "the macOS MDM preference domain",
            settings::MANAGED_PREFERENCES_FILE.trim_end_matches(".plist").to_string(),
        ),
        (
            "the user document",
            settings::USER_SETTINGS_FILE.to_string(),
        ),
        (
            "the cowork-named user document",
            settings::COWORK_USER_SETTINGS_FILE.to_string(),
        ),
        (
            "the cowork switch",
            settings::COWORK_PLUGINS_ENV.to_string(),
        ),
        (
            "the config-directory override",
            settings::CLAUDE_CONFIG_DIR_ENV.to_string(),
        ),
        (
            "the remote-settings cache",
            settings::REMOTE_SETTINGS_CACHE_FILE.to_string(),
        ),
        (
            "the remote-settings path override",
            settings::REMOTE_SETTINGS_PATH_ENV.to_string(),
        ),
        (
            "the project-local document",
            "settings.local.json".to_string(),
        ),
        ("the `--settings` argument", "--settings".to_string()),
    ];
    #[cfg(target_os = "macos")]
    markers.push((
        "the macOS managed-preferences directory",
        settings::MANAGED_PREFERENCES_DIR.trim_start_matches('/').to_string(),
    ));
    for dir in settings::managed_settings_dirs() {
        markers.push(("a managed settings directory", dir.display().to_string()));
    }

    let missing: Vec<String> = markers
        .iter()
        .filter(|(_, marker)| !contains(marker))
        .map(|(what, marker)| format!("{what} ({marker:?})"))
        .collect();
    assert!(
        missing.is_empty(),
        "Claude Code {} ({}) no longer carries the marker of {} settings source(s) that \
         `ah_recorder::claude_code_settings` claims to cover: {}. Re-derive the enumeration \
         against this version's bundle (its own names are `zAe`, `x2t`, `to`, `Pm`, `Nm`, \
         `ame`, `A5`, `FR`, `Hu`, `FV`, `oe`) and update the module, the test and \
         `specs/Agent-Safety-Prompts.md` § \"Coverage gaps\" together.",
        claude_version(),
        image.display(),
        missing.len(),
        missing.join(", ")
    );

    // Vacuity guard: the search really can fail. A string no Claude Code
    // would carry must not be found, so a `contains` that always said yes
    // could not pass this test.
    assert!(
        !contains("ah-recorder-settings-source-marker-that-cannot-exist"),
        "the marker search matches anything, so the assertion above proves nothing"
    );
    // And it really can succeed on something specific to this binary.
    assert!(
        contains("CLAUDE_CODE_SHELL"),
        "{} is not Claude Code",
        image.display()
    );
}
