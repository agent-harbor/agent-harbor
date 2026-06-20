-- Durable-Execution-State-and-HA M5: executor gateways (connection-ownership,
-- axis 2), the durable command work-queue between session workflows and the
-- gateway that owns an executor's QUIC connection, the executor-local
-- non-idempotent command journal, and the durable SSE/event cursor stream.
--
-- See `specs/Public/Durable-Execution-State-and-HA.md` §4 and
-- `specs/Public/Durable-Execution-State-and-HA.milestones.org` M5.
--
--   * `executor_gateways` — connection ownership (axis 2). An executor gateway
--     owns the QUIC connection for each executor it holds, INDEPENDENT of which
--     teams that executor serves (team may be invisible at the QUIC handshake).
--     Sharded by `executor_id`. Carries `owner_node`, a monotonic `epoch`, and a
--     DB-time `lease_deadline` the owner renews by heartbeat. A peer claims an
--     unowned/expired row leaderlessly with the same FOR UPDATE SKIP LOCKED +
--     DB-time pattern as `shards`. Gateway failover is reconnect + reassignment
--     (claim) + redelivery — NEVER connection "adoption" (a live QUIC connection
--     terminates at one server instance).
--
--   * `commands` — the durable work queue. A session workflow enqueues a row
--     (idempotent on `command_id`), carrying the canonical fencing tuple
--     ({cell_id, shard_id, shard_epoch}). The gateway that owns the target
--     executor's connection consumes rows for executors it owns (FOR UPDATE SKIP
--     LOCKED), dispatches over the live QUIC connection, and records the result.
--     The full delivery contract lives in the column set:
--       claim_owner/claim_deadline (DB-time gateway claim, expires → peer
--       reclaims), attempt_count, next_attempt_at (backoff/backpressure gate),
--       priority (per-executor ordering tiebreak), expires_at (TTL → dead-letter),
--       result, error_class (retryable vs terminal → dead-letter), completed_at.
--     States: queued | claimed | sent | succeeded | failed | outcome_unknown |
--     cancelled | dead_letter. `idempotent` = 0 ⇒ a completed command's result is
--     RETRIEVED on redelivery, never re-executed.
--
--   * `executor_command_journal` — the executor-LOCAL non-idempotent journal
--     (NOT just a result cache). States received → started → succeeded | failed |
--     outcome_unknown. A crash observed in `started` reports outcome_unknown and
--     is NEVER auto-re-executed (needs probe/reconcile/compensation/operator).
--     Persisted across executor process restarts (it is a durable DB row in the
--     executor-local database). Redelivery of a completed non-idempotent command
--     returns the stored result.
--
--   * `session_events` + `session_event_cursors` — the durable event log + the
--     per-consumer durable cursor an SSE/WebSocket consumer resumes from after
--     reconnecting to ANY replica (stickiness is an optimization, never the
--     correctness mechanism). The monotonically-increasing `seq` per session is
--     the resumable cursor position.
--
-- Dialect note: this is the SQLite dialect AND is run verbatim against
-- PostgreSQL by `sqlx::migrate!("./migrations")`. Timestamps are TEXT
-- (ISO-8601 / DB-evaluated in DB time), epochs/attempts/seq/priority are
-- INTEGER, booleans are INTEGER (0/1) for `Any`-driver portability, so bind
-- values store identically on both backends. A parallel PostgreSQL-flavoured
-- copy is kept in `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS executor_gateways (
    -- Cell id rides on every fencing tuple (M9 topology needs no API change).
    cell_id        TEXT NOT NULL,
    -- The connection-ownership shard key: the executor whose QUIC connection
    -- this gateway owns. Independent of the team(s) the executor serves.
    executor_id    TEXT PRIMARY KEY,
    -- Owner replica/gateway node (NULL = claimable).
    owner_node     TEXT,
    -- Monotonic gateway-ownership epoch, bumped on each (re)claim.
    epoch          INTEGER NOT NULL DEFAULT 0,
    -- DB-time lease deadline (TEXT ISO-8601). Compared in DB time, never on a
    -- host clock. A peer treats the row as claimable when this is in the past.
    lease_deadline TEXT,
    FOREIGN KEY (owner_node) REFERENCES server_nodes(node_id)
);

CREATE INDEX IF NOT EXISTS idx_executor_gateways_owner ON executor_gateways(owner_node);

CREATE TABLE IF NOT EXISTS commands (
    -- ULID/UUID. Enqueue is idempotent on this (a repeat is a no-op).
    command_id      TEXT PRIMARY KEY,
    -- The executor whose gateway delivers this command (routing key).
    executor_id     TEXT NOT NULL,
    -- Canonical fencing tuple (§4). (cell_id, shard_id) is the fencing key.
    cell_id         TEXT NOT NULL,
    shard_id        TEXT NOT NULL,
    -- org_id is scoping/authorization only, never fencing.
    org_id          TEXT NOT NULL,
    -- The shard epoch the command was enqueued at; stamped onto the executor
    -- RPC so the executor can fence a stale-owner command.
    shard_epoch     INTEGER NOT NULL,
    -- The command verb (e.g. execute_agent, get_session_diff, …).
    verb            TEXT NOT NULL,
    -- JSON payload. Carries REFERENCES to short-lived session-bound secrets,
    -- never long-lived raw credentials (a durable queue row must never become a
    -- standing credential store).
    payload         TEXT,
    -- 0 ⇒ non-idempotent: on redelivery the stored result is RETRIEVED, the
    -- side effect is never re-executed. 1 ⇒ idempotent: retries normally.
    idempotent      INTEGER NOT NULL DEFAULT 1,
    -- queued | claimed | sent | succeeded | failed | outcome_unknown |
    -- cancelled | dead_letter
    state           TEXT NOT NULL,
    -- Gateway claim bookkeeping. A dead gateway's claim expires (DB time) and a
    -- peer reclaims the row — the same leaderless pattern as shards.
    claim_owner     TEXT,
    claim_deadline  TEXT,
    attempt_count   INTEGER NOT NULL DEFAULT 0,
    -- DB-time gate: a requeue/backoff sets this; the command stays queued (not
    -- spun on) while an executor is disconnected.
    next_attempt_at TEXT,
    -- Per-executor ordering tiebreak (higher first, then created_at).
    priority        INTEGER NOT NULL DEFAULT 0,
    -- DB-time TTL; past expiry → dead_letter (never an infinite retry).
    expires_at      TEXT,
    -- JSON result blob recorded on completion (and returned on redelivery).
    result          TEXT,
    -- Drives retry vs dead-letter: a terminal error_class never loops.
    error_class     TEXT,
    created_at      TEXT NOT NULL,
    completed_at    TEXT
);

CREATE INDEX IF NOT EXISTS idx_commands_executor_state
    ON commands(executor_id, state);
CREATE INDEX IF NOT EXISTS idx_commands_shard ON commands(cell_id, shard_id);

CREATE TABLE IF NOT EXISTS executor_command_journal (
    -- Mirrors commands.command_id; the executor-local durable record.
    command_id  TEXT PRIMARY KEY,
    -- 0 = non-idempotent (journalled), 1 = idempotent (result-cache only).
    idempotent  INTEGER NOT NULL,
    -- received | started | succeeded | failed | outcome_unknown
    state       TEXT NOT NULL,
    -- The stored result returned on redelivery of a COMPLETED command (never
    -- a re-execution of the side effect).
    result      TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS session_events (
    -- The session the event belongs to (the cursor stream key).
    session_id TEXT NOT NULL,
    -- Monotonic per-session sequence number — the resumable cursor position.
    seq        INTEGER NOT NULL,
    -- Event kind + JSON payload.
    kind       TEXT NOT NULL,
    payload    TEXT,
    created_at TEXT NOT NULL,
    PRIMARY KEY (session_id, seq)
);

CREATE INDEX IF NOT EXISTS idx_session_events_session ON session_events(session_id);

CREATE TABLE IF NOT EXISTS session_event_cursors (
    -- (session_id, consumer_id) — a durable per-consumer resume position so a
    -- consumer reconnecting to ANY replica resumes with no gap or duplication.
    session_id  TEXT NOT NULL,
    consumer_id TEXT NOT NULL,
    -- The highest seq this consumer has durably acknowledged.
    acked_seq   INTEGER NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (session_id, consumer_id)
);
