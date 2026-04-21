/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  TeamManagementObservabilityVM,
  calculateSharePercent,
  formatCompactNumber,
  getSubscriptionUsagePercent,
  getTotalTokens,
  type TeamObservabilitySnapshot,
} from '../team-management-observability-vm';

const createSnapshot = (): TeamObservabilitySnapshot => ({
  generatedAt: '2026-04-21T08:00:00Z',
  period: '7d',
  workspaces: [
    {
      id: 'workspace-platform',
      name: 'Platform',
      repositoryCount: 8,
      activeSessionCount: 12,
      tokenCount: 1_200_000,
      memberCount: 2,
    },
    {
      id: 'workspace-product',
      name: 'Product',
      repositoryCount: 5,
      activeSessionCount: 4,
      tokenCount: 300_000,
      memberCount: 1,
    },
  ],
  members: [
    {
      id: 'member-1',
      name: 'Ada Lovelace',
      email: 'ada@example.com',
      role: 'admin',
      workspaceIds: ['workspace-platform'],
      subscriptionIds: ['sub-claude-pro', 'sub-codex-plus'],
      tokenCount: 1_000_000,
      messageCount: 700,
      linesOfCode: 12_000,
      sessionCount: 9,
      lastActiveAt: '2026-04-21T07:40:00Z',
    },
    {
      id: 'member-2',
      name: 'Grace Hopper',
      email: 'grace@example.com',
      role: 'developer',
      workspaceIds: ['workspace-platform', 'workspace-product'],
      subscriptionIds: ['sub-codex-plus'],
      tokenCount: 500_000,
      messageCount: 300,
      linesOfCode: 8_000,
      sessionCount: 5,
      lastActiveAt: '2026-04-20T22:00:00Z',
    },
  ],
  subscriptions: [
    {
      id: 'sub-claude-pro',
      provider: 'Claude',
      planName: 'Pro',
      status: 'active',
      tokenLimit: 2_000_000,
      tokensConsumed: 1_400_000,
      renewsAt: '2026-05-01T00:00:00Z',
    },
    {
      id: 'sub-codex-plus',
      provider: 'Codex',
      planName: 'Plus',
      status: 'active',
      tokenLimit: null,
      tokensConsumed: 800_000,
      renewsAt: null,
    },
  ],
  usageByAgentModel: [
    {
      agentName: 'Codex',
      modelName: 'gpt-5.4',
      tokenCount: 900_000,
      sessionCount: 8,
      memberId: 'member-1',
      workspaceId: 'workspace-platform',
    },
    {
      agentName: 'Codex',
      modelName: 'gpt-5.4',
      tokenCount: 300_000,
      sessionCount: 2,
      memberId: 'member-2',
      workspaceId: 'workspace-product',
    },
    {
      agentName: 'Claude Code',
      modelName: 'Claude 3.7 Sonnet',
      tokenCount: 300_000,
      sessionCount: 4,
      memberId: 'member-2',
      workspaceId: 'workspace-platform',
    },
  ],
  recordings: [
    {
      id: 'recording-older',
      memberId: 'member-2',
      workspaceId: 'workspace-product',
      title: 'Refactor onboarding wizard',
      agentName: 'Codex',
      modelName: 'gpt-5.4',
      tokenCount: 300_000,
      startedAt: '2026-04-20T12:00:00Z',
      durationSeconds: 2100,
      s3Uri: 's3://agent-harbor-recordings/product/recording-older',
    },
    {
      id: 'recording-newer',
      memberId: 'member-1',
      workspaceId: 'workspace-platform',
      title: 'Investigate API latency',
      agentName: 'Codex',
      modelName: 'gpt-5.4',
      tokenCount: 900_000,
      startedAt: '2026-04-21T07:00:00Z',
      durationSeconds: 1800,
      s3Uri: 's3://agent-harbor-recordings/platform/recording-newer',
    },
  ],
});

describe('formatCompactNumber', () => {
  it('formats large numbers compactly', () => {
    expect(formatCompactNumber(1_500_000)).toBe('1.5M');
  });
});

