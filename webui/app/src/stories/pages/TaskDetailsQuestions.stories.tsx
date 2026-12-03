/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's questions (feedback requests, TDP-AREQ22): the strip of
 * rows at the very top of the centre column, and the forms they open. Each
 * story is the production page over the stand-in services
 * (`stand-ins/task-details.ts`), as in `TaskDetails.stories.tsx`.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';
import type { FeedbackResponseItem, InboxItem } from '@agent-harbor/rest-client';

import {
  CITED_SPEC_DIFF,
  CITED_SPEC_PATH,
  STAND_IN_MANAGER_SESSION,
  manyFeedbackRequests,
  passedOnQuestionExample,
  reframedQuestionExamples,
  reframedQuestionWithLinksExample,
  relatedOptionsExample,
  richQuestionExamples,
} from '../fixtures/feedback';
import { createTaskDetailsPageVM } from '../../pages/task-details/task-details-page-vm';
import type { TaskDetailsPageOptions } from '../../pages/task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';
import {
  agentsTaskDetailsFixture,
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
  type TaskDetailsFixture,
} from '../../stand-ins/task-details';
import { standInServices } from '../../stand-ins';

const meta = {
  title: 'Pages/TaskDetails/Questions',
  component: TaskDetailsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof TaskDetailsPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The stand-in inbox's items for `questions`: one per question, so Next walks them. */
function inboxItemsFor(questions: readonly FeedbackResponseItem[]): InboxItem[] {
  return questions.map((question, index) => ({
    id: question.id,
    kind: 'async_feedback',
    session: {
      id: question.sessionId ?? 'session',
      title: 'Implement OAuth2 authentication',
      agent: 'codex',
      status: 'running',
    },
    priority: 'normal',
    effectivePriority: 'normal',
    position: index + 1,
    explanation: 'Normal priority · agent still working',
    enteredAt: question.createdAt,
    question: question.question,
  }));
}

/** The page over `fixture`, with the stand-in inbox listing its questions (or `inbox`). */
function page(
  fixture: TaskDetailsFixture,
  options: TaskDetailsPageOptions = {},
  inbox: InboxItem[] = inboxItemsFor(fixture.feedback ?? []),
) {
  return (
    <StorybookProviders>
      <AppPageFrame navbar={false} inboxItems={inbox}>
        <TaskDetailsPageView
          vm={createTaskDetailsPageVM(
            standInServices(createMockTaskDetailsServices(fixture)),
            options,
          )}
        />
      </AppPageFrame>
    </StorybookProviders>
  );
}

function manyQuestionsFixture(): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  return { ...base, feedback: manyFeedbackRequests(base.session.id, 12) };
}

/**
 * Twelve open questions (stand-in): three rows show, the header reads
 * "Questions 1–3 of 12", ‹ › page by three, and "All 12" lists them all to
 * jump to. The status bar's Next (Alt+]) walks them, paging the strip.
 */
export const TwelveQuestions: Story = { render: () => page(manyQuestionsFixture()) };

/** The twelve questions with the `All 12` list open (its button at the pager's end). */
export const AllQuestionsOpen: Story = {
  render: () => page(manyQuestionsFixture()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('feedback-requests-all'));
    await expect(await canvas.findByTestId('feedback-requests-list')).toBeVisible();
  },
};

/** The 7th of twelve open: the strip shows its page (7–9) and the form takes the rest of the column. */
export const TwelveQuestionsSeventhOpen: Story = {
  render: () => page(manyQuestionsFixture(), { openFeedbackId: 'fb-many-7' }),
};

/** The session's richer agent-written questions, each backed by its content directory. */
function richQuestionsFixture(): TaskDetailsFixture {
  const base = defaultTaskDetailsFixture();
  return { ...base, feedback: richQuestionExamples(base.session.id) };
}

/**
 * An interactive `custom_form`: cost and throughput plotted against a memory
 * budget; the slider redraws the plot and "Use this budget" posts the JSON
 * answer. "Full screen" opens the same form, still live, and it submits from there.
 */
export const QuestionPlotForm: Story = {
  render: () => page(richQuestionsFixture(), { openFeedbackId: 'fb-memory-plot' }),
};

