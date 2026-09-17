-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Fleet Connect M1: the executor plane's writer side of the tamper-evident
-- policy decision record, the per-org executor policy that can withhold
-- `executor.self_enroll` org-wide, and the owner binding that makes a
-- self-enrolled executor owner-scoped for placement.
--
-- See specs/Public/Executor-Enrollment.md §2.4.5 (self-enrolling your own
-- machine is not an admin action) and §3.4.1 (the named verb matrix, the
-- `policy_decision_log` schema, and the append-only + tamper-evident
-- requirements).
--
-- Deliberate deviations from the §3.4.1 DDL, both forced by the shared
-- `sqlx::Any` pool that serves SQLite locally and PostgreSQL hosted:
--
--   * `decided_at` is a Unix-epoch INTEGER rather than TIMESTAMPTZ. The `Any`
--     driver has no portable TIMESTAMPTZ mapping; `issued_svids.issued_at` set
--     this precedent. The value is still an absolute instant in UTC.
--   * `prev_hash` / `event_hash` are BLOB here and BYTEA in the PostgreSQL
--     twin, matching `bootstrap_pickups.full_payload`'s portable byte column.
--   * The isolation column is `org_id`, not §3.4.1's `tenant_id`. This schema
--     completed the repo-wide tenant→org rename, and
--     `tests/tenant_to_org_migration.rs` enforces that no table reintroduces a
--     `tenant_id` column. The value is the same tenant identifier the spec
--     names.

PRAGMA foreign_keys = ON;

-- =============================================================================
-- policy_decision_log — one row per authorization decision on a privileged
-- executor verb, ALLOW and DENY alike.
--
-- `actor_id_hash` is a tenant-scoped hash of the principal, never the raw
-- SPIFFE/OIDC subject: the decision record must survive export and review
-- without becoming a directory of who works where. `seq` is per-tenant
-- monotonic and anchors the chain; `prev_hash` is the previous row's
-- `event_hash` for the same tenant (32 zero bytes for the tenant's genesis
-- row), so any rewrite of an earlier row invalidates every later link.
-- =============================================================================
CREATE TABLE IF NOT EXISTS policy_decision_log (
    org_id         TEXT NOT NULL,
    seq            INTEGER NOT NULL,   -- per-tenant monotonic, starts at 1
    decision_id    TEXT NOT NULL,      -- UUIDv4/ULID, globally unique
    request_id     TEXT NOT NULL,
    -- Tenant-scoped hash of the acting principal. NEVER a raw principal id.
    actor_id_hash  TEXT NOT NULL,
    executor_id    TEXT,               -- the resource the verb targeted
    verb           TEXT NOT NULL,      -- executor.self_enroll | executor.share | ...
    decision       TEXT NOT NULL CHECK (decision IN ('allow', 'deny')),
    reason_code    TEXT NOT NULL,
    policy_version TEXT NOT NULL,
    access_epoch   INTEGER NOT NULL,   -- tenant membership/permission generation
    trace_id       TEXT NOT NULL,      -- W3C Trace Context
    decided_at     INTEGER NOT NULL,   -- Unix seconds, UTC
    prev_hash      BLOB NOT NULL,
    event_hash     BLOB NOT NULL,
    PRIMARY KEY (org_id, seq)
);

CREATE UNIQUE INDEX IF NOT EXISTS policy_decision_log_decision_id_uq
    ON policy_decision_log(decision_id);

-- Serves both the per-actor audit view and the per-user mint rate limit, which
-- counts this tenant's recent ALLOW rows for one actor rather than keeping a
-- second, replica-local counter that a multi-replica control plane would split.
CREATE INDEX IF NOT EXISTS idx_policy_decision_log_actor_window
    ON policy_decision_log(org_id, actor_id_hash, verb, decided_at);

-- Append-only: the record is evidence, so a later UPDATE or DELETE is a bug or
-- an attack, never a maintenance operation. SQLite has no per-table grants, so
-- the deny is expressed as BEFORE triggers that abort the statement.
CREATE TRIGGER IF NOT EXISTS policy_decision_log_no_update
BEFORE UPDATE ON policy_decision_log
BEGIN
    SELECT RAISE(ABORT, 'policy_decision_log is append-only');
END;

CREATE TRIGGER IF NOT EXISTS policy_decision_log_no_delete
BEFORE DELETE ON policy_decision_log
BEGIN
    SELECT RAISE(ABORT, 'policy_decision_log is append-only');
END;

-- =============================================================================
-- org_executor_policies — the tenant's executor-plane policy.
--
-- An absent row means "the defaults", so a tenant that has never expressed a
-- policy behaves exactly as §2.4.5 specifies: `executor.self_enroll` is offered
-- and members hold it. Setting `self_enroll_allowed = 0` is the org-wide
-- revocation; `policy_name` is what the `403 self_enroll_forbidden` body names
-- so the daemon can tell the user which policy stopped it rather than
-- inventing a local-only fallback.
--
-- `access_epoch` lives here, alongside the policy, because it is the same
-- tenant-level generation counter §3.4.1 pins on every decision: it is bumped
-- when a member's roles change, when they are removed from the org, or when the
-- policy itself changes. Co-locating it keeps "what was in force when this
-- decision was made?" a single row read on the decision path.
-- =============================================================================
CREATE TABLE IF NOT EXISTS org_executor_policies (
    org_id              TEXT PRIMARY KEY,
    -- 1 ⇒ the tenant offers executor.self_enroll (the default).
    -- 0 ⇒ revoked org-wide; every self-enroll mint fails closed with 403.
    self_enroll_allowed INTEGER NOT NULL DEFAULT 1 CHECK (self_enroll_allowed IN (0, 1)),
    policy_name         TEXT NOT NULL DEFAULT 'executor.self_enroll.default',
    policy_version      TEXT NOT NULL DEFAULT 'v1',
    access_epoch        INTEGER NOT NULL DEFAULT 0 CHECK (access_epoch >= 0),
    updated_at          INTEGER NOT NULL DEFAULT 0
);

-- =============================================================================
-- issued_svids.owner_user_id — the owner binding behind §2.4.5's owner scoping.
--
-- NULL ⇒ not owner-scoped (every operator/cloud enrollment, i.e. every row that
-- existed before this migration). Non-NULL ⇒ the enrolling user; placement only
-- considers the executor for that user's own sessions until the enrollment is
-- widened with `ah enroll share --team <id>`.
--
-- The value is carried on the server-minted bootstrap token and written at
-- redemption, so the executor cannot choose its own owner.
-- =============================================================================
ALTER TABLE issued_svids ADD COLUMN owner_user_id TEXT;

CREATE INDEX IF NOT EXISTS idx_issued_svids_owner
    ON issued_svids(tenant, owner_user_id);
