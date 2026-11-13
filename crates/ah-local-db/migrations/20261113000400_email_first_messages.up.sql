-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The first message an agent sends to an address it has no thread with, and
-- the addresses a mailbox must no longer write to
-- (specs/Communication-Channels.md EML-AREQ2; milestone AQ3 of
-- milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org).
--
-- email_outbound_messages: one row per first message, keyed by the approval
-- request (login_requests, kind 'approval') whose decision lets it go out.
-- The row holds what the approval request does not: the mailbox it leaves
-- from, the subject and the owner a reply is dispatched to. The recipient and
-- the text that is sent are the approved ones; neither comes from the agent
-- at send time.
--
-- * `state`: 'awaiting' (not sent; waits on the decision), 'sending' (claimed
--   by one sender, exactly once), 'sent', or 'refused' (never sent: the
--   address was suppressed when the decision came; `refusal` says why).
-- * `message_id` / `thread_id`: the sent message's RFC 5322 Message-ID and its
--   thread, once sent (the same ids email_agent_messages records).
--
-- email_suppressions: one row per address a mailbox's organization must not
-- send to again, after a hard bounce (RFC 3464 status 5.x.x) or a complaint
-- (RFC 5965 feedback report). Scoped by organization: one organization's
-- bounce never silences another's mail.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new tables. A build before this migration does not know them.

CREATE TABLE email_outbound_messages (
    org_id     TEXT NOT NULL,
    request_id TEXT NOT NULL CHECK (length(request_id) > 0),
    channel_id TEXT NOT NULL CHECK (length(channel_id) > 0),
    to_address TEXT NOT NULL CHECK (length(to_address) > 0),
    subject    TEXT NOT NULL,
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('agent', 'session', 'task')),
    owner_id   TEXT NOT NULL CHECK (length(owner_id) > 0),
    state      TEXT NOT NULL CHECK (state IN ('awaiting', 'sending', 'sent', 'refused')),
    message_id TEXT,
    thread_id  TEXT,
    refusal    TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (org_id, request_id)
);

CREATE TABLE email_suppressions (
    org_id        TEXT NOT NULL,
    address       TEXT NOT NULL CHECK (length(address) > 0),
    reason        TEXT NOT NULL CHECK (reason IN ('hard_bounce', 'complaint')),
    code          TEXT NOT NULL,
    channel_id    TEXT NOT NULL,
    suppressed_at TEXT NOT NULL,
    PRIMARY KEY (org_id, address)
);
