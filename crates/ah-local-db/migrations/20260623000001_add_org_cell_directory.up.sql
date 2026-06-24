-- Durable-Execution-State-and-HA M9: the org→cell directory + routing-generation
-- (routing-epoch) fencing for cell-to-cell org moves.
--
-- See `specs/Public/Durable-Execution-State-and-HA.md` §"Scaling evolution: a
-- cell-based topology (target)" and `…milestones.org` M9.
--
-- The single-cell HA design (M1–M8) wraps the whole control plane in a regional
-- CELL and assigns each org a HOME CELL. `cell_id` already rides on every fencing
-- tuple (shards / operations / commands / executor_gateways), so the per-cell
-- control plane reuses M1–M8 UNCHANGED. The only NEW infrastructure is the
-- org→cell directory — routing + identity-discovery metadata ONLY, never tenant
-- execution state — so a directory incident can misroute at worst, never corrupt
-- session/lease/billing data.
--
--   * `org_cell_routes` — the authoritative directory row per org. It carries a
--     monotonic `routing_epoch` (the cell-level analogue of `shards.epoch`): the
--     "home-cell generation". A cell-to-cell move CAS-bumps this epoch, and every
--     internally-routed write is fenced on it. There is NO dual-write interval:
--     the source cell rejects writes once its generation is stale, and the target
--     rejects any request carrying an older generation. The `state` column drives
--     the cold-move state machine (active → preparing → source_fenced → cutover →
--     active). `move_*` columns record the in-flight move; on completion they are
--     folded into a versioned history row.
--
--   * `org_cell_route_history` — the VERSIONED org-move records. One immutable row
--     per (org_id, routing_epoch) transition: the audit + replay trail for every
--     home-cell generation an org has ever had. Lets the directory answer "where
--     did org X live at epoch e" and proves a move happened.
--
--   * `org_cell_route_cache` — the heavily-cached last-known routing an edge/cell
--     serves WHEN THE DIRECTORY IS UNAVAILABLE. It is written on every successful
--     authoritative read so the cache is warm. Reads from it are SAFE-WHEN-
--     UNAVAILABLE (serve last-known routing); only org-MOVE operations fail closed
--     when the authoritative directory cannot be reached. The cache can only ever
--     misroute to a now-stale cell — which the destination cell's routing-epoch
--     fence then rejects — never admit a stale-generation WRITE.
--
-- Dialect note: SQLite dialect, run verbatim against PostgreSQL by
-- `sqlx::migrate!`. Timestamps are TEXT (DB-evaluated DB time); the routing epoch
-- is INTEGER. A PostgreSQL-flavoured copy lives in `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS org_cell_routes (
    -- The org whose home cell this row routes. PK: exactly one home-cell route
    -- per org at any time.
    org_id          TEXT PRIMARY KEY,
    -- The org's current home cell. Requests for the org route here.
    home_cell_id    TEXT NOT NULL,
    -- The MONOTONIC home-cell generation (routing epoch). This is to cells what
    -- `shards.epoch` is to shards: every internally-routed write carries it and
    -- is fenced on it. A move CAS-bumps it; a stale write is rejected.
    routing_epoch   INTEGER NOT NULL DEFAULT 0,
    -- The cold-move state machine:
    --   active        — steady state; writes admitted at routing_epoch.
    --   preparing     — target importing a read-only snapshot; source still
    --                   authoritative + still admitting writes at routing_epoch.
    --   source_fenced — source has installed its write fence at routing_epoch and
    --                   drained; NO new writes admitted on EITHER side (this is the
    --                   instant that guarantees no dual-write interval).
    --   cutover       — directory CAS'd (source,e)->(target,e+1); target admits
    --                   writes at e+1, source permanently rejects epoch <= e.
    -- `cutover` collapses back to `active` once the source is reconciled/retired.
    state           TEXT NOT NULL DEFAULT 'active'
                       CHECK (state IN ('active','preparing','source_fenced','cutover')),
    -- The in-flight move, NULL outside a move.
    move_id         TEXT,
    source_cell_id  TEXT,
    target_cell_id  TEXT,
    created_at      TEXT NOT NULL,
    updated_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_org_cell_routes_home ON org_cell_routes(home_cell_id);

CREATE TABLE IF NOT EXISTS org_cell_route_history (
    -- One immutable row per home-cell generation an org has ever had. Together
    -- (org_id, routing_epoch) uniquely identify a versioned org-move record.
    org_id          TEXT NOT NULL,
    routing_epoch   INTEGER NOT NULL,
    home_cell_id    TEXT NOT NULL,
    -- The move that produced this generation (NULL for the genesis registration).
    move_id         TEXT,
    source_cell_id  TEXT,
    target_cell_id  TEXT,
    -- What this history row records: 'register' | 'move'.
    kind            TEXT NOT NULL CHECK (kind IN ('register','move')),
    recorded_at     TEXT NOT NULL,
    PRIMARY KEY (org_id, routing_epoch)
);

CREATE INDEX IF NOT EXISTS idx_org_cell_route_history_move ON org_cell_route_history(move_id);

CREATE TABLE IF NOT EXISTS org_cell_route_cache (
    -- The heavily-cached last-known routing an edge/cell serves when the
    -- authoritative directory is unavailable. Refreshed on every successful
    -- authoritative read. PK org_id: one cached route per org.
    org_id          TEXT PRIMARY KEY,
    home_cell_id    TEXT NOT NULL,
    routing_epoch   INTEGER NOT NULL,
    -- When this cache entry was last refreshed from the authoritative directory.
    cached_at       TEXT NOT NULL
);
