/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Composers wrap and grow upwards (specs/Design-System/Design-System.md,
 * `ds-composer-grow`; the operator, 2026-12-08: "In all of our UIs, entering
 * a long line should wrap and make the composer grow upwards"). Each story is
 * a composer in its host, and its play is the rule's "Observed by" in a real
 * layout: a line three times the box's width wraps with no sideways scroll,
 * the box's bottom edge stays while its top rises, and sending shrinks it
 * back. The jsdom half (every composer, the cap) is
 * `components/__tests__/composer-grow.test.tsx`; the same plays on the real
 * task page (which needs the recorded fixtures) are `ComposerGrowPage.stories`.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { createSignal, For, onCleanup, onMount, type JSX } from 'solid-js';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import { DraftTaskCardView } from '@agent-harbor/webui-shared/components/task-feed/draft/DraftTaskCardView';
import { createStickToBottom } from '@agent-harbor/webui-shared/lib/stick-to-bottom';
import type { DraftCardViewProps } from '@agent-harbor/webui-shared/viewmodel/draft-card-vm';

import { AreqCard } from '../../components/changes-sidebar/AreqCard';
import { FeedbackResponse } from '../../components/task-details/FeedbackResponse';
import { QuestionStrip } from '../../components/task-details/QuestionStrip';
import { createMockChangesApi, createMockFixture } from '../../stand-ins/changes';
import { richFeedbackRequests } from '../fixtures/feedback';
import { mockAvailableBranches, mockAvailableRepositories } from '../fixtures/task-details';
import { StorybookProviders } from '../MockProviders';
import {
  atBottom,
  box,
  expectBackToOneLine,
  expectWrapped,
  lineWider,
  record,
  typeLongLine,
} from './composer-grow-observe';

const meta = {
  title: 'Design System/Composers grow upwards',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

// --- The task details composer, docked under a following feed ---------------

/**
 * The task page's centre column in small: a feed that follows its bottom
 * (the shared `createStickToBottom`, as the ActivityFeed does) above the
 * docked InstructionsCard. The composer grows upwards, the feed gets shorter
 * and keeps its newest line in view, the card's bottom row stays put; past
 * 40% of the window it scrolls inside. Enter sends; one line again.
 */
function DockedHost(): JSX.Element {
  let scroller!: HTMLDivElement;
  const stick = createStickToBottom();
  onMount(() => {
    onCleanup(stick.attach(scroller));
    stick.scrollToBottom();
  });
  return (
    <div class="flex h-screen flex-col bg-surface-section">
      <div
        ref={scroller}
        class="min-h-0 flex-1 overflow-y-auto px-4 py-2 text-sm text-primary"
        data-testid="docked-feed"
      >
        <For each={Array.from({ length: 80 }, (_, i) => i)}>
          {i => <p class="py-1">Event {i + 1}: the agent read a file and wrote a line.</p>}
        </For>
        <p class="py-1" data-testid="newest-line">
          The newest line.
        </p>
      </div>
      <div class="mx-auto w-full max-w-3xl">
        <InstructionsCard flush onSubmit={() => {}} />
      </div>
    </div>
  );
}

export const DockedTaskComposer: Story = {
  render: () => <DockedHost />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const input = (await canvas.findByTestId('instructions-input')) as HTMLTextAreaElement;
    const feed = canvas.getByTestId('docked-feed');
    const card = canvas.getByTestId('instructions-card');
    await waitFor(() => expect(atBottom(feed)).toBe(true));

    const before = box(input);
    const cardBefore = box(card);
    const feedBefore = box(feed);
    const text = await typeLongLine(input);
    const after = await expectWrapped(input, before, text);
    await expect(Math.abs(box(card).bottom - cardBefore.bottom)).toBeLessThanOrEqual(1);
    await expect(feedBefore.bottom - box(feed).bottom).toBeGreaterThanOrEqual(
      after.height - before.height - 1,
    );
    await waitFor(() => expect(atBottom(feed)).toBe(true));
    const newest = box(canvas.getByTestId('newest-line'));
    await expect(newest.bottom).toBeLessThanOrEqual(box(feed).bottom + 1);

    // Past the cap (40% of the window): it scrolls inside, the caret in view.
    await userEvent.paste(` ${lineWider(input, 60)}`);
    try {
      await waitFor(() => expect(getComputedStyle(input).overflowY).toBe('auto'));
    } finally {
      record('capped', input, before);
    }
    await expect(box(input).height).toBeLessThanOrEqual(window.innerHeight * 0.4 + 1);
    await expect(input.scrollHeight).toBeGreaterThan(input.clientHeight);
    await expect(atBottom(input)).toBe(true);
    await expect(Math.abs(box(input).bottom - before.bottom)).toBeLessThanOrEqual(1);
    await waitFor(() => expect(atBottom(feed)).toBe(true));

    await userEvent.keyboard('{Enter}');
    await expectBackToOneLine(input, before);
    await expect(input.value).toBe('');
    await waitFor(() => expect(atBottom(feed)).toBe(true));
  },
};

// --- The question strip's typed answer ----------------------------------------

const QUESTIONS = richFeedbackRequests('session-grow');

/**
 * The question strip at the top of a centre column, a question about two
 * screenshots open: its answer box grows upwards inside the form, which
 * scrolls the question up; the form's action row stays.
 */
export const QuestionStripAnswer: Story = {
  render: () => (
    <div class="relative flex h-screen flex-col bg-surface-section">
      <QuestionStrip
        questions={QUESTIONS}
        openId="fb-dashboard-shots"
        onOpen={() => {}}
        asker={() => 'Implementer'}
        form={item => (
          <FeedbackResponse
            feedbackId={item().id}
            feedbackType={item().type as 'question'}
            question={item().question}
            {...(item().attachments ? { attachments: item().attachments! } : {})}
            onRespond={() => {}}
          />
        )}
      />
      <div class="min-h-0 flex-1" />
    </div>
  ),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const input = (await canvas.findByTestId(
      'feedback-response-textarea',
      {},
      { timeout: 10_000 },
    )) as HTMLTextAreaElement;
    input.scrollIntoView({ block: 'nearest' });
    const actions = canvas.getByTestId('feedback-response-actions');
    const before = box(input);
    const actionsBefore = box(actions);
    const text = await typeLongLine(input);
    await expectWrapped(input, before, text);
    await expect(Math.abs(box(actions).top - actionsBefore.top)).toBeLessThanOrEqual(1);
    // Deleting the text shrinks it back (sending closes the answered row).
    await userEvent.clear(input);
    await expectBackToOneLine(input, before);
  },
};

