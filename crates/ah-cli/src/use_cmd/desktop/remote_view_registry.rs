// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-id-keyed remote-view surface registry.
//!
//! This is the remote-view analogue of `login_surface_registry`, and it is
//! deliberately the *same* shape: a registry keyed by the owning entity's id,
//! with one file per key, a lifetime bounded by that entity, and no globally
//! reachable "the" session.
//!
//! # Why it is keyed, and why not globally
//!
//! `specs/Interactive-Login-Requests.md` §"Guarantees That Fix Current Bugs"
//! #2/#3 retired the single global `ah-remote-view-state.json` and the ad-hoc,
//! globally reachable remote-view session in favour of a surface that is
//! *created, scoped, authorized and torn down through its owner*. For an
//! interactive login, the owner is the `LoginRequest` and the key is the
//! request id. For `ah desktop`, the owner is the desktop session from M1.a1's
//! `DesktopSession` contract and the key is its **`sessionId`**.
//!
//! The guarantee being preserved is that there is never one ambient surface
//! that any caller can start, inspect or stop without naming whose it is. Two
//! concurrent desktop sessions own two independent entries; stopping one is
//! defined to touch exactly one entry's processes. That property is asserted
//! directly in this module's tests, and
//! `crates/ah-cli/tests/login_request_m6.rs` independently forbids the removed
//! global shape from returning.
//!
//! # On-disk shape
//!
//! One `remote-view-<session_id>.json` per session under
//! [`registry_dir`]. Writes go through the same symlink-refusing,
//! atomic-rename, `0600` discipline as the login surface registry, so a local
//! attacker cannot redirect an entry to attacker-controlled JSON. The
//! `session_id` is validated as a single path segment, so a caller-supplied id
//! can never escape the registry directory.
//!
//! One other file shares that directory and is not an entry: the machine-wide
//! RustDesk host claim (see [`rustdesk_host_claim`](super::rustdesk_host_claim))
//! and its reclaim lock. They live here because the claim's scope must be
//! exactly this registry's scope — the claim's liveness rule is answered from
//! these entries. Nothing in this module treats them as entries: the scan
//! matches on the `remote-view-…json` name shape.
//!
//! The entry type lives here rather than in `ah-domain-types` on purpose: the
//! provider-neutral remote-view vocabulary
//! (`RemoteViewConfig`/`RemoteViewStatus`/`RemoteViewProvider`) is already
//! session-agnostic and is shared with other crates, and this registry is an
//! `ah-cli`-local composition of it. Keying a surface by session required **no**
//! change to that cross-platform contract.

use ah_domain_types::remote_view::{RemoteViewConfig, RemoteViewProvider, RemoteViewStatus};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

/// Overrides the registry directory. Tests and concurrent CLI processes point
/// this at a private directory.
pub(crate) const REGISTRY_DIR_ENV: &str = "AH_DESKTOP_REMOTE_VIEW_REGISTRY_DIR";

const ENTRY_PREFIX: &str = "remote-view-";
const ENTRY_SUFFIX: &str = ".json";

/// The persisted per-session remote-view surface entry.
///
/// One of these exists per desktop session with a running remote-view host. It
/// is written when the surface starts and removed when it is torn down; there
/// is no clock-based expiry, exactly as in the login-request surface registry.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSurfaceEntry {
    /// The owning desktop session id — the registry key.
    pub session_id: String,
    /// Which provider implementation owns the host processes.
    pub provider: RemoteViewProvider,
    /// The provider config the host was started with.
    pub config: RemoteViewConfig,
    /// The last-known provider status.
    pub status: RemoteViewStatus,
    /// Detached host PIDs owned by this session's surface. These are signalled
    /// on teardown — and only these, so one session's teardown can never reach
    /// another session's host.
    #[serde(default)]
    pub pids: Vec<u32>,
    /// The address a viewer must dial to reach this surface — for RustDesk, the
    /// id its host registered with the rendezvous server.
    ///
    /// Serialized even when absent (as `null`) on purpose: a surface whose
    /// address is unknown is a surface nobody can connect to, and omitting the
    /// key would make that indistinguishable from an older entry. `None` means
    /// the provider does not expose one or the probe failed — the host may
    /// still be running, so it is not by itself a reason to tear the entry
    /// down.
    #[serde(default)]
    pub dialable_id: Option<String>,
}

