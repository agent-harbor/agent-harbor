/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 10: Fleet Dashboard Component
 *
 * Displays multi-OS fleet topology with leader/follower hierarchy,
 * per-host status cards, sync state, and fleet health summary.
 *
 * **Architecture Pattern**: Pure view component following MVVM. All business
 * logic lives in the ViewModel (fleet-vm.ts). The component only handles
 * rendering and user interaction.
 *
 * **Design Guidelines**:
 * - Brand accent: the brand-primary token
 * - Dark surface backgrounds
 * - Connection lines between leader and followers
 */

import { createMemo, For, Show, type JSX } from 'solid-js';
import {
  getOsIcon,
  getRoleLabel,
  getHostStatusColor,
  formatLastSeen,
  getFleetHealthSummary,
  groupByOs,
  type FleetHost,
  type FleetHostStatus,
  type FleetStatus,
} from '@agent-harbor/webui-shared/viewmodel/fleet-vm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';

// =============================================================================
// Types
// =============================================================================

/**
 * Props for the FleetDashboard component.
 */
export interface FleetDashboardProps {
  /** Fleet status data */
  fleet: FleetStatus;
  /** Callback when a host card is clicked */
  onHostClick?: (hostId: string) => void;
}

// =============================================================================
// Color mapping helpers (View layer responsibility)
// =============================================================================

function hostStatusDotClass(semanticColor: string): string {
  switch (semanticColor) {
    case 'success':
      return 'bg-status-success';
    case 'error':
      return 'bg-status-error';
    case 'warning':
      return 'bg-status-waiting animate-pulse';
    case 'muted':
      return 'bg-muted';
    default:
      return 'bg-muted';
  }
}

function syncStateBannerClass(syncState: string): string {
  switch (syncState) {
    case 'idle':
      return 'bg-surface-hover/50 border-bdr text-muted';
    case 'syncing':
      return 'bg-status-waiting-bg border-status-waiting/20 text-status-waiting-text';
    case 'fenced':
      return 'bg-brand-primary/10 border-brand-primary/20 text-brand';
    default:
      return 'bg-surface-hover/50 border-bdr text-muted';
  }
}

function syncStateLabel(syncState: string): Msg {
  switch (syncState) {
    case 'idle':
      return t`Idle`;
    case 'syncing':
      return t`Syncing...`;
    case 'fenced':
      return t`Sync Fenced`;
    default:
      // A state this build does not know yet: shown as the server names it.
      return verbatim(syncState);
  }
}

/** A host's status as its card reads it (shown capitalized by CSS). */
const HOST_STATUS_LABEL: Record<FleetHostStatus, Msg> = {
  online: t({ comment: 'A fleet host status.' })`online`,
  offline: t({ comment: 'A fleet host status.' })`offline`,
  syncing: t({ comment: 'A fleet host status.' })`syncing`,
  error: t({ comment: 'A fleet host status.' })`error`,
};

// =============================================================================
// Sub-components
// =============================================================================

