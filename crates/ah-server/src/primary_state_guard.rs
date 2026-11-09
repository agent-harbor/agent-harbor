// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon started under the test harness never uses the user's own
//! daemon's state directory or log (`specs/Auto-Daemonization.md`
//! § "Test-run binding", rule "Never the primary's state or log").
//!
//! The user's own ("primary") daemon keeps its state in the per-user
//! locations the product resolves when nothing overrides them, and writes
//! `daemon.log` in the per-user log directory. A test daemon that resolved
//! one of those — a test that dropped `AH_HOME`, a harness that passed the
//! default `--log-file` — would migrate, lock and write the user's database,
//! or interleave its lines into the user's daemon log. On 2026-11-05 a
//! worktree's dev-mode daemon on a macOS host had the primary's
//! `~/Library/Logs/daemon.log` open for twelve days
//! (`issues/2026-11-05-leaked-test-daemons-poll-host-zfs-and-melt-the-host.org`).
//!
//! So a daemon under the test harness ([`under_test_run_with`]) refuses to
//! start, before it opens its log or its database, when
//!
//! - one of its state directories (the state base, the daemon database's
//!   directory, the PID file's directory) is a primary state root, or lies
//!   inside one other than in a worktree namespace (`{dirname}-{8 hex}`, the
//!   directory dev mode gives each worktree; it holds none of the primary's
//!   own files);
//! - its log file lies directly in the primary log directory, where the
//!   primary's `daemon.log` (and its other component logs) live.
//!
//! # What counts as the primary
//!
//! The product's own resolvers, asked with the process's `HOME` (and
//! `APPDATA`/`LOCALAPPDATA` on Windows) but **without** the `XDG_*`
//! variables: `scripts/run-test-suite.sh` points `XDG_STATE_HOME`,
//! `XDG_DATA_HOME` and the others at directories of its own run, so under the
//! harness they name the run's state, not the user's. A test that fakes `HOME`
//! moves "the primary" into its fake home, which is what lets a test exercise
//! this guard without touching the real one.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

/// The test-suite run identity `scripts/run-test-suite.sh` exports.
pub const TEST_SUITE_RUN_ID_ENV: &str = "AH_TEST_SUITE_RUN_ID";

/// Whether a process runs under a test harness or a test-suite run: the
/// markers of [`ah_domain_types::test_harness::under_test_harness_with`]
/// (`NEXTEST`, `AH_TEST_HARNESS`) or a non-empty `AH_TEST_SUITE_RUN_ID`.
pub fn under_test_run_with(env: impl Fn(&str) -> Option<OsString>) -> bool {
    ah_domain_types::test_harness::under_test_harness_with(&env)
        || env(TEST_SUITE_RUN_ID_ENV).is_some_and(|value| !value.is_empty())
}

/// The user's own daemon's locations.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrimaryLocations {
    /// Directories the primary keeps its state in (the state base and the
    /// daemon database's directory; on Linux they differ).
    pub state_roots: Vec<PathBuf>,
    /// The directory the primary's `daemon.log` is written to.
    pub log_dir: Option<PathBuf>,
}

impl PrimaryLocations {
    /// The primary's locations from an injected environment, with the
    /// `XDG_*` variables left out (see the module documentation).
    pub fn of_user_with(env: impl Fn(&str) -> Option<OsString>) -> Self {
        let user_env = |key: &str| {
            if key.starts_with("XDG_") {
                None
            } else {
                env(key)
            }
        };
        let mut state_roots = Vec::new();
        if let Some(state) = ah_domain_types::workspace::platform_state_base_dir_with(user_env) {
            state_roots.push(state);
        }
        let daemon_dir = ah_local_db::connection::primary_daemon_dir_with(user_env);
        if daemon_dir.is_absolute() && !state_roots.contains(&daemon_dir) {
            state_roots.push(daemon_dir);
        }
        Self {
            state_roots,
            log_dir: ah_logging::primary_log_dir_with(user_env),
        }
    }
}

/// Where a daemon about to start would keep its state and write its log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DaemonLocations {
    /// `(what, directory)` for each state directory.
    pub state_dirs: Vec<(&'static str, PathBuf)>,
    /// The log file, when the daemon logs to one.
    pub log_file: Option<PathBuf>,
}

