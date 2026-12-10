/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard page's ViewModel (WTA-AREQ3): the chosen category,
 * language, task type and time range, the ratings its services read for
 * them, and the table's sort (specs/Design-System/WebUI/arena-leaderboard.md
 * ARENA-20..29). Choosing a category resets the language and the task type,
 * as both belong to the coding category's ratings.
 *
 * A read is in one of four states (ARENA-28, ARENA-29): `loading` while a
 * filter's first read runs, `error` when a read failed (with Retry, never
 * the empty board; rows from an earlier read of the same filter stay,
 * marked stale), `empty` when a read succeeded with no ratings, and `ready`.
 */

import type { ArenaCategory, ModelRating } from '@agent-harbor/rest-client';
import type { CodingTaskType } from '@agent-harbor/webui-shared/viewmodel/leaderboard-vm';
import { batch, createEffect, createMemo, createSignal, on } from 'solid-js';

import type {
  LeaderboardPageViewProps,
  LeaderboardSort,
  LeaderboardSortColumn,
  LeaderboardStatus,
  LeaderboardTimeRange,
} from './LeaderboardPageView';
import type { LeaderboardData, LeaderboardFilters, LeaderboardServices } from './services';

export interface LeaderboardPageOptions {
  category?: ArenaCategory;
  language?: string;
  taskType?: CodingTaskType;
  timeRange?: LeaderboardTimeRange;
  /** The table's initial sort; ELO descending by default (ARENA-22). */
  sort?: LeaderboardSort;
}

export type LeaderboardPageVM = LeaderboardPageViewProps;

const DEFAULT_SORT: LeaderboardSort = { column: 'elo', direction: 'descending' };

/** A column's first direction: numbers from the highest, names and ranks from the top. */
const FIRST_DIRECTION: Record<LeaderboardSortColumn, LeaderboardSort['direction']> = {
  rank: 'ascending',
  model: 'ascending',
  provider: 'ascending',
  elo: 'descending',
  battles: 'descending',
  winRate: 'descending',
  trend: 'descending',
};

const winRate = (rating: ModelRating) => (rating.battles > 0 ? rating.wins / rating.battles : 0);

/** A column's value of a row, for the sort. */
const VALUE: Record<LeaderboardSortColumn, (rating: ModelRating, rank: number) => number | string> =
  {
    rank: (_, rank) => rank,
    model: rating => rating.modelName,
    provider: rating => rating.provider,
    elo: rating => rating.elo,
    battles: rating => rating.battles,
    winRate,
    trend: rating => rating.trend,
  };

const filtersKey = (filters: LeaderboardFilters) =>
  [filters.category, filters.language, filters.taskType, filters.timeRange].join('\u0000');

const messageOf = (error: unknown) =>
  (error instanceof Error ? error.message : typeof error === 'string' ? error : '') ||
  'unavailable';

export function createLeaderboardPageVM(
  services: LeaderboardServices,
  options: LeaderboardPageOptions = {},
): LeaderboardPageVM {
  const [category, setCategory] = createSignal<ArenaCategory>(options.category ?? 'coding');
  const [language, setLanguage] = createSignal(options.language ?? 'all');
  const [taskType, setTaskType] = createSignal<CodingTaskType>(options.taskType ?? 'all');
  const [timeRange, setTimeRange] = createSignal<LeaderboardTimeRange>(options.timeRange ?? 'all');
  const [sort, setSort] = createSignal<LeaderboardSort>(options.sort ?? DEFAULT_SORT);

  const filters = createMemo(
    (): LeaderboardFilters => ({
      category: category(),
      language: language(),
      taskType: taskType(),
      timeRange: timeRange(),
    }),
    undefined,
    { equals: (a, b) => filtersKey(a) === filtersKey(b) },
  );

  // The last successful read of each filter, so a failed later read keeps its rows.
  const [reads, setReads] = createSignal<ReadonlyMap<string, LeaderboardData>>(new Map());
  // The newest failure, with the filter it was for. It stays while a retry
  // runs, so the banner, its focused Retry and the stale marking stay until
  // the retry answers (ARENA-29); it belongs to its filter only.
  const [failure, setFailure] = createSignal<{ key: string; message: string }>();
  // The filter whose read is running, if any.
  const [running, setRunning] = createSignal<string>();
  // Only the newest read may answer: a filter changed or a retry supersedes the rest.
  let generation = 0;
  const read = (wanted: LeaderboardFilters) => {
    const mine = ++generation;
    const key = filtersKey(wanted);
    setRunning(key);
    services.readLeaderboard(wanted).then(
      data =>
        mine === generation &&
        batch(() => {
          setReads(previous => new Map(previous).set(key, data));
          setFailure(undefined);
          setRunning(undefined);
        }),
      (reason: unknown) =>
        mine === generation &&
        batch(() => {
          setFailure({ key, message: messageOf(reason) });
          setRunning(undefined);
        }),
    );
  };
  createEffect(on(filters, read));

  const key = () => filtersKey(filters());
  const error = () => {
    const current = failure();
    return current?.key === key() ? current.message : undefined;
  };
  const earlier = () => reads().get(key());
  const status = (): LeaderboardStatus => {
    if (error() !== undefined) return 'error';
    const data = earlier();
    if (!data) return 'loading';
    return data.ratings.length === 0 ? 'empty' : 'ready';
  };

  /** Each model's rank: its place by ELO, highest first; equal ELOs keep the read's order (ARENA-22). */
  const ranks = createMemo(() => {
    const byElo = [...(earlier()?.ratings ?? [])].sort((a, b) => b.elo - a.elo);
    return new Map(byElo.map((rating, index) => [rating, index + 1]));
  });
  const rankOf = (rating: ModelRating) => ranks().get(rating) ?? 0;
  const sorted = createMemo(() => {
    const { column, direction } = sort();
    const value = VALUE[column];
    const sign = direction === 'ascending' ? 1 : -1;
    return [...(earlier()?.ratings ?? [])].sort((a, b) => {
      const x = value(a, rankOf(a));
      const y = value(b, rankOf(b));
      const order =
        typeof x === 'string' && typeof y === 'string' ? x.localeCompare(y) : Number(x) - Number(y);
      // Ties keep rank order, in either direction.
      return order !== 0 ? sign * order : rankOf(a) - rankOf(b);
    });
  });

  // The View's props, as getters so the View follows the state.
  return {
    get category() {
      return category();
    },
    get language() {
      return language();
    },
    get taskType() {
      return taskType();
    },
    get timeRange() {
      return timeRange();
    },
    get status() {
      return status();
    },
    get error() {
      return error();
    },
    get stale() {
      return error() !== undefined && (earlier()?.ratings.length ?? 0) > 0;
    },
    get retrying() {
      return error() !== undefined && running() === key();
    },
    get ratings() {
      return sorted();
    },
    rankOf,
    get sort() {
      return sort();
    },
    get totalBattles() {
      return earlier()?.totalBattles ?? 0;
    },
    get lastUpdated() {
      return earlier()?.lastUpdated ?? '';
    },
    onCategoryChange: next =>
      batch(() => {
        setCategory(next);
        setLanguage('all');
        setTaskType('all');
      }),
    onLanguageChange: setLanguage,
    onTaskTypeChange: setTaskType,
    onTimeRangeChange: setTimeRange,
    onSort: column =>
      setSort(current =>
        current.column === column
          ? {
              column,
              direction: current.direction === 'ascending' ? 'descending' : 'ascending',
            }
          : { column, direction: FIRST_DIRECTION[column] },
      ),
    onRetry: () => {
      if (running() !== key()) read(filters());
    },
  };
}
