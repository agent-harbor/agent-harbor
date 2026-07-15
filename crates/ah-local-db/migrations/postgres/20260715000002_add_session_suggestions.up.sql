-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Session-Sharing M9: the moderated-driving proposal queue. PostgreSQL-flavoured
-- copy of the SQLite migration; see the `migrations/` sibling and
-- Session-Sharing.md §"Moderated Driving (Suggest-and-Approve)".

CREATE TABLE IF NOT EXISTS session_suggestions (
    id                          TEXT NOT NULL PRIMARY KEY,
    session_id                  TEXT NOT NULL,
    tenant_id                   TEXT NOT NULL,
    grant_id                    TEXT,
    suggester_id                TEXT NOT NULL,
    suggester_kind              TEXT NOT NULL,
    suggester_display           TEXT NOT NULL,
    suggester_trust             TEXT NOT NULL,
    category                    TEXT,
    body                        TEXT NOT NULL,
    status                      TEXT NOT NULL,
    hold_reason                 TEXT,
    edited_body                 TEXT,
    decided_by                  TEXT,
    decided_at                  BIGINT,
    reason                      TEXT,
    correlated_notification_id  TEXT,
    created_at                  BIGINT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_session_suggestions_session ON session_suggestions(session_id);
CREATE INDEX IF NOT EXISTS idx_session_suggestions_tenant ON session_suggestions(tenant_id);
CREATE INDEX IF NOT EXISTS idx_session_suggestions_status ON session_suggestions(status);
