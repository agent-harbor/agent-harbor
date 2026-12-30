// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! A session-list page read by offset costs its own rows
//! (`specs/REST-Service/API.md` HPA-AREQ4, hotfix hff15).
//!
//! Production hff12, 2026-12-04: a page that starts past the first sessions
//! (`offset`, or `page` > 1) read the list's whole prefix up to its end,
//! decoding and merging every row before it, then cut its own rows from it.
//! Every daemon's lifecycle resync pages the hub's list by offset, so one
//! resync of 20,000 sessions in pages of 200 decoded about a million rows.
//!
//! Here a hub-shaped server (single-user, a recordings directory, no
//! recording-only session) holds 20,000 sessions of mixed statuses, some
//! started in the same second. A page at offset 0,
//! 200 and 19,800 is the same page cut from the whole list (`perPage=0`,
//! which always reads the prefix): the same sessions, in the same order,
//! with the same fields, and the same `total`. A page past the first one
//! decodes only its own rows (`ah_hub_session_list_rows_read_total`). A
//! status-filtered page, outside the window's conditions, still reads its
//! prefix and is still right.
//!
//! # Mocks
//!
//! None: the real handler over a real SQLite database.

use std::io::Write as _;
use std::path::PathBuf;

use ah_local_db::TenantContext;
use ah_rest_api_contract::{FilterQuery, Session};
use ah_rest_server::ServerConfig;
use ah_rest_server::dependencies::DefaultServerDependencies;
use ah_rest_server::state::AppState;
use axum::Extension;
use axum::extract::{Query, State};

const HISTORY: usize = 20_000;
const PER_PAGE: u32 = 200;
/// The statuses the history cycles through.
const STATUSES: [&str; 5] = ["completed", "failed", "interrupted", "running", "cancelled"];

struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-rest-server-session-list-offset-window");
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

/// When session `index` started: one second apart, newest first. Every
/// 97th shares its neighbour's second (a tie the id decides). Every row has
/// a start: `sessions.started_at` is `NOT NULL`.
fn started_at(index: usize) -> String {
    let second = if index % 97 == 1 { index - 1 } else { index };
    let base = chrono::DateTime::parse_from_rfc3339("2026-11-20T00:00:00+00:00").expect("base");
    (base - chrono::Duration::seconds(i64::try_from(second).expect("small"))).to_rfc3339()
}

/// The history, in one transaction, as the store writes its rows.
async fn insert_history(state: &AppState) {
    let mut tx = state.db.pool().begin().await.expect("begin");
    for index in 0..HISTORY {
        sqlx::query(
            "INSERT INTO sessions (id, org_id, status, started_at, ended_at) VALUES (?, ?, ?, ?, ?)",
        )
        .bind(format!("history-{index:05}"))
        .bind(ah_local_db::DEFAULT_TENANT_ID)
        .bind(STATUSES[index % STATUSES.len()])
        .bind(started_at(index))
        .bind(started_at(index))
        .execute(&mut *tx)
        .await
        .expect("insert a session row");
    }
    tx.commit().await.expect("commit");
}

/// `GET /api/v1/sessions` with `filters`: the sessions and the total.
async fn list(state: &AppState, filters: FilterQuery) -> (Vec<Session>, u32) {
    let response = ah_rest_server::handlers::sessions::list_sessions(
        Extension(TenantContext::default()),
        Extension(ah_local_db::TeamContext::new(
            TenantContext::default(),
            None,
        )),
        State(state.clone()),
        Query(filters),
        axum::http::Extensions::new(),
    )
    .await
    .unwrap_or_else(|refusal| panic!("the list is refused: {refusal:?}"))
    .0;
    (
        response.items,
        response.total.expect("the list counts its sessions"),
    )
}

fn rows_read() -> u64 {
    ah_hub_metrics::hub().session_list_rows_read_total.with(&[]).get()
}

fn page_at(offset: u32) -> FilterQuery {
    FilterQuery {
        per_page: Some(PER_PAGE),
        offset: Some(offset),
        ..FilterQuery::default()
    }
}

/// The sessions as JSON, for a comparison of every field.
fn as_json(sessions: &[Session]) -> serde_json::Value {
    serde_json::to_value(sessions).expect("sessions as JSON")
}

