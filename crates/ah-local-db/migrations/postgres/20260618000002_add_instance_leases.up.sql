-- Durable-Execution-State-and-HA M1: instance-lease schema (PostgreSQL).
--
-- PostgreSQL equivalent of the SQLite `instance_leases` migration. See
-- specs/Public/Durable-Execution-State-and-HA.md §1/§2/§4 and the SQLite
-- up-migration for the full design narrative (the I1/I2/I3 write-ahead
-- invariants, the two lease kinds, and the splittable shard key).
--
-- Types are kept TEXT/INTEGER/REAL so the `Any`-driver LeaseStore binds
-- values identically on SQLite and PostgreSQL (matching the convention
-- established by vault_devices / vault_objects). Timestamps are ISO-8601
-- TEXT; the DB-time lease-deadline comparison discipline (TIMESTAMPTZ +
-- transaction_timestamp()) is finalized in M4 when the claim/renew
-- semantics land.

CREATE TABLE IF NOT EXISTS server_nodes (
    node_id      TEXT PRIMARY KEY,
    version      TEXT NOT NULL,
    endpoint     TEXT NOT NULL,
    started_at   TEXT NOT NULL,
    heartbeat_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS shards (
    cell_id             TEXT NOT NULL,
    shard_id            TEXT PRIMARY KEY,
    org_id              TEXT NOT NULL,
    partition_id        TEXT NOT NULL,
    owner_node          TEXT REFERENCES server_nodes(node_id),
    epoch               INTEGER NOT NULL DEFAULT 0,
    lease_deadline      TEXT,
    split_state         TEXT,
    split_cutover_epoch INTEGER
);

CREATE INDEX IF NOT EXISTS idx_shards_owner ON shards(owner_node);
CREATE INDEX IF NOT EXISTS idx_shards_org ON shards(org_id);

CREATE TABLE IF NOT EXISTS instance_leases (
    lease_id            TEXT PRIMARY KEY,
    tenant_id           TEXT NOT NULL,
    session_id          TEXT,
    session_group_id    TEXT,
    orchestrator        TEXT NOT NULL,
    lease_kind          TEXT NOT NULL,
    state               TEXT NOT NULL,
    desired             TEXT NOT NULL,
    cloud_resource_uri  TEXT,
    vm_id               TEXT,
    executor_id         TEXT,
    region              TEXT,
    team_id             TEXT NOT NULL,
    shard_id            TEXT,
    cost_estimate_usd_per_hr REAL,
    last_seen_at        TEXT,
    attributes          TEXT,
    created_at          TEXT NOT NULL,
    updated_at          TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_leases_desired_state ON instance_leases(desired, state);
CREATE INDEX IF NOT EXISTS idx_leases_team ON instance_leases(team_id);
CREATE INDEX IF NOT EXISTS idx_leases_shard ON instance_leases(shard_id);
CREATE INDEX IF NOT EXISTS idx_leases_session ON instance_leases(session_id);
