// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Every directory Agent Harbor keeps its own host state under.
//!
//! **The one list.** Anything that presents a different filesystem to a process
//! that is still Agent Harbor — a branch view binding a clone over the user's
//! home dataset, a sandbox — must leave Agent Harbor's state live, or the
//! process reads and writes a stale copy of it: on 2026-10-16
//! `ah claude --branch <zfs branch>` re-ran itself inside the branch view,
//! resolved the branch again from `~/.local/share/agent-harbor/daemon.sqlite`,
//! found the clone's snapshot of that database (taken before the branch row was
//! written) and failed with "no branch on this host". The view carried
//! `~/.local/state/agent-harbor` (`state.db`) but not the daemon database
//! beside it, because its list of AH state named directories one by one and
//! missed one.
//!
//! So this list does not name *files*. Agent Harbor's resolvers each pick a
//! platform base directory — configuration, data, state, cache, runtime — and
//! join `agent-harbor` onto it (or honor `AH_HOME`, or an explicit per-artifact
//! override). This module enumerates the **bases**, under every resolution the
//! codebase uses for them (the XDG variable, the `$HOME` default, `dirs`, the
//! effective home), and joins `agent-harbor` onto each. A new store that follows
//! the convention is covered without being added here; one that does not (a new
//! `AH_*_DIR` override) belongs in [`EXPLICIT_DIRECTORY_OVERRIDES`].
//!
//! The entries are neither canonicalized nor checked for existence: callers do
//! both, because what they need differs (a bind needs an existing, canonical
//! directory; [`ensure_ah_state_roots_exist`] needs the spelled path).

use std::path::PathBuf;

/// The name every per-user Agent Harbor directory has under its platform base.
pub const AH_STATE_DIR_NAME: &str = "agent-harbor";

/// Variables that name an Agent Harbor state **directory** outright.
///
/// Each one replaces a directory that otherwise lives under one of the bases
/// (`AH_HOME` replaces all of them), so honoring the variable moves the state
/// out of the covered set; it has to be listed for the list to stay complete.
pub const EXPLICIT_DIRECTORY_OVERRIDES: &[&str] = &[
    "AH_HOME",
    "AH_CACHE_HOME",
    "AH_RECORDINGS_DIR",
    "AH_DETACHED_RUNS_DIR",
    "AH_AUTOMATION_SESSIONS_DIR",
];

/// Variables that name an Agent Harbor state **file**; its directory is a root.
pub const EXPLICIT_FILE_OVERRIDES: &[&str] = &["AH_DAEMON_DB_PATH", "AH_DAEMON_PID_FILE"];

fn non_empty_env(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|value| !value.is_empty()).map(PathBuf::from)
}

/// Every platform base directory an Agent Harbor resolver joins
/// [`AH_STATE_DIR_NAME`] onto, under each resolution the resolvers use.
fn platform_bases() -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = Vec::new();
    bases.extend(dirs::config_dir());
    bases.extend(dirs::data_dir());
    bases.extend(dirs::data_local_dir());
    bases.extend(dirs::state_dir());
    bases.extend(dirs::cache_dir());
    bases.extend(crate::user_home::resolve_effective_config_dir());
    bases.extend(crate::user_home::resolve_effective_local_data_dir());

    // The homes the resolvers derive defaults from: `$HOME` (read directly by
    // `ah-local-db` and others) and the effective home (`_AH_TEST_HOME`).
    let mut homes: Vec<PathBuf> = Vec::new();
    homes.extend(non_empty_env("HOME"));
    homes.extend(crate::user_home::resolve_effective_user_home());

    #[cfg(target_os = "macos")]
    for home in &homes {
        bases.push(home.join("Library").join("Application Support"));
        bases.push(home.join("Library").join("Caches"));
    }
    #[cfg(windows)]
    {
        let _ = &homes;
        bases.extend(non_empty_env("APPDATA"));
        bases.extend(non_empty_env("LOCALAPPDATA"));
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        // Some resolvers read the XDG variable literally, some only when it is
        // absolute; listing the literal value covers both.
        for variable in [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
            "XDG_RUNTIME_DIR",
        ] {
            bases.extend(non_empty_env(variable));
        }
        for home in &homes {
            bases.push(home.join(".config"));
            bases.push(home.join(".local").join("share"));
            bases.push(home.join(".local").join("state"));
            bases.push(home.join(".cache"));
        }
    }
    bases
}

