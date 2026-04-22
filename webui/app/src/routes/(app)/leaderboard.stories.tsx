/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Leaderboard page.
 *
 * Each story renders a specific leaderboard state with realistic mock data.
 * Uses the StorybookProviders wrapper for context.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { For, Show } from 'solid-js';
import { StorybookProviders } from '../../stories/MockProviders';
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
// Mock Data
// =============================================================================

const CODING_RATINGS: ModelRating[] = [
  {
    modelId: 'claude-opus-4.6',
    modelName: 'Claude Opus 4.6',
    provider: 'Anthropic',
    elo: 1687,
    battles: 342,
    wins: 244,
    losses: 72,
    ties: 26,
    trend: 23,
  },
  {
    modelId: 'gpt-5.2',
    modelName: 'GPT-5.2',
    provider: 'OpenAI',
    elo: 1654,
    battles: 298,
    wins: 203,
    losses: 76,
    ties: 19,
    trend: 8,
  },
  {
    modelId: 'gemini-ultra-2.0',
    modelName: 'Gemini Ultra 2.0',
    provider: 'Google',
    elo: 1612,
    battles: 256,
    wins: 160,
    losses: 80,
    ties: 16,
    trend: -5,
  },
  {
    modelId: 'grok-3',
    modelName: 'Grok 3',
    provider: 'xAI',
    elo: 1589,
    battles: 187,
    wins: 111,
    losses: 65,
    ties: 11,
    trend: 12,
  },
  {
    modelId: 'claude-sonnet-4.6',
    modelName: 'Claude Sonnet 4.6',
    provider: 'Anthropic',
    elo: 1534,
    battles: 412,
    wins: 230,
    losses: 158,
    ties: 24,
    trend: -2,
  },
  {
    modelId: 'codex',
    modelName: 'Codex',
    provider: 'OpenAI',
    elo: 1521,
    battles: 367,
    wins: 199,
    losses: 148,
    ties: 20,
    trend: 5,
  },
  {
    modelId: 'qwen-3',
    modelName: 'Qwen 3',
    provider: 'Alibaba',
    elo: 1498,
    battles: 143,
    wins: 72,
    losses: 62,
    ties: 9,
    trend: 15,
  },
  {
    modelId: 'deepseek-v3',
    modelName: 'DeepSeek V3',
    provider: 'DeepSeek',
    elo: 1487,
    battles: 198,
    wins: 97,
    losses: 88,
    ties: 13,
    trend: -3,
  },
];

const CHAT_RATINGS: ModelRating[] = [
  {
    modelId: 'claude-opus-4.6',
    modelName: 'Claude Opus 4.6',
    provider: 'Anthropic',
    elo: 1672,
    battles: 289,
    wins: 198,
    losses: 68,
    ties: 23,
    trend: 18,
  },
  {
    modelId: 'gpt-5.2',
    modelName: 'GPT-5.2',
    provider: 'OpenAI',
    elo: 1648,
    battles: 265,
    wins: 176,
    losses: 72,
    ties: 17,
    trend: 5,
  },
  {
    modelId: 'gemini-ultra-2.0',
    modelName: 'Gemini Ultra 2.0',
    provider: 'Google',
    elo: 1598,
    battles: 221,
    wins: 132,
    losses: 76,
    ties: 13,
    trend: -8,
  },
  {
    modelId: 'grok-3',
    modelName: 'Grok 3',
    provider: 'xAI',
    elo: 1567,
    battles: 178,
    wins: 99,
    losses: 68,
    ties: 11,
    trend: 10,
  },
  {
    modelId: 'claude-sonnet-4.6',
    modelName: 'Claude Sonnet 4.6',
    provider: 'Anthropic',
    elo: 1543,
    battles: 356,
    wins: 195,
    losses: 138,
    ties: 23,
    trend: 3,
  },
  {
    modelId: 'qwen-3',
    modelName: 'Qwen 3',
    provider: 'Alibaba',
    elo: 1502,
    battles: 134,
    wins: 67,
    losses: 59,
    ties: 8,
    trend: 7,
  },
  {
    modelId: 'deepseek-v3',
    modelName: 'DeepSeek V3',
    provider: 'DeepSeek',
    elo: 1491,
    battles: 167,
    wins: 80,
    losses: 78,
    ties: 9,
    trend: -1,
  },
  {
    modelId: 'codex',
    modelName: 'Codex',
    provider: 'OpenAI',
    elo: 1465,
    battles: 98,
    wins: 42,
    losses: 50,
    ties: 6,
    trend: -4,
  },
];

