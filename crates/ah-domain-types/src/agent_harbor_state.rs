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
//! - the key files (`chat-history.master.key`, `sandbox-capability.key`, and
//!   `daemon-db.key`, the Linux key file of the daemon key that encrypts
//!   `daemon.sqlite`) and the step-up factors (`step-up-factors.json`);
//! - the session recordings (`recordings/`);
//! - the connector proposal directory and its approver credential (`connector-proposals/`);
//! - the credential vault (`credentials/vault/`), the credential registry's
//!   key files (`credentials/keys/`) and its login acquisition directory
//!   (`credentials/temp/`);
//! - the remote-server API keys `ah server add` stores beside the user
//!   configuration file (`keys/<name>.apikey`, `ah_cli::server_catalog`), in
//!   every directory a user `config.toml` can live in;
//! - on Linux and macOS, the daemon's own endpoints in each state root
//!   ([`DAEMON_ENDPOINT_FILE_NAMES`]: `daemon.sock`, `acp.sock`, `server.pid`,
//!   since 2026-11-25, SDS1's note of that date; the Background Process's
//!   `ah-background.sock` and `ah-background.lock` since 2026-11-27).
//!
//! The set names **entries** inside Agent Harbor's directories rather than the
//! directories themselves. The directories also hold things a sandboxed session
//! legitimately uses: the task-manager socket an `AH_HOME` daemon binds in
//! `$AH_HOME/run/task-manager/` (`specs/Auto-Daemonization.md` AD-AREQ10),
//! the agents' managed homes under `$AH_HOME/agents/`, the user `config.toml`,
//! logs next to `daemon.sqlite`, and the session's own artifact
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
//! | user configuration (`config_core::paths::resolve_user_config_path`) | `$XDG_CONFIG_HOME/agent-harbor` or `~/.config/agent-harbor` | the same, and `~/Library/Application Support/agent-harbor` | the same, `%HOME%\.config\agent-harbor`, and `%APPDATA%\agent-harbor` |
//!
//! `AH_HOME` adds a root (and `AH_HOME/credentials`, and is a user
//! configuration directory); `AH_USER_CONFIG_LOCATION` adds the directory of
//! the file it names as a user configuration directory; `AH_DAEMON_DB_PATH`,
//! `AH_CHAT_HISTORY_KEY_FILE` and `AH_RECORDINGS_DIR` add their explicit paths
//! (for `AH_DAEMON_DB_PATH` also the database's SQLite companions and the
//! `sandbox-capability.key`, `daemon-db.key` and `step-up-factors.json` the
//! daemon keeps beside it).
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

/// The directory name of Agent Harbor's managed state root under the user's
/// home, `~/.agent-harbor`: where `ah agent start` keeps the agents' managed
/// homes (`agents/<agent>`) when `AH_HOME` is unset
/// (`ah_cli::agent::start::ah_managed_state_root`).
pub const MANAGED_STATE_DIR_NAME: &str = ".agent-harbor";

/// The directories of a managed state root that hold what agents and sessions
/// may not read of each other: the agents' managed homes, the sessions'
/// agent-config directories and the projected host-home credentials
/// (`ah_cli`'s `HOST_HOME_PROJECTIONS_DIR`). The Linux sandbox hides them in a
/// root it cannot hide whole, carrying across what the launch grants inside
/// them. They are not in [`SENSITIVE_STATE_DIR_NAMES`], whose consumers on
/// every platform hide an entry without such an exception.
pub const MANAGED_AGENT_DIR_NAMES: &[&str] =
    &["agents", "agent-config/sessions", "host-home-credentials"];

/// The daemon database's file name in its directory
/// (`ah_local_db::Database::default_daemon_path`).
pub const DAEMON_DATABASE_FILE_NAME: &str = "daemon.sqlite";

/// File names inside a state root that hold keys or database content.
pub const SENSITIVE_STATE_FILE_NAMES: &[&str] = &[
    DAEMON_DATABASE_FILE_NAME,
    "daemon.sqlite-wal",
    "daemon.sqlite-shm",
    "daemon.sqlite-journal",
    "state.db",
    "state.db-wal",
    "state.db-shm",
    "state.db-journal",
    "chat-history.master.key",
    "sandbox-capability.key",
    // The daemon key's Linux key file (SDS3), beside `daemon.sqlite`: with it a
    // sandboxed agent could decrypt the daemon database it cannot open.
    DAEMON_DB_KEY_FILE_NAME,
    // The step-up factors (SDS6): the history passphrase's Argon2id verifier,
    // which a sandboxed agent could brute-force offline, and the step-up
    // passkeys, which it must not be able to replace.
    "step-up-factors.json",
];

/// File names inside a state root of the daemon's own endpoints, hidden on
/// Linux and macOS ([`daemon_endpoints_of_state_root`]): its control socket
/// (`ah_server::paths::default_control_socket_path`), its ACP socket
/// (`ah_acp_bridge::default_uds_path`) and its PID file
/// (`ah_server::paths::default_pid_file_path`), each of which an `AH_HOME`
/// daemon keeps in `$AH_HOME`.
///
/// A sandboxed workload needs none of them. It is handed the task-manager
/// socket, which an `AH_HOME` daemon binds in its own `run/task-manager/`
/// leaf (`specs/Auto-Daemonization.md` AD-AREQ10) and the launch carries;
/// and a workload that could connect to the control socket could ask the
/// daemon to change what it launches next. The control socket refuses such
/// requests to a sandboxed peer on its own (`ah_server::rpc::server`'s launch
/// boundary); hiding the socket is the other half
/// (`specs/Sensitive-Data-Sources.md` SDS1, note of 2026-11-25).
///
/// Beside the PID file, the set also names the Background Process's
/// (`ah-background`) launcher control socket and instance lock
/// (`ah_server::paths::background_launcher_socket_path` and
/// `background_instance_lock_path`, `ah-background.sock` and
/// `ah-background.lock` beside `server.pid` unless their own overrides move
/// them): the socket is a control endpoint of an unsandboxed process, and no
/// workload has a use for either.
///
/// The transition path `task-manager.sock` beside them
/// ([`TASK_MANAGER_TRANSITION_SOCKET_FILE_NAME`]) is not named: older clients
/// still use it, and it serves the task-manager protocol the carried leaf
/// serves anyway.
pub const DAEMON_ENDPOINT_FILE_NAMES: &[&str] = &[
    "daemon.sock",
    "acp.sock",
    "server.pid",
    "ah-background.sock",
    "ah-background.lock",
];

/// The file name of the task-manager socket's transition path directly in
/// `$AH_HOME` (`ah_core::task_manager_wire::TASK_MANAGER_SOCKET_FILE`), which
/// an `AH_HOME` too long for its `run/task-manager/` socket path binds
/// instead (`specs/Auto-Daemonization.md` AD-AREQ10). A launch handed that
/// socket carries this one file across the hidden root
/// (`sandbox_core`'s whole-root hiding).
pub const TASK_MANAGER_TRANSITION_SOCKET_FILE_NAME: &str = "task-manager.sock";

/// The directory name the daemon's control and ACP sockets fall back to on
/// Linux when `XDG_RUNTIME_DIR` is unset: `agentharbor` (no hyphen) under
/// `dirs::data_local_dir()` (`$XDG_DATA_HOME`, else `~/.local/share`), with a
/// development build's worktree suffix below it
/// (`ah_server::paths::default_control_socket_path`,
/// `ah_acp_bridge::default_uds_path`). See [`linux_daemon_socket_fallback_dir`].
pub const DAEMON_SOCKET_FALLBACK_DIR_NAME: &str = "agentharbor";

/// The Linux daemon's socket directory when `XDG_RUNTIME_DIR` is unset
/// ([`DAEMON_SOCKET_FALLBACK_DIR_NAME`] under `$XDG_DATA_HOME`, else
/// `$HOME/.local/share`), resolved through `env`, or `None` without an
/// absolute base. A daemon started where no user session exports
/// `XDG_RUNTIME_DIR` (a cron job, `su`, a service without a login session)
/// binds `daemon.sock` and `acp.sock` there, outside the runtime directory a
/// sandbox hides; it holds nothing a workload uses.
pub fn linux_daemon_socket_fallback_dir(env: EnvLookup<'_>) -> Option<PathBuf> {
    absolute_var(env, "XDG_DATA_HOME")
        .or_else(|| absolute_var(env, "HOME").map(|home| home.join(".local").join("share")))
        .map(|base| base.join(DAEMON_SOCKET_FALLBACK_DIR_NAME))
}

/// The directories the Linux sandbox hides whole, resolved through `env`:
/// every state root ([`agent_harbor_state_roots`]), the managed state root
/// `$HOME/.agent-harbor` ([`MANAGED_STATE_DIR_NAME`], whether or not
/// `AH_HOME` names it), the daemon's socket fallback directory
/// ([`linux_daemon_socket_fallback_dir`]) and
/// `daemon_dir`, the directory of the daemon the launch belongs to (which
/// the environment may no longer name). Each once, in that order.
///
/// `daemon_dir` is included only when it is one of the other directories or
/// lies inside one (a development build's per-worktree directory under
/// `$XDG_DATA_HOME/agent-harbor`). `AH_DAEMON_DB_PATH` can put the database in
/// any directory, `$HOME` included, and a directory that is not Agent
/// Harbor's own holds the user's other files: hiding it whole would hide
/// them from the workload, and creating it would write outside Agent
/// Harbor's directories. Such a directory keeps the entry-by-entry hiding of
/// its sensitive entries, which covers only what exists when the sandbox
/// starts.
///
/// A mount can only cover a path that exists, so the launcher creates the
/// missing ones before it forks ([`ensure_state_roots_exist`]): an endpoint a
/// daemon creates in one later is then covered too.
pub fn linux_state_roots_to_hide(env: EnvLookup<'_>, daemon_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for root in agent_harbor_state_roots(StatePlatform::Linux, env).state_roots {
        push_unique(&mut roots, root);
    }
    if let Some(home) = absolute_var(env, "HOME") {
        push_unique(&mut roots, home.join(MANAGED_STATE_DIR_NAME));
    }
    if let Some(dir) = linux_daemon_socket_fallback_dir(env) {
        push_unique(&mut roots, dir);
    }
    if let Some(dir) = daemon_dir
        .filter(|dir| dir.is_absolute())
        .filter(|dir| roots.iter().any(|root| dir.starts_with(root)))
    {
        push_unique(&mut roots, dir.to_path_buf());
    }
    roots
}

/// A state root [`ensure_state_roots_exist`] did not create, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedStateRoot {
    /// The root left missing.
    pub root: PathBuf,
    /// Why it was not created, for the caller's warning.
    pub reason: String,
}

/// Create each of `roots` that does not exist, owner-only (`0700`, and so
/// every missing ancestor), as [`AgentHarborProtectedConfig::ensure_exist`]
/// creates the configuration directories. An existing path, a symbolic link
/// included, is left exactly as it is. Relative paths are skipped.
///
/// Two kinds of missing root are skipped rather than created, and returned
/// so the caller can warn; the sandbox then has no directory to cover, and a
/// daemon that creates the root during the session is visible in it:
///
/// - a root whose nearest existing ancestor belongs to a user other than
///   `creator_uid` (the launcher's effective UID): under `sudo` with the
///   user's `HOME`, creating it would leave a root-owned directory in the
///   user's home that the user's own daemon could not write;
/// - a root whose creation is refused because the location is not writable
///   to the caller (`EACCES`, `EROFS`; a `HOME` that does not exist, such as
///   the Nix build sandbox's `/homeless-shelter`, fails this way). A daemon
///   running as the same user cannot create the root there either, so no
///   daemon endpoint can appear in it during the session, and refusing the
///   launch would protect nothing.
///
/// A root under `passwd_home`, the account's own passwd home, follows the
/// stricter rule of [`AgentHarborProtectedConfig::ensure_exist_for_launch`]
/// instead: creation is always tried, and a failure is skipped only when a
/// workload of the account could not create the root either (`EROFS`, or
/// `EACCES`/`EPERM` under a folder of another account that the account
/// cannot move aside). A folder of the account's own that lacks its write
/// bit, a file or link of its own on the way, and every other failure
/// refuse the launch there.
///
/// # Errors
///
/// Any other failure (a file where a directory should be, an I/O error): the
/// caller must not start a sandbox then, because a root created during the
/// session would not be hidden.
pub fn ensure_state_roots_exist(
    roots: &[PathBuf],
    creator_uid: u32,
    passwd_home: Option<&Path>,
) -> std::io::Result<Vec<SkippedStateRoot>> {
    let passwd_home = bounding_passwd_home(passwd_home);
    let mut skipped = Vec::new();
    for root in roots.iter().filter(|root| root.is_absolute()) {
        if std::fs::symlink_metadata(root).is_ok() {
            continue;
        }
        if passwd_home.is_some_and(|home| root.starts_with(home)) {
            if let Err(e) = create_private_dir_all(root) {
                let Some(reason) = unwritable_to_the_account(root, &e, creator_uid) else {
                    return Err(not_skipped(root, e));
                };
                skipped.push(SkippedStateRoot {
                    root: root.clone(),
                    reason,
                });
            }
            continue;
        }
        if let Some((ancestor, owner)) =
            nearest_existing_ancestor_owner(root).filter(|(_, owner)| *owner != creator_uid)
        {
            skipped.push(SkippedStateRoot {
                root: root.clone(),
                reason: format!(
                    "its nearest existing ancestor {} belongs to UID {owner}, not to the \
                     launcher's UID {creator_uid}",
                    ancestor.display()
                ),
            });
            continue;
        }
        match create_private_dir_all(root) {
            Ok(()) => {}
            Err(e) if is_unwritable_location(&e) => skipped.push(SkippedStateRoot {
                root: root.clone(),
                reason: format!("its location is not writable: {e}"),
            }),
            Err(e) => return Err(e),
        }
    }
    Ok(skipped)
}

/// The nearest ancestor of `path` that exists (following symbolic links, so
/// it is the directory a creation would write into) and its owner's UID.
/// `None` off Unix, where ownership is not checked.
fn nearest_existing_ancestor_owner(path: &Path) -> Option<(PathBuf, u32)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        path.ancestors().skip(1).find_map(|ancestor| {
            Some((
                ancestor.to_path_buf(),
                std::fs::metadata(ancestor).ok()?.uid(),
            ))
        })
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

/// Why the account of `creator_uid` cannot create `path` either, given
/// that the launcher, running as that account, tried and failed with
/// `error`; `None` when a workload of the account might create it, and the
/// launch must then be refused. Only two failures qualify:
///
/// - `EROFS`, a read-only file system;
/// - `EACCES`/`EPERM` where the nearest existing entry on the way is a real
///   directory (not a link, not a file) that belongs to another account;
///
/// and in both cases only when neither that directory nor any folder or
/// link above it can be moved aside by the account
/// ([`nearest_existing_foreign_directory`]).
///
/// Everything else might be the workload's to change: a folder of the
/// account's own lacking only its write bit (it may `chmod` it), a file or
/// link of its own on the way (it may remove it), a passing failure (disk
/// full, quota, I/O, open files).
fn unwritable_to_the_account(
    path: &Path,
    error: &std::io::Error,
    creator_uid: u32,
) -> Option<String> {
    let permission = match error.kind() {
        std::io::ErrorKind::ReadOnlyFilesystem => false,
        std::io::ErrorKind::PermissionDenied => true,
        _ => return None,
    };
    let (entry, owner) = nearest_existing_foreign_directory(path, creator_uid, permission)?;
    Some(if permission {
        format!(
            "its nearest existing folder {} belongs to UID {owner}, not to the launcher's UID \
             {creator_uid}: {error}",
            entry.display()
        )
    } else {
        format!(
            "its nearest existing folder {} is on a read-only file system: {error}",
            entry.display()
        )
    })
}

/// The nearest existing entry on the way to `path`, looked at without
/// following a link, and its owner, when it is a real directory, of an
/// account other than `creator_uid` if `foreign`, and nothing on the way to
/// it can be moved aside by the account ([`movable_on_the_way`]), neither
/// on the path as written nor on the real path behind its links. `None`
/// otherwise, and always off Unix.
fn nearest_existing_foreign_directory(
    path: &Path,
    creator_uid: u32,
    foreign: bool,
) -> Option<(PathBuf, u32)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let (entry, meta) = path
            .ancestors()
            .find_map(|entry| Some((entry, std::fs::symlink_metadata(entry).ok()?)))?;
        if !meta.file_type().is_dir() || (foreign && meta.uid() == creator_uid) {
            return None;
        }
        let along = paths_along_links(entry)?;
        if along.iter().any(|walked| movable_on_the_way(walked, creator_uid)) {
            return None;
        }
        Some((entry.to_path_buf(), meta.uid()))
    }
    #[cfg(not(unix))]
    {
        let _ = (path, creator_uid, foreign);
        None
    }
}

