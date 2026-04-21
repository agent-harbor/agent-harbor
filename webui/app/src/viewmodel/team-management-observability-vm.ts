/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

export type TeamUsagePeriod = '24h' | '7d' | '30d' | '90d';

export type TeamMemberRole = 'admin' | 'developer' | 'viewer';

export type SubscriptionStatus = 'active' | 'trialing' | 'past_due' | 'cancelled';

export interface TeamSubscriptionUsage {
  id: string;
  provider: string;
  planName: string;
  status: SubscriptionStatus;
  tokenLimit: number | null;
  tokensConsumed: number;
  renewsAt: string | null;
}

export interface TeamWorkspaceUsage {
  id: string;
  name: string;
  repositoryCount: number;
  activeSessionCount: number;
  tokenCount: number;
  memberCount: number;
}

export interface TeamMemberUsage {
  id: string;
  name: string;
  email: string;
  role: TeamMemberRole;
  workspaceIds: string[];
  subscriptionIds: string[];
  tokenCount: number;
  messageCount: number;
  linesOfCode: number;
  sessionCount: number;
  lastActiveAt: string | null;
}

export interface AgentModelUsage {
  agentName: string;
  modelName: string;
  tokenCount: number;
  sessionCount: number;
  memberId: string;
  workspaceId: string;
}

export interface TeamConversationRecording {
  id: string;
  memberId: string;
  workspaceId: string;
  title: string;
  agentName: string;
  modelName: string;
  tokenCount: number;
  startedAt: string;
  durationSeconds: number;
  s3Uri: string;
}

export interface TeamObservabilitySnapshot {
  generatedAt: string;
  period: TeamUsagePeriod;
  workspaces: TeamWorkspaceUsage[];
  members: TeamMemberUsage[];
  subscriptions: TeamSubscriptionUsage[];
  usageByAgentModel: AgentModelUsage[];
  recordings: TeamConversationRecording[];
}

export interface TeamMemberUsageRow {
  id: string;
  name: string;
  email: string;
  role: TeamMemberRole;
  workspaceNames: string[];
  subscriptionNames: string[];
  tokenCount: number;
  messageCount: number;
  linesOfCode: number;
  sessionCount: number;
  sharePercent: number;
  lastActiveAt: string | null;
}

export interface AgentModelUsageRow {
  key: string;
  agentName: string;
  modelName: string;
  tokenCount: number;
  sessionCount: number;
  memberCount: number;
  workspaceCount: number;
  sharePercent: number;
}

export interface TeamRecordingRow {
  id: string;
  memberName: string;
  memberId: string;
  workspaceName: string;
  title: string;
  agentName: string;
  modelName: string;
  tokenCount: number;
  startedAt: string;
  durationSeconds: number;
  s3Uri: string;
}

export interface TeamRecordingFolderRow {
  memberId: string;
  memberName: string;
  recordingCount: number;
  totalTokens: number;
  latestStartedAt: string | null;
}

export function formatCompactNumber(value: number): string {
  return new Intl.NumberFormat('en-US', {
    notation: 'compact',
    maximumFractionDigits: 1,
  }).format(value);
}

export function calculateSharePercent(value: number, total: number): number {
  if (total <= 0) return 0;
  return Math.round((value / total) * 1000) / 10;
}

export function getSubscriptionUsagePercent(subscription: TeamSubscriptionUsage): number | null {
  if (subscription.tokenLimit === null || subscription.tokenLimit <= 0) return null;
  return Math.min(100, calculateSharePercent(subscription.tokensConsumed, subscription.tokenLimit));
}

export function getTotalTokens(usages: Array<{ tokenCount: number }>): number {
  return usages.reduce((total, usage) => total + usage.tokenCount, 0);
}

export class TeamManagementObservabilityVM {
  private readonly snapshot: TeamObservabilitySnapshot | null;

  constructor(snapshot: TeamObservabilitySnapshot | null) {
    this.snapshot = snapshot;
  }

  get hasData(): boolean {
    return this.snapshot !== null;
  }

  get period(): TeamUsagePeriod {
    return this.snapshot?.period ?? '7d';
  }

  get totalTokens(): number {
    if (!this.snapshot) return 0;
    return getTotalTokens(this.snapshot.usageByAgentModel);
  }

  get totalSessions(): number {
    if (!this.snapshot) return 0;
    return this.snapshot.members.reduce((total, member) => total + member.sessionCount, 0);
  }

  get totalMessages(): number {
    if (!this.snapshot) return 0;
    return this.snapshot.members.reduce((total, member) => total + member.messageCount, 0);
  }

  get totalLinesOfCode(): number {
    if (!this.snapshot) return 0;
    return this.snapshot.members.reduce((total, member) => total + member.linesOfCode, 0);
  }

  get activeMemberCount(): number {
    if (!this.snapshot) return 0;
    return this.snapshot.members.filter(member => member.sessionCount > 0 || member.tokenCount > 0)
      .length;
  }

  get workspaceCount(): number {
    return this.snapshot?.workspaces.length ?? 0;
  }

