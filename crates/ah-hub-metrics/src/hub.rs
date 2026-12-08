// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's metric set. The names and labels are a contract with the fleet's
//! observability (metacraft-pm `infrastructure/fleet-observability.md` §4.7,
//! infra `docs/Hub-Profiling-Agent-Harbor-Handoff.md`): its scrape job,
//! recording rules and dashboards use them as they are, so a rename here is a
//! change there first.

use crate::registry::{Collectors, Counter, Family, Gauge, Histogram, Render, SecondsCounter};

/// `ah_hub_http_request_duration_seconds`: 5 ms .. 60 s, with 1 and 2.5 ms
/// below so that the append target (p50 2 ms) is visible.
pub const HTTP_DURATION_BOUNDS: &[f64] = &[
    0.001, 0.0025, 0.005, 0.01, 0.02, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
];
/// `ah_hub_runtime_watchdog_lateness_seconds`: 1 ms .. 30 s.
pub const LATENESS_BOUNDS: &[f64] = &[
    0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];
/// Pool acquisition: 0.5 ms .. 30 s (the main pool's acquire timeout).
pub const ACQUIRE_BOUNDS: &[f64] = &[
    0.0005, 0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];
/// Commits and checkpoints: 0.5 ms .. 10 s.
pub const DB_WRITE_BOUNDS: &[f64] = &[
    0.0005, 0.001, 0.0025, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];
/// Rows per fold-writer transaction (its cap is 64).
pub const ROWS_BOUNDS: &[f64] = &[1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0];
/// Background jobs: 10 ms .. 30 min.
pub const JOB_BOUNDS: &[f64] = &[
    0.01, 0.05, 0.1, 0.5, 1.0, 5.0, 10.0, 30.0, 60.0, 300.0, 900.0, 1800.0,
];
/// Process-table walks: 0.1 ms .. 1 s.
pub const WALK_BOUNDS: &[f64] = &[0.0001, 0.0005, 0.001, 0.005, 0.01, 0.05, 0.1, 0.5, 1.0];
/// How far, in producer sequence numbers, a direct session's recorded mirror
/// lies past its stored row's anchor (HF-gap-read-from-offset).
pub const MIRROR_SKEW_BOUNDS: &[f64] = &[
    0.0,
    1.0,
    4.0,
    16.0,
    64.0,
    256.0,
    1024.0,
    4096.0,
    16384.0,
    65536.0,
    262_144.0,
    1_048_576.0,
];
/// Event-stream catch-up waits and holds (HF-catch-up-queue): 10 ms .. 1 h.
pub const CATCH_UP_BOUNDS: &[f64] = &[
    0.01, 0.1, 1.0, 5.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1200.0, 1800.0, 3600.0,
];

/// The labels of the session-list metrics (HPA-AREQ4), in order.
pub const SESSION_LIST_LABELS: &[&str] = &["per_page_bucket", "status_filter", "path", "offset"];

