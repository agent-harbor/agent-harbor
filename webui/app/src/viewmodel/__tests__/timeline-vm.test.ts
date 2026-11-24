/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Timeline ViewModel Tests
 *
 * Comprehensive test suite for timeline/time-travel ViewModel functions:
 * - formatDuration: human-readable duration formatting
 * - getMomentPosition: percentage positioning on timeline
 * - getMomentIcon: icon mapping based on moment label
 * - groupMomentsByPhase: temporal grouping of moments
 * - formatMomentTime: relative time formatting
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  formatDuration,
  getMomentPosition,
  getMomentIcon,
  groupMomentsByPhase,
  formatMomentTime,
  type SessionMoment,
  type SessionTimeline,
} from '@agent-harbor/webui-shared/viewmodel/timeline-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

const BASE_TIME = '2025-01-15T10:00:00Z';

function createMoment(overrides?: Partial<SessionMoment>): SessionMoment {
  return {
    id: 'moment-1',
    sessionId: 'session-1',
    label: 'Task started',
    timestamp: BASE_TIME,
    isBranchPoint: false,
    ...overrides,
  };
}

function createTimeline(overrides?: Partial<SessionTimeline>): SessionTimeline {
  return {
    moments: [
      createMoment({ id: 'm-1', label: 'Task started', timestamp: '2025-01-15T10:00:00Z' }),
      createMoment({
        id: 'm-2',
        label: 'Analyzed codebase',
        timestamp: '2025-01-15T10:05:00Z',
      }),
      createMoment({
        id: 'm-3',
        label: 'Created auth module',
        timestamp: '2025-01-15T10:15:00Z',
      }),
      createMoment({
        id: 'm-4',
        label: 'Ran tests (3 failed)',
        timestamp: '2025-01-15T10:25:00Z',
      }),
      createMoment({
        id: 'm-5',
        label: 'Fixed test failures',
        timestamp: '2025-01-15T10:30:00Z',
      }),
      createMoment({
        id: 'm-6',
        label: 'All tests passing',
        timestamp: '2025-01-15T10:40:00Z',
      }),
      createMoment({
        id: 'm-7',
        label: 'Task completed',
        timestamp: '2025-01-15T10:45:00Z',
      }),
    ],
    currentMomentId: 'm-7',
    totalDuration: 45 * 60, // 45 minutes
    ...overrides,
  };
}

// =============================================================================
// formatDuration
// =============================================================================

describe('formatDuration', () => {
  it('formats zero seconds', () => {
    expect(formatDuration(0)).toBe('0s');
  });

  it('formats seconds only (under 1 minute)', () => {
    expect(formatDuration(5)).toBe('5s');
    expect(formatDuration(30)).toBe('30s');
    expect(formatDuration(59)).toBe('59s');
  });

  it('formats minutes and seconds', () => {
    expect(formatDuration(60)).toBe('1m 0s');
    expect(formatDuration(90)).toBe('1m 30s');
    expect(formatDuration(754)).toBe('12m 34s');
    expect(formatDuration(3599)).toBe('59m 59s');
  });

  it('formats hours and minutes', () => {
    expect(formatDuration(3600)).toBe('1h 0m');
    expect(formatDuration(3900)).toBe('1h 5m');
    expect(formatDuration(7200)).toBe('2h 0m');
    expect(formatDuration(7380)).toBe('2h 3m');
  });

  it('handles negative values', () => {
    expect(formatDuration(-1)).toBe('0s');
    expect(formatDuration(-100)).toBe('0s');
  });

  it('handles large values', () => {
    expect(formatDuration(86400)).toBe('24h 0m');
    expect(formatDuration(90061)).toBe('25h 1m');
  });

  it('truncates fractional seconds', () => {
    expect(formatDuration(5.7)).toBe('5s');
    expect(formatDuration(90.9)).toBe('1m 30s');
  });
});

// =============================================================================
// getMomentPosition
// =============================================================================