/// HPA-AREQ4: a page read by offset is the same page the whole list gives,
/// and decodes only its own rows.
///
/// Revert check: no window in `list_sessions` (`session_list_window_skip`
/// always `None`): the pages are still equal, but the page at 19,800 decodes
/// 20,000 rows and the bound fails ("an offset page decoded only its own
/// rows").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_an_offset_page_equals_the_whole_lists_cut_and_reads_only_its_rows() {
    let mut log = TestLog::new("offset-window");
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;

    let (whole, whole_total) = list(
        &state,
        FilterQuery {
            per_page: Some(0),
            ..FilterQuery::default()
        },
    )
    .await;
    assert_eq!(whole.len(), HISTORY, "the whole list holds every session");
    assert_eq!(whole_total as usize, HISTORY);

    for offset in [0_u32, 200, 19_800] {
        let before = rows_read();
        let (page, total) = list(&state, page_at(offset)).await;
        let read = rows_read() - before;
        log.line(format!(
            "offset {offset}: {} sessions, {read} rows read",
            page.len()
        ));
        let start = offset as usize;
        let cut = &whole[start..start + PER_PAGE as usize];
        assert_eq!(
            page.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
            cut.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
            "the page at offset {offset} lists the whole list's sessions there, in its order"
        );
        assert_eq!(
            as_json(&page),
            as_json(cut),
            "the page at offset {offset} shows every field as the whole list does"
        );
        assert_eq!(
            total, whole_total,
            "the total counts the whole list at offset {offset}"
        );
        assert_eq!(
            read,
            u64::from(PER_PAGE),
            "an offset page decoded only its own rows (offset {offset}, read {read})"
        );
    }

    // A page number is an offset too.
    let before = rows_read();
    let (page, _) = list(
        &state,
        FilterQuery {
            page: Some(100),
            per_page: Some(PER_PAGE),
            ..FilterQuery::default()
        },
    )
    .await;
    assert_eq!(as_json(&page), as_json(&whole[19_800..20_000]), "page 100");
    assert_eq!(
        rows_read() - before,
        u64::from(PER_PAGE),
        "page 100 read its own rows"
    );
}

/// HPA-AREQ4: a page outside the window's conditions (here a status filter,
/// which the recordings may reconcile) reads its prefix as before and is
/// still the filtered list's cut.
///
/// Revert check: the window taken whatever the filters
/// (`session_list_window_skip` ignoring `status` and the full
/// reconciliation): the window is read from unfiltered rows, which the
/// recordings' reconciliation then filters, and the page is wrong ("the
/// filtered list's cut").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_status_filtered_offset_page_reads_its_prefix_and_is_right() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;

    let filtered = |per_page: u32, offset: Option<u32>| FilterQuery {
        status: Some("completed".to_string()),
        per_page: Some(per_page),
        offset,
        ..FilterQuery::default()
    };
    let (whole, whole_total) = list(&state, filtered(0, None)).await;
    assert_eq!(whole.len(), HISTORY / STATUSES.len());

    let before = rows_read();
    let (page, total) = list(&state, filtered(PER_PAGE, Some(2_000))).await;
    let read = rows_read() - before;
    assert_eq!(
        as_json(&page),
        as_json(&whole[2_000..2_200]),
        "the filtered list's cut"
    );
    assert_eq!(total, whole_total);
    assert!(
        read > u64::from(PER_PAGE),
        "a status-filtered page read its prefix, not a window (read {read})"
    );
}

/// HPA-AREQ4: a session list takes no main-pool connection. Here the test
/// holds every connection of the main pool (as production's saturated pool,
/// 10 of 10 in use with about 25 waiting, held them) while a list from the
/// store, an offset page and a list from the roster of active sessions
/// answer, each within 5 s.
///
/// Revert check: the list's store reads on the main pool again
/// (`list_session_rows` with `db_session_store`): the list waits for a
/// connection and the bound fails ("a list waited for a main-pool
/// connection").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_session_list_answers_while_the_main_pool_is_exhausted() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;
    // The lists' first reads warm what they cache (the newest recordings),
    // as on a running hub.
    list(&state, FilterQuery::default()).await;

    let pool = state.db.pool();
    let size = pool.options().get_max_connections();
    let mut held = Vec::new();
    for _ in 0..size {
        held.push(
            tokio::time::timeout(std::time::Duration::from_secs(10), pool.acquire())
                .await
                .expect("a main-pool connection within 10 s")
                .expect("a main-pool connection"),
        );
    }
    for filters in [
        FilterQuery::default(),
        page_at(19_800),
        FilterQuery {
            status: Some("running".to_string()),
            ..FilterQuery::default()
        },
    ] {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            list(&state, filters.clone()),
        )
        .await
        .unwrap_or_else(|_| {
            panic!("a list waited for a main-pool connection (all {size} held): {filters:?}")
        });
    }
    drop(held);
}

