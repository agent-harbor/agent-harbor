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
//!   primary's `daemon.log` (and its other component logs) live;
//! - one of its state directories, its log file or its user configuration
//!   file lies in one of the **real user's** own locations
//!   ([`real_user_roots_of_home`]), in a worktree namespace or not.
//!
//! # The real user's locations
//!
//! The worktree-namespace exemption is not isolation from the user. A
//! dev-mode daemon in a namespace of the user's own state root still reads
//! that user's configuration (`config.toml` beside the namespaces on macOS,
//! `~/.config/agent-harbor` on Linux) and connects to the `[servers.*]` it
//! names: on 2026-11-19 a test daemon in `repo-<hash>` replicated two test
//! sessions to the developer's hub
//! (`issues/2026-11-20-a-test-daemon-in-a-dev-namespace-of-the-users-home-uses-the-users-config-and-sync-servers.org`).
//! A test process gets no default state root at all
//! (`specs/Local-State-Channels.md` § "Test processes", DBISO-AREQ4), so
//! under the harness the real user's locations are refused whole. The real
//! user is not `HOME` (a test may point that anywhere, the developer's own
//! home included): it is [`ah_core::resolve_real_user_home`] (the passwd
//! entry, or the `_AH_TEST_HOME` stand-in a test supplies) and, always, the
//! OS account's own home ([`ah_core::user_home::resolve_os_account_home`]),
//! which no variable moves. Outside the harness nothing changes: the
//! dev-mode namespace works as before.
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
    /// The real user's own locations ([`real_user_roots_of_home`]): nothing
    /// of a test daemon may lie at or below one of them, worktree namespace
    /// or not.
    pub real_user_roots: Vec<PathBuf>,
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
            real_user_roots: Vec::new(),
        }
    }

    /// These locations, plus the real user's own of each of `homes`
    /// ([`real_user_roots_of_home`]).
    #[must_use]
    pub fn with_real_user_homes(mut self, homes: impl IntoIterator<Item = PathBuf>) -> Self {
        for home in homes {
            for root in real_user_roots_of_home(&home) {
                if !self.real_user_roots.contains(&root) {
                    self.real_user_roots.push(root);
                }
            }
        }
        self
    }
}

/// The homes of the real user this process runs for: the one
/// [`ah_core::resolve_real_user_home`] names (the `_AH_TEST_HOME` stand-in
/// when a test sets it) and the OS account's own
/// ([`ah_core::user_home::resolve_os_account_home`]), which ignores every
/// variable, so a test that redirected both `HOME` and `_AH_TEST_HOME` still
/// cannot make the developer's home acceptable.
pub fn real_user_homes() -> Vec<PathBuf> {
    let mut homes = Vec::new();
    for home in [
        ah_core::resolve_real_user_home(),
        ah_core::user_home::resolve_os_account_home(),
    ]
    .into_iter()
    .flatten()
    {
        if home.is_absolute() && !homes.contains(&home) {
            homes.push(home);
        }
    }
    homes
}

/// The locations Agent Harbor keeps a user's state, logs and configuration
/// in, for the user whose home is `home`: the product's own resolvers asked
/// with that home and no `XDG_*` variables (the primary state base, the
/// daemon database's directory and the log directory), and the default user
/// configuration directory. A dev-mode worktree namespace lies inside them.
///
/// - Linux: `~/.local/state/agent-harbor`, `~/.local/share/agent-harbor`
///   (also the log directory), `~/.config/agent-harbor`;
/// - macOS: `~/Library/Application Support/agent-harbor` (also the
///   configuration), `~/Library/Logs`;
/// - Windows: `%LOCALAPPDATA%\agent-harbor`, `%APPDATA%\agent-harbor` (also the
///   logs and the configuration) and `~\.config\agent-harbor`, with the
///   profile's own `AppData` folders.
pub fn real_user_roots_of_home(home: &Path) -> Vec<PathBuf> {
    let home_os = home.as_os_str().to_os_string();
    let roaming = home.join("AppData").join("Roaming").into_os_string();
    let local = home.join("AppData").join("Local").into_os_string();
    let env = |key: &str| match key {
        "HOME" | "USERPROFILE" => Some(home_os.clone()),
        "APPDATA" => Some(roaming.clone()),
        "LOCALAPPDATA" => Some(local.clone()),
        _ => None,
    };
    let mut roots = PrimaryLocations::of_user_with(env).state_roots;
    roots.extend(ah_logging::primary_log_dir_with(env));
    if !cfg!(target_os = "macos") {
        roots.push(home.join(".config").join("agent-harbor"));
    }
    let mut unique = Vec::new();
    for root in roots {
        if root.is_absolute() && !unique.contains(&root) {
            unique.push(root);
        }
    }
    unique
}

