-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- Session-scoped executor identities (specs/Executor-Enrollment.md §3.1.1
-- "Identity domains", Batch K1).
--
-- A per-session VM that enrolls itself holds its own SVID inside the session
-- it runs, so that identity is bound to the session: it is never a placement
-- candidate, the gateway delivers it nothing but its own session's work, and
-- it is renewed only while the session is live. `scope` is `executor` for
-- every existing row (an operator, cloud-VM, BYO or self-enrolled executor,
-- all of which keep today's behaviour) and `session` for such a VM, whose
-- row then names its session and, when there is one, its instance lease.
ALTER TABLE issued_svids ADD COLUMN scope TEXT NOT NULL DEFAULT 'executor'
    CHECK (scope IN ('executor', 'session'));
ALTER TABLE issued_svids ADD COLUMN session_id TEXT
    CHECK (scope <> 'session' OR session_id IS NOT NULL);
ALTER TABLE issued_svids ADD COLUMN lease_id TEXT;
CREATE INDEX idx_issued_svids_session ON issued_svids (tenant, session_id);