/// Every directory under which Agent Harbor keeps host state, for this
/// process's environment: configuration (accounts, credential vault), the
/// daemon and CLI databases with what lives beside them (logs, recordings and
/// session reports, detached-run logs, the CAS, PID files), caches, the
/// managed state root with its agent homes, and every explicit override.
///
/// Sorted and deduplicated; see the module documentation for why it is
/// complete and what it does not check.
#[must_use]
pub fn ah_state_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> =
        platform_bases().into_iter().map(|base| base.join(AH_STATE_DIR_NAME)).collect();

    for variable in EXPLICIT_DIRECTORY_OVERRIDES {
        roots.extend(non_empty_env(variable));
    }
    for variable in EXPLICIT_FILE_OVERRIDES {
        if let Some(parent) = non_empty_env(variable).as_deref().and_then(std::path::Path::parent) {
            if !parent.as_os_str().is_empty() {
                roots.push(parent.to_path_buf());
            }
        }
    }

    // The managed state root (`ah-cli`'s `ah_managed_state_root`): `$AH_HOME`,
    // listed above, or `~/.agent-harbor`.
    if let Some(home) = crate::user_home::resolve_effective_user_home() {
        roots.push(home.join(".agent-harbor"));
    }
    if let Some(home) = non_empty_env("HOME") {
        roots.push(home.join(".agent-harbor"));
    }
    roots.extend(crate::user_home::ah_base_config_dir());

    // The databases, through their own resolvers: these already lie under a
    // base above (possibly below a dev-mode worktree suffix), and naming them
    // again keeps the list honest if a resolver ever moves.
    if let Ok(dir) = ah_local_db::Database::default_base_dir() {
        roots.push(dir);
    }
    if let Some(dir) = ah_local_db::Database::default_daemon_path()
        .ok()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
    {
        roots.push(dir);
    }
    roots.push(crate::session_report_file::session_recordings_root());

    roots.retain(|root| !root.as_os_str().is_empty());
    roots.sort();
    roots.dedup();
    roots
}

