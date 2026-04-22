/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Leaderboard Page
 *
 * Displays ranked model performance across arena categories (Coding, Chat,
 * Research, Deep Thinking). Includes ELO ratings, battle counts, win rates,
 * and trend indicators with filtering by language and time range.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title, Meta } from '@solidjs/meta';
import type { ArenaCategory, ModelRating } from '@agent-harbor/rest-client';
import { getCategoryLabel } from '../../viewmodel/arena-vm';
import {
  formatElo,
  formatTrend,
  getTrendColor,
  formatWinRate,
  getRankBadge,
  getProviderColor,
  CODING_LANGUAGES,
  LEADERBOARD_CATEGORIES,
} from '../../viewmodel/leaderboard-vm';

// =============================================================================
// Types
// =============================================================================

type TimeRange = '7d' | '30d' | 'all';

// =============================================================================
// Component
// =============================================================================

export default function LeaderboardPage() {
  const [category, setCategory] = createSignal<ArenaCategory>('coding');
  const [language, setLanguage] = createSignal<string>('all');
  const [timeRange, setTimeRange] = createSignal<TimeRange>('all');
  const [ratings, _setRatings] = createSignal<ModelRating[]>([]);
  const [totalBattles, _setTotalBattles] = createSignal(0);
  const [lastUpdated, _setLastUpdated] = createSignal('');

  const showLanguageFilter = () => category() === 'coding';

  return (
    <>
      <Title>Agent Harbor — Leaderboard</Title>
      <Meta name="description" content="LLM model rankings based on arena battle results" />

      <div class="flex h-full flex-col">
        {/* Header with category tabs */}
        <div class="border-b border-default px-6">
          <div class="flex items-center justify-between">
            <h1 class="py-4 text-xl font-semibold text-primary">Leaderboard</h1>
          </div>
          <nav class="flex gap-0" aria-label="Leaderboard category tabs">
            <For each={LEADERBOARD_CATEGORIES}>
              {cat => (
                <button
                  onClick={() => {
                    setCategory(cat);
                    setLanguage('all');
                  }}
                  class={`px-4 py-3 text-sm font-medium border-b-2 transition-colors ${
                    category() === cat
                      ? 'border-brand text-brand'
                      : 'border-transparent text-secondary hover:text-primary hover:border-muted'
                  }`}
                  aria-selected={category() === cat}
                  role="tab"
                >
                  {getCategoryLabel(cat)}
                </button>
              )}
            </For>
          </nav>
        </div>

        {/* Filters row */}
        <div class="flex items-center gap-4 border-b border-default px-6 py-3">
          <Show when={showLanguageFilter()}>
            <div class="relative">
              <select
                value={language()}
                onChange={e => setLanguage(e.currentTarget.value)}
                class="appearance-none cursor-pointer rounded-lg border border-default bg-surface px-3 py-1.5 pr-8 text-xs font-medium text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                aria-label="Programming language filter"
              >
                <For each={[...CODING_LANGUAGES]}>
                  {lang => (
                    <option value={lang}>
                      {lang === 'all'
                        ? 'All Languages'
                        : lang === 'c-cpp'
                          ? 'C/C++'
                          : lang.charAt(0).toUpperCase() + lang.slice(1)}
                    </option>
                  )}
                </For>
              </select>
              <svg
                class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              </svg>
            </div>
          </Show>

          <div class="relative">
            <select
              value={timeRange()}
              onChange={e => setTimeRange(e.currentTarget.value as TimeRange)}
              class="appearance-none cursor-pointer rounded-lg border border-default bg-surface px-3 py-1.5 pr-8 text-xs font-medium text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
              aria-label="Time range filter"
            >
              <option value="all">All Time</option>
              <option value="30d">Last 30 Days</option>
              <option value="7d">Last 7 Days</option>
            </select>
            <svg
              class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
              aria-hidden="true"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2"
                d="M19 9l-7 7-7-7"
              />
            </svg>
          </div>
        </div>

        {/* Leaderboard table */}
        <div class="flex-1 overflow-x-auto px-6 py-4">
          <Show
            when={ratings().length > 0}
            fallback={
              <div class="flex flex-col items-center justify-center py-16 text-secondary">
                <p class="text-lg font-medium">No battles yet</p>
                <p class="mt-1 text-sm">Start arena battles to populate the leaderboard.</p>
              </div>
            }
          >
            <table class="w-full text-left text-sm">
              <thead>
                <tr class="border-b border-default text-xs font-medium uppercase tracking-wider text-muted">
                  <th class="px-3 py-3 w-16">Rank</th>
                  <th class="px-3 py-3">Model</th>
                  <th class="px-3 py-3">Provider</th>
                  <th class="px-3 py-3 text-right">ELO</th>
                  <th class="px-3 py-3 text-right">Battles</th>
                  <th class="px-3 py-3 text-right">Win Rate</th>
                  <th class="px-3 py-3 text-right">Trend</th>
                </tr>
              </thead>
              <tbody>
                <For each={ratings()}>
                  {(rating, index) => (
                    <tr class="border-b border-default last:border-0 hover:bg-surface-elevated transition-colors">
                      <td class="px-3 py-3 text-center font-medium">{getRankBadge(index() + 1)}</td>
                      <td class="px-3 py-3 font-medium text-primary">{rating.modelName}</td>
                      <td class="px-3 py-3">
                        <span class={`inline-flex items-center gap-1.5 text-secondary`}>
                          <span
                            class={`inline-block h-2 w-2 rounded-full`}
                            style={{
                              'background-color': `var(--color-${getProviderColor(rating.provider)})`,
                            }}
                          />
                          {rating.provider}
                        </span>
                      </td>
                      <td class="px-3 py-3 text-right font-mono font-semibold text-primary">
                        {formatElo(rating.elo)}
                      </td>
                      <td class="px-3 py-3 text-right text-secondary">{rating.battles}</td>
                      <td class="px-3 py-3 text-right text-secondary">
                        {formatWinRate(rating.wins, rating.battles)}
                      </td>
                      <td
                        class={`px-3 py-3 text-right font-mono text-${getTrendColor(rating.trend)}`}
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

        {/* Footer */}
        <Show when={ratings().length > 0}>
          <div class="flex items-center justify-between border-t border-default px-6 py-3 text-xs text-muted">
            <span>{totalBattles()} total battles</span>
            <Show when={lastUpdated()}>
              <span>Last updated: {lastUpdated()}</span>
            </Show>
          </div>
        </Show>
      </div>
    </>
  );
}
