/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Read-Only Viewer route (Session-Sharing M4).
 *
 * Renders the non-interactive shared-session shell for `/shared/<session_id>`.
 * The live view streams over the SSE manager (the durable `after=` cursor
 * replays the whole history for a late joiner, then tails live); a completed
 * session replays the same recorded events through the same reused timeline
 * components. Owner name and share scope come from the link's query string
 * until the M6 permalink/token model resolves them from the capability token.
 */

import { Show } from 'solid-js';
import { useParams, useSearchParams } from '@solidjs/router';
import { Meta, Title } from '@solidjs/meta';

import { SharedSessionView } from '~/components/task-details/SharedSessionView';
import type { SharedSessionRecordingBoundary } from '~/components/task-details/SharedSessionTimeline';
import { apiClient } from '~/lib/api';
import { createRecordingClient } from '@agent-harbor/webui-shared/lib/recording-api';

/**
 * Session-Sharing M16: bind the M13 follower recording RPCs (deliberately kept
 * out of the published OpenAPI schema) to the read-only viewer, reusing the live
 * client's base URL, plus the existing `/snapshots/{id}/diff` consumption for
 * the moment↔AgentHarborFS-snapshot browse/diff affordance.
 */
function createRecordingBoundary(): SharedSessionRecordingBoundary {
  const recordingClient = createRecordingClient(apiClient.getBaseUrl());
  return {
    fetchMoments: id => recordingClient.fetchMoments(id),
    seek: (id, request) => recordingClient.seek(id, request),
    fetchSnapshotDiff: async (snapshotId, against) => {
      const response = await apiClient.diffSnapshots(snapshotId, against ?? snapshotId);
      return response.diff;
    },
    // Session-wide fs-snapshot list backing the read-only full-tree browser.
    fetchFsSnapshots: id => apiClient.listSessionFsSnapshots(id),
    // Session's AgentHarborFS branches backing the read-only branch side-panel. Read
    // supplies data only — the browser stays `readOnly`, so no branch mutation
    // is reachable.
    fetchBranches: id => apiClient.listAgentHarborFsBranches({ sessionId: id }),
  };
}

export default function SharedSession() {
  const params = useParams();
  const [search] = useSearchParams();
  const recording = createRecordingBoundary();

  const sessionId = () => params['id'] ?? '';
  const ownerName = () => {
    const owner = search['owner'];
    return typeof owner === 'string' ? owner : undefined;
  };
  const shareScope = () => {
    const scope = search['scope'];
    return typeof scope === 'string' ? scope : undefined;
  };

  return (
    <>
      <Title>Agent Harbor — Shared Session</Title>
      <Meta
        name="description"
        content="A read-only view of a shared Agent Harbor session — live or completed."
      />
      <div class="flex h-full flex-col">
        <Show
          when={sessionId()}
          fallback={
            <div class="p-6 text-sm text-muted" data-testid="shared-session-missing">
              This share link is missing a session id.
            </div>
          }
        >
          {id => {
            const owner = ownerName();
            const scope = shareScope();
            return (
              <SharedSessionView
                sessionId={id()}
                recording={recording}
                {...(owner !== undefined ? { ownerName: owner } : {})}
                {...(scope !== undefined ? { shareScope: scope } : {})}
              />
            );
          }}
        </Show>
      </div>
    </>
  );
}