  get subscriptionCount(): number {
    return this.snapshot?.subscriptions.length ?? 0;
  }

  get memberRows(): TeamMemberUsageRow[] {
    if (!this.snapshot) return [];
    const totalTokens = this.totalTokens;
    const workspaceNames = new Map(
      this.snapshot.workspaces.map(workspace => [workspace.id, workspace.name]),
    );
    const subscriptionNames = new Map(
      this.snapshot.subscriptions.map(subscription => [
        subscription.id,
        `${subscription.provider} ${subscription.planName}`,
      ]),
    );

    return [...this.snapshot.members]
      .sort((left, right) => right.tokenCount - left.tokenCount)
      .map(member => ({
        id: member.id,
        name: member.name,
        email: member.email,
        role: member.role,
        workspaceNames: member.workspaceIds.map(id => workspaceNames.get(id) ?? id),
        subscriptionNames: member.subscriptionIds.map(id => subscriptionNames.get(id) ?? id),
        tokenCount: member.tokenCount,
        messageCount: member.messageCount,
        linesOfCode: member.linesOfCode,
        sessionCount: member.sessionCount,
        sharePercent: calculateSharePercent(member.tokenCount, totalTokens),
        lastActiveAt: member.lastActiveAt,
      }));
  }

  get agentModelRows(): AgentModelUsageRow[] {
    if (!this.snapshot) return [];

    const grouped = new Map<
      string,
      {
        agentName: string;
        modelName: string;
        tokenCount: number;
        sessionCount: number;
        memberIds: Set<string>;
        workspaceIds: Set<string>;
      }
    >();

    for (const usage of this.snapshot.usageByAgentModel) {
      const key = `${usage.agentName}:${usage.modelName}`;
      const current = grouped.get(key) ?? {
        agentName: usage.agentName,
        modelName: usage.modelName,
        tokenCount: 0,
        sessionCount: 0,
        memberIds: new Set<string>(),
        workspaceIds: new Set<string>(),
      };

      current.tokenCount += usage.tokenCount;
      current.sessionCount += usage.sessionCount;
      current.memberIds.add(usage.memberId);
      current.workspaceIds.add(usage.workspaceId);
      grouped.set(key, current);
    }

    return [...grouped.entries()]
      .map(([key, row]) => ({
        key,
        agentName: row.agentName,
        modelName: row.modelName,
        tokenCount: row.tokenCount,
        sessionCount: row.sessionCount,
        memberCount: row.memberIds.size,
        workspaceCount: row.workspaceIds.size,
        sharePercent: calculateSharePercent(row.tokenCount, this.totalTokens),
      }))
      .sort((left, right) => right.tokenCount - left.tokenCount);
  }

  get recordingRows(): TeamRecordingRow[] {
    if (!this.snapshot) return [];
    const memberNames = new Map(this.snapshot.members.map(member => [member.id, member.name]));
    const workspaceNames = new Map(
      this.snapshot.workspaces.map(workspace => [workspace.id, workspace.name]),
    );

    return [...this.snapshot.recordings]
      .sort((left, right) => Date.parse(right.startedAt) - Date.parse(left.startedAt))
      .map(recording => ({
        id: recording.id,
        memberName: memberNames.get(recording.memberId) ?? recording.memberId,
        memberId: recording.memberId,
        workspaceName: workspaceNames.get(recording.workspaceId) ?? recording.workspaceId,
        title: recording.title,
        agentName: recording.agentName,
        modelName: recording.modelName,
        tokenCount: recording.tokenCount,
        startedAt: recording.startedAt,
        durationSeconds: recording.durationSeconds,
        s3Uri: recording.s3Uri,
      }));
  }

  get recordingFolderRows(): TeamRecordingFolderRow[] {
    if (!this.snapshot) return [];

    return this.snapshot.members
      .map(member => {
        const recordings = this.snapshot!.recordings.filter(
          recording => recording.memberId === member.id,
        );
        const latestStartedAt =
          recordings.length === 0
            ? null
            : (recordings
                .map(recording => recording.startedAt)
                .sort((left, right) => Date.parse(right) - Date.parse(left))[0] ?? null);

        return {
          memberId: member.id,
          memberName: member.name,
          recordingCount: recordings.length,
          totalTokens: recordings.reduce((total, recording) => total + recording.tokenCount, 0),
          latestStartedAt,
        };
      })
      .sort((left, right) => right.recordingCount - left.recordingCount);
  }

  get subscriptionUsageRows() {
    if (!this.snapshot) return [];
    return this.snapshot.subscriptions.map(subscription => ({
      ...subscription,
      usagePercent: getSubscriptionUsagePercent(subscription),
    }));
  }

  recordingsForMember(memberId: string): TeamRecordingRow[] {
    if (!this.snapshot) return [];
    const memberRecordingIds = new Set(
      this.snapshot.recordings
        .filter(recording => recording.memberId === memberId)
        .map(recording => recording.id),
    );
    return this.recordingRows.filter(recording => memberRecordingIds.has(recording.id));
  }
}
