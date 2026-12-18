// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A daemon start whose persisted `running` rows have large recordings
//! (`specs/Auto-Daemonization.md` § Foreground reconnection, "Adoption",
//! step 1; issue
//! `2026-12-10-a-0-6-22-daemon-spends-minutes-marking-stale-sessions-before-it-publishes-its-pid-file`).
//!
//! On m4 (2026-12-11) a daemon ran 16.6 minutes before it published its PID
//! file: step 1 decoded the whole `events.ahr` of each `running` row (8
//! recordings, 25.5 GB) to learn whether it still awaits its recorder. These
//! tests run the production step 1 over a database and recordings a previous
//! daemon left, with recordings shaped as m4's were: one `running` status at
//! the start, then a large amount of tool output. The start must answer
//! within a bound that does not depend on the recording's size, and must
//! still decide what the spec says: a row whose recording records a terminal
//! status or an agent exit after its latest status is interrupted, and one
//! whose latest status is non-terminal with no exit after it is spared.
//!
//! The recordings are built from blocks the hub's own event writer encoded
//! (`AhrEventWriterRegistry`), then repeated byte for byte: every AHR block
//! is compressed on its own (`specs/ah-agent-record.md` § 5.1), so a
//! repeated block is a valid recording of repeated output and a fixture of
//! many gigabytes decoded is written in a fraction of a second. Nothing is
//! mocked: the database is a real SQLite file and the aggregator a real one.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use ah_local_db::{Database, SessionRecord, SessionStore, TenantContext};
use ah_rest_api_contract::{SessionEvent, SessionLogLevel, SessionStatus, SessionToolStatus};
use ah_rest_server::ahr_events::{
    AhrEventWriterRegistry, events_ahr_path, reconstruct_session_events,
};
use ah_server::recorder::RecordingAggregator;

/// A database and a recordings directory, as a daemon leaves them.
struct Host {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    recordings: PathBuf,
    db: std::sync::Arc<Database>,
}

