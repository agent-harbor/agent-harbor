/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import type { SessionTimelineResponse } from '../api';
import { timelineMomentsToSessionEvents } from '../session-timeline-events';

function createTimeline(): SessionTimelineResponse {
  return {
    sessionId: 'session-123',
    durationSec: 0.001,
    currentTime: 0.001,
    moments: [
      {
        id: 'event-0',
        ts: 0,
        label: 'Orchestration session_metadata',
        kind: 'event',
        type: 'orchestration',
        eventIndex: 0,
        eventTimestamp: 1735689600,
      },
      {
        id: 'event-1',
        ts: 0.001,
        label: 'Status: running',
        kind: 'event',
        type: 'status',
        eventIndex: 1,
        eventTimestamp: 1735689601,
      },
    ],
    fsSnapshots: [],
  };
}

describe('timelineMomentsToSessionEvents', () => {
  it('projects durable orchestration and status moments into activity seed events', () => {
    const events = timelineMomentsToSessionEvents(createTimeline());

    expect(events).toHaveLength(2);
    expect(events[0]).toEqual({
      type: 'orchestration',
      kind: 'session_metadata',
      targetSessionId: 'session-123',
      description: 'Orchestration session_metadata',
      timestamp: 1735689600,
    });
    expect(events[1]).toEqual({
      type: 'status',
      sessionId: 'session-123',
      status: 'running',
      ts: '2025-01-01T00:00:01.000Z',
    });
  });

  it('returns an empty seed for missing timelines', () => {
    expect(timelineMomentsToSessionEvents(null)).toEqual([]);
    expect(timelineMomentsToSessionEvents(undefined)).toEqual([]);
  });
});
