/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for FleetDashboard.
 *
 * Demonstrates multi-OS fleet topology, host status cards,
 * sync state banners, and fleet health summaries.
 *
 * Stories: HealthyFleet, PartiallyOffline, Syncing, SingleHost
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { FleetDashboard } from './FleetDashboard';
import type { FleetStatus } from '~/viewmodel/fleet-vm';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Admin/FleetDashboard',
  component: FleetDashboard,

  decorators: [
    (Story: () => any) => (
      <div class="w-[700px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof FleetDashboard>;

type Story = StoryObj<typeof FleetDashboard>;

// =============================================================================
// Fixtures
// =============================================================================

const now = new Date().toISOString();
const fiveMinAgo = new Date(Date.now() - 5 * 60 * 1000).toISOString();
const oneHourAgo = new Date(Date.now() - 60 * 60 * 1000).toISOString();
const oneDayAgo = new Date(Date.now() - 24 * 60 * 60 * 1000).toISOString();

const healthyFleet: FleetStatus = {
  hosts: [
    {
      id: 'h-1',
      hostname: 'linux-build-01',
      os: 'linux',
      arch: 'x86_64',
      role: 'leader',
      status: 'online',
      lastSeen: now,
      currentTask: 'Orchestrating 18-lens spec & security review',
    },
    {
      id: 'h-2',
      hostname: 'macos-m4-01',
      os: 'macos',
      arch: 'arm64',
      role: 'follower',
      status: 'online',
      lastSeen: now,
      currentTask: 'Seatbelt + APFS CoW snapshot verification',
    },
    {
      id: 'h-3',
      hostname: 'windows-11-01',
      os: 'windows',
      arch: 'x86_64',
      role: 'follower',
      status: 'online',
      lastSeen: now,
      currentTask: 'AppContainer + ReFS clone integration suite',
    },
    {
      id: 'h-4',
      hostname: 'linux-gpu-02',
      os: 'linux',
      arch: 'x86_64',
      role: 'follower',
      status: 'online',
      lastSeen: now,
      currentTask: 'Q3 cloud compute ledger & department quota audit',
    },
  ],
  syncState: 'idle',
  activeTests: 4,
};

const partiallyOfflineFleet: FleetStatus = {
  hosts: [
    {
      id: 'h-1',
      hostname: 'linux-build-01',
      os: 'linux',
      arch: 'x86_64',
      role: 'leader',
      status: 'online',
      lastSeen: now,
      currentTask: 'E2E auth tests',
    },
    {
      id: 'h-2',
      hostname: 'macos-m4-01',
      os: 'macos',
      arch: 'arm64',
      role: 'follower',
      status: 'online',
      lastSeen: fiveMinAgo,
    },
    {
      id: 'h-3',
      hostname: 'windows-11-01',
      os: 'windows',
      arch: 'x86_64',
      role: 'follower',
      status: 'offline',
      lastSeen: oneDayAgo,
    },
    {
      id: 'h-4',
      hostname: 'linux-build-02',
      os: 'linux',
      arch: 'x86_64',
      role: 'follower',
      status: 'offline',
      lastSeen: oneHourAgo,
    },
  ],
  syncState: 'idle',
  activeTests: 1,
};

const syncingFleet: FleetStatus = {
  hosts: [
    {
      id: 'h-1',
      hostname: 'linux-build-01',
      os: 'linux',
      arch: 'x86_64',
      role: 'leader',
      status: 'online',
      lastSeen: now,
      currentTask: 'Sync fence in progress',
    },
    {
      id: 'h-2',
      hostname: 'macos-m4-01',
      os: 'macos',
      arch: 'arm64',
      role: 'follower',
      status: 'syncing',
      lastSeen: now,
    },
    {
      id: 'h-3',
      hostname: 'windows-11-01',
      os: 'windows',
      arch: 'x86_64',
      role: 'follower',
      status: 'syncing',
      lastSeen: now,
    },
    {
      id: 'h-4',
      hostname: 'linux-build-02',
      os: 'linux',
      arch: 'x86_64',
      role: 'follower',
      status: 'syncing',
      lastSeen: now,
    },
  ],
  syncState: 'syncing',
  activeTests: 0,
};

const singleHostFleet: FleetStatus = {
  hosts: [
    {
      id: 'h-1',
      hostname: 'linux-build-01',
      os: 'linux',
      arch: 'x86_64',
      role: 'leader',
      status: 'online',
      lastSeen: now,
      currentTask: 'Running all tests locally',
    },
  ],
  syncState: 'idle',
  activeTests: 1,
};

// =============================================================================
// Stories
// =============================================================================

/**
 * Healthy fleet with all 4 hosts online.
 * Leader running E2E tests, followers idle or running unit tests.
 */
export const HealthyFleet: Story = {
  render: () => (
    <FleetDashboard fleet={healthyFleet} onHostClick={id => console.log('Host clicked:', id)} />
  ),
};

/**
 * Fleet with 2 hosts offline (Windows and second Linux).
 * Demonstrates the offline status indicator and health summary.
 */
export const PartiallyOffline: Story = {
  render: () => (
    <FleetDashboard
      fleet={partiallyOfflineFleet}
      onHostClick={id => console.log('Host clicked:', id)}
    />
  ),
};

/**
 * Fleet actively syncing. Leader online, all followers in syncing state.
 * Demonstrates the syncing banner and animated status indicators.
 */
export const Syncing: Story = {
  render: () => (
    <FleetDashboard fleet={syncingFleet} onHostClick={id => console.log('Host clicked:', id)} />
  ),
};

/**
 * Single host fleet (leader only, no followers).
 * Demonstrates minimal topology without connection lines.
 */
export const SingleHost: Story = {
  render: () => (
    <FleetDashboard fleet={singleHostFleet} onHostClick={id => console.log('Host clicked:', id)} />
  ),
};
