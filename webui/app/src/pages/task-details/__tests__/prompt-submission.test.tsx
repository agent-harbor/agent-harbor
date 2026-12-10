/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's send state as the Instructions Card sees it
 * (instruction-card.md CARD-32, CARD-33): `confirmed` shows briefly and
 * returns to idle, but a later send cancels that return, so a confirmation
 * shown for one send never ends the next one early. Sending queued
 * instructions one after another is the ordinary case while the agent works.
 */

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createRoot } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { InstructionsCard } from '@agent-harbor/webui-shared/components/task-details/InstructionsCard';
import { CONFIRMED_SHOWN_MS, createPromptSubmission } from '../prompt-submission';

beforeEach(() => {
  vi.useFakeTimers();
});
afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

describe('createPromptSubmission', () => {
  it('a confirmed send shows briefly, then returns to idle; a refused one returns at once', () => {
    createRoot(dispose => {
      const submission = createPromptSubmission();
      expect(submission.state()).toBe('idle');
      submission.begin();
      expect(submission.state()).toBe('submitting');
      submission.settle(true);
      expect(submission.state()).toBe('confirmed');
      vi.advanceTimersByTime(CONFIRMED_SHOWN_MS);
      expect(submission.state()).toBe('idle');

      submission.begin();
      submission.settle(false);
      expect(submission.state()).toBe('idle');
      dispose();
    });
  });

  it("a send begun while the last one's confirmation shows is not ended by its timer", () => {
    createRoot(dispose => {
      const submission = createPromptSubmission();
      submission.begin();
      submission.settle(true);
      vi.advanceTimersByTime(CONFIRMED_SHOWN_MS / 2);
      submission.begin();
      vi.advanceTimersByTime(CONFIRMED_SHOWN_MS);
      expect(submission.state()).toBe('submitting');
      submission.settle(true);
      expect(submission.state()).toBe('confirmed');
      vi.advanceTimersByTime(CONFIRMED_SHOWN_MS);
      expect(submission.state()).toBe('idle');
      dispose();
    });
  });

  it('with the card: the second of two quick sends clears its text when confirmed', async () => {
    let submission!: ReturnType<typeof createPromptSubmission>;
    const posts: Array<(accepted: boolean) => void> = [];
    render(() => {
      submission = createPromptSubmission();
      return (
        <InstructionsCard
          isProcessing={true}
          submissionState={submission.state()}
          onSubmit={() => {
            submission.begin();
            posts.push(accepted => submission.settle(accepted));
          }}
        />
      );
    });
    const input = screen.getByTestId('instructions-input') as HTMLTextAreaElement;

    await fireEvent.input(input, { target: { value: 'Also update the changelog' } });
    await fireEvent.keyDown(input, { key: 'Enter' });
    posts.shift()!(true);
    expect(input.value).toBe('');

    // The next one, sent while the first's confirmation still shows.
    vi.advanceTimersByTime(CONFIRMED_SHOWN_MS / 2);
    await fireEvent.input(input, { target: { value: 'Then commit' } });
    await fireEvent.keyDown(input, { key: 'Enter' });
    // The first's return to idle would have fallen here.
    vi.advanceTimersByTime(CONFIRMED_SHOWN_MS);
    expect(input.value).toBe('Then commit');
    posts.shift()!(true);
    expect(input.value).toBe('');
  });
});