impl Host {
    async fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let recordings = root.join("recordings");
        std::fs::create_dir_all(&recordings).unwrap();
        let db_url = format!("sqlite:{}", root.join("daemon.sqlite").display());
        let db = std::sync::Arc::new(Database::open(&db_url, &Default::default()).await.unwrap());
        Self {
            _tmp: tmp,
            root,
            recordings,
            db,
        }
    }

    fn sessions(&self) -> SessionStore {
        SessionStore::new(self.db.pool(), &TenantContext::default())
    }

    /// The bytes the hub's event writer writes for `events` (its own blocks),
    /// encoded in a scratch directory of this host.
    fn encoded(&self, events: &[SessionEvent]) -> Vec<u8> {
        let scratch = self.root.join(format!("scratch-{}", unique()));
        std::fs::create_dir_all(&scratch).unwrap();
        let registry =
            AhrEventWriterRegistry::new(scratch.clone(), ah_core::EventStoragePolicy::AhrOnly);
        for (idx, event) in events.iter().enumerate() {
            registry.write_event("s", event, idx as u32).unwrap();
        }
        registry.finalize_session("s");
        drop(registry);
        let bytes = std::fs::read(events_ahr_path(&scratch, "s")).unwrap();
        std::fs::remove_dir_all(&scratch).unwrap();
        bytes
    }

    /// One block of tool output as the hub's writer encodes it: 64 tool
    /// results of 4 KiB each.
    fn output_block(&self) -> Vec<u8> {
        let output = "test result: ok. 1 passed; 0 failed; 0 ignored\n".repeat(4096 / 48);
        let events: Vec<SessionEvent> = (0..64)
            .map(|i| {
                SessionEvent::tool_result(
                    "bash".to_string(),
                    output.clone(),
                    format!("tool-{i}"),
                    SessionToolStatus::Completed,
                    now_ms(),
                )
            })
            .collect();
        self.encoded(&events)
    }

    /// The row a previous daemon left `running`, and its recording: `parts`
    /// concatenated, each repeated as often as it says.
    async fn previous_daemon_left(&self, session_id: &str, parts: &[(&[u8], usize)]) -> u64 {
        let record = SessionRecord::new(session_id, "running", "2026-12-11T06:00:00Z");
        self.sessions().insert(&record).await.unwrap();
        let path = events_ahr_path(&self.recordings, session_id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
        for (bytes, times) in parts {
            for _ in 0..*times {
                std::io::Write::write_all(&mut file, bytes).unwrap();
            }
        }
        std::io::Write::flush(&mut file).unwrap();
        std::fs::metadata(&path).unwrap().len()
    }

    async fn row(&self, session_id: &str) -> (String, Option<String>) {
        let row = self.sessions().get(session_id).await.unwrap().unwrap();
        (row.status, row.ended_at)
    }

    fn statuses(&self, session_id: &str) -> Vec<SessionStatus> {
        reconstruct_session_events(&events_ahr_path(&self.recordings, session_id))
            .unwrap()
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status),
                _ => None,
            })
            .collect()
    }

    /// The production step 1 (`crates/ah-cli/src/daemon/runtime.rs`, the pass
    /// over the persisted rows before the REST endpoint is published): the
    /// rows it interrupted, and the rows it left to step 2 undecided.
    async fn step_one(&self) -> (Vec<String>, Vec<String>) {
        let outcome = ah_server::session_adoption::interrupt_persisted_running_sessions_at_start(
            self.db.pool(),
            &TenantContext::default(),
            Some(&self.recordings),
            &Default::default(),
            &chrono::Utc::now().to_rfc3339(),
        )
        .await
        .unwrap();
        (outcome.interrupted, outcome.deferred)
    }

    /// Step 1, then the aggregator's start as the daemon runs it: the
    /// start's interruptions marked in their recordings, the undecided rows
    /// handed over, and the grace-aware pass (step 2) after `grace`.
    async fn start_daemon(&self, grace: Duration) -> RecordingAggregator {
        let (interrupted, deferred) = self.step_one().await;
        let aggregator = RecordingAggregator::with_recordings_index_and_graces_for_tests(
            self.recordings.clone(),
            Some(Database::clone(&self.db)),
            Duration::from_millis(200),
            grace,
        );
        aggregator.mark_sessions_interrupted_by_startup(&interrupted).await;
        aggregator.defer_startup_judgement(&deferred);
        aggregator.spawn_startup_stale_recording_reconciliation();
        aggregator
    }
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis() as u64
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
}

fn status(status: SessionStatus) -> SessionEvent {
    SessionEvent::status(status, now_ms())
}

fn exit_log() -> SessionEvent {
    SessionEvent::log(
        SessionLogLevel::Info,
        "[exit] status=0".into(),
        None,
        now_ms(),
    )
}

