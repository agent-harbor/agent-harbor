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
//! agent's exit (`ExitStatus` / `PtyExit`) — carries no such mark and is never
//! revived. One the disconnect marker interrupted while the daemon ran is
//! revived by its returning recorder too, unless its agent's exit is recorded
//! or an operator stopped it (`RecordingAggregator::adopt_reconnected_session`).
//!
//! Recordings written before the mark existed read as ended by their
//! `stopped`, as before. Recordings a daemon before NI-OD5 marked carry a
//! `stopped` after the mark, and stay adoptable.

use std::collections::HashSet;
use std::path::Path;

use std::ops::ControlFlow;

use ah_recorder::AhrReader;
use ah_recorder::format::{EVENT_TAG_AGENT_MESSAGE, EVENT_TAG_SESSION_INFO, Record};
use ah_recorder::reader::{TailReadBudget, TailVisitEnd};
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
    /// The agent's exit is recorded after the latest `running` status: the
    /// execution ended, whatever status was written after it (the startup
    /// reconciliation interrupts such a session without its mark). A
    /// returning recorder does not revive it.
    pub exited_since_running: bool,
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
                if status.status == SessionStatus::Running {
                    self.exited_since_running = false;
                }
                self.latest_status = Some(status.status.clone());
                self.exited = false;
            }
            SessionEvent::Log(SessionLogEvent { message, .. }) if is_exit_log(message) => {
                self.exited = true;
                self.exited_since_running = true;
            }
            _ => {}
        }
    }

    /// Fold one agent-event record of the recording, in recording order:
    /// `tag` is its `event_kind_tag`, `payload` its JSON. Only status,
    /// orchestration and exit-log records are decoded: tool output, however
    /// large, is skipped.
    pub fn observe_record(&mut self, tag: u8, payload: &[u8], pending_mark: &mut Option<u64>) {
        if let Some(event) = decode_lifecycle_record(tag, payload) {
            self.observe(&event, pending_mark);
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
        self.latest().awaits_its_recorder()
    }

    /// Its latest status and whether an exit is recorded after it.
    pub fn latest(&self) -> LatestLifecycle {
        LatestLifecycle {
            latest_status: self.latest_status.clone(),
            exited: self.exited,
        }
    }

    /// Only a startup reconciliation stopped the session: a recorder that
    /// reconnects makes it running again.
    pub fn adoptable(&self) -> bool {
        self.stopped_by_startup_reconciliation_at.is_some()
    }
}

/// The status, orchestration or exit-log event an agent-event record of
/// `tag` holds, decoded; `None` for every other record (tool output, however
/// large, is never decoded) and for one that does not parse.
fn decode_lifecycle_record(tag: u8, payload: &[u8]) -> Option<SessionEvent> {
    let decode = tag == EVENT_TAG_SESSION_INFO
        || (tag == EVENT_TAG_AGENT_MESSAGE
            && EXIT_LOG_PREFIXES.iter().any(|prefix| contains(payload, prefix)));
    if !decode {
        return None;
    }
    serde_json::from_slice::<SessionEvent>(payload).ok()
}

/// What the end of a session's recording says of how it stands: its latest
/// status, and whether its agent's exit is recorded after it. That is all
/// whether the recording awaits its recorder depends on
/// ([`Self::awaits_its_recorder`]), and it is read from the recording's end
/// ([`Self::read_from_end`]), so its cost does not grow with the recording.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LatestLifecycle {
    /// The latest status event's status.
    pub latest_status: Option<SessionStatus>,
    /// The agent's exit is recorded after the latest status event.
    pub exited: bool,
}

/// How much of a recording's end [`LatestLifecycle::read_from_end`] reads:
/// the daemon start's budget per recording (`specs/Auto-Daemonization.md`
/// § Foreground reconnection, "Adoption", step 1). An exit or a terminal
/// status is the last thing a session records, so it lies within this of
/// the end; a non-terminal status further back leaves the recording
/// undecided, and the start leaves its row to step 2.
pub const START_READ_BUDGET: TailReadBudget = TailReadBudget {
    file_bytes: 4 * 1024 * 1024,
    decoded_bytes: 16 * 1024 * 1024,
};

