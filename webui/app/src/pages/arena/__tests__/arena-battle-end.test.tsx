/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A battle side that does not complete (specs/ArenaMode.md § When an answer
 * does not complete; arena-leaderboard.md ARENA-7): each side ends completed,
 * failed or timed out, the user may cancel, and a battle in which a side did
 * not complete ends with no vote. The side says why in its pane, nothing is
 * revealed, and the page offers New battle and, unless the battle was
 * cancelled, Retry: the same prompt as a new battle. The ViewModel runs over
 * hand-written services (WTA-AREQ3) and the production View renders it.
 */

import type { ArenaBattleResult } from '@agent-harbor/rest-client';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { createRoot } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ArenaPageView } from '../ArenaPageView';
import { createArenaPageVM, type ArenaPageVM } from '../arena-page-vm';
import type { ArenaBattleAnswers, ArenaBattleRequest, ArenaServices } from '../services';

afterEach(() => {
  cleanup();
  vi.useRealTimers();
});

const settle = () => new Promise(resolve => setTimeout(resolve, 0));

const PROMPT = 'Which is faster, TCP or UDP?';
const BOTH_ANSWERS: ArenaBattleAnswers = { responseA: 'UDP, usually.', responseB: 'It depends.' };

/** Services that record every start and every vote; `answer` decides each start. */
function recordingServices(
  answer: (request: ArenaBattleRequest, signal?: AbortSignal) => Promise<ArenaBattleAnswers>,
) {
  const starts: ArenaBattleRequest[] = [];
  const votes: ArenaBattleResult[] = [];
  const services: ArenaServices = {
    startBattle: (request, signal) => {
      starts.push(request);
      return answer(request, signal);
    },
    vote: async result => {
      votes.push(result);
      return {
        revealedModelA: 'Model X',
        revealedModelB: 'Model Y',
        eloChangeA: 16,
        eloChangeB: -16,
      };
    },
  };
  return { services, starts, votes };
}

/** Runs `body` with a ViewModel inside a reactive root, disposing it afterwards. */
async function withVM(
  services: ArenaServices,
  options: Parameters<typeof createArenaPageVM>[1],
  body: (vm: ArenaPageVM) => Promise<void>,
): Promise<void> {
  await createRoot(async dispose => {
    try {
      await body(createArenaPageVM(services, options));
    } finally {
      dispose();
    }
  });
}

const VOTE_LABELS = ['A is better', 'B is better', 'Tie', 'Both bad'];

