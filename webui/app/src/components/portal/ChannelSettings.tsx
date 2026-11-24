/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ChannelSettings component.
 *
 * Table-based view for managing notification channels (Slack, email,
 * webhook, desktop). Supports enabling/disabling, testing connections,
 * editing config, and deleting channels.
 */

import { createSignal, For, Show } from 'solid-js';
import type { NotificationChannel, ChannelType } from '@agent-harbor/rest-client';

import {
  getChannelIcon,
  getChannelStatusColor,
  getChannelStatusLabel,
  formatLastUsed,
} from '../../viewmodel/channels-vm';

// =============================================================================
// Props
// =============================================================================

export interface ChannelSettingsProps {
  /** Configured notification channels */
  channels: NotificationChannel[];
  /** Called when a channel's enabled state is toggled */
  onToggleChannel?: (channel: NotificationChannel, enabled: boolean) => void;
  /** Called when "Test" is clicked on a channel */
  onTestChannel?: (channel: NotificationChannel) => void;
  /** Called when "Delete" is clicked on a channel */
  onDeleteChannel?: (channel: NotificationChannel) => void;
  /** Called when "Add Channel" is clicked with a type */
  onAddChannel?: (type: ChannelType) => void;
  /** ID of channel currently being tested (shows spinner) */
  testingChannelId?: string;
  /** Result of last test (null = no result) */
  testResult?: { channelId: string; success: boolean; message: string } | null;
}

// =============================================================================
// Constants
// =============================================================================

/** The dot carries the status hue; the word stays in a text tone (AA in both themes). */
const STATUS_COLOR_CLASSES: Record<string, { dot: string; text: string }> = {
  green: { dot: 'bg-status-success', text: 'text-primary' },
  gray: { dot: 'bg-text-muted', text: 'text-secondary' },
  red: { dot: 'bg-status-error', text: 'text-primary' },
};

const CHANNEL_TYPE_LABELS: Record<ChannelType, string> = {
  slack: 'Slack',
  email: 'Email',
  webhook: 'Webhook',
  desktop: 'Desktop',
};

const ICON_PATHS: Record<string, string> = {
  'message-square': 'M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z',
  mail: 'M4 4h16c1.1 0 2 .9 2 2v12c0 1.1-.9 2-2 2H4c-1.1 0-2-.9-2-2V6c0-1.1.9-2 2-2Zm16 2-8 5-8-5',
  webhook:
    'M12 2a4 4 0 0 0-4 4c0 1.1.45 2.1 1.17 2.83L6 12l3.17 3.17A4 4 0 1 0 12 22a4 4 0 0 0 2.83-1.17L18 18l-3.17-3.17A4 4 0 0 0 16 12a4 4 0 0 0-4-4',
  monitor: 'M20 3H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V5a2 2 0 0 0-2-2ZM8 21h8m-4-4v4',
};

const ALL_CHANNEL_TYPES: ChannelType[] = ['slack', 'email', 'webhook', 'desktop'];

// =============================================================================
// Component
// =============================================================================

