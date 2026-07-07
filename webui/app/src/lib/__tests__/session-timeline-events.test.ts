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
      {
        id: 'event-2',
        ts: 0.002,
        label: 'VM clean starting-point materialization started',
        kind: 'event',
        type: 'log',
        eventIndex: 2,
        eventTimestamp: 1735689602,
      },
    ],
    fsSnapshots: [],
  };
}

describe('timelineMomentsToSessionEvents', () => {
  it('projects durable orchestration, status, and lifecycle log moments into activity seed events', () => {
    const events = timelineMomentsToSessionEvents(createTimeline());

    expect(events).toHaveLength(3);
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
    expect(events[2]).toEqual({
      type: 'orchestration',
      kind: 'session_log_info',
      targetSessionId: 'session-123',
      description: 'VM clean starting-point materialization started',
      timestamp: 1735689602,
    });
  });

  it('returns an empty seed for missing timelines', () => {
    expect(timelineMomentsToSessionEvents(null)).toEqual([]);
    expect(timelineMomentsToSessionEvents(undefined)).toEqual([]);
  });

  it('normalizes millisecond event timestamps from long-running dogfood recordings', () => {
    const timeline = createTimeline();
    timeline.moments = [
      {
        id: 'event-0',
        ts: 0,
        label: 'Status: running',
        kind: 'event',
        type: 'status',
        eventIndex: 0,
        eventTimestamp: 1783058730783,
      },
      {
        id: 'event-1',
        ts: 0.179,
        label: '[session-file:agent] Loaded loop context',
        kind: 'event',
        type: 'log',
        eventIndex: 1,
        eventTimestamp: 1783058731959,
      },
    ];

    const events = timelineMomentsToSessionEvents(timeline);

    expect(events).toEqual([
      {
        type: 'status',
        sessionId: 'session-123',
        status: 'running',
        ts: '2026-07-03T06:05:30.783Z',
      },
      {
        type: 'orchestration',
        kind: 'session_log_info',
        targetSessionId: 'session-123',
        description: '[session-file:agent] Loaded loop context',
        timestamp: 1783058731959,
      },
    ]);
  });

  it('projects compact tool moments from dogfood recordings into activity cards', () => {
    const timeline = createTimeline();
    timeline.moments = [
      {
        id: 'event-0',
        ts: 17.246,
        label: 'Tool started: exec_command',
        kind: 'event',
        type: 'tool_use',
        eventIndex: 0,
        eventTimestamp: 1783338974924,
      },
      {
        id: 'event-1',
        ts: 17.619,
        label: 'Tool finished: unknown',
        kind: 'event',
        type: 'tool_result',
        eventIndex: 1,
        eventTimestamp: 1783338975297,
      },
    ];

    const events = timelineMomentsToSessionEvents(timeline);

    expect(events).toEqual([
      {
        type: 'orchestration',
        kind: 'tool_started',
        targetSessionId: 'session-123',
        description: 'Tool started: exec_command',
        timestamp: 1783338974924,
      },
      {
        type: 'orchestration',
        kind: 'tool_finished',
        targetSessionId: 'session-123',
        description: 'Tool finished: unknown',
        timestamp: 1783338975297,
      },
    ]);
  });
});
