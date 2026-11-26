/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { formatLastActivity, formatRelativeAge, sortByLastActivity } from './chat-history-time';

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

describe('formatRelativeAge', () => {
  const now = new Date('2026-11-21T12:00:00Z');
  const ago = (ms: number) => new Date(now.getTime() - ms).toISOString();
  const MIN = 60_000;
  const DAY = 24 * 60 * MIN;

  it('names the age in its largest whole unit', () => {
    expect(formatRelativeAge(ago(20_000), now)).toBe('now');
    expect(formatRelativeAge(ago(5 * MIN), now)).toBe('5m');
    expect(formatRelativeAge(ago(3 * 60 * MIN + 59 * MIN), now)).toBe('3h');
    expect(formatRelativeAge(ago(3 * DAY), now)).toBe('3d');
    expect(formatRelativeAge(ago(6 * DAY + 23 * 60 * MIN), now)).toBe('6d');
    expect(formatRelativeAge(ago(14 * DAY), now)).toBe('2w');
    expect(formatRelativeAge(ago(29 * DAY), now)).toBe('4w');
    expect(formatRelativeAge(ago(125 * DAY), now)).toBe('4mo');
    expect(formatRelativeAge(ago(400 * DAY), now)).toBe('1y');
  });

  it('reads a future time as now and an unreadable one as empty', () => {
    expect(formatRelativeAge(new Date(now.getTime() + DAY).toISOString(), now)).toBe('now');
    expect(formatRelativeAge(undefined, now)).toBe('');
    expect(formatRelativeAge('garbage', now)).toBe('');
  });
});
