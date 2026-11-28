// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adopting the sessions a previous daemon left running
//! (`specs/Auto-Daemonization.md` § Foreground reconnection (daemon restart)).
//!
//! A daemon that starts cannot tell a session whose recorder died with its
//! predecessor from one whose recorder is alive and about to reconnect. Its
//! start therefore marks `interrupted` (a lost execution nobody decided,
//! `specs/Session-Activity-States.md` § A stop or a lost execution does not
//! end a session) what no recorder claims within a grace period, and marks
//! that interruption as its own: the `interrupted` status event is preceded by
//! an orchestration event of kind [`STARTUP_RECONCILIATION_KIND`]. A recorder that
//! reconnects later finds that mark as its session's latest word and the
//! daemon adopts the session again: it records `running` and clears the row's
//! end. A session that ended any other way — its own terminal status, its
//! agent's exit (`ExitStatus` / `PtyExit`), the disconnect marker after a live
//! recorder left — carries no such mark and is never revived.
//!
//! Recordings written before the mark existed read as ended by their
//! `stopped`, as before. Recordings a daemon before NI-OD5 marked carry a
//! `stopped` after the mark, and stay adoptable.

use std::collections::HashSet;
use std::path::Path;

use ah_recorder::AhrReader;
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_SESSION_INFO};
use ah_rest_api_contract::{SessionEvent, SessionLogEvent, SessionStatus};
use ah_rest_server::ahr_events::{events_ahr_path, is_safe_session_id_component};
use anyhow::{Context, Result};

/// The orchestration event kind that marks an `interrupted` (before NI-OD5:
/// a `stopped`) written by a daemon's startup reconciliation, not by the
/// session. The kind's name is kept: recordings already carry it, and a
/// recorder reconnecting to a newer daemon must still be adopted.
pub const STARTUP_RECONCILIATION_KIND: &str = "daemon_restart_stopped";

/// The mark written just before the startup reconciliation's `stopped`.
pub fn startup_reconciliation_mark(timestamp_ms: u64) -> SessionEvent {
    SessionEvent::orchestration(
        STARTUP_RECONCILIATION_KIND.to_string(),
        None,
        Some(
            "no recorder reconnected after the daemon restarted; interrupted until one does"
                .to_string(),
        ),
        None,
        timestamp_ms,
    )
}

/// The log lines the aggregator records for an agent's exit
/// (`RecordingAggregator::dispatch`: `ExitStatus`, `PtyExit`).
const EXIT_LOG_PREFIXES: &[&[u8]] = &[b"[exit] status=", b"[pty:exit] code="];

/// What a session's recording says about how it stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecordedLifecycle {
    /// The latest status event's status.
    pub latest_status: Option<SessionStatus>,
    /// When the latest status is a `stopped` the startup reconciliation wrote:
    /// the time of that stop, in milliseconds.
    pub stopped_by_startup_reconciliation_at: Option<u64>,
    /// The agent's exit is recorded after the latest status event.
    pub exited: bool,
}

impl RecordedLifecycle {
    /// Fold one event of the recording, in recording order.
    pub fn observe(&mut self, event: &SessionEvent, pending_mark: &mut Option<u64>) {
        match event {
            SessionEvent::Orchestration(event)
                if event.kind.as_slice() == STARTUP_RECONCILIATION_KIND.as_bytes() =>
            {
                *pending_mark = Some(event.timestamp);
            }
            SessionEvent::Status(status) => {
                // The reconciliation writes `interrupted` (NI-OD5); a daemon
                // before that decision wrote `stopped` after the same mark.
                self.stopped_by_startup_reconciliation_at = pending_mark.take().filter(|_| {
                    matches!(
                        status.status,
                        SessionStatus::Interrupted | SessionStatus::Stopped
                    )
                });
                self.latest_status = Some(status.status.clone());
                self.exited = false;
            }
            SessionEvent::Log(SessionLogEvent { message, .. }) if is_exit_log(message) => {
                self.exited = true;
            }
            _ => {}
        }
    }

