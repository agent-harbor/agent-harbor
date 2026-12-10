/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard page ViewModel (arena-leaderboard.md): its read states
 * (ARENA-28, ARENA-29: a read that fails is an error with Retry, never the
 * empty board; rows an earlier read returned stay, marked stale; only a read
 * that succeeds with no ratings is the empty state), the table's sort
 * (ARENA-22) and the task-type filter (ARENA-21).
 */

import type { ModelRating } from '@agent-harbor/rest-client';
import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { CODING_RATINGS } from '../../../stand-ins/arena';
import { createLeaderboardPageVM } from '../leaderboard-page-vm';
import type { LeaderboardData, LeaderboardFilters, LeaderboardServices } from '../services';

const settle = () => new Promise(resolve => setTimeout(resolve, 0));

const CODING: LeaderboardData = {
  ratings: CODING_RATINGS,
  totalBattles: 2203,
  lastUpdated: '2026-04-16 10:30 UTC',
};

/** Services that answer each read with the next scripted outcome. */
function scripted(outcomes: Array<LeaderboardData | Error>): {
  services: LeaderboardServices;
  reads: LeaderboardFilters[];
} {
  const reads: LeaderboardFilters[] = [];
  return {
    reads,
    services: {
      readLeaderboard: async filters => {
        reads.push(filters);
        const next = outcomes.shift();
        if (next === undefined) throw new Error('no scripted outcome left');
        if (next instanceof Error) throw next;
        return next;
      },
    },
  };
}

const names = (rows: ReadonlyArray<{ rating: ModelRating }>) => rows.map(r => r.rating.modelName);

describe('createLeaderboardPageVM read states', () => {
  it('a_failed_leaderboard_read_is_an_error_not_an_empty_board', async () => {
    await createRoot(async dispose => {
      // The first read rejects: the error state with Retry, no rows, not empty.
      const first = scripted([new Error('502 Bad Gateway'), CODING, new Error('timed out')]);
      const vm = createLeaderboardPageVM(first.services);
      expect(vm.status).toBe('loading');
      await settle();
      expect(vm.status).toBe('error');
      expect(vm.error).toContain('502 Bad Gateway');
      expect(vm.rows).toEqual([]);
      expect(vm.stale).toBe(false);

      // Retry reads the same filters again; this time it succeeds.
      vm.onRetry();
      await settle();
      expect(first.reads).toHaveLength(2);
      expect(first.reads[1]).toEqual(first.reads[0]);
      expect(vm.status).toBe('ready');
      expect(vm.error).toBeUndefined();
      expect(names(vm.rows)).toEqual(CODING_RATINGS.map(r => r.modelName));

      // A later read of the same filters rejects: the earlier rows stay,
      // marked stale with their "Last updated" time, under the error.
      vm.onRetry();
      await settle();
      expect(vm.status).toBe('error');
      expect(vm.error).toContain('timed out');
      expect(vm.stale).toBe(true);
      expect(names(vm.rows)).toEqual(CODING_RATINGS.map(r => r.modelName));
      expect(vm.lastUpdated).toBe(CODING.lastUpdated);
      expect(vm.totalBattles).toBe(CODING.totalBattles);
      dispose();
    });

    // Control: a read that resolves with no ratings is the empty state.
    await createRoot(async dispose => {
      const empty = scripted([{ ratings: [], totalBattles: 0, lastUpdated: '' }]);
      const vm = createLeaderboardPageVM(empty.services);
      await settle();
      expect(vm.status).toBe('empty');
      expect(vm.error).toBeUndefined();
      expect(vm.stale).toBe(false);
      expect(vm.rows).toEqual([]);
      dispose();
    });
  });
});

/** A rating with only the figures a test names. */
function rating(modelName: string, elo: number, wins: number, battles: number): ModelRating {
  return {
    modelId: modelName.toLowerCase(),
    modelName,
    provider: 'Provider',
    elo,
    battles,
    wins,
    losses: battles - wins,
    ties: 0,
    trend: 0,
  };
}

