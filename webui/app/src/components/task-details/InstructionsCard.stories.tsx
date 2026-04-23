/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for InstructionsCard.
 *
 * Covers all visual states:
 * - Idle, focused, with text
 * - Submission states (submitting, unconfirmed, confirmed)
 * - Processing (agent running, STOP button)
 * - Fork mode (yellow accent)
 * - Context usage levels (low, medium, high)
 * - With model selector (ModelsDropdown)
 * - With workspace/branch controls (task-feed variant)
 * - Full-featured combinations
 * - Disabled state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { InstructionsCard } from './InstructionsCard';

export default {
  title: 'Task Details/InstructionsCard',
  component: InstructionsCard,
  decorators: [
    (Story: () => any) => (
      <div class="w-[640px] p-6 bg-surface-page min-h-[200px]">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'centered' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof InstructionsCard>;

type Story = StoryObj<typeof InstructionsCard>;

// =============================================================================
// Base states
// =============================================================================

/** Idle — empty input ready for instructions (task-details context). */
export const Idle: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    contextUsagePercent: 42,
  },
};

/** With initial text — pre-filled for editing. */
export const WithInitialText: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    initialText: 'Please refactor the authentication module to use JWT tokens.',
    contextUsagePercent: 42,
  },
};

/** Long text — tests textarea expansion. */
export const LongInitialText: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    initialText: `Please make the following changes:

1. Refactor the authentication module to use JWT tokens
2. Add proper error handling to all API endpoints
3. Implement rate limiting for sensitive operations
4. Update the database schema to support soft deletes
5. Add comprehensive logging for debugging

Include unit tests for all new functionality.`,
    contextUsagePercent: 55,
  },
};

/** Custom placeholder. */
export const WithCustomPlaceholder: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    placeholder: 'Describe what you want the agent to do...',
  },
};

// =============================================================================
// Submission states
// =============================================================================

/** Submitting — spinner and disabled input. */
export const Submitting: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    submissionState: 'submitting',
    contextUsagePercent: 42,
  },
};

/** Unconfirmed — optimistic UI waiting for server. */
export const Unconfirmed: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    submissionState: 'unconfirmed',
    contextUsagePercent: 42,
  },
};

/** Confirmed — brief success indicator. */
export const Confirmed: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    submissionState: 'confirmed',
    contextUsagePercent: 42,
  },
};

// =============================================================================
// Processing state
// =============================================================================

/** Processing — STOP button visible, agent is running. */
export const Processing: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop'),
    onOptionsClick: () => console.log('Options'),
    isProcessing: true,
    contextUsagePercent: 45,
  },
};

/** Processing with high context. */
export const ProcessingHighContext: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop'),
    isProcessing: true,
    contextUsagePercent: 92,
  },
};

// =============================================================================
// Fork mode
// =============================================================================

/** Fork mode — yellow accent, positioned at fork point. */
export const ForkMode: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    isForkMode: true,
    placeholder: 'Enter instructions to fork from this point...',
    contextUsagePercent: 42,
  },
};

/** Fork mode with context. */
export const ForkModeWithContext: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    isForkMode: true,
    contextUsagePercent: 78,
  },
};

// =============================================================================
// Context usage levels
// =============================================================================

/** Low context usage — cyan indicator. */
export const ContextUsageLow: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    contextUsagePercent: 25,
  },
};

/** Medium context usage — yellow indicator. */
export const ContextUsageMedium: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    contextUsagePercent: 78,
  },
};

/** High context usage — red indicator. */
export const ContextUsageHigh: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    contextUsagePercent: 95,
  },
};

// =============================================================================
// Model selector
// =============================================================================

/** With model selector — ModelsDropdown inline in action bar. */
export const WithModelSelector: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    showModelSelector: true,
    contextUsagePercent: 42,
  },
};

/** Model selector + initial text. */
export const ModelSelectorWithText: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    showModelSelector: true,
    initialText: 'Add unit tests for the authentication module.',
    contextUsagePercent: 55,
  },
};

// =============================================================================
// Workspace controls (task-feed / new-task variant)
// =============================================================================

/** With workspace controls — repo + branch selectors visible. */
export const WithWorkspaceControls: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    showWorkspaceControls: true,
    workspaceName: 'agent-harbor-core',
    branchName: 'feature/oauth2',
    onWorkspaceClick: () => console.log('Workspace clicked'),
    onBranchClick: () => console.log('Branch clicked'),
    contextUsagePercent: 42,
  },
};

/** Full task-feed variant — workspace + models + context. */
export const TaskFeedVariant: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    showWorkspaceControls: true,
    showModelSelector: true,
    workspaceName: 'agent-harbor-core',
    branchName: 'main',
    onWorkspaceClick: () => console.log('Workspace clicked'),
    onBranchClick: () => console.log('Branch clicked'),
    contextUsagePercent: 0,
    placeholder: 'Describe what you want the agent to do...',
  },
};

/** Task-feed with text entered — GO button active. */
export const TaskFeedWithText: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onOptionsClick: () => console.log('Options'),
    showWorkspaceControls: true,
    showModelSelector: true,
    workspaceName: 'agent-harbor-webui',
    branchName: 'develop',
    onWorkspaceClick: () => console.log('Workspace clicked'),
    onBranchClick: () => console.log('Branch clicked'),
    initialText: 'Implement OAuth2 with refresh token rotation',
  },
};

// =============================================================================
// Disabled
// =============================================================================

/** Disabled state. */
export const Disabled: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    disabled: true,
    initialText: 'This input is currently disabled.',
    contextUsagePercent: 42,
  },
};

// =============================================================================
// Full-featured combinations
// =============================================================================

/** Session context — model selector + context + processing. */
export const SessionProcessing: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop'),
    onOptionsClick: () => console.log('Options'),
    showModelSelector: true,
    isProcessing: true,
    contextUsagePercent: 67,
    placeholder: 'Send follow-up instructions...',
  },
};

/** Full-featured session card. */
export const FullFeatured: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop'),
    onOptionsClick: () => console.log('Options'),
    showModelSelector: true,
    contextUsagePercent: 52,
    initialText: 'Continue with the current implementation plan.',
  },
};
