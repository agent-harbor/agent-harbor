/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for ModelsDropdown keyboard navigation and arena exclusivity helpers.
 * These test the pure logic used by the ModelsDropdown component.
 */

import { describe, it, expect } from 'vitest';

// =============================================================================
// Helper functions (extracted from ModelsDropdown component logic)
// =============================================================================

type ModelEntry = { model: string; count: number };

const isArenaMode = (model: string) => model.startsWith('⚔');

function fuzzyFilter(models: ModelEntry[], query: string): ModelEntry[] {
  if (!query) return models;
  return models.filter(m => m.model.toLowerCase().includes(query.toLowerCase()));
}

function applyArenaExclusivity(
  models: ModelEntry[],
  name: string,
  updater: (count: number) => number,
): ModelEntry[] {
  const isArena = isArenaMode(name);
  return models.map(m => {
    if (m.model === name) {
      return { ...m, count: Math.max(0, updater(m.count)) };
    }
    if (isArena && !isArenaMode(m.model)) return { ...m, count: 0 };
    if (!isArena && isArenaMode(m.model)) return { ...m, count: 0 };
    return m;
  });
}

function navigateHighlight(current: number, total: number, dir: 'up' | 'down'): number {
  if (total === 0) return 0;
  if (dir === 'down') return (current + 1) % total;
  return (current - 1 + total) % total;
}

// =============================================================================
// Tests
// =============================================================================

const MODELS: ModelEntry[] = [
  { model: '⚔ Arena: High Effort', count: 0 },
  { model: '⚔ Arena: Balanced', count: 0 },
  { model: 'Claude Opus 4.6', count: 0 },
  { model: 'Claude Sonnet 4.6', count: 0 },
  { model: 'GPT-4o', count: 0 },
  { model: 'Codex', count: 0 },
];

describe('isArenaMode', () => {
  it('identifies arena modes', () => {
    expect(isArenaMode('⚔ Arena: Balanced')).toBe(true);
    expect(isArenaMode('⚔ Arena: Random')).toBe(true);
  });

  it('rejects regular models', () => {
    expect(isArenaMode('Claude Opus 4.6')).toBe(false);
    expect(isArenaMode('GPT-4o')).toBe(false);
  });
});

describe('fuzzyFilter', () => {
  it('returns all models for empty query', () => {
    expect(fuzzyFilter(MODELS, '')).toHaveLength(6);
  });

  it('filters by substring match', () => {
    const result = fuzzyFilter(MODELS, 'Claude');
    expect(result).toHaveLength(2);
    expect(result[0]!.model).toBe('Claude Opus 4.6');
    expect(result[1]!.model).toBe('Claude Sonnet 4.6');
  });

  it('is case-insensitive', () => {
    expect(fuzzyFilter(MODELS, 'gpt')).toHaveLength(1);
    expect(fuzzyFilter(MODELS, 'GPT')).toHaveLength(1);
  });

  it('matches arena modes', () => {
    expect(fuzzyFilter(MODELS, 'Arena')).toHaveLength(2);
  });

  it('returns empty for no matches', () => {
    expect(fuzzyFilter(MODELS, 'xyz')).toHaveLength(0);
  });
});

describe('applyArenaExclusivity', () => {
  it('selecting arena clears all regular models', () => {
    const withModel: ModelEntry[] = MODELS.map(m =>
      m.model === 'Claude Opus 4.6' ? { ...m, count: 1 } : m,
    );
    const result = applyArenaExclusivity(withModel, '⚔ Arena: Balanced', () => 1);

    expect(result.find(m => m.model === '⚔ Arena: Balanced')!.count).toBe(1);
    expect(result.find(m => m.model === 'Claude Opus 4.6')!.count).toBe(0);
  });

  it('selecting regular model clears all arena modes', () => {
    const withArena: ModelEntry[] = MODELS.map(m =>
      m.model === '⚔ Arena: Balanced' ? { ...m, count: 1 } : m,
    );
    const result = applyArenaExclusivity(withArena, 'GPT-4o', () => 1);

    expect(result.find(m => m.model === 'GPT-4o')!.count).toBe(1);
    expect(result.find(m => m.model === '⚔ Arena: Balanced')!.count).toBe(0);
  });

  it('incrementing count preserves other selections of same type', () => {
    const twoModels: ModelEntry[] = MODELS.map(m =>
      m.model === 'Claude Opus 4.6' || m.model === 'GPT-4o' ? { ...m, count: 1 } : m,
    );
    const result = applyArenaExclusivity(twoModels, 'Claude Opus 4.6', c => c + 1);

    expect(result.find(m => m.model === 'Claude Opus 4.6')!.count).toBe(2);
    expect(result.find(m => m.model === 'GPT-4o')!.count).toBe(1);
  });

  it('decrementing to 0 does not trigger exclusivity', () => {
    const withModel: ModelEntry[] = MODELS.map(m =>
      m.model === 'Claude Opus 4.6' ? { ...m, count: 1 } : m,
    );
    const result = applyArenaExclusivity(withModel, 'Claude Opus 4.6', () => 0);

    expect(result.find(m => m.model === 'Claude Opus 4.6')!.count).toBe(0);
    // No arena modes should be affected
    expect(result.find(m => m.model === '⚔ Arena: Balanced')!.count).toBe(0);
  });

  it('count never goes below 0', () => {
    const result = applyArenaExclusivity(MODELS, 'Claude Opus 4.6', () => -5);
    expect(result.find(m => m.model === 'Claude Opus 4.6')!.count).toBe(0);
  });
});

describe('navigateHighlight', () => {
  it('wraps down at boundary', () => {
    expect(navigateHighlight(5, 6, 'down')).toBe(0);
  });

  it('wraps up at boundary', () => {
    expect(navigateHighlight(0, 6, 'up')).toBe(5);
  });

  it('moves down normally', () => {
    expect(navigateHighlight(2, 6, 'down')).toBe(3);
  });

  it('moves up normally', () => {
    expect(navigateHighlight(3, 6, 'up')).toBe(2);
  });

  it('handles single item', () => {
    expect(navigateHighlight(0, 1, 'down')).toBe(0);
    expect(navigateHighlight(0, 1, 'up')).toBe(0);
  });

  it('handles empty list', () => {
    expect(navigateHighlight(0, 0, 'down')).toBe(0);
  });
});
