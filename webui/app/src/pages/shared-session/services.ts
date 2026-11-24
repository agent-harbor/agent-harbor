/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the read-only shared-session page (`/shared/<session_id>`) is given
 * (WTA-AREQ4): the session's event stream (replay from the durable cursor,
 * then the live tail) and the recording boundary (moments, seek, snapshot
 * diffs, the fs-snapshot list and branches). A story or test supplies
 * stand-ins.
 */

import type { subscribeToSession } from '../../lib/sse-manager.js';
import type { SharedSessionRecordingBoundary } from '../../components/task-details/SharedSessionTimeline';

export interface SharedSessionPageServices {
  events: typeof subscribeToSession;
  recording: SharedSessionRecordingBoundary;
}