/// HPA-AREQ4: at most six session lists read at once (hotfix hff20; two in
/// hff15); the others wait for their turn holding no connection, so a reader
/// of the read pool (ten connections, four of them for search, token
/// introspection and the watch cards) still gets one while eight lists are
/// asked for at once. The lists here are called directly, not routed, so
/// none joins another (single-flight is the route's).
///
/// Revert check: eight turns (`SESSION_LISTS_AT_ONCE` = 8): more than six
/// lists read at once ("at most six lists read at once").
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn test_at_most_six_session_lists_read_at_once_and_the_read_pool_stays_free() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;
    let metrics = ah_hub_metrics::hub();
    let reading = || metrics.session_lists_reading.with(&[]).get();
    let waits_before = metrics.session_list_waits_total.with(&[]).get();
    let whole = || FilterQuery {
        per_page: Some(0),
        ..FilterQuery::default()
    };

    let lists = tokio::spawn({
        let state = state.clone();
        async move {
            futures::future::join_all((0..8).map(|_| list(&state, whole()))).await;
        }
    });
    let rows_held = || metrics.session_list_rows_in_flight.with(&[]).get();
    let mut most = 0.0_f64;
    let mut most_rows = 0.0_f64;
    let mut read_pool_waits = Vec::new();
    // The wait is bounded: a wrong bound fails the test instead of hanging it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(45);
    while !lists.is_finished() {
        assert!(
            std::time::Instant::now() < deadline,
            "the eight lists answer within 45 s (most seen reading at once: {most})"
        );
        most = most.max(reading());
        // Checked as soon as it is seen: a list past the sixth fails here,
        // not after eight whole-table lists have answered.
        assert!(most <= 6.0, "at most six lists read at once (seen {most})");
        most_rows = most_rows.max(rows_held());
        let started = std::time::Instant::now();
        let connection = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            state.db.read_pool().acquire(),
        )
        .await
        .expect("a read-pool connection within 1 s while eight lists run")
        .expect("a read-pool connection");
        read_pool_waits.push(started.elapsed());
        drop(connection);
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    lists.await.expect("the lists answer");

    assert!(
        metrics.session_list_waits_total.with(&[]).get() > waits_before,
        "the lists beyond six waited for their turn"
    );
    assert!(
        !read_pool_waits.is_empty(),
        "the read pool was tried while the lists ran"
    );
    // The rows the lists held are counted while they run, and released
    // when they answer.
    assert!(
        most_rows >= HISTORY as f64,
        "a whole-table list's rows are counted as held (most seen {most_rows})"
    );
    assert_eq!(rows_held(), 0.0, "no rows are held once the lists answered");
}

/// HPA-AREQ4: a background reader reads only the sessions in its status.
/// The paused-process retirer (`paused_by_budget`) and the eager upgrade
/// check (`running`) list the store's sessions by status every 30 s; each
/// pass read and decoded the whole store (here 20,000 rows) to filter it in
/// memory. A pass now reads the matching rows only, and lists exactly the
/// sessions the database holds in that status.
///
/// Revert check: the store's `list_sessions` reads every row again (no
/// status branch): the rows read are not the matching ones ("a pass read
/// only the sessions in its status").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_a_background_pass_reads_only_the_sessions_in_its_status() {
    let dir = tempfile::tempdir().expect("temp dir");
    let state = hub(dir.path()).await;
    insert_history(&state).await;

    for status in ["running", "paused_by_budget"] {
        let expected = (0..HISTORY)
            .filter(|index| STATUSES[index % STATUSES.len()] == status)
            .map(|index| format!("history-{index:05}"))
            .collect::<std::collections::BTreeSet<_>>();
        let before = rows_read();
        let listed = state
            .session_store
            .list_sessions(&FilterQuery {
                status: Some(status.to_string()),
                ..FilterQuery::default()
            })
            .await
            .expect("a pass lists the sessions");
        let read = rows_read() - before;
        let listed = listed
            .into_iter()
            .map(|session| session.id)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            listed, expected,
            "a pass lists exactly the {status} sessions"
        );
        assert_eq!(
            read,
            expected.len() as u64,
            "a pass read only the sessions in its status ({status}: read {read})"
        );
    }
}

