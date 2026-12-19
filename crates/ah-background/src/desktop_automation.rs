// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Whether Agent Harbor's own desktop automation is driving this desktop.
//!
//! An `ah desktop` session in `current_user` mode
//! (`AH_DESKTOP_SESSION_BACKEND=local`, and every session on macOS;
//! specs/Computer-Use/Computer-Use.md § "Execution Modes") moves the
//! person's own pointer and types into the person's own windows, for a
//! sandboxed agent. Some of that input carries no mark of where it came from
//! (the wlroots virtual pointer and keyboard that `wlrctl` and `wtype` use, a
//! `uinput` device), so the confirm surface cannot tell its click on "Run
//! task" from the person's. The threat model of the ambient commit gate
//! (`ah_voice::ambient_commit`, "Untrusted, though unsandboxed") therefore
//! asks the device side to attest no input and no relayed activation as a
//! person's while such automation runs; [`crate::voice_confirm`] does that
//! with [`this_desktop`].
//!
//! The signal is the automation's own session registry
//! (specs/Automation-Session-Lifecycle.md § "On-disk discovery"): every
//! `ah desktop` session registers itself in
//! `ah_automation_sessions::registry_dir(EntityKind::Desktop)` while its
//! process lives, after writing its metadata
//! (`ah_domain_types::desktop_session::DesktopSession`, which names its
//! [`ExecutionMode`]). Every live registration counts as automation on
//! this desktop, whatever its metadata says: the metadata lives in a
//! temporary directory that a sandboxed agent may be able to write (a
//! sandbox profile with no private temporary directory), so a session that
//! claims to drive an isolated session of its own is not believed. The
//! metadata only labels the session in the note the person sees. What
//! cannot be read counts as automation: the check fails closed.

use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use ah_automation_sessions::{Entity, EntityKind, ProcessInfo, read_process_info, registry_dir};
use ah_domain_types::desktop_session::{DesktopSession, ExecutionMode};

/// What follows a session's id when its metadata claims an isolated
/// session: the claim is shown, never trusted.
pub(crate) const UNTRUSTED_ISOLATION_LABEL: &str = " (its metadata claims isolation; not trusted)";

/// What the registry says about desktop automation on this desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DesktopAutomation {
    /// No live session drives this desktop.
    Inactive,
    /// These sessions (their ids, or a description of a registration that
    /// could not be read) drive, or may drive, this desktop.
    Active(Vec<String>),
    /// The registry could not be read, so it is not known.
    Unknown(String),
}

/// The desktop automation of this desktop, from the live registry.
pub(crate) fn this_desktop() -> DesktopAutomation {
    match registry_dir(EntityKind::Desktop) {
        Ok(registry) => scan(&registry, &session_metadata_dir()),
        Err(err) => DesktopAutomation::Unknown(format!(
            "the automation session registry has no location: {err}"
        )),
    }
}

/// Where `ah desktop` keeps each session's metadata: the directory that
/// `crates/ah-cli/src/use_cmd/desktop/session.rs` (`metadata_dir`) writes,
/// `AH_DESKTOP_SESSION_METADATA_DIR` or the temporary directory's
/// `ah-desktop-session-metadata`. Keep the two in step. The metadata only
/// labels a session; it never exempts one.
fn session_metadata_dir() -> PathBuf {
    if let Some(path) = std::env::var_os("AH_DESKTOP_SESSION_METADATA_DIR") {
        return PathBuf::from(path);
    }
    std::env::temp_dir().join("ah-desktop-session-metadata")
}