impl LatestLifecycle {
    /// The session's recorder may still be alive: its latest status is not
    /// terminal and no exit of its agent is recorded after it
    /// (`specs/Auto-Daemonization.md` § Adoption, step 1).
    pub fn awaits_its_recorder(&self) -> bool {
        self.latest_status.as_ref().is_some_and(|status| !status.is_terminal()) && !self.exited
    }

    /// Whether this holds the recording's latest status, or the recording
    /// holds none: false only for an exit found from the end whose preceding
    /// status lay beyond the read's budget ([`Self::read_from_end`]).
    pub fn status_known(&self) -> bool {
        self.latest_status.is_some() || !self.exited
    }

    /// The session ended: its agent's exit is recorded after its latest
    /// status, or that status is terminal.
    pub fn ended(&self) -> bool {
        self.exited || self.latest_status.as_ref().is_some_and(SessionStatus::is_terminal)
    }

    /// Read it from the end of a session's `events.ahr`, newest block first,
    /// within `budget` (`specs/ah-agent-record.md` § 5.1.4): the walk stops at
    /// the first status found from the end, noting any agent exit after it. A
    /// missing recording has neither. An exit whose preceding status lies
    /// beyond the budget answers `exited` with no `latest_status`: the
    /// session ended, but its latest status is unknown
    /// ([`Self::status_known`]). `Ok(None)`: undecided, because the recording
    /// holds neither within the budget, or its blocks cannot be walked back;
    /// a caller that must know reads the whole recording
    /// ([`RecordedLifecycle::read`]).
    pub fn read_from_end(events_ahr: &Path, budget: TailReadBudget) -> Result<Option<Self>> {
        let len = match std::fs::metadata(events_ahr) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Some(Self::default()));
            }
            Err(error) => {
                return Err(error).with_context(|| format!("reading {}", events_ahr.display()));
            }
        };
        let mut reader = AhrReader::new(events_ahr)
            .with_context(|| format!("opening {}", events_ahr.display()))?;
        let mut latest = Self::default();
        let end = reader
            .visit_blocks_from_end(len, budget, |records| {
                for record in records.iter().rev() {
                    let Record::AgentEvent(event) = record else {
                        continue;
                    };
                    match decode_lifecycle_record(event.event_kind_tag, &event.payload) {
                        Some(SessionEvent::Status(status)) => {
                            latest.latest_status = Some(status.status);
                            return Ok(ControlFlow::Break(()));
                        }
                        Some(SessionEvent::Log(SessionLogEvent { message, .. }))
                            if is_exit_log(&message) =>
                        {
                            // An exit after the latest status: the walk goes
                            // on to that status, which the start's step 2
                            // needs (a running session whose agent exited is
                            // interrupted without the mark; one that
                            // completed before its agent exited is left as
                            // it is). The exit alone already settles whether
                            // the recording awaits its recorder.
                            latest.exited = true;
                        }
                        _ => {}
                    }
                }
                Ok(ControlFlow::Continue(()))
            })
            .with_context(|| format!("reading {} from its end", events_ahr.display()))?;
        Ok(match end {
            TailVisitEnd::Stopped => Some(latest),
            // Read whole: whatever it found is all the recording holds.
            TailVisitEnd::ReachedStart => Some(latest),
            // An exit was found, its preceding status was not: the exit
            // settles that the session ended, with its latest status unknown.
            TailVisitEnd::BudgetSpent | TailVisitEnd::NoChain if latest.exited => Some(latest),
            TailVisitEnd::BudgetSpent | TailVisitEnd::NoChain => None,
        })
    }
}