describe('calculateSharePercent', () => {
  it('calculates a rounded percentage share', () => {
    expect(calculateSharePercent(1, 3)).toBe(33.3);
  });

  it('returns zero when the total is zero', () => {
    expect(calculateSharePercent(100, 0)).toBe(0);
  });
});

describe('getSubscriptionUsagePercent', () => {
  it('returns null for unlimited subscriptions', () => {
    expect(
      getSubscriptionUsagePercent({
        id: 'sub',
        provider: 'OpenAI',
        planName: 'Business',
        status: 'active',
        tokenLimit: null,
        tokensConsumed: 10,
        renewsAt: null,
      }),
    ).toBeNull();
  });

  it('caps subscription usage at 100 percent', () => {
    expect(
      getSubscriptionUsagePercent({
        id: 'sub',
        provider: 'Anthropic',
        planName: 'Team',
        status: 'active',
        tokenLimit: 10,
        tokensConsumed: 25,
        renewsAt: null,
      }),
    ).toBe(100);
  });
});

describe('getTotalTokens', () => {
  it('sums token counts', () => {
    expect(getTotalTokens([{ tokenCount: 10 }, { tokenCount: 15 }])).toBe(25);
  });
});

describe('TeamManagementObservabilityVM', () => {
  it('returns empty aggregates for null data', () => {
    const vm = new TeamManagementObservabilityVM(null);

    expect(vm.hasData).toBe(false);
    expect(vm.totalTokens).toBe(0);
    expect(vm.totalSessions).toBe(0);
    expect(vm.memberRows).toEqual([]);
    expect(vm.agentModelRows).toEqual([]);
    expect(vm.recordingRows).toEqual([]);
  });

  it('computes headline totals from the snapshot', () => {
    const vm = new TeamManagementObservabilityVM(createSnapshot());

    expect(vm.hasData).toBe(true);
    expect(vm.period).toBe('7d');
    expect(vm.totalTokens).toBe(1_500_000);
    expect(vm.totalSessions).toBe(14);
    expect(vm.totalMessages).toBe(1_000);
    expect(vm.totalLinesOfCode).toBe(20_000);
    expect(vm.activeMemberCount).toBe(2);
    expect(vm.workspaceCount).toBe(2);
    expect(vm.subscriptionCount).toBe(2);
  });

  it('sorts member rows by token usage and resolves workspace and subscription names', () => {
    const vm = new TeamManagementObservabilityVM(createSnapshot());

    expect(vm.memberRows[0]).toMatchObject({
      id: 'member-1',
      workspaceNames: ['Platform'],
      subscriptionNames: ['Claude Pro', 'Codex Plus'],
      messageCount: 700,
      linesOfCode: 12_000,
      sharePercent: 66.7,
    });
    expect(vm.memberRows[1]?.id).toBe('member-2');
  });

  it('groups agent model usage across members and workspaces', () => {
    const vm = new TeamManagementObservabilityVM(createSnapshot());

    expect(vm.agentModelRows[0]).toMatchObject({
      key: 'Codex:gpt-5.4',
      tokenCount: 1_200_000,
      sessionCount: 10,
      memberCount: 2,
      workspaceCount: 2,
      sharePercent: 80,
    });
  });

  it('sorts recordings newest first and resolves member and workspace names', () => {
    const vm = new TeamManagementObservabilityVM(createSnapshot());

    expect(vm.recordingRows[0]).toMatchObject({
      id: 'recording-newer',
      memberName: 'Ada Lovelace',
      memberId: 'member-1',
      workspaceName: 'Platform',
    });
  });

  it('builds recording folder rows by member', () => {
    const vm = new TeamManagementObservabilityVM(createSnapshot());

    expect(vm.recordingFolderRows[0]).toMatchObject({
      memberId: 'member-1',
      memberName: 'Ada Lovelace',
      recordingCount: 1,
      totalTokens: 900_000,
      latestStartedAt: '2026-04-21T07:00:00Z',
    });
  });

  it('filters recordings for one member', () => {
    const vm = new TeamManagementObservabilityVM(createSnapshot());

    expect(vm.recordingsForMember('member-2').map(recording => recording.id)).toEqual([
      'recording-older',
    ]);
  });
});