describe('a battle side that does not complete', () => {
  it('a_battle_whose_start_fails_offers_retry_and_no_vote', async () => {
    const failing = recordingServices(() => Promise.reject(new Error('The provider returned 503')));
    await withVM(failing.services, { prompt: PROMPT }, async vm => {
      vm.onBattle();
      expect(vm.battle.phase).toBe('streaming');
      await settle();

      // The battle left streaming and recorded each side's failure.
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.endA).toEqual({ kind: 'failed', reason: 'The provider returned 503' });
      expect(vm.battle.endB).toEqual({ kind: 'failed', reason: 'The provider returned 503' });

      // The page shows why, offers Retry and New battle, and no vote.
      render(() => <ArenaPageView {...vm} />);
      expect(screen.getByRole('region', { name: 'Model A' }).textContent).toContain(
        'The provider returned 503',
      );
      expect(screen.getByRole('region', { name: 'Model B' }).textContent).toContain(
        'The provider returned 503',
      );
      expect(screen.getByRole('button', { name: 'Retry' })).toBeTruthy();
      expect(screen.getByRole('button', { name: 'New battle' })).toBeTruthy();
      for (const label of VOTE_LABELS)
        expect(screen.queryByRole('button', { name: label })).toBeNull();

      // A vote is not available: nothing is sent, nothing is revealed.
      vm.onVote('model_a');
      await settle();
      expect(failing.votes).toEqual([]);
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.revealedModelA).toBeUndefined();

      // Retry asks again with the same prompt, as a new battle.
      screen.getByRole('button', { name: 'Retry' }).click();
      expect(failing.starts.map(s => s.prompt)).toEqual([PROMPT, PROMPT]);
      expect(vm.battle.phase).toBe('streaming');
      await settle();
      expect(vm.battle.phase).toBe('ended');

      // New battle returns to an empty, idle page.
      screen.getByRole('button', { name: 'New battle' }).click();
      expect(vm.battle.phase).toBe('idle');
      expect(vm.prompt).toBe('');
    });

    // Control: services that answer on both sides reach the vote.
    const answering = recordingServices(async () => BOTH_ANSWERS);
    await withVM(answering.services, { prompt: PROMPT }, async vm => {
      vm.onBattle();
      await settle();
      expect(vm.battle.phase).toBe('voting');
      expect(vm.battle.endA).toEqual({ kind: 'completed' });
      expect(vm.battle.endB).toEqual({ kind: 'completed' });
      cleanup();
      render(() => <ArenaPageView {...vm} />);
      for (const label of VOTE_LABELS)
        expect(screen.getByRole('button', { name: label })).toBeTruthy();
      expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
      vm.onVote('model_a');
      await settle();
      expect(answering.votes).toEqual(['model_a']);
      expect(vm.battle.phase).toBe('revealed');
    });
  });

  it('a_start_the_services_time_out_ends_both_sides_timed_out_with_retry', async () => {
    // The services report a time-out as a fetch bounded by AbortSignal.timeout
    // does: a rejection with a DOMException named TimeoutError.
    const { services, votes } = recordingServices(() =>
      Promise.reject(new DOMException('No answer within 120 s', 'TimeoutError')),
    );
    await withVM(services, { prompt: PROMPT }, async vm => {
      vm.onBattle();
      await settle();
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.endA).toEqual({ kind: 'timed-out', reason: 'No answer within 120 s' });
      expect(vm.battle.endB).toEqual({ kind: 'timed-out', reason: 'No answer within 120 s' });
      render(() => <ArenaPageView {...vm} />);
      expect(screen.getByRole('region', { name: 'Model A' }).textContent).toContain('Timed out');
      expect(screen.getByRole('button', { name: 'Retry' })).toBeTruthy();
      vm.onVote('tie');
      expect(votes).toEqual([]);
    });
  });

  it('the_page_s_own_bound_times_out_a_start_that_never_answers_and_aborts_it', async () => {
    vi.useFakeTimers();
    let signal: AbortSignal | undefined;
    const { services } = recordingServices((_request, s) => {
      signal = s;
      return new Promise(() => {}); // never answers, ignores the signal
    });
    await withVM(services, { prompt: PROMPT, timeoutMs: 5_000 }, async vm => {
      vm.onBattle();
      await vi.advanceTimersByTimeAsync(4_999);
      expect(vm.battle.phase).toBe('streaming');
      await vi.advanceTimersByTimeAsync(1);
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.endA?.kind).toBe('timed-out');
      expect(vm.battle.endB?.kind).toBe('timed-out');
      expect(signal?.aborted).toBe(true);
    });
  });

  it('one_side_that_fails_ends_the_battle_and_keeps_the_other_side_s_answer', async () => {
    const { services } = recordingServices(async () => ({
      responseA: '',
      responseB: 'It depends.',
      endA: { kind: 'failed', reason: 'The stream broke' },
    }));
    await withVM(services, { prompt: PROMPT }, async vm => {
      vm.onBattle();
      await settle();
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.endA).toEqual({ kind: 'failed', reason: 'The stream broke' });
      expect(vm.battle.endB).toEqual({ kind: 'completed' });
      render(() => <ArenaPageView {...vm} />);
      expect(screen.getByRole('region', { name: 'Model A' }).textContent).toContain(
        'The stream broke',
      );
      expect(screen.getByRole('region', { name: 'Model B' }).textContent).toContain('It depends.');
      expect(screen.getByRole('button', { name: 'Retry' })).toBeTruthy();
      expect(screen.queryByRole('button', { name: 'A is better' })).toBeNull();
    });
  });

  it('a_cancelled_battle_offers_new_battle_but_no_retry_and_drops_late_answers', async () => {
    let answer: (a: ArenaBattleAnswers) => void = () => {};
    let signal: AbortSignal | undefined;
    const { services, votes } = recordingServices((_request, s) => {
      signal = s;
      return new Promise(resolve => (answer = resolve));
    });
    await withVM(services, { prompt: PROMPT }, async vm => {
      vm.onBattle();
      vm.onCancel();
      expect(signal?.aborted).toBe(true);
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.endA).toEqual({ kind: 'cancelled' });
      expect(vm.battle.endB).toEqual({ kind: 'cancelled' });
      answer(BOTH_ANSWERS);
      await settle();
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.responseA).toBe('');
      render(() => <ArenaPageView {...vm} />);
      expect(screen.getByRole('region', { name: 'Model A' }).textContent).toContain('Cancelled');
      expect(screen.getByRole('button', { name: 'New battle' })).toBeTruthy();
      expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
      vm.onRetry();
      vm.onVote('model_b');
      expect(vm.battle.phase).toBe('ended');
      expect(votes).toEqual([]);
    });
  });

  it('a_retried_battle_ignores_the_answer_of_the_attempt_the_page_timed_out', async () => {
    vi.useFakeTimers();
    const pending: ((a: ArenaBattleAnswers) => void)[] = [];
    const { services } = recordingServices(
      () => new Promise(resolve => pending.push(resolve)), // ignores the signal
    );
    await withVM(services, { prompt: PROMPT, timeoutMs: 1_000 }, async vm => {
      vm.onBattle();
      await vi.advanceTimersByTimeAsync(1_000);
      expect(vm.battle.endA?.kind).toBe('timed-out');
      vm.onRetry();
      expect(vm.battle.phase).toBe('streaming');
      // The timed-out attempt's late answer (the same prompt) is not the retry's.
      pending[0]!({ responseA: 'stale', responseB: 'stale' });
      await vi.advanceTimersByTimeAsync(0);
      expect(vm.battle.phase).toBe('streaming');
      expect(vm.battle.responseA).toBe('');
      pending[1]!(BOTH_ANSWERS);
      await vi.advanceTimersByTimeAsync(0);
      expect(vm.battle.phase).toBe('voting');
      expect(vm.battle.responseA).toBe(BOTH_ANSWERS.responseA);
    });
  });

  it('an_answer_that_lands_in_the_tick_of_a_cancel_or_a_new_battle_is_dropped', async () => {
    const pending: ((a: ArenaBattleAnswers) => void)[] = [];
    const rejects: ((e: unknown) => void)[] = [];
    const { services } = recordingServices(
      () =>
        new Promise((resolve, reject) => {
          pending.push(resolve);
          rejects.push(reject);
        }),
    );
    await withVM(services, { prompt: PROMPT }, async vm => {
      // The answer settles, then the user cancels before it is handled.
      vm.onBattle();
      pending[0]!(BOTH_ANSWERS);
      vm.onCancel();
      await settle();
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.endA).toEqual({ kind: 'cancelled' });
      expect(vm.battle.responseA).toBe('');

      // An answer settles, then the user starts a new battle with the same
      // prompt before it is handled: it is not the new battle's answer.
      vm.onNewBattle();
      vm.onPromptInput(PROMPT);
      vm.onBattle();
      pending[1]!({ responseA: 'stale', responseB: 'stale' });
      vm.onNewBattle();
      vm.onPromptInput(PROMPT);
      vm.onBattle();
      await settle();
      expect(vm.battle.phase).toBe('streaming');
      expect(vm.battle.responseA).toBe('');
      rejects[1]!(new Error('too late'));
      pending[2]!(BOTH_ANSWERS);
      await settle();
      expect(vm.battle.phase).toBe('voting');
    });
  });

  it('a_streaming_battle_offers_cancel_beside_the_disabled_votes', async () => {
    let signal: AbortSignal | undefined;
    let answer: (a: ArenaBattleAnswers) => void = () => {};
    const { services } = recordingServices((_request, s) => {
      signal = s;
      return new Promise(resolve => (answer = resolve));
    });
    await withVM(services, { prompt: PROMPT }, async vm => {
      vm.onBattle();
      // Leave the root's first synchronous run, whose updates Solid batches,
      // so the rendered page follows each action at once.
      await settle();
      render(() => <ArenaPageView {...vm} />);
      for (const label of VOTE_LABELS) {
        const vote = screen.getByRole('button', { name: label }) as HTMLButtonElement;
        expect(vote.disabled).toBe(true);
        expect(vote.title).toBe('Waiting for both answers');
      }
      screen.getByRole('button', { name: 'Cancel' }).click();
      expect(signal?.aborted).toBe(true);
      expect(vm.battle.phase).toBe('ended');
      expect(vm.battle.endA).toEqual({ kind: 'cancelled' });
      expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
      expect(screen.queryByRole('button', { name: 'Retry' })).toBeNull();
      expect(screen.getByRole('button', { name: 'New battle' })).toBeTruthy();
      answer(BOTH_ANSWERS);
      await settle();
      expect(vm.battle.phase).toBe('ended');
    });

    // Control: a battle whose answers both arrived offers the vote, not Cancel.
    cleanup();
    await withVM(
      recordingServices(async () => BOTH_ANSWERS).services,
      { prompt: PROMPT },
      async vm => {
        vm.onBattle();
        await settle();
        render(() => <ArenaPageView {...vm} />);
        expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
        const vote = screen.getByRole('button', { name: 'A is better' }) as HTMLButtonElement;
        expect(vote.disabled).toBe(false);
      },
    );
  });

  it('retry_replays_the_ended_battle_s_prompt_and_settings', async () => {
    const { services, starts } = recordingServices(() =>
      Promise.reject(new Error('The provider returned 503')),
    );
    await withVM(
      services,
      { prompt: PROMPT, category: 'research', mode: 'low-cost', thinkingLevel: 'xthink' },
      async vm => {
        vm.onBattle();
        await settle();
        expect(vm.battle.phase).toBe('ended');
        // The user changes the settings after the battle ended…
        vm.onCategoryChange('deep-thinking');
        vm.onModeChange('high-effort');
        vm.onThinkingLevelChange('instant');
        // …and Retry still replays the battle as it started, and shows it.
        vm.onRetry();
        expect(starts).toEqual([
          { prompt: PROMPT, category: 'research', mode: 'low-cost', thinkingLevel: 'xthink' },
          { prompt: PROMPT, category: 'research', mode: 'low-cost', thinkingLevel: 'xthink' },
        ]);
        expect(vm.category).toBe('research');
        expect(vm.mode).toBe('low-cost');
        expect(vm.thinkingLevel).toBe('xthink');
        expect(vm.battle.phase).toBe('streaming');
      },
    );
  });
});
