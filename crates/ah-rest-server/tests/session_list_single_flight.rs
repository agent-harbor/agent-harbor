// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Identical session lists in flight share one computation
//! (`specs/REST-Service/API.md` HPA-AREQ4, hotfix hff20).
//!
//! Production hff17, 2026-12-05 16:39-16:45Z: with at most two lists reading
//! at once and a 30 s wait for a turn, about eleven daemons polling the same
//! list every 5-20 s got 36 `503 session_list_busy` against 14 answers: each
//! of their identical lists waited for a turn of its own. A list asked for
//! while an identical one (same database, organization, team, caller and
//! query string) is in flight now joins it and answers its body or its
//! error, taking no turn and reading nothing. Nothing is kept after the
//! answer. Each list that took a turn logs one line saying where its time
//! went (`event = "session_list"`).
//!
//! # Mocks
//!
//! None: the routed handler over a real SQLite database.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ah_local_db::TenantContext;
use ah_rest_api_contract::{FilterQuery, SessionListResponse};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::middleware::tenant::AuthenticatedTenantPrincipal;
use ah_rest_server::state::AppState;
use axum::Extension;
use axum::extract::{Query, RawQuery, State};
use axum::http::StatusCode;
use tracing_subscriber::layer::SubscriberExt as _;

const HISTORY: usize = 20_000;
/// The query every daemon polls with here: the whole list.
const WHOLE_LIST: &str = "perPage=0";

/// A single-user server over `dir` with a recordings directory, as the hub
/// runs.
async fn hub(dir: &std::path::Path) -> AppState {
    std::fs::create_dir_all(dir.join("recordings")).expect("recordings dir");
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind address"),
        database_path: dir.join("rest.sqlite").to_string_lossy().to_string(),
        recordings_dir: Some(dir.join("recordings")),
        ..ServerConfig::default()
    };
    let deps = DefaultServerDependencies::new_read_only(config).await.expect("server state");
    let (state, _abort) = deps.into_state_with_abort_handles();
    state
}

/// The history, in one transaction, as the store writes its rows.
async fn insert_history(state: &AppState) {
    let base = chrono::DateTime::parse_from_rfc3339("2026-11-20T00:00:00+00:00").expect("base");
    let mut tx = state.db.pool().begin().await.expect("begin");
    for index in 0..HISTORY {
        let started =
            (base - chrono::Duration::seconds(i64::try_from(index).expect("small"))).to_rfc3339();
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at, ended_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(format!("history-{index:05}"))
        .bind(ah_local_db::DEFAULT_TENANT_ID)
        .bind("completed")
        .bind(&started)
        .bind(&started)
        .execute(&mut *tx)
        .await
        .expect("insert a session row");
    }
    tx.commit().await.expect("commit");
}

fn caller(user: Option<&str>) -> axum::http::Extensions {
    let mut extensions = axum::http::Extensions::new();
    if let Some(user) = user {
        extensions.insert(AuthenticatedTenantPrincipal {
            user_id: Some(user.to_string()),
            role: Some("owner".to_string()),
        });
    }
    extensions
}

/// `GET /api/v1/sessions?perPage=0` as routed, by `user`: its status and body.
async fn list(state: AppState, user: Option<&str>) -> (StatusCode, axum::body::Bytes) {
    let response = ah_rest_server::handlers::sessions::list_sessions_route(
        Extension(TenantContext::default()),
        Extension(ah_local_db::TeamContext::new(
            TenantContext::default(),
            None,
        )),
        State(state),
        Query(FilterQuery {
            per_page: Some(0),
            ..FilterQuery::default()
        }),
        RawQuery(Some(WHOLE_LIST.to_string())),
        caller(user),
    )
    .await
    .unwrap_or_else(|refusal| panic!("the routed list is refused: {refusal:?}"));
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    (status, body)
}

fn rows_read() -> u64 {
    ah_hub_metrics::hub().session_list_rows_read_total.with(&[]).get()
}

fn joins() -> u64 {
    ah_hub_metrics::hub().session_list_joins_total.with(&[]).get()
}

