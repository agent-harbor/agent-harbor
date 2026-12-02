/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for DraftTaskCardView.
 *
 * Comprehensive visual states for the draft task card, rendered directly
 * with hardcoded props via the createViewProps helper pattern. Each story
 * exercises a distinct visual configuration of the component.
 *
 * Repository URLs below are fixture data: the card only renders the
 * repository `name`, so nothing here is ever fetched or navigated to. The
 * two `agent-harbor` entries name this project's real repository and so
 * track its real location (github.com/agent-harbor); the remaining
 * `blocksense-network/*` URLs name no repository in any org and are left
 * as-is, since an org move cannot invalidate an address that never
 * resolved. The invariant is "a URL points where that repo actually
 * lives" — not "every URL shares one org".
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { DraftTaskCardView } from '@agent-harbor/webui-shared/components/task-feed/draft/DraftTaskCardView';
import type {
  DraftCardViewProps,
  SpecSuggestionsProps,
} from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import { truncateDraftPrompt } from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import type { SaveStatusType } from '@agent-harbor/webui-shared/components/task-feed/draft/SaveStatus';
import { StorybookProviders } from '../../../stories/MockProviders';
import {
  mockAvailableRepositories,
  mockAvailableBranches,
  mockAvailableModels,
} from '../../../stories/fixtures/task-details';

// =============================================================================
// Helper to build view props from a minimal description
// =============================================================================

const defaultSpecSuggestions: SpecSuggestionsProps = {
  items: [],
  status: 'idle',
  error: '',
  hasManualOverrides: false,
  isPanelVisible: false,
  isCollapsed: true,
  selectedCount: 0,
  totalCount: 0,
  onToggleCollapse: () => {},
  onCycleFileState: () => {},
  onClearOverrides: () => {},
};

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
    launchExtensions: overrides?.launchExtensions ?? [],
    onApplyLaunchOptions: overrides?.onApplyLaunchOptions ?? (() => {}),
    specSuggestions: overrides?.specSuggestions ?? defaultSpecSuggestions,
  };
};

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Components/DraftTaskCardView',
  component: DraftTaskCardView,

  decorators: [
    (Story: () => any) => (
      <StorybookProviders>
        <div class="w-[600px] p-4">
          <Story />
        </div>
      </StorybookProviders>
    ),
  ],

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
} satisfies Meta<typeof DraftTaskCardView>;

type Story = StoryObj<typeof DraftTaskCardView>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Fresh new draft with no content, no selections.
 * The initial state when a user clicks "New Task".
 */
export const EmptyDraft: Story = {
  args: createViewProps({
    draftId: 'draft-empty-1',
    prompt: '',
    agentSelections: [],
    selectedRepository: null,
    selectedBranch: '',
    canSubmit: false,
    saveStatus: 'saved',
  }),
};

/**
 * Draft with a task description typed in but no other selections.
 * Go button remains disabled because no agents are selected.
 */
export const WithPrompt: Story = {
  args: createViewProps({
    draftId: 'draft-prompt-1',
    prompt:
      'Refactor the user authentication middleware to support JWT refresh token rotation and add rate limiting per client IP',
    agentSelections: [],
    selectedRepository: null,
    selectedBranch: '',
    canSubmit: false,
    saveStatus: 'saved',
  }),
};

/**
 * Fully configured draft ready to submit: prompt, repository, branch,
 * and a model selected. Go button is enabled.
 */
