/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Leaderboard page View: ranked model performance per arena category
 * (Coding, Chat, Research, Deep Thinking) with ELO, battles, win rate and
 * trend, filtered by language and time range. A pure View: the route owns the
 * state; the story renders this same View (ARENA §8: no story-only copy).
 */

import { For, Show, type JSX } from 'solid-js';
import type { ArenaCategory, ModelRating } from '@agent-harbor/rest-client';
import { getCategoryLabel } from '../../viewmodel/arena-vm';
import {
  CODING_LANGUAGES,
  formatElo,
  formatTrend,
  formatWinRate,
  getTrendColor,
  LEADERBOARD_CATEGORIES,
} from '../../viewmodel/leaderboard-vm';

export type LeaderboardTimeRange = '7d' | '30d' | 'all';

export interface LeaderboardPageViewProps {
  category: ArenaCategory;
  language: string;
  timeRange: LeaderboardTimeRange;
  ratings: ModelRating[];
  totalBattles: number;
  lastUpdated: string;
  onCategoryChange: (category: ArenaCategory) => void;
  onLanguageChange: (language: string) => void;
  onTimeRangeChange: (range: LeaderboardTimeRange) => void;
}

const SELECT_CLASS =
  'h-8 cursor-pointer rounded-lg border border-bdr-interactive bg-surface-input px-2 text-sm text-primary focus:border-brand focus:ring-1 focus:ring-brand/40 focus:outline-none';

/** Trend tones as static classes (a class built at runtime is never generated). */
const TREND_CLASS: Record<string, string> = {
  'status-success': 'text-status-success-text',
  'status-error': 'text-status-error-text',
  muted: 'text-secondary',
};

function languageLabel(lang: string): string {
  if (lang === 'all') return 'All languages';
  if (lang === 'c-cpp') return 'C/C++';
  return lang.charAt(0).toUpperCase() + lang.slice(1);
}

/** The rank as a digit; the podium (1-3) in a tinted 20 px circle, no emoji (ARENA-23). */
function Rank(props: { rank: number }): JSX.Element {
  return (
    <span
      aria-label={`Rank ${props.rank}`}
      class={`inline-flex h-5 min-w-5 items-center justify-center rounded-full px-1 text-xs tabular-nums ${
        props.rank <= 3
          ? 'bg-brand/15 font-semibold text-heading ring-1 ring-brand/50'
          : 'font-medium text-secondary'
      }`}
    >
      {props.rank}
    </span>
  );
}

export function LeaderboardPageView(props: LeaderboardPageViewProps): JSX.Element {
  return (
    <div class="flex h-full min-h-0 flex-col bg-surface-page">
      {/* Header with category tabs */}
      <div class="border-b border-bdr px-6">
        <h2 class="pt-4 pb-2 text-xs font-semibold uppercase tracking-wide text-secondary">
          Leaderboard
        </h2>
        <nav class="flex gap-0" aria-label="Leaderboard category tabs" role="tablist">
          <For each={LEADERBOARD_CATEGORIES}>
            {cat => (
              <button
                onClick={() => props.onCategoryChange(cat)}
                class={`border-b-2 px-4 py-3 text-sm font-medium transition-colors ${
                  props.category === cat
                    ? 'border-brand text-brand'
                    : 'border-transparent text-secondary hover:border-bdr-interactive hover:text-primary'
                }`}
                aria-selected={props.category === cat}
                role="tab"
              >
                {getCategoryLabel(cat)}
              </button>
            )}
          </For>
        </nav>
      </div>

      {/* Filters row */}
      <div class="flex items-center gap-4 border-b border-bdr px-6 py-3">
        <Show when={props.category === 'coding'}>
          <label class="flex items-center gap-2 text-xs font-medium text-secondary">
            Language
            <select
              value={props.language}
              onChange={e => props.onLanguageChange(e.currentTarget.value)}
              class={SELECT_CLASS}
            >
              <For each={[...CODING_LANGUAGES]}>
                {lang => <option value={lang}>{languageLabel(lang)}</option>}
              </For>
            </select>
          </label>
        </Show>
        <label class="flex items-center gap-2 text-xs font-medium text-secondary">
          Period
          <select
            value={props.timeRange}
            onChange={e => props.onTimeRangeChange(e.currentTarget.value as LeaderboardTimeRange)}
            class={SELECT_CLASS}
          >
            <option value="all">All time</option>
            <option value="30d">Last 30 days</option>
            <option value="7d">Last 7 days</option>
          </select>
        </label>
      </div>

      {/* The table scrolls inside the page; the footer stays below it. */}
      <div class="min-h-0 flex-1 overflow-auto px-6 py-4">
        <Show
          when={props.ratings.length > 0}
          fallback={
            <div class="flex flex-col items-center justify-center gap-1 py-16 text-center">
              <p class="text-base font-semibold text-heading">No battles yet</p>
              <p class="text-sm text-secondary">
                Rankings appear once arena battles have been voted on.
              </p>
              <a href="/arena" class="btn btn-primary mt-3">
                Start a battle
              </a>
            </div>
          }
        >
          {/* Left-aligned at the page's 24 px edge, with the title, tabs and filters above. */}
          <table class="w-full max-w-[1200px] text-left text-sm">
            <thead class="sticky top-0 bg-surface-page">
              <tr class="border-b border-bdr text-xs font-medium uppercase tracking-wider text-secondary">
                <th class="w-16 px-3 py-3 text-center">Rank</th>
                <th class="px-3 py-3">Model</th>
                <th class="px-3 py-3">Provider</th>
                <th class="px-3 py-3 text-right">ELO</th>
                <th class="px-3 py-3 text-right">Battles</th>
                <th class="px-3 py-3 text-right">Win rate</th>
                <th class="px-3 py-3 text-right">Trend</th>
              </tr>
            </thead>
            <tbody>
              <For each={props.ratings}>
                {(rating, index) => (
                  <tr class="border-b border-bdr transition-colors last:border-0 hover:bg-surface-hover">
                    <td class="px-3 py-2.5 text-center">
                      <Rank rank={index() + 1} />
                    </td>
                    <td class="px-3 py-2.5 font-medium text-primary">{rating.modelName}</td>
                    <td class="px-3 py-2.5 text-secondary">{rating.provider}</td>
                    <td class="px-3 py-2.5 text-right font-mono font-semibold text-primary">
                      {formatElo(rating.elo)}
                    </td>
                    <td class="px-3 py-2.5 text-right tabular-nums text-secondary">
                      {rating.battles}
                    </td>
                    <td class="px-3 py-2.5 text-right tabular-nums text-secondary">
                      {formatWinRate(rating.wins, rating.battles)}
                    </td>
                    <td
                      class={`px-3 py-2.5 text-right text-xs font-semibold tabular-nums ${
                        TREND_CLASS[getTrendColor(rating.trend)] ?? 'text-secondary'
                      }`}
                    >
                      {formatTrend(rating.trend)}
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </Show>
      </div>

      <Show when={props.ratings.length > 0}>
        <div class="flex items-center justify-between border-t border-bdr px-6 py-3 text-xs text-secondary">
          <span>{props.totalBattles} total battles</span>
          <Show when={props.lastUpdated}>
            <span>Last updated: {props.lastUpdated}</span>
          </Show>
        </div>
      </Show>
    </div>
  );
}