/// Every metric the hub exports.
pub struct HubMetrics {
    // HTTP (the handoff's names).
    pub http_requests_total: Family<Counter>,
    pub http_request_duration_seconds: Family<Histogram>,
    pub http_requests_in_flight: Family<Gauge>,
    // SQLite pools and the connection budget (the handoff's names).
    pub db_pool_connections: Family<Gauge>,
    pub db_pool_max_connections: Family<Gauge>,
    pub db_pool_acquire_duration_seconds: Family<Histogram>,
    pub db_pool_acquire_timeouts_total: Family<Counter>,
    pub db_budget_in_flight: Family<Gauge>,
    pub db_budget_limit: Family<Gauge>,
    pub db_admission_shed_total: Family<Counter>,
    pub db_commit_duration_seconds: Family<Histogram>,
    pub db_checkpoint_duration_seconds: Family<Histogram>,
    /// HF10: the WAL file's size after each checkpoint, by pool.
    pub db_wal_bytes: Family<Gauge>,
    /// HF10: the last checkpoint's frames, by pool, mode and `frames`
    /// (`log`: in the WAL; `checkpointed`: copied back).
    pub db_checkpoint_frames: Family<Gauge>,
    /// HF10: checkpoints that could not complete (`busy`), by pool and mode.
    pub db_checkpoint_busy_total: Family<Counter>,
    /// HF10: WAL resets, by pool and outcome (`ok`, `busy`, `error`).
    pub db_wal_resets_total: Family<Counter>,
    /// HF10: when the WAL was last reset, Unix seconds, by pool.
    pub db_wal_last_reset_seconds: Family<Gauge>,
    /// HF10c: how long the checkpointer waits before trying a reset again
    /// after a busy one, seconds (0: no backoff), by pool.
    pub db_wal_reset_backoff_seconds: Family<Gauge>,
    // Recording appends (HHP-M5).
    pub append_step_duration_seconds: Family<Histogram>,
    // The recording-summary fold writer, SQLite's other writer beside the
    // appends' group commits (HHP-M5).
    pub fold_commit_duration_seconds: Family<Histogram>,
    pub fold_commit_hold_seconds: Family<Histogram>,
    pub fold_commit_rows: Family<Histogram>,
    // The appends' high-water-mark group committer, totals since start,
    // read at scrape time.
    pub group_commits_total: Family<Counter>,
    pub group_commit_bumps_total: Family<Counter>,
    pub group_commit_seconds_total: Family<SecondsCounter>,
    // The runtime.
    pub runtime_watchdog_lateness_seconds: Family<Histogram>,
    pub runtime_stalls_total: Family<Counter>,
    pub runtime_workers: Family<Gauge>,
    pub runtime_alive_tasks: Family<Gauge>,
    pub runtime_global_queue_depth: Family<Gauge>,
    pub runtime_worker_busy_seconds_total: Family<Gauge>,
    // Jobs.
    pub job_duration_seconds: Family<Histogram>,
    // The hot paths' known costs (HHP audit X1, X2).
    pub history_loads_total: Family<Counter>,
    /// For every mirror a direct session's catch-up pairs with its stored
    /// row, the largest producer number read so far minus the row's anchor
    /// (HF-gap-read-from-offset: the look-back `W` is tuned from it).
    pub gap_read_mirror_skew: Family<Histogram>,
    /// Recorded events a direct session's read from zero met below one read
    /// before them (HF-gap-read-from-offset: reads from the look-back stay
    /// off until this stays at zero for 48 hours).
    pub gap_read_out_of_order_total: Family<Counter>,
    /// Direct sessions' catch-ups read from zero with a cursor while reads
    /// from the look-back are off, by what a read from the look-back would
    /// have done: `from_offset`, or the reason it would have fallen back
    /// (`ambiguous_mirror`, `lookback_exceeded`).
    pub gap_read_shadow_total: Family<Counter>,
    /// Session-events streams served from the session's stored history (the
    /// legacy path) because the session's topic could not serve them, by
    /// reason: `no_topic`, or why the topic serves from history only
    /// (`HistoryOnlyReason`: `gap`, `source_changed`, `producer_restarted`,
    /// `unnumbered`) (HF-replay-filter).
    pub event_stream_history_replays_total: Family<Counter>,
    /// A session request's resolution in the caller's tenant, by caller and
    /// by what answered it (HPA-AREQ4: authorizing reads no history).
    pub tenant_session_resolutions_total: Family<Counter>,
    pub history_load_events_total: Family<Counter>,
    /// Bounded reads of a session's history gap, and the events they read
    /// (HHP-M6: a topic's catch-up from a cursor).
    pub history_gap_reads_total: Family<Counter>,
    pub history_gap_read_events_total: Family<Counter>,
    /// How a store-numbered topic's catch-up read its gap (HHP-M6):
    /// `ranged` (pages from the store's key), `unnumbered` (its recording
    /// holds uploads the store did not number: history-only), `unknown`
    /// (the whole history, once).
    pub history_gap_sources_total: Family<Counter>,
    /// The background catch-ups of drifted wait rows a watch card's read
    /// saw (HHP-M6), the rows they wrote, and their time in milliseconds.
    pub wait_state_catch_ups_total: Family<Counter>,
    pub wait_state_catch_up_rows_total: Family<Counter>,
    pub wait_state_catch_up_ms_total: Family<Counter>,
    /// `GET /api/v1/sessions` once answered, and its time, by
    /// `per_page_bucket` (`0`, `<=50`, `<=200`, `>200`), `status_filter`,
    /// `path` (`roster`, `store`) and `offset` (a daemon's lifecycle resync
    /// pages by offset): the request mix (REST-Service/API.md HPA-AREQ4).
    pub session_list_requests_total: Family<Counter>,
    pub session_list_request_duration_seconds: Family<Histogram>,
    /// The persisted rows session lists decoded and merged (HPA-AREQ4): an
    /// offset page costs its own rows, never the ones before it.
    pub session_list_rows_read_total: Family<Counter>,
    /// Session lists that waited for their turn (at most two read at once,
    /// HPA-AREQ4), the time they waited, and the lists reading now.
    pub session_list_waits_total: Family<Counter>,
    pub session_list_wait_seconds: Family<Histogram>,
    pub session_lists_reading: Family<Gauge>,
    /// Session lists answered by joining an identical list already in
    /// flight (single-flight, HPA-AREQ4): they took no turn and read nothing.
    pub session_list_joins_total: Family<Counter>,
    /// The persisted rows session lists hold decoded right now, from the
    /// store's read to the list's answer: attributes a memory spike to lists
    /// (HPA-AREQ4; production's 11:57Z spike to 10.35 GB, 2026-12-04).
    pub session_list_rows_in_flight: Family<Gauge>,
    /// The resync frames the session lifecycle feed sent, by `reason`
    /// (HPA-AREQ4): each one makes a daemon read the whole session list.
    pub lifecycle_feed_resyncs_total: Family<Counter>,
    pub process_walks_total: Family<Counter>,
    pub process_walk_duration_seconds: Family<Histogram>,
    // Active-session topics (HHP-M4).
    pub topic_history_only_total: Family<Counter>,
    pub event_stream_cursor_ahead_total: Family<Counter>,
    pub topic_renumbers_total: Family<Counter>,
    pub topic_lagged_subscriptions_total: Family<Counter>,
    // The roster of active sessions (HHP-M3).
    pub roster_seed_fallbacks_total: Family<Counter>,
    // The startup facts' watcher (HHP-M3, `wait_facts_watch`).
    pub wait_facts_dropped_total: Family<Counter>,
    pub wait_facts_watched: Family<Gauge>,
    pub wait_facts_watch_tick_seconds: Family<Histogram>,
    // The ended-card cache (HHP-M3, `ended_cards`).
    pub ended_cards_lookups_total: Family<Counter>,
    pub ended_cards_dropped_total: Family<Counter>,
    // The account limits' in-memory view (R4; 0.6.18 HF-al-view).
    pub account_limits_view_rebuilds_total: Family<Counter>,
    pub account_limits_view_wait_seconds: Family<Histogram>,
    pub account_limits_view_probes_total: Family<Counter>,
    pub account_limits_view_stale_serves_total: Family<Counter>,
    pub ended_cards_unchanged_writes_total: Family<Counter>,
    pub ended_cards_entries: Family<Gauge>,
    // The cache-warmth tracker's size (0.6.18 HF-warmth2).
    pub cache_warmth_tracked_sessions: Family<Gauge>,
    pub cache_warmth_tracked_requests: Family<Gauge>,
    pub cache_warmth_allocator_trims_total: Family<Counter>,
    pub cache_warmth_install_queue_depth: Family<Gauge>,
    pub cache_warmth_install_queue_events: Family<Gauge>,
    pub allocator_trim_seconds: Family<Histogram>,
    pub allocator_trims_skipped_total: Family<Counter>,
    // The session store's in-memory event cache (HF-mem, 0.6.18).
    pub session_event_cache_sessions: Family<Gauge>,
    pub session_event_cache_events: Family<Gauge>,
    // The wait-state backfill's narrow eager pass and its lazy queue
    // (0.6.18 HF-waitstate).
    pub wait_state_lazy_queued: Family<Gauge>,
    pub wait_state_lazy_total: Family<Counter>,
    pub wait_state_operator_wait_checks_total: Family<Counter>,
    pub wait_state_operator_wait_check_bytes_total: Family<Counter>,
    pub wait_state_sweep_sessions: Family<Gauge>,
    // history.sqlite's segment upgrade and its writes (0.6.18 HF-history-wal).
    pub history_segment_upgrade_records: Family<Gauge>,
    // history.sqlite's interrupted segment-index rebuild, finished in the
    // background (0.6.18 HF-reindex).
    pub history_segment_reindex_records: Family<Gauge>,
    pub history_segment_reindex_bytes: Family<Gauge>,
    pub history_write_failures_total: Family<Counter>,
    // history.sqlite's 4-connection pool: acquires that timed out, by caller
    // (0.6.18 HF-pool-timeouts).
    pub history_pool_timeouts_total: Family<Counter>,
    // Whole-entry session-index rebuilds by cause, and the background
    // catch-up's backlog (0.6.18 HF-append-requeue).
    pub session_index_rebuilds_total: Family<Counter>,
    pub session_index_rebuilds_skipped_total: Family<Counter>,
    pub session_index_backlog_entries: Family<Gauge>,
    pub session_index_backlog_bytes: Family<Gauge>,
    /// Event-stream catch-ups that hold a gap's history now (0.6.18
    /// HF-catch-up-bound): at most `HELD_CATCH_UPS` at once.
    pub event_stream_held_catch_ups: Family<Gauge>,
    /// Event-stream catch-ups waiting for a hold now, how long each waited
    /// (`outcome`: `taken`, `gone`), and how long each held one (`reason`:
    /// `done`, `error`, `disconnect`) (HF-catch-up-queue).
    pub event_stream_catch_up_waiters: Family<Gauge>,
    pub event_stream_catch_up_wait_seconds: Family<Histogram>,
    pub event_stream_catch_up_held_seconds: Family<Histogram>,
    /// Sampling callbacks run before each render.
    pub collectors: Collectors,
}