export const FullyConfigured: Story = {
  args: createViewProps({
    draftId: 'draft-full-1',
    prompt:
      'Add comprehensive integration tests for the payment processing pipeline including Stripe webhook handling',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: 'repo-1',
      name: 'agent-harbor',
      url: 'https://github.com/agent-harbor/agent-harbor.git',
    },
    selectedBranch: 'feature/payment-tests',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

/**
 * Arena mode visual state with two models selected for side-by-side comparison.
 * The arena toggle is internal state, but having 2 models shows the multi-select.
 */
export const ArenaMode: Story = {
  args: createViewProps({
    draftId: 'draft-arena-1',
    prompt: 'Optimize the database query layer to reduce p99 latency below 50ms',
    agentSelections: [
      { model: 'Claude 3.5 Sonnet', instances: 1 },
      { model: 'GPT-4o', instances: 1 },
    ],
    selectedRepository: {
      id: 'repo-2',
      name: 'data-pipeline',
      url: 'https://github.com/blocksense-network/data-pipeline.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

/**
 * Draft in submitting state. The Go button shows a pulsing "..." indicator
 * and is disabled to prevent duplicate submissions.
 */
export const Submitting: Story = {
  args: createViewProps({
    draftId: 'draft-submitting-1',
    prompt: 'Migrate the legacy REST endpoints to GraphQL with proper schema validation',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 2 }],
    selectedRepository: {
      id: 'repo-3',
      name: 'api-gateway',
      url: 'https://github.com/blocksense-network/api-gateway.git',
    },
    selectedBranch: 'develop',
    canSubmit: true,
    isSubmitting: true,
    saveStatus: 'saved',
  }),
};

/**
 * Draft with the Options button visible. The modal itself is triggered by
 * internal state, but this shows the button in context alongside other controls.
 */
export const WithOptionsOpen: Story = {
  args: createViewProps({
    draftId: 'draft-options-1',
    prompt: 'Set up CI/CD pipeline with GitHub Actions for multi-platform builds',
    agentSelections: [{ model: 'Claude 3 Haiku', instances: 1 }],
    selectedRepository: {
      id: 'repo-4',
      name: 'infra-config',
      url: 'https://github.com/blocksense-network/infra-config.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    isSelected: true,
    saveStatus: 'saved',
  }),
};

/**
 * Draft with 3+ models selected showing the multi-select badges.
 * Demonstrates how the model selector handles multiple concurrent selections.
 */
export const MultipleModels: Story = {
  args: createViewProps({
    draftId: 'draft-multi-1',
    prompt: 'Implement end-to-end encryption for the messaging subsystem with key rotation support',
    agentSelections: [
      { model: 'Claude 3.5 Sonnet', instances: 2 },
      { model: 'GPT-4o', instances: 1 },
      { model: 'Claude 3 Haiku', instances: 3 },
      { model: 'Gemini 1.5 Pro', instances: 1 },
    ],
    selectedRepository: {
      id: 'repo-5',
      name: 'secure-messaging',
      url: 'https://github.com/blocksense-network/secure-messaging.git',
    },
    selectedBranch: 'feature/e2e-encryption',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

/**
 * Four variants showing each save status: unsaved, saving, saved, error.
 * Uses the "unsaved" state to show the dot indicator before any save attempt.
 */
export const SaveStatusUnsaved: Story = {
  name: 'Save Status: Unsaved',
  args: createViewProps({
    draftId: 'draft-unsaved-1',
    prompt: 'Write unit tests for the credential encryption module',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: 'repo-6',
      name: 'ah-credentials',
      url: 'https://github.com/blocksense-network/ah-credentials.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    saveStatus: 'unsaved',
  }),
};

export const SaveStatusSaving: Story = {
  name: 'Save Status: Saving',
  args: createViewProps({
    draftId: 'draft-saving-1',
    prompt: 'Add OpenTelemetry tracing to all HTTP handler functions',
    agentSelections: [{ model: 'GPT-4o', instances: 1 }],
    selectedRepository: {
      id: 'repo-7',
      name: 'llm-api-proxy',
      url: 'https://github.com/blocksense-network/llm-api-proxy.git',
    },
    selectedBranch: 'feature/observability',
    canSubmit: true,
    saveStatus: 'saving',
  }),
};

export const SaveStatusSaved: Story = {
  name: 'Save Status: Saved',
  args: createViewProps({
    draftId: 'draft-saved-1',
    prompt: 'Implement WebSocket reconnection logic with exponential backoff',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: 'repo-8',
      name: 'agent-harbor',
      url: 'https://github.com/agent-harbor/agent-harbor.git',
    },
    selectedBranch: 'fix/ws-reconnect',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

export const SaveStatusError: Story = {
  name: 'Save Status: Error',
  args: createViewProps({
    draftId: 'draft-error-1',
    prompt: 'Fix race condition in the session cleanup worker',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: 'repo-9',
      name: 'ah-mux',
      url: 'https://github.com/blocksense-network/ah-mux.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    saveStatus: 'error',
  }),
};

/**
 * A draft whose required fields are missing: the validation errors under
 * the prompt, Go disabled.
 */
export const WithValidationErrors: Story = {
  args: createViewProps({
    draftId: 'draft-invalid-1',
    prompt: '',
    agentSelections: [],
    selectedRepository: null,
    selectedBranch: '',
    canSubmit: false,
    saveStatus: 'saved',
    validationErrors: ['Prompt is required', 'Select at least one model', 'Select a repository'],
  }),
};

/** A long prompt: the text area grows and wraps it. */
export const LongPrompt: Story = {
  args: createViewProps({
    draftId: 'draft-long-1',
    prompt:
      'Implement a comprehensive authentication system with OAuth2, JWT tokens, refresh token rotation, rate limiting, brute force protection, and integration with multiple identity providers including Google, GitHub, and Microsoft. Also add audit logging for all authentication events and implement a session management dashboard.',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    selectedRepository: {
      id: '1',
      name: 'agent-harbor',
      url: 'https://github.com/agent-harbor/agent-harbor.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    saveStatus: 'saved',
  }),
};

/** The keyboard-selected draft in the task feed: its selection border. */
export const Selected: Story = {
  args: createViewProps({
    draftId: 'draft-selected-1',
    prompt: 'Update documentation for API endpoints',
    agentSelections: [{ model: 'Claude 3 Haiku', instances: 1 }],
    selectedRepository: {
      id: '1',
      name: 'agent-harbor',
      url: 'https://github.com/agent-harbor/agent-harbor.git',
    },
    selectedBranch: 'main',
    canSubmit: true,
    isSelected: true,
    saveStatus: 'saved',
  }),
};