/// The paths a lookup of the absolute `entry` walks, link by link: `entry`
/// as written, then the same path with its topmost link replaced by that
/// link's target, and so on until no link is left (the real path). Every
/// link of a row (`/home/u` -> `/srv/x` -> `/data/real`) lies on one of
/// them, so each place a link could be replaced is checked. `None`, and the
/// path is not skipped, when `entry` is not a plain absolute path, after 40
/// links (a loop), when a link cannot be read, or when a target's `..` would
/// go up past a part of that target (whose links are not known yet).
#[cfg(unix)]
fn paths_along_links(entry: &Path) -> Option<Vec<PathBuf>> {
    use std::path::Component;
    let plain = |path: &Path| {
        path.is_absolute()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
    };
    if !plain(entry) {
        return None;
    }
    let mut walked = vec![entry.to_path_buf()];
    for _ in 0..40 {
        let current = walked.last()?;
        let ancestors: Vec<&Path> = current.ancestors().collect();
        let Some(link) = ancestors.into_iter().rev().find(|ancestor| {
            std::fs::symlink_metadata(ancestor).is_ok_and(|meta| meta.file_type().is_symlink())
        }) else {
            return Some(walked);
        };
        let rest = current.strip_prefix(link).ok()?.to_path_buf();
        let target = std::fs::read_link(link).ok()?;
        // Everything above `link` is free of links (it is the topmost one),
        // so a `..` may go up through it; a part the target itself names
        // may be a link, so a `..` after it is not resolved here.
        let mut next = link.parent()?.to_path_buf();
        let mut known = next.components().count();
        for part in target.components() {
            match part {
                Component::RootDir => {
                    next = PathBuf::from("/");
                    known = 1;
                }
                Component::CurDir => {}
                Component::ParentDir => {
                    if next.components().count() > known {
                        return None;
                    }
                    next.pop();
                    known = next.components().count();
                }
                Component::Normal(name) => next.push(name),
                Component::Prefix(_) => return None,
            }
        }
        walked.push(next.join(rest));
    }
    None
}

/// Whether the account of `creator_uid` (this process) could rename or
/// remove `entry` or anything above it, and so put a folder of its own in
/// its place: renaming an entry needs write permission on its parent, which
/// the account has now or, owning the parent, may give itself with `chmod`;
/// in a sticky parent it must also own the entry or the parent. `true` when
/// an entry cannot be looked at.
#[cfg(unix)]
fn movable_on_the_way(entry: &Path, creator_uid: u32) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    entry.ancestors().any(|moved| {
        let Some(parent) = moved.parent() else {
            return false;
        };
        let (Ok(moved_meta), Ok(parent_meta)) =
            (std::fs::symlink_metadata(moved), std::fs::metadata(parent))
        else {
            return true;
        };
        let own_parent = parent_meta.uid() == creator_uid;
        let sticky = parent_meta.mode() & 0o1000 != 0;
        (may_write_as_effective(parent) || own_parent)
            && (!sticky || own_parent || moved_meta.uid() == creator_uid)
    })
}

/// `error`, for the `path` under the passwd home the launcher could not
/// create and does not skip, naming the path and what would let a launch
/// skip it.
fn not_skipped(path: &Path, error: std::io::Error) -> std::io::Error {
    let named = path.display();
    std::io::Error::new(
        error.kind(),
        format!(
            "{named}: {error} (under the account's passwd home only a folder of another account, or a \
             read-only file system, that the account cannot move aside is skipped; check the \
             owner and mode of the folders on the way)"
        ),
    )
}

/// `passwd_home` when it can bound anything: `/` holds every path, so a
/// passwd home of `/` (some system and dynamic accounts) skips nothing.
fn bounding_passwd_home(passwd_home: Option<&Path>) -> Option<&Path> {
    passwd_home.filter(|home| home.parent().is_some())
}

/// Whether this process may write `dir`, by its effective IDs
/// (`faccessat(AT_EACCESS)`); `true` when that cannot be told.
#[cfg(unix)]
fn may_write_as_effective(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(dir) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return true;
    };
    // SAFETY: `dir` is a valid NUL-terminated string for the call.
    unsafe { libc::faccessat(libc::AT_FDCWD, dir.as_ptr(), libc::W_OK, libc::AT_EACCESS) == 0 }
}

/// Whether `error` says the caller may not write the location at all
/// (`EACCES`/`EPERM`, `EROFS`), as opposed to a failure the launch must not
/// run past.
fn is_unwritable_location(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    )
}

/// Whether `dir` holds a daemon's state: its database
/// ([`DAEMON_DATABASE_FILE_NAME`]) or one of its endpoints
/// ([`DAEMON_ENDPOINT_FILE_NAMES`]).
pub fn holds_daemon_state(dir: &Path) -> bool {
    std::iter::once(DAEMON_DATABASE_FILE_NAME)
        .chain(DAEMON_ENDPOINT_FILE_NAMES.iter().copied())
        .any(|name| std::fs::symlink_metadata(dir.join(name)).is_ok())
}

/// The first daemon directory ([`holds_daemon_state`]) at `path` or directly
/// below it, or `None`. The search stops one level down: a daemon directory
/// is a state root or a per-worktree directory directly in one, and a
/// carried working directory can be arbitrarily large.
pub fn daemon_state_dir_at_or_below(path: &Path) -> Option<PathBuf> {
    if holds_daemon_state(path) {
        return Some(path.to_path_buf());
    }
    std::fs::read_dir(path)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .find(|dir| holds_daemon_state(dir))
}

/// The daemon's endpoints in `root` ([`DAEMON_ENDPOINT_FILE_NAMES`]) on
/// `platform`: on Linux and macOS, the platforms whose control socket can
/// attest its peer and whose sandboxes the decision of 2026-11-25 covers;
/// none on Windows.
pub fn daemon_endpoints_of_state_root(
    platform: StatePlatform,
    root: &Path,
) -> impl Iterator<Item = PathBuf> + '_ {
    let names: &[&str] = match platform {
        StatePlatform::Linux | StatePlatform::MacOs => DAEMON_ENDPOINT_FILE_NAMES,
        StatePlatform::Windows => &[],
    };
    names.iter().map(move |name| root.join(name))
}

/// The file name of the daemon key's Linux key file (SDS3,
/// `ah_local_db::history::migration::DAEMON_DB_KEY_FILE_NAME`), kept beside
/// `daemon.sqlite` when the key is not in the Secret Service
/// (`specs/Encrypted-Chat-History-Database.md` § "Encrypting `daemon.sqlite`
/// (SDS3)").
pub const DAEMON_DB_KEY_FILE_NAME: &str = "daemon-db.key";

/// The environment variable every launcher of an agent's sandbox sets in the
/// sandboxed workload, to `1` ([`AGENT_SANDBOX_ENV_VALUE`]): what a process
/// reads to know it runs in an agent's sandbox, so that it never tries to
/// load the daemon key (`specs/Encrypted-Chat-History-Database.md` § "Who
/// loads the daemon key", `ah_local_db::daemon_db_key`). On Linux the
/// sandbox's setup helper sets it last, after the caller's environment and
/// after a cleared environment, so neither the caller nor an inherited value
/// can drop it (`sandbox_core`). It is a convenience, not the protection: the
/// sandbox hides the key's storage ([`DAEMON_DB_KEY_FILE_NAME`]).
pub const AGENT_SANDBOX_ENV: &str = "AH_AGENT_SANDBOX";

/// The value of [`AGENT_SANDBOX_ENV`] in a sandboxed workload.
pub const AGENT_SANDBOX_ENV_VALUE: &str = "1";

/// Mark the environment `env` of a sandboxed workload with
/// [`AGENT_SANDBOX_ENV`]` = `[`AGENT_SANDBOX_ENV_VALUE`]: every earlier
/// spelling of the variable (an inherited `0`, a value pushed by an earlier
/// step; compared case-insensitively, as Windows does) is removed and the
/// marker is appended last, so a launcher that applies `env` in order ends
/// with the marker set. A launcher calls this after its last change to `env`.
pub fn mark_agent_sandbox_env(env: &mut Vec<(String, String)>) {
    env.retain(|(name, _)| !name.eq_ignore_ascii_case(AGENT_SANDBOX_ENV));
    env.push((
        AGENT_SANDBOX_ENV.to_string(),
        AGENT_SANDBOX_ENV_VALUE.to_string(),
    ));
}

/// The directory, beside the daemon database, holding the approver credential
/// of the Department SaaS connector proposals
/// (`ah_extensions::proposal::ApproverCredentialDir`).
pub const CONNECTOR_PROPOSALS_DIR_NAME: &str = "connector-proposals";

/// Directory names inside a state root whose whole content is sensitive.
/// `connector-proposals` ([`CONNECTOR_PROPOSALS_DIR_NAME`]) holds the approver
/// credential of the Department SaaS connector proposals
/// (`ah_extensions::proposal::ApproverCredentialDir`): a sandboxed agent that
/// could read it could approve its own write-gated tool call.
pub const SENSITIVE_STATE_DIR_NAMES: &[&str] =
    &["recordings", "vault", CONNECTOR_PROPOSALS_DIR_NAME];

/// Directory names inside a credentials directory whose whole content is
/// sensitive: the credential vault, the credential registry's key files
/// (`keys/<account>/<agent>.{json,enc}` with the accounts' two-factor
/// secrets), and the acquisition directory `temp/`, where `ah credentials
/// add` and `reauth` run an agent's login with a throw-away HOME that holds
/// the fresh login until it is moved into `keys/`; a login that is
/// interrupted, or run with cleanup disabled, leaves it there
/// (`specs/Credentials-Management.md` § "Storage Structure",
/// `ah_agents::credential_acquisition::run_acquisition`). A sandboxed
/// workload gets an account only by projection (the launcher, which runs
/// outside the sandbox, reads the registry), never from these directories,
/// and the login flows run outside every sandbox.
pub const SENSITIVE_CREDENTIAL_DIR_NAMES: &[&str] = &["vault", "keys", "temp"];

/// Directory names inside a user configuration directory (one a user
/// `config.toml` can live in) whose whole content is sensitive: the
/// remote-server API keys `ah server add` stores as `keys/<name>.apikey`
/// beside the configuration file (`ah_cli::server_catalog`). They are read by
/// the daemon, which runs outside every sandbox; a key handed to a remote
/// session travels with that launch, not through this directory.
pub const SENSITIVE_CONFIG_DIR_NAMES: &[&str] = &["keys"];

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
    /// Credential storage directories (each may hold `vault/`, `keys/` and
    /// `temp/`).
    pub credential_dirs: Vec<PathBuf>,
    /// Directories a user `config.toml` can live in (each may hold the
    /// remote-server key store `keys/`).
    pub config_dirs: Vec<PathBuf>,
    /// Paths named explicitly by environment overrides, hidden as they are.
    pub explicit_paths: Vec<PathBuf>,
}

/// An environment lookup: the value of a variable, or `None` when unset.
pub type EnvLookup<'a> = &'a dyn Fn(&str) -> Option<OsString>;