impl HubMetrics {
    fn new() -> Self {
        Self {
            http_requests_total: Family::new(
                "ah_hub_http_requests_total",
                "HTTP requests answered, by matched route template; a stream counts when it ends.",
                &["method", "route", "status_class"],
                Counter::default,
            ),
            http_request_duration_seconds: Family::new(
                "ah_hub_http_request_duration_seconds",
                "Time from a request's arrival to its response head, by matched route template.",
                &["method", "route"],
                || Histogram::new(HTTP_DURATION_BOUNDS),
            ),
            http_requests_in_flight: Family::new(
                "ah_hub_http_requests_in_flight",
                "Requests whose response has not finished, open streams included.",
                &["route"],
                Gauge::default,
            ),
            db_pool_connections: Family::new(
                "ah_hub_db_pool_connections",
                "Connections of each database pool, by state (in_use, idle).",
                &["pool", "state"],
                Gauge::default,
            ),
            db_pool_max_connections: Family::new(
                "ah_hub_db_pool_max_connections",
                "The configured maximum size of each database pool.",
                &["pool"],
                Gauge::default,
            ),
            db_pool_acquire_duration_seconds: Family::new(
                "ah_hub_db_pool_acquire_duration_seconds",
                "Time to acquire a pooled database connection.",
                &["pool", "workload"],
                || Histogram::new(ACQUIRE_BOUNDS),
            ),
            db_pool_acquire_timeouts_total: Family::new(
                "ah_hub_db_pool_acquire_timeouts_total",
                "Connection acquisitions that hit the pool's acquire timeout.",
                &["pool", "workload"],
                Counter::default,
            ),
            db_budget_in_flight: Family::new(
                "ah_hub_db_budget_in_flight",
                "Connection-budget permits held, by workload.",
                &["workload"],
                Gauge::default,
            ),
            db_budget_limit: Family::new(
                "ah_hub_db_budget_limit",
                "Connection-budget share, by workload.",
                &["workload"],
                Gauge::default,
            ),
            db_admission_shed_total: Family::new(
                "ah_hub_db_admission_shed_total",
                "Operations the database admission gate shed, by operation class.",
                &["class"],
                Counter::default,
            ),
            db_commit_duration_seconds: Family::new(
                "ah_hub_db_commit_duration_seconds",
                "Time to commit a write transaction.",
                &["pool"],
                || Histogram::new(DB_WRITE_BOUNDS),
            ),
            append_step_duration_seconds: Family::new(
                "ah_hub_append_step_duration_seconds",
                "Time of one step of a recording append (POST /recording/append), by step.",
                &["step"],
                || Histogram::new(HTTP_DURATION_BOUNDS),
            ),
            fold_commit_duration_seconds: Family::new(
                "ah_hub_fold_commit_duration_seconds",
                "Time of one recording-summary fold-writer transaction, from its begin to its commit.",
                &[],
                || Histogram::new(DB_WRITE_BOUNDS),
            ),
            fold_commit_hold_seconds: Family::new(
                "ah_hub_fold_commit_hold_seconds",
                "How long the fold writer held its row-write lock for one batch (its checks, the transaction, its follow-up).",
                &[],
                || Histogram::new(DB_WRITE_BOUNDS),
            ),
            fold_commit_rows: Family::new(
                "ah_hub_fold_commit_rows",
                "Rows in one recording-summary fold-writer transaction.",
                &[],
                || Histogram::new(ROWS_BOUNDS),
            ),
            group_commits_total: Family::new(
                "ah_hub_group_commits_total",
                "High-water-mark group commits (the appends' commits).",
                &[],
                Counter::default,
            ),
            group_commit_bumps_total: Family::new(
                "ah_hub_group_commit_bumps_total",
                "Appends' high-water-mark bumps the group commits carried.",
                &[],
                Counter::default,
            ),
            group_commit_seconds_total: Family::new(
                "ah_hub_group_commit_seconds_total",
                "Seconds the group commits spent, by phase: acquire (a connection), statements (waiting for and holding SQLite's write lock), commit (the fsync).",
                &["phase"],
                SecondsCounter::default,
            ),
            db_checkpoint_duration_seconds: Family::new(
                "ah_hub_db_checkpoint_duration_seconds",
                "Time of a WAL checkpoint, by mode.",
                &["pool", "mode"],
                || Histogram::new(DB_WRITE_BOUNDS),
            ),
            db_wal_bytes: Family::new(
                "ah_hub_db_wal_bytes",
                "Size of the database's WAL file after the last checkpoint, bytes.",
                &["pool"],
                Gauge::default,
            ),
            db_checkpoint_frames: Family::new(
                "ah_hub_db_checkpoint_frames",
                "The last WAL checkpoint's frames: log (in the WAL) and checkpointed (copied back).",
                &["pool", "mode", "frames"],
                Gauge::default,
            ),
            db_checkpoint_busy_total: Family::new(
                "ah_hub_db_checkpoint_busy_total",
                "WAL checkpoints that could not complete because a reader or writer was in the way.",
                &["pool", "mode"],
                Counter::default,
            ),
            db_wal_resets_total: Family::new(
                "ah_hub_db_wal_resets_total",
                "WAL resets (TRUNCATE checkpoints behind the reader gate), by outcome: ok, busy, error.",
                &["pool", "outcome"],
                Counter::default,
            ),
            db_wal_last_reset_seconds: Family::new(
                "ah_hub_db_wal_last_reset_seconds",
                "When the WAL was last reset, Unix seconds.",
                &["pool"],
                Gauge::default,
            ),
            db_wal_reset_backoff_seconds: Family::new(
                "ah_hub_db_wal_reset_backoff_seconds",
                "How long the checkpointer waits before trying a WAL reset again after a busy one, seconds (0: none).",
                &["pool"],
                Gauge::default,
            ),
            runtime_watchdog_lateness_seconds: Family::new(
                "ah_hub_runtime_watchdog_lateness_seconds",
                "How late the 100 ms watchdog tick ran: the time a worker was blocked.",
                &[],
                || Histogram::new(LATENESS_BOUNDS),
            ),
            runtime_stalls_total: Family::new(
                "ah_hub_runtime_stalls_total",
                "Async workers blocked for at least the threshold (100ms, 1s), by detector: \
                 tick (the watchdog tick ran late) or poll (one poll of a request, stream or \
                 job held its worker).",
                &["threshold", "detector"],
                Counter::default,
            ),
            runtime_workers: Family::new(
                "ah_hub_runtime_workers",
                "Async worker threads of the runtime.",
                &[],
                Gauge::default,
            ),
            runtime_alive_tasks: Family::new(
                "ah_hub_runtime_alive_tasks",
                "Tasks alive in the runtime.",
                &[],
                Gauge::default,
            ),
            runtime_global_queue_depth: Family::new(
                "ah_hub_runtime_global_queue_depth",
                "Tasks waiting in the runtime's global queue.",
                &[],
                Gauge::default,
            ),
            // A gauge carrying a monotonic total: it is sampled, not added to.
            runtime_worker_busy_seconds_total: Family::new(
                "ah_hub_runtime_worker_busy_seconds_total",
                "Time each async worker spent busy; its rate is the worker's busy ratio.",
                &["worker"],
                Gauge::default,
            ),
            job_duration_seconds: Family::new(
                "ah_hub_job_duration_seconds",
                "Duration of periodic and background jobs, by job and outcome.",
                &["job", "outcome"],
                || Histogram::new(JOB_BOUNDS),
            ),
            history_loads_total: Family::new(
                "ah_hub_history_loads_total",
                "Whole-history reads of a session, by source (the recording, the database) and \
                 caller (the call site); a direct session's catch-up (topic_history_stream) also \
                 by mode (from_offset, from_zero) and, from zero, reason.",
                &["source", "caller", "mode", "reason"],
                Counter::default,
            ),
            gap_read_mirror_skew: Family::new(
                "ah_hub_gap_read_mirror_skew",
                "For each recorded mirror a direct session's catch-up paired with its stored \
                 row: the largest producer sequence number read so far minus the row's anchor.",
                &[],
                || Histogram::new(MIRROR_SKEW_BOUNDS),
            ),
            gap_read_shadow_total: Family::new(
                "ah_hub_gap_read_shadow_total",
                "Direct sessions' catch-ups read from zero with a cursor while reads from the \
                 look-back are off, by what a read from the look-back would have done \
                 (from_offset, ambiguous_mirror, lookback_exceeded).",
                &["outcome"],
                Counter::default,
            ),
            gap_read_out_of_order_total: Family::new(
                "ah_hub_gap_read_out_of_order_total",
                "Recorded events a direct session's catch-up read from zero met below one read \
                 before them (the producer's order a read from the look-back assumes).",
                &[],
                Counter::default,
            ),
            event_stream_history_replays_total: Family::new(
                "ah_hub_event_stream_history_replays_total",
                "Session-events streams served from the stored history instead of the session's \
                 topic, by reason (no_topic, gap, source_changed, producer_restarted, \
                 unnumbered).",
                &["reason"],
                Counter::default,
            ),
            tenant_session_resolutions_total: Family::new(
                "ah_hub_tenant_session_resolutions_total",
                "Session resolutions in the caller's tenant, by caller (the call site) and source \
                 (row, summary, decode, legacy_summary, legacy_decode).",
                &["caller", "source"],
                Counter::default,
            ),
            topic_history_only_total: Family::new(
                "ah_hub_topic_history_only_total",
                "Active-session topics whose followers are served from history only, by reason \
                 (gap, source_changed, producer_restarted, unnumbered).",
                &["reason"],
                Counter::default,
            ),
            event_stream_cursor_ahead_total: Family::new(
                "ah_hub_event_stream_cursor_ahead_total",
                "Event streams resumed from an id past what the session's topic had published, \
                 by outcome: resumed (the id was the follower's position past a restart's \
                 upload mark) or clamped (past everything the session holds).",
                &["outcome"],
                Counter::default,
            ),
            topic_renumbers_total: Family::new(
                "ah_hub_topic_renumbers_total",
                "Active-session topics renumbered because the store's sequence disagreed.",
                &[],
                Counter::default,
            ),
            topic_lagged_subscriptions_total: Family::new(
                "ah_hub_topic_lagged_subscriptions_total",
                "Topic subscribers told they lagged (slow consumers or a renumbered topic).",
                &[],
                Counter::default,
            ),
            roster_seed_fallbacks_total: Family::new(
                "ah_hub_roster_seed_fallbacks_total",
                "Reads that waited for the roster's startup seed and fell back to the store, by \
                 reason (timeout: the seed outlasted the wait; failed: the seed ended unseeded).",
                &["reason"],
                Counter::default,
            ),
            wait_facts_dropped_total: Family::new(
                "ah_hub_wait_facts_dropped_total",
                "Startup wait facts dropped by their watcher, by reason (external_write: another \
                 connection wrote the row; watcher_failed: the watcher stopped, every fact ended).",
                &["reason"],
                Counter::default,
            ),
            wait_facts_watched: Family::new(
                "ah_hub_wait_facts_watched",
                "Databases whose startup wait facts a watcher keeps (no time bound); 0: the facts \
                 end at their window.",
                &[],
                Gauge::default,
            ),
            wait_facts_watch_tick_seconds: Family::new(
                "ah_hub_wait_facts_watch_tick_seconds",
                "Time of a startup-facts watcher tick that read the rows (data_version moved).",
                &[],
                || Histogram::new(WALK_BOUNDS),
            ),
            ended_cards_lookups_total: Family::new(
                "ah_hub_ended_cards_lookups_total",
                "Card-row reads asked of the ended-card cache, by result (hit: answered with no \
                 read; miss: read from the database).",
                &["result"],
                Counter::default,
            ),
            account_limits_view_rebuilds_total: Family::new(
                "ah_hub_account_limits_view_rebuilds_total",
                "Rebuilds of the account limits' in-memory view, by kind (full: every \
                 account's history read; targeted: the written accounts' only; discarded: a \
                 background rebuild a newer one overtook).",
                &["kind"],
                Counter::default,
            ),
            account_limits_view_wait_seconds: Family::new(
                "ah_hub_account_limits_view_wait_seconds",
                "Time a read of the account limits waited for their in-memory view.",
                &[],
                || Histogram::new(ACQUIRE_BOUNDS),
            ),
            account_limits_view_probes_total: Family::new(
                "ah_hub_account_limits_view_probes_total",
                "SQLite freshness probes of the account-limit tables' fingerprint, by result \
                 (unchanged; explained: moved by this process's announced writes; external: \
                 moved by another connection, a background rebuild follows; failed).",
                &["result"],
                Counter::default,
            ),
            cache_warmth_tracked_sessions: Family::new(
                "ah_hub_cache_warmth_tracked_sessions",
                "Sessions the cache-warmth tracker holds (built, cold tombstones included), as of \
                 its last sweep.",
                &[],
                Gauge::default,
            ),
            cache_warmth_tracked_requests: Family::new(
                "ah_hub_cache_warmth_tracked_requests",
                "Requests the cache-warmth tracker holds over all its sessions, as of its last \
                 sweep.",
                &[],
                Gauge::default,
            ),
            cache_warmth_allocator_trims_total: Family::new(
                "ah_hub_cache_warmth_allocator_trims_total",
                "Times the cache-warmth tracker gave the allocator's free memory back to the \
                 system after installing a large history (HF-hydrate-bound).",
                &[],
                Counter::default,
            ),
            cache_warmth_install_queue_depth: Family::new(
                "ah_hub_cache_warmth_install_queue_depth",
                "Cache-warmth installs waiting for the tracker's worker, each holding a whole \
                 history read (HF-hydrate-bound).",
                &[],
                Gauge::default,
            ),
            cache_warmth_install_queue_events: Family::new(
                "ah_hub_cache_warmth_install_queue_events",
                "History events the waiting cache-warmth installs hold (HF-hydrate-bound).",
                &[],
                Gauge::default,
            ),
            allocator_trim_seconds: Family::new(
                "ah_hub_allocator_trim_seconds",
                "Duration of one malloc_trim(0) (HF-hydrate-bound): it walks every arena chunk \
                 under the arena lock, stalling allocation meanwhile.",
                &[],
                || Histogram::new(JOB_BOUNDS),
            ),
            allocator_trims_skipped_total: Family::new(
                "ah_hub_allocator_trims_skipped_total",
                "Allocator trims the cache-warmth tracker was due but skipped, by reason (rss: the \
                 process's resident memory under the safety valve's threshold; HF-hydrate-bound).",
                &["reason"],
                Counter::default,
            ),
            account_limits_view_stale_serves_total: Family::new(
                "ah_hub_account_limits_view_stale_serves_total",
                "Reads of the account limits answered from a view without this process's \
                 latest writes, after waiting the bound for it (0.6.18 HF-al-view2).",
                &[],
                Counter::default,
            ),
            ended_cards_dropped_total: Family::new(
                "ah_hub_ended_cards_dropped_total",
                "Ended cards dropped from the cache, by reason (the in-process writer that \
                 changed the card: write_wait_row, write_summary, write_session_row, delete; \
                 other_connection: the watcher saw the row change; evicted: the size bound; \
                 watcher_failed: the watcher stopped).",
                &["reason"],
                Counter::default,
            ),
            ended_cards_unchanged_writes_total: Family::new(
                "ah_hub_ended_cards_unchanged_writes_total",
                "In-process writes of a cached ended card's session that left the card as it \
                 was (so it was kept), by writer (wait_row, summary, session_row).",
                &["writer"],
                Counter::default,
            ),
            ended_cards_entries: Family::new(
                "ah_hub_ended_cards_entries",
                "Ended cards the cache holds, over every database.",
                &[],
                Gauge::default,
            ),
            session_event_cache_sessions: Family::new(
                "ah_hub_session_event_cache_sessions",
                "Sessions whose event history the session store keeps in memory.",
                &[],
                Gauge::default,
            ),
            session_event_cache_events: Family::new(
                "ah_hub_session_event_cache_events",
                "Events the session store keeps in memory, over every session.",
                &[],
                Gauge::default,
            ),
            wait_state_lazy_queued: Family::new(
                "ah_hub_wait_state_lazy_queued",
                "Ended sessions a read found without a current wait-state row, queued for the \
                 backfill to derive.",
                &[],
                Gauge::default,
            ),
            wait_state_lazy_total: Family::new(
                "ah_hub_wait_state_lazy_total",
                "Sessions taken from the wait-state lazy queue, by result (derived; current: a \
                 row was written meanwhile, no replay; overtaken; unreadable), and ids the full \
                 queue dropped (dropped: the oldest, derived on a later read).",
                &["result"],
                Counter::default,
            ),
            history_segment_upgrade_records: Family::new(
                "ah_hub_history_segment_upgrade_records",
                "history.sqlite's segment-format upgrade, by state: done (rebuilt this process), \
                 deferred (too large for one transaction, left in the previous format), left (not \
                 reached yet).",
                &["state"],
                Gauge::default,
            ),
            history_segment_reindex_records: Family::new(
                "ah_hub_history_segment_reindex_records",
                "history.sqlite's interrupted segment-index rebuild, finished in the background, by \
                 state: done (indexed this process), deferred (too large for one transaction, left \
                 unindexed), left (not reached yet).",
                &["state"],
                Gauge::default,
            ),
            history_segment_reindex_bytes: Family::new(
                "ah_hub_history_segment_reindex_bytes",
                "history.sqlite's interrupted segment-index rebuild, stored payload bytes by state: \
                 deferred (the records left unindexed, too large for one transaction).",
                &["state"],
                Gauge::default,
            ),
            history_write_failures_total: Family::new(
                "ah_hub_history_write_failures_total",
                "Session-index writes to history.sqlite that failed, by path (append, rebuild, \
                 reindex, upgrade) and cause (busy: the write lock was held past the busy \
                 timeout; pool: no pooled connection within the acquire timeout; other).",
                &["path", "cause"],
                Counter::default,
            ),
            history_pool_timeouts_total: Family::new(
                "ah_hub_history_pool_timeouts_total",
                "Operations on history.sqlite that found no pooled connection within the acquire \
                 timeout, by caller (append: a live append's entry update, by its flusher; \
                 rebuild; reindex; upgrade; search: searches and excerpts).",
                &["caller"],
                Counter::default,
            ),
            session_index_rebuilds_total: Family::new(
                "ah_hub_session_index_rebuilds_total",
                "Whole-entry session-index rebuilds that took the rebuild turn, by cause \
                 (finalize; live_missing: a live append found no entry; queue_cap: the live-append \
                 queue dropped the session's frames; search_catch_up; listing_catch_up; \
                 background_catch_up; excerpt).",
                &["cause"],
                Counter::default,
            ),
            session_index_rebuilds_skipped_total: Family::new(
                "ah_hub_session_index_rebuilds_skipped_total",
                "Whole-entry session-index rebuilds skipped because the entry was already current, \
                 by cause (finalize: the session's metadata was refreshed with one entry update \
                 instead).",
                &["cause"],
                Counter::default,
            ),
            session_index_backlog_entries: Family::new(
                "ah_hub_session_index_backlog_entries",
                "Sessions whose session-index entry is missing or older than the recording, as \
                 the background catch-up last read them, less those it has indexed since.",
                &[],
                Gauge::default,
            ),
            session_index_backlog_bytes: Family::new(
                "ah_hub_session_index_backlog_bytes",
                "The recording bytes of ah_hub_session_index_backlog_entries' sessions.",
                &[],
                Gauge::default,
            ),
            event_stream_held_catch_ups: Family::new(
                "ah_hub_event_stream_held_catch_ups",
                "Event-stream catch-ups holding a gap's history now (a whole read's, or a \
                 direct session's stored rows); at most a fixed number at once.",
                &[],
                Gauge::default,
            ),
            event_stream_catch_up_waiters: Family::new(
                "ah_hub_event_stream_catch_up_waiters",
                "Event-stream catch-ups waiting for a hold now (their streams are answered \
                 and kept alive while they wait).",
                &[],
                Gauge::default,
            ),
            event_stream_catch_up_wait_seconds: Family::new(
                "ah_hub_event_stream_catch_up_wait_seconds",
                "How long each event-stream catch-up waited for its hold, by outcome \
                 (taken, gone: the stream ended while it waited).",
                &["outcome"],
                || Histogram::new(CATCH_UP_BOUNDS),
            ),
            event_stream_catch_up_held_seconds: Family::new(
                "ah_hub_event_stream_catch_up_held_seconds",
                "How long each event-stream catch-up held its hold, by why it was released \
                 (done, error, disconnect).",
                &["reason"],
                || Histogram::new(CATCH_UP_BOUNDS),
            ),
            wait_state_operator_wait_checks_total: Family::new(
                "ah_hub_wait_state_operator_wait_checks_total",
                "Old completed or failed sessions the wait-state backfill checked for a stored \
                 operator-wait event, by result (matched: replayed; clear: left to the first read).",
                &["result"],
                Counter::default,
            ),
            wait_state_operator_wait_check_bytes_total: Family::new(
                "ah_hub_wait_state_operator_wait_check_bytes_total",
                "Bytes of stored events the wait-state backfill's operator-wait checks read \
                 (estimated: rows read times the database's bytes per event row).",
                &[],
                Counter::default,
            ),
            wait_state_sweep_sessions: Family::new(
                "ah_hub_wait_state_sweep_sessions",
                "The wait-state backfill's sweep of the ended sessions without a current row \
                 (0.6.18 HF-waitstate2), by state: checked so far, pending (0 once swept), and \
                 replays_queued (checked, waiting for a replay).",
                &["state"],
                Gauge::default,
            ),
            history_load_events_total: Family::new(
                "ah_hub_history_load_events_total",
                "Events decoded by whole-history reads.",
                &[],
                Counter::default,
            ),
            history_gap_reads_total: Family::new(
                "ah_hub_history_gap_reads_total",
                "Bounded reads of a session's history gap (a topic's catch-up from a cursor).",
                &[],
                Counter::default,
            ),
            history_gap_read_events_total: Family::new(
                "ah_hub_history_gap_read_events_total",
                "Events read by bounded history-gap reads.",
                &[],
                Counter::default,
            ),
            wait_state_catch_ups_total: Family::new(
                "ah_hub_wait_state_catch_ups_total",
                "Background catch-ups of drifted wait rows that watch cards' reads saw.",
                &[],
                Counter::default,
            ),
            wait_state_catch_up_rows_total: Family::new(
                "ah_hub_wait_state_catch_up_rows_total",
                "Wait rows the background catch-ups wrote.",
                &[],
                Counter::default,
            ),
            wait_state_catch_up_ms_total: Family::new(
                "ah_hub_wait_state_catch_up_ms_total",
                "Milliseconds the background catch-ups of wait rows took.",
                &[],
                Counter::default,
            ),
            session_list_requests_total: Family::new(
                "ah_hub_session_list_requests_total",
                "Session lists answered, by page size bucket, status filter, path and whether an offset was named.",
                SESSION_LIST_LABELS,
                Counter::default,
            ),
            session_list_request_duration_seconds: Family::new(
                "ah_hub_session_list_request_duration_seconds",
                "Time a session list took to answer, by page size bucket, status filter, path and offset.",
                SESSION_LIST_LABELS,
                || Histogram::new(HTTP_DURATION_BOUNDS),
            ),
            session_list_rows_read_total: Family::new(
                "ah_hub_session_list_rows_read_total",
                "Persisted session rows the session lists decoded and merged.",
                &[],
                Counter::default,
            ),
            session_list_waits_total: Family::new(
                "ah_hub_session_list_waits_total",
                "Session lists that waited for their turn to read (at most two read at once).",
                &[],
                Counter::default,
            ),
            session_list_joins_total: Family::new(
                "ah_hub_session_list_joins_total",
                "Session lists answered by joining an identical list already in flight.",
                &[],
                Counter::default,
            ),
            session_list_wait_seconds: Family::new(
                "ah_hub_session_list_wait_seconds",
                "Time a session list waited for its turn to read.",
                &[],
                || Histogram::new(HTTP_DURATION_BOUNDS),
            ),
            session_lists_reading: Family::new(
                "ah_hub_session_lists_reading",
                "Session lists reading the database now (at most two).",
                &[],
                Gauge::default,
            ),
            session_list_rows_in_flight: Family::new(
                "ah_hub_session_list_rows_in_flight",
                "Persisted session rows the session lists hold decoded right now.",
                &[],
                Gauge::default,
            ),
            lifecycle_feed_resyncs_total: Family::new(
                "ah_hub_lifecycle_feed_resyncs_total",
                "Resync frames the session lifecycle feed sent, by reason.",
                &["reason"],
                Counter::default,
            ),
            history_gap_sources_total: Family::new(
                "ah_hub_history_gap_sources_total",
                "How store-numbered topics' catch-ups read their gaps (ranged, unnumbered, unknown).",
                &["source"],
                Counter::default,
            ),
            process_walks_total: Family::new(
                "ah_hub_process_walks_total",
                "Walks of the process table.",
                &[],
                Counter::default,
            ),
            process_walk_duration_seconds: Family::new(
                "ah_hub_process_walk_duration_seconds",
                "Duration of a walk of the process table.",
                &[],
                || Histogram::new(WALK_BOUNDS),
            ),
            collectors: Collectors::default(),
        }
    }

