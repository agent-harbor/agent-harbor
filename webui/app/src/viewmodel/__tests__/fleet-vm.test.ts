/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fleet Dashboard ViewModel Tests
 *
 * Comprehensive test suite for fleet ViewModel functions:
 * - getOsIcon: icon mapping for operating systems
 * - getRoleLabel: human-readable labels for fleet roles
 * - getHostStatusColor: color mapping for host statuses
 * - formatLastSeen: relative time formatting
 * - getFleetHealthSummary: fleet health aggregation
 * - groupByOs: host grouping by operating system
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  getOsIcon,
  getRoleLabel,
  getHostStatusColor,
  formatLastSeen,
  getFleetHealthSummary,
  groupByOs,
  type FleetHost,
  ALL_OS_TYPES,
  ALL_HOST_STATUSES,
} from '@agent-harbor/webui-shared/viewmodel/fleet-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function createHost(overrides?: Partial<FleetHost>): FleetHost {
  return {
    id: 'host-1',
    hostname: 'linux-build-01',
    os: 'linux',
    arch: 'x86_64',
    role: 'leader',
    status: 'online',
    lastSeen: '2025-01-15T10:00:00Z',
    ...overrides,
  };
}

const REALISTIC_FLEET: FleetHost[] = [
  createHost({
    id: 'host-1',
    hostname: 'linux-build-01',
    os: 'linux',
    arch: 'x86_64',
    role: 'leader',
    status: 'online',
    currentTask: 'E2E auth tests',
  }),
  createHost({
    id: 'host-2',
    hostname: 'macos-m4-01',
    os: 'macos',
    arch: 'arm64',
    role: 'follower',
    status: 'online',
  }),
  createHost({
    id: 'host-3',
    hostname: 'windows-11-01',
    os: 'windows',
    arch: 'x86_64',
    role: 'follower',
    status: 'syncing',
  }),
  createHost({
    id: 'host-4',
    hostname: 'linux-build-02',
    os: 'linux',
    arch: 'x86_64',
    role: 'follower',
    status: 'offline',
  }),
];

// =============================================================================
// getOsIcon
// =============================================================================

describe('getOsIcon', () => {
  it('returns linux for linux', () => {
    expect(getOsIcon('linux')).toBe('linux');
  });

  it('returns apple for macos', () => {
    expect(getOsIcon('macos')).toBe('apple');
  });

  it('returns windows for windows', () => {
    expect(getOsIcon('windows')).toBe('windows');
  });

  it('returns a value for all OS types', () => {
    for (const os of ALL_OS_TYPES) {
      expect(getOsIcon(os)).toBeTruthy();
    }
  });
});

// =============================================================================
// getRoleLabel
// =============================================================================

describe('getRoleLabel', () => {
  it('returns Leader for leader', () => {
    expect(getRoleLabel('leader')).toBe('Leader');
  });

  it('returns Follower for follower', () => {
    expect(getRoleLabel('follower')).toBe('Follower');
  });
});

// =============================================================================
// getHostStatusColor
// =============================================================================

describe('getHostStatusColor', () => {
  it('returns success for online', () => {
    expect(getHostStatusColor('online')).toBe('success');
  });

  it('returns muted for offline', () => {
    expect(getHostStatusColor('offline')).toBe('muted');
  });

  it('returns warning for syncing', () => {
    expect(getHostStatusColor('syncing')).toBe('warning');
  });

  it('returns error for error', () => {
    expect(getHostStatusColor('error')).toBe('error');
  });

  it('returns a value for all host statuses', () => {
    for (const status of ALL_HOST_STATUSES) {
      expect(getHostStatusColor(status)).toBeTruthy();
    }
  });
});

// =============================================================================
// formatLastSeen
// =============================================================================