/// HPA-AREQ4 / production WAL incident (2026-12-30): a page read by offset
/// must cost its own rows even when the server holds recordings whose
/// sessions are already persisted. Such a session is a legacy-recording
/// *candidate*, but it already has a store row, so the legacy-recording
/// append adds nothing and the store's window is the whole page. Before the
/// fix any non-empty candidate set made the window decline, so a late page
/// read the whole prefix again (~20,000 rows); on the hub that kept the main
/// pool's write connections busy and the WAL from folding.
///
/// The three recorded sessions are persisted through the store's own insert
/// (a full `SessionRecord`, as `rest_sessions_legacy_metadata.rs` does), not
/// raw SQL, so the window guard finds them persisted by the SAME
/// `existing_session_ids_for_team` the real hub uses — the fix cannot be
/// green only in the test. Their recordings and their rows share a start
/// older than any bulk row, so recording reconciliation moves nothing and
/// they sort to the end, outside the page under test; the page and the whole
/// list's cut are then identical and the ONLY difference the fix makes is the
/// rows read.
///
/// Revert check: the window's `store_rows_only` argument back to
/// `legacy_candidates.is_empty()` (sessions.rs): the page at 19,800 decodes
/// ~20,003 rows and the bound fails ("an offset page with persisted
/// recordings decoded only its own rows").
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_an_offset_page_with_persisted_recordings_reads_only_its_rows() {
    use ah_local_db::SessionStore as DbStore;

    let _log = TestLog::new("offset-window-persisted-recordings");
    let dir = tempfile::tempdir().expect("temp dir");

    // Recordings written BEFORE the server state, as a hub started over
    // existing recordings: the start-up backfill (`catch_up`) summarizes
    // them. Their sessions are ALSO persisted below, so each is a
    // legacy-recording candidate that already has a store row — the case the
    // window must still read by offset.
    let recordings = dir.path().join("recordings");
    std::fs::create_dir_all(&recordings).expect("recordings dir");
    let recorded_ids: Vec<String> = (0..3).map(|i| format!("recorded-{i:05}")).collect();
    for session_id in &recorded_ids {
        write_listable_recording(&recordings, session_id);
    }

    let state = hub(dir.path()).await;
    insert_history(&state).await;

    // Persist each recorded session through the store's own insert with a
    // full record. `RECORDING_STARTED_AT_MS` is the recordings' own start
    // (the metadata event's second), older than every bulk row, so the row
    // and its recording agree and reconciliation leaves it last.
    const RECORDING_STARTED_AT_MS: i64 = 1_700_000_000_000;
    let tenant = ah_local_db::TenantContext::default();
    let store = DbStore::new(state.db.pool(), &tenant);
    for (index, session_id) in recorded_ids.iter().enumerate() {
        store
            .insert(&recorded_session_record(
                session_id,
                STATUSES[index % STATUSES.len()],
                RECORDING_STARTED_AT_MS,
            ))
            .await
            .expect("persist a recorded session through the store");
    }

    ah_rest_server::recording_summaries::catch_up(&state)
        .await
        .expect("summaries of the recordings written before the server started");

    // The two sides of the window guard, by the production comparison: the
    // candidates the recordings offer, and the ids the store already holds
    // for this tenant/team. Printed in full so a green run shows the fix is
    // not a test-only artifact — `existing_session_ids_for_team` recognizes
    // every candidate under the hub's own org, team and id format.
    let existing = state
        .session_store
        .existing_session_ids_for_team(&recorded_ids, ah_local_db::DEFAULT_TENANT_ID, None, true)
        .await
        .expect("the store's existence query");
    let all_persisted = recorded_ids.iter().all(|id| existing.contains(id));
    eprintln!(
        "window-guard sides: tenant/org={:?} team=None id_format=plain-string candidates={recorded_ids:?} existing_session_ids_for_team={existing:?} all_persisted={all_persisted}",
        ah_local_db::DEFAULT_TENANT_ID
    );
    assert!(
        all_persisted,
        "every recording candidate must be persisted for the window guard to open (candidates {recorded_ids:?}, store holds {existing:?})"
    );

    let total_rows = HISTORY + recorded_ids.len();
    let (whole, whole_total) = list(
        &state,
        FilterQuery {
            per_page: Some(0),
            ..FilterQuery::default()
        },
    )
    .await;
    assert_eq!(
        whole.len(),
        total_rows,
        "the whole list holds every persisted session once (no recording-only duplicate)"
    );
    // The recorded sessions sort to the very end (their older recording
    // start), outside the page under test; their order among themselves (the
    // id tie-break on a shared second) does not matter.
    let tail: std::collections::HashSet<&str> =
        whole[HISTORY..].iter().map(|session| session.id.as_str()).collect();
    let expected_tail: std::collections::HashSet<&str> =
        recorded_ids.iter().map(String::as_str).collect();
    assert_eq!(
        tail, expected_tail,
        "the recorded sessions sort last, outside the tested window"
    );

    let before = rows_read();
    let (page, total) = list(&state, page_at(19_800)).await;
    let read = rows_read() - before;
    eprintln!(
        "offset 19800 with persisted recordings: {} sessions, {read} rows read",
        page.len()
    );

    let cut = &whole[19_800..20_000];
    assert_eq!(
        page.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
        cut.iter().map(|session| session.id.as_str()).collect::<Vec<_>>(),
        "the page is the whole list's cut even with persisted recordings present"
    );
    assert_eq!(
        as_json(&page),
        as_json(cut),
        "every field matches the whole list's cut"
    );
    assert_eq!(total, whole_total, "the total counts the whole list");
    assert_eq!(
        read,
        u64::from(PER_PAGE),
        "an offset page with persisted recordings decoded only its own rows (read {read})"
    );
}

