-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Approval requests and session capabilities on the login-request substrate
-- (specs/Interactive-Login-Requests.md § Approval requests, APR-AREQ2 and
-- APR-AREQ4; milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org
-- AQ2).
--
-- A `login_requests` row keeps its lifecycle (`pending -> completed |
-- expired | withdrawn`), its task and session links, its expiry and its
-- tenant scoping; two columns say what kind of request it is and carry what
-- that kind needs beyond them:
--
-- * `kind`: `login` (every row before this migration), `approval` (an agent's
--   irreversible outward step waiting on a person), `capability_grant` (a
--   capability granted to one session; `pending` means in force, `withdrawn`
--   revoked, `expired` past its expiry) or `capability_policy` (the ceiling,
--   defaults and profiles of the organization or the workspace).
-- * `approval`: the JSON document of an approval, a grant or a policy: for an
--   approval the step's exact content, the evidence, the required
--   Organizational-Context category, the decision and the append-only audit
--   trail. NULL for a login.
--
-- An approval request has no provider and no profile; it stores
-- `provider = 'approval'` and `profile_path = ''` so the NOT NULL columns of
-- the login lineage stay as they were.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): one defaulted column and one nullable column. A build before this
-- migration reads every row as a login request; it never lists an approval
-- request it did not create, and does not know the table's new rows exist.

ALTER TABLE login_requests ADD COLUMN kind TEXT NOT NULL DEFAULT 'login';
ALTER TABLE login_requests ADD COLUMN approval TEXT;

CREATE INDEX idx_login_requests_kind ON login_requests(org_id, kind, status);