/// Where a daemon about to start would keep its state and write its log.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DaemonLocations {
    /// `(what, directory)` for each state directory.
    pub state_dirs: Vec<(&'static str, PathBuf)>,
    /// The log file, when the daemon logs to one.
    pub log_file: Option<PathBuf>,
    /// The user configuration file the daemon reads
    /// (`config_core::paths::resolve_user_config_path`): `$AH_HOME/config.toml`,
    /// else the platform default.
    pub config_file: Option<PathBuf>,
}

impl DaemonLocations {
    /// The locations the product's resolvers give this process: the state
    /// base (`AH_HOME`, else the platform default with the dev-mode
    /// namespace), the daemon database's directory (`AH_DAEMON_DB_PATH`,
    /// `AH_HOME`, else the default) and the PID file's directory (`pid_file`
    /// when the command names one, else `AH_DAEMON_PID_FILE` or the default),
    /// and the user configuration file it reads.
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
        let config_file =
            config_core::paths::resolve_user_config_path(&config_core::paths::system_config_path());
        Self {
            state_dirs,
            log_file: log_file.map(Path::to_path_buf),
            config_file: Some(config_file),
        }
    }
}

/// The refusal for a daemon whose locations are the primary's, if any.
pub fn check(primary: &PrimaryLocations, daemon: &DaemonLocations) -> Result<(), String> {
    check_real_user(primary, daemon)?;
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

/// The refusal for a daemon with a location at or below one of the real
/// user's own, if any: namespaced or not (module documentation, "The real
/// user's locations").
fn check_real_user(primary: &PrimaryLocations, daemon: &DaemonLocations) -> Result<(), String> {
    if primary.real_user_roots.is_empty() {
        return Ok(());
    }
    let roots: Vec<(PathBuf, &PathBuf)> =
        primary.real_user_roots.iter().map(|root| (normalize(root), root)).collect();
    let config_dir = daemon.config_file.as_ref().and_then(|file| file.parent());
    let locations = daemon
        .state_dirs
        .iter()
        .map(|(what, path)| (*what, path.as_path()))
        .chain(daemon.log_file.iter().map(|path| ("log file", path.as_path())))
        .chain(config_dir.map(|dir| ("configuration directory", dir)));
    for (what, path) in locations {
        let path_n = normalize(path);
        if let Some((_, root)) = roots.iter().find(|(root_n, _)| path_n.starts_with(root_n)) {
            return Err(refusal(&format!(
                "its {what} {} is under the real user's own {} (a dev-mode worktree namespace \
                 there is the user's too: the daemon would read the user's configuration and \
                 connect to the servers it names; specs/Local-State-Channels.md § \"Test \
                 processes\")",
                path.display(),
                root.display()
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
        &PrimaryLocations::of_user_with(env).with_real_user_homes(real_user_homes()),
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
        &PrimaryLocations::of_user_with(env).with_real_user_homes(real_user_homes()),
        &DaemonLocations {
            state_dirs: Vec::new(),
            log_file: Some(log_file.to_path_buf()),
            config_file: None,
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
            real_user_roots: Vec::new(),
        }
    }

    fn state(dir: &str) -> DaemonLocations {
        DaemonLocations {
            state_dirs: vec![("state directory", PathBuf::from(dir))],
            log_file: None,
            config_file: None,
        }
    }

    /// [`primary`] where `/u` is also the real user's home (its roots stand
    /// in for [`real_user_roots_of_home`]'s).
    fn primary_of_real_user() -> PrimaryLocations {
        PrimaryLocations {
            real_user_roots: vec![
                PathBuf::from("/u/state/agent-harbor"),
                PathBuf::from("/u/logs"),
                PathBuf::from("/u/config/agent-harbor"),
            ],
            ..primary()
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
            config_file: None,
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

    /// Under the real user's own locations the worktree namespace is no
    /// exemption: a namespace of the real user's state root, a log in a
    /// namespace of the real user's log directory and the real user's
    /// configuration are all refused (issue of 2026-11-20).
    #[test]
    fn the_real_users_locations_are_refused_namespaced_or_not() {
        for dir in [
            "/u/state/agent-harbor/repo-75cb4d66",
            "/u/state/agent-harbor/wt-deadbeef/run",
            "/u/state/agent-harbor",
        ] {
            let refusal = check(&primary_of_real_user(), &state(dir)).expect_err(dir);
            assert!(refusal.contains(dir), "{refusal}");
            assert!(
                refusal.contains("real user's own /u/state/agent-harbor"),
                "{refusal}"
            );
            assert!(refusal.contains("Test processes"), "{refusal}");
        }
        let log = DaemonLocations {
            state_dirs: Vec::new(),
            log_file: Some(PathBuf::from(
                "/u/logs/agent-harbor/repo-75cb4d66/agent-harbor.log",
            )),
            config_file: None,
        };
        let refusal = check(&primary_of_real_user(), &log).expect_err("namespaced log");
        assert!(refusal.contains("its log file"), "{refusal}");
        let config = DaemonLocations {
            state_dirs: vec![("state directory", PathBuf::from("/t/ah-home"))],
            log_file: Some(PathBuf::from("/t/ah-home/daemon.log")),
            config_file: Some(PathBuf::from("/u/config/agent-harbor/config.toml")),
        };
        let refusal = check(&primary_of_real_user(), &config).expect_err("user configuration");
        assert!(refusal.contains("its configuration directory"), "{refusal}");
    }

    /// Outside the real user's locations nothing changes: an isolated home,
    /// and a namespace of a `HOME` that is not the real user's (a test's
    /// scratch home), are allowed.
    #[test]
    fn a_namespace_outside_the_real_users_home_is_still_allowed() {
        let primary = PrimaryLocations {
            real_user_roots: vec![PathBuf::from("/real/state/agent-harbor")],
            ..primary()
        };
        let daemon = DaemonLocations {
            state_dirs: vec![(
                "state directory",
                PathBuf::from("/u/state/agent-harbor/repo-75cb4d66"),
            )],
            log_file: Some(PathBuf::from(
                "/u/logs/agent-harbor/repo-75cb4d66/agent-harbor.log",
            )),
            config_file: Some(PathBuf::from("/u/state/agent-harbor/config.toml")),
        };
        assert_eq!(check(&primary, &daemon), Ok(()));
        assert_eq!(
            check(&primary, &state("/t/ah-home")),
            Ok(()),
            "an isolated home"
        );
    }

    /// The real user's roots are the product's own locations of that home,
    /// never the home itself, so a test directory elsewhere in it is not
    /// refused.
    #[test]
    fn the_real_users_roots_are_the_products_locations_of_the_home() {
        let roots = real_user_roots_of_home(Path::new("/r"));
        assert!(!roots.contains(&PathBuf::from("/r")), "{roots:?}");
        if cfg!(target_os = "linux") {
            assert_eq!(
                roots,
                vec![
                    PathBuf::from("/r/.local/state/agent-harbor"),
                    PathBuf::from("/r/.local/share/agent-harbor"),
                    PathBuf::from("/r/.config/agent-harbor"),
                ]
            );
        }
        if cfg!(target_os = "macos") {
            assert_eq!(
                roots,
                vec![
                    PathBuf::from("/r/Library/Application Support/agent-harbor"),
                    PathBuf::from("/r/Library/Logs"),
                ]
            );
        }
    }
}