describe('createLeaderboardPageVM read states, further cases', () => {
  it("shows skeleton state, not another filter's rows, while a new filter's first read runs", async () => {
    await createRoot(async dispose => {
      let answerChat: (data: LeaderboardData) => void = () => {};
      const services: LeaderboardServices = {
        readLeaderboard: filters =>
          filters.category === 'chat'
            ? new Promise(resolve => (answerChat = resolve))
            : Promise.resolve(CODING),
      };
      const vm = createLeaderboardPageVM(services);
      await settle();
      expect(vm.status).toBe('ready');
      vm.onCategoryChange('chat');
      expect(vm.status).toBe('loading');
      expect(vm.rows).toEqual([]);
      // Back to coding: its earlier rows show at once while it reads again.
      vm.onCategoryChange('coding');
      expect(vm.status).toBe('ready');
      expect(vm.rows).toHaveLength(CODING_RATINGS.length);
      // The chat answer arrives after the user left chat: it is dropped.
      answerChat({ ratings: [rating('Late', 1600, 1, 2)], totalBattles: 2, lastUpdated: 'x' });
      await settle();
      expect(vm.category).toBe('coding');
      expect(names(vm.rows)).toEqual(CODING_RATINGS.map(r => r.modelName));
      dispose();
    });
  });

  it('keeps the banner and the stale marking while a retry of a failed filter runs', async () => {
    await createRoot(async dispose => {
      let fail = false;
      let hold: (data: LeaderboardData) => void = () => {};
      let held = false;
      const services: LeaderboardServices = {
        readLeaderboard: () => {
          if (held) return new Promise(resolve => (hold = resolve));
          return fail ? Promise.reject(new Error('timed out')) : Promise.resolve(CODING);
        },
      };
      const vm = createLeaderboardPageVM(services);
      await settle();
      fail = true;
      vm.onRetry();
      await settle();
      expect(vm.status).toBe('error');
      expect(vm.stale).toBe(true);
      // The retry hangs: the earlier rows stay under the banner, still stale.
      held = true;
      vm.onRetry();
      await settle();
      expect(vm.status).toBe('error');
      expect(vm.stale).toBe(true);
      expect(vm.error).toContain('timed out');
      // Leaving the filter and coming back does not make them current either.
      vm.onTimeRangeChange('7d');
      vm.onTimeRangeChange('all');
      expect(vm.status).toBe('error');
      expect(vm.stale).toBe(true);
      // Only a read that succeeds clears the failure.
      hold(CODING);
      await settle();
      expect(vm.status).toBe('ready');
      expect(vm.stale).toBe(false);
      expect(vm.error).toBeUndefined();
      dispose();
    });
  });

  it('treats a service that throws as a failed read', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM({
        readLeaderboard: () => {
          throw new Error('no route');
        },
      });
      await settle();
      expect(vm.status).toBe('error');
      expect(vm.error).toContain('no route');
      dispose();
    });
  });

  it('a failed re-read of a filter that was empty is an error, not the empty state', async () => {
    await createRoot(async dispose => {
      const { services } = scripted([
        { ratings: [], totalBattles: 0, lastUpdated: '' },
        new Error('offline'),
      ]);
      const vm = createLeaderboardPageVM(services);
      await settle();
      expect(vm.status).toBe('empty');
      vm.onRetry();
      await settle();
      expect(vm.status).toBe('error');
      expect(vm.stale).toBe(false);
      dispose();
    });
  });
});

describe('createLeaderboardPageVM sort (ARENA-22)', () => {
  const TIES: LeaderboardData = {
    // Read in ELO order; B and C share a win rate, D has the best.
    ratings: [
      rating('A', 1700, 6, 10),
      rating('B', 1650, 5, 10),
      rating('C', 1600, 5, 10),
      rating('D', 1550, 9, 10),
    ],
    totalBattles: 40,
    lastUpdated: 'now',
  };

  it('opens on ELO descending with ranks 1 first', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(scripted([TIES]).services);
      await settle();
      expect(vm.sort).toEqual({ column: 'elo', direction: 'descending' });
      expect(vm.rows.map(r => [r.rank, r.rating.modelName])).toEqual([
        [1, 'A'],
        [2, 'B'],
        [3, 'C'],
        [4, 'D'],
      ]);
      dispose();
    });
  });

  it('sorts by a chosen column, keeps each rank, and ties keep rank order', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(scripted([TIES]).services);
      await settle();
      vm.onSort('winRate');
      expect(vm.sort).toEqual({ column: 'winRate', direction: 'descending' });
      expect(vm.rows.map(r => [r.rank, r.rating.modelName])).toEqual([
        [4, 'D'],
        [1, 'A'],
        [2, 'B'],
        [3, 'C'],
      ]);
      // The same header again flips the direction; the tie still keeps rank order.
      vm.onSort('winRate');
      expect(vm.sort.direction).toBe('ascending');
      expect(names(vm.rows)).toEqual(['B', 'C', 'A', 'D']);
      // A text column starts A to Z.
      vm.onSort('model');
      expect(vm.sort).toEqual({ column: 'model', direction: 'ascending' });
      expect(names(vm.rows)).toEqual(['A', 'B', 'C', 'D']);
      dispose();
    });
  });

  it('ranks by ELO even when the read is in another order; equal ELO keeps the read order', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(
        scripted([
          {
            ratings: [
              rating('Low', 1400, 1, 2),
              rating('Hi1', 1600, 1, 2),
              rating('Hi2', 1600, 1, 2),
            ],
            totalBattles: 6,
            lastUpdated: 'now',
          },
        ]).services,
      );
      await settle();
      expect(vm.rows.map(r => [r.rank, r.rating.modelName])).toEqual([
        [1, 'Hi1'],
        [2, 'Hi2'],
        [3, 'Low'],
      ]);
      dispose();
    });
  });

  it('opens on the sort a story asks for', async () => {
    await createRoot(async dispose => {
      const vm = createLeaderboardPageVM(scripted([CODING]).services, {
        sort: { column: 'winRate', direction: 'descending' },
      });
      await settle();
      // Qwen 3, rank 7 by ELO, has the stand-in's best win rate.
      expect(vm.rows[0]).toMatchObject({ rank: 7, rating: { modelName: 'Qwen 3' } });
      dispose();
    });
  });
});

