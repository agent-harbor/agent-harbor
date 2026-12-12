/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Feature 10: Multi-OS Fleet Dashboard ViewModel
 *
 * Pure presentation ViewModel for fleet dashboard functionality.
 * Handles OS icons, role labels, host status colors, time formatting,
 * fleet health summaries, and OS-based grouping.
 *
 * **Architecture Pattern**: This is a pure ViewModel with no framework dependencies.
 * All functions are pure and synchronous. Can be tested entirely without browser
 * or TestClock.
 *
 * **Design Principle**: ViewModels expose semantic state as enums/strings,
 * not visual presentation values (colors, CSS classes). The View layer maps
 * these to visual properties.
 *
 * **Spec Reference**: specs/Multi-OS-Testing.md
 *
 * **Usage**:
 * ```typescript
 * getOsIcon('linux');              // 'linux'
 * getRoleLabel('leader');           // 'Leader'
 * getHostStatusColor('online');     // 'success'
 * formatLastSeen(date);            // 'Just now', '5m ago', '2h ago'
 * getFleetHealthSummary(hosts);     // { online: 2, offline: 1, syncing: 1, error: 0, total: 4 }
 * groupByOs(hosts);                 // { linux: [...], macos: [...], windows: [...] }
 * ```
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Types and Interfaces
// =============================================================================

/**
 * Operating system type.
 */
export type FleetOs = 'linux' | 'macos' | 'windows';

/**
 * Role of a host in the fleet.
 */
export type FleetRole = 'leader' | 'follower';

/**
 * Status of a fleet host.
 */
export type FleetHostStatus = 'online' | 'offline' | 'syncing' | 'error';

/**
 * A single host in the fleet.
 */
export interface FleetHost {
  /** Unique identifier */
  id: string;
  /** Host name */
  hostname: string;
  /** Operating system */
  os: FleetOs;
  /** Architecture (e.g., x86_64, arm64) */
  arch: string;
  /** Role in the fleet */
  role: FleetRole;
  /** Current status */
  status: FleetHostStatus;
  /** ISO 8601 timestamp of last seen activity */
  lastSeen: string;
  /** Currently running task, if any */
  currentTask?: string;
}

/**
 * Overall fleet status.
 */
export interface FleetStatus {
  /** All hosts in the fleet */
  hosts: FleetHost[];
  /** Current sync state */
  syncState: 'idle' | 'syncing' | 'fenced';
  /** Number of actively running tests */
  activeTests: number;
}

/**
 * Summary of fleet health.
 */
export interface FleetHealthSummary {
  online: number;
  offline: number;
  syncing: number;
  error: number;
  total: number;
}

/**
 * Hosts grouped by operating system.
 */
export interface HostsByOs {
  linux: FleetHost[];
  macos: FleetHost[];
  windows: FleetHost[];
}

// =============================================================================
// Constants
// =============================================================================

/** All valid OS types */
export const ALL_OS_TYPES: readonly FleetOs[] = ['linux', 'macos', 'windows'] as const;

/** All valid host statuses */
export const ALL_HOST_STATUSES: readonly FleetHostStatus[] = [
  'online',
  'offline',
  'syncing',
  'error',
] as const;

// =============================================================================
// Pure Helper Functions
// =============================================================================

/**
 * Returns a semantic icon name for an operating system.
 *
 * @param os - Operating system type
 * @returns Semantic icon name
 */
export function getOsIcon(os: FleetOs): string {
  switch (os) {
    case 'linux':
      return 'linux';
    case 'macos':
      return 'apple';
    case 'windows':
      return 'windows';
    default:
      return 'monitor';
  }
}

/**
 * Returns a human-readable label for a fleet role.
 *
 * @param role - Fleet role
 * @returns Display label
 */
export function getRoleLabel(role: FleetRole): string {
  switch (role) {
    case 'leader':
      return format(t({ ctx: 'fleet host role' })`Leader`);
    case 'follower':
      return format(t({ ctx: 'fleet host role' })`Follower`);
    default:
      return format(t({ ctx: 'fleet host role' })`Unknown`);
  }
}

/**
 * Returns a semantic color name for a host status.
 *
 * The View layer maps these to actual CSS colors.
 *
 * @param status - Host status
 * @returns Semantic color name
 */
export function getHostStatusColor(status: FleetHostStatus): string {
  switch (status) {
    case 'online':
      return 'success';
    case 'offline':
      return 'muted';
    case 'syncing':
      return 'warning';
    case 'error':
      return 'error';
    default:
      return 'muted';
  }
}

/**
 * Formats a last-seen timestamp as a human-readable relative string.
 *
 * Format rules:
 * - Less than 1 minute ago: "Just now"
 * - Less than 1 hour ago: "Xm ago"
 * - Less than 1 day ago: "Xh ago"
 * - 1 day or more ago: "Xd ago"
 *
 * @param date - ISO 8601 timestamp or Date object
 * @param now - Current time for comparison (defaults to Date.now())
 * @returns Formatted relative time string
 */
export function formatLastSeen(date: string | Date, now: number = Date.now()): string {
  const timestamp = typeof date === 'string' ? new Date(date).getTime() : date.getTime();
  const elapsed = Math.max(0, now - timestamp);

  const totalSeconds = Math.floor(elapsed / 1000);
  const totalMinutes = Math.floor(totalSeconds / 60);
  const totalHours = Math.floor(totalMinutes / 60);
  const totalDays = Math.floor(totalHours / 24);

  if (totalMinutes < 1) {
    return format(t`Just now`);
  }

  if (totalHours < 1) {
    return format(
      tn(
        '{$totalMinutes}m ago',
        '{$totalMinutes}m ago',
        { totalMinutes },
        {
          comment: 'totalMinutes: minutes since the host was last seen; m abbreviates minutes.',
        },
      ),
    );
  }

  if (totalDays < 1) {
    return format(
      tn(
        '{$totalHours}h ago',
        '{$totalHours}h ago',
        { totalHours },
        {
          comment: 'totalHours: hours since the host was last seen; h abbreviates hours.',
        },
      ),
    );
  }

  return format(
    tn(
      '{$totalDays}d ago',
      '{$totalDays}d ago',
      { totalDays },
      {
        comment: 'totalDays: days since the host was last seen; d abbreviates days.',
      },
    ),
  );
}

/**
 * Calculates a summary of fleet health from a list of hosts.
 *
 * @param hosts - Array of fleet hosts
 * @returns Health summary with counts per status
 */
export function getFleetHealthSummary(hosts: FleetHost[]): FleetHealthSummary {
  const summary: FleetHealthSummary = {
    online: 0,
    offline: 0,
    syncing: 0,
    error: 0,
    total: hosts.length,
  };

  for (const host of hosts) {
    if (host.status in summary) {
      summary[host.status]++;
    }
  }

  return summary;
}

/**
 * Groups hosts by operating system.
 *
 * @param hosts - Array of fleet hosts
 * @returns Object with hosts grouped by OS
 */
export function groupByOs(hosts: FleetHost[]): HostsByOs {
  const groups: HostsByOs = {
    linux: [],
    macos: [],
    windows: [],
  };

  for (const host of hosts) {
    if (host.os in groups) {
      groups[host.os].push(host);
    }
  }

  return groups;
}