/**
 * A variant comparison: three rendered dashboard designs to choose from and
 * annotate. "Compare side by side" shows them at one scale full screen, where
 * a candidate can be chosen.
 */
export const QuestionLayoutVariants: Story = {
  render: () => page(richQuestionsFixture(), { openFeedbackId: 'fb-layout-variants' }),
};

/** A confirmation carrying the diff (a rendered page) and a dependency diagram (SVG). */
export const QuestionMigrationConfirmation: Story = {
  render: () => page(richQuestionsFixture(), { openFeedbackId: 'fb-migration-confirm' }),
};

/** A notice (`information`) with a short recording (a 3 KB WebM). */
export const QuestionVideoNotice: Story = {
  render: () => page(richQuestionsFixture(), { openFeedbackId: 'fb-release-demo' }),
};

// ── A Manager's questions (TDP-AREQ26; feedback.md § 9) ─────────────────────

const REFRAMED = 'fb-reframed-token-store';

/** A Manager, the asking implementation agent, its question and the Manager's reframing. */
function reframedFixture(): TaskDetailsFixture {
  const base = agentsTaskDetailsFixture(2);
  return { ...base, feedback: reframedQuestionExamples(base.session.id) };
}

/**
 * The inbox while the Manager owns the original: the reframed question in its
 * place (FM-AREQ55 "Ownership"), a blocking question or an async request.
 */
function reframedInbox(fixture: TaskDetailsFixture, kind: InboxItem['kind']): InboxItem[] {
  return [
    {
      id: 'inbox-token-store',
      kind,
      session: {
        id: fixture.session.id,
        title: 'Implement OAuth2 authentication',
        agent: 'codex',
        status: 'running',
      },
      priority: 'normal',
      effectivePriority: 'normal',
      position: 1,
      explanation: 'Normal priority · with the Manager',
      enteredAt: '2026-01-26T10:24:00Z',
      requestId: REFRAMED,
    },
  ];
}

/** Picks a view in the reframed question's embedded session view. */
const showEmbedded =
  (view: 'activity' | 'terminal' | 'raw-llm') =>
  async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId(`embedded-session-view-tab-${view}`));
    await expect(
      (await canvas.findByTestId(`embedded-session-view-tab-${view}`)).getAttribute(
        'aria-selected',
      ),
    ).toBe('true');
  };

/**
 * A Manager's reframed blocking question, open: the original question
 * collapsed to its text and options at the form's head with **Ask the
 * agent's question instead**, the asking session's view (GUI first) under it,
 * and the centre column on the Manager's transcript; the top bar pairs the
 * Manager's `MG` with the asking agent, the Manager selected.
 */
export const ReframedBlockingQuestion: Story = {
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
};

/**
 * A reframed async request: the asking agent has likely moved on, so the
 * embedded view shows its history from the request's creation.
 */
export const ReframedAsyncRequest: Story = {
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'async_feedback'));
  },
};

/** The async request's embedded view on its TUI: the terminal as it was when asked. */
export const ReframedAsyncRequestHistory: Story = {
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'async_feedback'));
  },
  play: showEmbedded('terminal'),
};

/** The embedded session view on its GUI feed, scrolled to the asking question. */
export const ReframedQuestionSessionViewGui: Story = {
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: showEmbedded('activity'),
};

/**
 * The embedded view on its TUI: the page's one terminal (the recorded
 * stand-in of the TaskDetails TUI stories, no live socket) moved into the
 * form; the centre column would say "Terminal shown in the question".
 */
export const ReframedQuestionSessionViewTui: Story = {
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: showEmbedded('terminal'),
};

/** The embedded view on the session's LLM traffic. */
export const ReframedQuestionSessionViewLlm: Story = {
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: showEmbedded('raw-llm'),
};

/**
 * The Manager's TUI in the centre column while the asking session's viewer is
 * in the form (TDP-AREQ26): each session has its own terminal on the page, so
 * the column shows the Manager's own terminal (its one xterm and socket)
 * beside the asker's viewer, which shows its own.
 */
