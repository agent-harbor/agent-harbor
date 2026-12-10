/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the leaderboard page's ViewModel may reach
 * (specs/WebUI-Testing-Architecture.md, WTA-AREQ3 and WTA-AREQ10): the
 * ratings of one category, language, task type and time range. The route supplies the
 * live services, a story the stand-in (`stand-ins/arena.ts`).
 */

import type { ArenaCategory, ModelRating } from '@agent-harbor/rest-client';
import type { CodingTaskType } from '@agent-harbor/webui-shared/viewmodel/leaderboard-vm';

import type { LeaderboardTimeRange } from './LeaderboardPageView';

export interface LeaderboardFilters {
  category: ArenaCategory;
  /** The coding language, `all` for every one (coding only). */
  language: string;
  /** The coding task type, `all` for every one (coding only). */
  taskType: CodingTaskType;
  timeRange: LeaderboardTimeRange;
}

export interface LeaderboardData {
  ratings: ModelRating[];
  totalBattles: number;
  lastUpdated: string;
}

export interface LeaderboardServices {
  /** The ratings for the filters, ranked by ELO; rejects when the read fails. */
  readLeaderboard: (filters: LeaderboardFilters) => Promise<LeaderboardData>;
}