const DEEP_THINKING_RATINGS: ModelRating[] = [
  {
    modelId: 'chatgpt-pro-o3',
    modelName: 'ChatGPT Pro o3',
    provider: 'OpenAI',
    elo: 1645,
    battles: 156,
    wins: 102,
    losses: 41,
    ties: 13,
    trend: 14,
  },
  {
    modelId: 'gemini-deepthink',
    modelName: 'Gemini DeepThink',
    provider: 'Google',
    elo: 1623,
    battles: 143,
    wins: 91,
    losses: 40,
    ties: 12,
    trend: 6,
  },
  {
    modelId: 'claude-extended',
    modelName: 'Claude Extended',
    provider: 'Anthropic',
    elo: 1601,
    battles: 138,
    wins: 84,
    losses: 42,
    ties: 12,
    trend: 9,
  },
  {
    modelId: 'grok-heavy',
    modelName: 'Grok Heavy',
    provider: 'xAI',
    elo: 1578,
    battles: 121,
    wins: 70,
    losses: 42,
    ties: 9,
    trend: -2,
  },
];

// =============================================================================
// Story View Component
// =============================================================================

interface LeaderboardStoryProps {
  category: ArenaCategory;
  ratings: ModelRating[];
  totalBattles: number;
  lastUpdated: string;
  selectedLanguage?: string;
}

function LeaderboardStoryView(props: LeaderboardStoryProps) {
  return (
    <StorybookProviders>
      <div class="flex h-[600px] flex-col bg-surface">
        {/* Header */}
        <div class="border-b border-default px-6">
          <h1 class="py-4 text-xl font-semibold text-primary">Leaderboard</h1>
          <nav class="flex gap-0">
            <For each={LEADERBOARD_CATEGORIES}>
              {cat => (
                <button
                  class={`px-4 py-3 text-sm font-medium border-b-2 transition-colors ${
                    props.category === cat
                      ? 'border-brand text-brand'
                      : 'border-transparent text-secondary'
                  }`}
                >
                  {getCategoryLabel(cat)}
                </button>
              )}
            </For>
          </nav>
        </div>

        {/* Filters */}
        <div class="flex items-center gap-4 border-b border-default px-6 py-3">
          <Show when={props.category === 'coding'}>
            <div class="relative">
              <select
                class="appearance-none cursor-pointer rounded-lg border border-default bg-surface px-3 py-1.5 pr-8 text-xs font-medium text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none"
                value={props.selectedLanguage ?? 'all'}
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
            <select class="appearance-none cursor-pointer rounded-lg border border-default bg-surface px-3 py-1.5 pr-8 text-xs font-medium text-primary focus:border-brand/50 focus:ring-1 focus:ring-brand/30 focus:outline-none">
              <option>All Time</option>
              <option>Last 30 Days</option>
              <option>Last 7 Days</option>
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

        {/* Table */}
        <div class="flex-1 overflow-x-auto px-6 py-4">
          <Show
            when={props.ratings.length > 0}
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
                <For each={props.ratings}>
                  {(rating, index) => (
                    <tr class="border-b border-default last:border-0 hover:bg-surface-elevated transition-colors">
                      <td class="px-3 py-3 text-center font-medium">{getRankBadge(index() + 1)}</td>
                      <td class="px-3 py-3 font-medium text-primary">{rating.modelName}</td>
                      <td class="px-3 py-3">
                        <span class="inline-flex items-center gap-1.5 text-secondary">
                          <span
                            class="inline-block h-2 w-2 rounded-full"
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
        <Show when={props.ratings.length > 0}>
          <div class="flex items-center justify-between border-t border-default px-6 py-3 text-xs text-muted">
            <span>{props.totalBattles} total battles</span>
            <span>Last updated: {props.lastUpdated}</span>
          </div>
        </Show>
      </div>
    </StorybookProviders>
  );
}

// =============================================================================
// Stories
// =============================================================================

const meta = {
  title: 'Pages/Leaderboard',
  component: LeaderboardStoryView,
} satisfies Meta<typeof LeaderboardStoryView>;

export default meta;
type Story = StoryObj<typeof meta>;

export const CodingLeaderboard: Story = {
  args: {
    category: 'coding',
    ratings: CODING_RATINGS,
    totalBattles: 2203,
    lastUpdated: '2026-04-16 10:30 UTC',
    selectedLanguage: 'rust',
  },
};

export const ChatLeaderboard: Story = {
  args: {
    category: 'chat',
    ratings: CHAT_RATINGS,
    totalBattles: 1708,
    lastUpdated: '2026-04-16 10:30 UTC',
  },
};

export const DeepThinkingLeaderboard: Story = {
  args: {
    category: 'deep-thinking',
    ratings: DEEP_THINKING_RATINGS,
    totalBattles: 558,
    lastUpdated: '2026-04-16 10:30 UTC',
  },
};

export const EmptyLeaderboard: Story = {
  args: {
    category: 'coding',
    ratings: [],
    totalBattles: 0,
    lastUpdated: '',
  },
};
