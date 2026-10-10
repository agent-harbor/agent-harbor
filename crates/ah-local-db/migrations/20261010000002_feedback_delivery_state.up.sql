-- Copyright 2026 Schelling Point Labs Inc
-- SPDX-License-Identifier: AGPL-3.0-only
--
-- Durable delivery of feedback requests on their origin channel
-- (specs/Communication-Channels.md § "Channel Symmetry" → "Delivery survives
-- a restart").
--
-- A request row is committed before it is delivered. A server that dies in
-- between used to leave the request pending with no delivery and nothing that
-- would ever deliver it. `delivery_state` is the delivery's own state machine,
-- so a sweep can find and finish what a dead process started:
--
--   pending   -- nothing was attempted yet; the sweep delivers it.
--   in_flight -- a deliverer claimed it until `delivery_lease_until` and may
--                have begun sending on a third-party channel. An expired claim
--                is an interruption whose outcome is unknown: it is re-sent only
--                on a channel whose sends are idempotent, and otherwise recorded
--                as failed (at most once), never blindly re-sent.
--   done      -- the outcome is in `channel_delivery` (or there is nothing to
--                deliver); no further attempt is made.
--
-- `delivery_lease_until` is an ISO-8601 millisecond UTC string in database
-- time, byte-comparable with `db_time::db_now`. It doubles as the claim's
-- token: only the deliverer holding that exact lease records the outcome.
--
-- Existing rows default to `done` (never re-delivered). Two kinds of existing
-- row are then reclassified:
--
-- * a pending request with no recorded delivery whose origin is one of Agent
--   Harbor's own surfaces is `pending`: delivering to a surface writes only
--   the request's own feed record, so delivering it now cannot duplicate
--   anything;
-- * a pending request with no recorded delivery on a third-party channel is
--   an expired `in_flight`: the code that created it sent before recording,
--   so it may or may not have reached the chat, and the sweep records it as
--   an interrupted delivery rather than sending it a second time.

ALTER TABLE feedback_requests ADD COLUMN delivery_state TEXT NOT NULL DEFAULT 'done'
    CHECK (delivery_state IN ('pending', 'in_flight', 'done'));

ALTER TABLE feedback_requests ADD COLUMN delivery_lease_until TEXT;

UPDATE feedback_requests
   SET delivery_state = 'pending'
 WHERE status = 'pending'
   AND channel_delivery IS NULL
   AND origin IS NOT NULL
   AND origin_channel IN ('cli', 'webui', 'rest_api', 'launcher', 'tray');

UPDATE feedback_requests
   SET delivery_state = 'in_flight',
       delivery_lease_until = '1970-01-01T00:00:00.000Z'
 WHERE status = 'pending'
   AND channel_delivery IS NULL
   AND origin IS NOT NULL
   AND origin_channel IS NOT NULL
   AND origin_channel NOT IN ('cli', 'webui', 'rest_api', 'launcher', 'tray');

CREATE INDEX idx_feedback_requests_delivery_backlog
    ON feedback_requests(delivery_state, id)
    WHERE delivery_state <> 'done';