impl SessionSurfaceEntry {
    /// Whether any of this entry's host PIDs still refers to a live process.
    /// An entry whose hosts are all gone is stale: the surface is not usable
    /// even though the file survives.
    pub fn is_live(&self) -> bool {
        self.pids.iter().any(|&pid| super::rustdesk_provider::pid_alive(pid))
    }
}

/// Directory holding the per-session surface entries.
pub(crate) fn registry_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(REGISTRY_DIR_ENV) {
        return PathBuf::from(dir);
    }
    std::env::temp_dir().join("ah-desktop-remote-views")
}

/// The on-disk path for a session's surface entry. Rejects a `session_id`
/// containing path separators, NUL, or `.`/`..`, so a caller-supplied id can
/// never escape the registry directory.
pub(crate) fn entry_path(session_id: &str) -> Result<PathBuf> {
    if session_id.is_empty()
        || session_id == "."
        || session_id == ".."
        || session_id
            .chars()
            .any(|c| c == '/' || c == '\\' || c == std::path::MAIN_SEPARATOR || c == '\0')
    {
        anyhow::bail!("invalid desktop session id for the remote-view registry: {session_id:?}");
    }
    Ok(registry_dir().join(format!("{ENTRY_PREFIX}{session_id}{ENTRY_SUFFIX}")))
}

/// Persist the surface entry for a session whose remote-view host has started.
pub(crate) fn register(entry: &SessionSurfaceEntry) -> Result<()> {
    let path = entry_path(&entry.session_id)?;
    ensure_registry_dir(&registry_dir())?;
    let contents = serde_json::to_string_pretty(entry)
        .context("failed to serialize the remote-view surface entry")?;
    write_entry_file(&path, &contents)
}

/// Load a session's surface entry, or `None` when that session has no surface.
/// Refuses to read through a symlink (parity with the writer).
pub(crate) fn load(session_id: &str) -> Result<Option<SessionSurfaceEntry>> {
    Ok(read_entry_file(&entry_path(session_id)?))
}

/// A registry file that is shaped like an entry but could not be read as one —
/// truncated, corrupted, or replaced by something this module refuses to read
/// through, such as a symlink.
///
/// The `session_id` comes from the *file name*, which stays legible however
/// mangled the contents are. That matters: it is what lets a caller tell "an
/// entry I cannot parse that belongs to somebody else" from "an entry I cannot
/// parse that is my own".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnreadableEntry {
    pub session_id: String,
    pub path: PathBuf,
}

/// Everything the registry directory holds: the entries that parsed, and the
/// ones that did not.
///
/// The split is deliberately forced on callers rather than swallowed here,
/// because the two consumers need *opposite* answers for an unreadable entry —
/// see [`list`] and [`scan`]'s users.
#[derive(Debug, Default)]
pub(crate) struct RegistryScan {
    pub entries: Vec<SessionSurfaceEntry>,
    pub unreadable: Vec<UnreadableEntry>,
}

/// Every registry file, parsed or not.
///
/// Callers that must **fail closed** on doubt use this: refusing to start a
/// second RustDesk host because of an entry that might belong to a live
/// session costs nothing but an error message, while ignoring it can destroy
/// that session's remote view.
pub(crate) fn scan() -> RegistryScan {
    let Ok(read) = std::fs::read_dir(registry_dir()) else {
        return RegistryScan::default();
    };
    let mut scan = RegistryScan::default();
    for item in read.flatten() {
        let name = item.file_name();
        let name = name.to_string_lossy();
        let Some(session_id) = session_id_from_entry_file_name(&name) else {
            continue;
        };
        match read_entry_file(&item.path()) {
            Some(entry) => scan.entries.push(entry),
            None => scan.unreadable.push(UnreadableEntry {
                session_id,
                path: item.path(),
            }),
        }
    }
    scan
}

