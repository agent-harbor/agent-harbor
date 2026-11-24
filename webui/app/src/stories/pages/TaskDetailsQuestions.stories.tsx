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

import { manyFeedbackRequests, richQuestionExamples } from '../fixtures/feedback';
import { AppFrame } from '../../components/layout/AppFrame';
import { createTaskDetailsPageVM } from '../../pages/task-details/task-details-page-vm';
import type { TaskDetailsPageOptions } from '../../pages/task-details/task-details-page-vm';
import { TaskDetailsPageView } from '../../pages/task-details/TaskDetailsPageView';
import { StorybookProviders } from '../MockProviders';
import { FakeInboxProvider } from '../../stand-ins/inbox';
import {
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

/** The page over `fixture`, with the stand-in inbox listing its questions. */
function page(fixture: TaskDetailsFixture, options: TaskDetailsPageOptions = {}) {
  return (
    <StorybookProviders>
      <FakeInboxProvider items={inboxItemsFor(fixture.feedback ?? [])}>
        <AppFrame>
          <TaskDetailsPageView
            vm={createTaskDetailsPageVM(
              standInServices(createMockTaskDetailsServices(fixture)),
              options,
            )}
          />
        </AppFrame>
      </FakeInboxProvider>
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