    /// Fold one agent-event record of the recording, in recording order:
    /// `tag` is its `event_kind_tag`, `payload` its JSON. Only status,
    /// orchestration and exit-log records are decoded: tool output, however
    /// large, is skipped.
    pub fn observe_record(&mut self, tag: u8, payload: &[u8], pending_mark: &mut Option<u64>) {
        let decode = tag == EVENT_TAG_SESSION_INFO
            || (tag == EVENT_TAG_AGENT_MESSAGE
                && EXIT_LOG_PREFIXES.iter().any(|prefix| contains(payload, prefix)));
        if decode {
            if let Ok(event) = serde_json::from_slice::<SessionEvent>(payload) {
                self.observe(&event, pending_mark);
            }
        }
    }

    /// The lifecycle `events` describe.
    pub fn from_events<'a>(events: impl IntoIterator<Item = &'a SessionEvent>) -> Self {
        let mut lifecycle = Self::default();
        let mut pending = None;
        for event in events {
            lifecycle.observe(event, &mut pending);
        }
        lifecycle
    }

    /// Read it from a session's `events.ahr`. Only status, orchestration and
    /// exit-log records are decoded: tool output, however large, is skipped.
    pub fn read(events_ahr: &Path) -> Result<Self> {
        let mut lifecycle = Self::default();
        if !events_ahr.exists() {
            return Ok(lifecycle);
        }
        let mut reader = AhrReader::new(events_ahr)
            .with_context(|| format!("opening {}", events_ahr.display()))?;
        let mut pending = None;
        reader
            .visit_agent_event_records(|_ts, _idx, tag, payload| {
                lifecycle.observe_record(tag, payload, &mut pending);
                Ok(())
            })
            .with_context(|| format!("reading {}", events_ahr.display()))?;
        Ok(lifecycle)
    }

    /// The session's recorder may still be alive: it neither ended nor exited.
    /// The startup reconciliation decides such a session after its grace.
    pub fn awaits_its_recorder(&self) -> bool {
        self.latest_status.as_ref().is_some_and(|status| !status.is_terminal()) && !self.exited
    }

    /// Only a startup reconciliation stopped the session: a recorder that
    /// reconnects makes it running again.
    pub fn adoptable(&self) -> bool {
        self.stopped_by_startup_reconciliation_at.is_some()
    }
}

fn is_exit_log(message: &[u8]) -> bool {
    EXIT_LOG_PREFIXES.iter().any(|prefix| message.starts_with(prefix))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// Whether the recording of `session_id` under `recordings_dir` awaits its
/// recorder ([`RecordedLifecycle::awaits_its_recorder`]). An unsafe id, a
/// symlinked session directory or recording, a missing or unreadable one: no.
pub fn recording_awaits_its_recorder(recordings_dir: &Path, session_id: &str) -> bool {
    if !is_safe_session_id_component(session_id) {
        return false;
    }
    let is_dir = std::fs::symlink_metadata(recordings_dir.join(session_id))
        .is_ok_and(|metadata| metadata.is_dir());
    let events = events_ahr_path(recordings_dir, session_id);
    let is_file = std::fs::symlink_metadata(&events).is_ok_and(|metadata| metadata.is_file());
    is_dir
        && is_file
        && RecordedLifecycle::read(&events).is_ok_and(|lifecycle| lifecycle.awaits_its_recorder())
}

/// The daemon start's interruption of the persisted `running` rows a previous
/// daemon left, run before its REST endpoint is published
/// ([`ah_local_db::SessionStore::mark_running_sessions_interrupted`]), except the
/// rows whose recording under `recordings_dir` awaits its recorder: the
/// recording aggregator's grace-aware reconciliation decides those, and
/// interrupts them, row included, only if no recorder returns. Without
/// `recordings_dir` (the daemon runs no aggregator) every `running` row is
/// interrupted, except
/// those of `live_runner_sessions`, whose runner process lives
/// (`specs/Live-Upgrades.md` § Daemon replacement). Answers the ids of the
/// rows it interrupted, in id order.
///
/// Only the recordings of `running` rows are read: this runs before the
/// daemon serves anything, and the recordings directory also holds every
/// session that ended long ago.
///
/// A direct session (another machine registered it here and uploads its
/// recording; [`ah_local_db::DirectSessions`]) is never interrupted, with or
/// without `recordings_dir`: its recorder runs on its origin, which decides
/// how it stands and registers it again on its new connection, with the
/// status it has there. A restart of this server stops none of them
/// (operator decision of 2026-11-26, `specs/Auto-Daemonization.md`
/// § Foreground reconnection, "Adoption", step 1).
pub async fn interrupt_persisted_running_sessions(
    pool: &ah_local_db::AnyPool,
    tenant: &ah_local_db::TenantContext,
    recordings_dir: Option<&Path>,
    live_runner_sessions: &HashSet<String>,
    ended_at: &str,
) -> ah_local_db::Result<Vec<String>> {
    let sessions = ah_local_db::SessionStore::new(pool, tenant);
    let mut spared = live_runner_sessions.clone();
    spared.extend(ah_local_db::DirectSessions::all_session_ids(pool).await?);
    if let Some(recordings_dir) = recordings_dir {
        for row in sessions.list_by_status("running").await? {
            if !spared.contains(&row.id) && recording_awaits_its_recorder(recordings_dir, &row.id) {
                spared.insert(row.id);
            }
        }
    }
    sessions.mark_running_sessions_interrupted_except(ended_at, &spared).await
}

/// The file in a session's recording directory naming the process of its
/// attested recorder ([`record_recorder_process`]).
pub const RECORDER_PROCESS_FILE: &str = "recorder-process.json";

/// The recorder process a daemon saw register a session's control link: its
/// pid, and on Linux its start time, so a reused pid is not mistaken for it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecorderProcess {
    pub pid: u32,
    /// `/proc/<pid>/stat` field 22 (start time in clock ticks since boot).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_ticks: Option<u64>,
}

