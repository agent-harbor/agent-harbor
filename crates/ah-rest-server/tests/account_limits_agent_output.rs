// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The passive agent-output collector in a device daemon (milestone AL19b of
//! `milestones/2026-10-21-Account-Limits-Dashboard.milestones.org`;
//! `specs/Account-Limits-Dashboard.md` § Collectors, "Rank 3: agent output").
//!
//! * `e2e_session_output_limit_message_records_observation`: a real server
//!   state (`DefaultServerDependencies` over a real SQLite daemon database in
//!   a temporary directory, configured with a device id as the daemon runtime
//!   configures it) holds a session whose ledger binds `work-a` and then
//!   fails over to `work-b`. Its recorded output (session events appended
//!   through the server's own session store, the path the executor and the
//!   ACP bridge publish agent output on) contains limit lines. The
//!   subscriber `DefaultServerDependencies` registered records an
//!   `agent_output` observation of each for the account the ledger showed
//!   when the line was printed, once per window and reset; tool output,
//!   thoughts, quotations and code that carry the same words record nothing.
//! * `e2e_unreadable_limit_message_is_reported_only_while_reporting_is_on`:
//!   an anchored limit line that does not parse records no observation, and
//!   is counted as a breakage event of identifiers only, and only while the
//!   outbox's consent gate says reporting is on.
//!
//! # Mocks
//!
//! - **The outbox** of the second test is `RecordingOutbox`, a stand-in for
//!   the daemon's `DaemonOutbox` behind the public `BreakageOutbox` trait: it
//!   answers the consent gate with a switch the test flips and keeps the
//!   events it is handed. The real gate, the real outbox and the real sender
//!   are AL22's (`tests/account_limits_breakage.rs`); what is under test here
//!   is only which events this collector hands the outbox, and when.
//! - **No agent and no provider.** The agent's output is invented session
//!   events; nothing starts an agent or reaches a provider.
//!
//! Every account, device and line is an invented fixture.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_account_limits::{LimitProvider, LimitSource, ResetBasis, WindowKind, WindowStatus};
use ah_breakage_report::BreakageEvent;
use ah_breakage_report::client::SubsystemFilter;
use ah_domain_types::{AccountLineageReason, AgentChoice, AgentSoftware, AgentSoftwareBuild};
use ah_local_db::{AccountLimitStore, DEFAULT_TENANT_ID, Database, WindowKey};
use ah_rest_api_contract::{
    CreateTaskRequest, OutputConfig, RepoConfig, RepoMode, RuntimeConfig, RuntimeType,
    SessionEvent, SessionLogLevel,
};
use ah_rest_server::account_limits::agent_output::{
    AgentLimitMessageObserver, LocalMessageClock, ObserverDeps,
};
use ah_rest_server::account_limits::breakage::BreakageOutbox;
use ah_rest_server::models::SessionStore;
use ah_rest_server::{ServerConfig, dependencies::DefaultServerDependencies};

const DEVICE: &str = "dev-al19b-fixture";
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_millis() as i64
}

/// `at_ms` rounded up to the hour, and how Claude Code prints that hour
/// (`3pm (UTC)`).
fn hour_at_or_after(at_ms: i64) -> (String, i64) {
    let hour_ms = (at_ms + HOUR_MS - 1).div_euclid(HOUR_MS) * HOUR_MS;
    let hour = hour_ms.rem_euclid(DAY_MS) / HOUR_MS;
    let (clock, half) = match hour {
        0 => (12, "am"),
        1..=11 => (hour, "am"),
        12 => (12, "pm"),
        _ => (hour - 12, "pm"),
    };
    (format!("{clock}{half} (UTC)"), hour_ms)
}

/// A session-window reset for a limit message printed at `at_ms`: the first
/// whole hour at least an hour after it, as Claude Code prints it
/// (`4pm (UTC)`), and its Unix milliseconds. It is derived from the line's
/// own time because the parser accepts a reset only within the window the
/// message names (five hours for the session window, plus an hour): a fixed
/// hour such as `3pm` is accepted only at some times of day. This one lies
/// one to two hours after the line at any time, across midnight included
/// (`12am`, or `1am` of the next day).
fn session_reset_after(at_ms: i64) -> (String, i64) {
    hour_at_or_after(at_ms + HOUR_MS)
}