/// A full persisted `SessionRecord` as the store writes one (the shape
/// `rest_sessions_legacy_metadata.rs` persists), so the recording's session
/// is a legacy-recording candidate the store already holds.
fn recorded_session_record(
    session_id: &str,
    status: &str,
    started_at_ms: i64,
) -> ah_local_db::SessionRecord {
    let started_at = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(started_at_ms)
        .expect("started timestamp")
        .to_rfc3339();
    ah_local_db::SessionRecord {
        id: session_id.to_string(),
        task_id: None,
        role: None,
        project_id: Some("offset-window-recorded".to_string()),
        repo_id: None,
        workspace_id: None,
        agent_id: None,
        runtime_id: None,
        multiplexer_kind: None,
        mux_session: None,
        mux_window: None,
        pane_left: None,
        pane_right: None,
        pid_agent: None,
        status: status.to_string(),
        log_path: None,
        workspace_path: Some("/home/me/.cache/ah/git-worktrees/persisted".to_string()),
        started_at,
        ended_at: None,
        agent_config: None,
        runtime_config: None,
        parent_session_ids: None,
        continues_from: None,
        forked_from_session_id: None,
        forked_from_moment_id: None,
        forked_from_snapshot_id: None,
        agentharborfs_branch_id: None,
        base_snapshot_id: None,
        head_snapshot_id: None,
        starting_point_selection_kind: None,
        starting_point_artifact_identity: None,
        starting_point_fallback_reason: None,
        associated_account: None,
        associated_provider: None,
        account_lineage: Vec::new(),
        effective_allowed_providers: None,
        effective_allowed_accounts: None,
        history_exposed_repositories: Vec::new(),
        priority: Default::default(),
        origin_front_end: Default::default(),
        governing_data_sources: Vec::new(),
    }
}

/// Write a minimal listable recording for `session_id` under `recordings`: a
/// `session_metadata` orchestration event and a running status, as a
/// reviewer's launcher emits at session start. Enough for the summaries fold
/// to count the recording listable (an agent event, not stalled).
fn write_listable_recording(recordings: &std::path::Path, session_id: &str) {
    use ah_core::EventStoragePolicy;
    use ah_domain_types::{AgentChoice, AgentSoftware, AgentSoftwareBuild};
    use ah_rest_api_contract::SessionEvent;
    use ah_rest_api_contract::types::{SessionOrchestrationEvent, SessionStatus};
    use ah_rest_server::ahr_events::AhrEventWriterRegistry;
    use serde_json::json;

    let agent = AgentChoice {
        agent: AgentSoftwareBuild {
            software: AgentSoftware::Claude,
            version: "latest".to_string(),
        },
        model: "default".to_string(),
        count: 1,
        settings: Default::default(),
        display_name: None,
        acp_stdio_launch_command: None,
        tier: None,
    };
    let registry =
        AhrEventWriterRegistry::new(recordings.to_path_buf(), EventStoragePolicy::AhrOnly);
    let payload = json!({
        "agent": agent,
        "workspace_path": "/home/me/.cache/ah/git-worktrees/persisted",
    });
    let metadata_event = SessionEvent::Orchestration(SessionOrchestrationEvent {
        kind: b"session_metadata".to_vec(),
        target_session_id: Some(session_id.as_bytes().to_vec()),
        description: Some(b"Agent Harbor foreground session metadata".to_vec()),
        payload: Some(serde_json::to_vec(&payload).expect("serialize metadata payload")),
        timestamp: 1_700_000_000,
    });
    registry
        .write_event(session_id, &metadata_event, 0)
        .expect("write session_metadata event");
    let status_event = SessionEvent::status(SessionStatus::Running, 1_700_000_001_000);
    registry.write_event(session_id, &status_event, 1).expect("write status event");
    registry.flush_session(session_id);
}
