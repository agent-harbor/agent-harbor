/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The leaderboard table's rows (arena-leaderboard.md ARENA-22): each rating
 * keeps its rank, its place by ELO descending, and the table sorts by any
 * column; ties keep rank order. Pure functions, no framework.
 */

import type { ModelRating } from '@agent-harbor/rest-client';

/** The table's sortable columns, one per column (ARENA-22). */
export const LEADERBOARD_SORT_COLUMNS = [
  'rank',
  'model',
  'provider',
  'elo',
  'battles',
  'winRate',
  'trend',
] as const;

export type LeaderboardSortColumn = (typeof LEADERBOARD_SORT_COLUMNS)[number];

/** The values of `aria-sort` a sorted header carries. */
export type LeaderboardSortDirection = 'ascending' | 'descending';

export interface LeaderboardSort {
  column: LeaderboardSortColumn;
  direction: LeaderboardSortDirection;
}

/** ELO descending: the table's order until a header is chosen (ARENA-22). */
export const DEFAULT_LEADERBOARD_SORT: LeaderboardSort = { column: 'elo', direction: 'descending' };

/** One table row: the rating and its rank, which no sort changes. */
export interface LeaderboardRow {
  rank: number;
  rating: ModelRating;
}

/** The share of battles won, 0 for a model with none. */
export function winRate(rating: ModelRating): number {
  return rating.battles > 0 ? rating.wins / rating.battles : 0;
}

/**
 * Ranks the ratings by ELO descending, 1 first. Equal ELO keeps the order the
 * read returned (the server's ranking), as `Array.prototype.sort` is stable.
 */
export function rankRatings(ratings: readonly ModelRating[]): LeaderboardRow[] {
  return [...ratings]
    .sort((a, b) => b.elo - a.elo)
    .map((rating, index) => ({ rank: index + 1, rating }));
}

/** A column's comparison, ascending. */
function compareBy(column: LeaderboardSortColumn, a: LeaderboardRow, b: LeaderboardRow): number {
  switch (column) {
    case 'rank':
      return a.rank - b.rank;
    case 'model':
      return a.rating.modelName.localeCompare(b.rating.modelName, undefined, {
        sensitivity: 'base',
      });
    case 'provider':
      return a.rating.provider.localeCompare(b.rating.provider, undefined, {
        sensitivity: 'base',
      });
    case 'elo':
      return a.rating.elo - b.rating.elo;
    case 'battles':
      return a.rating.battles - b.rating.battles;
    case 'winRate':
      return winRate(a.rating) - winRate(b.rating);
    case 'trend':
      return a.rating.trend - b.rating.trend;
  }
}

/** The rows in the sort's order; rows the column holds equal keep rank order. */
export function sortRows(rows: readonly LeaderboardRow[], sort: LeaderboardSort): LeaderboardRow[] {
  const sign = sort.direction === 'ascending' ? 1 : -1;
  return [...rows].sort((a, b) => sign * compareBy(sort.column, a, b) || a.rank - b.rank);
}

/**
 * The sort after a header is chosen: the sorted column again flips its
 * direction; another column starts where its best rows come first (names
 * A to Z, rank 1 first, numbers highest first).
 */
export function nextSort(current: LeaderboardSort, column: LeaderboardSortColumn): LeaderboardSort {
  if (current.column === column) {
    return {
      column,
      direction: current.direction === 'ascending' ? 'descending' : 'ascending',
    };
  }
  const ascendingFirst = column === 'rank' || column === 'model' || column === 'provider';
  return { column, direction: ascendingFirst ? 'ascending' : 'descending' };
}
