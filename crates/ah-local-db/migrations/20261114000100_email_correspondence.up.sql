-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Tracked correspondence: a record per external email thread an agent
-- conducts, the replies it received and what each says, and the reminder the
-- server prepares when a follow-up passes with no reply
-- (specs/Communication-Channels.md EML-AREQ3; milestone AQ5 of
-- milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org).
--
-- email_threads: one row per thread an agent started (the first message of
-- AQ3, or any message an agent sent from an agent mailbox that opened a
-- conversation). Keyed by the organization and the thread's root
-- `Message-ID` (the id email_agent_messages.thread_id carries).
--
-- * `counterparty`: the first recipient of the thread's first message.
-- * `subject` / `asked`: the thread's subject, and what was asked in it (the
--   subject until the agent or a person records better).
-- * `turn`: whose move it is: 'them' (we wrote, they owe an answer), 'us' (a
--   reply arrived that we have not answered), 'closed' (done; `outcome` says
--   how). A message the agent sends puts the thread back on 'them'; a reply
--   puts it on 'us'.
-- * `last_sent_at` / `last_sent_message_id`: the newest message we sent, which
--   a reminder replies to.
-- * `follow_up_at` / `follow_up_task_id` / `follow_up_text`: the pending
--   follow-up, a one-shot scheduled task (`at` trigger) and the reminder text
--   the agent prepared for it (NULL: the server's default text).
-- * `reminder_request_id`: the approval request of the newest reminder the
--   server prepared (email_outbound_messages carries it).
--
-- email_thread_replies: one row per reply that reached a thread, keyed by the
-- thread and the reply's own `Message-ID`, so a reply delivered twice is one
-- row. `state` is 'new' until someone records what the reply says (`summary`),
-- then 'recorded'. The state is the row's, so it survives restarts.
--
-- email_outbound_messages gains the thread a message answers: a first message
-- has none, a reminder names the thread and the message it replies to. A row
-- with them is sent by the server when its approval request is decided; the
-- agent does not deliver it.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): two new tables and two nullable columns. A build before this
-- migration does not know them.

CREATE TABLE email_threads (
    org_id               TEXT NOT NULL,
    thread_id            TEXT NOT NULL CHECK (length(thread_id) > 0),
    channel_id           TEXT NOT NULL CHECK (length(channel_id) > 0),
    counterparty         TEXT NOT NULL CHECK (length(counterparty) > 0),
    subject              TEXT NOT NULL,
    asked                TEXT NOT NULL,
    owner_kind           TEXT NOT NULL CHECK (owner_kind IN ('agent', 'session', 'task')),
    owner_id             TEXT NOT NULL CHECK (length(owner_id) > 0),
    turn                 TEXT NOT NULL CHECK (turn IN ('them', 'us', 'closed')),
    last_sent_at         TEXT NOT NULL,
    last_sent_message_id TEXT NOT NULL,
    follow_up_at         TEXT,
    follow_up_task_id    TEXT,
    follow_up_text       TEXT,
    reminder_request_id  TEXT,
    outcome              TEXT CHECK (outcome IS NULL
                                     OR outcome IN ('quote', 'order', 'refusal', 'no_answer', 'other')),
    outcome_note         TEXT,
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL,
    PRIMARY KEY (org_id, thread_id)
);

CREATE INDEX idx_email_threads_turn ON email_threads(org_id, turn, updated_at);

CREATE TABLE email_thread_replies (
    org_id      TEXT NOT NULL,
    thread_id   TEXT NOT NULL CHECK (length(thread_id) > 0),
    message_id  TEXT NOT NULL CHECK (length(message_id) > 0),
    sender      TEXT NOT NULL,
    excerpt     TEXT NOT NULL,
    received_at TEXT NOT NULL,
    state       TEXT NOT NULL CHECK (state IN ('new', 'recorded')),
    summary     TEXT,
    recorded_at TEXT,
    recorded_by TEXT,
    PRIMARY KEY (org_id, thread_id, message_id)
);

CREATE INDEX idx_email_thread_replies_state ON email_thread_replies(org_id, thread_id, state);

ALTER TABLE email_outbound_messages ADD COLUMN reply_to_thread_id TEXT;
ALTER TABLE email_outbound_messages ADD COLUMN reply_to_message_id TEXT;
