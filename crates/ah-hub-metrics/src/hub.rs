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
    // Each SQLite pool's page cache, summed over its connections
    // (`ah_local_db::db_status`; State-Persistence.md § Concurrency and Locking).
    pub db_page_cache_hits_total: Family<Counter>,
    pub db_page_cache_misses_total: Family<Counter>,
    pub db_page_cache_used_bytes: Family<Gauge>,
    pub db_connections_closed_total: Family<Counter>,
    pub db_status_errors_total: Family<Counter>,
    pub db_budget_in_flight: Family<Gauge>,
    pub db_budget_limit: Family<Gauge>,
    pub db_admission_shed_total: Family<Counter>,
    pub db_commit_duration_seconds: Family<Histogram>,
    pub db_checkpoint_duration_seconds: Family<Histogram>,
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
    /// Prompts relayed to a direct session's origin, by how the origin
    /// answered (G1 f4): `answered` (accepted), `queued` (its answer budget
    /// ran out while it still delivers), `refused` (not accepted), `busy`
    /// (its cap on in-flight relayed prompts), `error` (no answer),
    /// `relayed` (answered `202 relayed` after the short wait; the origin's
    /// answer is published when it comes).
    pub direct_prompt_relays_total: Family<Counter>,
    /// Daemon-channel answers that came after this server stopped waiting
    /// for them, by request kind (`prompt`, `files`, `logs`, …): an origin
    /// that answers, only too slowly (hub-perf-ingest, 2026-12-08).
    pub daemon_channel_late_replies_total: Family<Counter>,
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
    /// The records recording appends wrote to sessions' `events.ahr`, by
    /// kind: an agent event's session event kind (`llm_usage`, `log`, ...),
    /// `undecoded` for an agent event whose payload is not a session event,
    /// and the record type for the others (`pty_data`, `snapshot`, ...). A
    /// retransmitted record the high-water mark drops is not counted.
    pub recording_appended_events_total: Family<Counter>,
    /// The payload bytes of the agent events of
    /// [`Self::recording_appended_events_total`], by the same kind.
    pub recording_appended_event_bytes_total: Family<Counter>,
    /// The background catch-ups of drifted wait rows a watch card's read
    /// saw (HHP-M6), the rows they wrote, and their time in milliseconds.
    pub wait_state_catch_ups_total: Family<Counter>,
    pub wait_state_catch_up_rows_total: Family<Counter>,
    pub wait_state_catch_up_ms_total: Family<Counter>,
    pub process_walks_total: Family<Counter>,
    pub process_walk_duration_seconds: Family<Histogram>,
    // Active-session topics (HHP-M4).
    pub topic_history_only_total: Family<Counter>,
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
    pub ended_cards_unchanged_writes_total: Family<Counter>,
    pub ended_cards_entries: Family<Gauge>,
    // The account limits' in-memory view (R4; 0.6.18 HF-al-view).
    pub account_limits_view_rebuilds_total: Family<Counter>,
    pub account_limits_view_wait_seconds: Family<Histogram>,
    pub account_limits_view_probes_total: Family<Counter>,
    pub account_limits_view_stale_serves_total: Family<Counter>,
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
    // The fleet balance (specs/Fleet-Balance/Balance-Model.md, Interfaces,
    // Metrics; FBAL-M4), set by the balance aggregator of a single-user hub.
    pub fleet_balance_sessions: Family<Gauge>,
    pub fleet_balance_binding: Family<Gauge>,
    pub fleet_balance_waiting_on_operator: Family<Gauge>,
    pub fleet_quota_expired_session_hours_total: Family<SecondsCounter>,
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
            db_page_cache_hits_total: Family::new(
                "ah_hub_db_page_cache_hits_total",
                "Page-cache hits of each SQLite pool's connections (SQLITE_DBSTATUS_CACHE_HIT).",
                &["pool"],
                Counter::default,
            ),
            db_page_cache_misses_total: Family::new(
                "ah_hub_db_page_cache_misses_total",
                "Page-cache misses of each SQLite pool's connections (SQLITE_DBSTATUS_CACHE_MISS); on SQLCipher each decrypts a page.",
                &["pool"],
                Counter::default,
            ),
            db_page_cache_used_bytes: Family::new(
                "ah_hub_db_page_cache_used_bytes",
                "Bytes the page caches of each SQLite pool's open connections use (SQLITE_DBSTATUS_CACHE_USED).",
                &["pool"],
                Gauge::default,
            ),
            db_connections_closed_total: Family::new(
                "ah_hub_db_connections_closed_total",
                "SQLite connections each pool closed, by reason (idle, lifetime, error); each close loses its page cache.",
                &["pool", "reason"],
                Counter::default,
            ),
            db_status_errors_total: Family::new(
                "ah_hub_db_status_errors_total",
                "Page-cache status reads of each SQLite pool that failed.",
                &["pool"],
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
            direct_prompt_relays_total: Family::new(
                "ah_hub_direct_prompt_relays_total",
                "Prompts relayed to a direct session's origin, by its answer (answered, queued, refused, busy, error, relayed).",
                &["outcome"],
                Counter::default,
            ),
            daemon_channel_late_replies_total: Family::new(
                "ah_hub_daemon_channel_late_replies_total",
                "Daemon-channel answers that arrived after this server stopped waiting, by request kind.",
                &["kind"],
                Counter::default,
            ),
            history_loads_total: Family::new(
                "ah_hub_history_loads_total",
                "Whole-history reads of a session, by source (the recording, the database) and \
                 caller (the call site).",
                &["source", "caller"],
                Counter::default,
            ),
            topic_history_only_total: Family::new(
                "ah_hub_topic_history_only_total",
                "Active-session topics whose followers are served from history only, by reason \
                 (gap, source_changed, producer_restarted).",
                &["reason"],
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
            account_limits_view_stale_serves_total: Family::new(
                "ah_hub_account_limits_view_stale_serves_total",
                "Reads of the account limits answered from a view without this process's \
                 latest writes, after waiting the bound for it (0.6.18 HF-al-view2).",
                &[],
                Counter::default,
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
            fleet_balance_sessions: Family::new(
                "ah_fleet_balance_sessions",
                "Sustainable sessions the resource supplies over the balance horizon.",
                &["pool", "resource"],
                Gauge::default,
            ),
            fleet_balance_binding: Family::new(
                "ah_fleet_balance_binding",
                "1 when the reported balance state names the resource as binding.",
                &["pool", "resource"],
                Gauge::default,
            ),
            fleet_balance_waiting_on_operator: Family::new(
                "ah_fleet_balance_waiting_on_operator",
                "Work waiting on the operator's decision, not counted in the backlog supply.",
                &["pool"],
                Gauge::default,
            ),
            fleet_quota_expired_session_hours_total: Family::new(
                "ah_fleet_quota_expired_session_hours_total",
                "Session-hours of quota that reset unused.",
                &["provider", "plan"],
                SecondsCounter::default,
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
            history_gap_sources_total: Family::new(
                "ah_hub_history_gap_sources_total",
                "How store-numbered topics' catch-ups read their gaps (ranged, unnumbered, unknown).",
                &["source"],
                Counter::default,
            ),
            recording_appended_events_total: Family::new(
                "ah_hub_recording_appended_events_total",
                "Records recording appends wrote, by kind (an agent event's session event kind, undecoded, or the record type).",
                &["kind"],
                Counter::default,
            ),
            recording_appended_event_bytes_total: Family::new(
                "ah_hub_recording_appended_event_bytes_total",
                "Payload bytes of the agent events recording appends wrote, by kind.",
                &["kind"],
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
            &self.db_page_cache_hits_total,
            &self.db_page_cache_misses_total,
            &self.db_page_cache_used_bytes,
            &self.db_connections_closed_total,
            &self.db_status_errors_total,
            &self.db_budget_in_flight,
            &self.db_budget_limit,
            &self.db_admission_shed_total,
            &self.db_commit_duration_seconds,
            &self.db_checkpoint_duration_seconds,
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
            &self.direct_prompt_relays_total,
            &self.daemon_channel_late_replies_total,
            &self.history_loads_total,
            &self.history_load_events_total,
            &self.history_gap_reads_total,
            &self.history_gap_read_events_total,
            &self.history_gap_sources_total,
            &self.recording_appended_events_total,
            &self.recording_appended_event_bytes_total,
            &self.wait_state_catch_ups_total,
            &self.wait_state_catch_up_rows_total,
            &self.wait_state_catch_up_ms_total,
            &self.process_walks_total,
            &self.process_walk_duration_seconds,
            &self.topic_history_only_total,
            &self.topic_renumbers_total,
            &self.topic_lagged_subscriptions_total,
            &self.account_limits_view_rebuilds_total,
            &self.account_limits_view_wait_seconds,
            &self.account_limits_view_probes_total,
            &self.account_limits_view_stale_serves_total,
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
            &self.ended_cards_unchanged_writes_total,
            &self.ended_cards_entries,
            &self.session_event_cache_sessions,
            &self.session_event_cache_events,
            &self.fleet_balance_sessions,
            &self.fleet_balance_binding,
            &self.fleet_balance_waiting_on_operator,
            &self.fleet_quota_expired_session_hours_total,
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
/// a scrape came from. The version is the workspace version plus the
/// abbreviated source revision when the build names one
/// ([`ah_domain_types::build_info_version`]), so every commit a hub is moved
/// to shows as a change.
struct BuildInfo;

impl Render for BuildInfo {
    fn render(&self, out: &mut String) {
        out.push_str("# HELP ah_hub_build_info The running build.\n");
        out.push_str("# TYPE ah_hub_build_info gauge\n");
        out.push_str(&format!(
            "ah_hub_build_info{{version=\"{}\"}} 1\n",
            ah_domain_types::build_info_version()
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
        // G1 f4: every relay outcome, from 0.
        for outcome in ["answered", "queued", "refused", "busy", "error", "relayed"] {
            self.direct_prompt_relays_total.with(&[outcome]);
        }
        // A late reply of a prompt, the case the series was added for, from 0.
        self.daemon_channel_late_replies_total.with(&["prompt"]);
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

    /// The hub's build series carries the same version label as the
    /// daemon's and the proxy's `ah_build_info`.
    #[test]
    fn hub_build_info_carries_the_shared_build_version() {
        let text = HubMetrics::new().render();
        assert!(
            text.contains(&format!(
                "ah_hub_build_info{{version=\"{}\"}} 1\n",
                ah_domain_types::build_info_version()
            )),
            "{text}"
        );
    }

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
