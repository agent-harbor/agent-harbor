/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Notification ViewModel Tests
 *
 * Pure unit tests for notification-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { ManagerNotification } from '@agent-harbor/rest-client';
import {
  getNotificationIcon,
  getNotificationColor,
  formatNotificationTime,
  groupByDate,
  getUnreadCount,
} from '../notification-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createNotification(overrides: Partial<ManagerNotification> = {}): ManagerNotification {
  return {
    id: 'notif-1',
    type: 'heartbeat',
    title: 'Agent heartbeat',
    message: 'All agents running normally',
    severity: 'info',
    createdAt: '2026-04-16T10:00:00Z',
    read: false,
    ...overrides,
  };
}

// =============================================================================
// getNotificationIcon
// =============================================================================

describe('getNotificationIcon', () => {
  it('returns icon for heartbeat', () => {
    expect(getNotificationIcon('heartbeat')).toBe('heart-pulse');
  });

  it('returns icon for decision', () => {
    expect(getNotificationIcon('decision')).toBe('scale');
  });

  it('returns icon for alert', () => {
    expect(getNotificationIcon('alert')).toBe('alert-triangle');
  });

  it('returns icon for completion', () => {
    expect(getNotificationIcon('completion')).toBe('check-circle');
  });

  it('returns icon for issue', () => {
    expect(getNotificationIcon('issue')).toBe('alert-circle');
  });
});

// =============================================================================
// getNotificationColor
// =============================================================================

describe('getNotificationColor', () => {
  it('returns color for heartbeat', () => {
    expect(getNotificationColor('heartbeat')).toBe('green');
  });

  it('returns color for decision', () => {
    expect(getNotificationColor('decision')).toBe('amber');
  });

  it('returns color for alert', () => {
    expect(getNotificationColor('alert')).toBe('orange');
  });

  it('returns color for completion', () => {
    expect(getNotificationColor('completion')).toBe('cyan');
  });

  it('returns color for issue', () => {
    expect(getNotificationColor('issue')).toBe('red');
  });
});

// =============================================================================
// formatNotificationTime
// =============================================================================

describe('formatNotificationTime', () => {
  const now = new Date('2026-04-16T12:00:00Z');

  it('returns "Just now" for less than 1 minute', () => {
    expect(formatNotificationTime('2026-04-16T11:59:30Z', now)).toBe('Just now');
  });

  it('returns minutes ago for less than 1 hour', () => {
    expect(formatNotificationTime('2026-04-16T11:30:00Z', now)).toBe('30m ago');
  });

  it('returns hours ago for less than 24 hours', () => {
    expect(formatNotificationTime('2026-04-16T06:00:00Z', now)).toBe('6h ago');
  });

  it('returns date for more than 24 hours', () => {
    const result = formatNotificationTime('2026-04-10T10:00:00Z', now);
    expect(result).toContain('Apr');
    expect(result).toContain('10');
  });

  it('returns "1m ago" for exactly 1 minute', () => {
    expect(formatNotificationTime('2026-04-16T11:59:00Z', now)).toBe('1m ago');
  });

  it('returns "1h ago" for exactly 1 hour', () => {
    expect(formatNotificationTime('2026-04-16T11:00:00Z', now)).toBe('1h ago');
  });
});

// =============================================================================
// groupByDate
// =============================================================================

describe('groupByDate', () => {
  const now = new Date('2026-04-16T12:00:00Z');

  it('groups notifications into Today, Yesterday, Older', () => {
    const notifications = [
      createNotification({ id: '1', createdAt: '2026-04-16T10:00:00Z' }),
      createNotification({ id: '2', createdAt: '2026-04-15T14:00:00Z' }),
      createNotification({ id: '3', createdAt: '2026-04-10T10:00:00Z' }),
    ];

    const groups = groupByDate(notifications, now);
    expect(groups.Today).toHaveLength(1);
    expect(groups.Yesterday).toHaveLength(1);
    expect(groups.Older).toHaveLength(1);
  });

  it('returns empty arrays for all groups when given empty input', () => {
    const groups = groupByDate([], now);
    expect(groups.Today).toEqual([]);
    expect(groups.Yesterday).toEqual([]);
    expect(groups.Older).toEqual([]);
  });

  it('handles multiple notifications on the same day', () => {
    const notifications = [
      createNotification({ id: '1', createdAt: '2026-04-16T10:00:00Z' }),
      createNotification({ id: '2', createdAt: '2026-04-16T08:00:00Z' }),
      createNotification({ id: '3', createdAt: '2026-04-16T06:00:00Z' }),
    ];

    const groups = groupByDate(notifications, now);
    expect(groups.Today).toHaveLength(3);
    expect(groups.Yesterday).toHaveLength(0);
    expect(groups.Older).toHaveLength(0);
  });

  it('preserves order within groups', () => {
    const notifications = [
      createNotification({ id: 'a', createdAt: '2026-04-16T10:00:00Z' }),
      createNotification({ id: 'b', createdAt: '2026-04-16T08:00:00Z' }),
    ];

    const groups = groupByDate(notifications, now);
    expect(groups.Today[0]!.id).toBe('a');
    expect(groups.Today[1]!.id).toBe('b');
  });
});

// =============================================================================
// getUnreadCount
// =============================================================================

describe('getUnreadCount', () => {
  it('returns count of unread notifications', () => {
    const notifications = [
      createNotification({ id: '1', read: false }),
      createNotification({ id: '2', read: true }),
      createNotification({ id: '3', read: false }),
    ];

    expect(getUnreadCount(notifications)).toBe(2);
  });

  it('returns 0 for empty array', () => {
    expect(getUnreadCount([])).toBe(0);
  });

  it('returns 0 when all are read', () => {
    const notifications = [createNotification({ read: true }), createNotification({ read: true })];

    expect(getUnreadCount(notifications)).toBe(0);
  });

  it('returns total count when none are read', () => {
    const notifications = [
      createNotification({ read: false }),
      createNotification({ read: false }),
      createNotification({ read: false }),
    ];

    expect(getUnreadCount(notifications)).toBe(3);
  });
});
