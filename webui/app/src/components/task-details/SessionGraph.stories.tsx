/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SessionGraph — Visual DAG of agent sessions.
 *
 * Reuses the same mock data from SessionBreadcrumbs.stories.tsx
 * to show the graph visualization for each scenario.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SessionGraph } from './SessionGraph';
import type { SessionInfo } from '~/viewmodel/session-breadcrumbs-vm';

// =============================================================================
// Mock Data (same scenarios as SessionBreadcrumbs stories)
// =============================================================================

const simpleTask: SessionInfo[] = [
  {
    id: 'mgr-1',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T10:00:00Z',
  },
  {
    id: 'impl-1',
    name: 'Fix login button alignment',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T10:01:00Z',
  },
];

const standardLongHorizon: SessionInfo[] = [
  {
    id: 'mgr-1',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
  },
  {
    id: 'impl-1',
    name: 'Implement OAuth2 with refresh tokens',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:05:00Z',
  },
  {
    id: 'coord-1',
    name: 'Coordinator Review',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T10:30:00Z',
  },
  {
    id: 'rev-sec',
    name: 'Security Review',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:32:00Z',
  },
  {
    id: 'rev-test',
    name: 'Test Integrity Review',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:32:00Z',
  },
  {
    id: 'rev-goal',
    name: 'Goal Adherence Review',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:33:00Z',
  },
  {
    id: 'sup-1',
    name: 'Supervisor — Merge & Verify',
    parentIds: ['impl-1', 'rev-sec', 'rev-test', 'rev-goal'],
    depth: 3,
    role: 'supervisor',
    status: 'running',
    createdAt: '2026-04-24T11:00:00Z',
  },
];

const withCompaction: SessionInfo[] = [
  {
    id: 'mgr-1',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
  },
  {
    id: 'impl-1',
    name: 'Refactor database layer',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:05:00Z',
  },
  {
    id: 'impl-1b',
    name: 'Refactor database layer',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    continuesFrom: 'impl-1',
    createdAt: '2026-04-24T10:45:00Z',
  },
  {
    id: 'impl-1c',
    name: 'Refactor database layer',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'running',
    continuesFrom: 'impl-1b',
    createdAt: '2026-04-24T12:30:00Z',
  },
  {
    id: 'coord-1',
    name: 'Coordinator',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T13:00:00Z',
  },
  {
    id: 'rev-arch',
    name: 'Architecture Review',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T13:05:00Z',
  },
  {
    id: 'rev-perf',
    name: 'Performance Review',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'reviewer',
    status: 'running',
    createdAt: '2026-04-24T13:05:00Z',
  },
];

const withResearch: SessionInfo[] = [
  {
    id: 'mgr-1',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T08:00:00Z',
  },
  {
    id: 'impl-1',
    name: 'Add WebAuthn support',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T08:05:00Z',
  },
  {
    id: 'coord-1',
    name: 'Coordinator — detected abandonment',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T09:30:00Z',
  },
  {
    id: 'research-1',
    name: 'WebAuthn FIDO2 research',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'research',
    status: 'completed',
    createdAt: '2026-04-24T09:35:00Z',
  },
  {
    id: 'impl-2',
    name: 'Add WebAuthn (with research)',
    parentIds: ['impl-1', 'research-1'],
    depth: 2,
    role: 'implementation',
    status: 'running',
    createdAt: '2026-04-24T10:00:00Z',
  },
];

const parallelRoots: SessionInfo[] = [
  {
    id: 'mgr-1',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T10:00:00Z',
  },
  {
    id: 'impl-a',
    name: 'Agent A — Claude Opus',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'running',
    createdAt: '2026-04-24T10:02:00Z',
  },
  {
    id: 'impl-b',
    name: 'Agent B — Claude Sonnet',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'running',
    createdAt: '2026-04-24T10:02:00Z',
  },
  {
    id: 'impl-c',
    name: 'Agent C — Gemini Pro',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'failed',
    createdAt: '2026-04-24T10:02:00Z',
  },
];

