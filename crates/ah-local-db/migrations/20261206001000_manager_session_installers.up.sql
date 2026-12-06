-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

-- The installer of each Manager session (specs/Manager-Agent.md FM-AREQ52,
-- "How the credential reaches the session"; FM23 step 5 of
-- milestones/2026-10-28-Fleet-and-Campaign-Manager.milestones.org, approved
-- 2026-11-29 by operator, relayed by fm-mgr).
--
-- A Manager session's credential is an owner JWT whose `sub` is the Manager's
-- installer: the first owner of the organization who talked to its Manager.
-- The server recorded that only in memory, so a restarted server had no
-- installer and minted no credential for a Manager session it recovered. The
-- installer is now written here when the Manager session is launched, and the
-- server reads it back whenever it mints the session's credential.
--
-- * `installer_user_id` is always an owner of the organization when it was
--   recorded: only an owner is ever recorded as a Manager's installer, since
--   the credential carries the owner role. It is a user id, never a secret.
-- * One row per session, written once (`ON CONFLICT DO NOTHING`); it goes
--   with its organization.
CREATE TABLE manager_session_installers (
    session_id TEXT PRIMARY KEY,
    org_id TEXT NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    installer_user_id TEXT NOT NULL CHECK (length(installer_user_id) > 0),
    recorded_at INTEGER NOT NULL
);

CREATE INDEX idx_manager_session_installers_org ON manager_session_installers (org_id);
