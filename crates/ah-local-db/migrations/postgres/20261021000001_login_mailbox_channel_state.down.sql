-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only

DROP INDEX IF EXISTS idx_inbound_login_arrivals_arrived_at;
DROP INDEX IF EXISTS idx_inbound_login_arrivals_mailbox;
DROP TABLE IF EXISTS inbound_login_arrivals;
ALTER TABLE inbound_login_mailbox_owners
    DROP CONSTRAINT IF EXISTS inbound_login_mailbox_owners_pending_purpose_check,
    DROP CONSTRAINT IF EXISTS inbound_login_mailbox_owners_channel_state_check,
    DROP COLUMN IF EXISTS activated_at,
    DROP COLUMN IF EXISTS verification_record,
    DROP COLUMN IF EXISTS probe_taken_nonce,
    DROP COLUMN IF EXISTS pending_purpose,
    DROP COLUMN IF EXISTS channel_state;
