/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for BranchInsertionPoint component (M14).
 *
 * These stories render BranchInsertionPoint directly with hardcoded props.
 * Each story exercises a specific visual state.
 *
 * States covered:
 * - Default (hover to reveal)
 * - Always visible
 * - Disabled state
 * - Multiple insertion points
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { BranchInsertionPoint } from './BranchInsertionPoint';
import { UserCard } from './cards/UserCard';
import { ThoughtCard } from './cards/ThoughtCard';
import { EditedCard } from './cards/EditedCard';
import { RanCard } from './cards/RanCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/BranchInsertionPoint',
  component: BranchInsertionPoint,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page space-y-4">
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
} satisfies Meta<typeof BranchInsertionPoint>;

type Story = StoryObj<typeof BranchInsertionPoint>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Default state - hover to reveal the branch indicator.
 */
export const Default: Story = {
  render: () => (
    <div class="space-y-0">
      <UserCard
        content="Implement OAuth2 authentication"
        inputType="text"
        isConfirmed={true}
        timestamp="10:23:00"
      />
      <BranchInsertionPoint position={0} onBranch={pos => console.log('Branch at', pos)} />
      <ThoughtCard
        thought="I'll implement OAuth2 with refresh token rotation..."
        timestamp="10:23:15"
      />
      <BranchInsertionPoint position={1} onBranch={pos => console.log('Branch at', pos)} />
      <EditedCard
        files={[{ path: 'src/auth/oauth2.ts', linesAdded: 25, linesRemoved: 3 }]}
        timestamp="10:24:00"
      />
    </div>
  ),
};

/**
 * Always visible - indicator shown without hover.
 */
export const AlwaysVisible: Story = {
  render: () => (
    <div class="space-y-0">
      <UserCard
        content="Implement OAuth2 authentication"
        inputType="text"
        isConfirmed={true}
        timestamp="10:23:00"
      />
      <BranchInsertionPoint
        position={0}
        onBranch={pos => console.log('Branch at', pos)}
        alwaysVisible
      />
      <ThoughtCard
        thought="I'll implement OAuth2 with refresh token rotation..."
        timestamp="10:23:15"
      />
    </div>
  ),
};

/**
 * Disabled state - cannot interact.
 */
export const Disabled: Story = {
  render: () => (
    <div class="space-y-0">
      <UserCard
        content="Implement OAuth2 authentication"
        inputType="text"
        isConfirmed={true}
        timestamp="10:23:00"
      />
      <BranchInsertionPoint
        position={0}
        onBranch={pos => console.log('Branch at', pos)}
        alwaysVisible
        disabled
      />
      <ThoughtCard
        thought="I'll implement OAuth2 with refresh token rotation..."
        timestamp="10:23:15"
      />
    </div>
  ),
};

/**
 * Multiple insertion points in a timeline.
 */
export const Timeline: Story = {
  render: () => (
    <div class="space-y-0">
      <UserCard
        content="Fix the database connection pooling issue"
        inputType="text"
        isConfirmed={true}
        timestamp="10:24:00"
      />
      <BranchInsertionPoint position={0} onBranch={pos => alert(`Branch from position ${pos}`)} />
      <ThoughtCard thought="Analyzing the connection pool configuration..." timestamp="10:25:00" />
      <BranchInsertionPoint position={1} onBranch={pos => alert(`Branch from position ${pos}`)} />
      <EditedCard
        files={[{ path: 'config.json', linesAdded: 5, linesRemoved: 1 }]}
        timestamp="10:25:30"
      />
      <BranchInsertionPoint position={2} onBranch={pos => alert(`Branch from position ${pos}`)} />
      <RanCard command="npm install" exitCode={0} timestamp="10:26:00" />
      <BranchInsertionPoint position={3} onBranch={pos => alert(`Branch from position ${pos}`)} />
      <ThoughtCard
        thought="The connection pooling has been configured correctly."
        timestamp="10:26:30"
      />
    </div>
  ),
};

/**
 * Standalone insertion point.
 */
export const Standalone: Story = {
  render: () => (
    <div class="py-8">
      <BranchInsertionPoint
        position={42}
        onBranch={pos => alert(`Branch from position ${pos}`)}
        alwaysVisible
      />
    </div>
  ),
};

/**
 * With click handler feedback.
 */
export const WithClickHandler: Story = {
  render: () => {
    return (
      <div class="space-y-4">
        <p class="text-sm text-secondary">Click the branch indicator to see an alert.</p>
        <div class="space-y-0">
          <UserCard
            content="Add error handling to the API endpoint"
            inputType="text"
            isConfirmed={true}
            timestamp="10:29:00"
          />
          <BranchInsertionPoint
            position={0}
            onBranch={pos => alert(`You clicked to branch at position ${pos}!`)}
            alwaysVisible
          />
          <ThoughtCard
            thought="I'll add try-catch blocks with proper error responses..."
            timestamp="10:30:00"
          />
        </div>
      </div>
    );
  },
};

/**
 * Mixed states - some enabled, some disabled.
 */
export const MixedStates: Story = {
  render: () => (
    <div class="space-y-0">
      <UserCard
        content="Deploy to staging"
        inputType="text"
        isConfirmed={true}
        timestamp="10:30:00"
      />
      <BranchInsertionPoint
        position={0}
        onBranch={pos => console.log('Branch at', pos)}
        alwaysVisible
      />
      <RanCard command="docker compose up -d" exitCode={0} timestamp="10:31:00" />
      <BranchInsertionPoint
        position={1}
        onBranch={pos => console.log('Branch at', pos)}
        alwaysVisible
        disabled
      />
      <ThoughtCard thought="Verifying deployment health checks..." timestamp="10:31:30" />
      <BranchInsertionPoint
        position={2}
        onBranch={pos => console.log('Branch at', pos)}
        alwaysVisible
        disabled
      />
      <RanCard command="curl -s http://localhost:8080/health" exitCode={0} timestamp="10:32:00" />
    </div>
  ),
};
