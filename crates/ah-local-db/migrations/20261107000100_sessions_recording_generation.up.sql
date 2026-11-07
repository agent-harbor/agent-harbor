-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The recording generation on the session row: the session property that
-- replaces the imported marker (specs/Fleet-Session-Archive.md §3
-- "Session properties"; milestone FSA10 of
-- milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
--
-- `recording_generation` is NULL for a session whose recording the server
-- ingests from the running session (live appends, the QUIC ingest, the
-- projection of its sub-sessions' events). It is set, from 1, for a session
-- whose recording only its origin node uploads, under recording
-- generations: every append and finalize names the generation, and a
-- re-registration that truncates or grows the recording raises it. The
-- recording routes, the QUIC ingest and the sub-session projection read it
-- here, on `sessions`, which every principal that serves them can read (the
-- hosted background worker included, which has no grant on
-- `imported_sessions`). The import registration is the only writer today.
--
-- Existing rows: every session the imported marker (20261027000200) set
-- takes the generation its `imported_sessions` row holds, and every other
-- session stays NULL.
--
-- Backward compatibility within the lineage (docs/Database-Migrations.md
-- rule 8): `sessions.imported` and `imported_sessions.recording_generation`
-- stay, unused by this build, until a flatten drops them (dropping a column
-- needs one). A build before this migration still reads and writes them, so
-- two triggers keep the marker and the property in step for a database
-- handed back and forth between the two (Live-Upgrades.md LU-AREQ7):
-- an older build's registration marks `imported`, which sets the property
-- from its `imported_sessions` row, and this build's registration sets the
-- property, which marks `imported` for the older build's projection check.
-- The generation itself is not mirrored: an upload that names a generation
-- the other build does not hold is answered 409, and its client registers
-- again and is given the generation that build holds.

ALTER TABLE sessions ADD COLUMN recording_generation INTEGER
    CHECK (recording_generation IS NULL OR recording_generation >= 1);

UPDATE sessions SET recording_generation = COALESCE(
        (SELECT imported_sessions.recording_generation FROM imported_sessions
          WHERE imported_sessions.session_id = sessions.id),
        1)
 WHERE imported = 1;

CREATE TRIGGER sessions_recording_generation_from_imported_marker
AFTER UPDATE OF imported ON sessions
WHEN NEW.imported = 1 AND NEW.recording_generation IS NULL
BEGIN
    UPDATE sessions SET recording_generation = COALESCE(
            (SELECT imported_sessions.recording_generation FROM imported_sessions
              WHERE imported_sessions.session_id = NEW.id),
            1)
     WHERE id = NEW.id;
END;

CREATE TRIGGER sessions_imported_marker_from_recording_generation
AFTER UPDATE OF recording_generation ON sessions
WHEN NEW.recording_generation IS NOT NULL AND NEW.imported = 0
BEGIN
    UPDATE sessions SET imported = 1 WHERE id = NEW.id;
END;
