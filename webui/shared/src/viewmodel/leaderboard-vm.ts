/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Leaderboard ViewModel
 *
 * Pure presentation helpers for the Leaderboard UI.
 * Includes ELO calculation logic and display formatting.
 * No framework dependencies — all functions are pure and synchronous.
 */

import type {
  ArenaBattleResult,
  ArenaCategory,
  LeaderboardQuestionComplexity,
  LeaderboardResearchType,
  LeaderboardTaskType,
} from '@agent-harbor/rest-client';

// =============================================================================
// Constants
// =============================================================================

/**
 * Standard ELO K-factor used for all arena calculations.
 */
export const ELO_K_FACTOR = 32;

/**
 * Default initial ELO rating for new models.
 */
export const INITIAL_ELO = 1500;

/**
 * Available programming languages for the coding leaderboard filter.
 */
export const CODING_LANGUAGES = [
  'all',
  'rust',
  'typescript',
  'python',
  'go',
  'java',
  'c-cpp',
  'ruby',
] as const;

/**
 * Task types for the coding leaderboard filter (ArenaMode.md § Coding
 * Sub-Categories; WebUI-PRD.md "Coding Leaderboard"): `all`, then the kinds
 * of coding task a battle is filed under.
 */
export const CODING_TASK_TYPES = [
  'all',
  'bug-fix',
  'feature',
  'refactor',
  'test-writing',
] as const satisfies readonly LeaderboardTaskType[];

/** A coding leaderboard task type, `all` for every one. */
export type CodingTaskType = (typeof CODING_TASK_TYPES)[number];

/**
 * Question complexities for the chat leaderboard filter (WebUI-PRD.md
 * "Chat Leaderboard"): `all`, then how demanding a battle's question is.
 */
export const CHAT_QUESTION_COMPLEXITIES = [
  'all',
  'simple-qa',
  'analysis',
  'creative',
] as const satisfies readonly LeaderboardQuestionComplexity[];

/** A chat leaderboard question complexity, `all` for every one. */
export type ChatQuestionComplexity = (typeof CHAT_QUESTION_COMPLEXITIES)[number];

/** A question complexity's label in the filter. */
export function getQuestionComplexityLabel(complexity: ChatQuestionComplexity): string {
  switch (complexity) {
    case 'all':
      return 'All complexities';
    case 'simple-qa':
      return 'Simple Q&A';
    case 'analysis':
      return 'Analysis';
    case 'creative':
      return 'Creative';
  }
}

/**
 * Research types for the research leaderboard filter (WebUI-PRD.md
 * "Research Leaderboard"): `all`, then the kind of research a battle asks for.
 */
export const RESEARCH_TYPES = [
  'all',
  'literature-review',
  'technical-analysis',
  'competitive-analysis',
] as const satisfies readonly LeaderboardResearchType[];

/** A research leaderboard research type, `all` for every one. */
export type ResearchType = (typeof RESEARCH_TYPES)[number];

/** A research type's label in the filter. */
export function getResearchTypeLabel(type: ResearchType): string {
  switch (type) {
    case 'all':
      return 'All research types';
    case 'literature-review':
      return 'Literature review';
    case 'technical-analysis':
      return 'Technical analysis';
    case 'competitive-analysis':
      return 'Competitive analysis';
  }
}

/** A task type's label in the filter. */
export function getTaskTypeLabel(taskType: CodingTaskType): string {
  switch (taskType) {
    case 'all':
      return 'All task types';
    case 'bug-fix':
      return 'Bug fix';
    case 'feature':
      return 'Feature';
    case 'refactor':
      return 'Refactor';
    case 'test-writing':
      return 'Test writing';
  }
}

/**
 * All leaderboard categories in display order.
 */
export const LEADERBOARD_CATEGORIES: ArenaCategory[] = [
  'coding',
  'chat',
  'research',
  'deep-thinking',
];

// =============================================================================
// ELO Calculation
// =============================================================================

/**
 * Calculates new ELO ratings after an arena battle.
 *
 * Uses the standard ELO formula with K=32:
 *   E_A = 1 / (1 + 10^((R_B - R_A) / 400))
 *   R_A' = R_A + K * (S_A - E_A)
 *
 * For "both_bad" results, both models receive a tie score (0.5).
 *
 * @param ratingA - Current ELO rating of Model A
 * @param ratingB - Current ELO rating of Model B
 * @param result - Battle result
 * @returns New ELO ratings for both models
 */
export function calculateElo(
  ratingA: number,
  ratingB: number,
  result: ArenaBattleResult,
): { newA: number; newB: number } {
  const expectedA = 1 / (1 + Math.pow(10, (ratingB - ratingA) / 400));
  const expectedB = 1 - expectedA;

  let scoreA: number;
  let scoreB: number;

  switch (result) {
    case 'model_a':
      scoreA = 1;
      scoreB = 0;
      break;
    case 'model_b':
      scoreA = 0;
      scoreB = 1;
      break;
    case 'tie':
    case 'both_bad':
      scoreA = 0.5;
      scoreB = 0.5;
      break;
  }

  return {
    newA: Math.round(ratingA + ELO_K_FACTOR * (scoreA - expectedA)),
    newB: Math.round(ratingB + ELO_K_FACTOR * (scoreB - expectedB)),
  };
}

// =============================================================================
// Display Formatting
// =============================================================================

/**
 * Formats an ELO rating as a string.
 */
export function formatElo(elo: number): string {
  return String(elo);
}

/**
 * Formats a trend value with sign prefix.
 *
 * Returns "▲ 15", "▼ 8" (an arrow, so the direction is not colour alone), or a
 * dash for zero.
 */
export function formatTrend(trend: number): string {
  if (trend === 0) return '\u2014'; // em dash
  return trend > 0 ? `\u25B2 ${trend}` : `\u25BC ${-trend}`;
}

/**
 * Returns a semantic color token for a trend value.
 *
 * - Positive: status-success
 * - Negative: status-error
 * - Zero: muted
 */
export function getTrendColor(trend: number): string {
  if (trend > 0) return 'status-success';
  if (trend < 0) return 'status-error';
  return 'muted';
}

/**
 * Formats a win rate as a percentage string.
 *
 * Returns "0.0%" when no battles have been played.
 */
export function formatWinRate(wins: number, battles: number): string {
  if (battles === 0) return '0.0%';
  const rate = (wins / battles) * 100;
  return `${rate.toFixed(1)}%`;
}

/**
 * Returns a semantic color identifier for a model provider.
 *
 * The View layer maps these to actual CSS classes or hex values.
 */
export function getProviderColor(provider: string): string {
  const normalized = provider.toLowerCase();
  switch (normalized) {
    case 'anthropic':
      return 'provider-anthropic';
    case 'openai':
      return 'provider-openai';
    case 'google':
      return 'provider-google';
    case 'xai':
      return 'provider-xai';
    case 'deepseek':
      return 'provider-deepseek';
    case 'alibaba':
      return 'provider-alibaba';
    default:
      return 'provider-default';
  }
}
