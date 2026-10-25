-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The recording generation of an imported session
-- (specs/Fleet-Session-Archive.md §3 "Native-file check"; milestone FSA4 of
-- milestones/2026-10-21-Fleet-Session-Archive.milestones.org).
--
-- A re-import truncates the session's recording for a full re-upload. The
-- generation names which upload the recording currently accepts: it starts at
-- 1, the re-import's transaction raises it by one together with the
-- truncation (as an append registration's does together with the grown
-- values), and every registration response returns it. An append or
-- finalize of an imported session carries the generation its client was
-- given (`X-AH-Recording-Generation`) and is refused with 409 when it is not
-- the stored one, so frames of a superseded upload never reach the new
-- recording. Existing rows are generation 1.
ALTER TABLE imported_sessions
    ADD COLUMN recording_generation INTEGER NOT NULL DEFAULT 1
    CHECK (recording_generation >= 1);
