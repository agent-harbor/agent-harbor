-- Durable-Execution-State-and-HA M1: instance-lease schema + write-ahead store.
--
-- This migration adds the durable foundation for the instance-lease layer
-- specified in `specs/Public/Durable-Execution-State-and-HA.md` §1, §2, §4:
--
--   * `instance_leases` — the single source of truth for "AH asked a
--     substrate to create something that must eventually be destroyed."
--     One row per provisioned unit (cloud VM, devcontainer, pod, Nomad
--     alloc, local VM). It carries BOTH the observed lifecycle `state`
--     and the goal `desired` the reconciler drives toward (the
--     controller/reconcile pattern), plus the `lease_kind` that
--     distinguishes an ephemeral per-session sandbox from a managed
--     executor host with a full stop/start lifecycle (§2).
--   * `server_nodes` — the replica registry + liveness used by the
--     active-active fleet (§4).
--   * `shards` — team/session ownership (axis 1), keyed by the splittable
--     `shard_id = org_id:shard_kind:partition_id`. The ownership/epoch/
--     DB-time-lease columns are present so the key is stable from M1, but
--     they are finalized (claim/renew semantics) in M4.
--
-- The crash-safe write-ahead invariants enforced by the LeaseStore over
-- this table (see `crates/ah-local-db/src/instance_leases.rs`):
--
--   I1 — Intent before action: a `creating` row is committed BEFORE any
--        substrate create call, so a crash always leaves a durable trace.
--   I2 — Tag idempotency: the `lease_id` (+ an `ah-owner=<deployment-id>`
--        tag) is stamped into the create request so reconciliation can
--        match a discovered resource back to its lease by tag.
--   I3 — Confirm before terminal: a lease reaches `terminated` only after
--        the substrate confirms the resource is gone.
--
-- Dialect note: this file is the SQLite dialect AND is run verbatim
-- against PostgreSQL by `Database::open_postgres` (both go through
-- `sqlx::migrate!("./migrations")`). To stay portable across both
-- backends over the sqlx `Any` driver, timestamps are TEXT (ISO-8601),
-- the `shard_epoch`/`epoch` columns are INTEGER, and there are no
-- `TIMESTAMPTZ`/dialect-specific types. A parallel PostgreSQL-flavoured
-- copy is kept in `migrations/postgres/` per the established convention.

CREATE TABLE IF NOT EXISTS server_nodes (
    -- Replica node id (e.g. a host/process identifier).
    node_id      TEXT PRIMARY KEY,
    -- The binary/schema version this replica is running (drives the
    -- hot-upgrade salvage window in M6).
    version      TEXT NOT NULL,
    -- Internal RPC endpoint a peer uses to proxy owner-routed requests.
    endpoint     TEXT NOT NULL,
    started_at   TEXT NOT NULL,
    heartbeat_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS shards (
    -- Cell id rides on every fencing tuple so the move into a cell-based
    -- topology (M9) needs no API-contract change. Single-cell deployments
    -- use a stable constant (e.g. "default").
    cell_id             TEXT NOT NULL,
    -- The splittable ownership key: org_id : shard_kind : partition_id.
    -- A small org is one partition; a hot org subdivides without changing
    -- any API contract.
    shard_id            TEXT PRIMARY KEY,
    org_id              TEXT NOT NULL,
    partition_id        TEXT NOT NULL,
    -- Owner replica (NULL = claimable). Claim/renew semantics land in M4.
    owner_node          TEXT,
    -- The shard_epoch: meaningful ONLY for this shard_id. Compared only
    -- within the same (cell_id, shard_id).
    epoch               INTEGER NOT NULL DEFAULT 0,
    -- DB-time lease deadline (TEXT ISO-8601 for dialect portability; the
    -- DB-time comparison discipline is enforced in M4).
    lease_deadline      TEXT,
    -- Non-NULL during a split/merge (M4 cutover epoch machinery).
    split_state         TEXT,
    split_cutover_epoch INTEGER,
    FOREIGN KEY (owner_node) REFERENCES server_nodes(node_id)
);

CREATE INDEX IF NOT EXISTS idx_shards_owner ON shards(owner_node);
CREATE INDEX IF NOT EXISTS idx_shards_org ON shards(org_id);

CREATE TABLE IF NOT EXISTS instance_leases (
    -- ULID/UUID; also stamped into the substrate as the `lease_id` tag (I2).
    lease_id            TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL,
    session_id          TEXT,
    -- Batch/fleet grouping (adapter `session_group_id`).
    session_group_id    TEXT,
    -- aws-ec2|gcp-compute|…|kube-pod|nomad-job|devcontainer|tart
    orchestrator        TEXT NOT NULL,
    -- session_instance | managed_executor_host (see §2). The store rejects
    -- desired=stopped for a session_instance lease.
    lease_kind          TEXT NOT NULL,
    -- Observed lifecycle state machine (§2):
    --   intended|creating|running|stopping|stopped|draining|terminating|terminated|failed
    state               TEXT NOT NULL,
    -- The goal the reconciler drives toward: running|stopped|terminated.
    desired             TEXT NOT NULL,
    -- Substrate identity, learned as it becomes known (NULL right after intent).
    cloud_resource_uri  TEXT,
    vm_id               TEXT,
    -- SPIFFE id once enrolled (joins `executors`).
    executor_id         TEXT,
    region              TEXT,
    -- Shard key: the lease is owned by whichever replica currently owns this
    -- shard. team_id is carried for scoping (§4: org_id/team scoping, never
    -- fencing); shard_id is the fencing key.
    team_id             TEXT NOT NULL,
    shard_id            TEXT,
    -- Bookkeeping.
    cost_estimate_usd_per_hr REAL,
    -- Last time the reconciler confirmed it alive via `list`/heartbeat.
    last_seen_at        TEXT,
    -- JSON: instance type, image ref, starting-point id, etc.
    attributes          TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_leases_desired_state ON instance_leases(desired, state);
CREATE INDEX IF NOT EXISTS idx_leases_team ON instance_leases(team_id);
CREATE INDEX IF NOT EXISTS idx_leases_shard ON instance_leases(shard_id);
CREATE INDEX IF NOT EXISTS idx_leases_session ON instance_leases(session_id);
