/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for DraftTaskCardView.
 *
 * These stories render DraftTaskCardView directly with hardcoded props,
 * requiring NO context providers or decorators. Each story exercises a
 * specific visual state of the draft task card.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { DraftTaskCardView } from '@agent-harbor/webui-shared/components/task-feed/draft/DraftTaskCardView';
import type { DraftCardViewProps } from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import { truncateDraftPrompt } from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import type { SaveStatusType } from '@agent-harbor/webui-shared/components/task-feed/draft/SaveStatus';
import {
  mockAvailableRepositories,
  mockAvailableBranches,
  mockAvailableModels,
} from '../../../stories/fixtures/task-details';

// =============================================================================
// Helper to build view props from a minimal description
// =============================================================================

/**
 * Creates a complete DraftCardViewProps object from partial overrides.
 *
 * The View component (DraftTaskCardView) receives the saveStatus enum and passes
 * it to the SaveStatus component, which handles the mapping to colors/text/icons.
 */
const createViewProps = (overrides?: Partial<DraftCardViewProps>): DraftCardViewProps => {
  const draftId = overrides?.draftId ?? 'draft-story-1';
  const prompt = overrides?.prompt ?? '';
  const saveStatus: SaveStatusType = overrides?.saveStatus ?? 'saved';
  const agentSelections = overrides?.agentSelections ?? [];
  const totalInstances = agentSelections.reduce((sum, sel) => sum + sel.instances, 0);
  const canSubmit = overrides?.canSubmit ?? false;
  const isSubmitting = overrides?.isSubmitting ?? false;

  return {
    draftId,
    prompt,
    truncatedPrompt: overrides?.truncatedPrompt ?? truncateDraftPrompt(prompt),
    isPromptEmpty: overrides?.isPromptEmpty ?? prompt.trim().length === 0,
    promptPlaceholder: overrides?.promptPlaceholder ?? 'Describe what you want the agent to do...',
    saveStatus,
    agentSelections,
    hasAgentsSelected: overrides?.hasAgentsSelected ?? totalInstances > 0,
    totalAgentInstances: overrides?.totalAgentInstances ?? totalInstances,
    agentSummary:
      overrides?.agentSummary ??
      (totalInstances > 0 ? `${totalInstances} instances` : 'No agents selected'),
    availableRepositories: overrides?.availableRepositories ?? mockAvailableRepositories,
    availableBranches: overrides?.availableBranches ?? mockAvailableBranches,
    availableModels: overrides?.availableModels ?? mockAvailableModels,
    selectedRepository: overrides?.selectedRepository ?? null,
    selectedBranch: overrides?.selectedBranch ?? '',
    canSubmit,
    isSubmitting,
    submitButtonText: overrides?.submitButtonText ?? (isSubmitting ? '...' : 'Go'),
    isSelected: overrides?.isSelected ?? false,
    validationErrors: overrides?.validationErrors ?? [],
    onPromptInput: overrides?.onPromptInput ?? (() => {}),
    onPromptKeyDown: overrides?.onPromptKeyDown ?? (() => {}),
    onPromptFocus: overrides?.onPromptFocus ?? (() => {}),
    registerPromptTextarea: overrides?.registerPromptTextarea ?? (() => {}),
    onRepositoryChange: overrides?.onRepositoryChange ?? (() => {}),
    onBranchChange: overrides?.onBranchChange ?? (() => {}),
    onAgentSelectionsChange: overrides?.onAgentSelectionsChange ?? (() => {}),
    onSubmit: overrides?.onSubmit ?? (() => {}),
    onRemove: overrides?.onRemove ?? (() => {}),
    launchExtras: overrides?.launchExtras ?? [],
    onApplyLaunchOptions: overrides?.onApplyLaunchOptions ?? (() => {}),
    specSuggestions: overrides?.specSuggestions ?? {
      items: [],
      status: 'idle' as const,
      error: '',
      hasManualOverrides: false,
      isPanelVisible: false,
      isCollapsed: true,
      selectedCount: 0,
      totalCount: 0,
      onToggleCollapse: () => {},
      onCycleFileState: () => {},
      onClearOverrides: () => {},
    },
  };
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/DraftTaskCard',
  component: DraftTaskCardView,
  decorators: [
    (Story: () => any) => (
      <div class="w-[600px] p-4">
        <Story />
      </div>
    ),
  ],
  parameters: {
    layout: 'centered',
  },
} satisfies Meta<typeof DraftTaskCardView>;

type Story = StoryObj<typeof DraftTaskCardView>;

// =============================================================================
// Stories (10 variants)
// =============================================================================

