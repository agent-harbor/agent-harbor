-- Durable-Execution-State-and-HA M3: unknown-resource quarantine.
--
-- A tagged resource that carries our `ah-owner=<deployment-id>` tag but has
-- NO matching `instance_leases` row is NEVER deleted on first sight
-- (`specs/Public/Durable-Execution-State-and-HA.md` §3). It can be the
-- legitimate result of a DB restore to an earlier point, an
-- eventually-consistent provider `list`, a delayed/partial tag write, an
-- in-progress import/migration, a temporarily-unreachable DB, or a deliberate
-- recovery. The reconciler instead records it durably here and only deletes
-- after it persists across >= 2 successful inventory scans AND meets a minimum
-- age, no restore/migration marker is set, and an operator alert was emitted.
--
-- Dialect note: SQLite dialect, also run verbatim against PostgreSQL via the
-- sqlx `Any` driver (timestamps TEXT ISO-8601, counters INTEGER). A parallel
-- PostgreSQL copy lives in `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS unknown_resource_quarantine (
    -- The deployment + orchestrator + substrate id uniquely identify a
    -- discovered-but-unleased resource. The orchestrator is part of the key
    -- because two substrates could (in principle) mint the same vm_id string.
    orchestrator        TEXT NOT NULL,
    vm_id               TEXT NOT NULL,
    -- The `ah-owner` tag value we saw on the resource (deployment ownership
    -- verification, §3 step 1).
    owner               TEXT NOT NULL,
    -- The `ah-lease-id` tag value, if the resource carried one (an orphan
    -- whose lease row is missing entirely).
    lease_id            TEXT,
    cloud_resource_uri  TEXT,
    session_group_id    TEXT,
    -- Count of DISTINCT successful inventory scans in which this resource was
    -- observed (>= 2 required before deletion, §3 step 2).
    scan_count          INTEGER NOT NULL DEFAULT 1,
    -- First time this resource was seen by the reconciler; the minimum-age
    -- threshold (§3 step 2) is measured from here.
    first_seen_at       TEXT NOT NULL,
    last_seen_at        TEXT NOT NULL,
    -- Set once the operator alert (§3 step 4) has been emitted, so we don't
    -- re-alert on every scan.
    alerted_at          TEXT,
    -- Set once the resource has been deleted (the durable record is retained
    -- so a late re-appearance does not restart the quarantine clock from
    -- scratch and is treated as a re-confirmation of the same resource).
    deleted_at          TEXT,
    PRIMARY KEY (orchestrator, vm_id)
);

CREATE INDEX IF NOT EXISTS idx_quarantine_owner
    ON unknown_resource_quarantine(owner);