    fn families(&self) -> Vec<&dyn Render> {
        vec![
            &self.http_requests_total,
            &self.http_request_duration_seconds,
            &self.http_requests_in_flight,
            &self.db_pool_connections,
            &self.db_pool_max_connections,
            &self.db_pool_acquire_duration_seconds,
            &self.db_pool_acquire_timeouts_total,
            &self.db_budget_in_flight,
            &self.db_budget_limit,
            &self.db_admission_shed_total,
            &self.db_commit_duration_seconds,
            &self.db_checkpoint_duration_seconds,
            &self.db_wal_bytes,
            &self.db_checkpoint_frames,
            &self.db_checkpoint_busy_total,
            &self.db_wal_resets_total,
            &self.db_wal_last_reset_seconds,
            &self.db_wal_reset_backoff_seconds,
            &self.append_step_duration_seconds,
            &self.fold_commit_duration_seconds,
            &self.fold_commit_hold_seconds,
            &self.fold_commit_rows,
            &self.group_commits_total,
            &self.group_commit_bumps_total,
            &self.group_commit_seconds_total,
            &self.runtime_watchdog_lateness_seconds,
            &self.runtime_stalls_total,
            &self.runtime_workers,
            &self.runtime_alive_tasks,
            &self.runtime_global_queue_depth,
            &self.runtime_worker_busy_seconds_total,
            &self.job_duration_seconds,
            &self.history_loads_total,
            &self.gap_read_mirror_skew,
            &self.gap_read_out_of_order_total,
            &self.gap_read_shadow_total,
            &self.event_stream_history_replays_total,
            &self.tenant_session_resolutions_total,
            &self.history_load_events_total,
            &self.history_gap_reads_total,
            &self.history_gap_read_events_total,
            &self.history_gap_sources_total,
            &self.wait_state_catch_ups_total,
            &self.wait_state_catch_up_rows_total,
            &self.wait_state_catch_up_ms_total,
            &self.session_list_requests_total,
            &self.session_list_request_duration_seconds,
            &self.session_list_rows_read_total,
            &self.session_list_waits_total,
            &self.session_list_wait_seconds,
            &self.session_list_joins_total,
            &self.session_lists_reading,
            &self.session_list_rows_in_flight,
            &self.lifecycle_feed_resyncs_total,
            &self.process_walks_total,
            &self.process_walk_duration_seconds,
            &self.topic_history_only_total,
            &self.event_stream_cursor_ahead_total,
            &self.topic_renumbers_total,
            &self.topic_lagged_subscriptions_total,
            &self.roster_seed_fallbacks_total,
            &self.wait_facts_dropped_total,
            &self.wait_facts_watched,
            &self.wait_facts_watch_tick_seconds,
            &self.ended_cards_lookups_total,
            &self.ended_cards_dropped_total,
            &self.cache_warmth_tracked_sessions,
            &self.cache_warmth_tracked_requests,
            &self.cache_warmth_allocator_trims_total,
            &self.cache_warmth_install_queue_depth,
            &self.cache_warmth_install_queue_events,
            &self.allocator_trim_seconds,
            &self.allocator_trims_skipped_total,
            &self.account_limits_view_rebuilds_total,
            &self.account_limits_view_wait_seconds,
            &self.account_limits_view_probes_total,
            &self.account_limits_view_stale_serves_total,
            &self.ended_cards_unchanged_writes_total,
            &self.ended_cards_entries,
            &self.session_event_cache_sessions,
            &self.session_event_cache_events,
            &self.wait_state_lazy_queued,
            &self.wait_state_lazy_total,
            &self.wait_state_operator_wait_checks_total,
            &self.wait_state_operator_wait_check_bytes_total,
            &self.wait_state_sweep_sessions,
            &self.history_segment_upgrade_records,
            &self.history_segment_reindex_records,
            &self.history_segment_reindex_bytes,
            &self.history_write_failures_total,
            &self.history_pool_timeouts_total,
            &self.session_index_rebuilds_total,
            &self.session_index_rebuilds_skipped_total,
            &self.session_index_backlog_entries,
            &self.session_index_backlog_bytes,
            &self.event_stream_held_catch_ups,
            &self.event_stream_catch_up_waiters,
            &self.event_stream_catch_up_wait_seconds,
            &self.event_stream_catch_up_held_seconds,
            &BuildInfo,
        ]
    }