impl DaemonLocations {
    /// The locations the product's resolvers give this process: the state
    /// base (`AH_HOME`, else the platform default with the dev-mode
    /// namespace), the daemon database's directory (`AH_DAEMON_DB_PATH`,
    /// `AH_HOME`, else the default) and the PID file's directory (`pid_file`
    /// when the command names one, else `AH_DAEMON_PID_FILE` or the default).
    pub fn resolve(log_file: Option<&Path>, pid_file: Option<&Path>) -> Self {
        let mut state_dirs = Vec::new();
        if let Some(base) = ah_domain_types::ah_state_base_dir() {
            state_dirs.push(("state directory", base));
        }
        if let Some(dir) = ah_local_db::Database::default_daemon_path()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
        {
            state_dirs.push(("daemon database directory", dir));
        }
        let pid_file = pid_file
            .map(Path::to_path_buf)
            .unwrap_or_else(crate::paths::pid_file_path_from_env_or_default);
        if let Some(dir) = pid_file.parent().filter(|dir| !dir.as_os_str().is_empty()) {
            state_dirs.push(("PID file directory", dir.to_path_buf()));
        }
        Self {
            state_dirs,
            log_file: log_file.map(Path::to_path_buf),
        }
    }
}

/// The refusal for a daemon whose locations are the primary's, if any.
pub fn check(primary: &PrimaryLocations, daemon: &DaemonLocations) -> Result<(), String> {
    for (what, dir) in &daemon.state_dirs {
        let dir_n = normalize(dir);
        for root in &primary.state_roots {
            let root_n = normalize(root);
            let Ok(below) = dir_n.strip_prefix(&root_n) else {
                continue;
            };
            let in_namespace = below.components().next().is_some_and(|first| {
                matches!(first, Component::Normal(name)
                    if name.to_str().is_some_and(ah_domain_types::workspace::is_worktree_namespace_component))
            });
            if !in_namespace {
                return Err(refusal(&format!(
                    "its {what} {} is the per-user primary state directory {} or inside it",
                    dir.display(),
                    root.display()
                )));
            }
        }
    }
    if let (Some(log), Some(log_dir)) = (&daemon.log_file, &primary.log_dir) {
        if normalize(log).parent() == Some(normalize(log_dir).as_path()) {
            return Err(refusal(&format!(
                "its log file {} is in the per-user primary log directory {}, where the user's \
                 own daemon writes daemon.log",
                log.display(),
                log_dir.display()
            )));
        }
    }
    Ok(())
}

fn refusal(reason: &str) -> String {
    format!(
        "refusing to start the daemon under the test harness: {reason}. A test daemon must never \
         use the primary daemon's state directory or log (specs/Auto-Daemonization.md § \
         \"Test-run binding\"). Give the test an AH_HOME of its own and a log file inside it."
    )
}

/// [`check`] for a daemon of this process about to start, from the process
/// environment; `Ok` outside the test harness.
pub fn check_daemon_under_test(
    log_file: Option<&Path>,
    pid_file: Option<&Path>,
) -> Result<(), String> {
    let env = |key: &str| std::env::var_os(key);
    if !under_test_run_with(env) {
        return Ok(());
    }
    check(
        &PrimaryLocations::of_user_with(env),
        &DaemonLocations::resolve(log_file, pid_file),
    )
}

/// The log-file half of [`check_daemon_under_test`], for a spawner that is
/// about to open `log_file` as a daemon's stderr.
pub fn check_log_file_under_test(log_file: &Path) -> Result<(), String> {
    let env = |key: &str| std::env::var_os(key);
    if !under_test_run_with(env) {
        return Ok(());
    }
    check(
        &PrimaryLocations::of_user_with(env),
        &DaemonLocations {
            state_dirs: Vec::new(),
            log_file: Some(log_file.to_path_buf()),
        },
    )
}

