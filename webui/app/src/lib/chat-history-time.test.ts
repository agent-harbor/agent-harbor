/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { formatLastActivity, sortByLastActivity } from './chat-history-time';

describe('sortByLastActivity', () => {
  it('orders newest first across offsets and precisions', () => {
    const items = [
      { id: 'utc-01', updatedAt: '2026-10-16T03:00:00+02:00' },
      { id: 'bad', updatedAt: 'not a date' },
      { id: 'utc-02', updatedAt: '2026-10-16T02:00:00.000Z' },
      { id: 'none', updatedAt: null },
      { id: 'utc-02.5', updatedAt: '2026-10-16T02:00:00.500000+00:00' },
      { id: 'old', updatedAt: '2025-01-31T00:59:08.001781Z' },
    ];
    expect(sortByLastActivity(items).map(i => i.id)).toEqual([
      'utc-02.5',
      'utc-02',
      'utc-01',
      'old',
      'bad',
      'none',
    ]);
    // The input is not mutated.
    expect(items[0]?.id).toBe('utc-01');
  });
});

describe('formatLastActivity', () => {
  const now = new Date(2026, 9, 16, 15, 30);

  it('shows the clock time for today', () => {
    const label = formatLastActivity(new Date(2026, 9, 16, 9, 5).toISOString(), now, 'en-US');
    expect(label).toMatch(/^9:05\sAM$/);
  });

  it('shows month and day within the year, and the year otherwise', () => {
    expect(formatLastActivity(new Date(2026, 2, 4, 12).toISOString(), now, 'en-US')).toBe('Mar 4');
    expect(formatLastActivity(new Date(2025, 0, 31, 12).toISOString(), now, 'en-US')).toBe(
      'Jan 31, 2025',
    );
  });

  it('returns an empty label for missing or invalid input', () => {
    expect(formatLastActivity(undefined, now)).toBe('');
    expect(formatLastActivity('garbage', now)).toBe('');
  });
});
