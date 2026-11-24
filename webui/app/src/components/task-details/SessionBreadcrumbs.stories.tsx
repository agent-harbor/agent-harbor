/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SessionBreadcrumbs — Session Graph Navigator.
 *
 * These stories demonstrate the DAG-based session navigation system:
 * - Simple single-session tasks
 * - Multi-session long-horizon execution with roles
 * - Compaction continuations with segment pills
 * - Merge nodes (supervisor merging implementation + reviews)
 * - Parallel roots (multiple agents on same task)
 * - Large-scale sessions (20+ sessions stress test)
 */

import { createSignal } from 'solid-js';
import { userEvent, waitFor } from 'storybook/test';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  SessionBreadcrumbs,
  type SessionPathEntry,
} from '@agent-harbor/webui-shared/components/task-details/SessionBreadcrumbs';
import {
  buildSessionGraph,
  type SessionInfo,
} from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';
import { ManagerPopupHeader } from './ManagerPopupHeader';
import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import { mockAvailableModels } from '~/stories/fixtures/task-details';

// =============================================================================
// Mock Data: Simple Task (ONE-OFF strategy)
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

// =============================================================================
// Mock Data: Standard Long-Horizon (PLANNING strategy, 1 iteration)
// =============================================================================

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

// =============================================================================
// Mock Data: With Compaction (implementation agent hit context limit)
// =============================================================================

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
    compactionPrompt:
      'Continuing refactoring of database layer. Completed: migration framework, connection pooling. Remaining: query builder, transaction management.',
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
    compactionPrompt:
      'Continuing database refactor. Completed: migration framework, connection pooling, query builder. Remaining: transaction management, integration tests.',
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

// =============================================================================
// Mock Data: With Research (implementation got stuck)
// =============================================================================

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

// =============================================================================
// Mock Data: Parallel Roots (arena mode — 3 agents compete)
// =============================================================================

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

// =============================================================================
// Mock Data: Multi-Iteration (2 full loops)
// =============================================================================