    /// Run the collectors and render every family in the text format.
    pub fn render(&self) -> String {
        self.collectors.run();
        let mut out = String::with_capacity(16 * 1024);
        for family in self.families() {
            family.render(&mut out);
        }
        out
    }
}

/// `ah_hub_build_info{version}`: always 1, so a dashboard can show which build
/// a scrape came from.
struct BuildInfo;

impl Render for BuildInfo {
    fn render(&self, out: &mut String) {
        out.push_str("# HELP ah_hub_build_info The running build.\n");
        out.push_str("# TYPE ah_hub_build_info gauge\n");
        out.push_str(&format!(
            "ah_hub_build_info{{version=\"{}\"}} 1\n",
            env!("CARGO_PKG_VERSION")
        ));
    }
}

/// The `reason` label values of `ah_hub_ended_cards_dropped_total`.
const ENDED_CARD_DROP_REASONS: [&str; 7] = [
    "write_wait_row",
    "write_summary",
    "write_session_row",
    "delete",
    "other_connection",
    "evicted",
    "watcher_failed",
];

static HUB: std::sync::LazyLock<HubMetrics> = std::sync::LazyLock::new(|| {
    let metrics = HubMetrics::new();
    metrics.export_zeros();
    metrics
});

impl HubMetrics {
    /// Make the series of the counters with no labels, at 0 (HHP-M6): a
    /// counter's series appears on its first use, so a hub where nothing
    /// used it yet showed none, and a dashboard could not tell "none" from
    /// "not deployed".
    fn export_zeros(&self) {
        for family in [
            &self.history_gap_reads_total,
            &self.history_gap_read_events_total,
            &self.wait_state_catch_ups_total,
            &self.wait_state_catch_up_rows_total,
            &self.wait_state_catch_up_ms_total,
        ] {
            family.with(&[]);
        }
        // HHP-M3: the roster's seed fallbacks, one series per reason.
        for reason in ["timeout", "failed"] {
            self.roster_seed_fallbacks_total.with(&[reason]);
        }
        // HHP-M3: the startup facts' watcher.
        for reason in ["external_write", "watcher_failed"] {
            self.wait_facts_dropped_total.with(&[reason]);
        }
        self.wait_facts_watched.with(&[]);
        // HHP-M3: the ended-card cache.
        for result in ["hit", "miss"] {
            self.ended_cards_lookups_total.with(&[result]);
        }
        for reason in ENDED_CARD_DROP_REASONS {
            self.ended_cards_dropped_total.with(&[reason]);
        }
        for writer in ["wait_row", "summary", "session_row"] {
            self.ended_cards_unchanged_writes_total.with(&[writer]);
        }
        self.ended_cards_entries.with(&[]);
        self.session_event_cache_sessions.with(&[]);
        self.session_event_cache_events.with(&[]);
        self.wait_state_lazy_queued.with(&[]);
        self.wait_state_operator_wait_check_bytes_total.with(&[]);
        for state in ["checked", "pending", "replays_queued"] {
            self.wait_state_sweep_sessions.with(&[state]);
        }
    }
}

