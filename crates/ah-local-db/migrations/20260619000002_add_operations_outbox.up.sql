-- Durable-Execution-State-and-HA M4: operations outbox + executor-side
-- accepted-epoch table.
--
-- See `specs/Public/Durable-Execution-State-and-HA.md` §4/§5 and
-- `specs/Public/Durable-Execution-State-and-HA.milestones.org` M4.
--
--   * `operations` — the durable outbox for every state-changing substrate
--     mutation. The owning replica writes the row IN THE SAME TRANSACTION as
--     its lease/state change, stamped with the canonical identity tuple
--     ({cell_id, shard_id, org_id, shard_epoch, operation_id}) and a
--     provider-native idempotency token derived from `operation_id`. An
--     operations worker claims queued rows (FOR UPDATE SKIP LOCKED on
--     PostgreSQL; an atomic conditional UPDATE on SQLite), and runs each ONLY
--     while its shard epoch is still current. An ambiguous timeout sets the op
--     `uncertain`, resolved by the M3 reconciler (adopt-by-tag, never blind
--     re-create). At-least-once delivery, effectively-once at the provider via
--     the stable token + reconcile.
--
--   * `executor_accepted_epochs` — the executor-side durable record of the
--     HIGHEST accepted `shard_epoch` per `(cell_id, shard_id)`. The executor
--     persists this across process restarts and rejects any RPC carrying a
--     `shard_epoch` below the stored value for that key — so a buffered
--     command from an old shard owner cannot execute, while another shard's
--     independent epoch is unaffected (the key is (cell_id, shard_id), NEVER a
--     single global value and NEVER keyed by team).
--
-- Dialect note: this is the SQLite dialect AND is run verbatim against
-- PostgreSQL by `sqlx::migrate!("./migrations")`. Timestamps are TEXT
-- (ISO-8601 / DB-evaluated), epochs/attempts are INTEGER, so the `Any`-driver
-- stores bind values identically on both backends. A parallel
-- PostgreSQL-flavoured copy is kept in `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS operations (
    -- ULID/UUID. Also the seed the provider idempotency token is derived from.
    operation_id             TEXT PRIMARY KEY,
    -- Canonical identity tuple (§4). (cell_id, shard_id) is the fencing key.
    cell_id                  TEXT NOT NULL,
    shard_id                 TEXT NOT NULL,
    -- org_id is scoping only, never fencing.
    org_id                   TEXT NOT NULL,
    -- The lease this op acts on (NULL for ops not tied to a single lease).
    lease_id                 TEXT,
    -- The shard epoch the op was enqueued at; the worker runs the op ONLY
    -- while shards.epoch for (cell_id, shard_id) still equals this value.
    shard_epoch              INTEGER NOT NULL,
    -- create | delete | stop | start | snapshot | exec
    op_type                  TEXT NOT NULL,
    -- Provider-native idempotency token derived from operation_id (AWS
    -- ClientToken / GCP requestId / deterministic name for weak adapters).
    provider_idempotency_key TEXT NOT NULL,
    -- queued | running | succeeded | uncertain | failed
    state                    TEXT NOT NULL,
    attempt                  INTEGER NOT NULL DEFAULT 0,
    -- DB-time-comparable next attempt gate (ISO-8601 TEXT, NULL = run now).
    next_attempt_at          TEXT,
    -- Worker claim bookkeeping (the node that claimed the row + its deadline).
    claim_owner              TEXT,
    claim_deadline           TEXT,
    -- Provider handle (vm_id / resource uri) learned from the create.
    provider_handle          TEXT,
    -- JSON result/error blob.
    result                   TEXT,
    -- Free-form op input (JSON): tags, payload reference, etc.
    payload                  TEXT,
    created_at               TEXT NOT NULL,
    updated_at               TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_operations_state ON operations(state);
CREATE INDEX IF NOT EXISTS idx_operations_shard ON operations(cell_id, shard_id);
CREATE INDEX IF NOT EXISTS idx_operations_lease ON operations(lease_id);

CREATE TABLE IF NOT EXISTS executor_accepted_epochs (
    -- (cell_id, shard_id) is the fencing key — the accepted epoch is
    -- meaningful ONLY within the same (cell_id, shard_id), never globally and
    -- never by team.
    cell_id        TEXT NOT NULL,
    shard_id       TEXT NOT NULL,
    -- Highest shard_epoch this executor has ever accepted for the key.
    accepted_epoch INTEGER NOT NULL,
    updated_at     TEXT NOT NULL,
    PRIMARY KEY (cell_id, shard_id)
);
