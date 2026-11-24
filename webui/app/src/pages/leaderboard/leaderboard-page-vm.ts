/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard page's ViewModel (WTA-AREQ3): the chosen category, language
 * and time range, and the ratings its services read for them. Choosing a
 * category resets the language, as a language belongs to the coding
 * category's ratings.
 */

import type { ArenaCategory } from '@agent-harbor/rest-client';
import { createResource, createSignal } from 'solid-js';

import type { LeaderboardPageViewProps, LeaderboardTimeRange } from './LeaderboardPageView';
import type { LeaderboardData, LeaderboardServices } from './services';

export interface LeaderboardPageOptions {
  category?: ArenaCategory;
  language?: string;
  timeRange?: LeaderboardTimeRange;
}

const EMPTY: LeaderboardData = { ratings: [], totalBattles: 0, lastUpdated: '' };

export type LeaderboardPageVM = LeaderboardPageViewProps;

export function createLeaderboardPageVM(
  services: LeaderboardServices,
  options: LeaderboardPageOptions = {},
): LeaderboardPageVM {
  const [category, setCategory] = createSignal<ArenaCategory>(options.category ?? 'coding');
  const [language, setLanguage] = createSignal(options.language ?? 'all');
  const [timeRange, setTimeRange] = createSignal<LeaderboardTimeRange>(options.timeRange ?? 'all');
  const [data] = createResource(
    () => ({ category: category(), language: language(), timeRange: timeRange() }),
    filters => services.readLeaderboard(filters),
  );
  const current = () => (data.state === 'ready' ? data() : (data.latest ?? EMPTY));

  // The View's props, as getters so the View follows the state.
  return {
    get category() {
      return category();
    },
    get language() {
      return language();
    },
    get timeRange() {
      return timeRange();
    },
    get ratings() {
      return current().ratings;
    },
    get totalBattles() {
      return current().totalBattles;
    },
    get lastUpdated() {
      return current().lastUpdated;
    },
    onCategoryChange: next => {
      setCategory(next);
      setLanguage('all');
    },
    onLanguageChange: setLanguage,
    onTimeRangeChange: setTimeRange,
  };
}