/// The value of `key` as an absolute path. Empty and relative values are
/// treated as unset, as the code that creates these directories does for the
/// XDG variables (a relative XDG value is invalid per the XDG Base Directory
/// specification, <https://specifications.freedesktop.org/basedir-spec/latest/>).
pub(crate) fn absolute_var(env: EnvLookup<'_>, key: &str) -> Option<PathBuf> {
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

/// The `agent-harbor` directories under the XDG state base on `platform`,
/// resolved through `env`: where `ah` keeps per-user state by the XDG rule on
/// **every** OS, not only on Linux (audit SEC-652).
///
/// `ah_cli::llm_proxy_client::default_state_dir` keeps the remote LLM
/// proxy's cache there on every OS (`llm-proxy/<server key>/`, with the
/// all-account device token `device-token.json`, valid for 90 to 365 days,
/// and the local proxy's device CA), as do the enrollment daemon's state
/// (`ah_cli::enroll::paths`), the breakage reports' installation file
/// (`ah-breakage-report`'s `client::credential::default_state_dir`) and, on
/// macOS, `ah system check-macos-install`'s report. On macOS and Windows
/// none of that lies in the platform state roots
/// (`~/Library/Application Support/agent-harbor`, `%LOCALAPPDATA%` and
/// `%APPDATA%`), so a sandbox must name these directories as well to keep
/// the token out of a workload's reach.
///
/// On every platform: `$XDG_STATE_HOME/agent-harbor` when that is absolute,
/// **and** `<home>/.local/state/agent-harbor` for `HOME` (on Windows also
/// `USERPROFILE`, the two homes `ah_core::resolve_effective_user_home` reads
/// there, in that order). Both, because `XDG_STATE_HOME` may differ between
/// the shell that stored a token and the one that launches (on macOS and
/// Windows it is rarely set at all), and `check-macos-install.json` ignores
/// it. On Linux the first is the CLI state root
/// (`Database::default_base_dir`); before the review of SEC-652 a Linux launch
/// with `XDG_STATE_HOME` set hid only that spelling.
///
/// The test-only `_AH_TEST_HOME` (`ah_core::AH_TEST_HOME_ENV`), which
/// `resolve_effective_user_home` honours first, is not followed: production
/// never sets it. A relative `XDG_STATE_HOME`, which `default_state_dir`
/// would join to the working directory, names no one directory and is
/// skipped, as for the other XDG variables ([`absolute_var`]).
pub fn xdg_state_roots(platform: StatePlatform, env: EnvLookup<'_>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let xdg = absolute_var(env, "XDG_STATE_HOME").map(|base| base.join(APP_DIR_NAME));
    let under_home = |key: &str| {
        absolute_var(env, key).map(|home| home.join(".local").join("state").join(APP_DIR_NAME))
    };
    let homes: &[&str] = if platform == StatePlatform::Windows {
        &["HOME", "USERPROFILE"]
    } else {
        &["HOME"]
    };
    for dir in xdg.into_iter().chain(homes.iter().filter_map(|key| under_home(key))) {
        push_unique(&mut out, dir);
    }
    out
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
        let app = config.join(APP_DIR_NAME);
        push_unique(&mut roots.credential_dirs, app.join("credentials"));
        push_unique(&mut roots.config_dirs, app);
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
                push_unique(&mut roots.config_dirs, app.clone());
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
                push_unique(&mut roots.config_dirs, app.clone());
                push_unique(&mut roots.state_roots, app);
            }
            // `config_core::paths::platform_user_config_path` prefers
            // `%HOME%\.config\agent-harbor` on Windows when it exists, and
            // reads `HOME` rather than `USERPROFILE` for it.
            if let Some(home) = absolute_var(env, "HOME") {
                push_unique(
                    &mut roots.config_dirs,
                    home.join(".config").join(APP_DIR_NAME),
                );
            }
        }
    }

    if let Some(ah_home) = absolute_var(env, "AH_HOME") {
        push_unique(&mut roots.credential_dirs, ah_home.join("credentials"));
        // `$AH_HOME/config.toml` is the user configuration file then.
        push_unique(&mut roots.config_dirs, ah_home.clone());
        push_unique(&mut roots.state_roots, ah_home);
    }
    // `AH_USER_CONFIG_LOCATION` may move the user configuration file anywhere;
    // `ah server add` stores keys beside it. (The system file's
    // `user-config-location` key needs I/O and is not resolved here.)
    if let Some(value) = env("AH_USER_CONFIG_LOCATION") {
        let value = value.to_string_lossy();
        if let Some(dir) = user_config_location(&value, platform, env, home.as_deref())
            .and_then(|file| file.parent().map(Path::to_path_buf))
        {
            push_unique(&mut roots.config_dirs, dir);
        }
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
        // And the key file of the daemon key (SDS3,
        // `ah_local_db::history::migration::daemon_database_key_loader`).
        push_unique(
            &mut roots.explicit_paths,
            db.with_file_name(DAEMON_DB_KEY_FILE_NAME),
        );
        // And its connector proposal directory (`ah_cli::daemon::runtime`).
        push_unique(
            &mut roots.explicit_paths,
            db.with_file_name(CONNECTOR_PROPOSALS_DIR_NAME),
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

/// The sensitive entries inside one state root (a directory Agent Harbor
/// keeps a database in): the files of [`SENSITIVE_STATE_FILE_NAMES`] and the
/// directories of [`SENSITIVE_STATE_DIR_NAMES`].
pub fn entries_of_state_root(root: &Path) -> impl Iterator<Item = PathBuf> + '_ {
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
        for entry in
            entries_of_state_root(root).chain(daemon_endpoints_of_state_root(platform, root))
        {
            push_unique(&mut out, entry);
        }
    }
    for dir in &roots.credential_dirs {
        for name in SENSITIVE_CREDENTIAL_DIR_NAMES {
            push_unique(&mut out, dir.join(name));
        }
    }
    for dir in &roots.config_dirs {
        for name in SENSITIVE_CONFIG_DIR_NAMES {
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
///
/// SDS9: the set also holds the local stores of the mail and chat clients
/// ([`crate::client_stores::communication_client_stores`]), which hold the
/// same history the daemon's adapters serve through the governed path; every
/// consumer of this function (the Linux mount backend, the Seatbelt deny
/// rules, every resolved `SandboxSpec`) hides them with Agent Harbor's own
/// state.
///
/// On Linux it holds the person's browser profile directories as well
/// ([`crate::browser_stores::browser_profile_stores`], the operator's
/// decision of 2026-11-19), whose cookie stores hold the signed-in WebUI's
/// `ah_ui_session` cookie among every other site's.
pub fn agent_harbor_sensitive_paths_on_host(
    platform: StatePlatform,
    env: EnvLookup<'_>,
) -> Vec<PathBuf> {
    let mut out = agent_harbor_sensitive_paths(platform, env);
    for store in crate::client_stores::communication_client_stores(platform, env) {
        push_unique(&mut out, store);
    }
    for store in crate::browser_stores::browser_profile_stores(platform, env) {
        push_unique(&mut out, store);
    }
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
            for entry in entries_of_state_root(&child)
                .chain(daemon_endpoints_of_state_root(platform, &child))
            {
                if std::fs::symlink_metadata(&entry).is_ok() {
                    push_unique(&mut out, entry);
                }
            }
        }
    }
    out
}

/// The sensitive-data path set of the running host, from the process
/// environment and the account's own home: what every sandbox launched from
/// this process hides ([`agent_harbor_sensitive_paths_for_homes`]).
pub fn host_agent_harbor_sensitive_paths() -> Vec<PathBuf> {
    agent_harbor_sensitive_paths_for_homes(
        StatePlatform::current(),
        &|key| std::env::var_os(key),
        account_home().as_deref(),
    )
}

/// The account's own home: the home directory of the effective user's
/// password-database entry (`getpwuid_r(geteuid())`), or `None` when there is
/// no entry or it names no absolute directory.
///
/// For a caller that cannot report an error. `None` is also its answer to a
/// lookup that failed; that is remembered, and [`account_home_for_launch`]
/// then refuses every launch of this process, since the paths planned with
/// this answer lack those of the account's home.
///
/// A process may run with a `HOME` of its own (a service given its own state
/// directory, a test harness, a container), while the account's home, with
/// its logins and keys, stays on disk and readable by the same user. Every
/// set of paths a sandbox hides because they lie in a home is therefore
/// resolved for this home as well as for `HOME`
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` § 5.2). On a server that
/// holds the sessions of several people under one service account, the
/// service account's home is the one this returns.
pub fn account_home() -> Option<PathBuf> {
    ACCOUNT_HOME.for_a_plan(look_up_account_home)
}

/// [`account_home`] for the launch of a sandbox. `Ok(None)` says that the
/// account has no home of its own to hide in: no entry, as in a container
/// that runs under a user number without one.
///
/// # Errors
///
/// When the password database could not be read, now or when this process
/// planned with [`account_home`]: the account's home, with its keys, would
/// stay visible, so the launch is refused.
pub fn account_home_for_launch() -> std::io::Result<Option<PathBuf>> {
    ACCOUNT_HOME.for_a_launch(look_up_account_home)
}

static ACCOUNT_HOME: AccountHomeLookup = AccountHomeLookup {
    known: std::sync::OnceLock::new(),
    failed: std::sync::atomic::AtomicBool::new(false),
};

/// What this process knows about the account's home.
struct AccountHomeLookup {
    /// The home once found, so that a later failure loses nothing.
    known: std::sync::OnceLock<PathBuf>,
    /// Whether a plan was made without a home because the lookup failed.
    failed: std::sync::atomic::AtomicBool,
}

impl AccountHomeLookup {
    fn look_up(
        &self,
        look_up: impl FnOnce() -> std::io::Result<Option<PathBuf>>,
    ) -> std::io::Result<Option<PathBuf>> {
        if let Some(home) = self.known.get() {
            return Ok(Some(home.clone()));
        }
        let found = look_up()?;
        if let Some(home) = &found {
            // Another thread may have been first, with the same answer.
            let _ = self.known.set(home.clone());
        }
        Ok(found)
    }

    fn for_a_plan(
        &self,
        look_up: impl FnOnce() -> std::io::Result<Option<PathBuf>>,
    ) -> Option<PathBuf> {
        self.look_up(look_up).unwrap_or_else(|error| {
            self.failed.store(true, std::sync::atomic::Ordering::SeqCst);
            tracing::warn!(%error, "the account's own home could not be looked up");
            None
        })
    }

    fn for_a_launch(
        &self,
        look_up: impl FnOnce() -> std::io::Result<Option<PathBuf>>,
    ) -> std::io::Result<Option<PathBuf>> {
        if self.failed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(std::io::Error::other(
                "the account's own home could not be looked up in the password database when this \
                 process planned its sandboxes; start it again",
            ));
        }
        self.look_up(look_up).map_err(|error| {
            std::io::Error::new(
                error.kind(),
                format!(
                    "the account's own home cannot be looked up in the password database: {error}"
                ),
            )
        })
    }
}

/// What `getpwuid_r(3)` says with the status `ret`, `home` being the
/// directory of the entry it found. "No entry" is a status of 0 without an
/// entry; some systems say it with `ENOENT` or `ESRCH` (its manual page, and
/// a container without `/etc/passwd`). Every other status is a failure.
#[cfg(unix)]
fn account_home_answer(ret: i32, home: Option<PathBuf>) -> std::io::Result<Option<PathBuf>> {
    match ret {
        0 => Ok(home.filter(|home| home.is_absolute())),
        libc::ENOENT | libc::ESRCH => Ok(None),
        error => Err(std::io::Error::from_raw_os_error(error)),
    }
}

#[cfg(unix)]
fn look_up_account_home() -> std::io::Result<Option<PathBuf>> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    look_up_home_of(unsafe { libc::geteuid() })
}

#[cfg(unix)]
fn look_up_home_of(uid: libc::uid_t) -> std::io::Result<Option<PathBuf>> {
    use std::ffi::{CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    let mut buf = vec![0u8; 4096];
    loop {
        // SAFETY: an all-zero passwd is a valid value to pass for getpwuid_r
        // to fill in.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `entry`, `buf` and `result` are valid for the duration of
        // the call, and `buf.len()` is the buffer's size; getpwuid_r is the
        // thread-safe form.
        let ret = unsafe {
            libc::getpwuid_r(
                uid,
                &mut entry,
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
                &mut result,
            )
        };
        if ret == libc::ERANGE && buf.len() < 1 << 20 {
            let doubled = buf.len() * 2;
            buf.resize(doubled, 0);
            continue;
        }
        let home = (ret == 0 && !result.is_null() && !entry.pw_dir.is_null()).then(|| {
            // SAFETY: getpwuid_r succeeded, so `pw_dir` points to a
            // NUL-terminated string inside `buf`, which is still alive.
            let dir = unsafe { CStr::from_ptr(entry.pw_dir) };
            PathBuf::from(OsStr::from_bytes(dir.to_bytes()))
        });
        return account_home_answer(ret, home);
    }
}

/// On a platform without a password database, none.
#[cfg(not(unix))]
fn look_up_account_home() -> std::io::Result<Option<PathBuf>> {
    Ok(None)
}

/// The XDG base variables a view with another home leaves unset, so that
/// every path resolved through it takes that home's defaults.
const XDG_BASE_VARIABLES: [&str; 4] = [
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

/// The other variables that move Agent Harbor's paths away from a home, which
/// a view with another home leaves unset as well: the runtime directory and
/// the place of the user configuration file.
const RELOCATING_VARIABLES: [&str; 2] = ["XDG_RUNTIME_DIR", "AH_USER_CONFIG_LOCATION"];

/// `env` with `HOME` set to `home` and the variables that move paths away
/// from it unset ([`XDG_BASE_VARIABLES`], [`RELOCATING_VARIABLES`]); every
/// other variable (`AH_HOME`, the daemon database) as in `env`.
///
/// The one view through which every set under the account's own home is
/// resolved: its sensitive paths, its state roots and its protected
/// configuration.
pub fn env_with_home<'a>(
    env: EnvLookup<'a>,
    home: &'a Path,
) -> impl Fn(&str) -> Option<OsString> + 'a {
    move |key: &str| {
        if key == "HOME" {
            Some(home.as_os_str().to_os_string())
        } else if XDG_BASE_VARIABLES.contains(&key) || RELOCATING_VARIABLES.contains(&key) {
            None
        } else {
            env(key)
        }
    }
}

/// The homes a sandbox resolves the paths it hides for: `HOME` from `env`
/// when it is absolute, then `account_home` (the account's own home,
/// [`account_home`]) when it is absolute and another directory. Two spellings
/// of one directory (a trailing slash, a symbolic link) count once.
pub fn homes_to_hide_in(env: EnvLookup<'_>, account_home: Option<&Path>) -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = Vec::new();
    let same = |a: &Path, b: &Path| {
        a.components().eq(b.components())
            || matches!(
                (std::fs::canonicalize(a), std::fs::canonicalize(b)),
                (Ok(a), Ok(b)) if a == b
            )
    };
    for home in absolute_var(env, "HOME")
        .into_iter()
        .chain(account_home.filter(|home| home.is_absolute()).map(Path::to_path_buf))
    {
        if !homes.iter().any(|known| same(known, &home)) {
            homes.push(home);
        }
    }
    homes
}

/// The account's own home as the sets under it are resolved: `account_home`
/// when it is absolute, whether `HOME` names it or another directory. The
/// account's home, not `HOME` or the XDG variables of `env`, decides what is
/// hidden there: with `HOME` the account's home and an XDG variable that
/// points elsewhere, its defaults under the home are covered all the same.
fn account_view_home(account_home: Option<&Path>) -> Option<&Path> {
    account_home.filter(|home| home.is_absolute())
}

/// [`agent_harbor_sensitive_paths_on_host`] for `env`, and again for the
/// account's own home (`account_home`, normally [`account_home`]), whether
/// `HOME` names it or not: there through [`env_with_home`], so the defaults
/// under that home are covered as well, whatever the XDG variables of `env`
/// name.
///
/// Without the second pass, a process started with a `HOME` or XDG
/// directories of its own would hide only the copies there, and leave the
/// account's real home, with its logins and keys, in view of every session it
/// starts.
pub fn agent_harbor_sensitive_paths_for_homes(
    platform: StatePlatform,
    env: EnvLookup<'_>,
    account_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut out = agent_harbor_sensitive_paths_on_host(platform, env);
    if let Some(home) = account_view_home(account_home) {
        let view = env_with_home(env, home);
        for path in agent_harbor_sensitive_paths_on_host(platform, &view) {
            push_unique(&mut out, path);
        }
    }
    out
}

/// The state roots of [`linux_state_roots_to_hide`] under the account's own
/// home (`account_home`, normally [`account_home`], through
/// [`env_with_home`]): its `~/.local/state/agent-harbor`,
/// `~/.local/share/agent-harbor`, `~/.local/share/agentharbor` and
/// `~/.agent-harbor`, whether they exist or not.
fn account_home_state_roots(env: EnvLookup<'_>, account_home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = account_view_home(account_home) {
        let view = env_with_home(env, home);
        for root in linux_state_roots_to_hide(&view, None) {
            if root.starts_with(home) {
                push_unique(&mut out, root);
            }
        }
    }
    out
}

/// The roots of [`account_home_state_roots`] that exist. A sandbox hides
/// them whole like the others; the launcher creates the missing ones with
/// [`linux_state_roots_to_hide_with_account`].
pub fn account_home_state_roots_to_hide(
    env: EnvLookup<'_>,
    account_home: Option<&Path>,
) -> Vec<PathBuf> {
    account_home_state_roots(env, account_home)
        .into_iter()
        .filter(|root| std::fs::symlink_metadata(root).is_ok())
        .collect()
}

/// [`linux_state_roots_to_hide`] for `env`, plus the state roots under the
/// account's own home ([`account_home_state_roots`]), whether they exist or
/// not: the launcher creates the missing ones by the rule for the account's
/// home ([`ensure_state_roots_exist`]), so that no daemon of the account can
/// make one appear, unhidden, during a session.
pub fn linux_state_roots_to_hide_with_account(
    env: EnvLookup<'_>,
    daemon_dir: Option<&Path>,
    account_home: Option<&Path>,
) -> Vec<PathBuf> {
    let mut roots = linux_state_roots_to_hide(env, daemon_dir);
    for root in account_home_state_roots(env, account_home) {
        push_unique(&mut roots, root);
    }
    roots
}

/// What a sandbox does with one path of a set it hides, once symbolic links
/// on the way to it are resolved ([`resolve_hide_entry`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HideEntry {
    /// Nothing exists at the path: nothing to cover.
    Absent,
    /// No symbolic link on the way: cover the path itself.
    Plain(PathBuf),
    /// The path resolves through a symbolic link to `target`, which is
    /// covered (a rule-based backend denies both the path and the target).
    Target {
        /// The path as the set names it.
        path: PathBuf,
        /// Where it resolves to.
        target: PathBuf,
    },
    /// The path is another name, through a symbolic link, of a place that the
    /// same set hides by the place's own path, which is where it is covered
    /// ([`resolve_hide_entry_in_set`]).
    OwnEntry {
        /// The path as the set names it.
        path: PathBuf,
        /// The place, an entry of the set itself.
        target: PathBuf,
    },
    /// The path is a symbolic link that resolves nowhere (a dangling link
    /// or a loop): the link's own name stays hidden where the backend can
    /// hide a name, and the session goes on.
    Dangling(PathBuf),
    /// The path resolves into the Nix store, which every user of the host
    /// may read anyway: left in view, because covering a store path breaks
    /// the programs that share it.
    WorldReadable {
        /// The path as the set names it.
        path: PathBuf,
        /// Where it resolves to.
        target: PathBuf,
    },
    /// The path resolves to a directory a session cannot run without (the
    /// workspace, a home, or a system directory) or one that contains it:
    /// covering it would take that away, so the start is refused with this
    /// message, which names the link.
    Refused(String),
}

/// The system directories a hidden link must never resolve to (or contain):
/// covering one would break every session.
const SYSTEM_DIRECTORIES: &[&str] = &[
    "/",
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/home",
    "/lib",
    "/lib64",
    "/nix",
    "/nix/store",
    "/opt",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/srv",
    "/sys",
    "/tmp",
    "/usr",
    "/var",
    "/Applications",
    "/Library",
    "/System",
    "/Users",
    "/private",
    "/private/etc",
    "/private/tmp",
    "/private/var",
];

/// Resolve one path of a hidden set before it is covered. `keep` names the
/// directories a session needs (its workspace and the homes,
/// [`homes_to_hide_in`]), compared with their links resolved as well.
///
/// - Nothing at the path: [`HideEntry::Absent`].
/// - No symbolic link on the way (the path is its own canonical form):
///   [`HideEntry::Plain`].
/// - A link that resolves nowhere (dangling, a loop):
///   [`HideEntry::Dangling`].
/// - A target in the Nix store: [`HideEntry::WorldReadable`].
/// - A target that is, or contains, a `keep` directory or a system
///   directory ([`SYSTEM_DIRECTORIES`]): [`HideEntry::Refused`].
/// - Otherwise: [`HideEntry::Target`], so the target is covered and not only
///   the name (a rule-based backend such as Seatbelt matches the resolved
///   path, so a rule on the link alone covers nothing).
pub fn resolve_hide_entry(path: &Path, keep: &[PathBuf]) -> HideEntry {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        // A missing path whose parent resolves through a link is still
        // absent: there is nothing to cover yet.
        return HideEntry::Absent;
    };
    let target = match std::fs::canonicalize(path) {
        Ok(target) => target,
        Err(_) if meta.file_type().is_symlink() => return HideEntry::Dangling(path.to_path_buf()),
        Err(_) => return HideEntry::Plain(path.to_path_buf()),
    };
    if target == path {
        return HideEntry::Plain(path.to_path_buf());
    }
    if target.starts_with("/nix/store") && target != Path::new("/nix/store") {
        return HideEntry::WorldReadable {
            path: path.to_path_buf(),
            target,
        };
    }
    if let Some(needed) = keep
        .iter()
        .map(PathBuf::as_path)
        .chain(SYSTEM_DIRECTORIES.iter().map(Path::new))
        .find(|dir| is_or_lies_in(dir, &target))
    {
        return refused_link(path, &target, needed);
    }
    HideEntry::Target {
        path: path.to_path_buf(),
        target,
    }
}

/// [`resolve_hide_entry`] for `path`, one entry of the hidden `set` of a
/// launch that is given `grants` beside the directories in `keep`.
///
/// A grant inside a hidden place is carried across the cover by its path, so
/// covering that place by the name a link gives it would take the grant away:
/// refused, as for a directory in `keep`. The exception is a place that `set`
/// also names by its own path: it is covered there, with the grants below it
/// carried across, and this second name of it needs nothing
/// ([`HideEntry::OwnEntry`]). A grant that is the place itself, or that is not
/// named below the place's own path, would not stay as it should: refused.
pub fn resolve_hide_entry_in_set(
    path: &Path,
    keep: &[PathBuf],
    grants: &[PathBuf],
    set: &[PathBuf],
) -> HideEntry {
    let (path, target) = match resolve_hide_entry(path, keep) {
        HideEntry::Target { path, target } => (path, target),
        other => return other,
    };
    let mut inside = grants.iter().filter(|grant| is_or_lies_in(grant, &target)).peekable();
    if inside.peek().is_none() {
        return HideEntry::Target { path, target };
    }
    let own_entry = set.contains(&target);
    match inside.find(|grant| !own_entry || !grant.starts_with(&target) || **grant == target) {
        Some(needed) => refused_link(&path, &target, needed),
        None => HideEntry::OwnEntry { path, target },
    }
}

/// Whether `dir` is `target` or lies in it, by its name or with its links
/// resolved.
fn is_or_lies_in(dir: &Path, target: &Path) -> bool {
    dir.starts_with(target) || std::fs::canonicalize(dir).is_ok_and(|dir| dir.starts_with(target))
}

/// The refusal of a hidden link that leads to `needed`, or to a directory
/// around it.
fn refused_link(path: &Path, target: &Path, needed: &Path) -> HideEntry {
    HideEntry::Refused(format!(
        "refusing to start: the hidden path {} is a symbolic link (or lies under one) that \
         resolves to {}, which is or contains {}, a directory the session needs; remove or \
         change the link",
        path.display(),
        target.display(),
        needed.display()
    ))
}

/// The credential folders under a home, relative to it: SSH and GnuPG keys
/// and the AWS, Google Cloud, Kubernetes and Docker credentials. One list for
/// every place that uses it: a sandbox hides each that exists (sandbox-core
/// `process::credential_folders`, which gives it under the same name), and
/// no sandbox job may run in, inside, or above one (ah-cli
/// `sandbox_job_workspace::protected_directories`).
pub const HOME_CREDENTIAL_FOLDERS: &[&str] = &[
    ".ssh",           // SSH keys
    ".gnupg",         // GPG keys
    ".aws",           // AWS credentials
    ".config/gcloud", // Google Cloud credentials
    ".kube",          // Kubernetes credentials
    ".docker",        // Docker credentials
];

/// [`HOME_CREDENTIAL_FOLDERS`] under `home`.
pub fn home_credential_folders(home: &Path) -> Vec<PathBuf> {
    HOME_CREDENTIAL_FOLDERS.iter().map(|folder| home.join(folder)).collect()
}

/// [`agent_harbor_protected_config`] for `env`, plus the configuration
/// directories and files under the account's own home (`account_home`,
/// normally [`account_home`], through [`env_with_home`]), whether `HOME`
/// names it or not: no environment makes the read-only set smaller than the
/// account's home gives. The step-up factor file stays the one of the daemon
/// `env` names.
pub fn agent_harbor_protected_config_with_account(
    platform: StatePlatform,
    env: EnvLookup<'_>,
    system_user_config_location: Option<&str>,
    worktree_suffix: Option<&str>,
    account_home: Option<&Path>,
) -> AgentHarborProtectedConfig {
    let mut out =
        agent_harbor_protected_config(platform, env, system_user_config_location, worktree_suffix);
    if let Some(home) = account_view_home(account_home) {
        let view = env_with_home(env, home);
        let extra = agent_harbor_protected_config(
            platform,
            &view,
            system_user_config_location,
            worktree_suffix,
        );
        for dir in extra.config_dirs {
            push_unique(&mut out.config_dirs, dir);
        }
        for file in extra.config_files {
            if !out.config_dirs.iter().any(|dir| file.starts_with(dir)) {
                push_unique(&mut out.config_files, file);
            }
        }
    }
    out
}

/// The file name of the step-up factor store (SDS6), kept beside the daemon
/// database.
pub const STEP_UP_FACTORS_FILE_NAME: &str = "step-up-factors.json";

/// An empty, valid step-up factor store: format version 1, nothing enrolled.
///
/// A sandbox launch writes it where the daemon it talks to would load its
/// factor file and none exists yet, so that the hiding of the sensitive set
/// has a file to cover (a mount can only cover an existing path) and a
/// sandboxed workload cannot create one of its own there. The daemon loads it
/// exactly like a missing file; `ah_rest_server::data_access::step_up` has the
/// test that keeps the two in step.
pub const EMPTY_STEP_UP_FACTORS: &str = "{\"version\":1}";

/// Agent Harbor's configuration and trust anchors that a sandboxed workload
/// must not be able to change (SDS7 review).
///
/// `specs/Sensitive-Data-Sources.md` § "Configuration": only the user's and
/// the organization's layers may widen `[data-sources]` and `[step-up]`. A
/// workload that could write the user's layer could offer itself a source on
/// a later launch, and one that could write the step-up factor file could
/// enroll a factor of its own. Repository and workspace layers stay writable
/// (they are in the workspace) because they only narrow.
///
/// A path that does not exist is listed too: the launcher creates it first
/// ([`AgentHarborProtectedConfig::ensure_exist_for_launch`]), because a mount can only
/// protect an existing path and a missing one is exactly what a workload
/// would create. Every path in the set belongs to the user's own Agent Harbor
/// configuration or to the daemon the launch talks to, so creating one never
/// writes into another checkout's or another daemon's directory.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentHarborProtectedConfig {
    /// Agent Harbor's own user configuration directories
    /// (`$XDG_CONFIG_HOME/agent-harbor`, default `~/.config/agent-harbor`,
    /// which `config_core::paths` honours on every OS): read-only in the
    /// sandbox, with everything in them (the user `config.toml`, the
    /// credential registry's `accounts.toml`); the key stores inside them
    /// (`keys/`, `credentials/keys/`, `credentials/temp/`,
    /// `credentials/vault/`) are hidden
    /// besides ([`SENSITIVE_CONFIG_DIR_NAMES`],
    /// [`SENSITIVE_CREDENTIAL_DIR_NAMES`]).
    pub config_dirs: Vec<PathBuf>,
    /// User configuration files that live in a directory holding other state
    /// too, so only the file is protected: `$AH_HOME/config.toml`, the
    /// `AH_USER_CONFIG_LOCATION` target and the macOS and Windows platform
    /// files. Created empty when missing (an empty file is an empty layer).
    pub config_files: Vec<PathBuf>,
    /// The step-up factor file of the daemon this launch talks to, beside its
    /// database ([`daemon_database_dir`]). It is in the hidden set already;
    /// created as [`EMPTY_STEP_UP_FACTORS`] when missing.
    pub daemon_step_up_factors: Option<PathBuf>,
}

impl AgentHarborProtectedConfig {
    /// Every protected path, directories first.
    pub fn all(&self) -> impl Iterator<Item = &PathBuf> {
        self.config_dirs
            .iter()
            .chain(&self.config_files)
            .chain(&self.daemon_step_up_factors)
    }

    /// Create each protected path that does not exist: directories (and the
    /// parents of files) owner-only, configuration files empty, the factor
    /// file as [`EMPTY_STEP_UP_FACTORS`]. An existing path is left exactly as
    /// it is, a symbolic link included, and a file is created with `O_EXCL`,
    /// so nothing is ever overwritten.
    ///
    /// # Errors
    ///
    /// The first path that could not be created. The caller must not start a
    /// sandbox then: the workload could create the path itself.
    pub fn ensure_exist(&self) -> std::io::Result<()> {
        for dir in &self.config_dirs {
            create_private_dir_all(dir)?;
        }
        for file in &self.config_files {
            create_file_if_missing(file, b"")?;
        }
        if let Some(file) = &self.daemon_step_up_factors {
            create_file_if_missing(file, EMPTY_STEP_UP_FACTORS.as_bytes())?;
        }
        Ok(())
    }

    /// [`Self::ensure_exist`] for a sandbox launch of the account whose
    /// passwd home is `passwd_home`, except that a missing path under that
    /// home which the launcher (`creator_uid`, its effective UID) fails to
    /// create for one of these reasons is skipped and returned, for the
    /// caller's warning:
    ///
    /// - `EACCES`/`EPERM` where the nearest existing folder belongs to
    ///   another user: a missing home in a place only another user may write
    ///   (a service account's `/nonexistent`), a home of another owner (such
    ///   as `/var/empty`);
    /// - `EROFS`: a home on a read-only file system;
    ///
    /// and only when no folder or link on the way can be moved aside by the
    /// account (`unwritable_to_the_account`). A workload of the same
    /// account cannot create the path there either (the same UID and groups,
    /// and capabilities only over its own UID's files), so refusing the
    /// launch would protect nothing. Creation is tried first: a home in a
    /// directory of another owner that the launcher may write (one under
    /// `/tmp`) is created as before. Everything a workload could change
    /// refuses the launch: a folder of the account's own that lacks only its
    /// write bit (it may `chmod` it), a file or link of its own on the way, a
    /// passing failure (disk full, quota, I/O). What exists is left as it is
    /// and protected as before. A path outside the passwd home, every path
    /// when that home is `/`, and any other failure still fail, as with
    /// [`Self::ensure_exist`].
    ///
    /// # Errors
    ///
    /// As [`Self::ensure_exist`], except for the skipped paths.
    pub fn ensure_exist_for_launch(
        &self,
        passwd_home: Option<&Path>,
        creator_uid: u32,
    ) -> std::io::Result<Vec<SkippedConfigPath>> {
        let passwd_home = bounding_passwd_home(passwd_home);
        let mut skipped = Vec::new();
        let mut settle = |path: &Path, created: std::io::Result<()>| match created {
            Err(e) if passwd_home.is_some_and(|home| path.starts_with(home)) => {
                let Some(reason) = unwritable_to_the_account(path, &e, creator_uid) else {
                    return Err(not_skipped(path, e));
                };
                skipped.push(SkippedConfigPath {
                    path: path.to_path_buf(),
                    reason,
                });
                Ok(())
            }
            other => other,
        };
        for dir in &self.config_dirs {
            settle(dir, create_private_dir_all(dir))?;
        }
        for file in &self.config_files {
            settle(file, create_file_if_missing(file, b""))?;
        }
        if let Some(file) = &self.daemon_step_up_factors {
            settle(
                file,
                create_file_if_missing(file, EMPTY_STEP_UP_FACTORS.as_bytes()),
            )?;
        }
        Ok(skipped)
    }
}

/// A protected configuration path
/// [`AgentHarborProtectedConfig::ensure_exist_for_launch`] did not create,
/// and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedConfigPath {
    /// The path left missing.
    pub path: PathBuf,
    /// Why it was not created, for the caller's warning.
    pub reason: String,
}

/// Create the connector proposal directory of the daemon whose state
/// lives in `daemon_dir` ([`CONNECTOR_PROPOSALS_DIR_NAME`] beside its
/// database), owner-only, when nothing is at that path yet, and return the
/// path.
///
/// A sandbox launch calls this before the workload starts. The Linux mount
/// backend hides only the state entries that **exist** when the sandbox
/// starts (a mount can only cover an existing path), and this directory is
/// where the daemon later writes the approver credential that authorizes approving
/// a held write call (`specs/Department-SaaS-Connectors.md` § "Approval
/// Proposals"). Were the directory missing, a workload that can write its
/// parent could create it and plant a credential the daemon would then adopt
/// as its own. An empty owner-only directory is exactly what the directory's
/// owner creates first (`ApproverCredentialDir::create`), so creating it here
/// changes nothing about how the owner initializes it; the owner adds the
/// credential inside, where a running sandbox cannot see it.
///
/// An existing path is left exactly as it is (the directory's owner refuses one
/// that is a symbolic link, not a directory, or not private).
///
/// # Errors
///
/// The directory could not be created. The caller must not start a sandbox
/// then: the workload could create it itself.
pub fn ensure_connector_proposals_dir(daemon_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = daemon_dir.join(CONNECTOR_PROPOSALS_DIR_NAME);
    if std::fs::symlink_metadata(&dir).is_err() {
        create_private_dir_all(&dir)?;
    }
    Ok(dir)
}

fn with_path(path: &Path, error: std::io::Error) -> std::io::Error {
    std::io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|e| with_path(dir, e))
}

fn create_file_if_missing(file: &Path, content: &[u8]) -> std::io::Result<()> {
    // `symlink_metadata`: a dangling link is an existing path, which the
    // sandbox protects as it is rather than creating its target.
    if std::fs::symlink_metadata(file).is_ok() {
        return Ok(());
    }
    if let Some(parent) = file.parent() {
        create_private_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    match options.open(file) {
        Ok(mut created) => {
            use std::io::Write as _;
            created.write_all(content).map_err(|e| with_path(file, e))
        }
        // Created meanwhile (another launch): it exists, which is the point.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(with_path(file, e)),
    }
}

/// Where a `user-config-location` value (from `AH_USER_CONFIG_LOCATION` or
/// the system file's key) puts the user configuration file, as
/// `config_core::paths::resolve_user_config_path` reads it: `platform`,
/// `xdg`, `~/…` or an absolute path. `None` for a value it rejects (which
/// falls back to the platform default, protected anyway).
fn user_config_location(
    value: &str,
    platform: StatePlatform,
    env: EnvLookup<'_>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    match value.trim() {
        "platform" => platform_user_config_file(platform, env, home),
        "xdg" => xdg_config_dir(env, home).map(|dir| dir.join("config.toml")),
        other => {
            if let Some(rest) = other.strip_prefix("~/").filter(|rest| !rest.is_empty()) {
                home.map(|home| home.join(rest))
            } else {
                let path = PathBuf::from(other);
                looks_absolute(&path).then_some(path)
            }
        }
    }
}

/// `$XDG_CONFIG_HOME/agent-harbor`, default `~/.config/agent-harbor`.
fn xdg_config_dir(env: EnvLookup<'_>, home: Option<&Path>) -> Option<PathBuf> {
    absolute_var(env, "XDG_CONFIG_HOME")
        .or_else(|| home.map(|h| h.join(".config")))
        .map(|config| config.join(APP_DIR_NAME))
}

/// The per-platform user configuration file
/// (`config_core::paths::platform_user_config_path`).
fn platform_user_config_file(
    platform: StatePlatform,
    env: EnvLookup<'_>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    match platform {
        StatePlatform::Linux => xdg_config_dir(env, home).map(|dir| dir.join("config.toml")),
        StatePlatform::MacOs => home.map(|h| {
            h.join("Library")
                .join("Application Support")
                .join(APP_DIR_NAME)
                .join("config.toml")
        }),
        StatePlatform::Windows => {
            absolute_var(env, "APPDATA").map(|a| a.join(APP_DIR_NAME).join("config.toml"))
        }
    }
}

/// The user's home directory as each platform's path code reads it.
fn home_dir(platform: StatePlatform, env: EnvLookup<'_>) -> Option<PathBuf> {
    match platform {
        StatePlatform::Windows => {
            absolute_var(env, "USERPROFILE").or_else(|| absolute_var(env, "HOME"))
        }
        StatePlatform::Linux | StatePlatform::MacOs => absolute_var(env, "HOME"),
    }
}

/// The directory the daemon keeps its database in, and so its step-up factor
/// file (`ah_cli::daemon::runtime` puts it beside the database): the mirror of
/// `ah_local_db::Database::default_daemon_path`, in its order.
/// `AH_DAEMON_DB_PATH`'s directory, else `AH_HOME`, else the platform data
/// directory (`$XDG_DATA_HOME/agent-harbor`, default
/// `~/.local/share/agent-harbor`; `~/Library/Application
/// Support/agent-harbor`; `%APPDATA%\agent-harbor`) with a development
/// build's worktree suffix appended when there is one
/// ([`crate::workspace::get_worktree_suffix`]).
///
/// Empty and relative values of the two overrides are skipped, as in
/// [`agent_harbor_state_roots`]: a relative value names a different file for
/// every working directory, so there is no one path to protect.
pub fn daemon_database_dir(
    platform: StatePlatform,
    env: EnvLookup<'_>,
    worktree_suffix: Option<&str>,
) -> Option<PathBuf> {
    if let Some(db) = absolute_var(env, "AH_DAEMON_DB_PATH") {
        return db.parent().map(Path::to_path_buf);
    }
    if let Some(ah_home) = absolute_var(env, "AH_HOME") {
        return Some(ah_home);
    }
    let home = home_dir(platform, env);
    let base = match platform {
        StatePlatform::Linux => absolute_var(env, "XDG_DATA_HOME")
            .or_else(|| home.map(|h| h.join(".local").join("share"))),
        StatePlatform::MacOs => home.map(|h| h.join("Library").join("Application Support")),
        StatePlatform::Windows => absolute_var(env, "APPDATA"),
    }?;
    let app = base.join(APP_DIR_NAME);
    Some(match worktree_suffix.filter(|suffix| !suffix.is_empty()) {
        Some(suffix) => app.join(suffix),
        None => app,
    })
}

/// The configuration and trust anchors to protect on `platform`, resolved
/// through `env`, without touching the filesystem.
///
/// `system_user_config_location` is the system file's `user-config-location`
/// key, which the caller reads (it is the only input that needs I/O), and
/// `worktree_suffix` is a development build's per-worktree suffix (`None` in
/// a release build), as the daemon the launch talks to resolves it.
///
/// Every location the user layer can come from is included, not only the one
/// in force: the daemon resolves its own, and a workload must not be able to
/// write one that a later change of `AH_HOME` or of the key would select.
/// The step-up factor file is the one of the daemon this environment resolves
/// ([`daemon_database_dir`]), and only that one: that daemon loads no other,
/// and creating a placeholder anywhere else would write into another daemon's
/// (in a development build, another checkout's) directory.
pub fn agent_harbor_protected_config(
    platform: StatePlatform,
    env: EnvLookup<'_>,
    system_user_config_location: Option<&str>,
    worktree_suffix: Option<&str>,
) -> AgentHarborProtectedConfig {
    let mut out = AgentHarborProtectedConfig::default();
    let home = home_dir(platform, env);
    let home = home.as_deref();

    if let Some(dir) = xdg_config_dir(env, home) {
        push_unique(&mut out.config_dirs, dir);
    }
    let mut files = Vec::new();
    files.extend(platform_user_config_file(platform, env, home));
    files.extend(absolute_var(env, "AH_HOME").map(|h| h.join("config.toml")));
    let location = env("AH_USER_CONFIG_LOCATION").map(|v| v.to_string_lossy().into_owned());
    for value in location.as_deref().into_iter().chain(system_user_config_location) {
        files.extend(user_config_location(value, platform, env, home));
    }
    for file in files {
        // A file inside a protected directory is protected with it.
        if !out.config_dirs.iter().any(|dir| file.starts_with(dir)) {
            push_unique(&mut out.config_files, file);
        }
    }

    out.daemon_step_up_factors = daemon_database_dir(platform, env, worktree_suffix)
        .map(|dir| dir.join(STEP_UP_FACTORS_FILE_NAME));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// The marker replaces every earlier spelling (an inherited `0`, a
    /// lower-case duplicate) and ends the list, so a launcher that applies
    /// the list in order leaves `AH_AGENT_SANDBOX=1`.
    #[test]
    fn the_sandbox_marker_replaces_earlier_values_and_comes_last() {
        let mut env = vec![
            ("PATH".to_string(), "/bin".to_string()),
            (AGENT_SANDBOX_ENV.to_string(), "0".to_string()),
            ("ah_agent_sandbox".to_string(), String::new()),
            ("HOME".to_string(), "/h".to_string()),
        ];
        mark_agent_sandbox_env(&mut env);
        assert_eq!(
            env,
            vec![
                ("PATH".to_string(), "/bin".to_string()),
                ("HOME".to_string(), "/h".to_string()),
                (
                    AGENT_SANDBOX_ENV.to_string(),
                    AGENT_SANDBOX_ENV_VALUE.to_string()
                ),
            ]
        );
        let mut empty = Vec::new();
        mark_agent_sandbox_env(&mut empty);
        assert_eq!(
            empty,
            vec![(
                AGENT_SANDBOX_ENV.to_string(),
                AGENT_SANDBOX_ENV_VALUE.to_string()
            )]
        );
    }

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
            "/home/u/.local/share/agent-harbor/daemon-db.key",
            "/home/u/.local/share/agent-harbor/step-up-factors.json",
            "/home/u/.local/share/agent-harbor/recordings",
            "/home/u/.config/agent-harbor/credentials/vault",
            "/home/u/.config/agent-harbor/credentials/keys",
            "/home/u/.config/agent-harbor/credentials/temp",
            "/home/u/.config/agent-harbor/keys",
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
            app.join("credentials").join("keys"),
            app.join("credentials").join("temp"),
            app.join("keys"),
            PathBuf::from("/Users/u/.config/agent-harbor/credentials/vault"),
            PathBuf::from("/Users/u/.config/agent-harbor/credentials/keys"),
            PathBuf::from("/Users/u/.config/agent-harbor/keys"),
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
            roaming.join("credentials").join("keys"),
            roaming.join("credentials").join("temp"),
            roaming.join("keys"),
            PathBuf::from(r"C:\Users\u").join(".config").join("agent-harbor").join("keys"),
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
            "/ah/credentials/keys",
            "/ah/credentials/temp",
            "/ah/keys",
            "/db/d.sqlite",
            "/db/d.sqlite-wal",
            "/db/d.sqlite-shm",
            "/db/sandbox-capability.key",
            "/db/daemon-db.key",
            "/db/step-up-factors.json",
            "/keys/h.key",
            "/rec",
        ] {
            assert!(
                set.contains(&PathBuf::from(expected)),
                "missing {expected}: {set:?}"
            );
        }
        // `$AH_HOME` also holds what sandboxed sessions use (the task-manager
        // socket's `run/task-manager/` leaf, the agents' managed homes): the
        // root itself stays visible.
        assert!(!set.contains(&PathBuf::from("/ah")));
        assert!(!set.contains(&PathBuf::from("/home/u/.local/state/agent-harbor")));
    }

    /// The remote-server key store `keys/` that `ah server add` writes beside
    /// the user `config.toml` is hidden in every directory that file can live
    /// in, including one `AH_USER_CONFIG_LOCATION` moves it to, while the
    /// directories themselves (the user `config.toml`, the credential
    /// registry's `accounts.toml`) stay visible.
    #[test]
    fn the_server_key_store_beside_every_user_config_location_is_hidden() {
        for (value, dir) in [
            ("~/dotfiles/ah/config.toml", "/home/u/dotfiles/ah"),
            ("/srv/ah/user.toml", "/srv/ah"),
            ("xdg", "/home/u/.config/agent-harbor"),
        ] {
            let set = paths(
                StatePlatform::Linux,
                &[("HOME", "/home/u"), ("AH_USER_CONFIG_LOCATION", value)],
            );
            let dir = PathBuf::from(dir);
            assert!(set.contains(&dir.join("keys")), "{value}: {set:?}");
            assert!(!set.contains(&dir), "{value}: {set:?}");
        }
        let set = paths(StatePlatform::MacOs, &[("HOME", "/Users/u")]);
        for visible in [
            "/Users/u/Library/Application Support/agent-harbor",
            "/Users/u/Library/Application Support/agent-harbor/config.toml",
            "/Users/u/Library/Application Support/agent-harbor/credentials",
            "/Users/u/Library/Application Support/agent-harbor/credentials/accounts.toml",
            "/Users/u/.config/agent-harbor",
            "/Users/u/.config/agent-harbor/config.toml",
        ] {
            assert!(!set.contains(&PathBuf::from(visible)), "{visible}: {set:?}");
        }
        // A rejected location value adds nothing.
        let set = paths(
            StatePlatform::Linux,
            &[
                ("HOME", "/home/u"),
                ("AH_USER_CONFIG_LOCATION", "relative/c.toml"),
            ],
        );
        assert!(!set.iter().any(|p| p.starts_with("relative")), "{set:?}");
    }

    /// SDS1, note of 2026-11-25: the daemon's control socket (`daemon.sock`),
    /// ACP socket (`acp.sock`) and PID file (`server.pid`) are hidden in every
    /// state root on Linux and macOS, `$AH_HOME` included, because the
    /// workload is handed the task-manager socket in its own `run/task-manager/`
    /// leaf (`specs/Auto-Daemonization.md` AD-AREQ10) and needs nothing else
    /// of the root. The roots and that leaf stay visible.
    #[test]
    fn the_daemon_endpoints_of_every_state_root_are_hidden_on_linux_and_macos() {
        /// A platform, its environment and the state roots it resolves.
        type Case<'a> = (StatePlatform, &'a [(&'a str, &'a str)], &'a [&'a str]);
        let cases: [Case<'_>; 2] = [
            (
                StatePlatform::Linux,
                &[("HOME", "/home/u"), ("AH_HOME", "/home/u/.agent-harbor")],
                &[
                    "/home/u/.local/state/agent-harbor",
                    "/home/u/.local/share/agent-harbor",
                    "/home/u/.agent-harbor",
                ],
            ),
            (
                StatePlatform::MacOs,
                &[("HOME", "/Users/u"), ("AH_HOME", "/Users/u/.agent-harbor")],
                &[
                    "/Users/u/Library/Application Support/agent-harbor",
                    "/Users/u/.agent-harbor",
                ],
            ),
        ];
        for (platform, env, roots) in cases {
            let set = paths(platform, env);
            for root in roots.iter().map(PathBuf::from) {
                for name in [
                    "daemon.sock",
                    "acp.sock",
                    "server.pid",
                    "ah-background.sock",
                    "ah-background.lock",
                ] {
                    assert!(
                        set.contains(&root.join(name)),
                        "{platform:?}: missing {}: {set:?}",
                        root.join(name).display()
                    );
                }
                let leaf = root.join("run").join("task-manager");
                for visible in [
                    root.clone(),
                    root.join("run"),
                    leaf.clone(),
                    leaf.join("task-manager.sock"),
                ] {
                    assert!(
                        !set.iter().any(|hidden| visible.starts_with(hidden)),
                        "{platform:?}: {} must stay reachable: {set:?}",
                        visible.display()
                    );
                }
            }
        }
    }

    /// Windows keeps them: the approved scope of 2026-11-25 is Linux and
    /// macOS, the platforms whose control socket can attest its peer.
    #[test]
    fn windows_keeps_the_daemon_endpoints_out_of_the_set() {
        let set = paths(
            StatePlatform::Windows,
            &[
                ("USERPROFILE", r"C:\Users\u"),
                ("LOCALAPPDATA", r"C:\Users\u\AppData\Local"),
                ("APPDATA", r"C:\Users\u\AppData\Roaming"),
                ("AH_HOME", r"C:\ah"),
            ],
        );
        assert!(
            !set.iter().any(|path| path.ends_with("daemon.sock")
                || path.ends_with("acp.sock")
                || path.ends_with("server.pid")),
            "{set:?}"
        );
    }

    /// A development build's per-worktree state directory holds its own
    /// daemon's PID file and, under `AH_HOME`, sockets; the host scan hides
    /// those that exist, as it hides the directory's other entries.
    #[test]
    fn host_scan_hides_the_daemon_endpoints_of_worktree_subdirectories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("state").join("agent-harbor");
        let worktree = root.join("agent-harbor-1a2b3c4d");
        std::fs::create_dir_all(&worktree).expect("mkdir");
        std::fs::write(worktree.join("server.pid"), b"{}").expect("seed");
        let env = env_of(&[(
            "XDG_STATE_HOME",
            &dir.path().join("state").to_string_lossy(),
        )]);
        let set = agent_harbor_sensitive_paths_on_host(StatePlatform::Linux, &|key| {
            env.get(key).cloned()
        });
        assert!(set.contains(&worktree.join("server.pid")), "{set:?}");
        assert!(
            !set.contains(&worktree.join("daemon.sock")),
            "absent entries are not added"
        );
    }

    /// The Linux sandbox's whole-root set: the state roots, the socket
    /// fallback directory, then the launch's daemon directory, each once.
    /// The daemon directory is included only when it is a root or lies
    /// inside one: one elsewhere (`AH_DAEMON_DB_PATH=$HOME/daemon.sqlite`
    /// puts it at `$HOME`) is not Agent Harbor's to hide whole or create.
    #[test]
    fn the_linux_roots_to_hide_include_the_socket_fallback_and_the_daemon_dir() {
        let env = env_of(&[("HOME", "/home/u"), ("AH_HOME", "/home/u/.agent-harbor")]);
        let lookup = |key: &str| env.get(key).cloned();
        let roots_and = |extra: &[&str]| {
            [
                "/home/u/.local/state/agent-harbor",
                "/home/u/.local/share/agent-harbor",
                "/home/u/.agent-harbor",
                "/home/u/.local/share/agentharbor",
            ]
            .iter()
            .chain(extra)
            .map(PathBuf::from)
            .collect::<Vec<_>>()
        };
        // A per-worktree daemon directory inside a root is added.
        let worktree = "/home/u/.local/share/agent-harbor/wt-1";
        assert_eq!(
            linux_state_roots_to_hide(&lookup, Some(Path::new(worktree))),
            roots_and(&[worktree])
        );
        // A daemon directory that is a root is not repeated.
        assert_eq!(
            linux_state_roots_to_hide(&lookup, Some(Path::new("/home/u/.agent-harbor"))),
            roots_and(&[])
        );
        // Outside every root: the user's HOME, an ancestor of a root, any
        // other directory, and a relative path are all left out.
        for outside in ["/home/u", "/home", "/", "/srv/daemon", "rel"] {
            assert_eq!(
                linux_state_roots_to_hide(&lookup, Some(Path::new(outside))),
                roots_and(&[]),
                "{outside}"
            );
        }
        let xdg = env_of(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "/d")]);
        assert_eq!(
            linux_daemon_socket_fallback_dir(&|key| xdg.get(key).cloned()),
            Some(PathBuf::from("/d/agentharbor"))
        );
        assert_eq!(linux_daemon_socket_fallback_dir(&|_| None), None);
    }

    /// The Linux whole-root set, for a `HOME` and an environment.
    fn linux_roots(pairs: &[(&str, &str)]) -> Vec<PathBuf> {
        let env = env_of(pairs);
        linux_state_roots_to_hide(&|key| env.get(key).cloned(), None)
    }

    /// `AH_HOME` unset: the managed state root `~/.agent-harbor` is
    /// in the Linux whole-root set.
    #[test]
    fn test_linux_roots_name_the_managed_root_without_ah_home() {
        let roots = linux_roots(&[("HOME", "/srv/me")]);
        assert!(
            roots.contains(&PathBuf::from("/srv/me/.agent-harbor")),
            "{roots:?}"
        );
    }

    /// `AH_HOME` set elsewhere: both `$AH_HOME` and
    /// `~/.agent-harbor` are in the set, each once.
    #[test]
    fn test_linux_roots_name_the_managed_root_beside_another_ah_home() {
        let roots = linux_roots(&[("HOME", "/srv/me"), ("AH_HOME", "/srv/ah")]);
        for root in ["/srv/ah", "/srv/me/.agent-harbor"] {
            assert_eq!(
                roots.iter().filter(|r| r.as_path() == Path::new(root)).count(),
                1,
                "{root} once in {roots:?}"
            );
        }
    }

    /// XDG overrides: they move the XDG roots, not the managed one,
    /// which stays at `$HOME/.agent-harbor`.
    #[test]
    fn test_linux_roots_name_the_managed_root_under_xdg_overrides() {
        let roots = linux_roots(&[
            ("HOME", "/srv/me"),
            ("XDG_STATE_HOME", "/xs"),
            ("XDG_DATA_HOME", "/xd"),
            ("XDG_CONFIG_HOME", "/xc"),
        ]);
        for root in [
            "/xs/agent-harbor",
            "/xd/agent-harbor",
            "/srv/me/.agent-harbor",
        ] {
            assert!(roots.contains(&PathBuf::from(root)), "{root} in {roots:?}");
        }
    }

    /// Control: without an absolute `HOME` there is no managed root to
    /// name, and nothing relative or `.agent-harbor`-named is invented.
    #[test]
    fn test_linux_roots_name_no_managed_root_without_home() {
        for pairs in [
            &[][..],
            &[("HOME", "")][..],
            &[("HOME", "rel")][..],
            &[("XDG_STATE_HOME", "/xs"), ("XDG_DATA_HOME", "/xd")][..],
        ] {
            let roots = linux_roots(pairs);
            assert!(
                roots.iter().all(|r| r.is_absolute() && !r.ends_with(".agent-harbor")),
                "{pairs:?}: {roots:?}"
            );
        }
    }

    /// The UID that owns what this process creates.
    #[cfg(unix)]
    fn own_uid(dir: &Path) -> u32 {
        use std::os::unix::fs::MetadataExt as _;
        let probe = dir.join(".uid-probe");
        std::fs::write(&probe, b"").expect("probe");
        let uid = std::fs::metadata(&probe).expect("stat probe").uid();
        std::fs::remove_file(&probe).expect("remove probe");
        uid
    }

    /// Missing roots are created owner-only, with their missing ancestors;
    /// an existing one, a symbolic link included, is left as it is.
    #[cfg(unix)]
    #[test]
    fn ensure_state_roots_exist_creates_only_missing_roots_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let uid = own_uid(dir.path());
        let missing = dir.path().join("a").join("agent-harbor");
        let existing = dir.path().join("existing");
        std::fs::create_dir(&existing).expect("mkdir");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).expect("symlink");
        let skipped = ensure_state_roots_exist(
            &[
                missing.clone(),
                existing.clone(),
                link.clone(),
                "rel".into(),
            ],
            uid,
            None,
        )
        .expect("ensure");
        assert!(skipped.is_empty(), "{skipped:?}");
        let mode = |p: &Path| std::fs::metadata(p).expect("stat").permissions().mode() & 0o777;
        assert_eq!(mode(&missing), 0o700);
        assert_eq!(mode(&dir.path().join("a")), 0o700);
        assert_eq!(mode(&existing), 0o755, "an existing root is left as it is");
        assert!(
            std::fs::symlink_metadata(&link).expect("link").file_type().is_symlink()
                && !dir.path().join("nowhere").exists(),
            "a dangling link is not followed"
        );
        assert!(!Path::new("rel").exists());
    }

    /// A root whose nearest existing ancestor belongs to another UID (`sudo`
    /// with the user's `HOME`), or whose location is not writable, is
    /// skipped and reported rather than created or failing the launch; any
    /// other failure still fails. Positive control: the same layouts with
    /// the owner's UID and a writable location create the root. The other
    /// owner is simulated by passing a UID this process does not have, which
    /// is exactly the comparison the function makes; no file is chowned
    /// (that needs privileges a test host does not grant).
    #[cfg(unix)]
    #[test]
    fn ensure_state_roots_exist_skips_roots_it_may_not_create() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let uid = own_uid(dir.path());

        // Another owner: skipped, nothing created; the owner creates it.
        let foreign = dir.path().join("home").join(".local").join("state").join("agent-harbor");
        std::fs::create_dir(dir.path().join("home")).expect("home");
        let skipped =
            ensure_state_roots_exist(std::slice::from_ref(&foreign), uid.wrapping_add(1), None)
                .expect("another owner is not an error");
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        assert_eq!(skipped[0].root, foreign);
        assert!(skipped[0].reason.contains("belongs to UID"), "{skipped:?}");
        assert!(
            !dir.path().join("home").join(".local").exists(),
            "nothing created"
        );
        assert!(
            ensure_state_roots_exist(std::slice::from_ref(&foreign), uid, None)
                .expect("owner")
                .is_empty()
        );
        assert!(foreign.is_dir());

        // Not writable: skipped; once writable, created.
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).expect("locked");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).expect("chmod");
        let inside = locked.join("agent-harbor");
        // A run with CAP_DAC_OVERRIDE (as root) writes anyway, and there is
        // then no unwritable location to test: that part is left out.
        if std::fs::create_dir(locked.join("probe")).is_err() {
            let skipped = ensure_state_roots_exist(std::slice::from_ref(&inside), uid, None)
                .expect("an unwritable location is not an error");
            assert_eq!(skipped.len(), 1, "{skipped:?}");
            assert!(skipped[0].reason.contains("not writable"), "{skipped:?}");
            assert!(!inside.exists());
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
                .expect("chmod");
            assert!(
                ensure_state_roots_exist(std::slice::from_ref(&inside), uid, None)
                    .expect("writable")
                    .is_empty()
            );
            assert!(inside.is_dir());
        }

        // Any other failure fails closed: a file where a directory must be.
        let file = dir.path().join("file");
        std::fs::write(&file, b"").expect("file");
        assert!(ensure_state_roots_exist(&[file.join("agent-harbor")], uid, None).is_err());
    }

    /// A daemon directory is found at a carried path or directly below it,
    /// by its database or any endpoint name, and not further down.
    #[test]
    fn a_daemon_directory_is_found_at_or_directly_below_a_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path();
        assert_eq!(daemon_state_dir_at_or_below(base), None);
        std::fs::create_dir_all(base.join("plain").join("deep").join("wt")).expect("dirs");
        std::fs::write(
            base.join("plain").join("deep").join("wt").join("daemon.sqlite"),
            b"",
        )
        .expect("deep db");
        assert_eq!(
            daemon_state_dir_at_or_below(base),
            None,
            "two levels down is not searched"
        );
        std::fs::create_dir(base.join("wt-1")).expect("wt-1");
        std::fs::write(base.join("wt-1").join("server.pid"), b"").expect("pid");
        assert_eq!(daemon_state_dir_at_or_below(base), Some(base.join("wt-1")));
        std::fs::write(base.join(DAEMON_DATABASE_FILE_NAME), b"").expect("db");
        assert_eq!(daemon_state_dir_at_or_below(base), Some(base.to_path_buf()));
        assert!(holds_daemon_state(&base.join("wt-1")));
        assert!(!holds_daemon_state(&base.join("plain")));
        assert_eq!(daemon_state_dir_at_or_below(&base.join("missing")), None);
    }

    #[test]
    fn no_home_and_no_overrides_yields_nothing() {
        assert!(paths(StatePlatform::Linux, &[]).is_empty());
        assert!(paths(StatePlatform::Windows, &[]).is_empty());
    }

    /// The account's own set lies under its own home whatever `HOME`, the
    /// XDG directories and `AH_USER_CONFIG_LOCATION` say, and keeps the
    /// variables that name the daemon (`AH_HOME`). Fails if a relocating
    /// variable moves the account's credential keys away from its home, or
    /// if a `HOME` that is the account's own, with its XDG directories
    /// elsewhere, leaves the defaults under it unhidden.
    ///
    /// @tag unit
    #[test]
    fn the_account_set_lies_under_the_passwd_home_whatever_the_environment_says() {
        let env = env_of(&[
            ("HOME", "/elsewhere"),
            ("XDG_CONFIG_HOME", "/elsewhere/config"),
            ("XDG_STATE_HOME", "/elsewhere/state"),
            ("XDG_DATA_HOME", "/elsewhere/data"),
            ("AH_USER_CONFIG_LOCATION", "/elsewhere/ah.toml"),
            ("AH_HOME", "/daemon/ah-home"),
        ]);
        let lookup = |key: &str| env.get(key).cloned();
        let set = agent_harbor_sensitive_paths_on_host(
            StatePlatform::Linux,
            &env_with_home(&lookup, Path::new("/account")),
        );
        for expected in [
            "/account/.config/agent-harbor/credentials/keys",
            "/account/.config/agent-harbor/credentials/vault",
            "/account/.config/agent-harbor/keys",
            "/account/.local/state/agent-harbor/daemon.sqlite",
            "/account/.local/share/agent-harbor/daemon.sqlite",
            "/daemon/ah-home/credentials/keys",
        ] {
            assert!(
                set.contains(&PathBuf::from(expected)),
                "{expected} missing: {set:?}"
            );
        }
        assert!(
            !set.iter().any(|p| p.starts_with("/elsewhere")),
            "the relocating variables must not move the account's set: {set:?}"
        );

        let host = agent_harbor_sensitive_paths_for_homes(
            StatePlatform::Linux,
            &lookup,
            Some(Path::new("/account")),
        );
        for expected in [
            "/account/.config/agent-harbor/credentials/keys",
            "/elsewhere/config/agent-harbor/credentials/keys",
        ] {
            assert!(
                host.contains(&PathBuf::from(expected)),
                "the host set holds both the environment's and the account's: {expected} missing"
            );
        }

        let roots = linux_state_roots_to_hide_with_account(
            &|key| env.get(key).cloned(),
            None,
            Some(Path::new("/account")),
        );
        for expected in [
            "/account/.local/state/agent-harbor",
            "/account/.local/share/agent-harbor",
            "/elsewhere/state/agent-harbor",
            "/elsewhere/data/agent-harbor",
            "/daemon/ah-home",
        ] {
            assert!(
                roots.contains(&PathBuf::from(expected)),
                "the roots hidden whole hold the account's and the environment's: {expected} \
                 missing from {roots:?}"
            );
        }

        let protected = agent_harbor_protected_config_with_account(
            StatePlatform::Linux,
            &|key| env.get(key).cloned(),
            None,
            None,
            Some(Path::new("/account")),
        );
        for expected in [
            "/account/.config/agent-harbor",
            "/elsewhere/config/agent-harbor",
        ] {
            assert!(
                protected.config_dirs.contains(&PathBuf::from(expected)),
                "the read-only set holds the account's and the environment's: {expected} \
                 missing from {protected:?}"
            );
        }
        assert!(
            protected.config_files.contains(&PathBuf::from("/elsewhere/ah.toml")),
            "the environment's own user file stays protected: {protected:?}"
        );

        // `HOME` is the account's own, its XDG directories lie elsewhere:
        // the defaults under the home are hidden and created all the same.
        let own = env_of(&[
            ("HOME", "/account"),
            ("XDG_CONFIG_HOME", "/elsewhere/config"),
            ("XDG_STATE_HOME", "/elsewhere/state"),
            ("XDG_DATA_HOME", "/elsewhere/data"),
        ]);
        let own_lookup = |key: &str| own.get(key).cloned();
        let own_set = agent_harbor_sensitive_paths_for_homes(
            StatePlatform::Linux,
            &own_lookup,
            Some(Path::new("/account")),
        );
        let own_roots =
            linux_state_roots_to_hide_with_account(&own_lookup, None, Some(Path::new("/account")));
        let own_protected = agent_harbor_protected_config_with_account(
            StatePlatform::Linux,
            &own_lookup,
            None,
            None,
            Some(Path::new("/account")),
        );
        assert!(
            own_set.contains(&PathBuf::from(
                "/account/.config/agent-harbor/credentials/keys"
            )),
            "with HOME the account's own, its keys are missing: {own_set:?}"
        );
        assert!(
            own_roots.contains(&PathBuf::from("/account/.local/state/agent-harbor")),
            "with HOME the account's own, its state root is missing: {own_roots:?}"
        );
        assert!(
            own_protected
                .config_dirs
                .contains(&PathBuf::from("/account/.config/agent-harbor")),
            "with HOME the account's own, its configuration is missing: {own_protected:?}"
        );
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

    /// The host set every backend hides carries the browser profile
    /// directories on Linux (the operator's decision of 2026-11-19), beside
    /// the SDS9 client stores, and none on macOS or Windows.
    #[test]
    fn the_host_set_carries_the_browser_profiles_on_linux_only() {
        let env = env_of(&[("HOME", "/home/fixture")]);
        let lookup = |key: &str| env.get(key).cloned();
        let linux = agent_harbor_sensitive_paths_on_host(StatePlatform::Linux, &lookup);
        for store in crate::browser_stores::browser_profile_stores(StatePlatform::Linux, &lookup) {
            assert!(linux.contains(&store), "{}", store.display());
        }
        assert!(linux.contains(&PathBuf::from("/home/fixture/.mozilla")));
        assert!(linux.contains(&PathBuf::from("/home/fixture/.config/google-chrome")));
        assert!(linux.contains(&PathBuf::from("/home/fixture/.config/Slack")));
        let env = env_of(&[("HOME", "/Users/fixture")]);
        let lookup = |key: &str| env.get(key).cloned();
        let macos = agent_harbor_sensitive_paths_on_host(StatePlatform::MacOs, &lookup);
        assert!(
            !macos
                .iter()
                .any(|path| path.ends_with("Google/Chrome") || path.ends_with(".mozilla")),
            "{macos:?}"
        );
    }

    fn protected(
        platform: StatePlatform,
        pairs: &[(&str, &str)],
        system_key: Option<&str>,
        worktree_suffix: Option<&str>,
    ) -> AgentHarborProtectedConfig {
        let env = env_of(pairs);
        agent_harbor_protected_config(
            platform,
            &|key| env.get(key).cloned(),
            system_key,
            worktree_suffix,
        )
    }

    fn factors(path: &str) -> Option<PathBuf> {
        Some(PathBuf::from(path))
    }

    /// SDS7 review: on Linux the whole Agent Harbor configuration directory
    /// is protected (the user `config.toml` is inside it, so it is not listed
    /// again), and the factor file beside the default daemon database.
    #[test]
    fn linux_protects_the_config_directory_and_the_daemon_factor_file() {
        let set = protected(StatePlatform::Linux, &[("HOME", "/home/u")], None, None);
        assert_eq!(
            set.config_dirs,
            vec![PathBuf::from("/home/u/.config/agent-harbor")]
        );
        assert!(set.config_files.is_empty(), "{set:?}");
        assert_eq!(
            set.daemon_step_up_factors,
            factors("/home/u/.local/share/agent-harbor/step-up-factors.json")
        );
        let xdg = protected(
            StatePlatform::Linux,
            &[
                ("HOME", "/home/u"),
                ("XDG_CONFIG_HOME", "/cfg"),
                ("XDG_DATA_HOME", "/data"),
            ],
            None,
            None,
        );
        assert_eq!(xdg.config_dirs, vec![PathBuf::from("/cfg/agent-harbor")]);
        assert_eq!(
            xdg.daemon_step_up_factors,
            factors("/data/agent-harbor/step-up-factors.json")
        );
    }

    /// Exactly one factor file is protected: the one of the daemon the same
    /// environment resolves, in `Database::default_daemon_path`'s order
    /// (`AH_DAEMON_DB_PATH`, `AH_HOME`, the data directory with a development
    /// build's worktree suffix). The others belong to other daemons, and a
    /// launch must not create files in their directories.
    #[test]
    fn only_the_factor_file_of_the_launchs_daemon_is_protected() {
        let all = [
            ("HOME", "/home/u"),
            ("AH_HOME", "/ah"),
            ("AH_DAEMON_DB_PATH", "/db/d.sqlite"),
        ];
        let suffix = Some("agent-harbor-1a2b3c4d");
        assert_eq!(
            protected(StatePlatform::Linux, &all, None, suffix).daemon_step_up_factors,
            factors("/db/step-up-factors.json")
        );
        assert_eq!(
            protected(StatePlatform::Linux, &all[..2], None, suffix).daemon_step_up_factors,
            factors("/ah/step-up-factors.json")
        );
        assert_eq!(
            protected(StatePlatform::Linux, &all[..1], None, suffix).daemon_step_up_factors,
            factors("/home/u/.local/share/agent-harbor/agent-harbor-1a2b3c4d/step-up-factors.json")
        );
        // Empty and relative overrides name no one file and are skipped, as
        // in the hidden set; an empty suffix is no suffix.
        let unusable = [
            ("HOME", "/home/u"),
            ("AH_HOME", ""),
            ("AH_DAEMON_DB_PATH", "relative.sqlite"),
        ];
        assert_eq!(
            protected(StatePlatform::Linux, &unusable, None, Some("")).daemon_step_up_factors,
            factors("/home/u/.local/share/agent-harbor/step-up-factors.json")
        );
        // Without a home or a data directory there is nothing to protect.
        assert_eq!(
            protected(StatePlatform::Linux, &[], None, None).daemon_step_up_factors,
            None
        );
    }

    /// Every location the user layer can be moved to is protected, whichever
    /// is in force: `AH_HOME`, `AH_USER_CONFIG_LOCATION` (`~/…`, absolute,
    /// `xdg`) and the system file's key; a rejected value adds nothing.
    #[test]
    fn every_user_config_location_is_protected() {
        let set = protected(
            StatePlatform::Linux,
            &[
                ("HOME", "/home/u"),
                ("AH_HOME", "/ah"),
                ("AH_USER_CONFIG_LOCATION", "~/dotfiles/ah.toml"),
            ],
            Some("/srv/ah/user.toml"),
            None,
        );
        for expected in [
            "/ah/config.toml",
            "/home/u/dotfiles/ah.toml",
            "/srv/ah/user.toml",
        ] {
            assert!(
                set.config_files.contains(&PathBuf::from(expected)),
                "missing {expected}: {set:?}"
            );
        }
        // `xdg` and `platform` name the protected directory's file on Linux.
        for value in ["xdg", "platform", "relative/path.toml", "~"] {
            let set = protected(
                StatePlatform::Linux,
                &[("HOME", "/home/u"), ("AH_USER_CONFIG_LOCATION", value)],
                None,
                None,
            );
            assert!(set.config_files.is_empty(), "{value}: {set:?}");
        }
    }

    /// macOS and Windows keep the user `config.toml` in a directory that
    /// also holds state, so only the file is protected there.
    #[test]
    fn macos_and_windows_protect_the_platform_config_file() {
        let mac = protected(StatePlatform::MacOs, &[("HOME", "/Users/u")], None, None);
        let app = PathBuf::from("/Users/u/Library/Application Support/agent-harbor");
        assert_eq!(mac.config_files, vec![app.join("config.toml")]);
        assert_eq!(
            mac.daemon_step_up_factors,
            Some(app.join("step-up-factors.json"))
        );
        let win = protected(
            StatePlatform::Windows,
            &[
                ("USERPROFILE", r"C:\Users\u"),
                ("APPDATA", r"C:\Users\u\AppData\Roaming"),
            ],
            None,
            None,
        );
        let roaming = PathBuf::from(r"C:\Users\u\AppData\Roaming").join("agent-harbor");
        assert_eq!(win.config_files, vec![roaming.join("config.toml")]);
        assert_eq!(
            win.daemon_step_up_factors,
            Some(roaming.join("step-up-factors.json"))
        );
    }

    /// `ensure_exist` creates what is missing (the factor file as the empty
    /// store, configuration files empty, directories owner-only) and never
    /// touches what exists, a dangling link included.
    #[test]
    fn ensure_exist_creates_only_what_is_missing() {
        let dir = tempfile::tempdir().expect("tempdir");
        let link = dir.path().join("link").join("config.toml");
        std::fs::create_dir_all(link.parent().unwrap()).expect("mkdir");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path().join("nowhere"), &link).expect("link");
        let fresh = dir.path().join("fresh").join(STEP_UP_FACTORS_FILE_NAME);
        let set = AgentHarborProtectedConfig {
            config_dirs: vec![dir.path().join("cfg").join("agent-harbor")],
            config_files: vec![dir.path().join("ah-home").join("config.toml"), link.clone()],
            daemon_step_up_factors: Some(fresh.clone()),
        };
        set.ensure_exist().expect("ensure");
        set.ensure_exist().expect("idempotent");
        assert!(set.config_dirs[0].is_dir());
        assert_eq!(std::fs::read(&set.config_files[0]).expect("read"), b"");
        assert_eq!(
            std::fs::read_to_string(&fresh).expect("read"),
            EMPTY_STEP_UP_FACTORS
        );
        // An existing factor file (enrolled factors) is never rewritten.
        let existing = dir.path().join("data").join(STEP_UP_FACTORS_FILE_NAME);
        std::fs::create_dir_all(existing.parent().unwrap()).expect("mkdir");
        std::fs::write(&existing, b"{\"version\":1,\"invented\":true}").expect("seed");
        AgentHarborProtectedConfig {
            daemon_step_up_factors: Some(existing.clone()),
            ..AgentHarborProtectedConfig::default()
        }
        .ensure_exist()
        .expect("ensure existing");
        assert_eq!(
            std::fs::read(&existing).expect("read"),
            b"{\"version\":1,\"invented\":true}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert!(std::fs::symlink_metadata(&link).expect("link").file_type().is_symlink());
            assert!(
                !dir.path().join("nowhere").exists(),
                "a link's target is not created"
            );
            let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode(&set.config_dirs[0]), 0o700);
            assert_eq!(mode(&fresh), 0o600);
        }
    }

    /// The account's own configuration under a passwd home at `home`: a
    /// directory and a file, as a launch protects them.
    fn account_config(home: &Path) -> AgentHarborProtectedConfig {
        AgentHarborProtectedConfig {
            config_dirs: vec![home.join(".config").join(APP_DIR_NAME)],
            config_files: vec![home.join(".ah").join("config.toml")],
            daemon_step_up_factors: None,
        }
    }

    /// The effective UID of the tests.
    #[cfg(unix)]
    fn euid() -> u32 {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }

    /// Whether the tests may write `dir` (`access(2)`).
    #[cfg(unix)]
    fn may_write(dir: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `path` is a valid NUL-terminated string for the call.
        unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
    }

    /// The owner's UID of `dir`.
    #[cfg(unix)]
    fn owner(dir: &Path) -> Option<u32> {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata(dir).ok().map(|meta| meta.uid())
    }

    /// Whether `dir` lies on a read-only file system.
    #[cfg(unix)]
    fn on_a_read_only_file_system(dir: &Path) -> bool {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
            return true;
        };
        // SAFETY: a zeroed statvfs is a valid out-parameter.
        let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: `path` is NUL-terminated; `stat` is valid for writes.
        if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
            return true;
        }
        stat.f_flag & libc::ST_RDONLY != 0
    }

    /// `/`, when another user owns it, the tests may not write it, and it is
    /// not on a read-only file system (where creating fails with `EROFS`
    /// first): a place where only another user can create a home, as a
    /// service account's `/nonexistent` lies. Nothing is ever created in it.
    #[cfg(unix)]
    fn place_of_another_owner() -> Option<PathBuf> {
        let root = PathBuf::from("/");
        (owner(&root).is_some_and(|uid| uid != euid())
            && !may_write(&root)
            && !on_a_read_only_file_system(&root))
        .then_some(root)
    }

    /// `dir` at mode 0500 (nothing can be created in it), back to 0700 when
    /// dropped so it can be removed.
    #[cfg(unix)]
    struct Unwritable<'a>(&'a Path);

    #[cfg(unix)]
    impl<'a> Unwritable<'a> {
        fn new(dir: &'a Path) -> Self {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o500)).expect("chmod");
            Self(dir)
        }
    }

    #[cfg(unix)]
    impl Drop for Unwritable<'_> {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    /// The state root under a passwd home at `home`.
    fn account_state_root(home: &Path) -> PathBuf {
        home.join(".local").join("state").join(APP_DIR_NAME)
    }

    /// A passwd home of another account, missing in a place only that
    /// account may write (a service account's `/nonexistent`; here a fresh
    /// name in `/`): the launch is not refused, the configuration paths and
    /// the state root under it are skipped with the reason the launcher
    /// warns with, and nothing is created.
    ///
    /// Falsifying mutations: no configuration path is skipped (fault L1); no
    /// state root under the home is skipped (fault S1).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn a_home_of_another_account_is_skipped_with_a_warning() {
        let Some(place) = place_of_another_owner() else {
            ci_skip_tracker::skip_void!("`/` is the tests' own or writable to them");
        };
        let home = place.join(format!("ah-test-missing-home-{}", std::process::id()));
        if home.exists() {
            ci_skip_tracker::skip_void!("the fixture name exists in `/`");
        }
        let set = account_config(&home);
        let skipped = set
            .ensure_exist_for_launch(Some(&home), euid())
            .expect("a missing home the launcher cannot make must not refuse the launch");
        let paths: Vec<&Path> = skipped.iter().map(|s| s.path.as_path()).collect();
        assert_eq!(
            paths,
            vec![set.config_dirs[0].as_path(), set.config_files[0].as_path()],
            "{skipped:?}"
        );
        assert!(
            skipped.iter().all(|s| s.reason.contains("belongs to UID")),
            "the warning names the other account: {skipped:?}"
        );
        let root = account_state_root(&home);
        let skipped_roots =
            ensure_state_roots_exist(std::slice::from_ref(&root), euid(), Some(&home))
                .expect("a state root the launcher cannot make must not refuse the launch");
        assert_eq!(skipped_roots.len(), 1, "{skipped_roots:?}");
        assert!(
            skipped_roots[0].reason.contains("belongs to UID"),
            "{skipped_roots:?}"
        );
        assert!(!home.exists(), "the missing home must not be created");
    }

    /// An existing passwd home of another owner (`/var/empty`; here a
    /// folder of root's directly below `/`, such as `/usr`): what is missing
    /// there is skipped, and what exists is left as it is, not skipped, so it
    /// is protected as before.
    ///
    /// Falsifying mutation: the owner is checked before creating, as the
    /// environment's state roots are, so an existing path is skipped too
    /// (fault L8).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn a_passwd_home_of_another_owner_keeps_what_exists() {
        let Some(place) = place_of_another_owner() else {
            ci_skip_tracker::skip_void!("`/` is the tests' own or writable to them");
        };
        let Some(home) = ["usr", "etc", "var"].iter().map(|name| place.join(name)).find(|dir| {
            std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir())
                && owner(dir).is_some_and(|uid| uid != euid())
                && !may_write(dir)
        }) else {
            ci_skip_tracker::skip_void!("no folder of another owner directly below `/`");
        };
        let Some(existing) = std::fs::read_dir(&home).ok().and_then(|entries| {
            entries.filter_map(Result::ok).map(|entry| entry.path()).find(|dir| {
                std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_dir())
            })
        }) else {
            ci_skip_tracker::skip_void!("the folder of another owner holds no folder");
        };
        let missing = home.join(format!(".ah-test-{}", std::process::id())).join(APP_DIR_NAME);
        if missing.parent().is_some_and(Path::exists) {
            ci_skip_tracker::skip_void!("the fixture name exists");
        }
        let set = AgentHarborProtectedConfig {
            config_dirs: vec![existing.clone(), missing.clone()],
            ..AgentHarborProtectedConfig::default()
        };
        let skipped = set
            .ensure_exist_for_launch(Some(&home), euid())
            .expect("a home of another owner must not refuse the launch");
        let paths: Vec<&Path> = skipped.iter().map(|s| s.path.as_path()).collect();
        assert_eq!(
            paths,
            vec![missing.as_path()],
            "only the missing path is skipped, never an existing one: {skipped:?}"
        );
        assert!(existing.is_dir(), "what exists is left as it is");
    }

    /// A missing passwd home in a directory of another owner that the
    /// launcher may write (one under `/tmp`) is created, not skipped: the
    /// workload could create it there. So are its state root and its
    /// configuration paths.
    ///
    /// Falsifying mutations: the owner is checked before creating the
    /// configuration paths (fault L5); state roots under the home take the
    /// environment's rule again, which checks the owner first (fault S2).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn a_missing_home_where_the_launcher_may_write_is_created() {
        let Some(place) = [PathBuf::from("/tmp"), std::env::temp_dir()]
            .into_iter()
            .find(|dir| owner(dir).is_some_and(|uid| uid != euid()) && may_write(dir))
        else {
            ci_skip_tracker::skip_void!("no temporary directory of another owner is writable");
        };
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let scratch = tempfile::Builder::new()
            .prefix("ah-test-home-")
            .tempdir_in(&place)
            .expect("tempdir");
        // Two fixture homes, both missing, their place another owner's: one
        // for the configuration paths, one for the state root, so that
        // neither finds a home the other made.
        let name = scratch.path().file_name().expect("name").to_string_lossy();
        let home = place.join(format!("{name}-config"));
        let state_home = place.join(format!("{name}-state"));
        let _remove = (Remove(home.clone()), Remove(state_home.clone()));
        let set = account_config(&home);
        let skipped = set.ensure_exist_for_launch(Some(&home), euid()).expect("ensure");
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(set.config_dirs[0].is_dir(), "the directory must be created");
        assert!(set.config_files[0].is_file(), "the file must be created");
        let root = account_state_root(&state_home);
        let skipped_roots =
            ensure_state_roots_exist(std::slice::from_ref(&root), euid(), Some(&state_home))
                .expect("ensure roots");
        assert!(
            skipped_roots.is_empty(),
            "a state root the workload could create must be created: {skipped_roots:?}"
        );
        assert!(root.is_dir(), "the state root must be created");
    }

    /// A passwd home the account owns but may not write now (mode 0500)
    /// refuses the launch, for its configuration paths and for its state
    /// root alike: its owner, and so the workload, may make it writable with
    /// `chmod` and create the path itself.
    ///
    /// A temporary folder can always be moved aside, which refuses as well;
    /// so the account's own folder that nobody can move is shown with `/`,
    /// the account simulated as its owner, as
    /// `ensure_state_roots_exist_skips_roots_it_may_not_create` simulates
    /// owners.
    ///
    /// Falsifying mutations: every `EACCES` is skipped, whoever owns the
    /// folder (fault L4); state roots under the home take the environment's
    /// rule again, which skips every `EACCES` (fault S2).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn an_own_home_with_0500_is_refused() {
        if euid() == 0 {
            ci_skip_tracker::skip_void!("root may create anywhere, so no mode refuses it");
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("me");
        std::fs::create_dir(&home).expect("mkdir");
        let set = account_config(&home);
        let _unwritable = Unwritable::new(&home);
        let error = set
            .ensure_exist_for_launch(Some(&home), euid())
            .expect_err("a home of the launcher's own must refuse the launch");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        let error = ensure_state_roots_exist(&[account_state_root(&home)], euid(), Some(&home))
            .expect_err("a state root in a home of the launcher's own must refuse the launch");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );

        let Some(place) = place_of_another_owner() else {
            ci_skip_tracker::skip_void!("`/` is the tests' own or writable to them");
        };
        let Some(owner_of_place) = owner(&place) else {
            ci_skip_tracker::skip_void!("`/` has no owner to read");
        };
        let own_home = place.join(format!("ah-test-own-home-{}", std::process::id()));
        if own_home.exists() {
            ci_skip_tracker::skip_void!("the fixture name exists in `/`");
        }
        let error = account_config(&own_home)
            .ensure_exist_for_launch(Some(&own_home), owner_of_place)
            .expect_err("a folder of the account's own that nobody can move aside must refuse");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
    }

    /// A file of the account's own where a folder must be, or a link of its
    /// own on the way, refuses the launch, for the configuration paths and
    /// for the state root alike: the workload could remove either and
    /// create the path. The link here leads to `/`, where creating fails
    /// with `EACCES` under a folder of another account, which must not count
    /// through the link.
    ///
    /// Falsifying mutations: every failure under the home is skipped, for
    /// the configuration paths (fault L2) and the state roots (fault S3);
    /// links are followed and nothing is checked for being movable (fault
    /// K1). (A link alone, with the move-aside check kept, still refuses:
    /// every link a test can make lies in a folder the account may write.)
    /// The refusal names the path (fault L10: it does not).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn a_file_or_link_of_its_own_in_the_way_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("me");
        std::fs::create_dir(&home).expect("mkdir");
        std::fs::write(home.join(".config"), b"").expect("a file where a folder must be");
        std::fs::write(home.join(".local"), b"").expect("a file where a folder must be");
        let refused = account_config(&home)
            .ensure_exist_for_launch(Some(&home), euid())
            .expect_err("a file where a directory must be must refuse the launch");
        assert!(
            refused.to_string().contains(&home.join(".config").display().to_string()),
            "the refusal names the path: {refused}"
        );
        let refused = ensure_state_roots_exist(&[account_state_root(&home)], euid(), Some(&home))
            .expect_err("a file on the way to a state root must refuse the launch");
        assert!(
            refused.to_string().contains(&home.join(".local").display().to_string()),
            "the refusal names the root: {refused}"
        );

        let Some(place) = place_of_another_owner() else {
            ci_skip_tracker::skip_void!("`/` is the tests' own or writable to them");
        };
        let linked = dir.path().join("linked");
        std::fs::create_dir(&linked).expect("mkdir");
        std::os::unix::fs::symlink(&place, linked.join(".config")).expect("link");
        std::os::unix::fs::symlink(&place, linked.join(".local")).expect("link");
        let config = AgentHarborProtectedConfig {
            config_dirs: vec![
                linked.join(".config").join(format!("ah-test-{}", std::process::id())),
            ],
            ..AgentHarborProtectedConfig::default()
        };
        if config.config_dirs[0].exists() {
            ci_skip_tracker::skip_void!("the fixture name exists in `/`");
        }
        let error = config
            .ensure_exist_for_launch(Some(&linked), euid())
            .expect_err("a link of the account's own on the way must refuse the launch");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
        let root = linked.join(".local").join(format!("ah-test-{}", std::process::id()));
        ensure_state_roots_exist(&[root], euid(), Some(&linked))
            .expect_err("a link of the account's own on the way to a state root must refuse");
    }

    /// A folder of another account that the account could move aside (its
    /// parent is writable to the account) refuses the launch: the workload
    /// could rename it and create the path in a folder of its own. The other
    /// account is simulated by passing a UID this process does not have, as
    /// `ensure_state_roots_exist_skips_roots_it_may_not_create` does. (A
    /// temporary folder always has a parent the account may write, so the
    /// skip itself is shown by the tests that use `/`.)
    ///
    /// Falsifying mutation: the parent is not looked at (fault K2).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn a_folder_of_another_account_the_account_may_move_aside_is_refused() {
        if euid() == 0 {
            ci_skip_tracker::skip_void!("root may create anywhere, so no mode refuses it");
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let parent = dir.path().join("homes");
        let home = parent.join("svc");
        std::fs::create_dir_all(&home).expect("mkdir");
        let other = euid().wrapping_add(1);
        let set = account_config(&home);
        let _home_unwritable = Unwritable::new(&home);
        let error = set
            .ensure_exist_for_launch(Some(&home), other)
            .expect_err("a folder the account may move aside must refuse the launch");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
    }

    /// Links in a row are followed one by one: with `a` -> `b` -> `c`, the
    /// walk of `a/x` passes `b/x`, where the middle link `b` could be
    /// replaced, as well as `a/x` and the real `c/x`; a relative target with
    /// `..` (a GNU Stow layout) is placed by the folder above the link; a
    /// loop, and a `..` after a part of the target itself, refuse.
    ///
    /// Falsifying mutation: only the path as written and the real path are
    /// walked, as before (fault K3). Whether the launch then skips depends on
    /// who may write the middle link's folder, which a test without root
    /// cannot arrange: covered by reading.
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn links_in_a_row_are_walked_one_by_one() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let base = std::fs::canonicalize(tmp.path()).expect("canonical");
        std::fs::create_dir_all(base.join("c").join("x")).expect("dir");
        std::os::unix::fs::symlink(base.join("c"), base.join("b")).expect("link");
        std::os::unix::fs::symlink("b", base.join("a")).expect("link");
        let walked = paths_along_links(&base.join("a").join("x")).expect("a plain row of links");
        assert_eq!(
            walked,
            vec![
                base.join("a").join("x"),
                base.join("b").join("x"),
                base.join("c").join("x"),
            ],
            "every link of the row is walked"
        );

        std::fs::create_dir_all(base.join("stow").join("pkg")).expect("dir");
        std::fs::create_dir(base.join("home")).expect("dir");
        std::os::unix::fs::symlink("../stow/pkg", base.join("home").join("pkg")).expect("link");
        assert_eq!(
            paths_along_links(&base.join("home").join("pkg")),
            Some(vec![
                base.join("home").join("pkg"),
                base.join("stow").join("pkg")
            ]),
            "a leading `..` goes up through the folder above the link"
        );

        std::os::unix::fs::symlink("b/../c", base.join("up")).expect("link");
        assert_eq!(
            paths_along_links(&base.join("up")),
            None,
            "a `..` after a part of the target refuses"
        );
        std::os::unix::fs::symlink("loop", base.join("loop")).expect("link");
        assert_eq!(
            paths_along_links(&base.join("loop").join("x")),
            None,
            "a loop refuses"
        );
    }

    /// A read-only file system under a folder nobody can move aside is a
    /// reason to skip, whoever owns the folder; the same failure under a
    /// folder the account may move aside is not.
    ///
    /// Falsifying mutation: `EROFS` is never a reason (fault R1).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn a_read_only_file_system_is_a_reason_to_skip() {
        let erofs = std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem);
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            unwritable_to_the_account(&dir.path().join("x"), &erofs, euid()),
            None,
            "a folder the account may move aside is no reason"
        );
        // `/` has no parent, so nothing can move it aside; nothing is created.
        let missing = Path::new("/").join(format!("ah-test-ro-{}", std::process::id()));
        let reason = unwritable_to_the_account(&missing.join("x"), &erofs, euid());
        assert!(
            reason.as_deref().is_some_and(|r| r.contains("read-only")),
            "a read-only file system under `/` must be a reason: {reason:?}"
        );
    }

    /// Control: under a passwd home the launcher may write, every path is
    /// created, as [`AgentHarborProtectedConfig::ensure_exist`] creates it,
    /// and so is the state root; nothing is skipped.
    ///
    /// Falsifying mutations: the configuration folders are not created
    /// (fault L7); a state root under the home is not created (fault S5).
    ///
    /// @tag unit
    #[test]
    fn a_writable_passwd_home_gets_its_paths_created() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("me");
        std::fs::create_dir(&home).expect("mkdir");
        let factors = home
            .join(".local")
            .join("share")
            .join(APP_DIR_NAME)
            .join(STEP_UP_FACTORS_FILE_NAME);
        let set = AgentHarborProtectedConfig {
            daemon_step_up_factors: Some(factors.clone()),
            ..account_config(&home)
        };
        #[cfg(unix)]
        let uid = euid();
        #[cfg(not(unix))]
        let uid = 0;
        let skipped = set.ensure_exist_for_launch(Some(&home), uid).expect("ensure");
        assert!(skipped.is_empty(), "{skipped:?}");
        assert!(
            set.config_dirs[0].is_dir(),
            "the configuration directory must be created"
        );
        assert!(
            set.config_files[0].is_file(),
            "the configuration file must be created"
        );
        assert_eq!(
            std::fs::read_to_string(&factors).ok().as_deref(),
            Some(EMPTY_STEP_UP_FACTORS),
            "the step-up factor file must be created as the empty store"
        );
        let root = account_state_root(&home);
        let skipped_roots =
            ensure_state_roots_exist(std::slice::from_ref(&root), uid, Some(&home)).expect("roots");
        assert!(skipped_roots.is_empty(), "{skipped_roots:?}");
        assert!(root.is_dir(), "the state root must be created");
    }

    /// A passwd home of `/` (some system and dynamic accounts) bounds
    /// nothing, so nothing is skipped for it: a place of another owner still
    /// refuses the launch.
    ///
    /// Falsifying mutation: a passwd home of `/` bounds every path (fault H1).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn a_passwd_home_of_slash_skips_nothing() {
        let Some(place) = place_of_another_owner() else {
            ci_skip_tracker::skip_void!("`/` is the tests' own or writable to them");
        };
        let missing =
            place.join(format!("ah-test-slash-{}", std::process::id())).join(APP_DIR_NAME);
        if missing.parent().is_some_and(Path::exists) {
            ci_skip_tracker::skip_void!("the fixture name exists in `/`");
        }
        let error = AgentHarborProtectedConfig {
            config_dirs: vec![missing.clone()],
            ..AgentHarborProtectedConfig::default()
        }
        .ensure_exist_for_launch(Some(&place), euid())
        .expect_err("a passwd home of `/` must not skip a path");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
    }

    /// Only paths under the passwd home take the rule: a place of another
    /// owner outside the home still refuses a configuration path, as with
    /// [`AgentHarborProtectedConfig::ensure_exist`], and a state root outside
    /// the home (the environment's) keeps its own rule, which skips a folder
    /// of the account's own that is not writable.
    ///
    /// Falsifying mutations: a configuration path of another owner's place
    /// is skipped wherever it is (fault L3); every state root takes the
    /// passwd home's rule (fault S6).
    ///
    /// @tag unit
    #[cfg(unix)]
    #[test]
    fn paths_outside_the_passwd_home_keep_their_rule() {
        if euid() == 0 {
            ci_skip_tracker::skip_void!("root may create anywhere, so no mode refuses it");
        }
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("me");
        std::fs::create_dir(&home).expect("mkdir");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).expect("mkdir");
        let _unwritable = Unwritable::new(&elsewhere);
        let skipped =
            ensure_state_roots_exist(&[elsewhere.join(APP_DIR_NAME)], euid(), Some(&home))
                .expect("the environment's state root keeps its rule and is skipped");
        assert_eq!(skipped.len(), 1, "{skipped:?}");
        let Some(place) = place_of_another_owner() else {
            ci_skip_tracker::skip_void!("`/` is the tests' own or writable to them");
        };
        let outside =
            place.join(format!("ah-test-outside-{}", std::process::id())).join(APP_DIR_NAME);
        if outside.parent().is_some_and(Path::exists) {
            ci_skip_tracker::skip_void!("the fixture name exists in `/`");
        }
        let error = AgentHarborProtectedConfig {
            config_dirs: vec![outside],
            ..AgentHarborProtectedConfig::default()
        }
        .ensure_exist_for_launch(Some(&home), euid())
        .expect_err("a place of another owner outside the passwd home must refuse the launch");
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::PermissionDenied,
            "{error}"
        );
    }

    /// A launch writes nothing into another daemon's directory: with a
    /// development build's per-worktree daemon directories present beside the
    /// launch's own, `ensure_exist` creates only the launch's daemon's factor
    /// file and leaves the others' directories exactly as they were.
    #[test]
    fn ensure_exist_writes_nothing_into_other_daemon_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let data = dir.path().join("data");
        let root = data.join(APP_DIR_NAME);
        let other = root.join("other-checkout-5e6f7a8b");
        std::fs::create_dir_all(&other).expect("mkdir");
        std::fs::write(other.join("daemon.sqlite"), b"").expect("seed");
        let env = env_of(&[
            ("HOME", &dir.path().join("home").to_string_lossy()),
            ("XDG_DATA_HOME", &data.to_string_lossy()),
        ]);
        let set = agent_harbor_protected_config(
            StatePlatform::Linux,
            &|key| env.get(key).cloned(),
            None,
            Some("this-checkout-1a2b3c4d"),
        );
        set.ensure_exist().expect("ensure");
        let own = root.join("this-checkout-1a2b3c4d").join(STEP_UP_FACTORS_FILE_NAME);
        assert_eq!(set.daemon_step_up_factors.as_ref(), Some(&own));
        assert!(own.is_file());
        let names = |d: &Path| {
            let mut names: Vec<_> = std::fs::read_dir(d)
                .expect("read_dir")
                .map(|e| e.expect("entry").file_name())
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            names(&other),
            vec![std::ffi::OsString::from("daemon.sqlite")]
        );
        assert_eq!(
            names(&root),
            vec![
                std::ffi::OsString::from("other-checkout-5e6f7a8b"),
                std::ffi::OsString::from("this-checkout-1a2b3c4d"),
            ],
            "nothing is created at the data root either"
        );
    }

    #[test]
    fn connector_proposals_dir_is_created_owner_only_and_an_existing_one_is_kept() {
        let dir = tempfile::tempdir().expect("tempdir");
        let daemon_dir = dir.path().join("fresh-state-root");
        let proposal_dir = ensure_connector_proposals_dir(&daemon_dir).expect("create");
        assert_eq!(proposal_dir, daemon_dir.join(CONNECTOR_PROPOSALS_DIR_NAME));
        assert!(proposal_dir.is_dir());
        assert_eq!(
            std::fs::read_dir(&proposal_dir).expect("read_dir").count(),
            0,
            "only the directory is created: the credential is its owner's to write"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&proposal_dir).expect("stat").permissions().mode();
            assert_eq!(
                mode & 0o777,
                0o700,
                "owner-only, as the directory's owner creates it"
            );
        }
        // An existing entry, whatever it is, is left exactly as it is.
        std::fs::write(proposal_dir.join("marker"), b"kept").expect("seed");
        ensure_connector_proposals_dir(&daemon_dir).expect("again");
        assert_eq!(
            std::fs::read(proposal_dir.join("marker")).expect("read"),
            b"kept"
        );
        let file_root = dir.path().join("file-root");
        std::fs::create_dir_all(&file_root).expect("mkdir");
        std::fs::write(file_root.join(CONNECTOR_PROPOSALS_DIR_NAME), b"not a dir").expect("seed");
        ensure_connector_proposals_dir(&file_root).expect("left as is");
        assert!(file_root.join(CONNECTOR_PROPOSALS_DIR_NAME).is_file());
    }

    #[test]
    fn env_with_home_sets_home_and_drops_the_xdg_bases() {
        let env = env_of(&[
            ("HOME", "/srv/svc"),
            ("XDG_STATE_HOME", "/srv/svc/state"),
            ("XDG_CONFIG_HOME", "/srv/svc/config"),
            ("XDG_DATA_HOME", "/srv/svc/data"),
            ("XDG_CACHE_HOME", "/srv/svc/cache"),
            ("XDG_RUNTIME_DIR", "/run/user/990"),
            ("AH_USER_CONFIG_LOCATION", "/srv/svc/ah.toml"),
            ("AH_HOME", "/srv/ah"),
        ]);
        let lookup = |key: &str| env.get(key).cloned();
        let view = env_with_home(&lookup, Path::new("/home/acct"));
        assert_eq!(view("HOME"), Some(OsString::from("/home/acct")));
        // Named here, not taken from the lists the view goes by.
        for key in [
            "XDG_STATE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_RUNTIME_DIR",
            "AH_USER_CONFIG_LOCATION",
        ] {
            assert_eq!(view(key), None, "{key} must be unset in the view");
        }
        assert_eq!(view("AH_HOME"), Some(OsString::from("/srv/ah")));
    }

    #[cfg(unix)]
    #[test]
    fn homes_to_hide_in_adds_a_distinct_account_home_once() {
        let env = env_of(&[("HOME", "/srv/svc")]);
        let lookup = |key: &str| env.get(key).cloned();
        assert_eq!(
            homes_to_hide_in(&lookup, Some(Path::new("/home/acct"))),
            vec![PathBuf::from("/srv/svc"), PathBuf::from("/home/acct")]
        );
        assert_eq!(
            homes_to_hide_in(&lookup, Some(Path::new("/srv/svc/"))),
            vec![PathBuf::from("/srv/svc")]
        );
        assert_eq!(
            homes_to_hide_in(&lookup, None),
            vec![PathBuf::from("/srv/svc")]
        );
        assert_eq!(
            homes_to_hide_in(&lookup, Some(Path::new("relative"))),
            vec![PathBuf::from("/srv/svc")]
        );
        let none = env_of(&[]);
        let none_lookup = |key: &str| none.get(key).cloned();
        assert_eq!(
            homes_to_hide_in(&none_lookup, Some(Path::new("/home/acct"))),
            vec![PathBuf::from("/home/acct")]
        );
        // Two spellings of one directory through a link count once.
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("real");
        std::fs::create_dir(&real).expect("real home");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("link");
        let linked = env_of(&[("HOME", link.to_str().expect("utf-8"))]);
        let linked_lookup = |key: &str| linked.get(key).cloned();
        assert_eq!(homes_to_hide_in(&linked_lookup, Some(&real)), vec![link]);
    }

    #[test]
    fn the_sensitive_set_covers_the_account_home_when_home_is_another_directory() {
        let env = env_of(&[
            ("HOME", "/srv/svc"),
            ("XDG_STATE_HOME", "/srv/svc/state"),
            ("XDG_CONFIG_HOME", "/srv/svc/config"),
            ("XDG_DATA_HOME", "/srv/svc/data"),
        ]);
        let lookup = |key: &str| env.get(key).cloned();
        let set = agent_harbor_sensitive_paths_for_homes(
            StatePlatform::Linux,
            &lookup,
            Some(Path::new("/home/acct")),
        );
        for expected in [
            "/srv/svc/state/agent-harbor/state.db",
            "/srv/svc/config/agent-harbor/keys",
            "/home/acct/.local/state/agent-harbor/state.db",
            "/home/acct/.local/share/agent-harbor/daemon.sqlite",
            "/home/acct/.config/agent-harbor/keys",
            "/home/acct/.config/agent-harbor/credentials/vault",
        ] {
            assert!(
                set.contains(&PathBuf::from(expected)),
                "missing {expected}: {set:?}"
            );
        }
        // The same home, with its XDG directories in their default places,
        // adds nothing.
        let plain = env_of(&[("HOME", "/srv/svc")]);
        let plain_lookup = |key: &str| plain.get(key).cloned();
        let same = agent_harbor_sensitive_paths_for_homes(
            StatePlatform::Linux,
            &plain_lookup,
            Some(Path::new("/srv/svc")),
        );
        assert_eq!(
            same,
            agent_harbor_sensitive_paths_on_host(StatePlatform::Linux, &plain_lookup)
        );
        // With them elsewhere, the defaults under the account's own home are
        // covered as well: the home decides, not the XDG variables.
        let moved = agent_harbor_sensitive_paths_for_homes(
            StatePlatform::Linux,
            &lookup,
            Some(Path::new("/srv/svc")),
        );
        assert!(
            moved.contains(&PathBuf::from("/srv/svc/.config/agent-harbor/keys")),
            "{moved:?}"
        );
        let mac = agent_harbor_sensitive_paths_for_homes(
            StatePlatform::MacOs,
            &lookup,
            Some(Path::new("/Users/acct")),
        );
        assert!(mac.contains(&PathBuf::from(
            "/Users/acct/Library/Application Support/agent-harbor/daemon.sqlite"
        )));
    }

    /// The oracle is `/etc/passwd` itself, read here independently of the
    /// libc lookup; a host whose entry comes only from another database
    /// (LDAP, systemd-homed) has none there and checks nothing.
    #[cfg(unix)]
    #[test]
    fn account_home_is_the_password_database_home_of_the_effective_user() {
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() }.to_string();
        let Ok(passwd) = std::fs::read_to_string("/etc/passwd") else {
            return;
        };
        let Some(expected) = passwd
            .lines()
            .map(|line| line.split(':').collect::<Vec<_>>())
            .find(|fields| fields.len() >= 7 && fields[2] == uid)
            .map(|fields| PathBuf::from(fields[5]))
        else {
            return;
        };
        assert_eq!(account_home(), Some(expected));
    }

    /// "No entry" is an answer, a failed lookup is not.
    #[cfg(unix)]
    #[test]
    fn a_failed_account_lookup_is_not_an_account_without_an_entry() {
        let home = || Some(PathBuf::from("/home/acct"));
        assert_eq!(account_home_answer(0, home()).expect("found"), home());
        let relative = Some(PathBuf::from("relative"));
        for (ret, found) in [
            (0, None),
            (0, relative),
            (libc::ENOENT, None),
            (libc::ESRCH, None),
        ] {
            assert_eq!(account_home_answer(ret, found).expect("no entry"), None);
        }
        for error in [libc::EIO, libc::EMFILE, libc::ENOMEM, libc::ERANGE] {
            let said = account_home_answer(error, None).expect_err("a failed lookup");
            assert_eq!(said.raw_os_error(), Some(error));
        }
    }

    /// The host's own database says "no entry" for a user number that no
    /// host hands out, and does not fail.
    #[cfg(unix)]
    #[test]
    fn a_user_number_without_an_account_entry_has_no_home() {
        assert_eq!(look_up_home_of(3_000_000_019).expect("no entry"), None);
    }

    /// A process whose lookup failed while it planned starts no sandbox, even
    /// when the next lookup succeeds. One that found the home keeps it, and an
    /// account without an entry is refused nothing.
    #[test]
    fn a_plan_made_without_the_account_home_refuses_the_launch() {
        let new = || AccountHomeLookup {
            known: std::sync::OnceLock::new(),
            failed: std::sync::atomic::AtomicBool::new(false),
        };
        let home = || Some(PathBuf::from("/home/acct"));
        let fails = || Err(std::io::Error::other("planted"));

        let planned_without = new();
        assert_eq!(planned_without.for_a_plan(fails), None);
        assert!(planned_without.for_a_launch(|| Ok(home())).is_err());

        let known = new();
        assert_eq!(known.for_a_plan(|| Ok(home())), home());
        assert_eq!(known.for_a_plan(fails), home());
        assert_eq!(known.for_a_launch(fails).expect("known"), home());

        let no_entry = new();
        assert_eq!(no_entry.for_a_plan(|| Ok(None)), None);
        assert_eq!(no_entry.for_a_launch(|| Ok(None)).expect("no entry"), None);
        assert!(no_entry.for_a_launch(fails).is_err());
        assert_eq!(no_entry.for_a_launch(|| Ok(None)).expect("no entry"), None);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_hide_entry_follows_links_within_the_limits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let home = root.join("home");
        let workspace = root.join("ws");
        let real = root.join("real-ssh");
        for d in [&home, &workspace, &real] {
            std::fs::create_dir_all(d).expect("dir");
        }
        let keep = vec![home.clone(), workspace.clone()];
        let link = |name: &str, target: &Path| {
            let path = home.join(name);
            std::os::unix::fs::symlink(target, &path).expect("link");
            path
        };

        assert_eq!(
            resolve_hide_entry(&home.join("absent"), &keep),
            HideEntry::Absent
        );
        assert_eq!(
            resolve_hide_entry(&real, &keep),
            HideEntry::Plain(real.clone())
        );
        let ssh = link(".ssh", &real);
        assert_eq!(
            resolve_hide_entry(&ssh, &keep),
            HideEntry::Target {
                path: ssh.clone(),
                target: real.clone()
            }
        );
        let dangling = link(".gnupg", &root.join("missing"));
        assert_eq!(
            resolve_hide_entry(&dangling, &keep),
            HideEntry::Dangling(dangling.clone())
        );
        let looping = home.join(".kube");
        std::os::unix::fs::symlink(&looping, &looping).expect("loop");
        assert_eq!(
            resolve_hide_entry(&looping, &keep),
            HideEntry::Dangling(looping.clone())
        );
        for (name, target) in [
            (".aws", workspace.clone()),
            (".docker", home.clone()),
            (".azure", root.clone()),
            (".config-gcloud", PathBuf::from("/etc")),
        ] {
            let path = link(name, &target);
            match resolve_hide_entry(&path, &keep) {
                HideEntry::Refused(message) => {
                    assert!(message.contains(name), "{message}");
                }
                other => panic!(
                    "{name} -> {}: expected a refusal, got {other:?}",
                    target.display()
                ),
            }
        }
        // A world-readable target outside the store is covered: it is judged
        // by where it lies, never by its mode.
        let public = root.join("public-credentials");
        std::fs::write(&public, b"stand-in").expect("file");
        std::fs::set_permissions(&public, std::os::unix::fs::PermissionsExt::from_mode(0o644))
            .expect("chmod");
        let path = link(".netrc", &public);
        assert_eq!(
            resolve_hide_entry(&path, &keep),
            HideEntry::Target {
                path: path.clone(),
                target: public.clone()
            },
            "a world-readable target outside the store is hidden"
        );
        // A store path, found without listing the store.
        if let Some(store) = std::fs::canonicalize("/bin/sh")
            .ok()
            .filter(|target| target.starts_with("/nix/store/"))
        {
            let path = link(".npmrc", &store);
            assert!(
                matches!(
                    resolve_hide_entry(&path, &keep),
                    HideEntry::WorldReadable { .. }
                ),
                "a store target is left in view"
            );
        }
    }

    /// A second name, through a link, of a hidden place that holds a grant:
    /// accepted only when the set hides the place by its own path too.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_hidden_place_with_a_grant_needs_the_places_own_entry() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical");
        let home = root.join("home");
        let homes = root.join("state/agents");
        let own = homes.join("own");
        for d in [&home, &own] {
            std::fs::create_dir_all(d).expect("dir");
        }
        let link = root.join("link");
        std::os::unix::fs::symlink(root.join("state"), &link).expect("link");
        let linked = link.join("agents");
        let keep = [home.clone()];
        let resolve = |grants: &[&PathBuf], set: &[&PathBuf]| {
            let grants: Vec<PathBuf> = grants.iter().copied().cloned().collect();
            let set: Vec<PathBuf> = set.iter().copied().cloned().collect();
            resolve_hide_entry_in_set(&linked, &keep, &grants, &set)
        };

        assert_eq!(
            resolve(&[&own], &[&homes, &linked]),
            HideEntry::OwnEntry {
                path: linked.clone(),
                target: homes.clone()
            }
        );
        let by_link = link.join("agents/own");
        let state = root.join("state");
        for (case, grants, set) in [
            ("no entry of its own", vec![&own], vec![&linked]),
            (
                "only the folder around it",
                vec![&own],
                vec![&state, &linked],
            ),
            (
                "the grant is the place",
                vec![&own, &homes],
                vec![&homes, &linked],
            ),
            (
                "a grant named by a link",
                vec![&own, &by_link],
                vec![&homes, &linked],
            ),
        ] {
            let entry = resolve(&grants, &set);
            assert!(
                matches!(entry, HideEntry::Refused(_)),
                "{case}: expected a refusal, got {entry:?}"
            );
        }
        // Without a grant in it, the place is covered through the link.
        assert_eq!(
            resolve(&[&home], &[&linked]),
            HideEntry::Target {
                path: linked.clone(),
                target: homes.clone()
            }
        );
        // An entry of its own never lifts the refusal of a directory that
        // every session needs.
        let to_root = root.join("to-root");
        std::os::unix::fs::symlink(&root, &to_root).expect("link");
        assert!(matches!(
            resolve_hide_entry_in_set(&to_root, &keep, &[], &[root.clone(), to_root.clone()]),
            HideEntry::Refused(_)
        ));
    }
}
