// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An Agent Harbor home of its own for every ah-tui test process, so that no
//! test reads or writes the developer's real user configuration.
//!
//! The Settings dialog's User scope reads and saves the *resolved* user
//! configuration file (`config_core::paths::resolve_user_config_path`:
//! `$AH_HOME/config.toml`, else `AH_USER_CONFIG_LOCATION`, the system file's
//! `user-config-location`, else the per-platform default; see
//! `specs/Configuration.md`, "Choosing the user configuration location"). A
//! view-model test that opens Settings and presses Enter saves there, and the
//! fuzz and soak tests do so with random keys. Nothing gave those tests a
//! location of their own: they saved wherever the environment resolved,
//! which is the developer's real file whenever the tests run without the
//! suite runner's temporary `AH_HOME` (a bare `cargo nextest run` or
//! `cargo test`), or under `scripts/run-test-suite.sh` with an inherited
//! `AH_HOME`, which the runner keeps. On eli-pc (FSA2w, 2026-10-22) that
//! overwrote `%USERPROFILE%\.config\agent-harbor\config.toml` with the
//! dialog's test values.
//!
//! This module points `AH_HOME` (and, unless one is inherited, `AH_LOG_FILE`)
//! at a fresh directory of the test process before `main` runs, and removes
//! that directory when the process exits.
//! `AH_HOME` is the first step of the resolution, so neither
//! `AH_USER_CONFIG_LOCATION`, the system key nor the platform default can
//! win over it; it is set even when one is inherited, since an inherited
//! value is how the real file was reached. Setting it before `main` means
//! that no test thread exists yet to read the environment concurrently,
//! under nextest (a process per test) and `cargo test` (a thread per test)
//! alike. A test that needs another location sets it for itself, as the
//! resolution tests in `settings_dialog_tests.rs` do; [`isolated_ah_home`]
//! still names this process's directory.
//!
//! Every ah-tui test binary that can reach the dialog compiles this module
//! in exactly once: through `tests/common.rs`, through a `#[path]` include
//! of its own (the binaries that use `tests/support` without `common`), or
//! through `src/lib.rs` for the unit tests. `settings_dialog_tests.rs` fails
//! if one does not. The directory is recorded in the environment with the
//! pid that made it, rather than in a static, so that [`isolated_ah_home`]
//! names it even after a test changed `AH_HOME`, and a test binary started
//! by a test (another pid) makes its own.

use std::path::PathBuf;

/// `<pid>|<directory>`: the isolated home of process `<pid>`. A child
/// process inherits the variable but has another pid, so a test binary
/// started by a test isolates itself again.
const ISOLATED_HOME_ENV: &str = "_AH_TUI_TEST_ISOLATED_HOME";

/// This process's isolated home, if one was made.
fn recorded_home() -> Option<PathBuf> {
    let recorded = std::env::var(ISOLATED_HOME_ENV).ok()?;
    let (pid, dir) = recorded.split_once('|')?;
    (pid == std::process::id().to_string()).then(|| PathBuf::from(dir))
}

/// The `AH_HOME` this test process was given: a directory of its own under
/// the temporary directory. The User scope of the Settings dialog resolves
/// to `config.toml` in it unless the test set another location.
#[allow(dead_code)] // Read by the guard tests only.
pub fn isolated_ah_home() -> PathBuf {
    recorded_home().expect("the ah-tui test process has an isolated AH_HOME (user_config_home.rs)")
}

#[ctor::ctor]
fn isolate_user_configuration() {
    if recorded_home().is_some() {
        // Already isolated (a second constructor run cannot make a second
        // directory).
        return;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let dir = std::env::temp_dir().join(format!("ah-tui-test-home-{}-{nanos}", std::process::id()));
    // Without it, the tests would run against the real profile: better not
    // to run them at all (a panic here aborts the process).
    if let Err(error) = std::fs::create_dir_all(&dir) {
        panic!(
            "cannot create the isolated AH_HOME {} for this test process: {error}",
            dir.display()
        );
    }
    std::env::set_var("AH_HOME", &dir);
    // `AH_HOME` does not move the standard log path: without `AH_LOG_FILE`, a
    // component that resolves it (`ah_logging::get_standard_log_path_for_component`,
    // e.g. the recorder's daemon spawn arguments) creates and writes
    // `%APPDATA%\agent-harbor\` (Windows) or `~/.local/share/agent-harbor/`
    // (Linux) in the real profile. `scripts/run-test-suite.sh` exports one of
    // its own run; an inherited value is kept.
    if std::env::var_os("AH_LOG_FILE").is_none() {
        std::env::set_var("AH_LOG_FILE", dir.join("ah-tui-test.log"));
    }
    std::env::set_var(
        ISOLATED_HOME_ENV,
        format!("{}|{}", std::process::id(), dir.to_string_lossy()),
    );
}

#[ctor::dtor]
fn remove_isolated_home() {
    if let Some(dir) = recorded_home() {
        let _ = std::fs::remove_dir_all(dir);
    }
}