/// 15:00 UTC three days after `at_ms`, as Claude Code prints a reset on
/// another day (`Oct 29, 2026, 3pm`, the year included so the test does not
/// depend on the year turning), and its Unix milliseconds. Within a week of
/// the line, as a weekly reset is.
fn weekly_reset_after(at_ms: i64) -> (String, i64) {
    let day = (at_ms.div_euclid(DAY_MS) + 3) * DAY_MS;
    let reset_ms = day + 15 * HOUR_MS;
    let date = chrono::DateTime::from_timestamp_millis(day).expect("a date");
    (
        format!("{}, 3pm (UTC)", date.format("%b %-d, %Y")),
        reset_ms,
    )
}

struct Daemon {
    store: Arc<dyn SessionStore>,
    db: Arc<Database>,
    _temp: tempfile::TempDir,
}

/// A device daemon's server state: a real SQLite database and a device id,
/// as `ah-cli`'s daemon runtime configures `ServerConfig`.
async fn start_daemon() -> Daemon {
    start_daemon_with(Some(DEVICE)).await
}

/// A server state over a real SQLite database, a device daemon's when
/// `device_id` is set; without one `DefaultServerDependencies` registers no
/// agent-output observer.
async fn start_daemon_with(device_id: Option<&str>) -> Daemon {
    let temp = tempfile::tempdir().expect("tempdir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("addr"),
        database_path: temp.path().join("daemon.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(temp.path().join("recordings")),
        account_limits_device_id: device_id.map(str::to_string),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("dependencies");
    let (state, _abort_handles) = deps.into_state_with_abort_handles();
    Daemon {
        store: Arc::clone(&state.session_store),
        db: Arc::clone(&state.db),
        _temp: temp,
    }
}

fn claude_task() -> CreateTaskRequest {
    CreateTaskRequest {
        execution_profile: None,
        budget: None,
        org_id: None,
        project_id: None,
        prompt: "AL19b fixture task".to_string(),
        repo: RepoConfig {
            mode: RepoMode::Git,
            url: None,
            branch: Some("account-limits".to_string()),
            commit: None,
        },
        runtime: RuntimeConfig {
            runtime_type: RuntimeType::Local,
            devcontainer_path: None,
            resources: None,
        },
        workspace: None,
        workspace_path: None,
        working_copy_mode: None,
        sandbox: None,
        secret_shielding: None,
        sudo: None,
        agents: vec![AgentChoice {
            agent: AgentSoftwareBuild {
                software: AgentSoftware::Claude,
                version: "2.1.300".to_string(),
            },
            model: "sonnet".to_string(),
            count: 1,
            settings: HashMap::new(),
            display_name: Some("Claude Sonnet".to_string()),
            acp_stdio_launch_command: None,
            tier: None,
        }],
        llm_provider: None,
        statistics: None,
        delivery: None,
        output: OutputConfig::default(),
        task_executor: None,
        extensions: None,
        manager: None,
        labels: HashMap::new(),
        webhooks: Vec::new(),
        fleet: None,
        from_snapshot: None,
        context_files: None,
        task_context_files: None,
        with_desktop: None,
        allow_desktop_sharing: false,
        parent_session_id: None,
        requires: Vec::new(),
        origin: None,
        sub_session_launch: None,
        priority: None,
        origin_front_end: None,
        allowed_tools: None,
        completion_criteria: None,
    }
}

/// A Claude session launched on `work-a` at `bound_at_ms` that failed over to
/// `work-b` at `switched_at_ms`, as the proxy's ledger records it (the row's
/// binding and lineage).
async fn session_failing_over(daemon: &Daemon, bound_at_ms: i64, switched_at_ms: i64) -> String {
    let session_id = daemon
        .store
        .create_session(&claude_task())
        .await
        .expect("create session")
        .pop()
        .expect("session id");
    let tenant = ah_local_db::TenantContext::default();
    let sessions = ah_local_db::SessionStore::for_database(&daemon.db, &tenant);
    let mut affinity = ah_domain_types::SessionAccountAffinity::default();
    affinity.bind(
        "work-a".to_string(),
        Some("anthropic".to_string()),
        AccountLineageReason::Initial,
        bound_at_ms as u64,
    );
    assert!(
        sessions
            .record_account_affinity(&session_id, &affinity)
            .await
            .expect("bind the launch account"),
        "the session row exists"
    );
    let previous = sessions
        .record_account_switch(
            &session_id,
            "work-b",
            Some("anthropic"),
            AccountLineageReason::RateLimit,
            switched_at_ms as u64,
        )
        .await
        .expect("switch to work-b");
    assert_eq!(previous.as_deref(), Some("work-a"));
    session_id
}

fn agent_log(text: &str, at_ms: i64) -> SessionEvent {
    SessionEvent::log(SessionLogLevel::Info, text.to_string(), None, at_ms as u64)
}

async fn publish(daemon: &Daemon, session_id: &str, event: SessionEvent) {
    daemon
        .store
        .add_session_event(session_id, event)
        .await
        .expect("publish the event");
}

/// Wait until `account_id` has an `agent_output` window of `kind`.
async fn wait_for_window(db: &Database, account_id: &str, kind: WindowKind) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let rows = AccountLimitStore::new(db.pool())
            .latest_windows(DEFAULT_TENANT_ID, Some(account_id))
            .await
            .expect("read the windows");
        if rows.iter().any(|row| {
            row.values.window_kind == kind && row.values.source == LimitSource::AgentOutput
        }) {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no {kind:?} agent_output window of {account_id} was recorded"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_session_output_limit_message_records_observation() {
    let daemon = start_daemon().await;
    let now = now_ms();
    let bound_at = now - 20 * MINUTE_MS;
    let switched_at = now - 10 * MINUTE_MS;
    let session_id = session_failing_over(&daemon, bound_at, switched_at).await;
    // The session window's reset, derived from the time the agent prints its
    // message after the failover (below). The lines printed earlier carry the
    // same text and its reset is within bounds for them too, so only their
    // kind keeps them from being read.
    let session_at = switched_at + MINUTE_MS;
    let (session_reset, session_reset_ms) = session_reset_after(session_at);
    let session_line = format!("You've hit your session limit \u{b7} resets {session_reset}");

    // Output that mentions a limit but is not the agent's limit message:
    // a tool's output (it carries its execution id), a thought, a quotation
    // and code in the agent's prose, ordinary output. They are printed
    // while the session runs on work-a, so anything they recorded would be
    // a second window of work-a.
    publish(
        &daemon,
        &session_id,
        SessionEvent::log(
            SessionLogLevel::Info,
            session_line.clone(),
            Some("tool-exec-1".to_string()),
            (bound_at + MINUTE_MS) as u64,
        ),
    )
    .await;
    publish(
        &daemon,
        &session_id,
        SessionEvent::thought(session_line.clone(), None, (bound_at + MINUTE_MS) as u64),
    )
    .await;
    for text in [
        format!("> {session_line}"),
        format!("    bail!(\"{session_line}\");"),
        "The weekly limit resets on Monday, so the long job waits until then.".to_string(),
        "Running the test suite now.".to_string(),
    ] {
        publish(&daemon, &session_id, agent_log(&text, bound_at + MINUTE_MS)).await;
    }

    // Printed while the session ran on work-a: the weekly limit, with a date
    // and a year.
    let weekly_at = bound_at + 2 * MINUTE_MS;
    let (weekly_reset, weekly_reset_ms) = weekly_reset_after(weekly_at);
    publish(
        &daemon,
        &session_id,
        agent_log(
            &format!("You've hit your weekly limit \u{b7} resets {weekly_reset}"),
            weekly_at,
        ),
    )
    .await;
    // Printed after the failover, on work-b: the session window, as an
    // agent error, twice (the agent repeats it on a retry).
    publish(
        &daemon,
        &session_id,
        SessionEvent::error(format!("\u{23bf}  {session_line}"), session_at as u64),
    )
    .await;
    publish(
        &daemon,
        &session_id,
        SessionEvent::error(session_line.clone(), (session_at + 1_000) as u64),
    )
    .await;
    // A last line: once its window is stored, every earlier event was
    // handled (the subscriber handles them in publication order).
    publish(
        &daemon,
        &session_id,
        agent_log(
            &format!("You've hit your Sonnet limit \u{b7} resets {weekly_reset}"),
            session_at + 2_000,
        ),
    )
    .await;
    wait_for_window(&daemon.db, "claude:work-b", WindowKind::Weekly).await;

    let store = AccountLimitStore::new(daemon.db.pool());
    // work-a: the weekly window it was limited on, and nothing else.
    let work_a = store
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-a"))
        .await
        .expect("work-a windows");
    assert_eq!(work_a.len(), 1, "{work_a:?}");
    let weekly = &work_a[0].values;
    assert_eq!(
        (weekly.window_kind, weekly.scope.as_str()),
        (WindowKind::Weekly, "")
    );
    assert_eq!(weekly.status, WindowStatus::Limited);
    assert_eq!(weekly.reset_at_ms, Some(weekly_reset_ms), "{weekly_reset}");
    assert_eq!(weekly.observed_at_ms, weekly_at);

    // work-b: the session window, recorded once, and the Sonnet window.
    let work_b = store
        .latest_windows(DEFAULT_TENANT_ID, Some("claude:work-b"))
        .await
        .expect("work-b windows");
    assert_eq!(work_b.len(), 2, "{work_b:?}");
    let session = work_b
        .iter()
        .map(|row| &row.values)
        .find(|values| values.window_kind == WindowKind::Rolling5h)
        .expect("the session window");
    assert_eq!(session.scope, "");
    assert_eq!(session.status, WindowStatus::Limited);
    assert_eq!(
        session.reset_at_ms,
        Some(session_reset_ms),
        "{session_reset}"
    );
    assert_eq!(session.used_percent, None);
    assert_eq!(session.source, LimitSource::AgentOutput);
    assert_eq!(
        session.source_detail.as_deref(),
        Some("claude-code limit message")
    );
    assert_eq!(session.limit_provider, LimitProvider::Anthropic);
    assert_eq!(session.agent, "claude");
    assert_eq!(session.device_id, DEVICE);
    assert_eq!(session.observed_at_ms, session_at);
    let sonnet = work_b
        .iter()
        .map(|row| &row.values)
        .find(|values| values.window_kind == WindowKind::Weekly)
        .expect("the Sonnet window");
    assert_eq!(sonnet.scope, "sonnet");

    let history = store
        .history(
            DEFAULT_TENANT_ID,
            WindowKey {
                account_id: "claude:work-b",
                window_kind: WindowKind::Rolling5h,
                scope: "",
            },
            None,
            100,
        )
        .await
        .expect("history");
    assert_eq!(history.len(), 1, "a repeated message is recorded once");
    assert_eq!(history[0].observation.reset_basis, ResetBasis::Absolute);
}

/// The outbox stand-in (see the header's Mocks).
#[derive(Default)]
struct RecordingOutbox {
    reporting: AtomicBool,
    events: Mutex<Vec<BreakageEvent>>,
}

impl BreakageOutbox for RecordingOutbox {
    fn reporting(&self) -> Option<SubsystemFilter> {
        self.reporting.load(Ordering::SeqCst).then_some(SubsystemFilter::All)
    }

    fn record(&self, event: &BreakageEvent, _subsystems: &SubsystemFilter) {
        self.events.lock().expect("events").push(event.clone());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_unreadable_limit_message_is_reported_only_while_reporting_is_on() {
    let daemon = start_daemon().await;
    let now = now_ms();
    let session_id =
        session_failing_over(&daemon, now - 20 * MINUTE_MS, now - 10 * MINUTE_MS).await;
    let outbox = Arc::new(RecordingOutbox::default());
    let observer = AgentLimitMessageObserver::new(ObserverDeps {
        database: Arc::clone(&daemon.db),
        org_id: DEFAULT_TENANT_ID.to_string(),
        device_id: DEVICE.to_string(),
        clock: Arc::new(LocalMessageClock),
        breakage: Some(Arc::clone(&outbox) as Arc<dyn BreakageOutbox>),
    });
    assert!(observer.watch_store(&daemon.store));

    let marker = "al19b-marker-7f3a";
    let unreadable = format!("You've hit your session limit \u{b7} resets {marker} (UTC)");
    // Reporting off: nothing is built, and nothing is recorded.
    publish(
        &daemon,
        &session_id,
        agent_log(&unreadable, now - MINUTE_MS),
    )
    .await;
    observer.settled().await;
    assert_eq!(observer.drifts_reported(), 0);
    assert!(outbox.events.lock().expect("events").is_empty());

    // Reporting on: one event of identifiers only.
    outbox.reporting.store(true, Ordering::SeqCst);
    publish(&daemon, &session_id, agent_log(&unreadable, now)).await;
    observer.settled().await;
    assert_eq!(observer.drifts_reported(), 1);
    let events = outbox.events.lock().expect("events").clone();
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event.surface(), "anthropic.claude_code_limit_message");
    assert_eq!(event.collection_path(), "agent_output");
    assert_eq!(event.variant(), "hit_your_limit_v1");
    assert_eq!(event.error_class().as_str(), "type_mismatch");
    let json = String::from_utf8(event.to_json_bytes().expect("encode")).expect("utf-8");
    assert!(json.contains("claude_limit_line"), "{json}");
    for forbidden in [marker, "work-a", "work-b", "resets", &session_id] {
        assert!(!json.contains(forbidden), "{forbidden} in {json}");
    }

    assert_eq!(observer.observations_recorded(), 0);
    let windows = AccountLimitStore::new(daemon.db.pool())
        .latest_windows(DEFAULT_TENANT_ID, None)
        .await
        .expect("windows");
    assert!(windows.is_empty(), "{windows:?}");
}

/// The latest `rolling_5h` row of `account_id`.
async fn latest_session_window(db: &Database, account_id: &str) -> ah_account_limits::WindowValues {
    AccountLimitStore::new(db.pool())
        .latest_windows(DEFAULT_TENANT_ID, Some(account_id))
        .await
        .expect("read the windows")
        .into_iter()
        .map(|row| row.values)
        .find(|values| values.window_kind == WindowKind::Rolling5h)
        .expect("a session window")
}

/// Review of milestone AL19b: a limit message is the least trusted reading
/// of a window (the agent can print the same words itself), and the merge
/// rule lets the newest limited reading win. As implemented, a message
/// naming an earlier reset than the provider's own limited reading replaced
/// it, so the account showed available before it was and selection sent it
/// requests the provider refused. A message never moves a recorded limited
/// window's reset earlier; one that names a later reset is still recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_limit_message_never_moves_a_recorded_reset_earlier() {
    let daemon = start_daemon().await;
    let now = now_ms();
    let session_id =
        session_failing_over(&daemon, now - 20 * MINUTE_MS, now - 10 * MINUTE_MS).await;
    // The proxy's headers saw work-b limited until four hours from now.
    let recorded_reset = now + 4 * HOUR_MS;
    let mut header_reading = ah_account_limits::text::MessageWindow {
        window_kind: WindowKind::Rolling5h,
        scope: String::new(),
        label: Some("five_hour".to_string()),
        reset_at_ms: recorded_reset,
        reset_basis: ResetBasis::Absolute,
        window_seconds: Some(5 * 3_600),
    }
    .into_observation(
        "claude:work-b",
        "claude",
        DEVICE,
        now - MINUTE_MS,
        ah_account_limits::text::MessageSurface::ClaudeCode,
    );
    header_reading.values.source = LimitSource::ProxyHeader;
    header_reading.values.source_detail = None;
    AccountLimitStore::new(daemon.db.pool())
        .record_observation(DEFAULT_TENANT_ID, &header_reading, None, now)
        .await
        .expect("record the header reading");

    // A message naming a reset one to two hours from now: earlier.
    let (earlier, earlier_ms) = hour_at_or_after(now + HOUR_MS);
    assert!(earlier_ms < recorded_reset);
    publish(
        &daemon,
        &session_id,
        agent_log(
            &format!("You've hit your session limit \u{b7} resets {earlier}"),
            now,
        ),
    )
    .await;
    // A window nothing recorded yet: once it is stored, the line above was
    // handled (publication order).
    let (weekly_reset, _) = weekly_reset_after(now);
    publish(
        &daemon,
        &session_id,
        agent_log(
            &format!("You've hit your weekly limit \u{b7} resets {weekly_reset}"),
            now + 1_000,
        ),
    )
    .await;
    wait_for_window(&daemon.db, "claude:work-b", WindowKind::Weekly).await;
    let session = latest_session_window(&daemon.db, "claude:work-b").await;
    assert_eq!(session.source, LimitSource::ProxyHeader, "{session:?}");
    assert_eq!(session.reset_at_ms, Some(recorded_reset));

    // Control: a message naming a later reset than the recorded one is
    // recorded (it is the more conservative reading).
    let (later, later_ms) = hour_at_or_after(now + 4 * HOUR_MS + 30 * MINUTE_MS);
    assert!(later_ms > recorded_reset);
    publish(
        &daemon,
        &session_id,
        agent_log(
            &format!("You've hit your session limit \u{b7} resets {later}"),
            now + 2_000,
        ),
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let session = latest_session_window(&daemon.db, "claude:work-b").await;
        if session.source == LimitSource::AgentOutput {
            assert_eq!(session.reset_at_ms, Some(later_ms));
            assert_eq!(session.status, WindowStatus::Limited);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the later reset was not recorded: {session:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Review of milestone AL19b: the observer runs on the task that publishes
/// every session event, and its candidates wait for one worker that reads
/// and writes the database. As implemented the queue was unbounded, so a
/// session printing its limit message in a loop while the worker was behind
/// grew it without limit (up to 16 KiB a candidate). The queue holds at
/// most `MAX_PENDING_CANDIDATES`; publication never waits, and the excess is
/// dropped and counted. Publishing from a thread outside any runtime keeps
/// the worker from starting, which stands for a worker that is behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_a_flood_of_limit_messages_is_bounded_and_never_blocks_publication() {
    use ah_rest_server::account_limits::agent_output::MAX_PENDING_CANDIDATES;
    let daemon = start_daemon().await;
    let observer = AgentLimitMessageObserver::new(ObserverDeps {
        database: Arc::clone(&daemon.db),
        org_id: DEFAULT_TENANT_ID.to_string(),
        device_id: DEVICE.to_string(),
        clock: Arc::new(LocalMessageClock),
        breakage: None,
    });
    let flood = MAX_PENDING_CANDIDATES + 100;
    let publisher = observer.clone();
    let started = std::time::Instant::now();
    std::thread::spawn(move || {
        let at = now_ms();
        let (reset, _) = session_reset_after(at);
        let line = format!("You've hit your session limit \u{b7} resets {reset}");
        for _ in 0..flood {
            publisher.observe_event("al19b-no-such-session", &agent_log(&line, at));
        }
    })
    .join()
    .expect("the publishing thread");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "publication waited for the worker"
    );
    assert_eq!(observer.candidates_dropped(), 100);
    // Ordinary output is never queued, so it is never dropped either.
    observer.observe_event("al19b-no-such-session", &agent_log("cargo test", now_ms()));
    assert_eq!(observer.candidates_dropped(), 100);
    // The queued candidates drain once the worker runs (the session is
    // unknown, so they record nothing).
    observer.settled().await;
    assert_eq!(observer.observations_recorded(), 0);
}

/// Captures every log line of the process (the observers' workers run on
/// the runtime's threads, so a thread-local subscriber would miss them).
#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("log").extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLog {
    type Writer = CapturedLog;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// Review of milestone AL19b (spec § Rank 3: agent output, "Privacy": no
/// part of a message is stored, logged or reported). Limit messages that
/// carry a marker are read as a reading, a known message without one and a
/// drift, by an observer whose consent gate is on (the server has no device
/// id, so it is the only one, and `settled` says when it is done); the
/// marker reaches no log line at any level (the whole process's log,
/// TRACE included), no stored window or history row, and no breakage event.
/// The test owns its process (nextest), so it installs the global
/// subscriber.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_no_part_of_a_limit_message_is_logged_stored_or_reported() {
    let log = CapturedLog::default();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish(),
    )
    .expect("the test's own process has no subscriber yet");

    let daemon = start_daemon_with(None).await;
    let now = now_ms();
    let session_id =
        session_failing_over(&daemon, now - 20 * MINUTE_MS, now - 10 * MINUTE_MS).await;
    let outbox = Arc::new(RecordingOutbox::default());
    outbox.reporting.store(true, Ordering::SeqCst);
    let observer = AgentLimitMessageObserver::new(ObserverDeps {
        database: Arc::clone(&daemon.db),
        org_id: DEFAULT_TENANT_ID.to_string(),
        device_id: DEVICE.to_string(),
        clock: Arc::new(LocalMessageClock),
        breakage: Some(Arc::clone(&outbox) as Arc<dyn BreakageOutbox>),
    });
    assert!(observer.watch_store(&daemon.store));

    let marker = "al19b-privacy-marker-5c2e";
    let (session_reset, _) = session_reset_after(now);
    let (weekly_reset, _) = weekly_reset_after(now);
    for (text, at) in [
        // A reading, with the marker in a suffix the pattern skips.
        (
            format!("You've hit your session limit \u{b7} resets {session_reset} \u{b7} {marker}"),
            now,
        ),
        // A known message without a window.
        (
            format!("You've hit your monthly spend limit \u{b7} {marker}"),
            now + 1_000,
        ),
        // A drift: the reset is the marker.
        (
            format!("You've hit your session limit \u{b7} resets {marker} (UTC)"),
            now + 2_000,
        ),
        (
            format!("You've hit your weekly limit \u{b7} resets {weekly_reset} \u{b7} {marker}"),
            now + 3_000,
        ),
    ] {
        publish(&daemon, &session_id, agent_log(&text, at)).await;
    }
    observer.settled().await;
    let store = AccountLimitStore::new(daemon.db.pool());
    assert_eq!(observer.observations_recorded(), 2, "the two readings");
    assert_eq!(observer.drifts_reported(), 1, "the drift was reported");

    // The store: every latest row and every history row.
    let windows = store.latest_windows(DEFAULT_TENANT_ID, None).await.expect("windows");
    assert_eq!(
        windows.len(),
        2,
        "the session and weekly windows: {windows:?}"
    );
    let mut stored = format!("{windows:?}");
    for row in &windows {
        let key = WindowKey {
            account_id: &row.values.account_id,
            window_kind: row.values.window_kind,
            scope: &row.values.scope,
        };
        let history = store.history(DEFAULT_TENANT_ID, key, None, 100).await.expect("history");
        stored.push_str(&format!("{history:?}"));
    }
    assert!(
        !stored.contains(marker),
        "the store holds the marker: {stored}"
    );
    // The report.
    let events = outbox.events.lock().expect("events").clone();
    assert_eq!(events.len(), 1);
    let json = String::from_utf8(events[0].to_json_bytes().expect("encode")).expect("utf-8");
    assert!(!json.contains(marker), "{json}");
    // The log, at every level. Control: the observer did log its outcomes,
    // so the capture saw its worker.
    let text = String::from_utf8(log.0.lock().expect("log").clone()).expect("UTF-8 log");
    assert!(
        text.contains("agent output: a limit message was recorded"),
        "the observer's lines were captured:\n{text}"
    );
    assert!(text.contains("drift was counted"), "{text}");
    let leaking: Vec<&str> = text.lines().filter(|line| line.contains(marker)).collect();
    assert!(leaking.is_empty(), "logged: {leaking:#?}");
}
