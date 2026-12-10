/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard page's ViewModel (WTA-AREQ3): the chosen category, the
 * filters that category offers (ARENA-21: coding's language and task type,
 * chat's question complexity, research's research type) and the time range,
 * the ratings its services read for them, and the table's sort. Choosing a
 * category resets every category's own filters, as each belongs to its
 * category's ratings.
 *
 * A read is in one of four states (arena-leaderboard.md ARENA-28, ARENA-29):
 * `loading` while the first read of a filter runs, `error` when a read fails
 * (with Retry; the rows an earlier read of the same filter returned stay,
 * marked stale), `empty` only when a read succeeded with no ratings, and
 * `ready` with the rows.
 */

import type { ArenaCategory } from '@agent-harbor/rest-client';
import type {
  ChatQuestionComplexity,
  CodingTaskType,
  ResearchType,
} from '@agent-harbor/webui-shared/viewmodel/leaderboard-vm';
import { batch, createComputed, createMemo, createSignal, onCleanup, untrack } from 'solid-js';

import type {
  LeaderboardPageViewProps,
  LeaderboardStatus,
  LeaderboardTimeRange,
} from './LeaderboardPageView';
import {
  DEFAULT_LEADERBOARD_SORT,
  nextSort,
  rankRatings,
  sortRows,
  type LeaderboardSort,
} from './leaderboard-rows';
import type { LeaderboardData, LeaderboardFilters, LeaderboardServices } from './services';

export interface LeaderboardPageOptions {
  category?: ArenaCategory;
  language?: string;
  taskType?: CodingTaskType;
  questionComplexity?: ChatQuestionComplexity;
  researchType?: ResearchType;
  timeRange?: LeaderboardTimeRange;
  sort?: LeaderboardSort;
}

/** What the page shows for the current filters. */
interface ReadView {
  status: LeaderboardStatus;
  /** The data shown: this read's, or an earlier read's of the same filters. */
  data: LeaderboardData | undefined;
  /** True when `data` is an earlier read's and the latest read failed. */
  stale: boolean;
  error: string | undefined;
}

const LOADING: ReadView = { status: 'loading', data: undefined, stale: false, error: undefined };

/** One filter set's cache key. */
function filtersKey(filters: LeaderboardFilters): string {
  return JSON.stringify([
    filters.category,
    filters.language,
    filters.taskType,
    filters.questionComplexity,
    filters.researchType,
    filters.timeRange,
  ]);
}

function errorMessage(error: unknown): string {
  if (error instanceof Error && error.message) return error.message;
  const text = String(error);
  return text && text !== '[object Object]' ? text : 'unknown error';
}

/** The state of a read that succeeded. */
function settled(data: LeaderboardData): ReadView {
  return {
    status: data.ratings.length > 0 ? 'ready' : 'empty',
    data,
    stale: false,
    error: undefined,
  };
}

/** The state of a failed read: the error, over an earlier read's rows if any. */
function failed(earlier: LeaderboardData | undefined, error: string): ReadView {
  return {
    status: 'error',
    data: earlier,
    stale: earlier !== undefined && earlier.ratings.length > 0,
    error,
  };
}

export type LeaderboardPageVM = LeaderboardPageViewProps;

export function createLeaderboardPageVM(
  services: LeaderboardServices,
  options: LeaderboardPageOptions = {},
): LeaderboardPageVM {
  const [category, setCategory] = createSignal<ArenaCategory>(options.category ?? 'coding');
  const [language, setLanguage] = createSignal(options.language ?? 'all');
  const [taskType, setTaskType] = createSignal<CodingTaskType>(options.taskType ?? 'all');
  const [questionComplexity, setQuestionComplexity] = createSignal<ChatQuestionComplexity>(
    options.questionComplexity ?? 'all',
  );
  const [researchType, setResearchType] = createSignal<ResearchType>(options.researchType ?? 'all');
  const [timeRange, setTimeRange] = createSignal<LeaderboardTimeRange>(options.timeRange ?? 'all');
  const [sort, setSort] = createSignal<LeaderboardSort>(options.sort ?? DEFAULT_LEADERBOARD_SORT);
  const [view, setView] = createSignal<ReadView>(LOADING);

  // Each filter set's last successful read: a later read of the same filters
  // shows it while it runs, and keeps it (stale) when it fails. Another
  // filter's rows are never shown in this one's place.
  const lastGood = new Map<string, LeaderboardData>();
  // Each filter set's failure since its last successful read: while a retry
  // (or a return to the filter) reads again, the banner and the stale marking
  // stay, so earlier rows never pass for current ones (ARENA-29).
  const lastFailure = new Map<string, string>();
  // Only the latest read may settle the view: an answer to filters the user
  // has since left, or that arrives after the page is gone, is dropped.
  let latest = 0;
  onCleanup(() => {
    latest = -1;
  });

  function read(filters: LeaderboardFilters): void {
    const seq = ++latest;
    const key = filtersKey(filters);
    const earlier = lastGood.get(key);
    const failure = lastFailure.get(key);
    if (!earlier) setView(LOADING);
    else if (failure !== undefined) setView(failed(earlier, failure));
    else setView(settled(earlier));
    // A service that throws instead of rejecting is a failed read too.
    new Promise<LeaderboardData>(resolve => resolve(services.readLeaderboard(filters))).then(
      data => {
        if (seq !== latest) return;
        lastGood.set(key, data);
        lastFailure.delete(key);
        setView(settled(data));
      },
      (error: unknown) => {
        if (seq !== latest) return;
        const message = errorMessage(error);
        lastFailure.set(key, message);
        setView(failed(earlier, message));
      },
    );
  }

  const filters = (): LeaderboardFilters => ({
    category: category(),
    language: language(),
    taskType: taskType(),
    questionComplexity: questionComplexity(),
    researchType: researchType(),
    timeRange: timeRange(),
  });
  // Read whenever a filter changes (and once now).
  createComputed(() => {
    const next = filters();
    untrack(() => read(next));
  });

  const rows = createMemo(() => sortRows(rankRatings(view().data?.ratings ?? []), sort()));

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
    get questionComplexity() {
      return questionComplexity();
    },
    get researchType() {
      return researchType();
    },
    get timeRange() {
      return timeRange();
    },
    get status() {
      return view().status;
    },
    get stale() {
      return view().stale;
    },
    get error() {
      return view().error;
    },
    get rows() {
      return rows();
    },
    get sort() {
      return sort();
    },
    get totalBattles() {
      return view().data?.totalBattles ?? 0;
    },
    get lastUpdated() {
      return view().data?.lastUpdated ?? '';
    },
    // One read for the new category, not one per reset filter.
    onCategoryChange: next =>
      batch(() => {
        setCategory(next);
        setLanguage('all');
        setTaskType('all');
        setQuestionComplexity('all');
        setResearchType('all');
      }),
    onLanguageChange: setLanguage,
    onTaskTypeChange: setTaskType,
    onQuestionComplexityChange: setQuestionComplexity,
    onResearchTypeChange: setResearchType,
    onTimeRangeChange: setTimeRange,
    onSort: column => setSort(current => nextSort(current, column)),
    onRetry: () => read(untrack(filters)),
  };
}
