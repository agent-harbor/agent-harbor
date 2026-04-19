/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for PlanCard.
 *
 * These stories render PlanCard directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the agent plan/todo card.
 *
 * States covered:
 * - All pending (fresh plan)
 * - Mixed status (in progress)
 * - All completed
 * - With high priority items
 * - Plan update (isUpdate flag)
 * - Dimmed state
 * - Empty state
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { PlanCard, type PlanEntry } from './PlanCard';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/Cards/PlanCard',
  component: PlanCard,

  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4 bg-surface-page">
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
} satisfies Meta<typeof PlanCard>;

type Story = StoryObj<typeof PlanCard>;

// =============================================================================
// Stories
// =============================================================================

/**
 * All pending plan.
 * Fresh plan with no items started yet.
 */
export const AllPending: Story = {
  args: {
    entries: [
      { content: 'Analyze the codebase structure', status: 'pending' },
      { content: 'Identify components that need refactoring', status: 'pending' },
      { content: 'Create a migration plan', status: 'pending' },
      { content: 'Implement the changes', status: 'pending' },
      { content: 'Run tests and verify functionality', status: 'pending' },
    ] satisfies PlanEntry[],
    timestamp: '10:23:15',
  },
};

/**
 * Plan in progress.
 * Mixed status with one item currently active.
 */
export const InProgress: Story = {
  args: {
    entries: [
      { content: 'Analyze the codebase structure', status: 'completed' },
      { content: 'Identify components that need refactoring', status: 'completed' },
      { content: 'Create a migration plan', status: 'in_progress' },
      { content: 'Implement the changes', status: 'pending' },
      { content: 'Run tests and verify functionality', status: 'pending' },
    ] satisfies PlanEntry[],
    timestamp: '10:24:30',
  },
};

/**
 * All completed.
 * Plan fully executed with 100% progress.
 */
export const AllCompleted: Story = {
  args: {
    entries: [
      { content: 'Analyze the codebase structure', status: 'completed' },
      { content: 'Identify components that need refactoring', status: 'completed' },
      { content: 'Create a migration plan', status: 'completed' },
      { content: 'Implement the changes', status: 'completed' },
      { content: 'Run tests and verify functionality', status: 'completed' },
    ] satisfies PlanEntry[],
    timestamp: '10:25:00',
  },
};

/**
 * With high priority items.
 * Shows priority indicator for critical tasks.
 */
export const WithHighPriority: Story = {
  args: {
    entries: [
      { content: 'Fix critical security vulnerability', status: 'in_progress', priority: 'high' },
      { content: 'Update authentication flow', status: 'pending', priority: 'high' },
      { content: 'Add input validation', status: 'pending', priority: 'medium' },
      { content: 'Improve error messages', status: 'pending', priority: 'low' },
      { content: 'Update documentation', status: 'pending', priority: 'low' },
    ] satisfies PlanEntry[],
    timestamp: '10:26:00',
  },
};

/**
 * Mixed priorities and statuses.
 * Comprehensive example with all combinations.
 */
export const MixedPrioritiesAndStatuses: Story = {
  args: {
    entries: [
      { content: 'Set up project structure', status: 'completed', priority: 'high' },
      { content: 'Implement core functionality', status: 'completed', priority: 'high' },
      { content: 'Add error handling', status: 'in_progress', priority: 'medium' },
      { content: 'Write unit tests', status: 'pending', priority: 'high' },
      { content: 'Optimize performance', status: 'pending', priority: 'medium' },
      { content: 'Add logging', status: 'pending', priority: 'low' },
    ] satisfies PlanEntry[],
    timestamp: '10:27:00',
  },
};

/**
 * Plan update.
 * Shows update badge indicating plan was modified.
 */
export const PlanUpdate: Story = {
  args: {
    entries: [
      { content: 'Original task 1', status: 'completed' },
      { content: 'Original task 2', status: 'completed' },
      { content: 'New task added after review', status: 'in_progress' },
      { content: 'Additional improvement task', status: 'pending' },
      { content: 'Final verification', status: 'pending' },
    ] satisfies PlanEntry[],
    isUpdate: true,
    timestamp: '10:28:00',
  },
};

/**
 * Long plan items.
 * Tests text wrapping with lengthy descriptions.
 */
export const LongItems: Story = {
  args: {
    entries: [
      {
        content:
          'Analyze the entire authentication module including OAuth2, JWT token handling, session management, and CSRF protection mechanisms',
        status: 'completed',
      },
      {
        content:
          'Refactor the database layer to use connection pooling and implement proper transaction handling with rollback support',
        status: 'in_progress',
      },
      {
        content:
          'Create comprehensive integration tests covering all API endpoints including edge cases and error scenarios',
        status: 'pending',
      },
    ] satisfies PlanEntry[],
    timestamp: '10:29:00',
  },
};

/**
 * Single item plan.
 * Minimal plan with just one task.
 */
export const SingleItem: Story = {
  args: {
    entries: [
      { content: 'Quick fix for typo in documentation', status: 'in_progress' },
    ] satisfies PlanEntry[],
    timestamp: '10:30:00',
  },
};

/**
 * Large plan.
 * Many items testing scrolling/overflow behavior.
 */
export const LargePlan: Story = {
  args: {
    entries: Array.from(
      { length: 12 },
      (_, i) =>
        ({
          content: `Task ${i + 1}: ${['Analyze', 'Design', 'Implement', 'Test', 'Review', 'Document'][i % 6]} ${['component', 'service', 'module', 'feature'][i % 4]}`,
          status: i < 4 ? 'completed' : i === 4 ? 'in_progress' : 'pending',
          priority: i < 2 ? 'high' : i < 6 ? 'medium' : 'low',
        }) satisfies PlanEntry,
    ),
    timestamp: '10:31:00',
  },
};

/**
 * Dimmed plan card.
 * Reduced opacity for events after fork point.
 */
export const Dimmed: Story = {
  args: {
    entries: [
      { content: 'Old task from previous branch', status: 'completed' },
      { content: 'Another completed task', status: 'completed' },
    ] satisfies PlanEntry[],
    timestamp: '10:00:00',
    isDimmed: true,
  },
};

/**
 * Empty state.
 * No plan items (edge case).
 */
export const Empty: Story = {
  args: {
    entries: [],
    timestamp: '10:32:00',
  },
};
