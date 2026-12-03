-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The inbox cursors (specs/REST-Service/API.md "Inbox cursors"; FES-AREQ11,
-- milestone FES-M13 of milestones/2026-11-03-Front-End-Surfaces.milestones.org).
--
-- A cursor is one user's walk through the inbox: the item it is on and the
-- items it visited, so that every front-end of that user continues the walk
-- where another left off. `default` is the user's one walk across devices; a
-- tool may keep a cursor of its own under another name.
--
-- * `owner_user_id` is the caller's user id, or '' for the operator of a
--   single-user server who names none.
-- * `item_id` is the item the cursor is on (NULL: on none).
-- * `visited` is the visited stack, oldest first, as a JSON array of item ids.
-- * `lap_start` is the index in `visited` where the walk's current lap begins:
--   `next` skips the items visited since then.
-- * `version` counts the moves; a move is a compare-and-swap on it.

CREATE TABLE inbox_cursors (
    org_id TEXT NOT NULL,
    owner_user_id TEXT NOT NULL,
    name TEXT NOT NULL CHECK (length(name) BETWEEN 1 AND 64),
    item_id TEXT,
    visited TEXT NOT NULL,
    lap_start INTEGER NOT NULL CHECK (lap_start >= 0),
    version INTEGER NOT NULL CHECK (version >= 0),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (org_id, owner_user_id, name)
);