export const ReframedQuestionManagerTui: Story = {
  render: () => {
    const fixture: TaskDetailsFixture = { ...reframedFixture(), centerView: 'terminal' };
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const tui = await canvas.findByTestId('manager-view-terminal');
    const panel = await within(tui).findByTestId('terminal-panel');
    await expect(panel.getAttribute('data-session-id')).toBe(STAND_IN_MANAGER_SESSION);
    await showEmbedded('terminal')({ canvasElement });
  },
};

/**
 * The Manager's LLM view in the centre column while the asking session's
 * viewer is in the form: the Manager's own traffic, beside the asker's.
 */
export const ReframedQuestionManagerLlm: Story = {
  render: () => {
    const fixture: TaskDetailsFixture = { ...reframedFixture(), centerView: 'raw-llm' };
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const llm = await canvas.findByTestId('manager-view-raw-llm');
    await within(llm).findAllByTestId('llm-traffic-row');
    await showEmbedded('raw-llm')({ canvasElement });
  },
};

/**
 * A reframed question with no live Manager: the live-agents pill shows only
 * the asking agent (no Manager pair), and the asking session's viewer stays
 * in the centre column; the form's embedded view says so.
 */
export const ReframedQuestionNoLiveManager: Story = {
  render: () => {
    const base = agentsTaskDetailsFixture(1);
    const fixture = { ...base, feedback: reframedQuestionExamples(base.session.id) };
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByTestId('embedded-viewer-elsewhere');
    await expect(canvas.queryByTestId('manager-asker-pair')).toBeNull();
  },
};

/**
 * The reframed question at phone width (390 px): the embedded session view
 * starts collapsed to its "Show <session>" row, so the question stays in view.
 */
export const ReframedQuestionPhoneWidth: Story = {
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' } },
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
};

/**
 * The embedded session view full screen: a dialog over the page that holds
 * the focus, with "Exit full screen" (Esc) to return to the form.
 */
export const ReframedQuestionSessionViewFullScreen: Story = {
  render: () => {
    const fixture = reframedFixture();
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('embedded-session-view-fullscreen'));
    await expect(
      (await canvas.findByTestId('embedded-session-view-box')).getAttribute('role'),
    ).toBe('dialog');
  },
};

/**
 * A question the Manager passed on with a proposal: the row's chip "Passed
 * on by the Manager", the Manager's note as one plain line above the agent's
 * question, and **Send draft**.
 */
export const PassedOnWithProposal: Story = {
  render: () => {
    const base = agentsTaskDetailsFixture(2);
    const question = passedOnQuestionExample(base.session.id);
    const inbox: InboxItem[] = [
      {
        ...inboxItemsFor([question])[0]!,
        kind: 'blocked_question',
        requestId: question.id,
        managerDisposition: {
          kind: 'passed_on',
          at: '2026-01-26T10:30:00Z',
          forkSessionId: STAND_IN_MANAGER_SESSION,
          reason:
            "About this session's own machine, which the specs do not cover; port 3001 is free there.",
          specRefs: [],
          sources: [],
        },
      },
    ];
    return page(
      { ...base, feedback: [question] },
      { openFeedbackId: question.id, managerProposals: { [question.id]: 'Use port 3001.' } },
      inbox,
    );
  },
};

/**
 * The Manager composing a reframed question: the original's row says
 * "Manager composing" with a Stop, and the question can be answered meanwhile.
 */
export const ManagerComposing: Story = {
  render: () => {
    const base = agentsTaskDetailsFixture(2);
    const [original] = reframedQuestionExamples(base.session.id);
    return page(
      { ...base, feedback: [original!] },
      { managerComposing: { [original!.id]: STAND_IN_MANAGER_SESSION } },
    );
  },
};

// ── Related options (specs/Agent-Feedback.md § "Related options"; feedback.md § 9) ──

/** The page with one related-options request open. */
function relatedPage(kind: 'tree' | 'matrix') {
  const base = defaultTaskDetailsFixture();
  const question = relatedOptionsExample(kind, base.session.id);
  return page({ ...base, feedback: [question] }, { openFeedbackId: question.id });
}

/**
 * A two-question tree with a follow-up: **Store** appears once **Scope** is
 * answered; with *Per run* chosen, *On the hub* looks unavailable with its
 * reason and a **Choose Scope: Fleet-wide** link, which makes that choice;
 * choosing *On the hub* then reveals **Reset**, one level deeper.
 */
