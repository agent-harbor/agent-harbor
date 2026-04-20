/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Leaderboard ViewModel Tests
 *
 * Comprehensive tests for ELO calculation logic and display formatting helpers.
 * Pure unit tests — no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  calculateElo,
  formatElo,
  formatTrend,
  getTrendColor,
  formatWinRate,
  getRankBadge,
  getProviderColor,
  CODING_LANGUAGES,
  LEADERBOARD_CATEGORIES,
  ELO_K_FACTOR,
  INITIAL_ELO,
} from '../leaderboard-vm';

// =============================================================================
// ELO Calculation Tests
// =============================================================================

describe('calculateElo', () => {
  it('increases winner rating and decreases loser rating when A wins', () => {
    const { newA, newB } = calculateElo(1500, 1500, 'model_a');
    expect(newA).toBeGreaterThan(1500);
    expect(newB).toBeLessThan(1500);
  });

  it('increases winner rating and decreases loser rating when B wins', () => {
    const { newA, newB } = calculateElo(1500, 1500, 'model_b');
    expect(newA).toBeLessThan(1500);
    expect(newB).toBeGreaterThan(1500);
  });

  it('produces symmetric changes for equal ratings when A wins', () => {
    const { newA, newB } = calculateElo(1500, 1500, 'model_a');
    const deltaA = newA - 1500;
    const deltaB = 1500 - newB;
    expect(deltaA).toBe(deltaB);
  });

  it('produces no net change in total rating (conservation)', () => {
    const { newA, newB } = calculateElo(1500, 1500, 'model_a');
    expect(newA + newB).toBe(3000);
  });

  it('moves both ratings toward each other on a tie', () => {
    const { newA, newB } = calculateElo(1600, 1400, 'tie');
    expect(newA).toBeLessThan(1600);
    expect(newB).toBeGreaterThan(1400);
  });

  it('does not change equal ratings on a tie', () => {
    const { newA, newB } = calculateElo(1500, 1500, 'tie');
    expect(newA).toBe(1500);
    expect(newB).toBe(1500);
  });

  it('treats both_bad the same as tie', () => {
    const tieResult = calculateElo(1600, 1400, 'tie');
    const bothBadResult = calculateElo(1600, 1400, 'both_bad');
    expect(bothBadResult.newA).toBe(tieResult.newA);
    expect(bothBadResult.newB).toBe(tieResult.newB);
  });

  it('produces larger swing for upsets (low-rated beats high-rated)', () => {
    // Upset: B (1300) beats A (1700)
    const upset = calculateElo(1700, 1300, 'model_b');
    const upsetSwing = 1700 - upset.newA;

    // Expected: A (1700) beats B (1300)
    const expected = calculateElo(1700, 1300, 'model_a');
    const expectedSwing = expected.newA - 1700;

    expect(upsetSwing).toBeGreaterThan(expectedSwing);
  });

  it('produces smaller swing when the favorite wins', () => {
    const { newA } = calculateElo(1700, 1300, 'model_a');
    const swing = newA - 1700;
    // Favorite winning should produce a small gain (less than K/2)
    expect(swing).toBeLessThan(ELO_K_FACTOR / 2);
    expect(swing).toBeGreaterThan(0);
  });

  it('returns integer ratings (rounded)', () => {
    const { newA, newB } = calculateElo(1523, 1487, 'model_a');
    expect(Number.isInteger(newA)).toBe(true);
    expect(Number.isInteger(newB)).toBe(true);
  });

  it('handles extreme rating differences', () => {
    const { newA, newB } = calculateElo(2400, 800, 'model_a');
    // Should still produce valid ratings
    expect(newA).toBeGreaterThanOrEqual(2400);
    expect(newB).toBeLessThanOrEqual(800);
  });

  it('handles extreme upset with large rating gap', () => {
    const { newA, newB } = calculateElo(2400, 800, 'model_b');
    // Big swing for huge upset
    const swingB = newB - 800;
    expect(swingB).toBeGreaterThan(ELO_K_FACTOR / 2);
  });
});

// =============================================================================
// Display Formatting Tests
// =============================================================================

describe('formatElo', () => {
  it('formats a standard rating', () => {
    expect(formatElo(1523)).toBe('1523');
  });

  it('formats the initial rating', () => {
    expect(formatElo(INITIAL_ELO)).toBe('1500');
  });

  it('formats high ratings', () => {
    expect(formatElo(2100)).toBe('2100');
  });
});