/// The bytes this process has read through `read(2)` and its kin so far
/// (`/proc/self/io` `rchar`; page-cache hits included). nextest runs each
/// test in its own process, so the count is this test's.
#[cfg(target_os = "linux")]
fn bytes_read_so_far() -> u64 {
    let io = std::fs::read_to_string("/proc/self/io").unwrap();
    io.lines()
        .find_map(|line| line.strip_prefix("rchar: "))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// How many output blocks make a recording decode to at least
/// `decoded_bytes`, and to at least `file_bytes` on disk.
fn blocks_for(block: &[u8], file_bytes: u64, decoded_bytes: u64) -> usize {
    let by_file = file_bytes.div_ceil(block.len() as u64);
    let by_decoded = decoded_bytes.div_ceil(64 * 4096);
    by_file.max(by_decoded) as usize
}

/// m4's shape: each `running` row's recording holds one `running` status at
/// its start and then gigabytes of tool output; some end with the agent's
/// exit or a terminal status. Step 1 finishes within a bound that does not
/// depend on that size, reads a bounded number of bytes, spares the rows
/// whose recording may still await its recorder and interrupts the ones that
/// ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_does_not_read_large_recordings_whole() {
    let host = Host::new().await;
    let block = host.output_block();
    let running = host.encoded(&[status(SessionStatus::Running)]);
    let exited = host.encoded(&[exit_log()]);
    let completed = host.encoded(&[status(SessionStatus::Completed)]);
    // 64 MiB on disk and at least 2 GiB decoded per recording.
    let n = blocks_for(&block, 64 << 20, 2 << 30);
    let mut total = 0;
    total += host.previous_daemon_left("sess-running", &[(&running, 1), (&block, n)]).await;
    total += host
        .previous_daemon_left("sess-exited", &[(&running, 1), (&block, n), (&exited, 1)])
        .await;
    total += host
        .previous_daemon_left(
            "sess-completed",
            &[(&running, 1), (&block, n), (&completed, 1)],
        )
        .await;

    #[cfg(target_os = "linux")]
    let read_before = bytes_read_so_far();
    let started = Instant::now();
    let (interrupted, deferred) = host.step_one().await;
    let elapsed = started.elapsed();
    #[cfg(target_os = "linux")]
    let read = bytes_read_so_far() - read_before;

    assert_eq!(
        interrupted,
        vec!["sess-completed".to_string(), "sess-exited".to_string()],
        "the rows whose recordings ended are interrupted"
    );
    assert_eq!(host.row("sess-running").await.0, "running");
    assert_eq!(host.row("sess-exited").await.0, "interrupted");
    assert_eq!(host.row("sess-completed").await.0, "interrupted");
    assert_eq!(
        deferred,
        vec!["sess-running".to_string()],
        "a latest status further back than the start reads is left to step 2"
    );
    #[cfg(target_os = "linux")]
    assert!(
        read < 3 * 16 * (1 << 20),
        "step 1 read {read} bytes of {total}: it must not read whole recordings"
    );
    assert!(
        elapsed < Duration::from_secs(10),
        "step 1 took {elapsed:?} over {total} bytes of recordings ({n} output blocks each)"
    );
}

/// A recording small enough to read within the start's budget is decided
/// exactly, wherever its latest status lies: one whose latest status is
/// `running` with no exit after it is spared; an exit after the latest
/// status, or a terminal latest status, is interrupted; a status written
/// after an exit counts as the latest word.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_decides_from_the_latest_status_or_exit() {
    let host = Host::new().await;
    let block = host.output_block();
    let cases: Vec<(&str, Vec<SessionEvent>, &str)> = vec![
        (
            "sess-a-running",
            vec![status(SessionStatus::Running)],
            "running",
        ),
        (
            "sess-b-exited-after-running",
            vec![status(SessionStatus::Running), exit_log()],
            "interrupted",
        ),
        (
            "sess-c-completed",
            vec![
                status(SessionStatus::Running),
                status(SessionStatus::Completed),
            ],
            "interrupted",
        ),
        (
            "sess-d-running-after-an-exit",
            vec![
                status(SessionStatus::Running),
                exit_log(),
                status(SessionStatus::Running),
            ],
            "running",
        ),
    ];
    let head = host.encoded(&[status(SessionStatus::Running)]);
    for (session_id, events, _) in &cases {
        let tail = host.encoded(events);
        // A few blocks of output between the start and the deciding events:
        // within the budget, so the start reads past them.
        host.previous_daemon_left(session_id, &[(&head, 1), (&block, 8), (&tail, 1)])
            .await;
    }
    // No status at all, with and without an exit: nothing awaits a recorder.
    host.previous_daemon_left(
        "sess-e-no-status-exited",
        &[(&block, 8), (&host.encoded(&[exit_log()]), 1)],
    )
    .await;
    host.previous_daemon_left("sess-h-no-status", &[(&block, 8)]).await;
    // The same events with large output after them: an exit or a status
    // close to the end is found without reading the rest.
    let running_then_output = host.encoded(&[status(SessionStatus::Running)]);
    let n = blocks_for(&block, 16 << 20, 512 << 20);
    host.previous_daemon_left(
        "sess-f-exit-then-running-then-output",
        &[
            (&host.encoded(&[exit_log()]), 1),
            (&running_then_output, 1),
            (&block, 2),
        ],
    )
    .await;
    host.previous_daemon_left(
        "sess-g-output-then-running",
        &[(&block, n), (&running_then_output, 1), (&block, 2)],
    )
    .await;

    let (interrupted, deferred) = host.step_one().await;
    for (session_id, _, expected) in &cases {
        assert_eq!(host.row(session_id).await.0, *expected, "{session_id}");
    }
    assert_eq!(
        host.row("sess-f-exit-then-running-then-output").await.0,
        "running"
    );
    assert_eq!(host.row("sess-g-output-then-running").await.0, "running");
    assert!(deferred.is_empty(), "every one was decided: {deferred:?}");
    assert_eq!(
        interrupted,
        vec![
            "sess-b-exited-after-running".to_string(),
            "sess-c-completed".to_string(),
            "sess-e-no-status-exited".to_string(),
            "sess-h-no-status".to_string(),
        ]
    );
}