/// Scan the desktop registry at `registry`, with session metadata in
/// `metadata`.
///
/// - No registry directory: no session ever registered, so none runs.
/// - A registration whose process has exited (its process id now names
///   another process, or none) does not count.
/// - A registration of a live process counts, whatever its metadata says:
///   metadata that names an isolated session
///   ([`ExecutionMode::IsolatedExecutorSession`]) only labels it, as a
///   sandboxed agent may have written it.
/// - A registration being written (`.<id>.tmp`), one that cannot be parsed,
///   one whose process cannot be inspected, and one without readable
///   metadata all count: this fails closed.
pub(crate) fn scan(registry: &Path, metadata: &Path) -> DesktopAutomation {
    let entries = match fs::read_dir(registry) {
        Ok(entries) => entries,
        Err(err) if err.kind() == ErrorKind::NotFound => return DesktopAutomation::Inactive,
        Err(err) => {
            return DesktopAutomation::Unknown(format!(
                "cannot read the automation session registry {}: {err}",
                registry.display()
            ));
        }
    };
    let mut active = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                return DesktopAutomation::Unknown(format!(
                    "cannot list the automation session registry {}: {err}",
                    registry.display()
                ));
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') && name.ends_with(".tmp") {
            // `Registry::register` writes `.<id>.tmp` and renames it into
            // place: a session that is registering now.
            active.push(format!("a session being registered ({name})"));
            continue;
        }
        if !name.ends_with(".json") {
            continue;
        }
        let entity = fs::read(entry.path())
            .ok()
            .and_then(|body| serde_json::from_slice::<Entity>(&body).ok());
        let Some(entity) = entity else {
            active.push(format!("an unreadable registration ({name})"));
            continue;
        };
        match process_matches(entity.pid, entity.pid_start_time) {
            Some(false) => continue,
            Some(true) => {}
            None => {
                active.push(format!("{} (its process cannot be inspected)", entity.id));
                continue;
            }
        }
        // No exemption: what the metadata claims is not trusted.
        if execution_mode(metadata, &entity.id) == Some(ExecutionMode::IsolatedExecutorSession) {
            active.push(format!("{}{UNTRUSTED_ISOLATION_LABEL}", entity.id));
        } else {
            active.push(entity.id);
        }
    }
    if active.is_empty() {
        DesktopAutomation::Inactive
    } else {
        DesktopAutomation::Active(active)
    }
}

/// Whether process `pid` is the one that registered (same start time):
/// `Some(false)` when it exited, `None` when it cannot be inspected.
fn process_matches(pid: u32, start_time: u64) -> Option<bool> {
    match read_process_info(pid) {
        Ok(Some(ProcessInfo {
            start_time: now, ..
        })) => Some(now == start_time),
        Ok(None) => Some(false),
        Err(_) => None,
    }
}

