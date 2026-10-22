// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Harbor's own sensitive state, as paths a sandbox must hide.
//!
//! Normative text: `specs/Sensitive-Data-Sources.md` § "Session availability:
//! three conditions, all required" ("The sandbox removes every other path"),
//! delivered by milestone SDS1. Every sandbox profile on every platform hides
//! this set, and no profile can un-hide it:
//!
//! - the daemon database (`daemon.sqlite`) and the CLI state database
//!   (`state.db`), with their SQLite `-wal`, `-shm` and `-journal` companions;
//! - the key files (`chat-history.master.key`, `sandbox-capability.key`) and
//!   the step-up factors (`step-up-factors.json`);
//! - the session recordings (`recordings/`);
//! - the credential vault (`credentials/vault/`).
//!
//! The set names **entries** inside Agent Harbor's directories rather than the
//! directories themselves. The directories also hold things a sandboxed session
//! legitimately uses: the daemon's control socket lives in `$AH_HOME` when that
//! is set, logs live next to `daemon.sqlite`, and the session's own artifact
//! directory (`recordings/<session>/artifacts`, granted read-write to the
//! session) lies inside `recordings/`. Each backend keeps such an explicitly
//! granted path reachable when it hides an ancestor of it (Linux carries the
//! mount across the hiding tmpfs, Seatbelt re-allows it after the deny, and the
//! AgentHarborFS classifier lets a nested carve-out win).
//!
//! The locations mirror the code that creates them:
//!
//! | Root | Linux | macOS | Windows |
//! | ---- | ----- | ----- | ------- |
//! | state (`Database::default_base_dir`) | `$XDG_STATE_HOME/agent-harbor` or `~/.local/state/agent-harbor` | `~/Library/Application Support/agent-harbor` | `%LOCALAPPDATA%\agent-harbor` |
//! | daemon data (`Database::default_daemon_path`, recordings) | `$XDG_DATA_HOME/agent-harbor` or `~/.local/share/agent-harbor` | `~/Library/Application Support/agent-harbor` | `%APPDATA%\agent-harbor` |
//! | credentials (`CredentialsConfig::storage_dir`) | `$XDG_CONFIG_HOME/agent-harbor/credentials` or `~/.config/agent-harbor/credentials` | the same, and `~/Library/Application Support/agent-harbor/credentials` | the same, and `%APPDATA%\agent-harbor\credentials` |
//!
//! `AH_HOME` adds a root (and `AH_HOME/credentials`); `AH_DAEMON_DB_PATH`,
//! `AH_CHAT_HISTORY_KEY_FILE` and `AH_RECORDINGS_DIR` add their explicit paths
//! (for `AH_DAEMON_DB_PATH` also the database's SQLite companions and the
//! `sandbox-capability.key` and `step-up-factors.json` the daemon keeps beside
//! it).
//!
//! The platform is a value ([`StatePlatform`]) and the environment is a lookup
//! function, so the macOS and Windows sets are computed and tested on every
//! host. Nothing here touches the filesystem except
//! [`agent_harbor_sensitive_paths_on_host`], which also covers the
//! per-worktree state directories that development builds create (see
//! [`crate::workspace::get_worktree_suffix`]).

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The directory name Agent Harbor uses under each platform base directory.
pub const APP_DIR_NAME: &str = "agent-harbor";

/// File names inside a state root that hold keys or database content.
pub const SENSITIVE_STATE_FILE_NAMES: &[&str] = &[
    "daemon.sqlite",
    "daemon.sqlite-wal",
    "daemon.sqlite-shm",
    "daemon.sqlite-journal",
    "state.db",
    "state.db-wal",
    "state.db-shm",
    "state.db-journal",
    "chat-history.master.key",
    "sandbox-capability.key",
    // The step-up factors (SDS6): the history passphrase's Argon2id verifier,
    // which a sandboxed agent could brute-force offline, and the step-up
    // passkeys, which it must not be able to replace.
    "step-up-factors.json",
];

/// Directory names inside a state root whose whole content is sensitive.
pub const SENSITIVE_STATE_DIR_NAMES: &[&str] = &["recordings", "vault"];

/// Directory names inside a credentials directory whose whole content is
/// sensitive.
pub const SENSITIVE_CREDENTIAL_DIR_NAMES: &[&str] = &["vault"];

/// The platform whose directory layout applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatePlatform {
    /// Linux and the other XDG Unix systems.
    Linux,
    /// macOS.
    MacOs,
    /// Windows.
    Windows,
}