const multiIteration: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T08:00:00Z',
    iteration: 0,
  },
  {
    id: 'impl-i1',
    name: 'Implement auth middleware',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T08:05:00Z',
    iteration: 1,
  },
  {
    id: 'coord-i1',
    name: 'Coordinator (iter 1)',
    parentIds: ['impl-i1'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
    iteration: 1,
  },
  {
    id: 'rev-sec-i1',
    name: 'Security Review (iter 1)',
    parentIds: ['impl-i1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T09:02:00Z',
    iteration: 1,
  },
  {
    id: 'rev-test-i1',
    name: 'Test Integrity (iter 1)',
    parentIds: ['impl-i1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T09:02:00Z',
    iteration: 1,
  },
  {
    id: 'sup-i1',
    name: 'Supervisor (iter 1)',
    parentIds: ['impl-i1', 'rev-sec-i1', 'rev-test-i1'],
    depth: 3,
    role: 'supervisor',
    status: 'completed',
    createdAt: '2026-04-24T09:30:00Z',
    iteration: 1,
  },
  {
    id: 'impl-i2',
    name: 'Add rate limiting & logging',
    parentIds: ['sup-i1'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:35:00Z',
    iteration: 2,
  },
  {
    id: 'impl-i2b',
    name: 'Add rate limiting & logging',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    continuesFrom: 'impl-i2',
    createdAt: '2026-04-24T10:45:00Z',
    iteration: 2,
  },
  {
    id: 'coord-i2',
    name: 'Coordinator (iter 2)',
    parentIds: ['impl-i2'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T11:00:00Z',
    iteration: 2,
  },
  {
    id: 'rev-sec-i2',
    name: 'Security Review (iter 2)',
    parentIds: ['impl-i2'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T11:02:00Z',
    iteration: 2,
  },
  {
    id: 'rev-perf-i2',
    name: 'Performance Review (iter 2)',
    parentIds: ['impl-i2'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T11:02:00Z',
    iteration: 2,
  },
  {
    id: 'sup-i2',
    name: 'Supervisor (iter 2)',
    parentIds: ['impl-i2', 'rev-sec-i2', 'rev-perf-i2'],
    depth: 3,
    role: 'supervisor',
    status: 'running',
    createdAt: '2026-04-24T11:30:00Z',
    iteration: 2,
  },
];

const largeScale: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T06:00:00Z',
  },
  {
    id: 'plan',
    name: 'Planning session',
    parentIds: ['mgr'],
    depth: 1,
    role: 'planning',
    status: 'completed',
    createdAt: '2026-04-24T06:05:00Z',
  },
  {
    id: 'i1-impl',
    name: 'M1: User registration',
    parentIds: ['plan'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T06:30:00Z',
    iteration: 1,
  },
  {
    id: 'i1-impl-b',
    name: 'M1: User registration',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    continuesFrom: 'i1-impl',
    createdAt: '2026-04-24T07:45:00Z',
    iteration: 1,
  },
  {
    id: 'i1-coord',
    name: 'Coordinator (M1)',
    parentIds: ['i1-impl'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T08:00:00Z',
    iteration: 1,
  },
  {
    id: 'i1-rev-sec',
    name: 'Security (M1)',
    parentIds: ['i1-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T08:02:00Z',
    iteration: 1,
  },
  {
    id: 'i1-rev-test',
    name: 'Test Integrity (M1)',
    parentIds: ['i1-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T08:02:00Z',
    iteration: 1,
  },
  {
    id: 'i1-rev-goal',
    name: 'Goal Adherence (M1)',
    parentIds: ['i1-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T08:03:00Z',
    iteration: 1,
  },
  {
    id: 'i1-sup',
    name: 'Supervisor (M1)',
    parentIds: ['i1-impl', 'i1-rev-sec', 'i1-rev-test', 'i1-rev-goal'],
    depth: 3,
    role: 'supervisor',
    status: 'completed',
    createdAt: '2026-04-24T08:30:00Z',
    iteration: 1,
  },
  {
    id: 'i2-impl',
    name: 'M2: Login & session mgmt',
    parentIds: ['i1-sup'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T08:35:00Z',
    iteration: 2,
  },
  {
    id: 'i2-impl-b',
    name: 'M2: Login & session mgmt',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    continuesFrom: 'i2-impl',
    createdAt: '2026-04-24T09:50:00Z',
    iteration: 2,
  },
  {
    id: 'i2-impl-c',
    name: 'M2: Login & session mgmt',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    continuesFrom: 'i2-impl-b',
    createdAt: '2026-04-24T11:00:00Z',
    iteration: 2,
  },
  {
    id: 'i2-coord',
    name: 'Coordinator (M2)',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T11:30:00Z',
    iteration: 2,
  },
  {
    id: 'i2-research',
    name: 'JWT refresh token research',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'research',
    status: 'completed',
    createdAt: '2026-04-24T11:35:00Z',
    iteration: 2,
  },
  {
    id: 'i2-rev-sec',
    name: 'Security (M2)',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T11:40:00Z',
    iteration: 2,
  },
  {
    id: 'i2-rev-test',
    name: 'Test Integrity (M2)',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T11:40:00Z',
    iteration: 2,
  },
  {
    id: 'i2-rev-deps',
    name: 'Dependency Hygiene (M2)',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T11:41:00Z',
    iteration: 2,
  },
  {
    id: 'i2-sup',
    name: 'Supervisor (M2)',
    parentIds: ['i2-impl', 'i2-rev-sec', 'i2-rev-test', 'i2-rev-deps'],
    depth: 3,
    role: 'supervisor',
    status: 'completed',
    createdAt: '2026-04-24T12:00:00Z',
    iteration: 2,
  },
  {
    id: 'i3-impl',
    name: 'M3: Password reset flow',
    parentIds: ['i2-sup'],
    depth: 1,
    role: 'implementation',
    status: 'running',
    createdAt: '2026-04-24T12:05:00Z',
    iteration: 3,
  },
  {
    id: 'i3-impl-b',
    name: 'M3: Password reset flow',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'running',
    continuesFrom: 'i3-impl',
    createdAt: '2026-04-24T13:20:00Z',
    iteration: 3,
  },
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/SessionGraph',
  component: SessionGraph,

  decorators: [
    (Story: () => any) => (
      <div class="w-full p-4 bg-surface-page" style={{ 'min-height': '500px' }}>
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'fullscreen',
    backgrounds: {
      options: { dark: { name: 'dark', value: '#030712' } },
    },
  },

  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof SessionGraph>;

type Story = StoryObj<typeof SessionGraph>;

// =============================================================================
// Stories
// =============================================================================

/** Simple one-off: Manager → Implementation. */
export const SimpleTask: Story = {
  args: {
    sessions: simpleTask,
    currentSessionId: 'impl-1',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Standard long-horizon with branching reviews and supervisor merge. */
export const StandardLongHorizon: Story = {
  args: {
    sessions: standardLongHorizon,
    currentSessionId: 'sup-1',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Implementation with 3-segment compaction chain. */
export const WithCompaction: Story = {
  args: {
    sessions: withCompaction,
    currentSessionId: 'impl-1c',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Research recovery after coordinator detected abandonment. */
export const WithResearch: Story = {
  args: {
    sessions: withResearch,
    currentSessionId: 'impl-2',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Three parallel agents (arena mode). */
export const ParallelAgents: Story = {
  args: {
    sessions: parallelRoots,
    currentSessionId: 'impl-a',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Two full loop iterations with compaction. */
export const MultiIteration: Story = {
  args: {
    sessions: multiIteration,
    currentSessionId: 'sup-i2',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** 20-session 3-milestone stress test. */
export const LargeScale: Story = {
  args: {
    sessions: largeScale,
    currentSessionId: 'i3-impl-b',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Interactive — click to navigate between sessions. */
export const Interactive: Story = {
  render: () => {
    const [currentId, setCurrentId] = createSignal('sup-1');

    return (
      <div>
        <SessionGraph
          sessions={standardLongHorizon}
          currentSessionId={currentId()}
          onNavigate={id => setCurrentId(id)}
          onClose={() => console.log('Close')}
        />
        <div class="mt-3 p-2 bg-surface-overlay rounded text-[10px] font-mono text-muted">
          Current: <span class="text-cyan-400">{currentId()}</span>
        </div>
      </div>
    );
  },
};
