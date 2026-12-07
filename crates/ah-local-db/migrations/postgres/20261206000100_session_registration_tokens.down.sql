-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261206000100_session_registration_tokens. Fails if two
-- organizations hold a record for the same session id, which the earlier key
-- cannot represent.

DROP TABLE IF EXISTS session_registration_tokens;

ALTER TABLE session_connector_records
    DROP CONSTRAINT session_connector_records_pkey;
ALTER TABLE session_connector_records
    ADD CONSTRAINT session_connector_records_pkey PRIMARY KEY (session_id);
