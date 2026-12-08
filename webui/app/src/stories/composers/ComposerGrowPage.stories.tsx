/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ds-composer-grow on the real task page (TaskDetailsPageView over the
 * stand-ins): the docked composer and the question strip's answer. These
 * need the recorded fixtures the task page's stand-ins import (a host that
 * can record them); `ComposerGrow.stories` has the same observations on the
 * components in page-shaped hosts.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import { defaultTaskDetailsFixture } from '../../stand-ins/task-details';
import { richFeedbackRequests } from '../fixtures/feedback';
import { page } from '../pages/task-details-page';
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
  title: 'Design System/Composers grow upwards (task page)',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

// --- The task details composer, docked under the feed ------------------------

/**
 * The task page's composer, docked under the activity feed: it grows
 * upwards, the feed above gets shorter and keeps its newest line in view,
 * and the card's bottom row stays put. Past 40% of the window it scrolls
 * inside, the caret's line in view. Enter sends; it is one line again.
 */
export const TaskDetailsComposer: Story = {
  render: () => page(defaultTaskDetailsFixture()),
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const input = (await canvas.findByTestId(
      'instructions-input',
      {},
      { timeout: 10_000 },
    )) as HTMLTextAreaElement;
    const feed = await canvas.findByTestId('activity-timeline-scroll-container');
    const card = canvas.getByTestId('instructions-card');
    await waitFor(() => expect(feed.scrollHeight).toBeGreaterThan(feed.clientHeight));
    await waitFor(() => expect(atBottom(feed)).toBe(true));

    const before = box(input);
    const cardBefore = box(card);
    const feedBefore = box(feed);
    const text = await typeLongLine(input);
    const after = await expectWrapped(input, before, text);
    // The card's bottom row stays; the feed above gave way and follows.
    await expect(Math.abs(box(card).bottom - cardBefore.bottom)).toBeLessThanOrEqual(1);
    await expect(feedBefore.bottom - box(feed).bottom).toBeGreaterThanOrEqual(
      after.height - before.height - 1,
    );
    await waitFor(() => expect(atBottom(feed)).toBe(true));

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

    // Send: Enter (the completion menu closed first).
    await userEvent.keyboard('{Escape}');
    await userEvent.keyboard('{Enter}');
    await expectBackToOneLine(input, before);
    await expect(input.value).toBe('');
    await waitFor(() => expect(atBottom(feed)).toBe(true));
  },
};

// --- The question strip's typed answer ----------------------------------------

/**
 * A question open in the strip over the feed (a question about two
 * screenshots): its answer box grows upwards inside the form, which scrolls
 * the question up; the form's action row stays.
 */
export const QuestionStripAnswer: Story = {
  render: () => {
    const base = defaultTaskDetailsFixture();
    return page(
      { ...base, feedback: [...(base.feedback ?? []), ...richFeedbackRequests(base.session.id)] },
      { openFeedbackId: 'fb-dashboard-shots' },
    );
  },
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
