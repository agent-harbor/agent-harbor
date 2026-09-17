/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  ListSessionFsSnapshotsResponse,
  SessionBranchesResponse,
  SessionRecordingResponse,
  SessionSeekResponse,
  SessionSummarizeResponse,
  SessionTimelineResponse,
} from '../src/types.js';

describe('test_rest_client_session_time_travel', () => {
  it('encodes M12 timeline, seek, branch, summary, and recording endpoints', async () => {
    const timeline: SessionTimelineResponse = {
      sessionId: 'session-m12',
      durationSec: 12,
      currentTime: 12,
      recording: {
        format: 'ahr-json',
        uri: '/api/v1/sessions/session-m12/recording',
        hasInput: true,
      },
      moments: [
        {
          id: 'moment-midpoint',
          ts: 5,
          label: 'midpoint',
          kind: 'moment',
          type: 'user',
          fsSnapshotId: 'snap-midpoint',
          snapshotId: 'snap-midpoint',
        },
      ],
      fsSnapshots: [
        {
          id: 'snap-midpoint',
          ts: 5,
          label: 'midpoint',
          provider: 'agentharborfs',
          snapshot: {
            id: 'snap-midpoint',
            contentId: 'ah1s:midpoint',
            sizeBytes: 42,
            createdAt: '2026-05-13T10:00:05Z',
          },
          branchable: true,
          usedInBranches: [],
          momentId: 'moment-midpoint',
        },
      ],
    };
    const snapshots: ListSessionFsSnapshotsResponse = {
      snapshots: timeline.fsSnapshots,
      total: 1,
    };
    const seek: SessionSeekResponse = {
      seekTime: 5,
      fsSnapshotId: 'snap-midpoint',
      snapshotId: 'snap-midpoint',
      mountPath: '/tmp/seek/snap-midpoint',
      playerPaused: true,
      workspaceView: 'readonly',
      snapshot: { kind: 'snapshot', id: 'snap-midpoint', contentId: 'ah1s:midpoint' },
    };
    const branches: SessionBranchesResponse = {
      branches: [
        {
          id: 'child-m12',
          parentSessionId: 'session-m12',
          parentSessionIds: ['session-m12'],
          momentId: 'moment-midpoint',
          snapshotId: 'snap-midpoint',
          branchId: 'branch-child',
          status: 'queued',
          workspaceMount: '/tmp/child',
        },
      ],
      total: 1,
    };
    const summary: SessionSummarizeResponse = {
      summary: 'complete REST M12',
      confidence: 0.85,
      alternatives: ['midpoint'],
    };
    const recording: SessionRecordingResponse = {
      format: 'ahr-json',
      events: [{ ts: 0, stream: 'status', data: 'Status: queued' }],
      moments: timeline.moments,
    };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/sessions/session-m12/timeline')) {
        return Response.json(timeline);
      }
      if (url.endsWith('/sessions/session-m12/fs-snapshots?branchable=true&limit=5')) {
        return Response.json(snapshots);
      }
      if (url.endsWith('/sessions/session-m12/fs-snapshots') && init?.method === 'POST') {
        expect(init.body).toBe(JSON.stringify({ label: 'manual' }));
        return Response.json(timeline.fsSnapshots[0], { status: 201 });
      }
      if (url.endsWith('/sessions/session-m12/moments') && init?.method === 'POST') {
        expect(init.body).toBe(JSON.stringify({ label: 'midpoint', type: 'checkpoint' }));
        return Response.json(timeline.moments[0], { status: 201 });
      }
      if (url.endsWith('/sessions/session-m12/seek') && init?.method === 'POST') {
        expect(init.body).toBe(JSON.stringify({ momentId: 'moment-midpoint' }));
        return Response.json(seek);
      }
      if (url.endsWith('/sessions/session-m12/session-branch') && init?.method === 'POST') {
        expect(init.body).toBe(JSON.stringify({ momentId: 'moment-midpoint', name: 'branch-1' }));
        return Response.json({
          id: 'child-m12',
          parentSessionId: 'session-m12',
          parentSessionIds: ['session-m12'],
          momentId: 'moment-midpoint',
          snapshotId: 'snap-midpoint',
          branchId: 'branch-child',
          baseSnapshot: { kind: 'snapshot', id: 'snap-midpoint', contentId: 'ah1s:midpoint' },
          headSnapshot: { kind: 'snapshot', id: 'snap-midpoint', contentId: 'ah1s:midpoint' },
          workspaceMount: '/tmp/child',
          status: 'queued',
          branchFromTs: 5,
          fsSnapshotId: 'snap-midpoint',
        });
      }
      if (url.endsWith('/sessions/session-m12/branches')) {
        return Response.json(branches);
      }
      if (url.endsWith('/sessions/session-m12/summarize') && init?.method === 'POST') {
        expect(init.body).toBe(JSON.stringify({ maxLength: 32 }));
        return Response.json(summary);
      }
      if (url.endsWith('/sessions/session-m12/recording?startTime=0&endTime=10')) {
        return Response.json(recording);
      }
      throw new Error(`unexpected REST client request: ${url}`);
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(client.getSessionTimeline('session-m12')).resolves.toEqual(timeline);
    await expect(
      client.listSessionFsSnapshots('session-m12', { branchable: true, limit: 5 }),
    ).resolves.toEqual(snapshots);
    await expect(
      client.createSessionFsSnapshot('session-m12', { label: 'manual' }),
    ).resolves.toEqual(timeline.fsSnapshots[0]);
    await expect(
      client.createSessionMoment('session-m12', { label: 'midpoint', type: 'checkpoint' }),
    ).resolves.toEqual(timeline.moments[0]);
    await expect(
      client.seekSession('session-m12', { momentId: 'moment-midpoint' }),
    ).resolves.toEqual(seek);
    await expect(
      client.branchSessionFromMoment('session-m12', {
        momentId: 'moment-midpoint',
        name: 'branch-1',
      }),
    ).resolves.toMatchObject({ id: 'child-m12', snapshotId: 'snap-midpoint' });
    await expect(client.listSessionBranches('session-m12')).resolves.toEqual(branches);
    await expect(client.summarizeSession('session-m12', { maxLength: 32 })).resolves.toEqual(
      summary,
    );
    await expect(
      client.downloadSessionRecording('session-m12', { startTime: 0, endTime: 10 }),
    ).resolves.toEqual(recording);
    expect(fetchMock).toHaveBeenCalledTimes(9);
  });
});
