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
import { createSignal, For } from 'solid-js';
import { expect, userEvent, within } from 'storybook/test';
import {
  AutocompleteVM,
  type ComposerMode,
} from '@agent-harbor/webui-shared/viewmodel/autocomplete-vm';
import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import {
  createStandInComposerAutocomplete,
  type StandInComposerAutocompleteOptions,
} from '../../stand-ins/composer-autocomplete';
import { withNetwork } from '../../stand-ins/network';
import { mockAvailableModels } from '../../stories/fixtures/task-details';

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
    // Default API data — available in all stories.
    availableModels: mockAvailableModels,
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
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: s => log('Models:', s),
    contextUsagePercent: 42,
    placeholder: 'Send follow-up instructions...',
  },
};

/** Session with text — GO button active. */
export const SessionWithText: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: s => log('Models:', s),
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
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: s => log('Models:', s),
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
    selectedModels: [{ model: 'Claude Sonnet 4.6', count: 1 }],
    onModelsChange: s => log('Models:', s),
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
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
    contextUsagePercent: 25,
  },
};

/** Medium context (yellow). */
export const ContextMedium: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
    contextUsagePercent: 78,
  },
};

/** High context (red). */
export const ContextHigh: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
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
    showModelSelector: true,
    selectedModels: [],
    onModelsChange: s => log('Models:', s),
    placeholder: 'Describe what you want the agent to do...',
  },
};

/** Task feed ready — text + model selected, GO active. */
export const TaskFeedReady: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: s => log('Models:', s),
    initialText: 'Implement OAuth2 with PKCE flow and refresh token rotation',
    saveStatus: 'saved',
  },
};

/** Task feed — multiple models. */
export const TaskFeedMultiModel: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [
      { model: 'Claude Opus 4.6', count: 2 },
      { model: 'GPT-4o', count: 1 },
    ],
    onModelsChange: s => log('Models:', s),
    contextUsagePercent: 38,
    initialText: 'Run benchmark across multiple models',
    saveStatus: 'saved',
  },
};

/** Task feed — arena mode selected. */
export const TaskFeedArenaMode: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: '⚔ Arena: Balanced', count: 2 }],
    onModelsChange: s => log('Models:', s),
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
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'unsaved',
  },
};

/** Auto-save: saving. */
export const SaveSaving: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'saving',
  },
};

/** Auto-save: saved. */
export const SaveSaved: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Sonnet 4.6', count: 1 }],
    onModelsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'saved',
  },
};

/** Auto-save: error. */
export const SaveError: Story = {
  args: {
    onSubmit: noop,
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
    initialText: 'Work in progress...',
    saveStatus: 'error',
    onSaveRetry: noop,
  },
};

// =============================================================================
// Validation errors
// =============================================================================

/** Validation errors. */
export const WithValidationErrors: Story = {
  args: {
    onSubmit: noop,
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
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Sonnet 4.6', count: 1 }],
    onModelsChange: noop,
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
    disabledReason: 'This session has ended. Fork it to continue.',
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
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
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
    showModelSelector: true,
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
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
    selectedModels: [{ model: 'Claude Opus 4.6', count: 1 }],
    onModelsChange: noop,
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
    showModelSelector: true,
    selectedModels: [],
    onModelsChange: noop,
    placeholder: 'Describe your task...',
  },
};

// =============================================================================
// Autocomplete (WAC-AREQ1..WAC-AREQ8; CARD-56..CARD-59): the one menu, by mode
// =============================================================================

/** A card whose composer completes in `mode` over the stand-in workspace. */
function completing(
  mode: ComposerMode,
  options: StandInComposerAutocompleteOptions = {},
  placeholder = mode === 'session' ? 'Send follow-up instructions…' : 'Message the Manager…',
) {
  return () => {
    const vm = new AutocompleteVM({
      service: withNetwork(createStandInComposerAutocomplete(options)),
      context: () => (mode === 'session' ? { mode, sessionId: 'sess-story' } : { mode }),
    });
    return (
      <div class="pt-72">
        <InstructionsCard
          flush
          onSubmit={log}
          autocomplete={vm}
          showModelSelector={false}
          placeholder={placeholder}
        />
      </div>
    );
  };
}

/** Types `text` into the composer, then waits for the menu in `state`. */
const typing =
  (text: string, state: string = 'ready') =>
  async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const input = await canvas.findByTestId('instructions-input');
    await userEvent.click(input);
    await userEvent.type(input, text);
    const menu = await canvas.findByTestId('autocomplete-menu');
    await expect(menu).toBeVisible();
    await expect(menu.dataset['status']).toBe(state);
  };

/** New task, `@`: the repository's files. */
export const AutocompleteFiles: Story = {
  render: completing('new-task'),
  play: typing('Review @autoc'),
};

/** New task, `/`: the repository's workflows. */
export const AutocompleteWorkflows: Story = {
  render: completing('new-task'),
  play: typing('/'),
};

/** New task, `` ` ``: the shell palette (a new task's only). */
export const AutocompleteShellCommands: Story = {
  render: completing('new-task'),
  play: typing('Run `'),
};

/** Running session, `@`: the session's workspace, the agent's additions marked. */
export const AutocompleteSessionFiles: Story = {
  render: completing('session'),
  play: typing('Look at @compl'),
};

/** Running session, `/`: the agent's commands, then the workflows. */
export const AutocompleteSessionCommands: Story = {
  render: completing('session'),
  play: typing('/'),
};

/** The first answer awaited: "Searching…". */
export const AutocompleteLoading: Story = {
  render: completing('new-task', { delayMs: 60_000 }),
  play: typing('@main', 'loading'),
};

/** Nothing matches. */
export const AutocompleteEmpty: Story = {
  render: completing('new-task'),
  play: typing('@qqqzz', 'empty'),
};

/** The server cannot complete here, and the menu says why (WAC-AREQ7). */
export const AutocompleteUnavailable: Story = {
  render: completing('session', {
    unavailable:
      "This session's repository is not indexed on the server, and the server has no session completion yet.",
  }),
  play: typing('@x', 'unavailable'),
};

/** The ghost text: the shared continuation, then the shortest's rest (CARD-59). */
export const AutocompleteGhost: Story = {
  render: completing('new-task'),
  play: typing('Read @crates/ah-'),
};

/**
 * Send and stay (WHOME-AREQ10): Ctrl+Enter / ⌘+Enter sends and clears the
 * field for the next one; the list under it is the page's (here: a log of
 * what was sent).
 */
export const SendAndStay: Story = {
  render: () => {
    const [sent, setSent] = createSignal<string[]>([]);
    return (
      <div>
        <InstructionsCard
          flush
          onSubmit={log}
          onSubmitAndStay={text => setSent(list => [text, ...list])}
          showModelSelector={false}
          placeholder="Message the Manager…"
        />
        <ul class="mt-2 space-y-1 px-3 text-xs text-secondary" data-testid="story-sent">
          <For each={sent()}>{text => <li>Sent: {text}</li>}</For>
        </ul>
      </div>
    );
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const input = (await canvas.findByTestId('instructions-input')) as HTMLTextAreaElement;
    await userEvent.click(input);
    for (const text of ['First task', 'Second task']) {
      await userEvent.type(input, text);
      await userEvent.type(input, '{Control>}{Enter}{/Control}');
      await expect(input.value).toBe('');
    }
    await expect(canvas.getByTestId('story-sent').children.length).toBe(2);
  },
};
