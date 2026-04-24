/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SessionGraph.
 *
 * Realistic mock data based on the actual Long-Horizon Task Execution
 * loop: Manager → Implementation → {Coordinator, Reviewers} → Supervisor.
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { SessionGraph } from './SessionGraph';
import type { SessionInfo } from '~/viewmodel/session-breadcrumbs-vm';

// =============================================================================
// Realistic: Single iteration of the execution loop
// Manager → Impl → Coord + 3 Reviewers → Supervisor
// =============================================================================

const singleIteration: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
  },
  {
    id: 'impl',
    name: 'Implement OAuth2 authentication',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:05:00Z',
  },
  {
    id: 'coord',
    name: 'Coordinator',
    parentIds: ['impl'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T10:30:00Z',
  },
  {
    id: 'rev-sec',
    name: 'Security Review',
    parentIds: ['impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:32:00Z',
  },
  {
    id: 'rev-test',
    name: 'Test Integrity',
    parentIds: ['impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:33:00Z',
  },
  {
    id: 'rev-goal',
    name: 'Goal Adherence',
    parentIds: ['impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:34:00Z',
  },
  {
    id: 'sup',
    name: 'Supervisor',
    parentIds: ['impl', 'rev-sec', 'rev-test', 'rev-goal'],
    depth: 3,
    role: 'supervisor',
    status: 'running',
    createdAt: '2026-04-24T11:00:00Z',
  },
];

// =============================================================================
// Realistic: Two iterations with compaction
// =============================================================================

const twoIterations: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T08:00:00Z',
  },
  // Iteration 1
  {
    id: 'i1-impl',
    name: 'M1: Auth middleware',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T08:05:00Z',
  },
  {
    id: 'i1-coord',
    name: 'Coordinator',
    parentIds: ['i1-impl'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
  },
  {
    id: 'i1-rev-sec',
    name: 'Security Review',
    parentIds: ['i1-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T09:02:00Z',
  },
  {
    id: 'i1-rev-test',
    name: 'Test Integrity',
    parentIds: ['i1-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T09:03:00Z',
  },
  {
    id: 'i1-sup',
    name: 'Supervisor',
    parentIds: ['i1-impl', 'i1-rev-sec', 'i1-rev-test'],
    depth: 3,
    role: 'supervisor',
    status: 'completed',
    createdAt: '2026-04-24T09:30:00Z',
  },
  // Iteration 2
  {
    id: 'i2-impl',
    name: 'M2: Rate limiting',
    parentIds: ['i1-sup'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:35:00Z',
  },
  {
    id: 'i2-impl-b',
    name: 'M2: Rate limiting',
    parentIds: [],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    continuesFrom: 'i2-impl',
    createdAt: '2026-04-24T10:45:00Z',
  },
  {
    id: 'i2-coord',
    name: 'Coordinator',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T11:00:00Z',
  },
  {
    id: 'i2-rev-sec',
    name: 'Security Review',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T11:02:00Z',
  },
  {
    id: 'i2-rev-perf',
    name: 'Performance Review',
    parentIds: ['i2-impl'],
    depth: 2,
    role: 'reviewer',
    status: 'running',
    createdAt: '2026-04-24T11:03:00Z',
  },
  {
    id: 'i2-sup',
    name: 'Supervisor',
    parentIds: ['i2-impl', 'i2-rev-sec', 'i2-rev-perf'],
    depth: 3,
    role: 'supervisor',
    status: 'queued',
    createdAt: '2026-04-24T11:30:00Z',
  },
];

// =============================================================================
// Realistic: Research recovery (coordinator detected abandonment)
// =============================================================================

const withResearch: SessionInfo[] = [
  {
    id: 'mgr',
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
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T08:05:00Z',
  },
  {
    id: 'coord',
    name: 'Coordinator (abandonment)',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T09:30:00Z',
  },
  {
    id: 'research',
    name: 'WebAuthn FIDO2 research',
    parentIds: ['impl-1'],
    depth: 2,
    role: 'research',
    status: 'completed',
    createdAt: '2026-04-24T09:35:00Z',
  },
  {
    id: 'impl-2',
    name: 'Add WebAuthn (retry)',
    parentIds: ['impl-1', 'research'],
    depth: 2,
    role: 'implementation',
    status: 'running',
    createdAt: '2026-04-24T10:00:00Z',
  },
];

// =============================================================================
// Simple one-off task
// =============================================================================

const oneOff: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T10:00:00Z',
  },
  {
    id: 'impl',
    name: 'Fix login button alignment',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T10:01:00Z',
  },
];

// =============================================================================
// Parallel implementations (arena mode — branch at start, never merge)
// =============================================================================

const parallelImpls: SessionInfo[] = [
  {
    id: 'mgr',
    name: 'Manager',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'completed',
    createdAt: '2026-04-24T08:00:00Z',
  },
  // ── Agent A: Claude Opus — completed 2 milestones ──
  {
    id: 'a-impl1',
    name: 'M1: Auth middleware',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T08:05:00Z',
  },
  {
    id: 'a-coord1',
    name: 'Coordinator',
    parentIds: ['a-impl1'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T09:00:00Z',
  },
  {
    id: 'a-rev-sec1',
    name: 'Security Review',
    parentIds: ['a-impl1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T09:02:00Z',
  },
  {
    id: 'a-rev-test1',
    name: 'Test Integrity',
    parentIds: ['a-impl1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T09:03:00Z',
  },
  {
    id: 'a-sup1',
    name: 'Supervisor',
    parentIds: ['a-impl1', 'a-rev-sec1', 'a-rev-test1'],
    depth: 3,
    role: 'supervisor',
    status: 'completed',
    createdAt: '2026-04-24T09:30:00Z',
  },
  {
    id: 'a-impl2',
    name: 'M2: Rate limiting',
    parentIds: ['a-sup1'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T09:35:00Z',
  },
  {
    id: 'a-coord2',
    name: 'Coordinator',
    parentIds: ['a-impl2'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T10:30:00Z',
  },
  {
    id: 'a-rev-sec2',
    name: 'Security Review',
    parentIds: ['a-impl2'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T10:32:00Z',
  },
  {
    id: 'a-sup2',
    name: 'Supervisor',
    parentIds: ['a-impl2', 'a-rev-sec2'],
    depth: 3,
    role: 'supervisor',
    status: 'completed',
    createdAt: '2026-04-24T11:00:00Z',
  },
  // ── Agent B: Gemini Pro — completed 1 milestone, working on M2 ──
  {
    id: 'b-impl1',
    name: 'M1: Auth middleware',
    parentIds: ['mgr'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    createdAt: '2026-04-24T08:05:00Z',
  },
  {
    id: 'b-coord1',
    name: 'Coordinator',
    parentIds: ['b-impl1'],
    depth: 2,
    role: 'coordinator',
    status: 'completed',
    createdAt: '2026-04-24T09:30:00Z',
  },
  {
    id: 'b-rev-sec1',
    name: 'Security Review',
    parentIds: ['b-impl1'],
    depth: 2,
    role: 'reviewer',
    status: 'completed',
    createdAt: '2026-04-24T09:32:00Z',
  },
  {
    id: 'b-sup1',
    name: 'Supervisor',
    parentIds: ['b-impl1', 'b-rev-sec1'],
    depth: 3,
    role: 'supervisor',
    status: 'completed',
    createdAt: '2026-04-24T10:00:00Z',
  },
  {
    id: 'b-impl2',
    name: 'M2: Rate limiting',
    parentIds: ['b-sup1'],
    depth: 1,
    role: 'implementation',
    status: 'running',
    createdAt: '2026-04-24T10:05:00Z',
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
      <div class="w-full max-w-2xl p-4 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: { options: { dark: { name: 'dark', value: '#030712' } } },
  },

  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof SessionGraph>;

type Story = StoryObj<typeof SessionGraph>;

// =============================================================================
// Stories
// =============================================================================

/** One-off task: Manager → Implementation. Simplest case. */
export const OneOff: Story = {
  args: {
    sessions: oneOff,
    currentSessionId: 'impl',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Single iteration: Impl → {Coord + 3 Reviews} → Supervisor (running). */
export const SingleIteration: Story = {
  args: {
    sessions: singleIteration,
    currentSessionId: 'sup',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Two iterations with compaction in iteration 2. */
export const TwoIterations: Story = {
  args: {
    sessions: twoIterations,
    currentSessionId: 'i2-rev-perf',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Research recovery: coordinator detected abandonment. */
export const ResearchRecovery: Story = {
  args: {
    sessions: withResearch,
    currentSessionId: 'impl-2',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Two parallel implementations — branch from manager, never merge. Agent A completed a full iteration, Agent B still running. */
export const ParallelImplementations: Story = {
  args: {
    sessions: parallelImpls,
    currentSessionId: 'impl-b',
    onNavigate: id => console.log('Navigate:', id),
  },
};

/** Interactive navigation — click sessions to navigate. */
export const Interactive: Story = {
  render: () => {
    const [currentId, setCurrentId] = createSignal('sup');

    return (
      <SessionGraph
        sessions={singleIteration}
        currentSessionId={currentId()}
        onNavigate={id => setCurrentId(id)}
        onClose={() => console.log('Close')}
      />
    );
  },
};