/// The process's metrics.
pub fn hub() -> &'static HubMetrics {
    &HUB
}

/// The `status_class` label of an HTTP status code.
pub fn status_class(status: u16) -> &'static str {
    match status {
        100..=199 => "1xx",
        200..=299 => "2xx",
        300..=399 => "3xx",
        400..=499 => "4xx",
        _ => "5xx",
    }
}

/// The background jobs whose durations are exported (`job` label). A fixed
/// enum: a job is added here, never named at the call site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    SummaryFold,
    SessionIndex,
    CacheWarmth,
    EvaluationScheduler,
    Gc,
    Migration,
    Checkpoint,
    ScheduledTasks,
    Reconciler,
    /// The sweep of ended active-session topics (HHP-M4 F5).
    TopicEviction,
    /// The recording-summary maintainer's background usage (and warmth)
    /// fills from a recording's start (HHP-M6). A context only
    /// ([`crate::context::in_background`]): its acquires are attributed to
    /// it, it records no job duration.
    UsageFill,
    /// The backfills that compare the recordings with their index rows and
    /// summaries, at start and on each rescan (HHP-M5 X1). A context only,
    /// as [`Self::UsageFill`]; the summary pass keeps its `summary_fold`
    /// job duration.
    StartupBackfill,
    /// The account limits view's background rebuild (HF-holders). A context
    /// only, as [`Self::UsageFill`]: its acquires are attributed to it.
    AccountLimitsView,
}