fn items(body: &[u8]) -> usize {
    serde_json::from_slice::<SessionListResponse>(body)
        .expect("a session list")
        .items
        .len()
}

/// HPA-AREQ4 single-flight: six identical lists asked for at once are
/// computed once (one read of the store's rows) and give six identical
/// answers; five of them joined the first.
///
/// Revert check: a list never joins one in flight ("one computation for 6
/// identical lists").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_identical_concurrent_lists_share_one_computation_and_answer_alike() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;
    let (rows_before, joins_before) = (rows_read(), joins());

    let answers = futures::future::join_all((0..6).map(|_| list(state.clone(), None))).await;

    assert_eq!(
        rows_read() - rows_before,
        HISTORY as u64,
        "one computation for 6 identical lists: the store's rows were read once"
    );
    assert_eq!(joins() - joins_before, 5, "five lists joined the first");
    for (status, body) in &answers {
        assert_eq!(*status, StatusCode::OK, "every list answers");
        assert_eq!(body, &answers[0].1, "every list answers the same body");
    }
    assert_eq!(
        items(&answers[0].1),
        HISTORY,
        "the answer is the whole list"
    );
}

/// HPA-AREQ4 single-flight: a list's costs are authorized per caller, so the
/// lists of different callers are never shared. Three callers asking twice
/// each at once: three computations, each shared by its caller's two lists.
///
/// Revert check: the key leaves the caller out ("a computation per caller").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_the_lists_of_different_callers_are_computed_apart() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;
    let (rows_before, joins_before) = (rows_read(), joins());

    let callers = [Some("user-a"), Some("user-b"), None];
    let answers = futures::future::join_all(
        callers
            .iter()
            .flat_map(|user| [list(state.clone(), *user), list(state.clone(), *user)]),
    )
    .await;

    assert_eq!(
        rows_read() - rows_before,
        3 * HISTORY as u64,
        "a computation per caller: three callers, three reads of the store's rows"
    );
    assert_eq!(
        joins() - joins_before,
        3,
        "each caller's second list joined its first"
    );
    for (status, body) in &answers {
        assert_eq!(*status, StatusCode::OK, "every list answers");
        assert_eq!(items(body), HISTORY, "every answer is the whole list");
    }
}

/// HPA-AREQ4 single-flight: a list that fails gives every list that joined
/// it the same error, and nothing is kept: the next list reads again and
/// answers.
///
/// Revert check: a failed answer is kept for the next identical list ("the
/// next list after a failed one reads again").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_failed_list_answers_its_joined_lists_with_its_error_and_the_next_one_reads_again() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;
    // The store's reads fail while the table is away.
    sqlx::query("ALTER TABLE sessions RENAME TO sessions_away")
        .execute(state.db.pool())
        .await
        .expect("move the sessions table away");
    let joins_before = joins();

    let failed = futures::future::join_all((0..4).map(|_| list(state.clone(), None))).await;

    assert!(
        failed[0].0.is_server_error(),
        "the list fails while its table is away (got {})",
        failed[0].0
    );
    for (status, body) in &failed {
        assert_eq!(
            *status, failed[0].0,
            "every joined list answers the same status"
        );
        assert_eq!(
            body, &failed[0].1,
            "every joined list answers the same error"
        );
    }
    assert_eq!(
        joins() - joins_before,
        3,
        "three lists joined the failing one"
    );

    sqlx::query("ALTER TABLE sessions_away RENAME TO sessions")
        .execute(state.db.pool())
        .await
        .expect("bring the sessions table back");
    let rows_before = rows_read();
    let (status, body) = list(state.clone(), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the next list after a failed one reads again and answers"
    );
    assert_eq!(items(&body), HISTORY, "the next list is the whole list");
    assert_eq!(
        rows_read() - rows_before,
        HISTORY as u64,
        "the next list read the rows itself"
    );
}