/// Every currently-registered surface entry, one per session, **skipping** any
/// file that could not be parsed.
///
/// Callers that must **fail open** on doubt use this. The reaper is the one:
/// it terminates processes, so an entry it cannot understand must not be acted
/// on — on doubt, kill nothing. That is the opposite of the start guard's
/// correct behaviour, and both are right for their own purpose, which is why
/// the two live behind two different functions instead of one with a flag.
pub(crate) fn list() -> Vec<SessionSurfaceEntry> {
    scan().entries
}

/// The session id encoded in a registry file name, or `None` when the file is
/// not a registry entry at all (the claim file and its lock share the
/// directory).
fn session_id_from_entry_file_name(name: &str) -> Option<String> {
    let rest = name.strip_prefix(ENTRY_PREFIX)?;
    let session_id = rest.strip_suffix(ENTRY_SUFFIX)?;
    if session_id.is_empty() {
        return None;
    }
    Some(session_id.to_string())
}

/// What the registry can say about one session's surface.
///
/// Four states rather than a boolean because the fourth — "there is a file
/// here and it cannot be read" — is the one a fail-closed caller must not
/// collapse into "no surface".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SurfaceLiveness {
    /// No entry for this session.
    Absent,
    /// An entry exists but could not be parsed, so its hosts cannot be
    /// probed — the state in which nothing can be proven either way.
    Unreadable,
    /// An entry exists and none of its host PIDs is alive.
    Dead,
    /// An entry exists and at least one host PID is alive.
    Live,
}

/// Probe one session's surface. See [`SurfaceLiveness`].
pub(crate) fn surface_liveness(session_id: &str) -> SurfaceLiveness {
    let Ok(path) = entry_path(session_id) else {
        return SurfaceLiveness::Absent;
    };
    match read_entry_file(&path) {
        Some(entry) if entry.is_live() => SurfaceLiveness::Live,
        Some(_) => SurfaceLiveness::Dead,
        // `read_entry_file` returns `None` both for "not there" and for
        // "there but unreadable"; only the second is a doubt.
        None => match std::fs::symlink_metadata(&path) {
            Ok(_) => SurfaceLiveness::Unreadable,
            Err(_) => SurfaceLiveness::Absent,
        },
    }
}

/// Tear down one session's surface: terminate exactly that session's host PIDs
/// and remove exactly that session's entry. Idempotent — a missing entry is a
/// no-op returning `false`.
///
/// The scoping is the point: the PIDs signalled come from the named session's
/// own entry, so a teardown can never reach a sibling session's host.
///
/// This is also where the machine-wide RustDesk claim is released. Every path
/// that ends a session's surface — the `stop` verb, `session kill`, the
/// lifecycle host's exit, the Linux `Drop`, the orphan sweep — already funnels
/// through here, so releasing the claim at this one point is what makes "the
/// claim never outlives the surface" a property of the code rather than of a
/// list of call sites someone has to keep complete. Only a claim naming *this*
/// session is released; see
/// [`rustdesk_host_claim`](super::rustdesk_host_claim).
pub(crate) fn teardown(session_id: &str) -> Result<bool> {
    let path = entry_path(session_id)?;
    let existed = match read_entry_file(&path) {
        Some(entry) => {
            terminate_pids(&entry.pids);
            true
        }
        None => path.exists(),
    };
    // Released after the hosts are signalled and the entry is gone, so the
    // machine is only handed on once this session has genuinely let go of it.
    let release_claim = || super::rustdesk_host_claim::release_if_owned(session_id);
    match std::fs::remove_file(&path) {
        Ok(()) => {
            release_claim();
            Ok(existed)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            release_claim();
            Ok(existed)
        }
        Err(err) => Err(err).with_context(|| {
            format!(
                "failed to remove the remote-view surface entry {}",
                path.display()
            )
        }),
    }
}

// ---------------------------------------------------------------------------
// Internals
// ---------------------------------------------------------------------------

