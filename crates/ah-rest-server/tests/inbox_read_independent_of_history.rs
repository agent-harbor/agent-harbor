// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! `inbox_read_is_independent_of_history` (Hub Hot-Path Performance HHP-M3;
//! `milestones/2026-11-24-Hub-Hot-Path-Performance.milestones.org`): a read
//! of the inbox with 5 waiting sessions among 10,000 historical ones issues
//! no query over the `recording_summaries` table and one over `sessions`:
//! the stored status of the rows it shows, by their ids
//! (`specs/REST-Service/API.md` HPA-AREQ4, hotfix hff15: the inbox agrees
//! with the list and the detail at once, which no longer write the row).
//!
//! A single-user server keeps each session's wait state in its row. Its
//! database holds 10,000 ended sessions, each with its complete row, and 5
//! running sessions waiting on a question. The server is started over it (the
//! roster of active sessions seeds the 5), the inbox is read once (the first
//! read after a start counts the rows' completeness and queues cache-warmth
//! hydrations in the background), and once the server is quiet it is read
//! again: that read, the one every poll makes, is the one measured. It lists
//! the 5 items and touches neither table. A claim of one item is checked the
//! same way.
//!
//! The statements are counted as the database driver ran them, from sqlx's
//! statement log (target `sqlx::query`), as `tests/usage_post_statements.rs`
//! counts them.
//!
//! # Mocks
//!
//! None: the production state builder (`DefaultServerDependencies`) over a
//! real SQLite database, and the production inbox and claim functions.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_rest_api_contract::{
    FilterQuery, ManagerRequest, SessionAgentQuestionKind, SessionEvent, SessionStatus,
};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::wait_state::{Stream, WaitStateRow};
use sqlx::ConnectOptions as _;
use tracing::Instrument as _;
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

const HISTORY: usize = 10_000;
const WAITING: usize = 5;
/// The waiting session whose task stored Manager settings.
const MANAGED: &str = "waiting-0";

/// Per-test log file (AGENTS.md "Test writing guidelines").
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-inbox-read-history");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("log file");
        Self { path, file }
    }

    fn line(&mut self, message: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", message.as_ref());
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The target of the span a measured operation runs in
/// ([`measured`]): only the statements logged inside it are its own.
const MEASURED_TARGET: &str = "inbox_read_measured";

/// The span a measured operation (the inbox read, the claim check) runs in.
/// sqlx logs a statement from the task that awaits it, inside that task's
/// span, so the statements of the server's background jobs (a polled
/// `pragma data_version`, the row checks, cache-warmth hydrations), which
/// run in tasks of their own, are told apart from the operation's however
/// busy the host is. Counting every statement of a time window instead made
/// the test fail about one run in five under load.
fn measured() -> tracing::Span {
    tracing::info_span!(target: MEASURED_TARGET, "measured")
}

/// Every statement sqlx logged, whitespace collapsed and lowercased, and
/// whether it ran inside a [`measured`] span.
#[derive(Clone, Default)]
struct Statements(Arc<Mutex<Vec<(String, bool)>>>);

impl Statements {
    fn len(&self) -> usize {
        self.0.lock().expect("statements").len()
    }

    /// How many of the statements read a table that grows with the history
    /// ([`reads_history_tables`]).
    fn history_reads(&self) -> usize {
        self.0
            .lock()
            .expect("statements")
            .iter()
            .filter(|(statement, _)| reads_history_tables(statement))
            .count()
    }

    /// The statements a measured operation ran since `mark`.
    /// Every statement since `mark`, measured or not, for the test's log.
    fn all_since(&self, mark: usize) -> Vec<(String, bool)> {
        self.0.lock().expect("statements")[mark..].to_vec()
    }

    fn measured_since(&self, mark: usize) -> Vec<String> {
        self.0.lock().expect("statements")[mark..]
            .iter()
            .filter(|(_, measured)| *measured)
            .map(|(statement, _)| statement.clone())
            .collect()
    }
}

struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if matches!(field.name(), "summary" | "db.statement") {
            self.0.push(' ');
            self.0.push_str(value);
        }
    }

    fn record_debug(&mut self, _field: &tracing::field::Field, _value: &dyn std::fmt::Debug) {}
}

impl<S> tracing_subscriber::Layer<S> for Statements
where
    S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
{
    fn on_event(&self, event: &tracing::Event<'_>, ctx: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let mut text = StatementText(String::new());
        event.record(&mut text);
        let normalized = text.0.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let in_measured = ctx
            .event_scope(event)
            .is_some_and(|mut scope| scope.any(|span| span.metadata().target() == MEASURED_TARGET));
        self.0.lock().expect("statements").push((normalized, in_measured));
    }
}

/// Whether `statement` is the inbox's one read of the shown rows' stored
/// status: by their ids, a search of the primary key (HPA-AREQ4).
fn reads_shown_statuses(statement: &str) -> bool {
    // The log gives sqlx's summary first (`select id, status from … `), then
    // the statement.
    statement.contains("select id, status from sessions where id in (")
}