/// Create the Agent Harbor state roots that do not exist yet.
///
/// A root can only be kept live across a view if it exists before the view is
/// built: one that is missing is simply covered, and the first write inside the
/// view creates it in the clone, where the host never sees it. Only the
/// directories Agent Harbor owns are created — the `agent-harbor` leaves and
/// the explicit overrides — never a platform base on its own. A failure is
/// logged, not fatal: the directory just is not carried.
pub fn ensure_ah_state_roots_exist() {
    for root in ah_state_roots() {
        if root.exists() || !root.is_absolute() {
            continue;
        }
        match std::fs::create_dir_all(&root) {
            Ok(()) => tracing::debug!(
                path = %root.display(),
                "created an Agent Harbor state directory so a view keeps it live"
            ),
            Err(error) => tracing::warn!(
                path = %root.display(),
                %error,
                "cannot create an Agent Harbor state directory; a view will not keep it live"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    // A plain `cargo test` runs every test in one process: the tests below
    // that set variables are `#[serial_test::serial(env)]`, and the guard
    // restores what they changed.

    /// Restores the variables a test changes, whatever it asserts.
    struct EnvGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

    impl EnvGuard {
        fn set(pairs: &[(&'static str, Option<&Path>)]) -> Self {
            let saved = pairs.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
            for (key, value) in pairs {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
            EnvGuard(saved)
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    // Both call sites are `#[cfg(target_os = "linux")]`, so without the same
    // gate this is dead code on macOS and `-D warnings` fails the whole
    // `ah-core` lib test there.
    #[cfg(target_os = "linux")]
    fn covered(roots: &[PathBuf], path: &Path) -> bool {
        roots.iter().any(|root| path.starts_with(root))
    }

    /// The default layout: no `AH_HOME`, XDG variables unset — the layout of
    /// the 2026-10-16 failure, where the daemon database under
    /// `~/.local/share/agent-harbor` was not a root.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn every_default_ah_store_lies_under_a_state_root() {
        let home = tempfile::TempDir::new().expect("home");
        let mut pairs: Vec<(&'static str, Option<&Path>)> = vec![
            ("HOME", Some(home.path())),
            (crate::AH_TEST_HOME_ENV, Some(home.path())),
        ];
        for variable in EXPLICIT_DIRECTORY_OVERRIDES.iter().chain(EXPLICIT_FILE_OVERRIDES) {
            pairs.push((variable, None));
        }
        for variable in [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_STATE_HOME",
            "XDG_CACHE_HOME",
        ] {
            pairs.push((variable, None));
        }
        let _env = EnvGuard::set(&pairs);

        let roots = ah_state_roots();
        let daemon_db = ah_local_db::Database::default_daemon_path().expect("daemon db");
        let state_db = ah_local_db::Database::default_path().expect("state db");
        let h = home.path();
        let stores = [
            daemon_db.clone(),
            daemon_db.with_file_name("agent-harbor.log"),
            daemon_db.with_file_name("detached-runs"),
            state_db,
            crate::session_report_file::session_recordings_root(),
            h.join(".local/share/agent-harbor/daemon.sqlite"),
            h.join(".local/share/agent-harbor/recordings"),
            h.join(".local/share/agent-harbor/cas"),
            h.join(".local/state/agent-harbor/server.pid"),
            h.join(".config/agent-harbor/config.toml"),
            h.join(".config/agent-harbor/credentials"),
            h.join(".cache/agent-harbor/worktrees"),
            h.join(".agent-harbor/agent-homes"),
        ];
        for store in &stores {
            assert!(
                covered(&roots, store),
                "{} is Agent Harbor state but lies under none of {roots:?}",
                store.display()
            );
        }
        // Nothing broader than Agent Harbor's own directories.
        for root in &roots {
            assert_ne!(root, h, "the home itself must never be a state root");
            assert!(
                root.components().any(|part| {
                    let part = part.as_os_str();
                    part == AH_STATE_DIR_NAME || part == ".agent-harbor"
                }),
                "{} is not an Agent Harbor directory",
                root.display()
            );
        }
    }

    /// Relocated stores follow their variables.
    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::serial(env)]
    fn relocated_ah_stores_lie_under_a_state_root() {
        let base = tempfile::TempDir::new().expect("base");
        let b = base.path();
        let data = b.join("xdg-data");
        let state = b.join("xdg-state");
        let config = b.join("xdg-config");
        let cache = b.join("xdg-cache");
        let recordings = b.join("recordings-elsewhere");
        let daemon_db = b.join("db-elsewhere/daemon.sqlite");
        let _env = EnvGuard::set(&[
            ("HOME", Some(&b.join("home"))),
            (crate::AH_TEST_HOME_ENV, None),
            ("AH_HOME", None),
            ("XDG_DATA_HOME", Some(&data)),
            ("XDG_STATE_HOME", Some(&state)),
            ("XDG_CONFIG_HOME", Some(&config)),
            ("XDG_CACHE_HOME", Some(&cache)),
            ("AH_RECORDINGS_DIR", Some(&recordings)),
            ("AH_DAEMON_DB_PATH", Some(&daemon_db)),
        ]);
        let roots = ah_state_roots();
        for store in [
            data.join("agent-harbor/daemon.sqlite"),
            state.join("agent-harbor/state.db"),
            config.join("agent-harbor/config.toml"),
            cache.join("agent-harbor/x"),
            recordings.join("session/recording.ahr"),
            daemon_db.clone(),
            ah_local_db::Database::default_daemon_path().expect("daemon db"),
        ] {
            assert!(
                covered(&roots, &store),
                "{} lies under none of {roots:?}",
                store.display()
            );
        }
    }

    #[test]
    #[serial_test::serial(env)]
    fn an_explicit_ah_home_is_a_root() {
        let ah_home = tempfile::TempDir::new().expect("ah home");
        let _env = EnvGuard::set(&[("AH_HOME", Some(ah_home.path()))]);
        assert!(ah_state_roots().contains(&ah_home.path().to_path_buf()));
    }
}
