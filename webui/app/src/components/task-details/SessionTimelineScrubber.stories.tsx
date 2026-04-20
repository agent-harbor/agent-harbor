/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SessionTimelineScrubber.
 *
 * Demonstrates session timeline scrubbing with moment markers,
 * hover previews, and branch point functionality.
 *
 * Stories: Default, WithBranchPoints, ShortSession, LongSession
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SessionTimelineScrubber } from './SessionTimelineScrubber';
import type { SessionTimeline, SessionMoment } from '~/viewmodel/timeline-vm';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/SessionTimelineScrubber',
  component: SessionTimelineScrubber,

  decorators: [
    (Story: () => any) => (
      <div class="w-[700px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof SessionTimelineScrubber>;

type Story = StoryObj<typeof SessionTimelineScrubber>;

// =============================================================================
// Fixtures
// =============================================================================

const defaultTimeline: SessionTimeline = {
  moments: [
    {
      id: 'm-1',
      sessionId: 's-1',
      label: 'Task started',
      timestamp: '2025-01-15T10:00:00Z',
      isBranchPoint: false,
    },
    {
      id: 'm-2',
      sessionId: 's-1',
      label: 'Analyzed codebase',
      timestamp: '2025-01-15T10:05:00Z',
      isBranchPoint: false,
    },
    {
      id: 'm-3',
      sessionId: 's-1',
      label: 'Created auth module',
      timestamp: '2025-01-15T10:15:00Z',
      snapshotId: 'snap-3',
      isBranchPoint: false,
    },
    {
      id: 'm-4',
      sessionId: 's-1',
      label: 'Ran tests (3 failed)',
      timestamp: '2025-01-15T10:25:00Z',
      snapshotId: 'snap-4',
      isBranchPoint: false,
    },
    {
      id: 'm-5',
      sessionId: 's-1',
      label: 'Fixed test failures',
      timestamp: '2025-01-15T10:30:00Z',
      snapshotId: 'snap-5',
      isBranchPoint: false,
    },
    {
      id: 'm-6',
      sessionId: 's-1',
      label: 'All tests passing',
      timestamp: '2025-01-15T10:40:00Z',
      snapshotId: 'snap-6',
      isBranchPoint: false,
    },
    {
      id: 'm-7',
      sessionId: 's-1',
      label: 'Task completed',
      timestamp: '2025-01-15T10:45:00Z',
      snapshotId: 'snap-7',
      isBranchPoint: false,
    },
  ],
  currentMomentId: 'm-7',
  totalDuration: 45 * 60,
};

const branchPointTimeline: SessionTimeline = {
  moments: [
    {
      id: 'm-1',
      sessionId: 's-2',
      label: 'Task started',
      timestamp: '2025-01-15T10:00:00Z',
      isBranchPoint: false,
    },
    {
      id: 'm-2',
      sessionId: 's-2',
      label: 'Analyzed codebase',
      timestamp: '2025-01-15T10:05:00Z',
      snapshotId: 'snap-2',
      isBranchPoint: true,
    },
    {
      id: 'm-3',
      sessionId: 's-2',
      label: 'Created auth module',
      timestamp: '2025-01-15T10:15:00Z',
      snapshotId: 'snap-3',
      isBranchPoint: true,
    },
    {
      id: 'm-4',
      sessionId: 's-2',
      label: 'Ran tests (3 failed)',
      timestamp: '2025-01-15T10:25:00Z',
      snapshotId: 'snap-4',
      isBranchPoint: true,
    },
    {
      id: 'm-5',
      sessionId: 's-2',
      label: 'Fixed test failures',
      timestamp: '2025-01-15T10:30:00Z',
      snapshotId: 'snap-5',
      isBranchPoint: true,
    },
    {
      id: 'm-6',
      sessionId: 's-2',
      label: 'All tests passing',
      timestamp: '2025-01-15T10:40:00Z',
      snapshotId: 'snap-6',
      isBranchPoint: true,
    },
    {
      id: 'm-7',
      sessionId: 's-2',
      label: 'Task completed',
      timestamp: '2025-01-15T10:45:00Z',
      snapshotId: 'snap-7',
      isBranchPoint: false,
    },
  ],
  currentMomentId: 'm-5',
  totalDuration: 45 * 60,
};

const shortSessionTimeline: SessionTimeline = {
  moments: [
    {
      id: 'm-1',
      sessionId: 's-3',
      label: 'Task started',
      timestamp: '2025-01-15T10:00:00Z',
      isBranchPoint: false,
    },
    {
      id: 'm-2',
      sessionId: 's-3',
      label: 'Quick fix applied',
      timestamp: '2025-01-15T10:01:30Z',
      snapshotId: 'snap-2',
      isBranchPoint: true,
    },
    {
      id: 'm-3',
      sessionId: 's-3',
      label: 'Task completed',
      timestamp: '2025-01-15T10:02:00Z',
      isBranchPoint: false,
    },
  ],
  currentMomentId: 'm-3',
  totalDuration: 2 * 60,
};

const longSessionTimeline: SessionTimeline = {
  moments: [
    {
      id: 'm-1',
      sessionId: 's-4',
      label: 'Task started',
      timestamp: '2025-01-15T10:00:00Z',
      isBranchPoint: false,
    },
    {
      id: 'm-2',
      sessionId: 's-4',
      label: 'Analyzed codebase',
      timestamp: '2025-01-15T10:10:00Z',
      snapshotId: 'snap-2',
      isBranchPoint: true,
    },
    {
      id: 'm-3',
      sessionId: 's-4',
      label: 'Created auth module',
      timestamp: '2025-01-15T10:30:00Z',
      snapshotId: 'snap-3',
      isBranchPoint: true,
    },
    {
      id: 'm-4',
      sessionId: 's-4',
      label: 'Created user service',
      timestamp: '2025-01-15T10:50:00Z',
      snapshotId: 'snap-4',
      isBranchPoint: true,
    },
    {
      id: 'm-5',
      sessionId: 's-4',
      label: 'Created API handlers',
      timestamp: '2025-01-15T11:10:00Z',
      snapshotId: 'snap-5',
      isBranchPoint: true,
    },
    {
      id: 'm-6',
      sessionId: 's-4',
      label: 'Ran tests (12 failed)',
      timestamp: '2025-01-15T11:30:00Z',
      snapshotId: 'snap-6',
      isBranchPoint: true,
    },
    {
      id: 'm-7',
      sessionId: 's-4',
      label: 'Fixed test failures',
      timestamp: '2025-01-15T11:50:00Z',
      snapshotId: 'snap-7',
      isBranchPoint: true,
    },
    {
      id: 'm-8',
      sessionId: 's-4',
      label: 'Added integration tests',
      timestamp: '2025-01-15T12:10:00Z',
      snapshotId: 'snap-8',
      isBranchPoint: true,
    },
    {
      id: 'm-9',
      sessionId: 's-4',
      label: 'All tests passing',
      timestamp: '2025-01-15T12:25:00Z',
      snapshotId: 'snap-9',
      isBranchPoint: false,
    },
    {
      id: 'm-10',
      sessionId: 's-4',
      label: 'Task completed',
      timestamp: '2025-01-15T12:30:00Z',
      snapshotId: 'snap-10',
      isBranchPoint: false,
    },
  ],
  currentMomentId: 'm-10',
  totalDuration: 150 * 60,
};

// =============================================================================
// Stories
// =============================================================================

/**
 * Default session timeline with 7 moments over 45 minutes.
 * Current position is at the end (task completed).
 */
export const Default: Story = {
  render: () => (
    <SessionTimelineScrubber
      timeline={defaultTimeline}
      onMomentClick={id => console.log('Clicked moment:', id)}
      onCreateBranch={id => console.log('Create branch from:', id)}
    />
  ),
};

/**
 * Timeline with branch points - moments that have associated snapshots
 * and can be used to create session branches.
 * Current position is in the middle (at "Fixed test failures").
 */
export const WithBranchPoints: Story = {
  render: () => (
    <SessionTimelineScrubber
      timeline={branchPointTimeline}
      onMomentClick={id => console.log('Clicked moment:', id)}
      onCreateBranch={id => alert(`Branch created from moment ${id}`)}
    />
  ),
};

/**
 * Short 2-minute session with only 3 moments.
 */
export const ShortSession: Story = {
  render: () => (
    <SessionTimelineScrubber
      timeline={shortSessionTimeline}
      onMomentClick={id => console.log('Clicked moment:', id)}
      onCreateBranch={id => console.log('Create branch from:', id)}
    />
  ),
};

/**
 * Long 2.5-hour session with 10 moments spread across the timeline.
 */
export const LongSession: Story = {
  render: () => (
    <SessionTimelineScrubber
      timeline={longSessionTimeline}
      onMomentClick={id => console.log('Clicked moment:', id)}
      onCreateBranch={id => console.log('Create branch from:', id)}
    />
  ),
};