function OsIconSvg(props: { os: string }): JSX.Element {
  const iconName = () => getOsIcon(props.os as any);

  return (
    <span class="text-secondary flex-shrink-0" aria-label={props.os} data-icon={iconName()}>
      <Show when={iconName() === 'linux'}>
        <svg class="w-5 h-5" fill="currentColor" viewBox="0 0 24 24">
          <path d="M12.504 0c-.155 0-.315.008-.48.021-4.226.333-3.105 4.807-3.17 6.298-.076 1.092-.3 1.953-1.05 3.02-.885 1.051-2.127 2.75-2.716 4.521-.278.832-.41 1.684-.287 2.489a.424.424 0 00-.11.135c-.26.268-.45.6-.663.839-.199.199-.485.267-.797.4-.313.136-.658.269-.864.68-.09.189-.136.394-.132.602 0 .199.027.4.055.536.058.399.116.728.04.97-.249.68-.28 1.145-.106 1.484.174.334.535.47.94.601.81.2 1.91.135 2.774.6.926.466 1.866.67 2.616.47.526-.116.97-.464 1.208-.946.587-.003 1.23-.269 2.26-.334.699-.058 1.574.267 2.577.2.025.134.063.198.114.333l.003.003c.391.778 1.113 1.368 1.884 1.43.39.033.77-.087 1.016-.331.408-.392.596-1.006.496-1.834-.109-.905-.38-1.257-.637-1.732-.161-.297-.333-.62-.371-.939-.038-.348.027-.684.127-1.027.099-.303.19-.612.19-.96 0-.199-.028-.398-.114-.596-1.011-2.351-3.195-3.073-3.196-3.073-.01-.005-.019-.008-.028-.013 0-.002 0-.004-.002-.006a5.11 5.11 0 00-.375-1.248c-.205-.578-.524-1.133-.524-1.88 0-.639.109-1.368.356-2.244a7.82 7.82 0 01-.05-.758c0-.607.047-1.23.157-1.847.109-.6.27-1.21.476-1.77.073-.184.18-.378.315-.547.134-.168.336-.323.556-.357.117-.015.283.01.403.082.12.073.22.186.273.334l.002.002c.178.563.333 1.206.397 1.833.065.578.074 1.17.007 1.712-.068.551-.196 1.058-.388 1.461-.202.342-.392.537-.556.732-.155.182-.296.367-.323.59-.023.187.019.378.068.558.127.572.233 1.141.233 1.788 0 .814-.35 1.443-.577 2.074-.224.633-.425 1.281-.425 2.102 0 .338.05.672.14 1.008a2.42 2.42 0 00.215.58c.262.5.481.866.481 1.534 0 .437-.079.82-.213 1.17a3.26 3.26 0 01-.488.802c-.167.184-.28.297-.28.505v.003c0 .004 0 .01.002.014.004.09.048.18.145.271.19.18.545.272.974.286.429.015.923-.071 1.333-.214.41-.143.736-.327.93-.494.002-.001.005-.003.006-.005a.168.168 0 00.062-.13c0-.014-.003-.028-.008-.04.013-.088.024-.176.024-.268 0-.446-.147-.87-.32-1.263-.174-.393-.373-.775-.496-1.166-.12-.383-.175-.774-.127-1.187.048-.413.177-.838.39-1.273.228-.468.517-.903.826-1.302a8.37 8.37 0 01.912-.913c.315-.267.637-.505.937-.746.301-.24.581-.488.809-.788A2.53 2.53 0 0020 12c0-.478-.097-.96-.247-1.436-.301-.951-.756-1.885-1.098-2.685-.344-.8-.54-1.475-.54-1.98 0-.508.072-.975.19-1.403.473-1.705 1.275-2.966 1.275-4.35 0-.335-.035-.664-.106-.977C19.025 1.283 18.065.1 16.604.055a3.5 3.5 0 00-.197-.006 3.175 3.175 0 00-1.903.62A9.99 9.99 0 0012.504 0z" />
        </svg>
      </Show>
      <Show when={iconName() === 'apple'}>
        <svg class="w-5 h-5" fill="currentColor" viewBox="0 0 24 24">
          <path d="M18.71 19.5c-.83 1.24-1.71 2.45-3.05 2.47-1.34.03-1.77-.79-3.29-.79-1.53 0-2 .77-3.27.82-1.31.05-2.3-1.32-3.14-2.53C4.25 17 2.94 12.45 4.7 9.39c.87-1.52 2.43-2.48 4.12-2.51 1.28-.02 2.5.87 3.29.87.78 0 2.26-1.07 3.8-.91.65.03 2.47.26 3.64 1.98-.09.06-2.17 1.28-2.15 3.81.03 3.02 2.65 4.03 2.68 4.04-.03.07-.42 1.44-1.38 2.83M13 3.5c.73-.83 1.94-1.46 2.94-1.5.13 1.17-.34 2.35-1.04 3.19-.69.85-1.83 1.51-2.95 1.42-.15-1.15.41-2.35 1.05-3.11z" />
        </svg>
      </Show>
      <Show when={iconName() === 'windows'}>
        <svg class="w-5 h-5" fill="currentColor" viewBox="0 0 24 24">
          <path d="M0 3.449L9.75 2.1v9.451H0m10.949-9.602L24 0v11.4H10.949M0 12.6h9.75v9.451L0 20.699M10.949 12.6H24V24l-12.9-1.801" />
        </svg>
      </Show>
    </span>
  );
}

