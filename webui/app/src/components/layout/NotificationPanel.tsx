/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * NotificationPanel component.
 *
 * Slide-out drawer from the right side showing manager agent notifications.
 * Displays notifications grouped by date (Today / Yesterday / Older)
 * with unread indicators and a "Mark all read" action.
 */

import { For, Show } from 'solid-js';
import type { ManagerNotification } from '@agent-harbor/rest-client';

import {
  getNotificationIcon,
  getNotificationColor,
  formatNotificationTime,
  groupByDate,
  getUnreadCount,
  type DateGroup,
} from '../../viewmodel/notification-vm';

// =============================================================================
// Props
// =============================================================================

export interface NotificationPanelProps {
  /** Whether the panel is open */
  isOpen: boolean;
  /** Notifications to display */
  notifications: ManagerNotification[];
  /** Called when a notification is clicked */
  onNotificationClick?: (notification: ManagerNotification) => void;
  /** Called when "Mark all read" is clicked */
  onMarkAllRead?: () => void;
  /** Called when the panel should close */
  onClose?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

const TYPE_COLOR_CLASSES: Record<string, string> = {
  green: 'text-status-success',
  amber: 'text-status-waiting',
  orange: 'text-status-warning',
  cyan: 'text-brand',
  red: 'text-status-error',
};

const ICON_PATHS: Record<string, string> = {
  'heart-pulse':
    'M3.343 7.778a4.5 4.5 0 0 1 7.339-1.46l1.318 1.57 1.318-1.57a4.5 4.5 0 0 1 7.4 4.934l-8.65 8.572a.1.1 0 0 1-.136 0L3.413 11.19a4.5 4.5 0 0 1-.07-3.413Z',
  scale: 'M12 3v18m-7-4 3.5-9 3.5 9m-6.5-2h6M17.5 8l3.5 9m-6.5-2h6',
  'alert-triangle':
    'M10.29 3.86 1.82 18a2 2 0 0 0 1.71 3h16.94a2 2 0 0 0 1.71-3L13.71 3.86a2 2 0 0 0-3.42 0ZM12 9v4m0 4h.01',
  'check-circle': 'M22 11.08V12a10 10 0 1 1-5.93-9.14M22 4 12 14.01l-3-3',
  'alert-circle':
    'M12 22c5.523 0 10-4.477 10-10S17.523 2 12 2 2 6.477 2 12s4.477 10 10 10Zm0-14v4m0 4h.01',
};

const DATE_GROUP_ORDER: DateGroup[] = ['Today', 'Yesterday', 'Older'];

// =============================================================================
// Component
// =============================================================================

export const NotificationPanel = (props: NotificationPanelProps) => {
  const grouped = () => groupByDate(props.notifications);
  const unreadCount = () => getUnreadCount(props.notifications);

  return (
    <>
      {/* Backdrop */}
      <Show when={props.isOpen}>
        <div
          class="modal-backdrop fixed inset-0 z-40 backdrop-blur-sm transition-opacity"
          onClick={() => props.onClose?.()}
        />
      </Show>

      {/* Drawer */}
      <div
        class={`fixed right-0 top-0 z-50 flex h-full w-96 flex-col border-l border-bdr-subtle bg-surface-page shadow-2xl transition-transform duration-300 ${
          props.isOpen ? 'translate-x-0' : 'translate-x-full'
        }`}
      >
        {/* Header */}
        <div class="flex items-center justify-between border-b border-bdr-subtle px-4 py-3">
          <div class="flex items-center gap-2">
            <h2 class="font-manrope text-sm font-semibold text-heading">Notifications</h2>
            <Show when={unreadCount() > 0}>
              <span class="inline-flex h-5 min-w-5 items-center justify-center rounded-full bg-brand-primary px-1.5 text-xs font-semibold tabular-nums text-on-brand">
                {unreadCount()}
              </span>
            </Show>
          </div>
          <div class="flex items-center gap-2">
            <Show when={unreadCount() > 0}>
              <button
                type="button"
                class="text-xs text-secondary hover:text-heading transition-colors"
                onClick={() => props.onMarkAllRead?.()}
              >
                Mark all read
              </button>
            </Show>
            <button
              type="button"
              class="rounded-lg p-1 text-muted hover:bg-surface-hover hover:text-heading transition-colors"
              onClick={() => props.onClose?.()}
              aria-label="Close notifications"
            >
              <svg
                class="h-5 w-5"
                fill="none"
                viewBox="0 0 24 24"
                stroke="currentColor"
                stroke-width="2"
              >
                <path stroke-linecap="round" stroke-linejoin="round" d="M6 18 18 6M6 6l12 12" />
              </svg>
            </button>
          </div>
        </div>

        {/* Notification list */}
        <div class="flex-1 overflow-y-auto">
          <Show
            when={props.notifications.length > 0}
            fallback={
              <div class="flex flex-col items-center justify-center px-4 py-16 text-center">
                <svg
                  class="mb-3 h-12 w-12 text-muted opacity-30"
                  fill="none"
                  viewBox="0 0 24 24"
                  stroke="currentColor"
                  stroke-width="1.5"
                >
                  <path
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    d="M14.857 17.082a23.848 23.848 0 0 0 5.454-1.31A8.967 8.967 0 0 1 18 9.75V9A6 6 0 0 0 6 9v.75a8.967 8.967 0 0 1-2.312 6.022c1.733.64 3.56 1.085 5.455 1.31m5.714 0a24.255 24.255 0 0 1-5.714 0m5.714 0a3 3 0 1 1-5.714 0"
                  />
                </svg>
                <p class="text-sm text-muted">No notifications yet</p>
                <p class="mt-1 text-xs text-muted opacity-60">
                  Manager agent updates will appear here
                </p>
              </div>
            }
          >
            <For each={DATE_GROUP_ORDER}>
              {group => {
                const notifications = () => grouped()[group];
                return (
                  <Show when={notifications().length > 0}>
                    <div class="px-4 pt-4">
                      <div class="mb-2 text-xs font-medium uppercase tracking-wider text-muted">
                        {group}
                      </div>
                      <div class="space-y-2">
                        <For each={notifications()}>
                          {notification => {
                            const color = getNotificationColor(notification.type);
                            const iconName = getNotificationIcon(notification.type);
                            const iconPath = ICON_PATHS[iconName] ?? ICON_PATHS['alert-circle'];
                            const colorClass = TYPE_COLOR_CLASSES[color] ?? 'text-secondary';

                            return (
                              <button
                                type="button"
                                class={`flex w-full items-start gap-3 rounded-lg bg-surface-card p-3 text-left transition-colors duration-150 hover:bg-surface-hover/50 ${
                                  !notification.read ? 'ring-1 ring-brand-light' : ''
                                }`}
                                onClick={() => props.onNotificationClick?.(notification)}
                              >
                                {/* Icon */}
                                <div class={`mt-0.5 shrink-0 ${colorClass}`}>
                                  <svg
                                    class="h-4 w-4"
                                    fill="none"
                                    viewBox="0 0 24 24"
                                    stroke="currentColor"
                                    stroke-width="2"
                                  >
                                    <path
                                      stroke-linecap="round"
                                      stroke-linejoin="round"
                                      d={iconPath}
                                    />
                                  </svg>
                                </div>

                                {/* Content */}
                                <div class="min-w-0 flex-1">
                                  <div class="flex items-center gap-2">
                                    <span
                                      class={`text-sm font-medium ${notification.read ? 'text-secondary' : 'text-heading'}`}
                                    >
                                      {notification.title}
                                    </span>
                                    <Show when={!notification.read}>
                                      <span class="h-1.5 w-1.5 shrink-0 rounded-full bg-brand-primary" />
                                    </Show>
                                  </div>
                                  <p class="mt-0.5 text-xs text-muted line-clamp-2">
                                    {notification.message}
                                  </p>
                                  <span class="mt-1 text-xs text-muted opacity-60">
                                    {formatNotificationTime(notification.createdAt)}
                                  </span>
                                </div>
                              </button>
                            );
                          }}
                        </For>
                      </div>
                    </div>
                  </Show>
                );
              }}
            </For>
          </Show>
        </div>
      </div>
    </>
  );
};