impl StatePlatform {
    /// The layout of the running host.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// The directories that hold Agent Harbor state, before the sensitive entries
/// inside them are named.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentHarborStateRoots {
    /// Directories holding databases, key files and recordings.
    pub state_roots: Vec<PathBuf>,
    /// Credential storage directories (each may hold `vault/`).
    pub credential_dirs: Vec<PathBuf>,
    /// Paths named explicitly by environment overrides, hidden as they are.
    pub explicit_paths: Vec<PathBuf>,
}

/// An environment lookup: the value of a variable, or `None` when unset.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// The value of `key` as an absolute path. Empty and relative values are
/// treated as unset, as the code that creates these directories does for the
/// XDG variables (a relative XDG value is invalid per the XDG Base Directory
/// specification, <https://specifications.freedesktop.org/basedir-spec/latest/>).
fn absolute_var(env: EnvLookup<'_>, key: &str) -> Option<PathBuf> {
    env(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| looks_absolute(p))
}

/// Whether `path` is absolute on any supported platform. The Windows layout is
/// computed on every host for tests, so `C:\…` must count as absolute on Linux
/// too.
fn looks_absolute(path: &Path) -> bool {
    if path.is_absolute() {
        return true;
    }
    let text = path.to_string_lossy();
    let bytes = text.as_bytes();
    text.starts_with("\\\\")
        || text.starts_with('/')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
}

fn push_unique(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !out.contains(&path) {
        out.push(path);
    }
}

