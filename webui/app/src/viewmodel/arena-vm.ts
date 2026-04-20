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

// =============================================================================
// Arena Mode Helpers
// =============================================================================

/**
 * Returns a human-readable label for an arena mode.
 */
export function getArenaModeLabel(mode: ArenaMode): string {
  switch (mode) {
    case 'high-effort':
      return 'High Effort';
    case 'balanced':
      return 'Balanced';
    case 'low-cost':
      return 'Low Cost';
    case 'random':
      return 'Random';
  }
}

/**
 * Returns a short description for an arena mode.
 */
export function getArenaModeDescription(mode: ArenaMode): string {
  switch (mode) {
    case 'high-effort':
      return 'Pairs top-tier models for maximum quality';
    case 'balanced':
      return 'Pairs models with similar ELO ratings';
    case 'low-cost':
      return 'Pairs budget-friendly models';
    case 'random':
      return 'Truly random pairing from all models';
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
      return 'Coding';
    case 'chat':
      return 'Chat';
    case 'research':
      return 'Research';
    case 'deep-thinking':
      return 'Deep Thinking';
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
      return 'Instant';
    case 'think':
      return 'Think';
    case 'xthink':
      return 'XThink';
    case 'deep-think':
      return 'Deep Think';
  }
}

/**
 * Returns a description for a thinking level.
 */
export function getThinkingLevelDescription(level: ThinkingLevel): string {
  switch (level) {
    case 'instant':
      return 'Standard speed, no extended reasoning';
    case 'think':
      return 'Moderate chain-of-thought reasoning';
    case 'xthink':
      return 'Extended reasoning budget';
    case 'deep-think':
      return 'Maximum reasoning depth';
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
      return 'Model A Wins';
    case 'model_b':
      return 'Model B Wins';
    case 'tie':
      return 'Tie';
    case 'both_bad':
      return 'Both Bad';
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

  if (Number.isNaN(diffMs) || diffMs < 0) {
    return 'just now';
  }

  const seconds = Math.floor(diffMs / 1000);
  if (seconds < 60) return 'just now';

  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m ago`;

  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h ago`;

  const days = Math.floor(hours / 24);
  if (days < 7) return `${days}d ago`;

  const weeks = Math.floor(days / 7);
  return `${weeks}w ago`;
}
