/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The arena and leaderboard page ViewModels (WTA-AREQ3) over their stand-in
 * services: a battle runs idle → streaming → voting → revealed, a stale
 * battle's answers are dropped, and the leaderboard reads the chosen
 * category's ratings, a new category resetting the language.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { createArenaPageVM } from '../arena/arena-page-vm';
import type { ArenaServices } from '../arena/services';
import { createLeaderboardPageVM } from '../leaderboard/leaderboard-page-vm';
import {
  CHAT_RATINGS,
  CODING_RATINGS,
  STAND_IN_LEADERBOARDS,
  TCP_UDP_ANSWER_A,
  createStandInArenaServices,
  createStandInLeaderboardServices,
} from '../../stand-ins/arena';

const settle = () => new Promise(resolve => setTimeout(resolve, 0));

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
      expect(vm.status).toBe('loading');
      await settle();
      // The first read failed: the error with Retry, never the empty board.
      expect(vm.status).toBe('error');
      expect(vm.error).toBe('The arena is unavailable');
      expect(vm.ratings).toEqual([]);
      expect(vm.stale).toBe(false);

      fail = false;
      vm.onRetry();
      expect(reads).toBe(2);
      expect(vm.status).toBe('loading');
      await settle();
      expect(vm.status).toBe('ready');
      expect(vm.ratings).toEqual(CODING_RATINGS);

      // A later read that fails keeps the earlier rows, marked stale.
      fail = true;
      vm.onRetry();
      // While it runs, the earlier rows stay (skeletons only for a filter's first read).
      expect(vm.status).toBe('ready');
      await settle();
      expect(vm.status).toBe('error');
      expect(vm.ratings).toEqual(CODING_RATINGS);
      expect(vm.stale).toBe(true);
      expect(vm.lastUpdated).toBe(STAND_IN_LEADERBOARDS.coding!.lastUpdated);
      dispose();
    });
    // Control: a read that resolves with no ratings is the empty board.
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(createStandInLeaderboardServices({ empty: true }));
      await settle();
      expect(vm.status).toBe('empty');
      expect(vm.error).toBeUndefined();
      dispose();
    });
  });

  it('sorts by ELO descending by default, by a chosen column, ties in rank order (ARENA-22)', async () => {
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
      expect(vm.ratings.map(r => vm.rankOf(r))).toEqual([1, 2, 3]);
      vm.onSort('battles');
      expect(vm.ratings.map(r => vm.rankOf(r))).toEqual([1, 2, 3]);
      dispose();
    });
  });

  it('filters coding by task type, which a new category resets (ARENA-21)', async () => {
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