/// The execution mode the session's metadata records, if it can be read.
fn execution_mode(metadata: &Path, session_id: &str) -> Option<ExecutionMode> {
    // A session id is a file name in both directories; one that is not
    // (a separator, `..`) has no metadata here.
    if session_id.is_empty()
        || session_id.contains(['/', '\\'])
        || session_id == "."
        || session_id == ".."
    {
        return None;
    }
    let body = fs::read(metadata.join(format!("{session_id}.json"))).ok()?;
    let session: DesktopSession = serde_json::from_slice(&body).ok()?;
    Some(session.execution_mode)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::voice_confirm::tests::TestLog;
    use ah_domain_types::desktop_session::{DesktopSessionState, RemoteView, RemoteViewState};

    /// A registry and a metadata directory for one test.
    pub(crate) struct FakeRegistry {
        dir: tempfile::TempDir,
    }

    impl FakeRegistry {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().expect("a registry directory");
            fs::create_dir_all(dir.path().join("desktop-entities")).expect("registry");
            fs::create_dir_all(dir.path().join("metadata")).expect("metadata");
            Self { dir }
        }

        pub(crate) fn registry(&self) -> PathBuf {
            self.dir.path().join("desktop-entities")
        }

        pub(crate) fn metadata(&self) -> PathBuf {
            self.dir.path().join("metadata")
        }

        pub(crate) fn scan(&self) -> DesktopAutomation {
            scan(&self.registry(), &self.metadata())
        }

        /// Register session `id` for this test's own (live) process, with
        /// metadata in `mode` when given.
        pub(crate) fn register_live(&self, id: &str, mode: Option<ExecutionMode>) {
            let pid = std::process::id();
            let info = read_process_info(pid).expect("inspect this process").expect("alive");
            self.register(id, pid, info.start_time, mode);
        }

        pub(crate) fn register(
            &self,
            id: &str,
            pid: u32,
            pid_start_time: u64,
            mode: Option<ExecutionMode>,
        ) {
            let now = chrono::Utc::now();
            let entity = Entity {
                id: id.to_owned(),
                name: None,
                kind: EntityKind::Desktop,
                profile: "default".to_owned(),
                pid,
                started_at: now,
                pid_start_time,
                owner_pid: pid,
                owner_pid_start_time: pid_start_time,
                rpc_endpoint: None,
                idle_timeout_seconds: 0,
                last_active_at: now,
                schema_version: ah_automation_sessions::SCHEMA_VERSION,
            };
            let body = serde_json::to_vec(&entity).expect("serialise a registration");
            fs::write(self.registry().join(format!("{id}.json")), body).expect("register");
            if let Some(mode) = mode {
                let session = DesktopSession {
                    session_id: id.to_owned(),
                    host_id: "test-host".to_owned(),
                    execution_mode: mode,
                    owner_account: "test".to_owned(),
                    display_handle: "wayland-1".to_owned(),
                    accessibility_handle: "atspi".to_owned(),
                    appium_endpoint: "http://127.0.0.1:4723".to_owned(),
                    remote_view: RemoteView {
                        provider: "rustdesk".to_owned(),
                        state: RemoteViewState::Stopped,
                    },
                    artifacts_dir: "/tmp".to_owned(),
                    state: DesktopSessionState::Ready,
                    platform_account: None,
                    platform_bindings: Vec::new(),
                    fingerprint: None,
                };
                let body = serde_json::to_vec(&session).expect("serialise metadata");
                fs::write(self.metadata().join(format!("{id}.json")), body).expect("metadata");
            }
        }
    }

    /// Every live session counts as automation on this desktop: a
    /// `current_user` one, one without metadata, and one whose metadata
    /// claims an isolated session (labelled as such, still counted); a
    /// registration whose process exited does not; no registry means none.
    /// Falsifying mutations: re-add the isolated exemption (`continue` on
    /// `IsolatedExecutorSession`: `isolated_only` is then `Inactive`), skip
    /// registrations without metadata (`continue` when `execution_mode` is
    /// `None`), count a dead process as live (drop the
    /// `Some(false) => continue` arm), or return `Unknown` for a missing
    /// registry directory.
    #[test]
    fn a_live_current_user_session_is_automation_on_this_desktop() {
        let mut log = TestLog::new("a_live_current_user_session_is_automation_on_this_desktop");
        let registry = FakeRegistry::new();
        let empty = registry.scan();
        registry.register_live("isolated", Some(ExecutionMode::IsolatedExecutorSession));
        let isolated_only = registry.scan();
        // A process that has exited (this test binary listing its tests,
        // waited for), then this process with another start time: both
        // registrations are stale.
        let mut child = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .arg("--list")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start a short-lived process");
        let gone = child.id();
        child.wait().expect("the short-lived process exits");
        registry.register("gone", gone, 1, Some(ExecutionMode::CurrentUser));
        let pid = std::process::id();
        let started = read_process_info(pid).expect("inspect").expect("alive").start_time;
        registry.register(
            "reused",
            pid,
            started.wrapping_add(1),
            Some(ExecutionMode::CurrentUser),
        );
        let with_exited = registry.scan();
        registry.register_live("local", Some(ExecutionMode::CurrentUser));
        registry.register_live("no-metadata", None);
        let with_local = registry.scan();
        let missing = scan(&registry.dir.path().join("absent"), &registry.metadata());
        log.write(format!(
            "empty={empty:?} isolated_only={isolated_only:?} with_exited={with_exited:?} \
             with_local={with_local:?} missing={missing:?}"
        ));

        let isolated = format!("isolated{UNTRUSTED_ISOLATION_LABEL}");
        let isolated = isolated.as_str();
        assert_eq!(empty, DesktopAutomation::Inactive);
        assert_eq!(
            isolated_only,
            DesktopAutomation::Active(vec![isolated.to_owned()])
        );
        assert_eq!(
            with_exited,
            DesktopAutomation::Active(vec![isolated.to_owned()])
        );
        let DesktopAutomation::Active(mut ids) = with_local else {
            panic!("expected automation, got {with_local:?}");
        };
        ids.sort();
        assert_eq!(ids, [isolated, "local", "no-metadata"]);
        assert_eq!(missing, DesktopAutomation::Inactive);
    }

    /// What cannot be read counts as automation: a registration being
    /// written and an unparseable one make the desktop `Active`, and a
    /// registry that is not a directory makes it `Unknown`.
    /// Falsifying mutations: `continue` past an unparseable registration or
    /// a `.tmp` file (as `Registry::list` does), or return `Inactive` when
    /// the registry cannot be read.
    #[test]
    fn what_cannot_be_read_counts_as_automation() {
        let mut log = TestLog::new("what_cannot_be_read_counts_as_automation");
        let registry = FakeRegistry::new();
        fs::write(registry.registry().join(".pending.tmp"), b"{").expect("write-ahead file");
        let registering = registry.scan();
        fs::remove_file(registry.registry().join(".pending.tmp")).expect("remove");
        fs::write(registry.registry().join("broken.json"), b"not json").expect("broken");
        let broken = registry.scan();
        let not_a_dir = registry.registry().join("broken.json");
        let unreadable = scan(&not_a_dir, &registry.metadata());
        log.write(format!(
            "registering={registering:?} broken={broken:?} unreadable={unreadable:?}"
        ));
        assert!(matches!(registering, DesktopAutomation::Active(_)));
        assert!(matches!(broken, DesktopAutomation::Active(_)));
        assert!(matches!(unreadable, DesktopAutomation::Unknown(_)));
    }
}