// --- The home page's draft card, inline in the list ---------------------------

const DRAFT_PROPS: Omit<DraftCardViewProps, 'prompt' | 'onPromptInput' | 'onSubmit'> = {
  draftId: 'draft-grow',
  truncatedPrompt: '',
  isPromptEmpty: true,
  promptPlaceholder: 'Describe what you want the agent to do...',
  saveStatus: 'saved',
  agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
  hasAgentsSelected: true,
  totalAgentInstances: 1,
  agentSummary: '1 instance',
  availableRepositories: mockAvailableRepositories,
  availableBranches: mockAvailableBranches,
  availableModels: ['Claude 3.5 Sonnet'],
  selectedRepository: mockAvailableRepositories[0] ?? null,
  selectedBranch: mockAvailableBranches[0] ?? 'main',
  canSubmit: true,
  isSubmitting: false,
  submitButtonText: 'Go',
  isSelected: false,
  validationErrors: [],
  onPromptKeyDown: () => {},
  onPromptFocus: () => {},
  registerPromptTextarea: () => {},
  onRepositoryChange: () => {},
  onBranchChange: () => {},
  onAgentSelectionsChange: () => {},
  onRemove: () => {},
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
};

function DraftHost(): JSX.Element {
  const [prompt, setPrompt] = createSignal('');
  return (
    <StorybookProviders>
      <div class="min-h-screen bg-surface-page p-4">
        <div class="mx-auto w-[600px]" data-testid="draft-host">
          <DraftTaskCardView
            {...DRAFT_PROPS}
            prompt={prompt()}
            onPromptInput={setPrompt}
            // The DraftContext launches it; the feed's next draft is empty.
            onSubmit={() => setPrompt('')}
          />
        </div>
      </div>
    </StorybookProviders>
  );
}

/**
 * The home page's draft card, inline in the list: its text wraps and the
 * card grows downwards, its controls row staying right under the text (the
 * page does not scroll for it; the rule's "content above gives way" is the
 * operator's open question for an inline card). Enter launches; one line.
 */
export const DraftCardInline: Story = {
  render: () => <DraftHost />,
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const input = (await canvas.findByTestId('draft-task-textarea')) as HTMLTextAreaElement;
    const controls = canvas.getByLabelText('Toggle arena mode').parentElement!;
    const gap = () => box(controls).top - box(input).bottom;
    const before = box(input);
    const gapBefore = gap();
    const scrollBefore = document.scrollingElement?.scrollTop ?? 0;
    const text = await typeLongLine(input);
    await expectWrapped(input, before, text, false);
    await expect(Math.abs(gap() - gapBefore)).toBeLessThanOrEqual(1);
    await expect(document.scrollingElement?.scrollTop ?? 0).toBe(scrollBefore);
    await userEvent.keyboard('{Escape}');
    await userEvent.keyboard('{Enter}');
    await expectBackToOneLine(input, before, false);
  },
};

// --- The changes sidebar's AREQ card comment ---------------------------------

const fixture = createMockFixture();

/**
 * Three AREQ cards in a sidebar-tall scroller, the last one's comment open
 * at the bottom: its box grows upwards (the sidebar scrolls by what it grew),
 * Cancel and Send stay put. Send closes the composer ("Sent to the Manager.").
 */
export const AreqCardComment: Story = {
  render: () => {
    const api = createMockChangesApi();
    return (
      <div class="flex h-screen justify-center bg-surface-card">
        <div class="h-[520px] w-[340px] overflow-y-auto p-2" data-testid="sidebar-scroller">
          <For each={fixture.areqs.slice(0, 3)}>
            {areq => (
              <div class="mb-2">
                <AreqCard
                  areq={areq}
                  api={api}
                  onComment={async () => {}}
                  onSendComment={async () => {}}
                />
              </div>
            )}
          </For>
        </div>
      </div>
    );
  },
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const scroller = canvas.getByTestId('sidebar-scroller');
    const key = fixture.areqs[2]!.key;
    await userEvent.click(canvas.getByTestId(`areq-comment-${key}`));
    const input = (await canvas.findByTestId(`areq-comment-input-${key}`)) as HTMLTextAreaElement;
    scroller.scrollTop = scroller.scrollHeight;
    await waitFor(() => expect(atBottom(scroller)).toBe(true));
    const send = canvas.getByTestId(`areq-comment-send-${key}`);
    const before = box(input);
    const sendBefore = box(send);
    const text = await typeLongLine(input);
    await expectWrapped(input, before, text);
    await expect(Math.abs(box(send).top - sendBefore.top)).toBeLessThanOrEqual(1);
    await userEvent.clear(input);
    await expectBackToOneLine(input, before);
  },
};