/// The previous daemon died while writing a block: the recording ends in a
/// block cut short. The start decides from the complete blocks before it, as
/// every reader of the format does (`specs/ah-agent-record.md` § 5.1, "Crash
/// safety").
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_start_reads_past_a_block_cut_short() {
    let host = Host::new().await;
    let block = host.output_block();
    let running = host.encoded(&[status(SessionStatus::Running)]);
    let exited = host.encoded(&[exit_log()]);
    let n = blocks_for(&block, 16 << 20, 512 << 20);
    let torn = &block[..block.len() / 2];
    let header_only = &block[..20];
    host.previous_daemon_left(
        "sess-exited-torn",
        &[(&running, 1), (&block, n), (&exited, 1), (torn, 1)],
    )
    .await;
    host.previous_daemon_left(
        "sess-running-torn-header",
        &[(&block, n), (&running, 1), (header_only, 1)],
    )
    .await;

    let (interrupted, deferred) = host.step_one().await;
    assert_eq!(interrupted, vec!["sess-exited-torn".to_string()]);
    assert!(deferred.is_empty(), "{deferred:?}");
    assert_eq!(host.row("sess-running-torn-header").await.0, "running");
}

/// A row step 1 left undecided because its latest status or exit lies
/// further back than it reads is decided by step 2, after the grace, from
/// the whole recording: a session that ended (its agent's exit, or a
/// terminal status, followed by more output than the start reads) has its
/// row interrupted as step 1 would have, and its recording is left unmarked
/// so no returning recorder revives it; one whose latest status is `running`
/// is interrupted as an unclaimed session, with the start's mark.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn step_two_decides_the_rows_step_one_left_undecided() {
    let host = Host::new().await;
    let block = host.output_block();
    let running = host.encoded(&[status(SessionStatus::Running)]);
    let exited = host.encoded(&[exit_log()]);
    let completed = host.encoded(&[status(SessionStatus::Completed)]);
    // Twice the start's decode budget (START_READ_BUDGET, 16 MiB): past it, and
    // small enough for step 2's three whole reads, each followed by the pass's
    // rest of as long again, to finish well within the deadline below in a
    // debug build.
    let n = blocks_for(&block, 1, 32 << 20);
    host.previous_daemon_left(
        "sess-exited-long-ago",
        &[(&running, 1), (&exited, 1), (&block, n)],
    )
    .await;
    host.previous_daemon_left(
        "sess-completed-long-ago",
        &[(&running, 1), (&completed, 1), (&block, n)],
    )
    .await;
    host.previous_daemon_left("sess-still-running", &[(&running, 1), (&block, n)])
        .await;

    let _aggregator = host.start_daemon(Duration::from_millis(200)).await;
    for session_id in [
        "sess-exited-long-ago",
        "sess-completed-long-ago",
        "sess-still-running",
    ] {
        assert_eq!(
            host.row(session_id).await,
            ("running".to_string(), None),
            "{session_id}: step 1 leaves an undecided row running"
        );
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    for session_id in [
        "sess-exited-long-ago",
        "sess-completed-long-ago",
        "sess-still-running",
    ] {
        while host.row(session_id).await.0 == "running" {
            assert!(
                Instant::now() < deadline,
                "{session_id} is decided by step 2"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let row = host.row(session_id).await;
        assert_eq!(row.0, "interrupted", "{session_id}");
        assert!(row.1.is_some(), "{session_id}'s row has an end");
    }
    assert_eq!(
        host.statuses("sess-completed-long-ago"),
        vec![SessionStatus::Running, SessionStatus::Completed],
        "a session that ended by its own status is left unmarked"
    );
    assert_eq!(
        host.statuses("sess-exited-long-ago"),
        vec![SessionStatus::Running],
        "a session whose agent exited is left unmarked"
    );
    assert_eq!(
        host.statuses("sess-still-running"),
        vec![SessionStatus::Running, SessionStatus::Interrupted],
        "an unclaimed session is interrupted as the start's own interruption"
    );
}

/// A session already interrupted is not interrupted again by the next
/// start (`specs/Auto-Daemonization.md` § Adoption, step 2, amended
/// 2026-12-11). On m4 every start appended a mark and `interrupted` to such
/// a recording, reading it whole twice to do so, and a second mark after an
/// unmarked interruption of an exited agent made that session adoptable.
/// A row still `running` whose recording already ends in `interrupted` (a
/// start that died between the two writes) is brought in line, its
/// recording left as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_does_not_interrupt_an_interrupted_session_again() {
    let host = Host::new().await;
    let interrupted_unmarked = host.encoded(&[
        status(SessionStatus::Running),
        exit_log(),
        status(SessionStatus::Interrupted),
    ]);
    let interrupted = host.encoded(&[
        status(SessionStatus::Running),
        status(SessionStatus::Interrupted),
    ]);
    host.previous_daemon_left("sess-exited-interrupted", &[(&interrupted_unmarked, 1)])
        .await;
    host.sessions()
        .update_status(
            "sess-exited-interrupted",
            "interrupted",
            Some(&chrono::Utc::now().to_rfc3339()),
        )
        .await
        .unwrap();
    host.previous_daemon_left("sess-row-left-running", &[(&interrupted, 1)]).await;
    host.previous_daemon_left(
        "sess-unclaimed",
        &[(&host.encoded(&[status(SessionStatus::Running)]), 1)],
    )
    .await;
    let events = |session_id: &str| {
        reconstruct_session_events(&events_ahr_path(&host.recordings, session_id))
            .unwrap()
            .len()
    };
    let before = (
        events("sess-exited-interrupted"),
        events("sess-row-left-running"),
    );

    for start in 0..2 {
        let aggregator = host.start_daemon(Duration::from_millis(100)).await;
        let deadline = Instant::now() + Duration::from_secs(30);
        while host.row("sess-unclaimed").await.0 == "running"
            || host.row("sess-row-left-running").await.0 == "running"
        {
            if Instant::now() >= deadline {
                let mut state = Vec::new();
                for session_id in [
                    "sess-unclaimed",
                    "sess-row-left-running",
                    "sess-exited-interrupted",
                ] {
                    state.push(format!(
                        "{session_id}: row={:?} statuses={:?}",
                        host.row(session_id).await,
                        host.statuses(session_id)
                    ));
                }
                panic!("start {start} decides both rows; {}", state.join("; "));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Let the pass finish its other candidates.
        tokio::time::sleep(Duration::from_millis(500)).await;
        drop(aggregator);
    }
    assert_eq!(
        (
            events("sess-exited-interrupted"),
            events("sess-row-left-running")
        ),
        before,
        "no start writes to a recording that already ends in interrupted"
    );
    assert_eq!(
        host.statuses("sess-unclaimed"),
        vec![SessionStatus::Running, SessionStatus::Interrupted],
        "the first start interrupts an unclaimed session once; the second leaves it"
    );
    assert_eq!(host.row("sess-row-left-running").await.0, "interrupted");
    assert_eq!(host.row("sess-exited-interrupted").await.0, "interrupted");
}

/// An exit read from the end does not hide the status before it: step 2
/// interrupts, without the mark, a session whose latest status is `running`
/// and whose agent exited, and leaves one that completed before its agent
/// exited as it ended (`specs/Auto-Daemonization.md` § Adoption, step 2).
/// The walk reads on past the exit to that status, within its budget; past
/// the budget it answers the exit alone, which settles that the session
/// ended, and says its latest status is unknown.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exit_read_from_the_end_keeps_the_status_before_it() {
    use ah_server::session_adoption::{LatestLifecycle, START_READ_BUDGET};

    let host = Host::new().await;
    let block = host.output_block();
    let exited = host.encoded(&[exit_log()]);
    let n = blocks_for(&block, 1, 32 << 20);
    let running_then_exit = host.encoded(&[status(SessionStatus::Running), exit_log()]);
    let completed_then_exit = host.encoded(&[status(SessionStatus::Completed), exit_log()]);
    let running = host.encoded(&[status(SessionStatus::Running)]);
    // A session id, its recording's parts, and the status the walk finds
    // before the exit.
    type Case<'a> = (&'a str, Vec<(&'a [u8], usize)>, Option<SessionStatus>);
    let cases: [Case; 3] = [
        (
            "sess-running-then-exit",
            vec![(&running_then_exit, 1)],
            Some(SessionStatus::Running),
        ),
        (
            "sess-completed-then-exit",
            vec![(&completed_then_exit, 1)],
            Some(SessionStatus::Completed),
        ),
        (
            "sess-exit-far-from-its-status",
            vec![(&running, 1), (&block, n), (&exited, 1)],
            None,
        ),
    ];
    for (session_id, parts, expected) in &cases {
        host.previous_daemon_left(session_id, parts).await;
        let latest = LatestLifecycle::read_from_end(
            &events_ahr_path(&host.recordings, session_id),
            START_READ_BUDGET,
        )
        .unwrap()
        .expect("an exit settles the read");
        assert!(latest.exited, "{session_id}: its exit is read");
        assert_eq!(
            &latest.latest_status, expected,
            "{session_id}: the status before the exit"
        );
        assert_eq!(latest.status_known(), expected.is_some(), "{session_id}");
        assert!(
            latest.ended() && !latest.awaits_its_recorder(),
            "{session_id} ended"
        );
    }

    let _aggregator = host.start_daemon(Duration::from_millis(100)).await;
    let deadline = Instant::now() + Duration::from_secs(60);
    while host.statuses("sess-running-then-exit").len() < 2
        || host.statuses("sess-exit-far-from-its-status").len() < 2
    {
        assert!(
            Instant::now() < deadline,
            "step 2 interrupts both running sessions"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    for session_id in ["sess-running-then-exit", "sess-exit-far-from-its-status"] {
        assert_eq!(
            host.statuses(session_id),
            vec![SessionStatus::Running, SessionStatus::Interrupted],
            "{session_id}: interrupted once"
        );
        assert_eq!(host.row(session_id).await.0, "interrupted");
    }
    // Let step 2 finish its last candidate before judging what it left.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        host.statuses("sess-completed-then-exit"),
        vec![SessionStatus::Completed],
        "a session that completed is left as it ended"
    );
    assert_eq!(host.row("sess-completed-then-exit").await.0, "interrupted");
}
