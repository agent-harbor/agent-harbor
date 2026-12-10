/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena and leaderboard page ViewModels (WTA-AREQ3) over their stand-in
 * services: a battle runs idle → streaming → voting → revealed, a stale
 * battle's answers are dropped, and the leaderboard reads the chosen
 * category's ratings, a new category resetting the language.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import { createArenaPageVM } from '../arena/arena-page-vm';
import type { ArenaBattleAnswers, ArenaServices } from '../arena/services';
import { createLeaderboardPageVM } from '../leaderboard/leaderboard-page-vm';
import {
  CHAT_RATINGS,
  CODING_RATINGS,
  STAND_IN_LEADERBOARDS,
  TCP_UDP_ANSWER_A,
  createStandInArenaServices,
  createStandInLeaderboardServices,
} from '../../stand-ins/arena';

const settle = () => new Promise(done => setTimeout(done, 0));

/** A unique log file for one test; its path goes in the assertion messages. */
function writeTestLog(name: string, lines: string[]): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `leaderboard-vm-${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, `${lines.join('\n')}\n`);
  return `log: ${path}`;
}

describe('createArenaPageVM', () => {
  it('runs a battle through the services: streaming, voting, revealed', async () => {
    await createRoot(async dispose => {
      const vm = createArenaPageVM(createStandInArenaServices());
      vm.onBattle();
      expect(vm.battle.phase).toBe('idle'); // no prompt, no battle
      vm.onPromptInput('Which is faster?');
      vm.onBattle();
      expect(vm.battle.phase).toBe('streaming');
      await settle();
      expect(vm.battle.phase).toBe('voting');
      expect(vm.battle.responseA).toBe(TCP_UDP_ANSWER_A);
      vm.onVote('model_b');
      expect(vm.battle.phase).toBe('revealed');
      await settle();
      expect(vm.battle.revealedModelB).toBe('Claude Opus 4.6');
      expect(vm.battle.eloChangeB).toBe(12);
      vm.onNewBattle();
      expect(vm.prompt).toBe('');
      expect(vm.battle.phase).toBe('idle');
      dispose();
    });
  });

  it('drops the answers of a battle that was abandoned', async () => {
    await createRoot(async dispose => {
      let answer: (a: { responseA: string; responseB: string }) => void = () => {};
      const services: ArenaServices = {
        startBattle: () => new Promise(resolve => (answer = resolve)),
        vote: createStandInArenaServices().vote,
      };
      const vm = createArenaPageVM(services, { prompt: 'first' });
      vm.onBattle();
      vm.onNewBattle();
      answer({ responseA: 'late', responseB: 'late' });
      await settle();
      expect(vm.battle.phase).toBe('idle');
      dispose();
    });
  });
});

describe('a battle that does not complete (ArenaMode.md § When an answer does not complete)', () => {
  /** Services whose start the test settles: `answer` resolves it, `fail` rejects it. */
  function heldServices() {
    const held = {
      starts: 0,
      /** Each start's resolver, in order; `answer` settles the newest. */
      answers: [] as ((a: ArenaBattleAnswers) => void)[],
      answer: (_a: ArenaBattleAnswers) => {},
      fail: (_e: Error) => {},
      votes: 0,
    };
    const services: ArenaServices = {
      startBattle: () => {
        held.starts += 1;
        return new Promise((resolve, reject) => {
          held.answers.push(resolve);
          held.answer = resolve;
          held.fail = reject;
        });
      },
      vote: async result => {
        held.votes += 1;
        return createStandInArenaServices().vote(result);
      },
    };
    return { held, services };
  }

  it('a_battle_whose_start_fails_offers_retry_and_no_vote', async () => {
    const lines = ['services=startBattle rejects with "The provider answered 503"; then Retry'];
    await createRoot(async dispose => {
      const { held, services } = heldServices();
      const vm = createArenaPageVM(services, { prompt: 'Which is faster?' });
      vm.onBattle();
      held.fail(new Error('The provider answered 503'));
      await settle();
      lines.push(`battle=${JSON.stringify(vm.battle)}`);
      const log = writeTestLog('arena-start-fails', lines);
      expect(vm.battle.phase, log).toBe('ended');
      expect(vm.battle.endA, log).toEqual({ end: 'failed', reason: 'The provider answered 503' });
      expect(vm.battle.endB, log).toEqual({ end: 'failed', reason: 'The provider answered 503' });
      // No vote: the vote does nothing, nothing is revealed.
      vm.onVote('model_a');
      await settle();
      expect(vm.battle.phase, log).toBe('ended');
      expect(held.votes, log).toBe(0);
      expect(vm.battle.revealedModelA, log).toBeUndefined();
      // Retry asks again with the same prompt.
      vm.onRetry();
      expect(vm.battle.phase, log).toBe('streaming');
      expect(vm.battle.prompt, log).toBe('Which is faster?');
      expect(held.starts, log).toBe(2);
      // New battle returns to idle.
      vm.onNewBattle();
      expect(vm.battle.phase, log).toBe('idle');
      dispose();
    });
  });

  it('services that resolve both answers reach voting (control)', async () => {
    await createRoot(async dispose => {
      const { held, services } = heldServices();
      const vm = createArenaPageVM(services, { prompt: 'Which is faster?' });
      vm.onBattle();
      held.answer({ responseA: 'A', responseB: 'B' });
      await settle();
      const log = writeTestLog('arena-start-control', [`battle=${JSON.stringify(vm.battle)}`]);
      expect(vm.battle.phase, log).toBe('voting');
      expect(vm.battle.endA, log).toBeUndefined();
      dispose();
    });
  });

  it('a side that fails ends the battle with its reason; the other keeps its answer', async () => {
    await createRoot(async dispose => {
      const { held, services } = heldServices();
      const vm = createArenaPageVM(services, { prompt: 'Which is faster?' });
      vm.onBattle();
      held.answer({
        responseA: 'TCP is reliable.',
        responseB: '',
        failureB: { end: 'failed', reason: 'The session ended before the answer' },
      });
      await settle();
      const log = writeTestLog('arena-side-fails', [`battle=${JSON.stringify(vm.battle)}`]);
      expect(vm.battle.phase, log).toBe('ended');
      expect(vm.battle.responseA, log).toBe('TCP is reliable.');
      expect(vm.battle.endA, log).toBeUndefined();
      expect(vm.battle.endB, log).toEqual({
        end: 'failed',
        reason: 'The session ended before the answer',
      });
      dispose();
    });
  });

  it('a start that answers after the time-out ends the battle timed out and drops the late answers', async () => {
    vi.useFakeTimers();
    try {
      await createRoot(async dispose => {
        const { held, services } = heldServices();
        const vm = createArenaPageVM(services, { prompt: 'Which is faster?', timeoutMs: 1000 });
        vm.onBattle();
        await vi.advanceTimersByTimeAsync(1000);
        const lines = [`after the time-out: ${JSON.stringify(vm.battle)}`];
        held.answer({ responseA: 'late', responseB: 'late' });
        await vi.advanceTimersByTimeAsync(0);
        lines.push(`after a late answer: ${JSON.stringify(vm.battle)}`);
        const log = writeTestLog('arena-timed-out', lines);
        expect(vm.battle.phase, log).toBe('ended');
        expect(vm.battle.endA?.end, log).toBe('timed-out');
        expect(vm.battle.endB?.end, log).toBe('timed-out');
        expect(vm.battle.responseA, log).toBe('');
        // Retry is offered for a time-out.
        vm.onRetry();
        expect(vm.battle.phase, log).toBe('streaming');
        dispose();
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it('answers before the time-out stop it; a timed-out start answering during its retry is dropped', async () => {
    vi.useFakeTimers();
    try {
      await createRoot(async dispose => {
        const { held, services } = heldServices();
        const vm = createArenaPageVM(services, { prompt: 'Which is faster?', timeoutMs: 1000 });
        vm.onBattle();
        held.answer({ responseA: 'A', responseB: 'B' });
        await vi.advanceTimersByTimeAsync(2000);
        const lines = [`answered, then past the time-out: ${JSON.stringify(vm.battle)}`];
        // A second battle times out; its retry runs when the second start answers.
        vm.onNewBattle();
        vm.onPromptInput('Again?');
        vm.onBattle();
        await vi.advanceTimersByTimeAsync(1000);
        vm.onRetry();
        held.answers[1]!({ responseA: 'late', responseB: 'late' });
        await vi.advanceTimersByTimeAsync(0);
        lines.push(`the timed-out start answers during the retry: ${JSON.stringify(vm.battle)}`);
        const log = writeTestLog('arena-timer', lines);
        expect(lines[0], log).toContain('"phase":"voting"');
        expect(vm.battle.phase, log).toBe('streaming');
        expect(vm.battle.responseA, log).toBe('');
        // Disposing the page clears the running time-out.
        dispose();
        expect(vi.getTimerCount(), log).toBe(0);
      });
    } finally {
      vi.useRealTimers();
    }
  });

  it('a start that throws ends the battle failed', async () => {
    await createRoot(async dispose => {
      const services: ArenaServices = {
        startBattle: () => {
          throw new Error('The hub is not reachable');
        },
        vote: createStandInArenaServices().vote,
      };
      const vm = createArenaPageVM(services, { prompt: 'Which is faster?' });
      vm.onBattle();
      await settle();
      const log = writeTestLog('arena-throws', [`battle=${JSON.stringify(vm.battle)}`]);
      expect(vm.battle.phase, log).toBe('ended');
      expect(vm.battle.endA, log).toEqual({ end: 'failed', reason: 'The hub is not reachable' });
      dispose();
    });
  });

  it('a cancelled battle ends without a vote and offers no Retry', async () => {
    await createRoot(async dispose => {
      const { held, services } = heldServices();
      const vm = createArenaPageVM(services, { prompt: 'Which is faster?' });
      vm.onBattle();
      vm.onCancel();
      held.answer({ responseA: 'late', responseB: 'late' });
      await settle();
      const log = writeTestLog('arena-cancelled', [`battle=${JSON.stringify(vm.battle)}`]);
      expect(vm.battle.phase, log).toBe('ended');
      expect(vm.battle.endA?.end, log).toBe('cancelled');
      expect(vm.battle.responseA, log).toBe('');
      vm.onRetry();
      expect(vm.battle.phase, log).toBe('ended');
      expect(held.starts, log).toBe(1);
      dispose();
    });
  });
});

describe('createLeaderboardPageVM', () => {
  it('reads the chosen category; a new category resets the language', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(createStandInLeaderboardServices(), {
        category: 'coding',
        language: 'rust',
      });
      await settle();
      expect(vm.ratings).toEqual(CODING_RATINGS);
      vm.onCategoryChange('chat');
      expect(vm.language).toBe('all');
      await settle();
      expect(vm.ratings).toEqual(CHAT_RATINGS);
      dispose();
    });
  });

  it('a_failed_leaderboard_read_is_an_error_not_an_empty_board', async () => {
    const log = writeTestLog('failed-read', [
      'services=the first read rejects; a retry resolves; a later retry rejects; then a stale read of an empty board',
      'expected=error with Retry, never empty; the banner stays while a retry runs; earlier rows stay, marked stale',
    ]);
    await createRoot(async dispose => {
      let fail = true;
      let reads = 0;
      const vm = createLeaderboardPageVM(
        {
          readLeaderboard: async () => {
            reads += 1;
            if (fail) throw new Error('The arena is unavailable');
            return STAND_IN_LEADERBOARDS.coding!;
          },
        },
        { category: 'coding' },
      );
      expect(vm.status, log).toBe('loading');
      await settle();
      // The first read failed: the error with Retry, never the empty board.
      expect(vm.status, log).toBe('error');
      expect(vm.error, log).toBe('The arena is unavailable');
      expect(vm.ratings, log).toEqual([]);
      expect(vm.stale, log).toBe(false);

      fail = false;
      vm.onRetry();
      expect(reads, log).toBe(2);
      // The banner stays, its Retry busy, until the retry answers.
      expect(vm.status, log).toBe('error');
      expect(vm.retrying, log).toBe(true);
      // A second click while it runs reads nothing more.
      vm.onRetry();
      expect(reads, log).toBe(2);
      await settle();
      expect(vm.status, log).toBe('ready');
      expect(vm.retrying, log).toBe(false);
      expect(vm.ratings, log).toEqual(CODING_RATINGS);

      // A later read that fails keeps the earlier rows, marked stale, also while it retries.
      fail = true;
      vm.onTimeRangeChange('30d');
      await settle();
      vm.onTimeRangeChange('all');
      await settle();
      expect(vm.status, log).toBe('error');
      expect(vm.ratings, log).toEqual(CODING_RATINGS);
      expect(vm.stale, log).toBe(true);
      expect(vm.lastUpdated, log).toBe(STAND_IN_LEADERBOARDS.coding!.lastUpdated);
      vm.onRetry();
      expect([vm.status, vm.stale, vm.retrying], log).toEqual(['error', true, true]);
      await settle();
      expect([vm.status, vm.stale, vm.retrying], log).toEqual(['error', true, false]);
      dispose();
    });
    // Control: a read that resolves with no ratings is the empty board.
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(createStandInLeaderboardServices({ empty: true }));
      await settle();
      expect(vm.status, log).toBe('empty');
      expect(vm.error, log).toBeUndefined();
      dispose();
    });
    // An empty earlier read is not stale rows: no rows are promised under the banner.
    await createRoot(async dispose => {
      let fail = false;
      const vm = createLeaderboardPageVM({
        readLeaderboard: async () => {
          if (fail) throw new Error('');
          return { ratings: [], totalBattles: 0, lastUpdated: '' };
        },
      });
      await settle();
      fail = true;
      vm.onRetry();
      await settle();
      expect([vm.status, vm.stale, vm.error], log).toEqual(['error', false, 'unavailable']);
      dispose();
    });
  });

  it('sorts by ELO descending by default, by a chosen column, ties in rank order (ARENA-22)', async () => {
    const log = writeTestLog('sort', [
      'stand-in coding ratings; Win rate, Model; tied battles; a read out of ELO order',
    ]);
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(createStandInLeaderboardServices(), {
        category: 'coding',
      });
      await settle();
      expect(vm.sort).toEqual({ column: 'elo', direction: 'descending' });
      const ranks = new Map(vm.ratings.map(r => [r.modelId, vm.rankOf(r)]));
      expect([...ranks.values()]).toEqual(CODING_RATINGS.map((_, i) => i + 1));

      vm.onSort('winRate');
      expect(vm.sort).toEqual({ column: 'winRate', direction: 'descending' });
      const rate = (r: (typeof CODING_RATINGS)[number]) => (r.battles ? r.wins / r.battles : 0);
      const rates = vm.ratings.map(rate);
      expect(rates).toEqual([...rates].sort((a, b) => b - a));
      // A row keeps its rank (its ELO place) whatever the sort.
      for (const r of vm.ratings) expect(vm.rankOf(r)).toBe(ranks.get(r.modelId));

      vm.onSort('winRate');
      expect(vm.sort.direction).toBe('ascending');
      expect(vm.ratings.map(rate)).toEqual([...rates].reverse().sort((a, b) => a - b));

      vm.onSort('model');
      expect(vm.sort).toEqual({ column: 'model', direction: 'ascending' });
      expect(vm.ratings.map(r => r.modelName)).toEqual(
        [...CODING_RATINGS.map(r => r.modelName)].sort((a, b) => a.localeCompare(b)),
      );
      dispose();
    });
    // Ties keep rank order, in either direction.
    await createRoot(async dispose => {
      const tied = CODING_RATINGS.slice(0, 3).map(r => ({ ...r, battles: 100 }));
      const vm = createLeaderboardPageVM(
        {
          readLeaderboard: async () => ({ ratings: tied, totalBattles: 300, lastUpdated: '' }),
        },
        { category: 'coding' },
      );
      await settle();
      vm.onSort('battles');
      expect(
        vm.ratings.map(r => vm.rankOf(r)),
        log,
      ).toEqual([1, 2, 3]);
      vm.onSort('battles');
      expect(
        vm.ratings.map(r => vm.rankOf(r)),
        log,
      ).toEqual([1, 2, 3]);
      dispose();
    });
    // A read out of ELO order: the rank is still the ELO place.
    await createRoot(async dispose => {
      const shuffled = [CODING_RATINGS[2]!, CODING_RATINGS[0]!, CODING_RATINGS[1]!];
      const vm = createLeaderboardPageVM({
        readLeaderboard: async () => ({ ratings: shuffled, totalBattles: 0, lastUpdated: '' }),
      });
      await settle();
      expect(
        vm.ratings.map(r => r.modelId),
        log,
      ).toEqual(CODING_RATINGS.slice(0, 3).map(r => r.modelId));
      expect(
        shuffled.map(r => vm.rankOf(r)),
        log,
      ).toEqual([3, 1, 2]);
      dispose();
    });
  });

  it('filters coding by task type, which a new category resets (ARENA-21)', async () => {
    writeTestLog('task-type', ["services recording each read's category/taskType"]);
    await createRoot(async dispose => {
      const seen: string[] = [];
      const vm = createLeaderboardPageVM(
        {
          readLeaderboard: async filters => {
            seen.push(`${filters.category}/${filters.taskType}`);
            return STAND_IN_LEADERBOARDS.coding!;
          },
        },
        { category: 'coding' },
      );
      await settle();
      vm.onTaskTypeChange('bug-fix');
      await settle();
      expect(vm.taskType).toBe('bug-fix');
      vm.onCategoryChange('research');
      await settle();
      expect(vm.taskType).toBe('all');
      expect(seen).toEqual(['coding/all', 'coding/bug-fix', 'research/all']);
      dispose();
    });
  });

  it('shows no ratings when there are none', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(createStandInLeaderboardServices({ empty: true }));
      await settle();
      expect(vm.ratings).toEqual([]);
      expect(vm.totalBattles).toBe(0);
      dispose();
    });
  });
});