fn is_exit_log(message: &[u8]) -> bool {
    EXIT_LOG_PREFIXES.iter().any(|prefix| message.starts_with(prefix))
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// The recording of `session_id` under `recordings_dir`, when it is one the
/// startup reconciliation reads: a safe id, a real session directory and a
/// regular `events.ahr` (no symlink).
fn readable_recording(recordings_dir: &Path, session_id: &str) -> Option<std::path::PathBuf> {
    if !is_safe_session_id_component(session_id) {
        return None;
    }
    let is_dir = std::fs::symlink_metadata(recordings_dir.join(session_id))
        .is_ok_and(|metadata| metadata.is_dir());
    let events = events_ahr_path(recordings_dir, session_id);
    let is_file = std::fs::symlink_metadata(&events).is_ok_and(|metadata| metadata.is_file());
    (is_dir && is_file).then_some(events)
}

/// Whether the recording of `session_id` under `recordings_dir` awaits its
/// recorder ([`RecordedLifecycle::awaits_its_recorder`]), from the whole
/// recording. An unsafe id, a symlinked session directory or recording, a
/// missing or unreadable one: no.
pub fn recording_awaits_its_recorder(recordings_dir: &Path, session_id: &str) -> bool {
    readable_recording(recordings_dir, session_id).is_some_and(|events| {
        RecordedLifecycle::read(&events).is_ok_and(|lifecycle| lifecycle.awaits_its_recorder())
    })
}

/// What the daemon start's step 1 makes of a row's recording
/// ([`interrupt_persisted_running_sessions_at_start`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordingAtStart {
    /// Its latest status is not terminal and no exit is recorded after it.
    AwaitsItsRecorder,
    /// It does not await its recorder, or there is none to read (an unsafe
    /// id, a symlink, no recording).
    DoesNotAwait,
    /// Its latest status or exit lies further back than the start reads, or
    /// it could not be read from its end: step 2 reads it whole.
    Undecided,
}

/// [`RecordingAtStart`] for `session_id`, read from the recording's end
/// within [`START_READ_BUDGET`] ([`LatestLifecycle::read_from_end`]).
pub fn recording_at_start(recordings_dir: &Path, session_id: &str) -> RecordingAtStart {
    let Some(events) = readable_recording(recordings_dir, session_id) else {
        return RecordingAtStart::DoesNotAwait;
    };
    match LatestLifecycle::read_from_end(&events, START_READ_BUDGET) {
        Ok(Some(latest)) if latest.awaits_its_recorder() => RecordingAtStart::AwaitsItsRecorder,
        Ok(Some(_)) => RecordingAtStart::DoesNotAwait,
        Ok(None) => RecordingAtStart::Undecided,
        Err(error) => {
            tracing::warn!(
                session_id = %session_id,
                error = %format!("{error:#}"),
                "cannot read the recording from its end; step 2 reads it whole"
            );
            RecordingAtStart::Undecided
        }
    }
}

/// What the daemon start's pass over the persisted rows decided
/// ([`interrupt_persisted_running_sessions_at_start`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupRowPass {
    /// The rows it interrupted, in id order.
    pub interrupted: Vec<String>,
    /// The rows it left `running` undecided, in id order: their recordings'
    /// latest status or exit lies further back than the start reads. The
    /// recording aggregator's start-up pass decides them from the whole
    /// recording (`RecordingAggregator::defer_startup_judgement`).
    pub deferred: Vec<String>,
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
///
/// This form reads each recording whole, so it is for a pass that runs in the
/// background (a replica's pass after its reconnect grace). The daemon's
/// start, before it publishes its endpoint, runs
/// [`interrupt_persisted_running_sessions_at_start`].
pub async fn interrupt_persisted_running_sessions(
    pool: &ah_local_db::AnyPool,
    tenant: &ah_local_db::TenantContext,
    recordings_dir: Option<&Path>,
    live_runner_sessions: &HashSet<String>,
    ended_at: &str,
) -> ah_local_db::Result<Vec<String>> {
    let pass = interrupt_running_rows(
        pool,
        tenant,
        recordings_dir,
        live_runner_sessions,
        ended_at,
        |dir, session_id| {
            if recording_awaits_its_recorder(dir, session_id) {
                RecordingAtStart::AwaitsItsRecorder
            } else {
                RecordingAtStart::DoesNotAwait
            }
        },
    )
    .await?;
    Ok(pass.interrupted)
}