describe('formatLastSeen', () => {
  const NOW = new Date('2025-01-15T10:00:00Z').getTime();

  it('returns Just now for less than 1 minute ago', () => {
    expect(formatLastSeen('2025-01-15T10:00:00Z', NOW)).toBe('Just now');
    expect(formatLastSeen('2025-01-15T09:59:30Z', NOW)).toBe('Just now');
  });

  it('formats minutes ago', () => {
    expect(formatLastSeen('2025-01-15T09:55:00Z', NOW)).toBe('5m ago');
    expect(formatLastSeen('2025-01-15T09:30:00Z', NOW)).toBe('30m ago');
  });

  it('formats hours ago', () => {
    expect(formatLastSeen('2025-01-15T08:00:00Z', NOW)).toBe('2h ago');
    expect(formatLastSeen('2025-01-15T04:00:00Z', NOW)).toBe('6h ago');
  });

  it('formats days ago', () => {
    expect(formatLastSeen('2025-01-14T10:00:00Z', NOW)).toBe('1d ago');
    expect(formatLastSeen('2025-01-12T10:00:00Z', NOW)).toBe('3d ago');
  });

  it('handles Date object input', () => {
    const date = new Date('2025-01-15T09:55:00Z');
    expect(formatLastSeen(date, NOW)).toBe('5m ago');
  });

  it('handles future dates (clamps to Just now)', () => {
    expect(formatLastSeen('2025-01-15T10:05:00Z', NOW)).toBe('Just now');
  });
});

// =============================================================================
// getFleetHealthSummary
// =============================================================================

describe('getFleetHealthSummary', () => {
  it('returns all zeros for empty fleet', () => {
    expect(getFleetHealthSummary([])).toEqual({
      online: 0,
      offline: 0,
      syncing: 0,
      error: 0,
      total: 0,
    });
  });

  it('counts statuses correctly for realistic fleet', () => {
    const summary = getFleetHealthSummary(REALISTIC_FLEET);
    expect(summary).toEqual({
      online: 2,
      offline: 1,
      syncing: 1,
      error: 0,
      total: 4,
    });
  });

  it('handles all same status', () => {
    const hosts = [createHost({ status: 'online' }), createHost({ status: 'online' })];
    expect(getFleetHealthSummary(hosts)).toEqual({
      online: 2,
      offline: 0,
      syncing: 0,
      error: 0,
      total: 2,
    });
  });

  it('counts error hosts', () => {
    const hosts = [createHost({ status: 'error' }), createHost({ status: 'online' })];
    const summary = getFleetHealthSummary(hosts);
    expect(summary.error).toBe(1);
    expect(summary.online).toBe(1);
  });
});

// =============================================================================
// groupByOs
// =============================================================================

describe('groupByOs', () => {
  it('returns empty groups for empty input', () => {
    expect(groupByOs([])).toEqual({ linux: [], macos: [], windows: [] });
  });

  it('groups the realistic fleet correctly', () => {
    const groups = groupByOs(REALISTIC_FLEET);
    expect(groups.linux).toHaveLength(2);
    expect(groups.macos).toHaveLength(1);
    expect(groups.windows).toHaveLength(1);
  });

  it('preserves host order within groups', () => {
    const groups = groupByOs(REALISTIC_FLEET);
    expect(groups.linux[0]!.hostname).toBe('linux-build-01');
    expect(groups.linux[1]!.hostname).toBe('linux-build-02');
  });

  it('handles all same OS', () => {
    const hosts = [createHost({ id: '1', os: 'linux' }), createHost({ id: '2', os: 'linux' })];
    const groups = groupByOs(hosts);
    expect(groups.linux).toHaveLength(2);
    expect(groups.macos).toHaveLength(0);
    expect(groups.windows).toHaveLength(0);
  });

  it('handles single host', () => {
    const hosts = [createHost({ os: 'windows' })];
    const groups = groupByOs(hosts);
    expect(groups.windows).toHaveLength(1);
    expect(groups.linux).toHaveLength(0);
    expect(groups.macos).toHaveLength(0);
  });
});
