/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for SnapshotBrowser.
 *
 * Demonstrates the AgentHarborFS snapshot browser with various states.
 *
 * Stories: Default, ZfsProvider, NoBranches, Empty, LargeHistory
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { FsSnapshot, FsBranch, FsProviderStatus } from '@agent-harbor/rest-client';
import { SnapshotBrowser } from '@agent-harbor/webui-shared/components/task-details/SnapshotBrowser';

// =============================================================================
// Fixtures
// =============================================================================

const GB = 1024 * 1024 * 1024;
const MB = 1024 * 1024;

const agentharborfsProvider: FsProviderStatus = {
  provider: 'agentharborfs',
  available: true,
  mountPoint: '/workspace',
  totalSpace: 200 * GB,
  usedSpace: 45.2 * GB,
  snapshotCount: 12,
};

const zfsProvider: FsProviderStatus = {
  provider: 'zfs',
  available: true,
  mountPoint: '/tank/workspaces',
  totalSpace: 500 * GB,
  usedSpace: 312 * GB,
  snapshotCount: 28,
};

const now = Date.now();

const defaultSnapshots: FsSnapshot[] = [
  {
    id: 'snap-1',
    sessionId: 'session-1',
    label: 'Initial clone',
    provider: 'agentharborfs',
    createdAt: new Date(now - 45 * 60 * 1000).toISOString(),
    size: 120 * MB,
    isBranchPoint: false,
  },
  {
    id: 'snap-2',
    sessionId: 'session-1',
    label: 'After dependency install',
    provider: 'agentharborfs',
    createdAt: new Date(now - 40 * 60 * 1000).toISOString(),
    size: 340 * MB,
    isBranchPoint: true,
    parentId: 'snap-1',
  },
  {
    id: 'snap-3',
    sessionId: 'session-1',
    label: 'Auth module created',
    provider: 'agentharborfs',
    createdAt: new Date(now - 30 * 60 * 1000).toISOString(),
    size: 18 * MB,
    isBranchPoint: false,
    parentId: 'snap-2',
  },
  {
    id: 'snap-4',
    sessionId: 'session-1',
    label: 'Tests added',
    provider: 'agentharborfs',
    createdAt: new Date(now - 20 * 60 * 1000).toISOString(),
    size: 12 * MB,
    isBranchPoint: false,
    parentId: 'snap-3',
  },
  {
    id: 'snap-5',
    sessionId: 'session-1',
    label: 'Refactor complete',
    provider: 'agentharborfs',
    createdAt: new Date(now - 10 * 60 * 1000).toISOString(),
    size: 8 * MB,
    isBranchPoint: false,
    parentId: 'snap-4',
  },
  {
    id: 'snap-6',
    sessionId: 'session-1',
    label: 'Pre-merge cleanup',
    provider: 'agentharborfs',
    createdAt: new Date(now - 2 * 60 * 1000).toISOString(),
    size: 4 * MB,
    isBranchPoint: false,
    parentId: 'snap-5',
  },
];

// Branch from snap-2
const branchSnapshots: FsSnapshot[] = [
  {
    id: 'snap-b1',
    sessionId: 'session-1',
    label: 'OAuth attempt',
    provider: 'agentharborfs',
    createdAt: new Date(now - 28 * 60 * 1000).toISOString(),
    size: 22 * MB,
    isBranchPoint: false,
    parentId: 'snap-2',
  },
  {
    id: 'snap-b2',
    sessionId: 'session-1',
    label: 'OAuth tests',
    provider: 'agentharborfs',
    createdAt: new Date(now - 25 * 60 * 1000).toISOString(),
    size: 6 * MB,
    isBranchPoint: false,
    parentId: 'snap-b1',
  },
  {
    id: 'snap-b3',
    sessionId: 'session-1',
    label: 'OAuth cleanup',
    provider: 'agentharborfs',
    createdAt: new Date(now - 22 * 60 * 1000).toISOString(),
    size: 3 * MB,
    isBranchPoint: false,
    parentId: 'snap-b2',
  },
];

