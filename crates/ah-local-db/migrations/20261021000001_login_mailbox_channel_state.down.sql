-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_inbound_login_arrivals_arrived_at;
DROP INDEX IF EXISTS idx_inbound_login_arrivals_mailbox;
DROP TABLE IF EXISTS inbound_login_arrivals;
ALTER TABLE inbound_login_mailbox_owners DROP COLUMN activated_at;
ALTER TABLE inbound_login_mailbox_owners DROP COLUMN verification_record;
ALTER TABLE inbound_login_mailbox_owners DROP COLUMN probe_taken_nonce;
ALTER TABLE inbound_login_mailbox_owners DROP COLUMN pending_purpose;
ALTER TABLE inbound_login_mailbox_owners DROP COLUMN channel_state;
