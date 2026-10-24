-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- A session's user-set priority (specs/Inbox-Prioritization.md, Session
-- Priority): one of `urgent`, `high`, `normal`, `low`, spelled as the REST
-- contract and the CLI spell it.
--
-- Stored on the session row so it survives daemon restarts and session
-- resumes. Rows written before this migration had no priority, which the spec
-- defines as `normal`, so the column defaults to it and is never NULL. The
-- CHECK keeps a misspelled level out of the table instead of letting every
-- reader guess what it means.

ALTER TABLE sessions ADD COLUMN priority TEXT NOT NULL DEFAULT 'normal'
    CHECK (priority IN ('urgent', 'high', 'normal', 'low'));
