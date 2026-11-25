/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for HarnessActivityCards.
 *
 * Stories are rendered directly with hardcoded props, requiring NO context
 * providers or decorators beyond a dark-themed wrapper. Each story exercises
 * a specific visual state of the harness activity cards.
 *
 * Categories:
 * - SubAgent: spawned, running, completed, failed
 * - Delegation: started, step (partial), completed
 * - Orchestration: one per kind (10 stories)
 * - Combined: realistic interleaved timeline
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import {
  SubAgentActivityCard,
  DelegationActivityCard,
  OrchestrationActivityCard,
} from '@agent-harbor/webui-shared/components/task-details/HarnessActivityCards';

// =============================================================================
// SubAgent Stories
// =============================================================================

export default {
  title: 'Task Details/Cards/HarnessActivityCards',
  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: 'var(--surface-page)' },
      },
    },
  },
  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page">
        <Story />
      </div>
    ),
  ],
} satisfies Meta;

// -----------------------------------------------------------------------------
// SubAgent
// -----------------------------------------------------------------------------

type SubAgentStory = StoryObj<typeof SubAgentActivityCard>;

/**
 * Sub-agent just spawned.
 */
export const SubAgentSpawned: SubAgentStory = {
  render: () => (
    <SubAgentActivityCard
      subAgentId="sess-child-001"
      parentSessionId="sess-main-000"
      latestActivity="Implement authentication module"
      status="spawned"
      eventCount={0}
      timestamp="10:23:15"
    />
  ),
};

/**
 * Sub-agent running with tool use.
 */
export const SubAgentRunning: SubAgentStory = {
  render: () => (
    <SubAgentActivityCard
      subAgentId="sess-child-001"
      parentSessionId="sess-main-000"
      latestActivity="Using: npm test -- --coverage"
      status="running"
      eventCount={5}
      timestamp="10:24:30"
    />
  ),
};

/**
 * Sub-agent completed successfully.
 */
export const SubAgentCompleted: SubAgentStory = {
  render: () => (
    <SubAgentActivityCard
      subAgentId="sess-child-001"
      parentSessionId="sess-main-000"
      latestActivity="Status: completed"
      status="completed"
      eventCount={42}
      timestamp="10:26:00"
    />
  ),
};

/**
 * Sub-agent failed.
 */
export const SubAgentFailed: SubAgentStory = {
  render: () => (
    <SubAgentActivityCard
      subAgentId="sess-child-002"
      parentSessionId="sess-main-000"
      latestActivity="Status: failed"
      status="failed"
      eventCount={12}
      timestamp="10:27:15"
    />
  ),
};

/**
 * Sub-agent with drill-down button.
 * Shows the "View sub-agent activity" navigation button.
 */
export const SubAgentWithDrillDown: SubAgentStory = {
  render: () => (
    <SubAgentActivityCard
      subAgentId="sess-child-003"
      parentSessionId="sess-main-000"
      latestActivity="Using: integration tests for API module"
      status="running"
      eventCount={8}
      timestamp="10:28:00"
      onDrillDown={id => console.log('Drill down to sub-agent:', id)}
    />
  ),
};

/**
 * Parallel sub-agents showing concurrent execution.
 * Multiple sub-agent cards at different lifecycle stages with drill-down.
 */
export const ParallelSubAgents: SubAgentStory = {
  render: () => (
    <div class="space-y-3">
      <SubAgentActivityCard
        subAgentId="sess-auth-001"
        parentSessionId="sess-main-000"
        latestActivity="Editing: src/auth/oauth2.ts"
        status="running"
        eventCount={15}
        timestamp="10:23:00"
        onDrillDown={id => console.log('Drill down to sub-agent:', id)}
      />
      <SubAgentActivityCard
        subAgentId="sess-api-002"
        parentSessionId="sess-main-000"
        latestActivity="Starting..."
        status="spawned"
        eventCount={0}
        timestamp="10:23:05"
        onDrillDown={id => console.log('Drill down to sub-agent:', id)}
      />
      <SubAgentActivityCard
        subAgentId="sess-ui-003"
        parentSessionId="sess-main-000"
        latestActivity="Status: completed"
        status="completed"
        eventCount={18}
        timestamp="10:25:00"
        onDrillDown={id => console.log('Drill down to sub-agent:', id)}
      />
    </div>
  ),
};

/**
 * Dimmed sub-agent card (after fork point).
 */
export const SubAgentDimmed: SubAgentStory = {
  render: () => (
    <SubAgentActivityCard
      subAgentId="sess-child-004"
      parentSessionId="sess-main-000"
      latestActivity="Using: test writer"
      status="running"
      eventCount={3}
      timestamp="10:20:00"
      isDimmed={true}
      onDrillDown={id => console.log('Drill down to sub-agent:', id)}
    />
  ),
};

// -----------------------------------------------------------------------------
// Delegation
// -----------------------------------------------------------------------------

type DelegationStory = StoryObj<typeof DelegationActivityCard>;

/**
 * Delegation started with no agents active yet.
 */
export const DelegationStarted: DelegationStory = {
  render: () => (
    <DelegationActivityCard
      kind="started"
      description="Parallelizing implementation across 3 modules"
      activeSubAgents={0}
      totalSubAgents={3}
      timestamp="10:30:00"
    />
  ),
};