export const ChannelSettings = (props: ChannelSettingsProps) => {
  const [showAddMenu, setShowAddMenu] = createSignal(false);

  return (
    <div class="space-y-4">
      {/* Header */}
      <div class="flex items-center justify-between">
        <div>
          <h3 class="text-base font-semibold text-heading">Notification Channels</h3>
          <p class="mt-0.5 text-xs text-muted">
            Configure where you receive agent notifications and alerts.
          </p>
        </div>
        <div class="relative">
          <button
            type="button"
            class="inline-flex items-center gap-1.5 rounded-lg bg-brand-primary px-3 py-1.5 text-xs font-medium text-black transition-colors hover:bg-brand-primary/90"
            onClick={() => setShowAddMenu(!showAddMenu())}
          >
            <svg
              class="h-3.5 w-3.5"
              fill="none"
              viewBox="0 0 24 24"
              stroke="currentColor"
              stroke-width="2.5"
            >
              <path stroke-linecap="round" stroke-linejoin="round" d="M12 4.5v15m7.5-7.5h-15" />
            </svg>
            Add Channel
          </button>

          {/* Add channel dropdown */}
          <Show when={showAddMenu()}>
            <div class="popup-surface absolute right-0 top-full z-10 mt-1 w-44">
              <For each={ALL_CHANNEL_TYPES}>
                {type => (
                  <button
                    type="button"
                    class="flex w-full items-center gap-2 px-3 py-2 text-left text-sm text-secondary transition-colors hover:bg-surface-hover hover:text-heading first:rounded-t-lg last:rounded-b-lg"
                    onClick={() => {
                      props.onAddChannel?.(type);
                      setShowAddMenu(false);
                    }}
                  >
                    <svg
                      class="h-4 w-4 text-muted"
                      fill="none"
                      viewBox="0 0 24 24"
                      stroke="currentColor"
                      stroke-width="2"
                    >
                      <path
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        d={ICON_PATHS[getChannelIcon(type)]}
                      />
                    </svg>
                    {CHANNEL_TYPE_LABELS[type]}
                  </button>
                )}
              </For>
            </div>
          </Show>
        </div>
      </div>

      {/* Test result feedback */}
      <Show when={props.testResult}>
        {result => {
          const r = result();
          return (
            <div
              role="status"
              class={`rounded-lg border px-3 py-2 text-xs text-primary ${
                r.success
                  ? 'border-status-success/40 bg-status-success/10'
                  : 'border-status-error/40 bg-status-error/10'
              }`}
            >
              {r.success ? 'Test successful' : 'Test failed'}: {r.message}
            </div>
          );
        }}
      </Show>

      {/* Channel table */}
      <Show
        when={props.channels.length > 0}
        fallback={
          <div class="rounded-lg border border-bdr-subtle bg-surface-card px-4 py-12 text-center">
            <svg
              class="mx-auto mb-3 h-10 w-10 text-muted opacity-30"
              fill="none"
              viewBox="0 0 24 24"
              stroke="currentColor"
              stroke-width="1.5"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                d="M8.625 12a.375.375 0 1 1-.75 0 .375.375 0 0 1 .75 0Zm0 0H8.25m4.125 0a.375.375 0 1 1-.75 0 .375.375 0 0 1 .75 0Zm0 0H12m4.125 0a.375.375 0 1 1-.75 0 .375.375 0 0 1 .75 0Zm0 0h-.375M21 12c0 4.556-4.03 8.25-9 8.25a9.764 9.764 0 0 1-2.555-.337A5.972 5.972 0 0 1 5.41 20.97a5.969 5.969 0 0 1-.474-.065 4.48 4.48 0 0 0 .978-2.025c.09-.457-.133-.901-.467-1.226C3.93 16.178 3 14.189 3 12c0-4.556 4.03-8.25 9-8.25s9 3.694 9 8.25Z"
              />
            </svg>
            <p class="text-sm text-muted">No channels configured</p>
            <p class="mt-1 text-xs text-muted opacity-60">
              Add a channel to receive agent notifications
            </p>
          </div>
        }
      >
        <div class="overflow-hidden rounded-lg border border-bdr-subtle">
          <table class="w-full text-sm">
            <thead>
              <tr class="border-b border-bdr-subtle bg-surface-card/50">
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Channel
                </th>
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Status
                </th>
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Enabled
                </th>
                <th class="px-4 py-2.5 text-left text-xs font-medium uppercase tracking-wider text-muted">
                  Last Used
                </th>
                <th class="px-4 py-2.5 text-right text-xs font-medium uppercase tracking-wider text-muted">
                  Actions
                </th>
              </tr>
            </thead>
            <tbody>
              <For each={props.channels}>
                {channel => {
                  const statusColor = getChannelStatusColor(channel.status);
                  const statusClasses =
                    STATUS_COLOR_CLASSES[statusColor] ?? STATUS_COLOR_CLASSES['gray'];
                  const iconPath = ICON_PATHS[getChannelIcon(channel.type)];
                  const isTesting = () => props.testingChannelId === channel.id;

                  return (
                    <tr class="border-b border-bdr-subtle last:border-b-0 bg-surface-card hover:bg-surface-hover/30 transition-colors">
                      {/* Channel name & type */}
                      <td class="px-4 py-3">
                        <div class="flex items-center gap-2.5">
                          <svg
                            class="h-4 w-4 text-muted shrink-0"
                            fill="none"
                            viewBox="0 0 24 24"
                            stroke="currentColor"
                            stroke-width="2"
                          >
                            <path stroke-linecap="round" stroke-linejoin="round" d={iconPath} />
                          </svg>
                          <div>
                            <div class="font-medium text-heading">{channel.name}</div>
                            <div class="text-xs text-muted">
                              {CHANNEL_TYPE_LABELS[channel.type]}
                            </div>
                          </div>
                        </div>
                      </td>

                      {/* Status */}
                      <td class="px-4 py-3">
                        <div class="flex items-center gap-1.5">
                          <span class={`h-2 w-2 rounded-full ${statusClasses?.dot}`} />
                          <span class={`text-xs ${statusClasses?.text}`}>
                            {getChannelStatusLabel(channel.status)}
                          </span>
                        </div>
                      </td>

                      {/* Enabled toggle */}
                      <td class="px-4 py-3">
                        <button
                          type="button"
                          class={`relative inline-flex h-5 w-9 items-center rounded-full border transition-colors ${
                            channel.enabled
                              ? 'border-brand-primary bg-brand-primary'
                              : 'border-bdr-interactive bg-surface-input'
                          }`}
                          onClick={() => props.onToggleChannel?.(channel, !channel.enabled)}
                          role="switch"
                          aria-checked={channel.enabled}
                        >
                          <span
                            class={`inline-block h-3.5 w-3.5 transform rounded-full shadow transition-transform ${
                              channel.enabled
                                ? 'translate-x-4 bg-white'
                                : 'translate-x-0.5 bg-text-secondary'
                            }`}
                          />
                        </button>
                      </td>

                      {/* Last used */}
                      <td class="px-4 py-3 text-xs text-muted">
                        {formatLastUsed(channel.lastUsed)}
                      </td>

                      {/* Actions */}
                      <td class="px-4 py-3 text-right">
                        <div class="flex items-center justify-end gap-1">
                          <button
                            type="button"
                            class="btn btn-secondary btn-sm"
                            onClick={() => props.onTestChannel?.(channel)}
                            disabled={isTesting()}
                          >
                            {isTesting() ? 'Testing...' : 'Test'}
                          </button>
                          <button
                            type="button"
                            class="btn btn-danger btn-sm"
                            onClick={() => props.onDeleteChannel?.(channel)}
                          >
                            Delete
                          </button>
                        </div>
                      </td>
                    </tr>
                  );
                }}
              </For>
            </tbody>
          </table>
        </div>
      </Show>
    </div>
  );
};