const multiIteration: SessionInfo[] = [
  // Manager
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
  // Iteration 1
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
  // Iteration 2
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
    compactionPrompt:
      'Continuing rate limiting implementation. Completed: token bucket algorithm, Redis storage. Remaining: per-endpoint config, logging integration.',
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

// =============================================================================
// Mock Data: Large Scale (stress test — 25+ sessions)
// =============================================================================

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
  // Iteration 1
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
  // Iteration 2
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
  // Iteration 3 (in progress)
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
// Helper: build graph + path for a given session set
// =============================================================================

function makeStoryProps(
  sessions: SessionInfo[],
  currentId: string,
  workspaceName = 'agent-harbor',
) {
  const graph = buildSessionGraph(sessions);
  const sessionMap = new Map(sessions.map(s => [s.id, s]));

  // Build canonical path
  const path: SessionPathEntry[] = [];
  const visited = new Set<string>();
  let cur: string | null = currentId;

  // For compaction sessions, resolve to origin first
  const currentSession = sessionMap.get(currentId);
  if (currentSession?.continuesFrom) {
    let origin = currentId;
    while (true) {
      const s = sessionMap.get(origin);
      if (!s?.continuesFrom || visited.has(origin)) break;
      visited.add(origin);
      origin = s.continuesFrom;
    }
    cur = origin;
  }

  // Walk up from origin via primary parent
  visited.clear();
  const ids: string[] = [];
  let walkId: string | null = cur;
  while (walkId) {
    if (visited.has(walkId)) break;
    visited.add(walkId);
    ids.unshift(walkId);
    const s = sessionMap.get(walkId);
    walkId = s && s.parentIds.length > 0 ? (s.parentIds[0] ?? null) : null;
  }

  for (const id of ids) {
    const s = sessionMap.get(id)!;
    // Check if this is the origin of current's compaction chain
    const chain = sessions.filter(c => c.continuesFrom === id || c.id === id);
    const isCurrentChain = chain.some(c => c.id === currentId) || id === currentId;

    const entry: SessionPathEntry = {
      id,
      name: s.name,
      isActive: isCurrentChain,
    };

    // Add compaction segment if applicable
    if (isCurrentChain && currentSession?.continuesFrom) {
      const allChain: string[] = [id];
      let next = sessions.find(c => c.continuesFrom === id);
      while (next) {
        allChain.push(next.id);
        next = sessions.find(c => c.continuesFrom === next!.id);
      }
      if (allChain.length > 1) {
        const idx = allChain.indexOf(currentId);
        entry.compactionSegment = `${idx + 1}/${allChain.length}`;
      }
    }

    path.push(entry);
  }

  return {
    workspaceName,
    sessionPath: path,
    sessions,
    sessionGraph: graph,
    currentSessionId: currentId,
    onNavigate: (id: string) => console.log('Navigate to:', id),
    onWorkspaceClick: () => console.log('Navigate to workspace'),
  };
}

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/SessionBreadcrumbs',
  component: SessionBreadcrumbs,

  decorators: [
    (Story: () => any) => (
      <div class="w-[900px] p-4 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof SessionBreadcrumbs>;

type Story = StoryObj<typeof SessionBreadcrumbs>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Simple one-off task: manager → implementation.
 * Minimal sessions, clean breadcrumb.
 */
export const SimpleTask: Story = {
  args: makeStoryProps(simpleTask, 'impl-1'),
};

/**
 * Standard long-horizon execution: manager → implementation → reviews → supervisor.
 * Currently viewing the running supervisor (merge node with 4 parents).
 */
export const StandardLongHorizon: Story = {
  args: makeStoryProps(standardLongHorizon, 'sup-1'),
};

/**
 * Same long-horizon task but viewing a reviewer session.
 */
export const ViewingReviewer: Story = {
  args: makeStoryProps(standardLongHorizon, 'rev-sec'),
};

/**
 * Implementation with compaction: 3-part compaction chain.
 * Shows segment pills and compaction indicator in breadcrumb.
 */
export const WithCompaction: Story = {
  args: makeStoryProps(withCompaction, 'impl-1c'),
};

/**
 * Viewing the first compaction segment (origin).
 */
export const CompactionOrigin: Story = {
  args: makeStoryProps(withCompaction, 'impl-1'),
};

/**
 * Research recovery: coordinator detected abandonment, launched research,
 * then new implementation session with merged research findings.
 */
export const WithResearch: Story = {
  args: makeStoryProps(withResearch, 'impl-2'),
};

/**
 * Parallel roots: 3 agents competing on the same task (arena mode).
 * Agent C has failed.
 */
export const ParallelAgents: Story = {
  args: makeStoryProps(parallelRoots, 'impl-a'),
};

/**
 * Multi-iteration: 2 full loop iterations with compaction in iteration 2.
 * Currently viewing the running supervisor of iteration 2.
 */
export const MultiIteration: Story = {
  args: makeStoryProps(multiIteration, 'sup-i2'),
};

/**
 * Large-scale task: 3 milestones, 20+ sessions, research, compaction chains.
 * Stress test for the dropdown navigator.
 */
export const LargeScale: Story = {
  args: makeStoryProps(largeScale, 'i3-impl-b', 'enterprise-auth'),
};

/** A play function: open the session dropdown with its trigger, as the operator does. */
async function openDropdown({ canvasElement }: { canvasElement: HTMLElement }) {
  const trigger = await waitFor(() => {
    const element = canvasElement.querySelector<HTMLElement>(
      '[data-testid^="breadcrumb-dropdown-"]',
    );
    if (!element) throw new Error('no session dropdown trigger');
    return element;
  });
  await userEvent.click(trigger);
  await waitFor(() => {
    if (!canvasElement.querySelector('[data-testid="session-navigator"]')) {
      throw new Error('the session navigator did not open');
    }
  });
}

/**
 * Dropdown open by default (for visual review).
 * Uses the standard long-horizon data.
 */
export const DropdownOpen: Story = {
  play: openDropdown,
  render: () => {
    const props = makeStoryProps(standardLongHorizon, 'rev-sec');
    const [lastAction, setLastAction] = createSignal('');

    return (
      <div>
        <div class="mb-2 text-[10px] text-muted font-mono">
          Click the session name dropdown to open the Session Navigator
        </div>
        <SessionBreadcrumbs
          {...props}
          onNavigate={id => {
            setLastAction(`Navigate → ${id}`);
            console.log('Navigate to:', id);
          }}
          onWorkspaceClick={() => setLastAction('→ workspace')}
        />
        <div class="mt-3 p-2 bg-surface-overlay rounded text-[10px] font-mono text-muted">
          Action: <span class="text-brand">{lastAction() || '—'}</span>
        </div>
      </div>
    );
  },
};

/**
 * Multi-iteration dropdown open — shows the full complexity.
 */
export const MultiIterationDropdown: Story = {
  play: openDropdown,
  render: () => {
    const props = makeStoryProps(multiIteration, 'sup-i2');
    const [lastAction, setLastAction] = createSignal('');

    return (
      <div>
        <div class="mb-2 text-[10px] text-muted font-mono">
          2-iteration execution: implementation → coord → reviews → supervisor × 2
        </div>
        <SessionBreadcrumbs
          {...props}
          onNavigate={id => {
            setLastAction(`Navigate → ${id}`);
          }}
          onWorkspaceClick={() => setLastAction('→ workspace')}
        />
        <div class="mt-3 p-2 bg-surface-overlay rounded text-[10px] font-mono text-muted">
          Action: <span class="text-brand">{lastAction() || '—'}</span>
        </div>
      </div>
    );
  },
};

/**
 * Large scale dropdown — 20+ sessions stress test.
 */
export const LargeScaleDropdown: Story = {
  play: openDropdown,
  render: () => {
    const props = makeStoryProps(largeScale, 'i3-impl-b', 'enterprise-auth');
    const [lastAction, setLastAction] = createSignal('');

    return (
      <div>
        <div class="mb-2 text-[10px] text-muted font-mono">
          3-milestone execution: {largeScale.length} sessions total
        </div>
        <SessionBreadcrumbs
          {...props}
          onNavigate={id => {
            setLastAction(`Navigate → ${id}`);
          }}
          onWorkspaceClick={() => setLastAction('→ workspace')}
        />
        <div class="mt-3 p-2 bg-surface-overlay rounded text-[10px] font-mono text-muted">
          Action: <span class="text-brand">{lastAction() || '—'}</span>
        </div>
      </div>
    );
  },
};

/**
 * Live agents row + Manager chevron + popup.
 *
 * Demonstrates the new task-details breadcrumb extension: an avatar pill
 * appended to the breadcrumb tail with one chip per currently-live session,
 * and a chevron next to the Manager avatar that toggles a popup
 * (typically hosting a Manager-targeted InstructionsCard).
 */
export const WithActiveAgents: Story = {
  render: () => {
    const props = makeStoryProps(standardLongHorizon, 'rev-sec');
    const [focusedId, setFocusedId] = createSignal('rev-sec');
    const [isManagerOpen, setIsManagerOpen] = createSignal(false);

    const activeAgents = [
      {
        id: 'mgr-1',
        role: 'manager' as const,
        label: 'Manager — OAuth2 task',
        status: 'running' as const,
      },
      {
        id: 'rev-sec',
        role: 'reviewer' as const,
        label: 'Security Review',
        status: 'running' as const,
      },
      {
        id: 'rev-test',
        role: 'reviewer' as const,
        label: 'Test Integrity Review',
        status: 'running' as const,
      },
      {
        id: 'rev-goal',
        role: 'reviewer' as const,
        label: 'Goal Adherence Review',
        status: 'running' as const,
      },
    ];

    return (
      <div>
        <div class="mb-2 text-[10px] text-muted font-mono">
          Click the chevron next to the purple <strong>MG</strong> avatar to open the Manager popup.
          Click leaf avatars to retarget the bottom InstructionsCard.
        </div>
        <SessionBreadcrumbs
          {...props}
          activeAgents={activeAgents}
          focusedAgentId={focusedId()}
          isManagerPopupOpen={isManagerOpen()}
          onFocusAgent={id => setFocusedId(id)}
          onToggleManagerPopup={() => setIsManagerOpen(v => !v)}
          onCloseManagerPopup={() => setIsManagerOpen(false)}
          renderManagerPopup={() => {
            const mgr = activeAgents.find(a => a.role === 'manager')!;
            return (
              <>
                <ManagerPopupHeader managerAgent={mgr} onClose={() => setIsManagerOpen(false)} />
                <div class="p-2">
                  <InstructionsCard
                    onSubmit={text => {
                      console.log('[Storybook] Submit to Manager:', text);
                      setIsManagerOpen(false);
                    }}
                    onStop={() => console.log('[Storybook] Stop Manager')}
                    showModelSelector={true}
                    availableModels={mockAvailableModels}
                    selectedModels={[{ model: 'Claude Opus 4.6', count: 1 }]}
                    onModelsChange={s => console.log('Manager models:', s)}
                    contextUsagePercent={28}
                    placeholder="Message the Manager. Supports @file and /workflow autocomplete, drag-drop attachments, model override."
                  />
                </div>
              </>
            );
          }}
        />
        <div class="mt-3 p-2 bg-surface-overlay rounded text-[10px] font-mono text-muted">
          Focused leaf: <span class="text-brand">{focusedId()}</span> • Manager popup:{' '}
          <span class="text-manager">{isManagerOpen() ? 'open' : 'closed'}</span>
        </div>
      </div>
    );
  },
};

/**
 * Interactive: clicking sessions updates the active session.
 */
export const Interactive: Story = {
  render: () => {
    const [currentId, setCurrentId] = createSignal('sup-1');

    const props = () => makeStoryProps(standardLongHorizon, currentId());

    return (
      <div>
        <div class="mb-2 text-[10px] text-muted font-mono">
          Click sessions in the dropdown to navigate
        </div>
        <SessionBreadcrumbs
          {...props()}
          onNavigate={id => setCurrentId(id)}
          onWorkspaceClick={() => console.log('workspace')}
        />
        <div class="mt-3 p-2 bg-surface-overlay rounded text-[10px] font-mono text-muted">
          Current: <span class="text-brand">{currentId()}</span>
        </div>
      </div>
    );
  },
};