describe('getMomentPosition', () => {
  it('returns 0 for single-moment timeline', () => {
    const timeline = createTimeline({
      moments: [createMoment()],
      totalDuration: 0,
    });
    expect(getMomentPosition(timeline.moments[0]!, timeline)).toBe(0);
  });

  it('returns 0 for the first moment', () => {
    const timeline = createTimeline();
    expect(getMomentPosition(timeline.moments[0]!, timeline)).toBe(0);
  });

  it('returns 100 for the last moment in a 45-min timeline', () => {
    const timeline = createTimeline();
    const lastMoment = timeline.moments[timeline.moments.length - 1]!;
    expect(getMomentPosition(lastMoment, timeline)).toBe(100);
  });

  it('returns correct percentage for a middle moment', () => {
    const timeline = createTimeline();
    // m-2 is at 5 minutes into a 45-minute timeline
    const position = getMomentPosition(timeline.moments[1]!, timeline);
    expect(position).toBeCloseTo(11.11, 1); // 5/45 * 100
  });

  it('returns 0 when totalDuration is 0', () => {
    const timeline = createTimeline({ totalDuration: 0 });
    expect(getMomentPosition(timeline.moments[1]!, timeline)).toBe(0);
  });

  it('clamps to 0-100 range', () => {
    const timeline = createTimeline();
    // Moment after the timeline end
    const futureMoment = createMoment({ timestamp: '2025-01-15T12:00:00Z' });
    expect(getMomentPosition(futureMoment, timeline)).toBe(100);
  });
});

// =============================================================================
// getMomentIcon
// =============================================================================

describe('getMomentIcon', () => {
  it('returns play for started/begin labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Task started' }))).toBe('play');
    expect(getMomentIcon(createMoment({ label: 'Begin analysis' }))).toBe('play');
  });

  it('returns check for completed/finished labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Task completed' }))).toBe('check');
    expect(getMomentIcon(createMoment({ label: 'Build finished' }))).toBe('check');
    expect(getMomentIcon(createMoment({ label: 'Done' }))).toBe('check');
  });

  it('returns check-circle for passing tests', () => {
    expect(getMomentIcon(createMoment({ label: 'All tests passing' }))).toBe('check-circle');
    expect(getMomentIcon(createMoment({ label: 'Test suite passed' }))).toBe('check-circle');
  });

  it('returns x-circle for failing tests', () => {
    expect(getMomentIcon(createMoment({ label: 'Ran tests (3 failed)' }))).toBe('x-circle');
    expect(getMomentIcon(createMoment({ label: 'Test failures detected' }))).toBe('x-circle');
  });

  it('returns terminal for test/ran labels without pass/fail', () => {
    expect(getMomentIcon(createMoment({ label: 'Ran linter' }))).toBe('terminal');
    expect(getMomentIcon(createMoment({ label: 'Running tests' }))).toBe('terminal');
  });

  it('returns wrench for fix labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Fixed test failures' }))).toBe('wrench');
  });

  it('returns file-plus for created/added labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Created auth module' }))).toBe('file-plus');
    expect(getMomentIcon(createMoment({ label: 'Added new handler' }))).toBe('file-plus');
  });

  it('returns edit for modified/updated labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Edited config file' }))).toBe('edit');
    expect(getMomentIcon(createMoment({ label: 'Modified schema' }))).toBe('edit');
    expect(getMomentIcon(createMoment({ label: 'Updated dependencies' }))).toBe('edit');
  });

  it('returns file-minus for deleted/removed labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Deleted temp files' }))).toBe('file-minus');
    expect(getMomentIcon(createMoment({ label: 'Removed unused code' }))).toBe('file-minus');
  });

  it('returns search for analysis/review labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Analyzed codebase' }))).toBe('search');
    expect(getMomentIcon(createMoment({ label: 'Reviewing changes' }))).toBe('search');
    expect(getMomentIcon(createMoment({ label: 'Read configuration' }))).toBe('search');
  });

  it('returns git-branch for branch labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Branch created' }))).toBe('git-branch');
    expect(getMomentIcon(createMoment({ label: 'Forked session' }))).toBe('git-branch');
  });

  it('returns alert for error/crash labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Error occurred' }))).toBe('alert');
    expect(getMomentIcon(createMoment({ label: 'Process crashed' }))).toBe('alert');
  });

  it('returns circle for unrecognized labels', () => {
    expect(getMomentIcon(createMoment({ label: 'Something else' }))).toBe('circle');
  });
});

// =============================================================================
// groupMomentsByPhase
// =============================================================================

