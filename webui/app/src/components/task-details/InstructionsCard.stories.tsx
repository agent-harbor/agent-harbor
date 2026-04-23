/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for InstructionsCard — the unified task entry component.
 *
 * Stories use realistic mock data: real model names (Claude Opus 4.6, GPT-4o,
 * Gemini 2.5 Pro, etc.), real repository names, and arena mode options.
 *
 * Covers all visual states across both task-feed and task-details contexts:
 * - Session context: idle, text, processing, fork, context levels, model selector
 * - Task-feed context: repo/branch/model selectors, save status, validation
 * - Combinations and edge cases
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { InstructionsCard } from './InstructionsCard';
import {
  mockAvailableModels,
  mockAvailableRepositories,
  mockAvailableBranches,
} from '../../stories/fixtures/task-details';

// Shorthand references to mock repos
const REPO_AGENT_HARBOR = mockAvailableRepositories[0]!;
const REPO_PLATFORM = mockAvailableRepositories[1]!;

const noop = () => {};
const log = (...args: unknown[]) => console.log(...args);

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
  args: {
    // Default API data — available in all stories. Individual stories override selections.
    availableModels: mockAvailableModels,
    availableRepositories: mockAvailableRepositories,
    availableBranches: mockAvailableBranches,
  },
  parameters: { layout: 'centered' },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof InstructionsCard>;

type Story = StoryObj<typeof InstructionsCard>;

// =============================================================================
// Session context (task-details) — no repo/branch, model selector visible
// =============================================================================

/** Session idle — empty input with model selector. */
export const SessionIdle: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: s => log('Models:', s),
    contextUsagePercent: 42,
    placeholder: 'Send follow-up instructions...',
  },
};

/** Session with text — GO button active. */
export const SessionWithText: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: s => log('Models:', s),
    contextUsagePercent: 42,
    initialText: 'Please refactor the authentication module to use JWT tokens.',
  },
};

/** Session processing — STOP button. */
export const SessionProcessing: Story = {
  args: {
    onSubmit: noop,
    onStop: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: s => log('Models:', s),
    isProcessing: true,
    contextUsagePercent: 45,
    placeholder: 'Send follow-up instructions...',
  },
};

/** Fork mode — yellow accent. */
export const ForkMode: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Sonnet 4.6', instances: 1 }],
    onAgentSelectionsChange: s => log('Models:', s),
    isForkMode: true,
    contextUsagePercent: 42,
    placeholder: 'Enter instructions to fork from this point...',
  },
};

// =============================================================================
// Context usage levels
// =============================================================================

/** Low context (cyan). */
export const ContextLow: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    contextUsagePercent: 25,
  },
};

/** Medium context (yellow). */
export const ContextMedium: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    contextUsagePercent: 78,
  },
};

/** High context (red). */
export const ContextHigh: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    contextUsagePercent: 95,
    placeholder: 'Send follow-up instructions...',
  },
};

// =============================================================================
// Task-feed context — full controls
// =============================================================================

/** Task feed — all selectors, empty prompt. */
export const TaskFeedEmpty: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'main',
    onRepositoryChange: r => log('Repo:', r),
    onBranchChange: b => log('Branch:', b),
    agentSelections: [],
    onAgentSelectionsChange: s => log('Models:', s),
    placeholder: 'Describe what you want the agent to do...',
  },
};

/** Task feed ready — text + model selected, GO active. */
export const TaskFeedReady: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'feature/oauth2-pkce',
    onRepositoryChange: r => log('Repo:', r),
    onBranchChange: b => log('Branch:', b),
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: s => log('Models:', s),
    initialText: 'Implement OAuth2 with PKCE flow and refresh token rotation',
    saveStatus: 'saved',
  },
};

/** Task feed — multiple models. */
export const TaskFeedMultiModel: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_PLATFORM,
    selectedBranch: 'develop',
    onRepositoryChange: r => log('Repo:', r),
    onBranchChange: b => log('Branch:', b),
    agentSelections: [
      { model: 'Claude Opus 4.6', instances: 2 },
      { model: 'GPT-4o', instances: 1 },
    ],
    onAgentSelectionsChange: s => log('Models:', s),
    initialText: 'Run benchmark across multiple models',
    saveStatus: 'saved',
  },
};

