/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for InstructionsCard — the unified task entry component.
 *
 * Covers all visual states across both task-feed and task-details contexts:
 * - Session context (simple): idle, text, processing, fork, context levels
 * - Task-feed context (full): repo/branch/model selectors, arena mode,
 *   save status, validation errors, spec suggestions
 * - Combinations and edge cases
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
// Session context (task-details) — minimal controls
// =============================================================================

/** Session idle — empty input ready for follow-up instructions. */
export const SessionIdle: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    contextUsagePercent: 42,
    placeholder: 'Send follow-up instructions...',
  },
};

/** Session with text entered — GO button active. */
export const SessionWithText: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    contextUsagePercent: 42,
    initialText: 'Please refactor the authentication module to use JWT tokens.',
  },
};

/** Session processing — STOP button visible. */
export const SessionProcessing: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop'),
    isProcessing: true,
    contextUsagePercent: 45,
    placeholder: 'Send follow-up instructions...',
  },
};

/** Session with model selector visible. */
export const SessionWithModels: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    showModelSelector: true,
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    onAgentSelectionsChange: s => console.log('Models:', s),
    contextUsagePercent: 42,
  },
};

/** Fork mode — yellow accent, positioned at fork point. */
export const ForkMode: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    isForkMode: true,
    contextUsagePercent: 42,
    placeholder: 'Enter instructions to fork from this point...',
  },
};

// =============================================================================
// Context usage levels
// =============================================================================

/** Low context (cyan indicator). */
export const ContextLow: Story = {
  args: { onSubmit: () => {}, contextUsagePercent: 25 },
};

/** Medium context (yellow indicator). */
export const ContextMedium: Story = {
  args: { onSubmit: () => {}, contextUsagePercent: 78 },
};

/** High context (red indicator). */
export const ContextHigh: Story = {
  args: { onSubmit: () => {}, contextUsagePercent: 95 },
};

// =============================================================================
// Task-feed context — full controls
// =============================================================================

/** Task feed — all selectors visible, empty prompt. */
export const TaskFeedEmpty: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-core',
      url: 'https://github.com/example/agent-harbor-core.git',
    },
    selectedBranch: 'main',
    onRepositoryChange: r => console.log('Repo:', r),
    onBranchChange: b => console.log('Branch:', b),
    agentSelections: [],
    onAgentSelectionsChange: s => console.log('Models:', s),
    placeholder: 'Describe what you want the agent to do...',
  },
};

/** Task feed with text and model selected — GO button active. */
export const TaskFeedReady: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-webui',
      url: 'https://github.com/example/agent-harbor-webui.git',
    },
    selectedBranch: 'develop',
    onRepositoryChange: r => console.log('Repo:', r),
    onBranchChange: b => console.log('Branch:', b),
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    onAgentSelectionsChange: s => console.log('Models:', s),
    initialText: 'Implement OAuth2 with refresh token rotation',
    saveStatus: 'saved',
  },
};

/** Task feed with multiple models selected. */
export const TaskFeedMultiModel: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: {
      id: '2',
      name: 'agent-harbor-core',
      url: 'https://github.com/example/agent-harbor-core.git',
    },
    selectedBranch: 'main',
    onRepositoryChange: r => console.log('Repo:', r),
    onBranchChange: b => console.log('Branch:', b),
    agentSelections: [
      { model: 'Claude 3.5 Sonnet', instances: 2 },
      { model: 'GPT-4', instances: 1 },
    ],
    onAgentSelectionsChange: s => console.log('Models:', s),
    initialText: 'Run benchmark across multiple models',
    saveStatus: 'saved',
  },
};

// =============================================================================
// Save status states
// =============================================================================

/** Auto-save: unsaved. */
export const SaveUnsaved: Story = {
  args: {
    onSubmit: () => {},
    showWorkspaceControls: true,
    showModelSelector: true,
    initialText: 'Work in progress...',
    saveStatus: 'unsaved',
  },
};

/** Auto-save: saving. */
export const SaveSaving: Story = {
  args: {
    onSubmit: () => {},
    showWorkspaceControls: true,
    showModelSelector: true,
    initialText: 'Work in progress...',
    saveStatus: 'saving',
  },
};

/** Auto-save: saved. */
export const SaveSaved: Story = {
  args: {
    onSubmit: () => {},
    showWorkspaceControls: true,
    showModelSelector: true,
    initialText: 'Work in progress...',
    saveStatus: 'saved',
  },
};

/** Auto-save: error. */
export const SaveError: Story = {
  args: {
    onSubmit: () => {},
    showWorkspaceControls: true,
    showModelSelector: true,
    initialText: 'Work in progress...',
    saveStatus: 'error',
  },
};

// =============================================================================
// Validation errors
// =============================================================================

/** Validation errors shown. */
export const WithValidationErrors: Story = {
  args: {
    onSubmit: () => {},
    showWorkspaceControls: true,
    showModelSelector: true,
    initialText: '',
    validationErrors: ['Repository is required', 'Select at least one model'],
  },
};

// =============================================================================
// Draft management
// =============================================================================

/** With remove button (draft card mode). */
export const WithRemoveButton: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onRemove: () => console.log('Remove'),
    showWorkspaceControls: true,
    showModelSelector: true,
    initialText: 'Draft task in progress...',
    saveStatus: 'saved',
  },
};

// =============================================================================
// Submission states
// =============================================================================

/** Submitting — spinner and disabled. */
export const Submitting: Story = {
  args: {
    onSubmit: () => {},
    submissionState: 'submitting',
    contextUsagePercent: 42,
  },
};

/** Unconfirmed — waiting for server. */
export const Unconfirmed: Story = {
  args: {
    onSubmit: () => {},
    submissionState: 'unconfirmed',
    contextUsagePercent: 42,
  },
};

/** Confirmed — brief success. */
export const Confirmed: Story = {
  args: {
    onSubmit: () => {},
    submissionState: 'confirmed',
    contextUsagePercent: 42,
  },
};

// =============================================================================
// Disabled
// =============================================================================

/** Disabled state. */
export const Disabled: Story = {
  args: {
    onSubmit: () => {},
    disabled: true,
    initialText: 'This input is disabled.',
    contextUsagePercent: 42,
  },
};

// =============================================================================
// Long text
// =============================================================================

/** Long text — tests textarea expansion. */
export const LongText: Story = {
  args: {
    onSubmit: () => {},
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

/** Full task-feed card with all features. */
export const FullFeaturedTaskFeed: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onRemove: () => console.log('Remove'),
    showWorkspaceControls: true,
    showModelSelector: true,
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-webui',
      url: 'https://github.com/example/agent-harbor-webui.git',
    },
    selectedBranch: 'feature/auth',
    onRepositoryChange: r => console.log('Repo:', r),
    onBranchChange: b => console.log('Branch:', b),
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    onAgentSelectionsChange: s => console.log('Models:', s),
    initialText: 'Implement OAuth2 authentication with PKCE flow',
    saveStatus: 'saved',
  },
};

/** Full session card with context and model. */
export const FullFeaturedSession: Story = {
  args: {
    onSubmit: text => console.log('Submit:', text),
    onStop: () => console.log('Stop'),
    showModelSelector: true,
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    onAgentSelectionsChange: s => console.log('Models:', s),
    contextUsagePercent: 52,
    initialText: 'Continue with the current implementation plan.',
  },
};