impl RecorderProcess {
    /// The process `pid` as it is now.
    pub fn of(pid: u32) -> Self {
        Self {
            pid,
            start_ticks: process_start_ticks(pid),
        }
    }

    /// Whether this process still runs: the pid is alive and, where the
    /// start time was recorded, started at that time.
    pub fn alive(&self) -> bool {
        crate::pidfile::is_pid_alive(self.pid)
            && match self.start_ticks {
                Some(recorded) => process_start_ticks(self.pid) == Some(recorded),
                None => true,
            }
    }
}

#[cfg(target_os = "linux")]
fn process_start_ticks(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The command name (field 2) is parenthesized and may contain spaces and
    // parentheses, so fields are counted from the last `)`: field 3 is the
    // first after it, and the start time is field 22.
    let after_name = &stat[stat.rfind(')')? + 1..];
    after_name.split_whitespace().nth(22 - 3)?.parse().ok()
}

#[cfg(not(target_os = "linux"))]
fn process_start_ticks(_pid: u32) -> Option<u64> {
    None
}

/// Record that the recorder of `session_id` is the process `pid`
/// (`specs/Live-Upgrades.md` § Daemon replacement: a restart stops only a
/// session whose runner is gone). Written when an attested recorder
/// registers its control link, read by the next daemon's startup
/// reconciliation ([`recorded_recorder_alive`]).
pub fn record_recorder_process(recordings_dir: &Path, session_id: &str, pid: u32) -> Result<()> {
    if !is_safe_session_id_component(session_id) {
        anyhow::bail!("session id {session_id:?} is not a safe path component");
    }
    let dir = recordings_dir.join(session_id);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    if std::fs::symlink_metadata(&dir).is_ok_and(|metadata| !metadata.is_dir()) {
        anyhow::bail!("{} is not a directory", dir.display());
    }
    let path = dir.join(RECORDER_PROCESS_FILE);
    // A fresh name opened with `create_new` (`O_EXCL`), so neither a planted
    // symlink nor a concurrent registration of the same session redirects or
    // interleaves the write; the rename replaces the record atomically.
    let tmp = dir.join(format!(
        "{RECORDER_PROCESS_FILE}.{}.{}.tmp",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    let write = || -> std::io::Result<()> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(&serde_json::to_vec(&RecorderProcess::of(pid))?)?;
        std::fs::rename(&tmp, &path)
    };
    if let Err(error) = write() {
        let _ = std::fs::remove_file(&tmp);
        return Err(error).with_context(|| format!("writing {}", path.display()));
    }
    Ok(())
}

/// The key of a runner's activation-store live reference that holds its
/// [`RecorderProcess::start_ticks`], so a reader can tell the runner from a
/// process that reuses its pid after it is killed (`specs/Live-Upgrades.md`
/// § Defects, "Stale runner references").
pub const RUNNER_PROCESS_START_TICKS: &str = "process_start_ticks";

/// Whether the recorder last recorded for `session_id` still runs. No record,
/// an unreadable one, or an unsafe id: no.
pub fn recorded_recorder_alive(recordings_dir: &Path, session_id: &str) -> bool {
    if !is_safe_session_id_component(session_id) {
        return false;
    }
    let path = recordings_dir.join(session_id).join(RECORDER_PROCESS_FILE);
    if !std::fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        return false;
    }
    std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<RecorderProcess>(&bytes).ok())
        .is_some_and(|process| process.alive())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(status: SessionStatus, at: u64) -> SessionEvent {
        SessionEvent::status(status, at)
    }

    fn log(message: &str) -> SessionEvent {
        SessionEvent::log(
            ah_rest_api_contract::SessionLogLevel::Info,
            message.to_string(),
            None,
            5,
        )
    }

    #[test]
    fn only_a_marked_stop_is_adoptable() {
        let marked = [
            status(SessionStatus::Running, 1),
            startup_reconciliation_mark(9),
            status(SessionStatus::Stopped, 9),
        ];
        let lifecycle = RecordedLifecycle::from_events(&marked);
        assert_eq!(lifecycle.stopped_by_startup_reconciliation_at, Some(9));
        assert!(lifecycle.adoptable());
        assert!(!lifecycle.awaits_its_recorder());

        // The disconnect marker, a pre-mark recording's stop, an own end.
        for ended in [
            vec![
                status(SessionStatus::Running, 1),
                status(SessionStatus::Stopped, 2),
            ],
            vec![
                status(SessionStatus::Running, 1),
                status(SessionStatus::Completed, 2),
            ],
            vec![
                startup_reconciliation_mark(1),
                status(SessionStatus::Failed, 2),
            ],
        ] {
            assert!(
                !RecordedLifecycle::from_events(&ended).adoptable(),
                "{ended:?}"
            );
        }

        // Revived, then ended by itself: not adoptable again.
        let revived_then_ended = [
            startup_reconciliation_mark(9),
            status(SessionStatus::Stopped, 9),
            status(SessionStatus::Running, 10),
            status(SessionStatus::Completed, 11),
        ];
        assert!(!RecordedLifecycle::from_events(&revived_then_ended).adoptable());
    }

    /// NI-OD5: the startup reconciliation now writes `interrupted` after its
    /// mark, and a recorder that reconnects revives that session exactly as
    /// it revived a mark-preceded `stopped` (which a daemon before the
    /// decision wrote, and which stays adoptable). The disconnect marker's
    /// `interrupted`, with no mark, is not.
    #[test]
    fn test_ni_od5_a_marked_interruption_is_adoptable() {
        let marked = [
            status(SessionStatus::Running, 1),
            startup_reconciliation_mark(9),
            status(SessionStatus::Interrupted, 9),
        ];
        let lifecycle = RecordedLifecycle::from_events(&marked);
        assert_eq!(lifecycle.stopped_by_startup_reconciliation_at, Some(9));
        assert!(lifecycle.adoptable());
        assert!(!lifecycle.awaits_its_recorder());

        let disconnect_marker = [
            status(SessionStatus::Running, 1),
            status(SessionStatus::Interrupted, 2),
        ];
        assert!(!RecordedLifecycle::from_events(&disconnect_marker).adoptable());
    }

    #[test]
    fn an_exit_after_the_latest_status_means_the_recorder_is_not_awaited() {
        let running = [status(SessionStatus::Running, 1), log("working")];
        assert!(RecordedLifecycle::from_events(&running).awaits_its_recorder());
        let exited = [status(SessionStatus::Running, 1), log("[exit] status=0")];
        let lifecycle = RecordedLifecycle::from_events(&exited);
        assert!(lifecycle.exited);
        assert!(!lifecycle.awaits_its_recorder());
    }
}