impl Job {
    pub fn as_str(self) -> &'static str {
        match self {
            Job::SummaryFold => "summary_fold",
            Job::SessionIndex => "session_index",
            Job::CacheWarmth => "cache_warmth",
            Job::EvaluationScheduler => "evaluation_scheduler",
            Job::Gc => "gc",
            Job::Migration => "migration",
            Job::Checkpoint => "checkpoint",
            Job::ScheduledTasks => "scheduled_tasks",
            Job::Reconciler => "reconciler",
            Job::TopicEviction => "topic_eviction",
            Job::UsageFill => "usage_fill",
            Job::StartupBackfill => "startup_backfill",
            Job::AccountLimitsView => "account_limits_view",
        }
    }
}

/// How a job ended (`outcome` label).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Ok,
    Error,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Error => "error",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// HHP-M6: the counters with no labels are exported at 0 before their
    /// first use.
    #[test]
    fn unused_label_less_counters_are_exported_at_zero() {
        let metrics = HubMetrics::new();
        metrics.export_zeros();
        let text = metrics.render();
        for name in [
            "ah_hub_history_gap_reads_total",
            "ah_hub_history_gap_read_events_total",
            "ah_hub_wait_state_catch_ups_total",
            "ah_hub_wait_state_catch_up_rows_total",
            "ah_hub_wait_state_catch_up_ms_total",
        ] {
            assert!(
                text.lines().any(|line| line == format!("{name} 0")),
                "{name} at 0 in:\n{text}"
            );
        }
        for reason in ["timeout", "failed"] {
            let series = format!("ah_hub_roster_seed_fallbacks_total{{reason=\"{reason}\"}} 0");
            assert!(
                text.lines().any(|line| line == series),
                "{series} in:\n{text}"
            );
        }
        for reason in ["external_write", "watcher_failed"] {
            let series = format!("ah_hub_wait_facts_dropped_total{{reason=\"{reason}\"}} 0");
            assert!(
                text.lines().any(|line| line == series),
                "{series} in:\n{text}"
            );
        }
        for (name, label, values) in [
            (
                "ah_hub_ended_cards_lookups_total",
                "result",
                &["hit", "miss"][..],
            ),
            (
                "ah_hub_ended_cards_dropped_total",
                "reason",
                &ENDED_CARD_DROP_REASONS[..],
            ),
            (
                "ah_hub_ended_cards_unchanged_writes_total",
                "writer",
                &["wait_row", "summary", "session_row"][..],
            ),
        ] {
            for value in values {
                let series = format!("{name}{{{label}=\"{value}\"}} 0");
                assert!(
                    text.lines().any(|line| line == series),
                    "{series} in:\n{text}"
                );
            }
        }
        assert!(
            text.lines().any(|line| line == "ah_hub_ended_cards_entries 0"),
            "the entries gauge at 0 in:\n{text}"
        );
        assert!(
            text.lines().any(|line| line == "ah_hub_wait_facts_watched 0"),
            "the watched gauge at 0 in:\n{text}"
        );
    }

    /// Every metric family is registered under its own name, and the scrape
    /// parses: two families under one name (two hotfixes each adding one,
    /// 0.6.18 hff15 + hff16) would render two `# TYPE` lines for it, which a
    /// Prometheus scrape rejects. With every label-less counter at 0 and one
    /// series of each session-index family, each `# TYPE` name appears once
    /// and every sample line is `name{labels} value` with a numeric value.
    ///
    /// Revert check: a family registered under another family's name, and
    /// the check names it.
    #[test]
    fn every_metric_family_is_registered_once_and_the_scrape_parses() {
        let metrics = HubMetrics::new();
        let mut seen = std::collections::HashMap::new();
        for name in metrics.families().iter().filter_map(|family| family.family_name()) {
            *seen.entry(name).or_insert(0usize) += 1;
        }
        let twice: Vec<_> = seen.iter().filter(|(_, n)| **n > 1).map(|(name, _)| *name).collect();
        assert!(
            twice.is_empty(),
            "every metric family is registered once; twice: {twice:?}"
        );

        metrics.export_zeros();
        metrics.session_index_rebuilds_total.with(&["finalize"]).inc();
        metrics.session_index_rebuilds_skipped_total.with(&["finalize"]).inc();
        metrics.session_index_backlog_entries.with(&[]).set(1.0);
        metrics.session_index_backlog_bytes.with(&[]).set(1.0);
        let text = metrics.render();
        let mut types = std::collections::HashMap::new();
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                let name = rest.split_whitespace().next().unwrap_or_default();
                *types.entry(name.to_string()).or_insert(0usize) += 1;
            } else if !line.starts_with('#') && !line.is_empty() {
                let (series, value) = line.rsplit_once(' ').unwrap_or((line, ""));
                assert!(
                    value.parse::<f64>().is_ok(),
                    "a numeric sample value in {line:?}"
                );
                let name = series.split('{').next().unwrap_or_default();
                assert!(
                    !name.is_empty()
                        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':'),
                    "a valid metric name in {line:?}"
                );
            }
        }
        let repeated: Vec<_> = types.iter().filter(|(_, n)| **n > 1).collect();
        assert!(
            repeated.is_empty(),
            "each # TYPE name appears once in the scrape: {repeated:?}"
        );
        for name in [
            "ah_hub_session_index_rebuilds_total",
            "ah_hub_session_index_rebuilds_skipped_total",
        ] {
            assert_eq!(types.get(name), Some(&1), "{name} renders once");
        }
    }

    /// The `job` label values are a contract with the dashboards: renaming
    /// one breaks them, so the set is pinned here.
    #[test]
    fn job_labels_are_the_fixed_set() {
        let all = [
            Job::SummaryFold,
            Job::SessionIndex,
            Job::CacheWarmth,
            Job::EvaluationScheduler,
            Job::Gc,
            Job::Migration,
            Job::Checkpoint,
            Job::ScheduledTasks,
            Job::Reconciler,
            Job::TopicEviction,
            Job::UsageFill,
            Job::StartupBackfill,
            Job::AccountLimitsView,
        ];
        let labels: Vec<&str> = all.iter().map(|job| job.as_str()).collect();
        assert_eq!(
            labels,
            [
                "summary_fold",
                "session_index",
                "cache_warmth",
                "evaluation_scheduler",
                "gc",
                "migration",
                "checkpoint",
                "scheduled_tasks",
                "reconciler",
                "topic_eviction",
                "usage_fill",
                "startup_backfill",
                "account_limits_view",
            ]
        );
    }
}
