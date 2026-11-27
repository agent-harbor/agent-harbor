-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Recording event checkpoints (Hub Hot-Path Performance HHP-M6, deliverable
-- 1: a sequence-number-to-block-offset index for each recording).
--
-- A reader resuming a session's events after a cursor (an SSE follow's
-- `Last-Event-ID` after a restart, when the ring no longer holds it) starts
-- decoding the session's `events.ahr` at a checkpoint instead of at its
-- start. The recording-summary maintainer, which decodes every block of a
-- recording once as it folds it, writes the rows with the summary
-- (`ah_rest_server::recording_summaries`); a recording it has not folded has
-- none, and is read from its start.
--
-- * `org_id`: the session's tenant, as `recording_summaries.org_id`.
-- * `session_id`, `file_identity`: the recording (the device and inode, or
--   the volume and file id, as `recording_summaries.file_identity`). Rows of
--   another identity than the session's recording are never read.
-- * `block_off`: the offset of a block boundary of that file.
-- * `max_idx_before`: the highest record `event_idx` before `block_off`, -1
--   when there is none. A running maximum, so it never decreases with
--   `block_off`, even though the hub's own mirrored events can carry a lower
--   index than the producer's events before them: every record with an index
--   above it lies at or after `block_off`.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a new table and an index on it. A build before this migration
-- writes no rows; its readers decode from the recording's start, as before.

CREATE TABLE recording_event_checkpoints (
    session_id     text NOT NULL,
    org_id         text NOT NULL,
    file_identity  text NOT NULL,
    block_off      bigint NOT NULL,
    max_idx_before bigint NOT NULL,
    CONSTRAINT recording_event_checkpoints_pkey PRIMARY KEY (session_id, file_identity, block_off),
    CONSTRAINT recording_event_checkpoints_org_id_check CHECK (length(org_id) > 0)
);

-- The checkpoint before a cursor: the last one whose maximum is at or below it.
CREATE INDEX idx_recording_event_checkpoints_max
    ON recording_event_checkpoints USING btree (session_id, file_identity, max_idx_before);
