-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Reverts 20261114000100_email_correspondence.

ALTER TABLE email_outbound_messages DROP COLUMN reply_to_message_id;
ALTER TABLE email_outbound_messages DROP COLUMN reply_to_thread_id;
DROP TABLE IF EXISTS email_thread_replies;
DROP TABLE IF EXISTS email_threads;