function HostCard(props: { host: FleetHost; onClick?: (hostId: string) => void }): JSX.Element {
  const statusColor = () => getHostStatusColor(props.host.status);

  return (
    <button
      onClick={() => props.onClick?.(props.host.id)}
      class={`
        w-full p-3 rounded-lg border transition-all duration-base
        ${SESSION_CARD_SURFACE}
        hover:bg-surface-hover
        text-start cursor-pointer
        focus:outline-none focus-ring
      `}
      data-testid={`host-card-${props.host.id}`}
    >
      <div class="flex items-start gap-3">
        {/* OS Icon */}
        <OsIconSvg os={props.host.os} />

        {/* Host info */}
        <div class="flex-1 min-w-0">
          <div class="flex items-center gap-2">
            <span class="text-sm font-medium text-primary truncate" dir="ltr">
              {props.host.hostname}
            </span>
            {/* Role badge */}
            <span class={`chip ${props.host.role === 'leader' ? 'chip-brand' : 'chip-neutral'}`}>
              {getRoleLabel(props.host.role)}
            </span>
          </div>

          {/* Architecture */}
          <div class="text-xs text-muted mt-0.5" dir="ltr">
            {props.host.os} / {props.host.arch}
          </div>

          {/* Current task */}
          <Show when={props.host.currentTask}>
            <div class="mt-1 truncate text-xs text-secondary" dir="auto">
              {props.host.currentTask}
            </div>
          </Show>

          {/* Last seen */}
          <div class="text-xs text-muted mt-1">{formatLastSeen(props.host.lastSeen)}</div>
        </div>

        {/* Status indicator */}
        <div class="flex items-center gap-1.5 flex-shrink-0">
          <div class={`w-2 h-2 rounded-full ${hostStatusDotClass(statusColor())}`} />
          <span class="text-xs text-muted capitalize">
            {format(HOST_STATUS_LABEL[props.host.status] ?? verbatim(props.host.status))}
          </span>
        </div>
      </div>
    </button>
  );
}

// =============================================================================
// Main Component
// =============================================================================

/**
 * Fleet Dashboard.
 *
 * Displays multi-OS fleet topology with:
 * - Fleet topology: leader node at top, followers below, connection lines
 * - Per-host card: hostname, OS icon, role badge, status indicator, current task
 * - Sync state banner (idle/syncing/fenced)
 * - Fleet health summary bar (N online, N offline)
 */