describe('formatTrend', () => {
  it('formats positive trend with plus sign', () => {
    expect(formatTrend(15)).toBe('+15');
  });

  it('formats negative trend with minus sign', () => {
    expect(formatTrend(-8)).toBe('-8');
  });

  it('formats zero trend as em dash', () => {
    expect(formatTrend(0)).toBe('\u2014');
  });

  it('formats large positive trend', () => {
    expect(formatTrend(100)).toBe('+100');
  });

  it('formats large negative trend', () => {
    expect(formatTrend(-50)).toBe('-50');
  });
});

describe('getTrendColor', () => {
  it('returns status-success for positive trend', () => {
    expect(getTrendColor(15)).toBe('status-success');
  });

  it('returns status-error for negative trend', () => {
    expect(getTrendColor(-8)).toBe('status-error');
  });

  it('returns muted for zero trend', () => {
    expect(getTrendColor(0)).toBe('muted');
  });
});

describe('formatWinRate', () => {
  it('formats a typical win rate', () => {
    expect(formatWinRate(65, 100)).toBe('65.0%');
  });

  it('formats a perfect win rate', () => {
    expect(formatWinRate(10, 10)).toBe('100.0%');
  });

  it('formats a zero win rate', () => {
    expect(formatWinRate(0, 50)).toBe('0.0%');
  });

  it('returns "0.0%" when no battles', () => {
    expect(formatWinRate(0, 0)).toBe('0.0%');
  });

  it('formats fractional win rates', () => {
    expect(formatWinRate(2, 3)).toBe('66.7%');
  });
});

describe('getRankBadge', () => {
  it('returns gold medal for rank 1', () => {
    expect(getRankBadge(1)).toBe('\uD83E\uDD47');
  });

  it('returns silver medal for rank 2', () => {
    expect(getRankBadge(2)).toBe('\uD83E\uDD48');
  });

  it('returns bronze medal for rank 3', () => {
    expect(getRankBadge(3)).toBe('\uD83E\uDD49');
  });

  it('returns number string for rank 4', () => {
    expect(getRankBadge(4)).toBe('4');
  });

  it('returns number string for rank 10', () => {
    expect(getRankBadge(10)).toBe('10');
  });
});

describe('getProviderColor', () => {
  it('returns anthropic color for Anthropic', () => {
    expect(getProviderColor('Anthropic')).toBe('provider-anthropic');
  });

  it('returns openai color for OpenAI', () => {
    expect(getProviderColor('OpenAI')).toBe('provider-openai');
  });

  it('returns google color for Google', () => {
    expect(getProviderColor('Google')).toBe('provider-google');
  });

  it('returns xai color for xAI', () => {
    expect(getProviderColor('xAI')).toBe('provider-xai');
  });

  it('returns deepseek color for DeepSeek', () => {
    expect(getProviderColor('DeepSeek')).toBe('provider-deepseek');
  });

  it('returns alibaba color for Alibaba', () => {
    expect(getProviderColor('Alibaba')).toBe('provider-alibaba');
  });

  it('returns default color for unknown providers', () => {
    expect(getProviderColor('UnknownCo')).toBe('provider-default');
  });

  it('is case-insensitive', () => {
    expect(getProviderColor('ANTHROPIC')).toBe('provider-anthropic');
    expect(getProviderColor('openai')).toBe('provider-openai');
  });
});

// =============================================================================
// Constants Tests
// =============================================================================

describe('CODING_LANGUAGES', () => {
  it('has "all" as first entry', () => {
    expect(CODING_LANGUAGES[0]).toBe('all');
  });

  it('includes common languages', () => {
    expect(CODING_LANGUAGES).toContain('rust');
    expect(CODING_LANGUAGES).toContain('typescript');
    expect(CODING_LANGUAGES).toContain('python');
    expect(CODING_LANGUAGES).toContain('go');
  });

  it('has expected length', () => {
    expect(CODING_LANGUAGES.length).toBe(8);
  });
});

describe('LEADERBOARD_CATEGORIES', () => {
  it('contains all four categories', () => {
    expect(LEADERBOARD_CATEGORIES).toEqual(['coding', 'chat', 'research', 'deep-thinking']);
  });
});

describe('constants', () => {
  it('has K-factor of 32', () => {
    expect(ELO_K_FACTOR).toBe(32);
  });

  it('has initial ELO of 1500', () => {
    expect(INITIAL_ELO).toBe(1500);
  });
});