export const RelatedOptionsTree: Story = {
  render: () => relatedPage('tree'),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('radio', { name: 'Per run' }));
    const hub = await canvas.findByRole('radio', { name: 'On the hub' });
    await expect(hub.getAttribute('aria-disabled')).toBe('true');
    await expect(canvas.queryByRole('group', { name: /Reset/ })).toBeNull();
    await userEvent.click(await canvas.findByRole('button', { name: 'Choose Scope: Fleet-wide' }));
    await expect(hub.getAttribute('aria-disabled')).toBeNull();
    await userEvent.click(hub);
    await expect(await canvas.findByRole('group', { name: /Reset/ })).toBeVisible();
  },
};

/**
 * Two questions in which every option of the second requires options of the
 * first, drawn as a grid: each cell one choice of both ("SQLite × On the
 * laptop"), the cells that cannot be chosen greyed out, and the arrow keys
 * skipping them. The grid is drawn only where it fits the form, which needs
 * a real layout, so its behaviour is asserted by the component tests
 * (`RelatedOptionsForm.test.tsx`) rather than by a play function. The story
 * pins a 1280 px viewport, well above the 600 px floor, so it draws the grid
 * rather than the two questions in order.
 */
export const RelatedOptionsMatrix: Story = {
  parameters: {
    viewport: {
      options: { w1280: { name: '1280 px', styles: { width: '1280px', height: '900px' } } },
    },
  },
  globals: { viewport: { value: 'w1280' } },
  render: () => relatedPage('matrix'),
};

/**
 * A choice cleared by an earlier change: *In the RunSpec* needed *Scope: Per
 * run*, so choosing *Fleet-wide* cleared it, and **Store** says "Cleared:
 * needs Scope: Per run" with **Undo** until the next change.
 */
export const RelatedOptionsClearedUndo: Story = {
  render: () => relatedPage('tree'),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByRole('radio', { name: 'Per run' }));
    await userEvent.click(await canvas.findByRole('radio', { name: 'In the RunSpec' }));
    await userEvent.click(await canvas.findByRole('radio', { name: 'Fleet-wide' }));
    await expect(await canvas.findByTestId('related-cleared')).toHaveTextContent(
      'Cleared: needs Scope: Per run',
    );
    await expect(await canvas.findByTestId('related-undo')).toBeVisible();
  },
};

/**
 * The matrix's two questions at phone width (390 px): below 600 px the grid
 * is never drawn, and the two questions are asked in order.
 */
export const RelatedOptionsPhoneWidth: Story = {
  parameters: { viewport: { defaultViewport: 'mobile1' } },
  globals: { viewport: { value: 'mobile1' } },
  render: () => relatedPage('matrix'),
};

/**
 * A reframed question with links and citations: each option's description
 * shows its links beside it. `specs/Auth.md:12` resolves in the asking
 * session's workspace and opens in the files sidebar, the RFC opens in a new
 * tab, and `docs/sessions-ttl.md`, which the workspace does not hold, stays
 * plain text. The path lookups are the stand-in's (see
 * `reframedQuestionWithLinksExample`).
 */
export const ReframedQuestionWithLinks: Story = {
  render: () => {
    const base = agentsTaskDetailsFixture(2);
    const fixture: TaskDetailsFixture = {
      ...base,
      fileDiffs: { ...base.fileDiffs, [CITED_SPEC_PATH]: CITED_SPEC_DIFF },
      feedback: reframedQuestionWithLinksExample(base.session.id),
    };
    return page(fixture, { openFeedbackId: REFRAMED }, reframedInbox(fixture, 'blocked_question'));
  },
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const file = await canvas.findByTestId('activity-file-link');
    await expect(file).toHaveTextContent(`${CITED_SPEC_PATH}:12`);
    const url = await canvas.findByTestId('activity-url-link');
    await expect(url.getAttribute('target')).toBe('_blank');
    await expect(url.getAttribute('rel')).toBe('noopener noreferrer');
    await expect(canvas.queryByRole('button', { name: 'docs/sessions-ttl.md' })).toBeNull();
  },
};