export function FleetDashboard(props: FleetDashboardProps): JSX.Element {
  const healthSummary = createMemo(() => getFleetHealthSummary(props.fleet.hosts));
  const _hostsByOs = createMemo(() => groupByOs(props.fleet.hosts));

  const leader = createMemo(() => props.fleet.hosts.find(h => h.role === 'leader'));
  const followers = createMemo(() => props.fleet.hosts.filter(h => h.role === 'follower'));

  /** "(3 active tests)" beside the sync state. */
  const activeTestsLabel = () => {
    const count = props.fleet.activeTests;
    return format(tn('({$count} active test)', '({$count} active tests)', { count }));
  };

  /** One entry of the health bar: how many hosts are in a status. */
  const healthCount = (count: number, status: FleetHostStatus): string => {
    switch (status) {
      case 'online':
        return format(tn('{$count} online', '{$count} online', { count }));
      case 'syncing':
        return format(tn('{$count} syncing', '{$count} syncing', { count }));
      case 'offline':
        return format(tn('{$count} offline', '{$count} offline', { count }));
      case 'error':
        return format(tn('{$count} error', '{$count} error', { count }));
    }
  };

  return (
    <div class="w-full" data-testid="fleet-dashboard">
      {/* Sync state banner */}
      <div
        class={`flex items-center justify-center gap-2 px-4 py-2 rounded-lg border mb-4 ${syncStateBannerClass(props.fleet.syncState)}`}
        data-testid="sync-state-banner"
      >
        <Show when={props.fleet.syncState === 'syncing'}>
          <svg class="w-4 h-4 animate-spin" fill="none" stroke="currentColor" viewBox="0 0 24 24">
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M4 4v5h.582m15.356 2A8.001 8.001 0 004.582 9m0 0H9m11 11v-5h-.581m0 0a8.003 8.003 0 01-15.357-2m15.357 2H15"
            />
          </svg>
        </Show>
        <span class="text-sm font-medium">{format(syncStateLabel(props.fleet.syncState))}</span>
        <Show when={props.fleet.activeTests > 0}>
          <span class="text-xs text-muted">{activeTestsLabel()}</span>
        </Show>
      </div>

      {/* Fleet health summary bar */}
      <div class="flex items-center gap-4 px-1 mb-4">
        <span class="text-sm font-medium text-primary">{format(t`Fleet Health`)}</span>
        <div class="flex items-center gap-3 text-xs">
          <div class="flex items-center gap-1">
            <div class="w-2 h-2 rounded-full bg-status-success" />
            <span class="text-muted">{healthCount(healthSummary().online, 'online')}</span>
          </div>
          <Show when={healthSummary().syncing > 0}>
            <div class="flex items-center gap-1">
              <div class="w-2 h-2 rounded-full bg-status-waiting" />
              <span class="text-muted">{healthCount(healthSummary().syncing, 'syncing')}</span>
            </div>
          </Show>
          <Show when={healthSummary().offline > 0}>
            <div class="flex items-center gap-1">
              <div class="w-2 h-2 rounded-full bg-muted" />
              <span class="text-muted">{healthCount(healthSummary().offline, 'offline')}</span>
            </div>
          </Show>
          <Show when={healthSummary().error > 0}>
            <div class="flex items-center gap-1">
              <div class="w-2 h-2 rounded-full bg-status-error" />
              <span class="text-muted">{healthCount(healthSummary().error, 'error')}</span>
            </div>
          </Show>
        </div>
      </div>

      {/* Fleet topology */}
      <div class="space-y-3">
        {/* Leader */}
        <Show when={leader()}>
          {leaderHost => (
            <div>
              <HostCard
                host={leaderHost()}
                {...(props.onHostClick ? { onClick: props.onHostClick } : {})}
              />
            </div>
          )}
        </Show>

        {/* Connection line */}
        <Show when={leader() && followers().length > 0}>
          <div class="flex justify-center">
            <div class="w-px h-6 bg-gradient-to-b from-brand-primary/40 to-default" />
          </div>
        </Show>

        {/* Followers */}
        <Show when={followers().length > 0}>
          <div class="grid grid-cols-1 sm:grid-cols-2 gap-2">
            <For each={followers()}>
              {host => (
                <HostCard
                  host={host}
                  {...(props.onHostClick ? { onClick: props.onHostClick } : {})}
                />
              )}
            </For>
          </div>
        </Show>
      </div>

      {/* Empty state */}
      <Show when={props.fleet.hosts.length === 0}>
        <div class="text-center py-8 text-muted text-sm">
          {format(t`No hosts in fleet. Enroll executors to get started.`)}
        </div>
      </Show>
    </div>
  );
}

// =============================================================================
// Exports
// =============================================================================

export default FleetDashboard;