/// HPA-AREQ4 single-flight: a list that joined another and is then cancelled
/// (its caller went away) does not cancel the list it joined.
///
/// Revert check: a joined list's cancellation cancels the list in flight
/// ("the list answers after a joined waiter is cancelled").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_joined_lists_cancellation_does_not_cancel_the_list_it_joined() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;
    let metrics = ah_hub_metrics::hub();
    let (rows_before, joins_before) = (rows_read(), joins());

    let first = tokio::spawn(list(state.clone(), None));
    // The first list is in flight once it reads.
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while metrics.session_lists_reading.with(&[]).get() < 1.0 {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the first list takes its turn");
    let joined = tokio::spawn(list(state.clone(), None));
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        while joins() == joins_before {
            tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the second list joins the first");
    joined.abort();
    assert!(
        joined.await.is_err_and(|error| error.is_cancelled()),
        "the joined list was cancelled"
    );

    let (status, body) = first.await.expect("the first list's task");
    assert_eq!(
        status,
        StatusCode::OK,
        "the list answers after a joined waiter is cancelled"
    );
    assert_eq!(items(&body), HISTORY, "the first list is the whole list");
    assert_eq!(
        rows_read() - rows_before,
        HISTORY as u64,
        "the rows were read once"
    );
}

/// The `session_list` lines logged, each as its fields.
#[derive(Clone, Default)]
struct ListLines(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

struct Fields<'a>(&'a mut BTreeMap<String, String>);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.insert(
            field.name().to_string(),
            format!("{value:?}").trim_matches('"').to_string(),
        );
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ListLines {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() != ah_hub_metrics::PERF_TARGET {
            return;
        }
        let mut fields = BTreeMap::new();
        event.record(&mut Fields(&mut fields));
        if fields.get("event").map(String::as_str) == Some("session_list") {
            self.0.lock().expect("lines").push(fields);
        }
    }
}

/// HPA-AREQ4: each list that took a turn logs one line (target
/// `ah_hub_perf`, so it reaches the journal) with where its time went: its
/// rows, the rows costed one by one, its wait for a turn, how long it held
/// it, the cost phase and the rest, its read-pool acquisitions and waits,
/// and how many lists joined it. Three identical lists log one line.
///
/// Revert check: no line is logged ("one session_list line for three
/// identical lists").
#[test]
fn test_each_list_that_took_a_turn_logs_one_line_with_where_its_time_went() {
    let lines = ListLines::default();
    let subscriber = tracing_subscriber::registry()
        .with(ah_logging::hub_perf::pool_acquire_layer())
        .with(lines.clone());
    // One thread polls the lists, so the scoped subscriber sees their events.
    let _subscriber = tracing::subscriber::set_default(subscriber);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let dir = tempfile::tempdir().expect("temp dir");
            let state = hub(dir.path()).await;
            insert_history(&state).await;
            let answers =
                futures::future::join_all((0..3).map(|_| list(state.clone(), None))).await;
            assert!(
                answers.iter().all(|(status, _)| *status == StatusCode::OK),
                "the lists answer"
            );
        });

    let lines = lines.0.lock().expect("lines").clone();
    assert_eq!(
        lines.len(),
        1,
        "one session_list line for three identical lists: {lines:?}"
    );
    let line = &lines[0];
    let number = |name: &str| -> u64 {
        line.get(name)
            .unwrap_or_else(|| panic!("the line names {name}: {line:?}"))
            .parse()
            .unwrap_or_else(|_| panic!("{name} is a number: {line:?}"))
    };
    assert_eq!(number("status"), 200, "the line names the answer's status");
    assert_eq!(
        number("rows"),
        HISTORY as u64,
        "the line counts the rows read"
    );
    assert_eq!(
        number("page_rows"),
        HISTORY as u64,
        "the line counts the page's rows"
    );
    assert_eq!(
        number("joined_waiters"),
        2,
        "the line counts the lists that joined"
    );
    assert!(
        number("read_pool_acquisitions") >= 1,
        "the list's read-pool acquisitions: {line:?}"
    );
    for name in [
        "costed_one_by_one",
        "turn_wait_ms",
        "turn_held_ms",
        "costs_ms",
        "rest_ms",
        "read_pool_wait_ms",
        "pool_acquisitions",
        "pool_wait_ms",
    ] {
        number(name);
    }
    assert!(
        number("costs_ms") + number("rest_ms") <= number("turn_held_ms") + 1,
        "the phases split the time the turn was held: {line:?}"
    );
}

