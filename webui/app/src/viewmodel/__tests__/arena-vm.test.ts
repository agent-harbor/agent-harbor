/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Arena ViewModel Tests
 *
 * Pure unit tests for arena label, description, icon, and formatting helpers.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import {
  getArenaModeLabel,
  getArenaModeDescription,
  getArenaModeIcon,
  getCategoryLabel,
  getCategoryIcon,
  getThinkingLevelLabel,
  getThinkingLevelDescription,
  getResultLabel,
  formatBattleAge,
} from '@agent-harbor/webui-shared/viewmodel/arena-vm';

// =============================================================================
// Arena Mode Label Tests
// =============================================================================

describe('getArenaModeLabel', () => {
  it('returns "High Effort" for high-effort mode', () => {
    expect(getArenaModeLabel('high-effort')).toBe('High Effort');
  });

  it('returns "Balanced" for balanced mode', () => {
    expect(getArenaModeLabel('balanced')).toBe('Balanced');
  });

  it('returns "Low Cost" for low-cost mode', () => {
    expect(getArenaModeLabel('low-cost')).toBe('Low Cost');
  });

  it('returns "Random" for random mode', () => {
    expect(getArenaModeLabel('random')).toBe('Random');
  });
});

// =============================================================================
// Arena Mode Description Tests
// =============================================================================

describe('getArenaModeDescription', () => {
  it('returns description for high-effort mode', () => {
    expect(getArenaModeDescription('high-effort')).toContain('top-tier');
  });

  it('returns description for balanced mode', () => {
    expect(getArenaModeDescription('balanced')).toContain('similar ELO');
  });

  it('returns description for low-cost mode', () => {
    expect(getArenaModeDescription('low-cost')).toContain('budget');
  });

  it('returns description for random mode', () => {
    expect(getArenaModeDescription('random')).toContain('random');
  });
});

// =============================================================================
// Arena Mode Icon Tests
// =============================================================================

describe('getArenaModeIcon', () => {
  it('returns "trophy" for high-effort', () => {
    expect(getArenaModeIcon('high-effort')).toBe('trophy');
  });

  it('returns "scale" for balanced', () => {
    expect(getArenaModeIcon('balanced')).toBe('scale');
  });

  it('returns "coin" for low-cost', () => {
    expect(getArenaModeIcon('low-cost')).toBe('coin');
  });

  it('returns "shuffle" for random', () => {
    expect(getArenaModeIcon('random')).toBe('shuffle');
  });
});

// =============================================================================
// Category Label Tests
// =============================================================================

describe('getCategoryLabel', () => {
  it('returns "Coding" for coding', () => {
    expect(getCategoryLabel('coding')).toBe('Coding');
  });

  it('returns "Chat" for chat', () => {
    expect(getCategoryLabel('chat')).toBe('Chat');
  });

  it('returns "Research" for research', () => {
    expect(getCategoryLabel('research')).toBe('Research');
  });

  it('returns "Deep Thinking" for deep-thinking', () => {
    expect(getCategoryLabel('deep-thinking')).toBe('Deep Thinking');
  });
});

// =============================================================================
// Category Icon Tests
// =============================================================================

describe('getCategoryIcon', () => {
  it('returns "code" for coding', () => {
    expect(getCategoryIcon('coding')).toBe('code');
  });

  it('returns "message" for chat', () => {
    expect(getCategoryIcon('chat')).toBe('message');
  });

  it('returns "book" for research', () => {
    expect(getCategoryIcon('research')).toBe('book');
  });

  it('returns "brain" for deep-thinking', () => {
    expect(getCategoryIcon('deep-thinking')).toBe('brain');
  });
});

// =============================================================================
// Thinking Level Tests
// =============================================================================

describe('getThinkingLevelLabel', () => {
  it('returns "Instant" for instant', () => {
    expect(getThinkingLevelLabel('instant')).toBe('Instant');
  });

  it('returns "Think" for think', () => {
    expect(getThinkingLevelLabel('think')).toBe('Think');
  });

  it('returns "XThink" for xthink', () => {
    expect(getThinkingLevelLabel('xthink')).toBe('XThink');
  });

  it('returns "Deep Think" for deep-think', () => {
    expect(getThinkingLevelLabel('deep-think')).toBe('Deep Think');
  });
});

describe('getThinkingLevelDescription', () => {
  it('returns description for instant', () => {
    expect(getThinkingLevelDescription('instant')).toContain('Standard speed');
  });

  it('returns description for think', () => {
    expect(getThinkingLevelDescription('think')).toContain('chain-of-thought');
  });

  it('returns description for xthink', () => {
    expect(getThinkingLevelDescription('xthink')).toContain('Extended');
  });

  it('returns description for deep-think', () => {
    expect(getThinkingLevelDescription('deep-think')).toContain('Maximum');
  });
});

// =============================================================================
// Battle Result Tests
// =============================================================================

describe('getResultLabel', () => {
  it('returns "Model A Wins" for model_a', () => {
    expect(getResultLabel('model_a')).toBe('Model A Wins');
  });

  it('returns "Model B Wins" for model_b', () => {
    expect(getResultLabel('model_b')).toBe('Model B Wins');
  });

  it('returns "Tie" for tie', () => {
    expect(getResultLabel('tie')).toBe('Tie');
  });

  it('returns "Both Bad" for both_bad', () => {
    expect(getResultLabel('both_bad')).toBe('Both Bad');
  });
});

// =============================================================================
// Battle Age Formatting Tests
// =============================================================================

describe('formatBattleAge', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    vi.setSystemTime(new Date('2026-04-16T12:00:00Z'));
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('returns "just now" for timestamps less than a minute ago', () => {
    expect(formatBattleAge('2026-04-16T11:59:30Z')).toBe('just now');
  });

  it('returns minutes ago for recent timestamps', () => {
    expect(formatBattleAge('2026-04-16T11:55:00Z')).toBe('5m ago');
  });

  it('returns hours ago for timestamps within a day', () => {
    expect(formatBattleAge('2026-04-16T09:00:00Z')).toBe('3h ago');
  });

  it('returns days ago for timestamps within a week', () => {
    expect(formatBattleAge('2026-04-14T12:00:00Z')).toBe('2d ago');
  });

  it('returns weeks ago for older timestamps', () => {
    expect(formatBattleAge('2026-03-30T12:00:00Z')).toBe('2w ago');
  });

  it('returns "just now" for invalid dates', () => {
    expect(formatBattleAge('not-a-date')).toBe('just now');
  });

  it('returns "just now" for future dates', () => {
    expect(formatBattleAge('2026-04-17T12:00:00Z')).toBe('just now');
  });
});