pub(crate) fn ensure_registry_dir(dir: &Path) -> Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(dir) {
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            anyhow::bail!(
                "the remote-view registry path must be a real directory: {}",
                dir.display()
            );
        }
        return Ok(());
    }
    std::fs::create_dir_all(dir).with_context(|| {
        format!(
            "failed to create the remote-view registry dir {}",
            dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn read_entry_file(path: &Path) -> Option<SessionSurfaceEntry> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn write_entry_file(path: &Path, contents: &str) -> Result<()> {
    if let Ok(metadata) = std::fs::symlink_metadata(path) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            anyhow::bail!(
                "the remote-view surface entry path must be a regular file: {}",
                path.display()
            );
        }
    }
    let parent = path
        .parent()
        .context("the remote-view surface entry path must have a parent directory")?;
    let parent_metadata = std::fs::symlink_metadata(parent)
        .with_context(|| format!("failed to inspect the registry dir {}", parent.display()))?;
    if parent_metadata.file_type().is_symlink() || !parent_metadata.is_dir() {
        anyhow::bail!("the remote-view registry parent must be a real directory");
    }

    let mut temp = NamedTempFile::new_in(parent)
        .context("failed to create a temp file for the remote-view surface entry")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        temp.as_file().set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    use std::io::Write;
    temp.write_all(contents.as_bytes())?;
    temp.flush()?;
    temp.persist(path).map_err(|error| error.error).with_context(|| {
        format!(
            "failed to persist the remote-view surface entry {}",
            path.display()
        )
    })?;
    Ok(())
}

/// Terminate detached host PIDs (SIGTERM, then SIGKILL) that this process does
/// not own as children. Sentinel PIDs (`<= 1`) are skipped so we never signal
/// init or a whole process group.
///
/// It only signals, never waits: a host this process started is owned by the
/// reaper its provider's handle was handed to, and a `waitpid` here would race
/// it; a host another process started is reaped by that process, or by `init`
/// (`specs/Auto-Daemonization.md` § "Reaping what a long-lived process
/// spawns").
#[cfg(unix)]
pub(crate) fn terminate_pids(pids: &[u32]) {
    let targets: Vec<u32> = pids.iter().copied().filter(|&pid| pid > 1).collect();
    if targets.is_empty() {
        return;
    }
    for &pid in &targets {
        // SAFETY: SIGTERM to a specific, non-sentinel PID.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    std::thread::sleep(std::time::Duration::from_millis(300));
    for &pid in &targets {
        // SAFETY: signal 0 probes, SIGKILL escalates; both target one PID.
        unsafe {
            if libc::kill(pid as libc::pid_t, 0) == 0 {
                libc::kill(pid as libc::pid_t, libc::SIGKILL);
            }
        }
    }
}

#[cfg(not(unix))]
pub(crate) fn terminate_pids(_pids: &[u32]) {}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ah_domain_types::remote_view::RemoteViewConnectionState;

    /// Point [`REGISTRY_DIR_ENV`] at a per-test temp dir so parallel tests never
    /// share the registry directory.
    pub(crate) struct RegistryDirGuard {
        temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl RegistryDirGuard {
        pub(crate) fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create registry temp dir");
            let previous = std::env::var_os(REGISTRY_DIR_ENV);
            unsafe {
                std::env::set_var(REGISTRY_DIR_ENV, temp_dir.path());
            }
            Self { temp_dir, previous }
        }

        pub(crate) fn path(&self) -> &Path {
            self.temp_dir.path()
        }
    }

    impl Drop for RegistryDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(REGISTRY_DIR_ENV, value),
                    None => std::env::remove_var(REGISTRY_DIR_ENV),
                }
            }
        }
    }

    /// Write a long-lived fake remote-view host, standing in for `rustdesk`
    /// (which cannot exist on Darwin — see `rustdesk_provider`'s module docs).
    /// It is bounded at ~two minutes so a panicking test leaks a process that
    /// reaps itself rather than one that spins until reboot.
    #[cfg(unix)]
    pub(crate) fn write_fake_host(dir: &Path) -> PathBuf {
        let path = dir.join("fake-remote-view-host");
        // Answers `--get-id` the way the measured RustDesk 1.4.6 does — one
        // line on stdout, exit 0 — so a surface started through this fake
        // carries a dialable id, as a real one does. Any other argv is the
        // long-lived host.
        ah_test_process_tree::write_executable(
            &path,
            "#!/bin/sh\n\
             if [ \"$1\" = \"--get-id\" ]; then echo 199058877; exit 0; fi\n\
             i=0\nwhile [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done\n",
        )
        .expect("write the fake remote-view host");
        path
    }

    /// The same fake host as [`write_fake_host`], except that it dumps the
    /// environment it was actually launched with to `<dir>/host.env` before
    /// settling into its long-lived loop.
    ///
    /// This is the only unfakeable way to check what a caller told the host:
    /// the file is written by the child itself, from the child's own
    /// environment, after `exec`. A provider that merely *computed* the right
    /// variables and never applied them to the `Command` cannot produce it.
    /// Read it back with [`fake_host_env`].
    ///
    /// The `--get-id` probe returns before the dump so the file always
    /// describes the `--server` process, even though the provider deliberately
    /// runs the probe in the same environment.
    #[cfg(unix)]
    pub(crate) fn write_env_recording_fake_host(dir: &Path) -> PathBuf {
        let path = dir.join("env-recording-remote-view-host");
        ah_test_process_tree::write_executable(
            &path,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = \"--get-id\" ]; then echo 199058877; exit 0; fi\n\
                 env > {env}.part && mv {env}.part {env}\n\
                 i=0\nwhile [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done\n",
                env = dir.join("host.env").display(),
            ),
        )
        .expect("write the env-recording remote-view host");
        path
    }

    /// The environment [`write_env_recording_fake_host`]'s child recorded,
    /// waiting for it: the host is spawned detached and writes the file after
    /// `exec`, so it is not there the instant `start` returns.
    ///
    /// Two details are load-bearing, both learned from the sibling helper in
    /// `rustdesk_provider.rs`. The dump is published by `mv` from a `.part`
    /// file, because `env` writes ~58 KB through a fully buffered stdout and a
    /// reader accepting the first non-empty content otherwise observes a
    /// prefix -- which is exactly how that sibling failed on aarch64-darwin in
    /// run 44031075022. And the deadline is 30s, not the 2s this used to give:
    /// a 2s deadline is the documented cause of five failures of that same
    /// family on the same leg, where the tests take ~0.5s each locally. A
    /// longer deadline costs a responsive host nothing, since this returns as
    /// soon as the file is there.
    #[cfg(unix)]
    pub(crate) fn fake_host_env(dir: &Path) -> String {
        let path = dir.join("host.env");
        for _ in 0..1500 {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if !text.is_empty() {
                    return text;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!(
            "the fake remote-view host never recorded its environment at {}",
            path.display()
        );
    }

    /// Points desktop *session metadata* at a private directory for as long as
    /// it is held, so a test can plant a session's persisted `displayHandle`
    /// without touching the developer's real sessions — and so a session the
    /// test did not plant provably has no metadata at all.
    pub(crate) struct MetadataDirGuard {
        /// Held only for its `Drop`: the directory must outlive the guard's
        /// hold on the variable that points at it.
        _temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl MetadataDirGuard {
        pub(crate) const ENV: &'static str = "AH_DESKTOP_SESSION_METADATA_DIR";

        pub(crate) fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create session metadata temp dir");
            let previous = std::env::var_os(Self::ENV);
            unsafe { std::env::set_var(Self::ENV, temp_dir.path()) };
            Self {
                _temp_dir: temp_dir,
                previous,
            }
        }
    }

    impl Drop for MetadataDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(Self::ENV, value),
                    None => std::env::remove_var(Self::ENV),
                }
            }
        }
    }

    /// Points the local-X11 socket lookup at a private directory for as long as
    /// it is held, so a test decides for itself whether the display a session's
    /// handle names is there.
    ///
    /// Needed because `session::load_metadata` now suppresses a handle whose
    /// display is provably gone, and a test that plants `:98` without this
    /// would be asserting something about the developer's `/tmp/.X11-unix` —
    /// it would pass or fail depending on which X servers happen to be running
    /// on the machine, and could never make a *dead* display exist to be
    /// probed. Creating `X98` under the real root is not an option either: it
    /// is shared with every X client on the host.
    pub(crate) struct X11SocketDirGuard {
        temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl X11SocketDirGuard {
        pub(crate) const ENV: &'static str = "AH_DESKTOP_X11_SOCKET_DIR";

        pub(crate) fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create X11 socket temp dir");
            let previous = std::env::var_os(Self::ENV);
            unsafe { std::env::set_var(Self::ENV, temp_dir.path()) };
            Self { temp_dir, previous }
        }

        /// Make the socket a local display `:N` would be reached through, and
        /// hold it open: the liveness probe `connect`s, so a file alone is a
        /// *dead* display, not a live one.
        #[cfg(unix)]
        pub(crate) fn listen(&self, display_number: u32) -> std::os::unix::net::UnixListener {
            std::os::unix::net::UnixListener::bind(
                self.temp_dir.path().join(format!("X{display_number}")),
            )
            .expect("listen on the fake X display socket")
        }
    }

    impl Drop for X11SocketDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(Self::ENV, value),
                    None => std::env::remove_var(Self::ENV),
                }
            }
        }
    }

    /// Points the *desktop session* registry at a private directory for as long
    /// as it is held. Tests that need a session to exist (or provably not to)
    /// must not read the developer's real sessions.
    pub(crate) struct SessionsDirGuard {
        temp_dir: tempfile::TempDir,
        previous: Option<std::ffi::OsString>,
    }

    impl SessionsDirGuard {
        pub(crate) const ENV: &'static str = "AH_AUTOMATION_SESSIONS_DIR";

        pub(crate) fn new() -> Self {
            let temp_dir = tempfile::tempdir().expect("create sessions temp dir");
            let previous = std::env::var_os(Self::ENV);
            unsafe { std::env::set_var(Self::ENV, temp_dir.path()) };
            Self { temp_dir, previous }
        }

        #[allow(dead_code)]
        pub(crate) fn path(&self) -> &Path {
            self.temp_dir.path()
        }
    }

    impl Drop for SessionsDirGuard {
        fn drop(&mut self) {
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(Self::ENV, value),
                    None => std::env::remove_var(Self::ENV),
                }
            }
        }
    }

    /// Points the provider at a specific host binary for as long as it is held,
    /// restoring whatever was there before on drop.
    pub(crate) struct RustdeskBinGuard {
        previous: Option<std::ffi::OsString>,
    }

    impl RustdeskBinGuard {
        pub(crate) fn new(path: &Path) -> Self {
            let env = super::super::rustdesk_provider::RUSTDESK_BIN_ENV;
            let previous = std::env::var_os(env);
            unsafe { std::env::set_var(env, path) };
            Self { previous }
        }
    }

    impl Drop for RustdeskBinGuard {
        fn drop(&mut self) {
            let env = super::super::rustdesk_provider::RUSTDESK_BIN_ENV;
            unsafe {
                match &self.previous {
                    Some(value) => std::env::set_var(env, value),
                    None => std::env::remove_var(env),
                }
            }
        }
    }

    /// Whether a host *this* test process spawned and let go has exited and
    /// been reaped, waiting up to two seconds for it to.
    ///
    /// This never waits for the host itself: once `start_surface` lets a
    /// provider go, the reaper its handle was handed to owns the host's pid,
    /// and a `waitpid` here would race it (`specs/Auto-Daemonization.md` §
    /// "Reaping what a long-lived process spawns"). `kill(pid, 0)` still
    /// answers for an exited host that nothing reaped, which stays a zombie,
    /// so this also fails when the reaping does.
    #[cfg(unix)]
    pub(crate) fn child_exited(pid: u32) -> bool {
        for _ in 0..100 {
            if !super::super::rustdesk_provider::pid_alive(pid) {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        false
    }

    pub(crate) fn entry(session_id: &str, pids: Vec<u32>) -> SessionSurfaceEntry {
        SessionSurfaceEntry {
            session_id: session_id.to_string(),
            provider: RemoteViewProvider::Rustdesk,
            config: RemoteViewConfig {
                provider: RemoteViewProvider::Rustdesk,
                server_endpoint: "relay.example.com:21116".to_string(),
                host_id: format!("ah-{session_id}"),
                access_token: None,
                web_client_url: None,
            },
            status: RemoteViewStatus {
                provider: RemoteViewProvider::Rustdesk,
                state: RemoteViewConnectionState::Connected,
                viewer_count: 0,
                host_pid: pids.first().copied(),
            },
            pids,
            dialable_id: Some("199058877".to_string()),
        }
    }

    /// Concurrent desktop sessions each own an isolated entry keyed by session
    /// id, with no global collision — the session-scoped analogue of the login
    /// registry's per-request keying.
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn entries_are_keyed_by_session_id() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();

        register(&entry("session-a", vec![111])).unwrap();
        register(&entry("session-b", vec![222])).unwrap();

        let a = load("session-a").unwrap().expect("session-a entry");
        let b = load("session-b").unwrap().expect("session-b entry");
        assert_eq!(a.pids, vec![111]);
        assert_eq!(b.pids, vec![222]);
        assert_ne!(
            entry_path("session-a").unwrap(),
            entry_path("session-b").unwrap()
        );
        assert_eq!(list().len(), 2);
    }

    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn a_session_without_a_surface_has_no_entry() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        assert!(load("session-never-started").unwrap().is_none());
        assert!(list().is_empty());
    }

    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn teardown_removes_only_the_named_session_entry() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        register(&entry("session-a", vec![])).unwrap();
        register(&entry("session-b", vec![])).unwrap();

        assert!(teardown("session-a").unwrap());

        assert!(load("session-a").unwrap().is_none());
        assert!(load("session-b").unwrap().is_some());
        // Idempotent: tearing the same session down twice is a no-op.
        assert!(!teardown("session-a").unwrap());
    }

    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn a_session_id_cannot_escape_the_registry_directory() {
        let _env = crate::test_env::EnvSnapshot::take();
        let guard = RegistryDirGuard::new();
        for bad in ["..", ".", "", "../escape", "nested/id"] {
            assert!(
                entry_path(bad).is_err(),
                "session id {bad:?} must be rejected"
            );
        }
        let ok = entry_path("d-1234").unwrap();
        assert!(ok.starts_with(guard.path()));
    }

    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn an_entry_roundtrips_through_the_registry() {
        let _env = crate::test_env::EnvSnapshot::take();
        let _guard = RegistryDirGuard::new();
        let written = entry("session-roundtrip", vec![4242]);
        register(&written).unwrap();
        assert_eq!(load("session-roundtrip").unwrap().unwrap(), written);
    }

    /// A surface whose hosts are all sentinels is never reported live — the
    /// check that the old `host_pid = Some(0)` stub would have failed.
    #[test]
    #[serial_test::parallel(env)]
    fn a_sentinel_pid_never_counts_as_a_live_surface() {
        assert!(!entry("session-sentinel", vec![0]).is_live());
        assert!(!entry("session-sentinel", vec![1]).is_live());
        assert!(!entry("session-sentinel", vec![]).is_live());
        // A live host is probed only on Unix (`rustdesk_provider::pid_alive`,
        // which counts no process live elsewhere).
        #[cfg(unix)]
        assert!(entry("session-self", vec![std::process::id()]).is_live());
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env, desktop_remote_view_registry)]
    fn writing_an_entry_refuses_to_follow_a_symlink() {
        let _env = crate::test_env::EnvSnapshot::take();
        let guard = RegistryDirGuard::new();
        let target = guard.path().join("attacker-controlled.json");
        std::fs::write(&target, "{}").unwrap();
        let link = entry_path("session-symlink").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let err = register(&entry("session-symlink", vec![])).expect_err("must refuse the symlink");
        assert!(err.to_string().contains("regular file"), "{err}");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "{}");
    }
}
