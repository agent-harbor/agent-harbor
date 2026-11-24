/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The shared-session page's live services: the SSE manager's session stream
 * and the follower recording RPCs (Session-Sharing M13/M16, deliberately kept
 * out of the published OpenAPI schema) on the live client's base URL, plus
 * `/snapshots/{id}/diff` for the moment-to-snapshot diff.
 */

import { createRecordingClient } from '@agent-harbor/webui-shared/lib/recording-api';

import { apiClient } from '../../lib/api';
import { subscribeToSession } from '../../lib/sse-manager.js';
import type { SharedSessionPageServices } from './services';

export function createLiveSharedSessionPageServices(): SharedSessionPageServices {
  const recordingClient = createRecordingClient(apiClient.getBaseUrl());
  return {
    events: subscribeToSession,
    recording: {
      fetchMoments: id => recordingClient.fetchMoments(id),
      seek: (id, request) => recordingClient.seek(id, request),
      fetchSnapshotDiff: async (snapshotId, against) => {
        const response = await apiClient.diffSnapshots(snapshotId, against ?? snapshotId);
        return response.diff;
      },
      // Session-wide fs-snapshot list backing the read-only full-tree browser.
      fetchFsSnapshots: id => apiClient.listSessionFsSnapshots(id),
      // The session's AgentHarborFS branches backing the read-only branch
      // side-panel. Read supplies data only: the browser stays `readOnly`, so
      // no branch mutation is reachable.
      fetchBranches: id => apiClient.listAgentHarborFsBranches({ sessionId: id }),
    },
  };
}