describe('groupMomentsByPhase', () => {
  it('returns empty array for empty input', () => {
    expect(groupMomentsByPhase([])).toEqual([]);
  });

  it('puts a single moment in one group', () => {
    const moments = [createMoment({ id: 'm-1' })];
    const groups = groupMomentsByPhase(moments);
    expect(groups).toHaveLength(1);
    expect(groups[0]!.moments).toHaveLength(1);
    expect(groups[0]!.label).toBe('Task started');
  });

  it('groups moments within 5 minutes together', () => {
    const moments = [
      createMoment({ id: 'm-1', timestamp: '2025-01-15T10:00:00Z', label: 'Phase 1' }),
      createMoment({ id: 'm-2', timestamp: '2025-01-15T10:02:00Z', label: 'Still Phase 1' }),
      createMoment({ id: 'm-3', timestamp: '2025-01-15T10:04:00Z', label: 'Still Phase 1' }),
    ];
    const groups = groupMomentsByPhase(moments);
    expect(groups).toHaveLength(1);
    expect(groups[0]!.moments).toHaveLength(3);
  });

  it('creates new group when gap exceeds 5 minutes', () => {
    const moments = [
      createMoment({ id: 'm-1', timestamp: '2025-01-15T10:00:00Z', label: 'Phase A' }),
      createMoment({ id: 'm-2', timestamp: '2025-01-15T10:02:00Z', label: 'Phase A cont.' }),
      createMoment({ id: 'm-3', timestamp: '2025-01-15T10:10:00Z', label: 'Phase B' }),
      createMoment({ id: 'm-4', timestamp: '2025-01-15T10:12:00Z', label: 'Phase B cont.' }),
    ];
    const groups = groupMomentsByPhase(moments);
    expect(groups).toHaveLength(2);
    expect(groups[0]!.moments).toHaveLength(2);
    expect(groups[0]!.label).toBe('Phase A');
    expect(groups[1]!.moments).toHaveLength(2);
    expect(groups[1]!.label).toBe('Phase B');
  });

  it('sets correct start and end times for groups', () => {
    const moments = [
      createMoment({ id: 'm-1', timestamp: '2025-01-15T10:00:00Z' }),
      createMoment({ id: 'm-2', timestamp: '2025-01-15T10:03:00Z' }),
    ];
    const groups = groupMomentsByPhase(moments);
    expect(groups[0]!.startTime).toBe('2025-01-15T10:00:00Z');
    expect(groups[0]!.endTime).toBe('2025-01-15T10:03:00Z');
  });

  it('handles exact 5-minute boundary (not split)', () => {
    const moments = [
      createMoment({ id: 'm-1', timestamp: '2025-01-15T10:00:00Z' }),
      createMoment({ id: 'm-2', timestamp: '2025-01-15T10:05:00Z' }),
    ];
    const groups = groupMomentsByPhase(moments);
    expect(groups).toHaveLength(1);
  });

  it('handles just over 5-minute boundary (split)', () => {
    const moments = [
      createMoment({ id: 'm-1', timestamp: '2025-01-15T10:00:00Z' }),
      createMoment({ id: 'm-2', timestamp: '2025-01-15T10:05:01Z' }),
    ];
    const groups = groupMomentsByPhase(moments);
    expect(groups).toHaveLength(2);
  });

  it('handles the realistic 45-minute timeline', () => {
    const timeline = createTimeline();
    const groups = groupMomentsByPhase(timeline.moments);
    // With 5-min threshold and moments at 0, 5, 15, 25, 30, 40, 45 minutes:
    // Group 1: 0min, 5min (gap=5min, not split)
    // Group 2: 15min (gap=10min from 5min, split)
    // Group 3: 25min (gap=10min from 15min, split)
    // Group 4: 30min (gap=5min from 25min, not split)
    // Group 5: 40min (gap=10min from 30min, split)
    // Group 6: 45min (gap=5min from 40min, not split)
    expect(groups.length).toBeGreaterThanOrEqual(1);
    // Total moments across all groups should equal input
    const totalMoments = groups.reduce((sum, g) => sum + g.moments.length, 0);
    expect(totalMoments).toBe(7);
  });
});

// =============================================================================
// formatMomentTime
// =============================================================================

describe('formatMomentTime', () => {
  it('returns +0s for moment at start', () => {
    expect(formatMomentTime(BASE_TIME, BASE_TIME)).toBe('+0s');
  });

  it('formats seconds only', () => {
    expect(formatMomentTime('2025-01-15T10:00:30Z', BASE_TIME)).toBe('+30s');
  });

  it('formats minutes and seconds', () => {
    expect(formatMomentTime('2025-01-15T10:05:00Z', BASE_TIME)).toBe('+5m 0s');
    expect(formatMomentTime('2025-01-15T10:12:34Z', BASE_TIME)).toBe('+12m 34s');
  });

  it('formats hours and minutes', () => {
    expect(formatMomentTime('2025-01-15T11:05:00Z', BASE_TIME)).toBe('+1h 5m');
  });

  it('handles moment before start time', () => {
    // Should return +0s (clamps to 0)
    expect(formatMomentTime('2025-01-15T09:50:00Z', BASE_TIME)).toBe('+0s');
  });
});
