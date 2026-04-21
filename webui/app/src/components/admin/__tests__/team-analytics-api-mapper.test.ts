/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  teamAnalyticsResponseToSnapshot,
  teamRecordingsResponseToSnapshot,
} from '../team-analytics-api-mapper';
import type { TeamAnalyticsResponse, TeamRecordingsResponse } from '~/services/admin/types';

describe('teamAnalyticsResponseToSnapshot', () => {
  it('maps snake_case admin analytics responses into the ViewModel snapshot shape', () => {
    const response: TeamAnalyticsResponse = {
      generated_at: '2026-04-21T08:20:00Z',
      period: '7d',
      workspaces: [
        {
          id: 'workspace-1',
          name: 'Platform',
          repository_count: 2,
          active_session_count: 1,
          token_count: 1000,
          member_count: 1,
        },
      ],
      members: [
        {
          id: 'member-1',
          name: 'Ada Lovelace',
          email: 'ada@example.com',
          role: 'admin',
          workspace_ids: ['workspace-1'],
          subscription_ids: ['sub-1'],
          token_count: 1000,
          message_count: 25,
          lines_of_code: 120,
          session_count: 2,
          last_active_at: '2026-04-21T08:00:00Z',
        },
      ],
      subscriptions: [
        {
          id: 'sub-1',
          provider: 'Codex',
          plan_name: 'Pro',
          status: 'active',
          token_limit: 5000,
          tokens_consumed: 1000,
          renews_at: '2026-05-01T00:00:00Z',
        },
      ],
      usage_by_agent_model: [
        {
          agent_name: 'Codex',
          model_name: 'gpt-5.4',
          token_count: 1000,
          session_count: 2,
          member_id: 'member-1',
          workspace_id: 'workspace-1',
        },
      ],
      recordings: [
        {
          id: 'rec-1',
          member_id: 'member-1',
          workspace_id: 'workspace-1',
          title: 'Investigate latency',
          agent_name: 'Codex',
          model_name: 'gpt-5.4',
          token_count: 1000,
          started_at: '2026-04-21T07:00:00Z',
          duration_seconds: 300,
          s3_uri: 's3://recordings/rec-1',
        },
      ],
    };

    const snapshot = teamAnalyticsResponseToSnapshot(response);

    expect(snapshot.members[0]).toMatchObject({
      id: 'member-1',
      role: 'admin',
      messageCount: 25,
      linesOfCode: 120,
      subscriptionIds: ['sub-1'],
    });
    expect(snapshot.subscriptions[0]).toMatchObject({
      provider: 'Codex',
      planName: 'Pro',
      tokenLimit: 5000,
    });
    expect(snapshot.recordings[0]).toMatchObject({
      agentName: 'Codex',
      s3Uri: 's3://recordings/rec-1',
    });
  });
});

describe('teamRecordingsResponseToSnapshot', () => {
  it('maps member recording folders into a snapshot for the browser ViewModel', () => {
    const response: TeamRecordingsResponse = {
      generated_at: '2026-04-21T08:20:00Z',
      period: '7d',
      members: [
        {
          member_id: 'member-1',
          member_name: 'Ada Lovelace',
          member_email: 'ada@example.com',
          role: 'admin',
          recording_count: 1,
          total_tokens: 1000,
          latest_started_at: '2026-04-21T07:00:00Z',
          recordings: [
            {
              id: 'rec-1',
              workspace_id: 'workspace-1',
              workspace_name: 'Platform',
              title: 'Investigate latency',
              agent_name: 'Codex',
              model_name: 'gpt-5.4',
              token_count: 1000,
              started_at: '2026-04-21T07:00:00Z',
              duration_seconds: 300,
              s3_uri: 's3://recordings/rec-1',
            },
          ],
        },
      ],
    };

    const snapshot = teamRecordingsResponseToSnapshot(response);

    expect(snapshot.members[0]).toMatchObject({
      id: 'member-1',
      name: 'Ada Lovelace',
      role: 'admin',
      sessionCount: 1,
      tokenCount: 1000,
    });
    expect(snapshot.workspaces[0]).toMatchObject({
      id: 'workspace-1',
      name: 'Platform',
      activeSessionCount: 1,
      tokenCount: 1000,
    });
    expect(snapshot.recordings[0]?.s3Uri).toBe('s3://recordings/rec-1');
  });
});
