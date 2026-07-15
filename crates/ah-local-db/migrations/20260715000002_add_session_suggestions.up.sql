-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Session-Sharing M9: the moderated-driving **proposal queue**
-- (Session-Sharing.md §"Moderated Driving (Suggest-and-Approve)"). A row is a
-- proposal a suggester (a suggest-grant grantee, a drive grantee capped at
-- suggest, or an advisor agent) submitted for approval. It is NOT delivered to
-- the agent while pending; only an approver's approve / edit-and-approve
-- delivers it. This reuses the Delegated-Agent draft-approval PATTERN
-- (delegated_agent_pending_drafts): a pending → decided lifecycle, an
-- edited_body for edit-and-approve, a dismiss reason, and a correlated
-- notification id — but self-contained (no FK to delegated_agents / AMPA
-- installs), keyed on the session instead.
--
-- Dialect note: SQLite dialect, run verbatim by `sqlx::migrate!` against the
-- local single-node store; a PostgreSQL-flavoured copy is kept in
-- `migrations/postgres/`.

CREATE TABLE IF NOT EXISTS session_suggestions (
    -- Unique proposal id (UUID/ULID).
    id                          TEXT NOT NULL PRIMARY KEY,
    -- The session this proposal targets.
    session_id                  TEXT NOT NULL,
    -- The owning tenant (list/resolve are tenant-scoped).
    tenant_id                   TEXT NOT NULL,
    -- The share grant the suggester came through, when via a share token.
    -- NULL for a tenant/advisor-originated proposal.
    grant_id                    TEXT,
    -- The suggester's roster participant id.
    suggester_id                TEXT NOT NULL,
    -- The suggester's participant kind wire tag ('collaborator' | 'agent' | …).
    suggester_kind              TEXT NOT NULL,
    -- The suggester's display name (nested attribution header).
    suggester_display           TEXT NOT NULL,
    -- The suggester's trust at submit time ('trusted' | 'untrusted'); an
    -- untrusted proposal is elevated to trusted only when an approver vouches.
    suggester_trust             TEXT NOT NULL,
    -- The org-context request category the proposal is scoped to, if named.
    category                    TEXT,
    -- The proposed message body.
    body                        TEXT NOT NULL,
    -- Lifecycle status: 'pending' | 'approved' | 'dismissed' | 'expired'.
    status                      TEXT NOT NULL,
    -- Why the proposal was held (advisory / under_granted / …), for audit.
    hold_reason                 TEXT,
    -- The edited body an edit-and-approve delivered instead of `body`.
    edited_body                 TEXT,
    -- Who resolved the proposal (approver / editor / dismisser).
    decided_by                  TEXT,
    -- Decision time, unix epoch seconds.
    decided_at                  INTEGER,
    -- Dismiss reason returned to the suggester.
    reason                      TEXT,
    -- Correlated notification id (wakes the approver's inbox card / awaiter).
    correlated_notification_id  TEXT,
    -- Creation time, unix epoch seconds.
    created_at                  INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_session_suggestions_session ON session_suggestions(session_id);
CREATE INDEX IF NOT EXISTS idx_session_suggestions_tenant ON session_suggestions(tenant_id);
CREATE INDEX IF NOT EXISTS idx_session_suggestions_status ON session_suggestions(status);
