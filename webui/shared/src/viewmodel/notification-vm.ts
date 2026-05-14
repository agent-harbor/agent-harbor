/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Notification ViewModel
 *
 * Pure helper functions for manager agent notification display logic.
 * These functions transform API-level ManagerNotification data into
 * view-ready state without framework dependencies.
 *
 * **Key Principle**: ViewModels expose semantic state as enums, not presentation
 * values (colors, CSS classes, icons). Display mapping belongs in the View layer.
 *
 * **Usage**:
 * ```typescript
 * import { getNotificationIcon, groupByDate, getUnreadCount } from './notification-vm.js';
 *
 * const icon = getNotificationIcon('heartbeat');
 * const grouped = groupByDate(notifications);
 * const count = getUnreadCount(notifications);
 * ```
 */

import type { ManagerNotification, ManagerNotificationType } from '@agent-harbor/rest-client';

// =============================================================================
// Type Display Helpers
// =============================================================================

/**
 * Returns an icon identifier for a notification type.
 *
 * @param type - Notification type
 * @returns Icon name suitable for the design system
 */
export function getNotificationIcon(type: ManagerNotificationType): string {
  switch (type) {
    case 'heartbeat':
      return 'heart-pulse';
    case 'decision':
      return 'scale';
    case 'alert':
      return 'alert-triangle';
    case 'completion':
      return 'check-circle';
    case 'issue':
      return 'alert-circle';
  }
}

/**
 * Returns a semantic color token for a notification type.
 *
 * @param type - Notification type
 * @returns Semantic color token name
 */
export function getNotificationColor(type: ManagerNotificationType): string {
  switch (type) {
    case 'heartbeat':
      return 'green';
    case 'decision':
      return 'amber';
    case 'alert':
      return 'orange';
    case 'completion':
      return 'cyan';
    case 'issue':
      return 'red';
  }
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * Formats a notification timestamp as a relative or absolute time string.
 *
 * - Under 1 minute: "Just now"
 * - Under 1 hour: "Xm ago"
 * - Under 24 hours: "Xh ago"
 * - Otherwise: short date string
 *
 * @param createdAt - ISO 8601 timestamp
 * @param now - Current time (injectable for testing)
 * @returns Formatted time string
 */
export function formatNotificationTime(createdAt: string, now?: Date): string {
  const created = new Date(createdAt);
  const current = now ?? new Date();
  const diffMs = current.getTime() - created.getTime();
  const diffMinutes = Math.floor(diffMs / 60000);

  if (diffMinutes < 1) {
    return 'Just now';
  }

  if (diffMinutes < 60) {
    return `${diffMinutes}m ago`;
  }

  const diffHours = Math.floor(diffMinutes / 60);
  if (diffHours < 24) {
    return `${diffHours}h ago`;
  }

  return created.toLocaleDateString('en-US', { month: 'short', day: 'numeric' });
}

// =============================================================================
// Grouping & Filtering
// =============================================================================

/**
 * Date group labels for notification grouping.
 */
export type DateGroup = 'Today' | 'Yesterday' | 'Older';

/**
 * Groups notifications by date (Today, Yesterday, Older).
 *
 * @param notifications - Array of notifications
 * @param now - Current time (injectable for testing)
 * @returns Record mapping date group labels to notifications
 */
export function groupByDate(
  notifications: ManagerNotification[],
  now?: Date,
): Record<DateGroup, ManagerNotification[]> {
  const current = now ?? new Date();
  const today = new Date(current.getFullYear(), current.getMonth(), current.getDate());
  const yesterday = new Date(today.getTime() - 86400000);

  const groups: Record<DateGroup, ManagerNotification[]> = {
    Today: [],
    Yesterday: [],
    Older: [],
  };

  for (const notification of notifications) {
    const created = new Date(notification.createdAt);
    const createdDate = new Date(created.getFullYear(), created.getMonth(), created.getDate());

    if (createdDate.getTime() === today.getTime()) {
      groups.Today.push(notification);
    } else if (createdDate.getTime() === yesterday.getTime()) {
      groups.Yesterday.push(notification);
    } else {
      groups.Older.push(notification);
    }
  }

  return groups;
}

/**
 * Returns the count of unread notifications.
 *
 * @param notifications - Array of notifications
 * @returns Number of unread notifications
 */
export function getUnreadCount(notifications: ManagerNotification[]): number {
  return notifications.filter(n => !n.read).length;
}
