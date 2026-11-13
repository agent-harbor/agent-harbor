-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Recording summaries (specs/Session-Activity-States.md § "Recording
-- summaries are kept as recordings are written"; agent-harbor#673).
--
-- One row per session that has an `events.ahr`: the fold the session list
-- and the inbox project from the recording, and where in the recording the
-- fold stopped, so that the server folds only the blocks appended since. The
-- list and the inbox read these rows and never the recording. A background
-- maintainer in the REST server writes them as the recording is written
-- (`ah_rest_server::recording_summaries`); its start-up backfill builds the
-- rows of the recordings written before this migration, so the migration
-- itself backfills nothing.
--
-- * Where the fold stopped: `file_identity` (the device and inode, or the
--   volume and file id, of the recording folded), `head_bytes` (its first bytes,
--   up to 256), `folded_offset` (the end of the last complete block folded) and
--   `boundary_bytes` (the bytes before it, up to 256), `stalled` (1 when the block at
--   `folded_offset` could not be decoded), and the recording's length and
--   modification time at the fold. A recording that no longer matches is
--   folded again from its start.
-- * The fold: the status and when it was set, the first and latest event
--   times, the task prompt and the first prompt's title (plain text, as
--   `tasks.prompt`; operator decision 2026-11-11, listed among the plaintext
--   copies of Encrypted-Chat-History-Database.md item 5), the count of agent
--   events, and `fold_state`, the JSON of the rest (agent, workspace, model,
--   activity, and the wait fold the next fold resumes from).
-- * `fold_version`: the version of the fold's rules that wrote the row; a
--   row of an older version is folded again from its recording's start.
--
-- Backward compatible within the lineage (docs/Database-Migrations.md
-- rule 8): a new table and an index on it. A build before this migration
-- does not know the table and writes no rows; the backfill of the next start
-- of a build that does catches up.

CREATE TABLE recording_summaries (
    session_id            TEXT PRIMARY KEY NOT NULL,
    org_id                TEXT NOT NULL,
    fold_version          INTEGER NOT NULL,
    file_identity         TEXT NOT NULL,
    head_bytes            BLOB NOT NULL,
    boundary_bytes        BLOB NOT NULL,
    folded_offset         INTEGER NOT NULL,
    stalled               INTEGER NOT NULL DEFAULT 0,
    recording_len         INTEGER NOT NULL,
    recording_modified_ms INTEGER NOT NULL,
    agent_event_count     INTEGER NOT NULL,
    status                TEXT,
    status_at             TEXT,
    started_at            TEXT,
    latest_event_at       TEXT,
    task_prompt           TEXT,
    first_prompt_title    TEXT,
    fold_state            TEXT NOT NULL,
    updated_at            TEXT NOT NULL
);

-- The list's recording-only sessions, newest recording first.
CREATE INDEX idx_recording_summaries_modified
    ON recording_summaries (recording_modified_ms DESC);
