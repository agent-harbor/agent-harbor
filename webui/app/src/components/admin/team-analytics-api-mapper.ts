/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type {
  TeamAnalyticsConversationRecording,
  TeamAnalyticsResponse,
  TeamRecordingsResponse,
} from '~/services/admin/types';
import type {
  TeamConversationRecording,
  TeamObservabilitySnapshot,
  TeamWorkspaceUsage,
} from '~/viewmodel/team-management-observability-vm';

function mapRecording(recording: TeamAnalyticsConversationRecording): TeamConversationRecording {
  return {
    id: recording.id,
    memberId: recording.member_id,
    workspaceId: recording.workspace_id,
    title: recording.title,
    agentName: recording.agent_name,
    modelName: recording.model_name,
    tokenCount: recording.token_count,
    startedAt: recording.started_at,
    durationSeconds: recording.duration_seconds,
    s3Uri: recording.s3_uri,
  };
}

export function teamAnalyticsResponseToSnapshot(
  response: TeamAnalyticsResponse,
): TeamObservabilitySnapshot {
  return {
    generatedAt: response.generated_at,
    period: response.period,
    workspaces: response.workspaces.map(workspace => ({
      id: workspace.id,
      name: workspace.name,
      repositoryCount: workspace.repository_count,
      activeSessionCount: workspace.active_session_count,
      tokenCount: workspace.token_count,
      memberCount: workspace.member_count,
    })),
    members: response.members.map(member => ({
      id: member.id,
      name: member.name,
      email: member.email,
      role: member.role,
      workspaceIds: member.workspace_ids,
      subscriptionIds: member.subscription_ids,
      tokenCount: member.token_count,
      messageCount: member.message_count,
      linesOfCode: member.lines_of_code,
      sessionCount: member.session_count,
      lastActiveAt: member.last_active_at ?? null,
    })),
    subscriptions: response.subscriptions.map(subscription => ({
      id: subscription.id,
      provider: subscription.provider,
      planName: subscription.plan_name,
      status: subscription.status,
      tokenLimit: subscription.token_limit ?? null,
      tokensConsumed: subscription.tokens_consumed,
      renewsAt: subscription.renews_at ?? null,
    })),
    usageByAgentModel: response.usage_by_agent_model.map(usage => ({
      agentName: usage.agent_name,
      modelName: usage.model_name,
      tokenCount: usage.token_count,
      sessionCount: usage.session_count,
      memberId: usage.member_id,
      workspaceId: usage.workspace_id,
    })),
    recordings: response.recordings.map(mapRecording),
  };
}

export function teamRecordingsResponseToSnapshot(
  response: TeamRecordingsResponse,
): TeamObservabilitySnapshot {
  const workspaces = new Map<string, TeamWorkspaceUsage>();
  const recordings: TeamConversationRecording[] = [];

  for (const folder of response.members) {
    for (const recording of folder.recordings) {
      recordings.push({
        id: recording.id,
        memberId: folder.member_id,
        workspaceId: recording.workspace_id,
        title: recording.title,
        agentName: recording.agent_name,
        modelName: recording.model_name,
        tokenCount: recording.token_count,
        startedAt: recording.started_at,
        durationSeconds: recording.duration_seconds,
        s3Uri: recording.s3_uri,
      });

      const current = workspaces.get(recording.workspace_id);
      workspaces.set(recording.workspace_id, {
        id: recording.workspace_id,
        name: recording.workspace_name,
        repositoryCount: current?.repositoryCount ?? 0,
        activeSessionCount: (current?.activeSessionCount ?? 0) + 1,
        tokenCount: (current?.tokenCount ?? 0) + recording.token_count,
        memberCount: current?.memberCount ?? 1,
      });
    }
  }

  return {
    generatedAt: response.generated_at,
    period: response.period,
    workspaces: [...workspaces.values()],
    members: response.members.map(folder => ({
      id: folder.member_id,
      name: folder.member_name,
      email: folder.member_email,
      role: folder.role,
      workspaceIds: [...new Set(folder.recordings.map(recording => recording.workspace_id))],
      subscriptionIds: [],
      tokenCount: folder.total_tokens,
      messageCount: 0,
      linesOfCode: 0,
      sessionCount: folder.recording_count,
      lastActiveAt: folder.latest_started_at ?? null,
    })),
    subscriptions: [],
    usageByAgentModel: [],
    recordings,
  };
}
