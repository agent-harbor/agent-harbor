-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- The installer of each Manager session. The PostgreSQL half of the SQLite
-- migration of the same version; see that file for the model. The hosted
-- server writes a row when it launches a Manager session and reads it when it
-- mints the session's credential at a dispatch, both through the request login
-- in the organization's signed tenant transaction, so `ah-migrate` converges
-- the table to the forced tenant floor with SELECT and INSERT for the request
-- login and nothing for any worker (`REQUEST_SIGNED_TENANT_TABLES`;
-- specs/Hosted-Tenant-Isolation.md).

CREATE TABLE manager_session_installers (
    session_id        text NOT NULL,
    org_id            text NOT NULL DEFAULT '00000000-0000-0000-0000-000000000000',
    installer_user_id text NOT NULL,
    recorded_at       bigint NOT NULL,
    CONSTRAINT manager_session_installers_pkey PRIMARY KEY (session_id),
    CONSTRAINT manager_session_installers_installer_check CHECK (length(installer_user_id) > 0)
);

CREATE INDEX idx_manager_session_installers_org
    ON manager_session_installers USING btree (org_id);
