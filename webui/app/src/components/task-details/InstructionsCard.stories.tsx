/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for InstructionsCard.
 *
 * These stories render InstructionsCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the user input card.
 *
 * States covered:
 * - Idle (default)
 * - With initial text
 * - Fork mode (at fork point)
 * - Submitting state
 * - Unconfirmed state (optimistic)
 * - Confirmed state
 * - Processing (agent running)
 * - With context usage
 * - Disabled state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { InstructionsCard } from './InstructionsCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/InstructionsCard',
  component: InstructionsCard,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page min-h-[200px]">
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
} satisfies Meta<typeof InstructionsCard>;

type Story = StoryObj<typeof InstructionsCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Idle state (default).
 * Empty input ready for user instructions.
 */
export const Idle: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onModelsClick: () => console.log('Models clicked'),
    onOptionsClick: () => console.log('Options clicked'),
    submissionState: 'idle',
  },
};

/**
 * With placeholder text.
 * Custom placeholder message.
 */
export const WithCustomPlaceholder: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    placeholder: 'Describe what you want the agent to do...',
    submissionState: 'idle',
  },
};

/**
 * With initial text.
 * Pre-filled input for editing.
 */
export const WithInitialText: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    initialText: 'Please refactor the authentication module to use JWT tokens.',
    submissionState: 'idle',
  },
};

/**
 * Fork mode.
 * Positioned at a fork point with yellow styling.
 */
export const ForkMode: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    isForkMode: true,
    submissionState: 'idle',
    placeholder: 'Enter new instructions to fork from this point...',
  },
};

/**
 * Submitting state.
 * Shows spinner and "Sending..." label.
 */
export const Submitting: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    submissionState: 'submitting',
  },
};

/**
 * Unconfirmed state.
 * Optimistic UI waiting for server confirmation.
 */
export const Unconfirmed: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    submissionState: 'unconfirmed',
  },
};

/**
 * Confirmed state.
 * Shows success indicator briefly after confirmation.
 */
export const Confirmed: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    submissionState: 'confirmed',
  },
};

/**
 * Processing (agent running).
 * Shows STOP button instead of GO.
 */
export const Processing: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop clicked'),
    isProcessing: true,
    submissionState: 'idle',
  },
};

/**
 * With context usage - low.
 * Green context indicator (under 70%).
 */
export const ContextUsageLow: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    contextUsagePercent: 35,
    submissionState: 'idle',
  },
};

/**
 * With context usage - medium.
 * Yellow context indicator (70-89%).
 */
export const ContextUsageMedium: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    contextUsagePercent: 78,
    submissionState: 'idle',
  },
};

/**
 * With context usage - high.
 * Red context indicator (90%+).
 */
export const ContextUsageHigh: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    contextUsagePercent: 95,
    submissionState: 'idle',
  },
};

/**
 * Disabled state.
 * Input disabled (e.g., during certain operations).
 */
export const Disabled: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    disabled: true,
    submissionState: 'idle',
    initialText: 'This input is currently disabled.',
  },
};

/**
 * Fork mode with context usage.
 * Combination of fork styling and context indicator.
 */
export const ForkModeWithContext: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    isForkMode: true,
    contextUsagePercent: 62,
    submissionState: 'idle',
  },
};

/**
 * Processing with context.
 * Agent running with visible context usage.
 */
export const ProcessingWithContext: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop clicked'),
    isProcessing: true,
    contextUsagePercent: 45,
    submissionState: 'idle',
  },
};

/**
 * Full featured.
 * All features enabled for comprehensive testing.
 */
export const FullFeatured: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop clicked'),
    onModelsClick: () => console.log('Models clicked'),
    onOptionsClick: () => console.log('Options clicked'),
    contextUsagePercent: 52,
    initialText: 'Continue with the current implementation plan.',
    submissionState: 'idle',
  },
};

/**
 * Long initial text.
 * Tests textarea expansion with long content.
 */
export const LongInitialText: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    initialText: `Please make the following changes to the codebase:

1. Refactor the authentication module to use JWT tokens
2. Add proper error handling to all API endpoints
3. Implement rate limiting for sensitive operations
4. Update the database schema to support soft deletes
5. Add comprehensive logging for debugging purposes

Make sure to include unit tests for all new functionality.`,
    submissionState: 'idle',
  },
};