/// Whether `statement` queries the `sessions` or `recording_summaries`
/// table (the tables that grow with the history).
fn reads_history_tables(statement: &str) -> bool {
    [
        " sessions ",
        " sessions)",
        " sessions,",
        "recording_summaries",
    ]
    .iter()
    .any(|table| format!("{statement} ").contains(table))
}

fn config(dir: &std::path::Path) -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        ..ServerConfig::default()
    }
}

/// Wait until no statement over the history tables ([`reads_history_tables`])
/// has been logged for `quiet`, at most `limit`: the first read's background
/// work (the completeness count, the cache-warmth hydrations) reads those.
/// Statements over other tables are not waited for: the hub's periodic
/// background work (the notification queue's write watch, its escalation
/// scan) logs some all the time, so the log as a whole is never quiet, and
/// none of them is what the measured read is checked against.
async fn until_quiet(statements: &Statements, quiet: Duration, limit: Duration) {
    let deadline = Instant::now() + limit;
    let mut count = statements.history_reads();
    let mut since = Instant::now();
    while Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
        let now = statements.history_reads();
        if now != count {
            count = now;
            since = Instant::now();
        } else if since.elapsed() >= quiet {
            return;
        }
    }
    panic!("the server did not go quiet within {limit:?}");
}

#[tokio::test]
async fn inbox_read_is_independent_of_history() {
    let mut log = TestLog::new("inbox_read_is_independent_of_history");
    let statements = Statements::default();
    let subscriber = tracing_subscriber::registry().with(
        statements.clone().with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target("sqlx::query", tracing::Level::TRACE)
                .with_target(MEASURED_TARGET, tracing::Level::TRACE),
        ),
    );
    // Global: SQLite statements run on sqlx's worker threads. This binary
    // holds this one test.
    tracing::subscriber::set_global_default(subscriber).expect("the only subscriber");
    let dir = tempfile::tempdir().expect("temp dir");

    // The history and the waiting sessions, written before the start.
    let waiting_ids = (0..WAITING).map(|n| format!("waiting-{n}")).collect::<Vec<_>>();
    {
        let (state, aborts) = DefaultServerDependencies::new_read_only(config(dir.path()))
            .await
            .expect("server state")
            .into_state_with_abort_handles();
        let pool = state.db.pool();
        let mut tx = ah_local_db::SessionWaitStateStore::begin_write(pool).await.expect("tx");
        let org = ah_local_db::DEFAULT_TENANT_ID;
        let ended = (0..HISTORY).map(|n| (format!("history-{n:05}"), SessionStatus::Completed));
        let waiting = waiting_ids.iter().map(|id| (id.clone(), SessionStatus::Running));
        for (id, status) in ended.chain(waiting) {
            // The first waiting session's task stored Manager settings, as
            // the store writes them (`runtime_config`'s `manager_request`).
            let runtime_config = (id == MANAGED).then(|| {
                serde_json::json!({ "manager_request": { "autoAnswer": ["questions"] } })
                    .to_string()
            });
            sqlx::query(
                "INSERT INTO sessions (id, org_id, status, started_at, runtime_config) \
                 VALUES (?, ?, ?, '2026-11-18T00:00:00.000Z', ?)",
            )
            .bind(&id)
            .bind(org)
            .bind(status.to_string())
            .bind(runtime_config)
            .execute(&mut *tx)
            .await
            .expect("insert a session");
            let mut row = WaitStateRow::empty(
                &id,
                Some(org.to_string()),
                None,
                Some(status.clone()),
                ah_local_db::WaitStateOrigin::Live,
            );
            if status == SessionStatus::Running {
                let question = SessionEvent::agent_question(
                    "q-1",
                    SessionAgentQuestionKind::FreeForm,
                    "Which branch?",
                    &[],
                    1_795_000_000_000,
                );
                row = ah_rest_server::wait_state::advance(
                    Some(row),
                    &id,
                    Stream::Store,
                    1,
                    &question,
                    None,
                )
                .expect("the question parks the session");
            }
            ah_local_db::SessionWaitStateStore::upsert_in_tx(
                &mut tx,
                &row.to_record().expect("record"),
            )
            .await
            .expect("write the row");
        }
        tx.commit().await.expect("commit");
        for abort in aborts {
            abort.abort();
        }
    }

    // The start: the roster seeds the running sessions.
    let (state, aborts) = DefaultServerDependencies::new_read_only(config(dir.path()))
        .await
        .expect("server state")
        .into_state_with_abort_handles();
    let topics = state.session_store.active_sessions().expect("the store keeps topics");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !topics.roster.is_seeded() {
        assert!(Instant::now() < deadline, "the roster is seeded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for pool in [state.db.pool(), state.db.read_pool()] {
        let with_log = (*pool.connect_options())
            .clone()
            .log_statements(log::LevelFilter::Trace)
            .log_slow_statements(log::LevelFilter::Trace, Duration::from_secs(3600));
        pool.set_connect_options(with_log);
        // Every connection the pool can hold, so one a background task held
        // while it was counted is replaced too: a connection opened before
        // logs nothing, and the read pool's (HPA-AREQ4: the inbox reads the
        // shown rows' statuses and handles there) went unlogged when only
        // `pool.size()` were cycled.
        let mut opened = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            opened.push(
                tokio::time::timeout(Duration::from_secs(30), pool.acquire())
                    .await
                    .expect("a connection within 30 s")
                    .expect("acquire"),
            );
        }
        for connection in opened {
            connection.close().await.expect("close");
        }
    }
    let read = || async {
        ah_rest_server::inbox::inbox_for(
            &state,
            &FilterQuery::default(),
            ah_local_db::DEFAULT_TENANT_ID,
            None,
            true,
        )
        .await
        .expect("the inbox")
    };

    let first = read().await;
    assert_eq!(
        first.items.len(),
        WAITING,
        "the waiting sessions, first read"
    );
    until_quiet(
        &statements,
        Duration::from_millis(500),
        Duration::from_secs(60),
    )
    .await;

    let mark = statements.len();
    let started = Instant::now();
    let inbox = read().instrument(measured()).await;
    let elapsed = started.elapsed();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let read_statements = statements.measured_since(mark);
    log.line(format!(
        "inbox read: {} statements in {elapsed:?}",
        read_statements.len()
    ));
    for statement in &read_statements {
        log.line(format!("  {statement}"));
    }
    // Every statement of the window, the unmeasured ones marked: a read whose
    // log event fell outside the measured span shows here.
    log.line("all statements of the window:");
    for (statement, measured) in statements.all_since(mark) {
        let tag = if measured { "measured" } else { "UNMEASURED" };
        log.line(format!(
            "  [{tag}] {}",
            statement.chars().take(220).collect::<String>()
        ));
    }
    assert!(
        !read_statements.is_empty(),
        "the read's own statements are captured (it reads the waiting sessions' rows)"
    );
    let mut listed = inbox.items.iter().map(|item| item.session.id.clone()).collect::<Vec<_>>();
    listed.sort();
    assert_eq!(listed, waiting_ids, "the waiting sessions, and only them");
    let history_reads = read_statements
        .iter()
        .filter(|s| reads_history_tables(s) && !reads_shown_statuses(s))
        .cloned()
        .collect::<Vec<_>>();
    assert!(
        history_reads.is_empty(),
        "no query over the sessions or recording_summaries tables but the shown rows' statuses: {history_reads:#?}"
    );
    assert_eq!(
        read_statements.iter().filter(|s| reads_shown_statuses(s)).count(),
        1,
        "exactly one read of the shown rows' stored status, by their ids (HPA-AREQ4): {read_statements:#?}"
    );
    assert_eq!(
        (inbox.backfill, inbox.unknown),
        (None, 0),
        "every row is complete"
    );
    // Each item carries its session's Manager settings, from the roster,
    // with no read of the session (FM25; the evaluation scheduler needs no
    // GET per item).
    for item in &inbox.items {
        let expected = (item.session.id == MANAGED).then(|| ManagerRequest {
            auto_answer: vec![ah_domain_types::AutoAnswerCategory::Questions],
            ..ManagerRequest::default()
        });
        assert_eq!(
            item.manager, expected,
            "{}'s manager block",
            item.session.id
        );
    }

    // A claim's check reads the one item.
    let item = inbox.items[0].id.clone();
    let mark = statements.len();
    let waits = ah_rest_server::inbox::item_waits(
        &state,
        &FilterQuery::default(),
        ah_local_db::DEFAULT_TENANT_ID,
        None,
        true,
        &item,
    )
    .instrument(measured())
    .await
    .expect("the claim check");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let claim_statements = statements.measured_since(mark);
    log.line(format!(
        "claim check: {} statements",
        claim_statements.len()
    ));
    for statement in &claim_statements {
        log.line(format!("  {statement}"));
    }
    assert!(waits, "the listed item waits");
    assert!(
        !claim_statements.is_empty(),
        "the claim check's own statements are captured"
    );
    assert!(
        claim_statements.len() <= 3,
        "the claim check reads the one session's row and its stored status, not the inbox: {claim_statements:#?}"
    );
    assert!(
        !claim_statements
            .iter()
            .any(|s| reads_history_tables(s) && !reads_shown_statuses(s))
    );
    let stale = format!("{}@1", inbox.items[0].session.id);
    assert!(
        !ah_rest_server::inbox::item_waits(
            &state,
            &FilterQuery::default(),
            ah_local_db::DEFAULT_TENANT_ID,
            None,
            true,
            &stale,
        )
        .await
        .expect("the claim check"),
        "an item of a wait that is not the session's current one does not wait"
    );
    for abort in aborts {
        abort.abort();
    }
}