/// `path` made absolute (against the working directory), with `.` and `..`
/// removed lexically and its longest existing prefix resolved through
/// symlinks, so two spellings of one directory compare equal.
fn normalize(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    let mut lexical = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            other => lexical.push(other),
        }
    }
    let mut existing = lexical.clone();
    let mut missing = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name().map(|name| name.to_os_string()) else {
            break;
        };
        missing.push(name);
        existing.pop();
    }
    let mut resolved = std::fs::canonicalize(&existing).unwrap_or(existing);
    for name in missing.into_iter().rev() {
        resolved.push(name);
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, OsString)> = pairs
            .iter()
            .map(|(key, value)| (key.to_string(), OsString::from(value)))
            .collect();
        move |name| pairs.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone())
    }

    fn primary() -> PrimaryLocations {
        PrimaryLocations {
            state_roots: vec![PathBuf::from("/u/state/agent-harbor")],
            log_dir: Some(PathBuf::from("/u/logs")),
        }
    }

    fn state(dir: &str) -> DaemonLocations {
        DaemonLocations {
            state_dirs: vec![("state directory", PathBuf::from(dir))],
            log_file: None,
        }
    }

    #[test]
    fn any_harness_marker_or_a_run_id_is_a_test_run() {
        assert!(!under_test_run_with(env(&[])));
        assert!(under_test_run_with(env(&[("NEXTEST", "1")])));
        assert!(under_test_run_with(env(&[("AH_TEST_HARNESS", "1")])));
        assert!(under_test_run_with(env(&[(TEST_SUITE_RUN_ID_ENV, "abc")])));
        assert!(!under_test_run_with(env(&[(TEST_SUITE_RUN_ID_ENV, "")])));
    }

    #[test]
    fn the_primary_state_root_and_a_plain_directory_inside_it_are_refused() {
        for dir in [
            "/u/state/agent-harbor",
            "/u/state/agent-harbor/",
            "/u/state/agent-harbor/run",
            "/u/state/x/../agent-harbor",
        ] {
            let refusal = check(&primary(), &state(dir)).expect_err(dir);
            assert!(refusal.contains(dir), "{refusal}");
            assert!(refusal.contains("Test-run binding"), "{refusal}");
        }
    }

    #[test]
    fn a_worktree_namespace_and_an_isolated_home_are_allowed() {
        for dir in [
            "/u/state/agent-harbor/agent-harbor-0123abcd",
            "/u/state/agent-harbor/wt-deadbeef/run",
            "/t/ah-home",
            "/u/state/agent-harbor-other",
        ] {
            assert_eq!(check(&primary(), &state(dir)), Ok(()), "{dir}");
        }
    }

    #[test]
    fn only_a_log_directly_in_the_primary_log_directory_is_refused() {
        let log = |file: &str| DaemonLocations {
            state_dirs: Vec::new(),
            log_file: Some(PathBuf::from(file)),
        };
        assert!(check(&primary(), &log("/u/logs/daemon.log")).is_err());
        assert!(check(&primary(), &log("/u/logs/acp-access-point.log")).is_err());
        assert_eq!(
            check(&primary(), &log("/u/logs/wt-0123abcd/daemon.log")),
            Ok(())
        );
        assert_eq!(check(&primary(), &log("/t/ah-home/daemon.log")), Ok(()));
    }

    /// The user's locations come from `HOME`; the run's `XDG_*` do not move
    /// them.
    #[test]
    fn the_primary_is_resolved_from_home_without_the_xdg_overrides() {
        let primary = PrimaryLocations::of_user_with(env(&[
            ("HOME", "/u"),
            ("XDG_STATE_HOME", "/run/xdg-state"),
            ("XDG_DATA_HOME", "/run/xdg-data"),
        ]));
        if cfg!(target_os = "linux") {
            assert_eq!(
                primary.state_roots,
                vec![
                    PathBuf::from("/u/.local/state/agent-harbor"),
                    PathBuf::from("/u/.local/share/agent-harbor"),
                ]
            );
            assert_eq!(
                primary.log_dir,
                Some(PathBuf::from("/u/.local/share/agent-harbor"))
            );
        }
        if cfg!(target_os = "macos") {
            assert_eq!(
                primary.state_roots,
                vec![PathBuf::from("/u/Library/Application Support/agent-harbor")]
            );
            assert_eq!(primary.log_dir, Some(PathBuf::from("/u/Library/Logs")));
        }
    }
}
