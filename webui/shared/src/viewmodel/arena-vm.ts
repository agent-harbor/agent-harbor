/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Arena ViewModel
 *
 * Pure presentation helpers for the Chat/Research Arena UI.
 * Maps arena domain types to display labels, descriptions, and icons.
 * No framework dependencies — all functions are pure and synchronous.
 */

import type {
  ArenaMode,
  ArenaCategory,
  ArenaBattleResult,
  ThinkingLevel,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

// =============================================================================
// Arena Mode Helpers
// =============================================================================

/**
 * Returns a human-readable label for an arena mode.
 */
export function getArenaModeLabel(mode: ArenaMode): string {
  switch (mode) {
    case 'high-effort':
      return format(t`High Effort`);
    case 'balanced':
      return format(t({ ctx: 'arena mode' })`Balanced`);
    case 'low-cost':
      return format(t`Low Cost`);
    case 'random':
      return format(t({ ctx: 'arena mode' })`Random`);
  }
}

/**
 * Returns a short description for an arena mode.
 */
export function getArenaModeDescription(mode: ArenaMode): string {
  switch (mode) {
    case 'high-effort':
      return format(t`Pairs top-tier models for maximum quality`);
    case 'balanced':
      return format(t`Pairs models with similar ELO ratings`);
    case 'low-cost':
      return format(t`Pairs budget-friendly models`);
    case 'random':
      return format(t`Truly random pairing from all models`);
  }
}

/**
 * Returns a semantic icon identifier for an arena mode.
 *
 * The View layer maps these to actual icon components.
 */
export function getArenaModeIcon(mode: ArenaMode): string {
  switch (mode) {
    case 'high-effort':
      return 'trophy';
    case 'balanced':
      return 'scale';
    case 'low-cost':
      return 'coin';
    case 'random':
      return 'shuffle';
  }
}

// =============================================================================
// Category Helpers
// =============================================================================

/**
 * Returns a human-readable label for an arena category.
 */
export function getCategoryLabel(category: ArenaCategory): string {
  switch (category) {
    case 'coding':
      return format(t({ ctx: 'arena category' })`Coding`);
    case 'chat':
      return format(t({ ctx: 'arena category' })`Chat`);
    case 'research':
      return format(t({ ctx: 'arena category' })`Research`);
    case 'deep-thinking':
      return format(t({ ctx: 'arena category' })`Deep Thinking`);
  }
}

/**
 * Returns a semantic icon identifier for an arena category.
 */
export function getCategoryIcon(category: ArenaCategory): string {
  switch (category) {
    case 'coding':
      return 'code';
    case 'chat':
      return 'message';
    case 'research':
      return 'book';
    case 'deep-thinking':
      return 'brain';
  }
}

// =============================================================================
// Thinking Level Helpers
// =============================================================================

/**
 * Returns a human-readable label for a thinking level.
 */
export function getThinkingLevelLabel(level: ThinkingLevel): string {
  switch (level) {
    case 'instant':
      return format(t({ ctx: 'thinking level' })`Instant`);
    case 'think':
      return format(t({ ctx: 'thinking level' })`Think`);
    case 'xthink':
      return format(t({ ctx: 'thinking level' })`XThink`);
    case 'deep-think':
      return format(t({ ctx: 'thinking level' })`Deep Think`);
  }
}

/**
 * Returns a description for a thinking level.
 */
export function getThinkingLevelDescription(level: ThinkingLevel): string {
  switch (level) {
    case 'instant':
      return format(t`Standard speed, no extended reasoning`);
    case 'think':
      return format(t`Moderate chain-of-thought reasoning`);
    case 'xthink':
      return format(t`Extended reasoning budget`);
    case 'deep-think':
      return format(t`Maximum reasoning depth`);
  }
}

// =============================================================================
// Battle Result Helpers
// =============================================================================

/**
 * Returns a human-readable label for a battle result.
 */
export function getResultLabel(result: ArenaBattleResult): string {
  switch (result) {
    case 'model_a':
      return format(t`Model A Wins`);
    case 'model_b':
      return format(t`Model B Wins`);
    case 'tie':
      return format(t({ ctx: 'arena battle result' })`Tie`);
    case 'both_bad':
      return format(t({ ctx: 'arena battle result' })`Both Bad`);
  }
}

// =============================================================================
// Time Formatting
// =============================================================================

/**
 * Formats a battle creation timestamp into a human-readable relative age.
 *
 * Examples: "just now", "2m ago", "1h ago", "3d ago", "2w ago"
 */
export function formatBattleAge(createdAt: string): string {
  const now = Date.now();
  const created = new Date(createdAt).getTime();
  const diffMs = now - created;
  const justNow = () => format(t({ ctx: 'relative time' })`just now`);

  if (Number.isNaN(diffMs) || diffMs < 0) {
    return justNow();
  }

  const seconds = Math.floor(diffMs / 1000);
  if (seconds < 60) return justNow();

  const minutes = Math.floor(seconds / 60);
  if (minutes < 60)
    return format(
      t({
        comment: 'minutes: whole minutes since the battle started (abbreviated "m")',
      })`${minutes}m ago`,
    );

  const hours = Math.floor(minutes / 60);
  if (hours < 24)
    return format(
      t({
        comment: 'hours: whole hours since the battle started (abbreviated "h")',
      })`${hours}h ago`,
    );

  const days = Math.floor(hours / 24);
  if (days < 7)
    return format(
      t({ comment: 'days: whole days since the battle started (abbreviated "d")' })`${days}d ago`,
    );

  // Pre-formatted: an unbounded count keeps its ungrouped English digits.
  const weeks = String(Math.floor(days / 7));
  return format(
    t({ comment: 'weeks: whole weeks since the battle started (abbreviated "w")' })`${weeks}w ago`,
  );
}
