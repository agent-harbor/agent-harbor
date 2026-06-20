/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Search ViewModel Tests
 *
 * Pure unit tests for search-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { SearchResult } from '@agent-harbor/rest-client';
import {
  getResultTypeIcon,
  getResultTypeLabel,
  getResultTypeColor,
  highlightMatch,
  formatScore,
  groupByType,
} from '../search-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createSearchResult(overrides: Partial<SearchResult> = {}): SearchResult {
  return {
    type: 'spec',
    title: 'WebUI-PRD.md',
    path: 'specs/Public/WebUI-PRD.md',
    snippet: 'OAuth2 sign-in flow',
    score: 0.95,
    ...overrides,
  };
}

// =============================================================================
// getResultTypeIcon
// =============================================================================

describe('getResultTypeIcon', () => {
  it('returns icon for spec', () => {
    expect(getResultTypeIcon('spec')).toBe('file-text');
  });

  it('returns icon for milestone', () => {
    expect(getResultTypeIcon('milestone')).toBe('flag');
  });

  it('returns icon for code_doc', () => {
    expect(getResultTypeIcon('code_doc')).toBe('code');
  });

  it('returns icon for memory', () => {
    expect(getResultTypeIcon('memory')).toBe('brain');
  });
});

// =============================================================================
// getResultTypeLabel
// =============================================================================

describe('getResultTypeLabel', () => {
  it('returns label for spec', () => {
    expect(getResultTypeLabel('spec')).toBe('Spec');
  });

  it('returns label for milestone', () => {
    expect(getResultTypeLabel('milestone')).toBe('Milestone');
  });

  it('returns label for code_doc', () => {
    expect(getResultTypeLabel('code_doc')).toBe('Code Doc');
  });

  it('returns label for memory', () => {
    expect(getResultTypeLabel('memory')).toBe('Memory');
  });
});

// =============================================================================
// getResultTypeColor
// =============================================================================

describe('getResultTypeColor', () => {
  it('returns color for spec', () => {
    expect(getResultTypeColor('spec')).toBe('blue');
  });

  it('returns color for milestone', () => {
    expect(getResultTypeColor('milestone')).toBe('green');
  });

  it('returns color for code_doc', () => {
    expect(getResultTypeColor('code_doc')).toBe('amber');
  });

  it('returns color for memory', () => {
    expect(getResultTypeColor('memory')).toBe('purple');
  });
});

// =============================================================================
// highlightMatch
// =============================================================================

describe('highlightMatch', () => {
  it('wraps matching text in <mark> tags', () => {
    expect(highlightMatch('OAuth2 sign-in flow', 'sign-in')).toBe(
      'OAuth2 <mark style="background-color: var(--brand-light); color: inherit;">sign-in</mark> flow',
    );
  });

  it('is case-insensitive', () => {
    expect(highlightMatch('Authentication System', 'auth')).toBe(
      '<mark style="background-color: var(--brand-light); color: inherit;">Auth</mark>entication System',
    );
  });

  it('highlights all occurrences', () => {
    expect(highlightMatch('test the test case', 'test')).toBe(
      '<mark style="background-color: var(--brand-light); color: inherit;">test</mark> the <mark style="background-color: var(--brand-light); color: inherit;">test</mark> case',
    );
  });

  it('returns original text for empty query', () => {
    expect(highlightMatch('some text', '')).toBe('some text');
  });

  it('escapes untrusted snippet markup for empty query', () => {
    expect(highlightMatch('<script>alert(1)</script>', '')).toBe(
      '&lt;script&gt;alert(1)&lt;/script&gt;',
    );
  });

  it('returns original text for whitespace-only query', () => {
    expect(highlightMatch('some text', '   ')).toBe('some text');
  });

  it('escapes special regex characters in query', () => {
    expect(highlightMatch('price is $10.00', '$10.00')).toBe(
      'price is <mark style="background-color: var(--brand-light); color: inherit;">$10.00</mark>',
    );
  });

  it('handles query with no matches', () => {
    expect(highlightMatch('hello world', 'xyz')).toBe('hello world');
  });

  it('escapes untrusted snippet markup before returning highlighted HTML', () => {
    expect(highlightMatch('<img src=x onerror=alert(1)>needle', 'needle')).toBe(
      '&lt;img src=x onerror=alert(1)&gt;<mark style="background-color: var(--brand-light); color: inherit;">needle</mark>',
    );
  });
});

// =============================================================================
// formatScore
// =============================================================================

describe('formatScore', () => {
  it('formats score as percentage', () => {
    expect(formatScore(0.95)).toBe('95%');
  });

  it('formats perfect score', () => {
    expect(formatScore(1)).toBe('100%');
  });

  it('formats zero score', () => {
    expect(formatScore(0)).toBe('0%');
  });

  it('rounds fractional percentages', () => {
    expect(formatScore(0.876)).toBe('88%');
  });

  it('rounds down at 0.5 boundary', () => {
    expect(formatScore(0.125)).toBe('13%');
  });
});

// =============================================================================
// groupByType
// =============================================================================

describe('groupByType', () => {
  it('groups results by their type', () => {
    const results = [
      createSearchResult({ type: 'spec', title: 'Spec 1' }),
      createSearchResult({ type: 'memory', title: 'Memory 1' }),
      createSearchResult({ type: 'spec', title: 'Spec 2' }),
      createSearchResult({ type: 'milestone', title: 'Milestone 1' }),
    ];

    const groups = groupByType(results);
    expect(groups['spec']).toHaveLength(2);
    expect(groups['memory']).toHaveLength(1);
    expect(groups['milestone']).toHaveLength(1);
    expect(groups['code_doc']).toBeUndefined();
  });

  it('returns empty object for empty input', () => {
    expect(groupByType([])).toEqual({});
  });

  it('preserves order within groups', () => {
    const results = [
      createSearchResult({ type: 'spec', title: 'B' }),
      createSearchResult({ type: 'spec', title: 'A' }),
    ];

    const groups = groupByType(results);
    expect(groups['spec']![0]!.title).toBe('B');
    expect(groups['spec']![1]!.title).toBe('A');
  });
});