/// [`interrupt_persisted_running_sessions`] as the daemon's start runs it,
/// before it publishes its REST endpoint (`specs/Auto-Daemonization.md`
/// § Foreground reconnection, "Adoption", step 1): each recording is read
/// from its end within [`START_READ_BUDGET`] ([`recording_at_start`]), so the
/// pass does not grow with the recordings' size. A row whose recording that
/// leaves undecided stays `running` and is listed in
/// [`StartupRowPass::deferred`], for the aggregator's start-up pass to
/// decide from the whole recording.
pub async fn interrupt_persisted_running_sessions_at_start(
    pool: &ah_local_db::AnyPool,
    tenant: &ah_local_db::TenantContext,
    recordings_dir: Option<&Path>,
    live_runner_sessions: &HashSet<String>,
    ended_at: &str,
) -> ah_local_db::Result<StartupRowPass> {
    interrupt_running_rows(
        pool,
        tenant,
        recordings_dir,
        live_runner_sessions,
        ended_at,
        recording_at_start,
    )
    .await
}

/// The pass both forms run, judging each recording with `judge`. The reads
/// run on the blocking pool: even bounded, they are file I/O and decoding.
async fn interrupt_running_rows(
    pool: &ah_local_db::AnyPool,
    tenant: &ah_local_db::TenantContext,
    recordings_dir: Option<&Path>,
    live_runner_sessions: &HashSet<String>,
    ended_at: &str,
    judge: fn(&Path, &str) -> RecordingAtStart,
) -> ah_local_db::Result<StartupRowPass> {
    let sessions = ah_local_db::SessionStore::new(pool, tenant);
    let mut spared = live_runner_sessions.clone();
    spared.extend(ah_local_db::DirectSessions::all_session_ids(pool).await?);
    let mut deferred = Vec::new();
    for row in sessions.list_by_status("running").await? {
        if spared.contains(&row.id) {
            continue;
        }
        // A session whose agent process lives is running, whatever else the
        // start finds or misses about it (G7: a session the start judged
        // before its runner reference or recording existed).
        if agent_process_lives(row.pid_agent, &row.started_at) {
            spared.insert(row.id);
            continue;
        }
        let Some(dir) = recordings_dir else {
            continue;
        };
        let (dir, session_id) = (dir.to_path_buf(), row.id.clone());
        let verdict = tokio::task::spawn_blocking(move || judge(&dir, &session_id))
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(
                    session_id = %row.id,
                    %error,
                    "reading the recording failed; step 2 decides the session"
                );
                RecordingAtStart::Undecided
            });
        match verdict {
            RecordingAtStart::AwaitsItsRecorder => {
                spared.insert(row.id);
            }
            RecordingAtStart::Undecided => {
                deferred.push(row.id.clone());
                spared.insert(row.id);
            }
            RecordingAtStart::DoesNotAwait => {}
        }
    }
    deferred.sort();
    let interrupted = sessions.mark_running_sessions_interrupted_except(ended_at, &spared).await?;
    Ok(StartupRowPass {
        interrupted,
        deferred,
    })
}

/// Whether `pid_agent` names the session's agent process, alive now: the pid
/// is alive and, where the process's start time can be read (Linux), the
/// process started no earlier than [`AGENT_START_SLACK`] before the session
/// row did, so a pid the system reused for an older process is not taken for
/// the agent. Elsewhere a live pid is taken as the agent.
pub fn agent_process_lives(pid_agent: Option<i64>, session_started_at: &str) -> bool {
    let Some(pid) = pid_agent.and_then(|pid| u32::try_from(pid).ok()).filter(|pid| *pid > 0) else {
        return false;
    };
    if !crate::pidfile::is_pid_alive(pid) {
        return false;
    }
    let (Some(process_started), Ok(session_started)) = (
        process_start_unix_secs(pid),
        chrono::DateTime::parse_from_rfc3339(session_started_at),
    ) else {
        return true;
    };
    process_started + AGENT_START_SLACK.as_secs() as i64 >= session_started.timestamp()
}

/// How long before its session row an agent process may have started (the
/// launch spawns the agent and writes the row in either order).
pub const AGENT_START_SLACK: std::time::Duration = std::time::Duration::from_secs(120);