/** Task feed — arena mode selected. */
export const TaskFeedArenaMode: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'main',
    onRepositoryChange: r => log('Repo:', r),
    onBranchChange: b => log('Branch:', b),
    agentSelections: [{ model: '⚔ Arena: Balanced', instances: 1 }],
    onAgentSelectionsChange: s => log('Models:', s),
    initialText: 'Add rate limiting middleware for API endpoints',
    saveStatus: 'saved',
  },
};

// =============================================================================
// Save status states
// =============================================================================

/** Auto-save: unsaved. */
export const SaveUnsaved: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'develop',
    onRepositoryChange: noop,
    onBranchChange: noop,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'unsaved',
  },
};

/** Auto-save: saving. */
export const SaveSaving: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'develop',
    onRepositoryChange: noop,
    onBranchChange: noop,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'saving',
  },
};

/** Auto-save: saved. */
export const SaveSaved: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'main',
    onRepositoryChange: noop,
    onBranchChange: noop,
    agentSelections: [{ model: 'Claude Sonnet 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'saved',
  },
};

/** Auto-save: error. */
export const SaveError: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'develop',
    onRepositoryChange: noop,
    onBranchChange: noop,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'error',
  },
};

// =============================================================================
// Validation errors
// =============================================================================

/** Validation errors. */
export const WithValidationErrors: Story = {
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    validationErrors: ['Repository is required', 'Select at least one model'],
  },
};

// =============================================================================
// Draft management
// =============================================================================

/** With remove button (draft mode). */
export const WithRemoveButton: Story = {
  args: {
    onSubmit: noop,
    onRemove: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'main',
    onRepositoryChange: noop,
    onBranchChange: noop,
    agentSelections: [{ model: 'Claude Sonnet 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    initialText: 'Draft task in progress...',
    saveStatus: 'saved',
  },
};

// =============================================================================
// Submission states
// =============================================================================

/** Submitting. */
export const Submitting: Story = {
  args: { onSubmit: noop, submissionState: 'submitting', contextUsagePercent: 42 },
};

/** Unconfirmed. */
export const Unconfirmed: Story = {
  args: { onSubmit: noop, submissionState: 'unconfirmed', contextUsagePercent: 42 },
};

/** Confirmed. */
export const Confirmed: Story = {
  args: { onSubmit: noop, submissionState: 'confirmed', contextUsagePercent: 42 },
};

// =============================================================================
// Disabled
// =============================================================================

/** Disabled. */
export const Disabled: Story = {
  args: {
    onSubmit: noop,
    disabled: true,
    initialText: 'This input is disabled.',
    contextUsagePercent: 42,
  },
};

// =============================================================================
// Long text
// =============================================================================

/** Long text. */
export const LongText: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    contextUsagePercent: 55,
    initialText: `Please make the following changes:

1. Refactor the authentication module to use JWT tokens
2. Add proper error handling to all API endpoints
3. Implement rate limiting for sensitive operations
4. Update the database schema to support soft deletes
5. Add comprehensive logging for debugging

Include unit tests for all new functionality.`,
  },
};

// =============================================================================
// Full-featured combinations
// =============================================================================

/** Full task-feed card. */
export const FullFeaturedTaskFeed: Story = {
  args: {
    onSubmit: noop,
    onRemove: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'feature/oauth2-pkce',
    onRepositoryChange: noop,
    onBranchChange: noop,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    initialText: 'Implement OAuth2 authentication with PKCE flow',
    saveStatus: 'saved',
  },
};

/** Full session card. */
export const FullFeaturedSession: Story = {
  args: {
    onSubmit: noop,
    onStop: noop,
    showModelSelector: true,
    agentSelections: [{ model: 'Claude Opus 4.6', instances: 1 }],
    onAgentSelectionsChange: noop,
    contextUsagePercent: 52,
    initialText: 'Continue with the current implementation plan.',
  },
};

/** New task page variant. */
export const NewTaskPage: Story = {
  decorators: [
    (Story: () => any) => (
      <div class="w-[700px] p-8 bg-surface-page min-h-[300px] font-mono">
        <div class="text-center mb-6">
          <h2 class="text-lg font-semibold text-heading mb-1">New Task</h2>
          <p class="text-xs text-secondary">Describe what you want the agent to do.</p>
        </div>
        <Story />
      </div>
    ),
  ],
  args: {
    onSubmit: noop,
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: REPO_AGENT_HARBOR,
    selectedBranch: 'main',
    onRepositoryChange: noop,
    onBranchChange: noop,
    agentSelections: [],
    onAgentSelectionsChange: noop,
    placeholder: 'Describe your task...',
  },
};