describe('createLeaderboardPageVM task-type filter (ARENA-21)', () => {
  it('reads the chosen task type; a new category resets it, with one read', async () => {
    await createRoot(async dispose => {
      const { services, reads } = scripted([CODING, CODING, CODING]);
      const vm = createLeaderboardPageVM(services, { language: 'rust' });
      await settle();
      expect(vm.taskType).toBe('all');
      vm.onTaskTypeChange('bug-fix');
      await settle();
      expect(reads[1]).toEqual({
        category: 'coding',
        language: 'rust',
        taskType: 'bug-fix',
        questionComplexity: 'all',
        researchType: 'all',
        timeRange: 'all',
      });
      vm.onCategoryChange('research');
      await settle();
      expect(vm.taskType).toBe('all');
      expect(vm.language).toBe('all');
      expect(reads).toHaveLength(3);
      expect(reads[2]).toEqual({
        category: 'research',
        language: 'all',
        taskType: 'all',
        questionComplexity: 'all',
        researchType: 'all',
        timeRange: 'all',
      });
      dispose();
    });
  });
});

describe('createLeaderboardPageVM chat and research filters (ARENA-21)', () => {
  it('reads the chosen question complexity and research type; a new category resets both', async () => {
    await createRoot(async dispose => {
      const { services, reads } = scripted([CODING, CODING, CODING, CODING, CODING]);
      const vm = createLeaderboardPageVM(services, { category: 'chat' });
      await settle();
      expect(vm.questionComplexity).toBe('all');
      vm.onQuestionComplexityChange('analysis');
      await settle();
      expect(reads[1]).toMatchObject({ category: 'chat', questionComplexity: 'analysis' });

      vm.onCategoryChange('research');
      await settle();
      expect(vm.questionComplexity).toBe('all');
      expect(vm.researchType).toBe('all');
      expect(reads).toHaveLength(3);
      expect(reads[2]).toMatchObject({ category: 'research', questionComplexity: 'all' });

      vm.onResearchTypeChange('competitive-analysis');
      await settle();
      expect(reads[3]).toEqual({
        category: 'research',
        language: 'all',
        taskType: 'all',
        questionComplexity: 'all',
        researchType: 'competitive-analysis',
        timeRange: 'all',
      });

      vm.onCategoryChange('chat');
      await settle();
      expect(vm.researchType).toBe('all');
      expect(reads).toHaveLength(5);
      expect(reads[4]).toMatchObject({ category: 'chat', researchType: 'all' });
      dispose();
    });
  });

  it("keeps each research type's rows apart: a new type's first read shows skeleton rows", async () => {
    await createRoot(async dispose => {
      let release: (data: LeaderboardData) => void = () => {};
      const services: LeaderboardServices = {
        readLeaderboard: filters =>
          filters.researchType === 'all'
            ? Promise.resolve(CODING)
            : new Promise<LeaderboardData>(resolve => {
                release = resolve;
              }),
      };
      const vm = createLeaderboardPageVM(services, { category: 'research' });
      await settle();
      expect(vm.status).toBe('ready');
      vm.onResearchTypeChange('literature-review');
      expect(vm.status).toBe('loading');
      expect(vm.rows).toEqual([]);
      release({ ...CODING, ratings: [] });
      await settle();
      expect(vm.status).toBe('empty');
      dispose();
    });
  });
});