/// When the process `pid` started, in seconds since the Unix epoch: the boot
/// time (`/proc/stat` `btime`) plus its start ticks over the clock rate.
#[cfg(target_os = "linux")]
fn process_start_unix_secs(pid: u32) -> Option<i64> {
    let ticks = process_start_ticks(pid)?;
    let stat = std::fs::read_to_string("/proc/stat").ok()?;
    let boot: i64 =
        stat.lines().find_map(|line| line.strip_prefix("btime "))?.trim().parse().ok()?;
    // SAFETY: sysconf reads a constant of the running system.
    let hertz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if hertz <= 0 {
        return None;
    }
    Some(boot + (ticks / hertz as u64) as i64)
}

#[cfg(not(target_os = "linux"))]
fn process_start_unix_secs(_pid: u32) -> Option<i64> {
    None
}

// The attested recorder's record lives in `ah_core::recorder_process`, where
// the REST server's session view reads it too; re-exported for this crate's
// callers.
#[cfg(target_os = "linux")]
use ah_core::recorder_process::process_start_ticks;
pub use ah_core::recorder_process::{
    RECORDER_PROCESS_FILE, RecorderProcess, record_recorder_process, recorded_recorder_alive,
};

/// The key of a runner's activation-store live reference that holds its
/// [`RecorderProcess::start_ticks`], so a reader can tell the runner from a
/// process that reuses its pid after it is killed (`specs/Live-Upgrades.md`
/// § Defects, "Stale runner references").
pub const RUNNER_PROCESS_START_TICKS: &str = "process_start_ticks";

#[cfg(test)]
mod tests {
    use super::*;
    use ah_rest_api_contract::SessionLogLevel;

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

    /// An exit recorded after the session last ran stays recorded through
    /// the statuses written after it, until the session runs again.
    #[test]
    fn an_exit_since_the_session_last_ran_survives_later_statuses() {
        let exit = SessionEvent::log(SessionLogLevel::Info, "[exit] status=0".into(), None, 2);
        let ran_exited_interrupted = RecordedLifecycle::from_events(&[
            SessionEvent::status(SessionStatus::Running, 1),
            exit.clone(),
            SessionEvent::status(SessionStatus::Interrupted, 3),
        ]);
        assert!(ran_exited_interrupted.exited_since_running);
        assert!(!ran_exited_interrupted.exited);
        let ran_again = RecordedLifecycle::from_events(&[
            SessionEvent::status(SessionStatus::Running, 1),
            exit,
            SessionEvent::status(SessionStatus::Interrupted, 3),
            SessionEvent::status(SessionStatus::Running, 4),
        ]);
        assert!(!ran_again.exited_since_running);
        let interrupted_without_exit = RecordedLifecycle::from_events(&[
            SessionEvent::status(SessionStatus::Running, 1),
            SessionEvent::status(SessionStatus::Interrupted, 3),
        ]);
        assert!(!interrupted_without_exit.exited_since_running);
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

    /// G7: the start spares a session whose agent process lives. A live pid
    /// whose process started with (or after) the session counts; no pid, a
    /// dead pid, and (where start times can be read) a process that started
    /// long before the session, which is a reused pid, do not. Against real
    /// processes: this test's own and a child that has exited.
    #[test]
    fn an_agent_process_lives_only_when_its_pid_is_the_sessions_live_process() {
        let me = i64::from(std::process::id());
        let now = chrono::Utc::now();
        assert!(agent_process_lives(Some(me), &now.to_rfc3339()));
        assert!(!agent_process_lives(None, &now.to_rfc3339()));
        assert!(!agent_process_lives(Some(0), &now.to_rfc3339()));
        let mut child = std::process::Command::new("true").spawn().expect("spawn true");
        let dead = i64::from(child.id());
        child.wait().expect("reap true");
        assert!(!agent_process_lives(Some(dead), &now.to_rfc3339()));
        // A session started a day after this process did: on Linux, where
        // the process's start time is read, this pid is not its agent.
        let later = (now + chrono::Duration::days(1)).to_rfc3339();
        assert_eq!(
            agent_process_lives(Some(me), &later),
            !cfg!(target_os = "linux"),
            "a process that started before the session (beyond the slack) is a reused pid"
        );
    }
}
