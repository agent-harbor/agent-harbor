-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Agent Notification Channel, milestone M4: hook-mediated delivery.
--
-- See specs/Agent-Notification-Channel.md § "The primitive: a session-scoped
-- queue".  `ah agent monitor` (M2) keeps its cursor in its own memory: it is
-- one long-lived process, and a restarted reader names its position with
-- `--since`.  A hook-mediated reader is the opposite shape — the agent runs a
-- fresh `ah agent notification-hook` process on every tool call or model
-- step, and each one exits after it has written its output — so the position
-- it has delivered up to must outlive the process, or every invocation would
-- deliver the whole queue again.
--
-- One row per (organization, session, reader).  `last_id` is the highest
-- event id that reader has been handed; draining reads everything after it
-- and advances it in the same transaction, so two concurrent invocations (an
-- agent running tool calls in parallel) cannot both deliver one event.
--
-- `reader` names the delivery mechanism (e.g. `native-hook`), so the readers
-- M5 and M6 add (the proxy note, TUI injection) each keep their own position
-- in the same queue rather than consuming one another's events.
--
-- THIS FILE IS IMMUTABLE once landed. Schema changes are appended as new
-- numbered files; the ah-local-db `migration_policy` test pins its SHA-384.

CREATE TABLE IF NOT EXISTS agent_session_reader_cursors (
    -- Tenant scope, exactly as on agent_session_events: a cursor is only ever
    -- interpreted within its own organization.
    org_id              TEXT NOT NULL,
    session_id          TEXT NOT NULL,
    reader              TEXT NOT NULL,
    -- The highest event id this reader has been handed.  0 is the queue's
    -- "I have seen nothing" sentinel, so a fresh reader starts at the head.
    last_id             INTEGER NOT NULL DEFAULT 0,
    updated_at          TEXT NOT NULL,
    PRIMARY KEY (org_id, session_id, reader)
);