/// `GET /api/v1/sessions?<query>` as routed, by the fleet's one principal,
/// with `filters`: its status and body.
async fn list_query(
    state: AppState,
    query: &str,
    filters: FilterQuery,
) -> (StatusCode, axum::body::Bytes) {
    let response = ah_rest_server::handlers::sessions::list_sessions_route(
        Extension(TenantContext::default()),
        Extension(ah_local_db::TeamContext::new(
            TenantContext::default(),
            None,
        )),
        State(state),
        Query(filters),
        RawQuery(Some(query.to_string())),
        caller(None),
    )
    .await
    .unwrap_or_else(|refusal| panic!("the routed list is refused: {refusal:?}"));
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX).await.expect("body");
    (status, body)
}

fn per_page(per_page: u32) -> FilterQuery {
    FilterQuery {
        per_page: Some(per_page),
        ..FilterQuery::default()
    }
}

/// HPA-AREQ4, production's poller burst scaled in time (hff20). Eleven
/// daemons poll the same list while three other queries arrive, and every
/// list outlasts the wait for a turn (here a 300 ms wait, and each list holds
/// its turn 400 ms longer; on production, a 30 s wait and lists of 37-158 s).
/// With the identical lists sharing one computation, the four queries take
/// four of the six turns: no list is shed, exactly four are computed, and
/// every caller gets its own query's answer.
///
/// Revert check: a list never joins one in flight ("no busy answer in a
/// burst of fourteen lists").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_poller_burst_is_answered_without_shedding_by_four_computations() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;
    let pacing = ah_rest_server::handlers::sessions::pace_session_lists_for_tests(
        &state,
        std::time::Duration::from_millis(300),
        std::time::Duration::from_millis(400),
    );

    let polls = (0..11).map(|_| (WHOLE_LIST, per_page(0), HISTORY));
    let others = [("perPage=5", 5_u32), ("perPage=7", 7), ("perPage=9", 9)]
        .into_iter()
        .map(|(query, size)| (query, per_page(size), size as usize));
    let burst: Vec<_> = polls.chain(others).collect();
    let answers = futures::future::join_all(
        burst
            .iter()
            .map(|(query, filters, _)| list_query(state.clone(), query, filters.clone())),
    )
    .await;

    let busy = answers
        .iter()
        .filter(|(status, _)| *status == StatusCode::SERVICE_UNAVAILABLE)
        .count();
    assert_eq!(busy, 0, "no busy answer in a burst of fourteen lists");
    assert_eq!(pacing.computations(), 4, "four queries, four computations");
    for ((query, _, size), (status, body)) in burst.iter().zip(&answers) {
        assert_eq!(*status, StatusCode::OK, "the list {query} answers");
        assert_eq!(
            items(body),
            *size,
            "the list {query} gets its own query's answer"
        );
    }
}

/// HPA-AREQ4 (hff20): the read pool of a SQLite file database opens ten
/// connections at once: six for the lists reading at once, four for the
/// other readers. Nothing overrides its size.
///
/// Revert check: four connections ("the read pool opens ten connections").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_the_read_pool_opens_ten_connections() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    let pool = state.db.read_pool();
    assert_eq!(
        pool.options().get_max_connections(),
        10,
        "the read pool opens ten connections (its size as configured)"
    );
    let mut held = Vec::new();
    for _ in 0..10 {
        held.push(
            tokio::time::timeout(std::time::Duration::from_secs(5), pool.acquire())
                .await
                .expect("the read pool opens ten connections: one more within 5 s")
                .expect("a read-pool connection"),
        );
    }
    assert_eq!(held.len(), 10, "ten read-pool connections held at once");
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), pool.acquire())
            .await
            .is_err(),
        "an eleventh waits: the pool holds ten, no more"
    );
}