/**
 * Empty draft with no prompt and no agents selected.
 * The initial state when a new draft is created.
 */
export const EmptyDraft: Story = {
  args: createViewProps({
    prompt: '',
    agentSelections: [],
    selectedRepository: null,
    selectedBranch: '',
    canSubmit: false,
    saveStatus: 'saved',
  }),
};

/**
 * Draft with a prompt typed but no agents selected yet.
 * Go button should remain disabled.
 */
export const DraftWithPromptOnly: Story = {
  args: createViewProps({
    prompt: 'Implement OAuth2 authentication with refresh token rotation',
    agentSelections: [],
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-webui',
      url: 'https://github.com/example/agent-harbor-webui.git',
    },
    selectedBranch: 'main',
    canSubmit: false,
    saveStatus: 'saved',
  }),
};

/**
 * Draft with prompt and agents selected.
 * Go button should be enabled (canSubmit = true).
 */
export const DraftWithPromptAndAgents: Story = {
  args: createViewProps({
    prompt: 'Add unit tests for the authentication module',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-webui',
      url: 'https://github.com/example/agent-harbor-webui.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

/**
 * Draft in edit mode -- prompt textarea is focused and has content.
 * Simulates a user actively editing a draft.
 */
export const DraftInEditMode: Story = {
  args: createViewProps({
    prompt: 'Refactor database queries for better performance',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: '2',
      name: 'agent-harbor-core',
      url: 'https://github.com/example/agent-harbor-core.git',
    },
    selectedBranch: 'develop',
    canSubmit: true,
    saveStatus: 'unsaved',
  }),
};

/**
 * Draft with validation errors -- empty prompt and no agents.
 * Go button is disabled due to missing required fields.
 */
export const DraftWithValidationErrors: Story = {
  args: createViewProps({
    prompt: '',
    agentSelections: [],
    selectedRepository: null,
    selectedBranch: '',
    canSubmit: false,
    saveStatus: 'saved',
    validationErrors: ['Prompt is required', 'Select at least one model', 'Select a repository'],
  }),
};

/**
 * Draft that is currently saving.
 * Shows the "Saving..." status indicator.
 */
export const DraftSaving: Story = {
  args: createViewProps({
    prompt: 'Deploy the application to staging environment',
    agentSelections: [{ model: 'GPT-4', instances: 1 }],
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-webui',
      url: 'https://github.com/example/agent-harbor-webui.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    saveStatus: 'saving',
  }),
};

/**
 * Draft that has been saved successfully.
 * Shows the "Saved" status indicator with green checkmark.
 */
export const DraftSaved: Story = {
  args: createViewProps({
    prompt: 'Fix TypeScript compilation errors in the auth module',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 2 }],
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-webui',
      url: 'https://github.com/example/agent-harbor-webui.git',
    },
    selectedBranch: 'feature/auth-fix',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

/**
 * Draft with a very long prompt that would be truncated in display contexts.
 * Tests textarea handling of long content.
 */
export const DraftWithLongPrompt: Story = {
  args: createViewProps({
    prompt:
      'Implement a comprehensive authentication system with OAuth2, JWT tokens, refresh token rotation, rate limiting, brute force protection, and integration with multiple identity providers including Google, GitHub, and Microsoft. Also add audit logging for all authentication events and implement a session management dashboard.',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: '1',
      name: 'agent-harbor-webui',
      url: 'https://github.com/example/agent-harbor-webui.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

/**
 * Draft that is keyboard-focused/selected.
 * Shows the blue selection border (isSelected = true).
 */
export const DraftFocused: Story = {
  args: createViewProps({
    prompt: 'Update documentation for API endpoints',
    agentSelections: [{ model: 'Claude 3 Haiku', instances: 1 }],
    selectedRepository: {
      id: '3',
      name: 'agent-harbor-cli',
      url: 'https://github.com/example/agent-harbor-cli.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    isSelected: true,
    saveStatus: 'saved',
  }),
};

/**
 * Draft with multiple agents selected at different instance counts.
 * Demonstrates the multi-agent selection feature.
 */
export const DraftWithMultipleAgents: Story = {
  args: createViewProps({
    prompt: 'Architect new microservice for user management',
    agentSelections: [
      { model: 'Claude 3.5 Sonnet', instances: 2 },
      { model: 'GPT-4', instances: 1 },
      { model: 'Claude 3 Haiku', instances: 3 },
    ],
    selectedRepository: {
      id: '2',
      name: 'agent-harbor-core',
      url: 'https://github.com/example/agent-harbor-core.git',
    },
    selectedBranch: 'feature/user-service',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};
