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

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/BranchInsertionPoint',
  component: BranchInsertionPoint,
  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-gray-950 space-y-4">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'centered',
    backgrounds: {
      default: 'dark',
      values: [{ name: 'dark', value: '#030712' }],
    },
  },
} satisfies Meta<typeof BranchInsertionPoint>;

type Story = StoryObj<typeof BranchInsertionPoint>;

// =============================================================================
// Helper Components
// =============================================================================

function MockCard(props: { title: string }) {
  return (
    <div class="p-4 bg-gray-900 border border-gray-800 rounded-lg">
      <div class="text-sm font-medium text-gray-300">{props.title}</div>
      <div class="mt-2 text-xs text-gray-500">
        This is a mock activity card for demonstration purposes.
      </div>
    </div>
  );
}

// =============================================================================
// Stories
// =============================================================================

/**
 * Default state - hover to reveal the branch indicator.
 */
export const Default: Story = {
  render: () => (
    <div class="space-y-0">
      <MockCard title="Activity 1: User input" />
      <BranchInsertionPoint position={0} onBranch={(pos) => console.log('Branch at', pos)} />
      <MockCard title="Activity 2: Agent response" />
      <BranchInsertionPoint position={1} onBranch={(pos) => console.log('Branch at', pos)} />
      <MockCard title="Activity 3: File edited" />
    </div>
  ),
};

/**
 * Always visible - indicator shown without hover.
 */
export const AlwaysVisible: Story = {
  render: () => (
    <div class="space-y-0">
      <MockCard title="Activity 1: User input" />
      <BranchInsertionPoint
        position={0}
        onBranch={(pos) => console.log('Branch at', pos)}
        alwaysVisible
      />
      <MockCard title="Activity 2: Agent response" />
    </div>
  ),
};

/**
 * Disabled state - cannot interact.
 */
export const Disabled: Story = {
  render: () => (
    <div class="space-y-0">
      <MockCard title="Activity 1: User input" />
      <BranchInsertionPoint
        position={0}
        onBranch={(pos) => console.log('Branch at', pos)}
        alwaysVisible
        disabled
      />
      <MockCard title="Activity 2: Agent response" />
    </div>
  ),
};

/**
 * Multiple insertion points in a timeline.
 */
export const Timeline: Story = {
  render: () => (
    <div class="space-y-0">
      <MockCard title="1. YOU WROTE" />
      <BranchInsertionPoint position={0} onBranch={(pos) => alert(`Branch from position ${pos}`)} />
      <MockCard title="2. AGENT THOUGHT" />
      <BranchInsertionPoint position={1} onBranch={(pos) => alert(`Branch from position ${pos}`)} />
      <MockCard title="3. EDITED config.json" />
      <BranchInsertionPoint position={2} onBranch={(pos) => alert(`Branch from position ${pos}`)} />
      <MockCard title="4. RAN npm install" />
      <BranchInsertionPoint position={3} onBranch={(pos) => alert(`Branch from position ${pos}`)} />
      <MockCard title="5. AGENT RESPONDED" />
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
        onBranch={(pos) => alert(`Branch from position ${pos}`)}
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
        <p class="text-sm text-gray-400">Click the branch indicator to see an alert.</p>
        <div class="space-y-0">
          <MockCard title="Activity 1" />
          <BranchInsertionPoint
            position={0}
            onBranch={(pos) => alert(`You clicked to branch at position ${pos}!`)}
            alwaysVisible
          />
          <MockCard title="Activity 2" />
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
      <MockCard title="1. Confirmed action" />
      <BranchInsertionPoint
        position={0}
        onBranch={(pos) => console.log('Branch at', pos)}
        alwaysVisible
      />
      <MockCard title="2. Confirmed action" />
      <BranchInsertionPoint
        position={1}
        onBranch={(pos) => console.log('Branch at', pos)}
        alwaysVisible
        disabled
      />
      <MockCard title="3. Processing..." />
      <BranchInsertionPoint
        position={2}
        onBranch={(pos) => console.log('Branch at', pos)}
        alwaysVisible
        disabled
      />
      <MockCard title="4. Not yet executed" />
    </div>
  ),
};