const defaultBranches: FsBranch[] = [
  {
    id: 'branch-1',
    name: 'main',
    headSnapshotId: 'snap-6',
    createdAt: new Date(now - 45 * 60 * 1000).toISOString(),
    snapshotCount: 6,
  },
  {
    id: 'branch-2',
    name: 'experiment/alt-auth',
    headSnapshotId: 'snap-b3',
    createdAt: new Date(now - 28 * 60 * 1000).toISOString(),
    snapshotCount: 3,
  },
];

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Task Details/SnapshotBrowser',
  component: SnapshotBrowser,

  decorators: [
    (Story: () => any) => (
      <div class="w-[900px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'padded',
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof SnapshotBrowser>;

type Story = StoryObj<typeof SnapshotBrowser>;

// =============================================================================
// Stories
// =============================================================================

/**
 * Default: AgentHarborFS provider with 6 snapshots on main + 3 on experiment branch.
 */
export const Default: Story = {
  args: {
    snapshots: [...defaultSnapshots, ...branchSnapshots],
    branches: defaultBranches,
    providerStatus: agentharborfsProvider,
    currentSnapshotId: 'snap-6',
    onCreateBranch: (id, name) => console.log('Create branch:', name, 'from', id),
  },
};

/**
 * ZFS provider with different storage stats.
 */
export const ZfsProvider: Story = {
  args: {
    snapshots: defaultSnapshots.map(s => ({ ...s, provider: 'zfs' as const })),
    branches: [defaultBranches[0]!],
    providerStatus: zfsProvider,
    currentSnapshotId: 'snap-6',
    onCreateBranch: (id, name) => console.log('Create branch:', name, 'from', id),
  },
};

/**
 * Linear history, no branch points.
 */
export const NoBranches: Story = {
  args: {
    snapshots: defaultSnapshots.map(s => ({ ...s, isBranchPoint: false })),
    branches: [],
    providerStatus: agentharborfsProvider,
    currentSnapshotId: 'snap-6',
  },
};

/**
 * No snapshots available.
 */
export const Empty: Story = {
  args: {
    snapshots: [],
    branches: [],
    providerStatus: { ...agentharborfsProvider, snapshotCount: 0 },
  },
};

/**
 * 20+ snapshots showing scroll behavior and large history.
 */
export const LargeHistory: Story = {
  args: {
    snapshots: Array.from({ length: 24 }, (_, i) => {
      const labels = [
        'Initial clone',
        'Dependency install',
        'Config setup',
        'Auth module',
        'Database schema',
        'API endpoints',
        'Validation layer',
        'Error handling',
        'Unit tests',
        'Integration tests',
        'Logging setup',
        'Monitoring hooks',
        'Cache layer',
        'Rate limiting',
        'Documentation',
        'CI pipeline',
        'Performance tuning',
        'Security audit',
        'Code review fixes',
        'Refactoring pass',
        'Type cleanup',
        'Dead code removal',
        'Final tests',
        'Release prep',
      ];
      const base: FsSnapshot = {
        id: `snap-${i + 1}`,
        sessionId: 'session-1',
        label: labels[i] ?? `Snapshot ${i + 1}`,
        provider: 'agentharborfs',
        createdAt: new Date(now - (24 - i) * 5 * 60 * 1000).toISOString(),
        size: Math.floor(Math.random() * 100 + 5) * MB,
        isBranchPoint: i === 4 || i === 12,
      };
      if (i > 0) {
        base.parentId = `snap-${i}`;
      }
      return base;
    }),
    branches: [
      {
        id: 'branch-main',
        name: 'main',
        headSnapshotId: 'snap-24',
        createdAt: new Date(now - 120 * 60 * 1000).toISOString(),
        snapshotCount: 24,
      },
    ],
    providerStatus: { ...agentharborfsProvider, snapshotCount: 24 },
    currentSnapshotId: 'snap-24',
    onCreateBranch: (id, name) => console.log('Create branch:', name, 'from', id),
  },
};
