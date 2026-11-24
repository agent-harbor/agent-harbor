/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Leaderboard page.
 *
 * Each story renders the production LeaderboardPageView in one state with
 * realistic mock data, at the page's full height (ARENA §8: no story-only copy).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { ArenaCategory, ModelRating } from '@agent-harbor/rest-client';
import { AppPageFrame } from '../../stories/app-page-frame';
import { StorybookProviders } from '../../stories/MockProviders';
import { LeaderboardPageView } from '../../pages/leaderboard/LeaderboardPageView';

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
// Story View
// =============================================================================

interface LeaderboardStoryProps {
  category: ArenaCategory;
  ratings: ModelRating[];
  totalBattles: number;
  lastUpdated: string;
  selectedLanguage?: string;
}

const noop = () => {};

/** The page View with the story's data, in the app frame with the Navbar, as routes/(app).tsx renders it. */
function LeaderboardStory(props: LeaderboardStoryProps) {
  return (
    <StorybookProviders>
      <AppPageFrame title="Leaderboard">
        <LeaderboardPageView
          category={props.category}
          language={props.selectedLanguage ?? 'all'}
          timeRange="all"
          ratings={props.ratings}
          totalBattles={props.totalBattles}
          lastUpdated={props.lastUpdated}
          onCategoryChange={noop}
          onLanguageChange={noop}
          onTimeRangeChange={noop}
        />
      </AppPageFrame>
    </StorybookProviders>
  );
}

// =============================================================================
// Stories
// =============================================================================

const meta = {
  title: 'Pages/Leaderboard',
  component: LeaderboardStory,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof LeaderboardStory>;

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
