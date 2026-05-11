/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Mock data shared across the three Manager-Followup prototype stories.
 *
 * Models the situation described in Long-Horizon-Task-Execution.md and
 * Manager-Agent.md: at any moment a single Task can have several concurrent
 * Sessions — typically the Manager plus one or more leaf agents (an
 * implementation agent, parallel reviewers, a supervisor merging fixes,
 * occasionally a research agent).
 *
 * The prototypes need to distinguish the **Manager session** (target of
 * "tell the manager what to do next" instructions) from the **active leaf
 * session** (target of follow-up to the currently-running agent).
 */

import type { SessionInfo } from '~/viewmodel/session-breadcrumbs-vm';

// Role colours, glyphs, labels, and ActiveAgent shape now live alongside the
// production AgentAvatar so the prototype and the real page share them.
export {
  ROLE_COLOR,
  ROLE_GLYPH,
  ROLE_LABEL,
  type ActiveAgent,
} from '~/components/task-details/agent-roles';

// =============================================================================
// Active sessions for a representative running task
// =============================================================================

/**
 * Snapshot of "what's alive right now" for the demo task
 * "Implement OAuth2 authentication with refresh token rotation".
 *
 * - Manager is always present and waking on heartbeats.
 * - Implementation just finished its turn (compaction part 2/2).
 * - Three reviewers (security, test-integrity, goal-adherence) are running in parallel.
 * - Supervisor hasn't started yet — it spawns once reviewers complete.
 */
export const demoActiveSessions: SessionInfo[] = [
  {
    id: 'mgr-1',
    name: 'Manager — OAuth2 task',
    parentIds: [],
    depth: 0,
    role: 'manager',
    status: 'running',
    createdAt: '2026-05-11T09:00:00Z',
  },
  {
    id: 'impl-1b',
    name: 'Implementation (2/2)',
    parentIds: ['mgr-1'],
    depth: 1,
    role: 'implementation',
    status: 'completed',
    continuesFrom: 'impl-1a',
    createdAt: '2026-05-11T10:30:00Z',
  },
  {
    id: 'rev-sec',
    name: 'Security Review',
    parentIds: ['impl-1b'],
    depth: 2,
    role: 'reviewer',
    status: 'running',
    createdAt: '2026-05-11T11:02:00Z',
  },
  {
    id: 'rev-test',
    name: 'Test Integrity Review',
    parentIds: ['impl-1b'],
    depth: 2,
    role: 'reviewer',
    status: 'running',
    createdAt: '2026-05-11T11:02:30Z',
  },
  {
    id: 'rev-goal',
    name: 'Goal Adherence Review',
    parentIds: ['impl-1b'],
    depth: 2,
    role: 'reviewer',
    status: 'running',
    createdAt: '2026-05-11T11:03:00Z',
  },
];

import type { ActiveAgent } from '~/components/task-details/agent-roles';

export const demoActiveAgents: ActiveAgent[] = [
  { id: 'mgr-1', role: 'manager', label: 'Manager — OAuth2 task', status: 'running' },
  { id: 'rev-sec', role: 'reviewer', label: 'Security Review', status: 'running' },
  { id: 'rev-test', role: 'reviewer', label: 'Test Integrity Review', status: 'running' },
  { id: 'rev-goal', role: 'reviewer', label: 'Goal Adherence Review', status: 'running' },
];

/** Default "currently focused" leaf for the demos. */
export const DEFAULT_FOCUSED_AGENT_ID = 'rev-sec';

// =============================================================================
// Running-tasks list (used by Option 3 sidebar)
// =============================================================================

export interface RunningTaskListItem {
  id: string;
  prompt: string;
  status: 'running' | 'completed' | 'queued' | 'failed' | 'paused';
  /** Number of currently-active leaf sessions. */
  activeAgents: number;
  /** "2/5" milestone progress. */
  progress?: string;
}

export const demoRunningTasks: RunningTaskListItem[] = [
  {
    id: 'task-oauth',
    prompt: 'Implement OAuth2 authentication with refresh token rotation',
    status: 'running',
    activeAgents: 4,
    progress: '2/5',
  },
  {
    id: 'task-rate-limit',
    prompt: 'Add per-endpoint rate limiting using a token bucket',
    status: 'running',
    activeAgents: 1,
    progress: '1/3',
  },
  {
    id: 'task-docs',
    prompt: 'Generate OpenAPI spec from route handlers',
    status: 'queued',
    activeAgents: 0,
  },
  {
    id: 'task-flaky',
    prompt: 'Triage and fix flaky integration tests',
    status: 'paused',
    activeAgents: 0,
    progress: '4/7',
  },
];
