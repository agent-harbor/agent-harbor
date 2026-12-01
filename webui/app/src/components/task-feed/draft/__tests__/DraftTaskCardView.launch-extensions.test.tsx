/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX13/EX17 — the launch dialog → task-create wiring (functional gap).
 *
 * Drives the CONSUMER of the launch dialog (`DraftTaskCardView`, which owns the
 * `<LaunchOptionsModal>`), not just the modal in isolation: it opens the dialog,
 * toggles a per-task Extension with a schema-driven option, and applies. The consumer
 * threads the dialog's structured `extensions` request onto a real `CreateTaskRequest`
 * (via `buildDraftTaskRequest`, the exact builder the DraftContext submit path
 * uses), so this asserts the per-task Extension actually reaches
 * `CreateTaskRequest.extensions.with` — the value carried to the server.
 */

import { describe, it, expect, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';
import { DraftTaskCardView } from '@agent-harbor/webui-shared/components/task-feed/draft/DraftTaskCardView';
import {
  buildDraftTaskRequest,
  type DraftRepository,
} from '@agent-harbor/webui-shared/components/task-feed/draft/draftCardUtils';
import type {
  LaunchExtensionOption,
  LaunchOptions,
} from '@agent-harbor/webui-shared/components/task-feed/draft/LaunchOptionsModal';
import type { DraftCardViewProps } from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';
import type { CreateTaskRequest } from '~/lib/api';

const REPO: DraftRepository = {
  id: 'r-1',
  name: 'agent-harbor',
  mode: 'git',
  url: 'https://github.com/example/agent-harbor.git',
};

// The session-affecting Extensions the launch dialog offers as per-task toggles.
const OFFERED: LaunchExtensionOption[] = [
  {
    name: 'figma-wireframing',
    title: 'Figma Wireframing',
    affectsSessions: true,
    enabledByDefault: false,
    optionsSchema: [{ key: 'window', type: 'string', label: 'Window' }],
  },
];

/** A complete DraftCardViewProps fixture with no-op callbacks by default. */
function makeProps(overrides: Partial<DraftCardViewProps>): DraftCardViewProps {
  return {
    draftId: 'draft-1',
    prompt: 'Wire the payment webhook',
    truncatedPrompt: 'Wire the payment webhook',
    isPromptEmpty: false,
    promptPlaceholder: 'Describe what you want the agent to do...',
    saveStatus: 'saved',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    hasAgentsSelected: true,
    totalAgentInstances: 1,
    agentSummary: '1 instance',
    availableRepositories: [REPO],
    availableBranches: ['main'],
    availableModels: ['Claude 3.5 Sonnet'],
    selectedRepository: REPO,
    selectedBranch: 'main',
    canSubmit: true,
    isSubmitting: false,
    submitButtonText: 'Go',
    isSelected: false,
    onPromptInput: () => {},
    onPromptKeyDown: () => {},
    onPromptFocus: () => {},
    registerPromptTextarea: () => {},
    onRepositoryChange: () => {},
    onBranchChange: () => {},
    onAgentSelectionsChange: () => {},
    onSubmit: () => {},
    onRemove: () => {},
    validationErrors: [],
    launchExtensions: [],
    onApplyLaunchOptions: () => {},
    specSuggestions: {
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
    },
    ...overrides,
  };
}

describe('verify_launch_dialog_extras_reach_create_task_request', () => {
  afterEach(() => {
    cleanup();
  });

  it('applies the launch dialog and carries the per-task Extension into CreateTaskRequest.extensions.with', () => {
    let created: CreateTaskRequest | null = null;

    // The consumer's apply handler builds the REAL CreateTaskRequest the same way
    // the DraftContext submit path does — threading options.extensions through.
    const onApplyLaunchOptions = (options: LaunchOptions) => {
      created = buildDraftTaskRequest({
        prompt: 'Wire the payment webhook',
        repository: REPO,
        branch: 'main',
        agents: [{ type: 'claude-code', version: 'latest', instances: 1 }],
        extensions: options.extensions,
      });
    };

    render(() => (
      <DraftTaskCardView {...makeProps({ launchExtensions: OFFERED, onApplyLaunchOptions })} />
    ));

    // Open the launch dialog from the draft card's Options control (the consumer
    // owns the modal — this drives the whole surface, not just the modal).
    fireEvent.click(screen.getByLabelText('Launch options'));

    // Enable the (default-off) session Extension, then set its per-task option.
    fireEvent.click(screen.getByTestId('extra-toggle-figma-wireframing'));
    fireEvent.input(screen.getByTestId('extra-option-figma-wireframing-window'), {
      target: { value: '30d' },
    });

    // Apply the dialog.
    fireEvent.click(screen.getByTestId('launch-options-apply'));

    expect(created).not.toBeNull();
    // The per-task Extension reached the task-create request's structured extensions.with.
    expect(created!.extensions).toEqual({
      with: [{ name: 'figma-wireframing', options: { window: '30d' } }],
      without: [],
    });
  });

  it('omits extensions from the request when the launch dialog offers none / none deviate', () => {
    let created: CreateTaskRequest | null = null;
    const onApplyLaunchOptions = (options: LaunchOptions) => {
      created = buildDraftTaskRequest({
        prompt: 'Wire the payment webhook',
        repository: REPO,
        branch: 'main',
        agents: [{ type: 'claude-code', version: 'latest', instances: 1 }],
        extensions: options.extensions,
      });
    };

    render(() => (
      <DraftTaskCardView {...makeProps({ launchExtensions: [], onApplyLaunchOptions })} />
    ));

    fireEvent.click(screen.getByLabelText('Launch options'));
    fireEvent.click(screen.getByTestId('launch-options-apply'));

    expect(created).not.toBeNull();
    // An empty extensions request stays OFF the payload so the server keeps using the
    // layered `[extensions] default` set unchanged.
    expect(created!.extensions).toBeUndefined();
  });
});
