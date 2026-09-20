-- Durable-Execution-State-and-HA M6: the coordinated hot-upgrade salvage-window
-- extension.
--
-- See `specs/Public/Durable-Execution-State-and-HA.md` §6 and
-- `specs/Public/Durable-Execution-State-and-HA.milestones.org` M6, plus the
-- re-adoption handoff in `specs/Public/Daemon-Hot-Upgrades.md` (Phase 4b).
--
-- A hot upgrade is the cooperative case of crash recovery: the old daemon
-- exits, a new one starts, both share this durable store, and the new process
-- runs the SAME reconcile path on startup. The reconciler must NOT reap a
-- `running` lease merely because the server bounced and dropped its in-memory
-- control connection — "salvageable" is defined by the executor re-heartbeating
-- within the salvage window (§6), which derives from the canonical
-- `reattach_window` (Executor-Enrollment.md) and is clamped `>= reattach_window`.
--
-- A COORDINATED upgrade publishes the new version in `server_nodes` and
-- EXTENDS the salvage window for the drain interval so in-flight agent sessions
-- ride through the restart untouched. This table is the DURABLE carrier of that
-- extension: it survives the process bounce, so the freshly-started successor's
-- reconciler startup pass reads the still-active extension and honours the
-- longer window before it admits new launches. The extension is scoped by
-- `deployment_id` (the `ah-owner` tag value the reconciler inventories by) and
-- is active only until `extension_deadline`, compared in DATABASE TIME — never
-- on a host clock — exactly like the §4 shard/gateway lease deadlines.
--
-- Dialect note: this is the SQLite dialect AND is run verbatim against
-- PostgreSQL by `sqlx::migrate!("./migrations")`. Timestamps are TEXT
-- (ISO-8601, DB-evaluated), durations are INTEGER seconds, so bind values store
-- identically on both backends. A parallel PostgreSQL-flavoured copy is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS salvage_window_extensions (
    -- The deployment whose reconciler honours this extension (the `ah-owner`
    -- tag value). One active extension per deployment; a re-extension upserts.
    deployment_id      TEXT PRIMARY KEY,
    -- The extended salvage window, in seconds. The reconciler uses
    -- max(configured_salvage_window, this) while the extension is active.
    window_secs        INTEGER NOT NULL,
    -- The node that published the extension (the upgrade successor), for audit.
    extended_by_node   TEXT,
    -- The successor's version, mirrored from `server_nodes` for audit.
    extended_to_version TEXT,
    -- DB-time deadline (TEXT ISO-8601). The extension is active while
    -- extension_deadline > db_now (compared in DB time). Past it, the
    -- reconciler reverts to its configured salvage window.
    extension_deadline TEXT NOT NULL,
    created_at         TEXT NOT NULL,
    updated_at         TEXT NOT NULL
);