/// The directories holding Agent Harbor state on `platform`, resolved through
/// `env`.
pub fn agent_harbor_state_roots(
    platform: StatePlatform,
    env: EnvLookup<'_>,
) -> AgentHarborStateRoots {
    let mut roots = AgentHarborStateRoots::default();
    let home = match platform {
        StatePlatform::Windows => {
            absolute_var(env, "USERPROFILE").or_else(|| absolute_var(env, "HOME"))
        }
        StatePlatform::Linux | StatePlatform::MacOs => absolute_var(env, "HOME"),
    };

    // The `xdg` user-config location is honoured on every OS
    // (`config_core::paths::xdg_user_config_path`), so credentials may live
    // under `~/.config/agent-harbor` everywhere.
    let xdg_config =
        absolute_var(env, "XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
    if let Some(config) = xdg_config {
        push_unique(
            &mut roots.credential_dirs,
            config.join(APP_DIR_NAME).join("credentials"),
        );
    }

    match platform {
        StatePlatform::Linux => {
            let state = absolute_var(env, "XDG_STATE_HOME")
                .or_else(|| home.as_ref().map(|h| h.join(".local").join("state")));
            let data = absolute_var(env, "XDG_DATA_HOME")
                .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
            for base in [state, data].into_iter().flatten() {
                push_unique(&mut roots.state_roots, base.join(APP_DIR_NAME));
            }
        }
        StatePlatform::MacOs => {
            if let Some(home) = &home {
                let app = home.join("Library").join("Application Support").join(APP_DIR_NAME);
                push_unique(&mut roots.credential_dirs, app.join("credentials"));
                push_unique(&mut roots.state_roots, app);
            }
        }
        StatePlatform::Windows => {
            if let Some(local) = absolute_var(env, "LOCALAPPDATA") {
                push_unique(&mut roots.state_roots, local.join(APP_DIR_NAME));
            }
            if let Some(roaming) = absolute_var(env, "APPDATA") {
                let app = roaming.join(APP_DIR_NAME);
                push_unique(&mut roots.credential_dirs, app.join("credentials"));
                push_unique(&mut roots.state_roots, app);
            }
        }
    }

    if let Some(ah_home) = absolute_var(env, "AH_HOME") {
        push_unique(&mut roots.credential_dirs, ah_home.join("credentials"));
        push_unique(&mut roots.state_roots, ah_home);
    }
    if let Some(db) = absolute_var(env, "AH_DAEMON_DB_PATH") {
        let name = db.file_name().map(|n| n.to_string_lossy().into_owned());
        push_unique(&mut roots.explicit_paths, db.clone());
        if let Some(name) = name {
            for suffix in ["-wal", "-shm", "-journal"] {
                push_unique(
                    &mut roots.explicit_paths,
                    db.with_file_name(format!("{name}{suffix}")),
                );
            }
        }
        // The daemon keeps its sandbox-job capability key next to its
        // database (`ah_cli::sandbox_jobs::daemon_sandbox_state_dir`).
        push_unique(
            &mut roots.explicit_paths,
            db.with_file_name("sandbox-capability.key"),
        );
        // And its step-up factors (`ah_cli::daemon::runtime`).
        push_unique(
            &mut roots.explicit_paths,
            db.with_file_name("step-up-factors.json"),
        );
    }
    for key in ["AH_CHAT_HISTORY_KEY_FILE", "AH_RECORDINGS_DIR"] {
        if let Some(path) = absolute_var(env, key) {
            push_unique(&mut roots.explicit_paths, path);
        }
    }
    roots
}

/// The sensitive entries inside one state root.
fn entries_of_state_root(root: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    SENSITIVE_STATE_FILE_NAMES
        .iter()
        .chain(SENSITIVE_STATE_DIR_NAMES)
        .map(move |name| root.join(name))
}

/// The sensitive-data path set on `platform`, resolved through `env`, without
/// touching the filesystem. Paths that do not exist yet are included: a
/// rule-based backend (Seatbelt, the AgentHarborFS classifier) hides a file
/// created after the sandbox started too.
pub fn agent_harbor_sensitive_paths(platform: StatePlatform, env: EnvLookup<'_>) -> Vec<PathBuf> {
    let roots = agent_harbor_state_roots(platform, env);
    let mut out = Vec::new();
    for root in &roots.state_roots {
        for entry in entries_of_state_root(root) {
            push_unique(&mut out, entry);
        }
    }
    for dir in &roots.credential_dirs {
        for name in SENSITIVE_CREDENTIAL_DIR_NAMES {
            push_unique(&mut out, dir.join(name));
        }
    }
    for path in roots.explicit_paths {
        push_unique(&mut out, path);
    }
    out
}

/// [`agent_harbor_sensitive_paths`], plus the sensitive entries that exist in
/// the per-worktree subdirectories of each state root.
///
/// Development builds keep their state in `<root>/<worktree-suffix>/`
/// ([`crate::workspace::get_worktree_suffix`]); a sandbox started by one
/// worktree's build must not see another's. Only entries that exist are added
/// for these subdirectories, so a root's unrelated subdirectories
/// (`recordings/` itself, log directories) contribute nothing.
pub fn agent_harbor_sensitive_paths_on_host(
    platform: StatePlatform,
    env: EnvLookup<'_>,
) -> Vec<PathBuf> {
    let mut out = agent_harbor_sensitive_paths(platform, env);
    for root in agent_harbor_state_roots(platform, env).state_roots {
        let Ok(children) = std::fs::read_dir(&root) else {
            continue;
        };
        for child in children.filter_map(Result::ok) {
            let Ok(file_type) = child.file_type() else {
                continue;
            };
            if !file_type.is_dir() {
                continue;
            }
            let child = child.path();
            if SENSITIVE_STATE_DIR_NAMES.iter().any(|name| child == root.join(name)) {
                continue;
            }
            for entry in entries_of_state_root(&child) {
                if std::fs::symlink_metadata(&entry).is_ok() {
                    push_unique(&mut out, entry);
                }
            }
        }
    }
    out
}

/// The sensitive-data path set of the running host, from the process
/// environment: what every sandbox launched from this process hides.
pub fn host_agent_harbor_sensitive_paths() -> Vec<PathBuf> {
    agent_harbor_sensitive_paths_on_host(StatePlatform::current(), &|key| std::env::var_os(key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_of(pairs: &[(&str, &str)]) -> HashMap<String, OsString> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), OsString::from(v))).collect()
    }

    fn paths(platform: StatePlatform, pairs: &[(&str, &str)]) -> Vec<PathBuf> {
        let env = env_of(pairs);
        agent_harbor_sensitive_paths(platform, &|key| env.get(key).cloned())
    }

    #[test]
    fn linux_layout_covers_state_data_and_credentials() {
        let set = paths(StatePlatform::Linux, &[("HOME", "/home/u")]);
        for expected in [
            "/home/u/.local/state/agent-harbor/state.db",
            "/home/u/.local/state/agent-harbor/chat-history.master.key",
            "/home/u/.local/state/agent-harbor/recordings",
            "/home/u/.local/share/agent-harbor/daemon.sqlite",
            "/home/u/.local/share/agent-harbor/daemon.sqlite-wal",
            "/home/u/.local/share/agent-harbor/sandbox-capability.key",
            "/home/u/.local/share/agent-harbor/step-up-factors.json",
            "/home/u/.local/share/agent-harbor/recordings",
            "/home/u/.config/agent-harbor/credentials/vault",
        ] {
            assert!(
                set.contains(&PathBuf::from(expected)),
                "missing {expected}: {set:?}"
            );
        }
    }

    #[test]
    fn xdg_overrides_apply_only_when_absolute() {
        let set = paths(
            StatePlatform::Linux,
            &[
                ("HOME", "/home/u"),
                ("XDG_STATE_HOME", "/xs"),
                ("XDG_DATA_HOME", "relative/data"),
                ("XDG_CONFIG_HOME", ""),
            ],
        );
        assert!(set.contains(&PathBuf::from("/xs/agent-harbor/state.db")));
        assert!(set.contains(&PathBuf::from(
            "/home/u/.local/share/agent-harbor/daemon.sqlite"
        )));
        assert!(set.contains(&PathBuf::from(
            "/home/u/.config/agent-harbor/credentials/vault"
        )));
        assert!(!set.iter().any(|p| p.starts_with("relative")), "{set:?}");
    }

    #[test]
    fn macos_layout_uses_application_support() {
        let set = paths(StatePlatform::MacOs, &[("HOME", "/Users/u")]);
        let app = PathBuf::from("/Users/u/Library/Application Support/agent-harbor");
        for expected in [
            app.join("daemon.sqlite"),
            app.join("state.db"),
            app.join("chat-history.master.key"),
            app.join("sandbox-capability.key"),
            app.join("step-up-factors.json"),
            app.join("recordings"),
            app.join("credentials").join("vault"),
            PathBuf::from("/Users/u/.config/agent-harbor/credentials/vault"),
        ] {
            assert!(
                set.contains(&expected),
                "missing {}: {set:?}",
                expected.display()
            );
        }
    }

    #[test]
    fn windows_layout_uses_local_and_roaming_appdata() {
        let set = paths(
            StatePlatform::Windows,
            &[
                ("USERPROFILE", r"C:\Users\u"),
                ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
                ("APPDATA", r"C:\Users\u\AppData\Roaming"),
            ],
        );
        let local = PathBuf::from(r"C:\Users\u\AppData\Local").join("agent-harbor");
        let roaming = PathBuf::from(r"C:\Users\u\AppData\Roaming").join("agent-harbor");
        for expected in [
            local.join("state.db"),
            local.join("chat-history.master.key"),
            roaming.join("daemon.sqlite"),
            roaming.join("sandbox-capability.key"),
            roaming.join("step-up-factors.json"),
            roaming.join("recordings"),
            roaming.join("credentials").join("vault"),
        ] {
            assert!(
                set.contains(&expected),
                "missing {}: {set:?}",
                expected.display()
            );
        }
    }

    #[test]
    fn overrides_add_their_paths_but_never_whole_roots() {
        let set = paths(
            StatePlatform::Linux,
            &[
                ("HOME", "/home/u"),
                ("AH_HOME", "/ah"),
                ("AH_DAEMON_DB_PATH", "/db/d.sqlite"),
                ("AH_CHAT_HISTORY_KEY_FILE", "/keys/h.key"),
                ("AH_RECORDINGS_DIR", "/rec"),
            ],
        );
        for expected in [
            "/ah/daemon.sqlite",
            "/ah/chat-history.master.key",
            "/ah/credentials/vault",
            "/db/d.sqlite",
            "/db/d.sqlite-wal",
            "/db/d.sqlite-shm",
            "/db/sandbox-capability.key",
            "/db/step-up-factors.json",
            "/keys/h.key",
            "/rec",
        ] {
            assert!(
                set.contains(&PathBuf::from(expected)),
                "missing {expected}: {set:?}"
            );
        }
        // `$AH_HOME` also holds the daemon's control socket, which sandboxed
        // sessions reach the daemon through: the root itself stays visible.
        assert!(!set.contains(&PathBuf::from("/ah")));
        assert!(!set.contains(&PathBuf::from("/home/u/.local/state/agent-harbor")));
    }

    #[test]
    fn no_home_and_no_overrides_yields_nothing() {
        assert!(paths(StatePlatform::Linux, &[]).is_empty());
        assert!(paths(StatePlatform::Windows, &[]).is_empty());
    }

    #[test]
    fn host_scan_adds_existing_entries_of_worktree_subdirectories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("state").join("agent-harbor");
        let worktree = root.join("agent-harbor-1a2b3c4d");
        std::fs::create_dir_all(worktree.join("recordings")).expect("mkdir");
        std::fs::write(worktree.join("state.db"), b"").expect("seed");
        std::fs::create_dir_all(root.join("recordings").join("session-1")).expect("mkdir");
        let env = env_of(&[(
            "XDG_STATE_HOME",
            &dir.path().join("state").to_string_lossy(),
        )]);
        let set = agent_harbor_sensitive_paths_on_host(StatePlatform::Linux, &|key| {
            env.get(key).cloned()
        });
        assert!(set.contains(&worktree.join("state.db")), "{set:?}");
        assert!(set.contains(&worktree.join("recordings")), "{set:?}");
        assert!(
            !set.contains(&worktree.join("daemon.sqlite")),
            "absent entries are not added"
        );
        assert!(
            !set.iter().any(|p| p.starts_with(root.join("recordings").join("session-1"))),
            "recordings/ is not scanned as a worktree: {set:?}"
        );
    }
}
