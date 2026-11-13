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

use ah_process_output::ReliableOutput;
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
            .reliable_output()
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
        .reliable_output()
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

/// The directory two of those sources live in is resolved by one function
/// in the bundle, `be()`, and
/// [`ah_recorder::claude_code_settings::config_dir`] reproduces it case for
/// case. A marker cannot catch *that* changing: every literal in `be()`
/// would still be in the binary if `??` became `||`, or if the `.claude`
/// join moved off `homedir()`. Either change silently moves the user
/// document and the remote cache somewhere Agent Harbor is not looking, so
/// this reads the **shape** of the expression instead.
///
/// What it pins, in 2.1.272 (offset `167_125_246`):
///
/// ```text
/// import{homedir as R}from"os";
/// function s(){return process.env.CLAUDE_CONFIG_DIR}
/// var be=ms(()=>(s()??a(R(),".claude")).normalize("NFC"),s);
/// ```
///
/// * the accessor is the **raw** `process.env.CLAUDE_CONFIG_DIR`, with no
///   emptiness check of its own — which, under `??`, is what makes an empty
///   export relocate the documents to the agent's cwd;
/// * the coalescing operator is `??`, not `||` — under `||` an empty export
///   would fall through to the home directory instead, which is the
///   opposite answer;
/// * the fallback joins `".claude"` onto the module's `homedir` import, so
///   the home half really is `os.homedir()` (whose own `HOME`-then-passwd
///   rule is recorded in `config_dir`'s documentation, against the Bun the
///   bundle is built with).
///
/// The minified names are read out of the binary rather than hard-coded,
/// so a rebuild that renames them keeps this test green and a rebuild that
/// changes the resolution does not.
#[test]
fn the_configuration_directory_is_still_resolved_the_way_this_module_resolves_it() {
    let image = claude_image();
    let bytes = std::fs::read(&image).unwrap_or_else(|e| {
        panic!("cannot read {} to check it: {e}", image.display());
    });
    let text = String::from_utf8_lossy(&bytes);

    // `function <s>(){return process.env.CLAUDE_CONFIG_DIR}` — the accessor
    // itself, with nothing between the `return` and the property read.
    let accessor_tail = format!(
        "(){{return process.env.{}}}",
        settings::CLAUDE_CONFIG_DIR_ENV
    );
    let at = text.find(&accessor_tail).unwrap_or_else(|| {
        panic!(
            "Claude Code {} ({}) no longer reads {} as a bare `process.env` property, so the \
             rule `ah_recorder::claude_code_settings::config_dir` encodes — an EMPTY export is \
             a value `be()` keeps, because `??` only falls through on null/undefined — may no \
             longer hold. Re-read `be()` out of this version's bundle and update the module, \
             this test and `specs/Agent-Safety-Prompts.md` together.",
            claude_version(),
            image.display(),
            settings::CLAUDE_CONFIG_DIR_ENV,
        )
    });
    let name = {
        let head = &text[..at];
        let start = head.rfind("function ").expect("the accessor has a `function` keyword");
        &head[start + "function ".len()..]
    };
    assert!(
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "{name:?} is not an identifier, so the accessor was not matched as a whole function"
    );

    // `<s>()??<join>(<homedir>(),".claude")).normalize("NFC")`
    let call = format!("{name}()??");
    let coalesced = text.split(&call as &str).skip(1).find_map(|rest| {
        let (join, rest) = rest.split_once('(')?;
        let (home, rest) = rest.split_once("()")?;
        let suffix = format!(
            r#",{:?})).normalize("NFC")"#,
            settings::USER_CONFIG_DIR_NAME
        );
        let identifier =
            |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        (identifier(join) && identifier(home) && rest.starts_with(&suffix))
            .then(|| home.to_string())
    });
    let home = coalesced.unwrap_or_else(|| {
        panic!(
            "Claude Code {} ({}) no longer resolves its configuration directory as \
             `{name}() ?? join(<homedir>(), <config dir name>).normalize(\"NFC\")`. \
             `ah_recorder::claude_code_settings::config_dir` reproduces exactly that \
             expression, including the {:?} it joins, what it does with an empty {} and what \
             it does with an empty or unset HOME, so the user document and the \
             remote-settings cache are now being looked for in the wrong place. Re-read \
             `be()` out of this version's bundle.",
            claude_version(),
            image.display(),
            settings::USER_CONFIG_DIR_NAME,
            settings::CLAUDE_CONFIG_DIR_ENV,
        )
    });
    assert!(
        text.contains(&format!("homedir as {home}")),
        "Claude Code {} ({}) joins `.claude` onto `{home}()`, which this bundle does not bind \
         to `os.homedir`: the home half of the configuration directory is now something else, \
         and `config_dir`'s passwd fallback may be answering for the wrong function.",
        claude_version(),
        image.display(),
    );

    // Vacuity guard: the shape match really can fail. The same scan for an
    // accessor that cannot be in any Claude Code finds nothing.
    assert!(
        !text.contains("(){return process.env.CLAUDE_CONFIG_DIR_THAT_CANNOT_EXIST}"),
        "the shape search matches anything, so the assertions above prove nothing"
    );
}
