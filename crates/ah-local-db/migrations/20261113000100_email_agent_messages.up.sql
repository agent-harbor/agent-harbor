-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The messages an agent sent from an agent mailbox, and the thread and owner
-- of each (specs/Communication-Channels.md EML-AREQ1; milestone AQ1 of
-- milestones/2026-11-12-Agent-Driven-Acquisition-Gaps.milestones.org).
--
-- One row per outbound message, keyed by its RFC 5322 `Message-ID` (angle
-- brackets stripped). A message from a sender with no binding that names one
-- of these ids in its `In-Reply-To` or `References` is a reply to a thread an
-- agent started, and is dispatched to the row's owner.
--
-- * `channel_id`: the `channels` row of the mailbox the message left from; a
--   reply is matched only against messages its own mailbox sent.
-- * `thread_id`: the `Message-ID` of the first message of the thread; a
--   message the agent sent in answer to a reply keeps the thread of the
--   message it answers.
-- * `recipients`: the `To` addresses, comma-separated; `subject`: the
--   thread's subject, which a later reply to it is sent under.
-- * `owner_kind` / `owner_id`: whose thread it is: an `agent`, a `session` or
--   a `task`.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a new table. A build before this migration does not know it and
-- records nothing.

CREATE TABLE email_agent_messages (
    org_id     TEXT NOT NULL,
    message_id TEXT NOT NULL CHECK (length(message_id) > 0),
    channel_id TEXT NOT NULL CHECK (length(channel_id) > 0),
    thread_id  TEXT NOT NULL CHECK (length(thread_id) > 0),
    recipients TEXT NOT NULL,
    subject    TEXT NOT NULL,
    owner_kind TEXT NOT NULL CHECK (owner_kind IN ('agent', 'session', 'task')),
    owner_id   TEXT NOT NULL CHECK (length(owner_id) > 0),
    sent_at    TEXT NOT NULL,
    PRIMARY KEY (org_id, channel_id, message_id)
);

CREATE INDEX idx_email_agent_messages_thread
    ON email_agent_messages(org_id, channel_id, thread_id);