/**
 * Delegation in progress with partial completion.
 */
export const DelegationStep: DelegationStory = {
  render: () => (
    <DelegationActivityCard
      kind="step"
      description="Auth module complete, waiting on API and UI"
      activeSubAgents={2}
      totalSubAgents={3}
      timestamp="10:35:00"
    />
  ),
};

/**
 * Delegation completed with all agents done.
 */
export const DelegationCompleted: DelegationStory = {
  render: () => (
    <DelegationActivityCard
      kind="completed"
      description="All 3 modules implemented and tested"
      activeSubAgents={3}
      totalSubAgents={3}
      timestamp="10:40:00"
    />
  ),
};

// -----------------------------------------------------------------------------
// Orchestration (one per kind)
// -----------------------------------------------------------------------------

type OrchStory = StoryObj<typeof OrchestrationActivityCard>;

export const OrchTaskCreated: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="task_created"
      description="Created implementation task for auth module"
      timestamp="10:20:00"
    />
  ),
};

export const OrchSessionCreated: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="session_created"
      targetSessionId="sess-impl-001"
      description="Spawned implementation session"
      timestamp="10:20:05"
    />
  ),
};

export const OrchSnapshotCreated: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="snapshot_created"
      description="Captured workspace snapshot before refactor"
      timestamp="10:21:00"
    />
  ),
};

export const OrchBranchCreated: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="branch_created"
      description="Created feature/auth-module branch"
      timestamp="10:21:30"
    />
  ),
};

export const OrchMilestoneUpdated: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="milestone_updated"
      description="Phase 1 complete: core auth logic"
      timestamp="10:30:00"
    />
  ),
};

export const OrchReviewRequested: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="review_requested"
      targetSessionId="sess-review-005"
      description="Requesting code review for auth module"
      timestamp="10:35:00"
    />
  ),
};

export const OrchMemoryUpdated: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="memory_updated"
      description="Stored auth module architecture decisions"
      timestamp="10:36:00"
    />
  ),
};

export const OrchSpecsSearched: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="specs_searched"
      description="Searched specs for OAuth2 requirements"
      timestamp="10:22:00"
    />
  ),
};

export const OrchPromptSent: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="prompt_sent"
      targetSessionId="sess-impl-001"
      description="Sent implementation instructions to sub-agent"
      timestamp="10:23:00"
    />
  ),
};

export const OrchSessionCancelled: OrchStory = {
  render: () => (
    <OrchestrationActivityCard
      kind="session_cancelled"
      targetSessionId="sess-impl-002"
      description="Cancelled stale implementation session"
      timestamp="10:45:00"
    />
  ),
};

// -----------------------------------------------------------------------------
// Combined Timeline
// -----------------------------------------------------------------------------

/**
 * Realistic interleaved timeline of all three harness card types.
 */
export const CombinedTimeline: StoryObj = {
  render: () => (
    <div class="space-y-3">
      <OrchestrationActivityCard
        kind="task_created"
        description="Created implementation task for auth module"
        timestamp="10:20:00"
      />
      <OrchestrationActivityCard
        kind="specs_searched"
        description="Searched specs for OAuth2 requirements"
        timestamp="10:20:30"
      />
      <DelegationActivityCard
        kind="started"
        description="Parallelizing across auth, API, and UI modules"
        activeSubAgents={0}
        totalSubAgents={3}
        timestamp="10:21:00"
      />
      <SubAgentActivityCard
        subAgentId="sess-auth-001"
        parentSessionId="sess-main-000"
        latestActivity="Starting..."
        status="spawned"
        eventCount={0}
        timestamp="10:21:05"
      />
      <SubAgentActivityCard
        subAgentId="sess-api-002"
        parentSessionId="sess-main-000"
        latestActivity="Starting..."
        status="spawned"
        eventCount={0}
        timestamp="10:21:06"
      />
      <SubAgentActivityCard
        subAgentId="sess-auth-001"
        parentSessionId="sess-main-000"
        latestActivity="Editing: src/auth/oauth2.ts"
        status="running"
        eventCount={15}
        timestamp="10:23:00"
      />
      <OrchestrationActivityCard
        kind="milestone_updated"
        description="Auth core logic complete"
        timestamp="10:28:00"
      />
      <DelegationActivityCard
        kind="step"
        description="Auth module complete, 2 remaining"
        activeSubAgents={2}
        totalSubAgents={3}
        timestamp="10:30:00"
      />
      <SubAgentActivityCard
        subAgentId="sess-auth-001"
        parentSessionId="sess-main-000"
        latestActivity="Status: completed"
        status="completed"
        eventCount={30}
        timestamp="10:30:05"
      />
      <OrchestrationActivityCard
        kind="review_requested"
        targetSessionId="sess-review-010"
        description="Requesting review of completed auth module"
        timestamp="10:30:30"
      />
      <DelegationActivityCard
        kind="completed"
        description="All 3 modules implemented and tested"
        activeSubAgents={3}
        totalSubAgents={3}
        timestamp="10:40:00"
      />
    </div>
  ),
};
