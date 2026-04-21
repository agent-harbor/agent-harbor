/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Admin Team Analytics Conversation Recordings Page
 *
 * Loads member folders and session recording files from
 * /admin/team-analytics/recordings.
 */

import { Title } from '@solidjs/meta';
import { useSearchParams } from '@solidjs/router';
import { Show, createMemo, createResource } from 'solid-js';
import { isServer } from 'solid-js/web';

import { ConversationRecordingsBrowser } from '~/components/admin/ConversationRecordingsBrowser';
import { teamRecordingsResponseToSnapshot } from '~/components/admin/team-analytics-api-mapper';
import { adminApiClient } from '~/services/admin/api';

export default function AdminTeamAnalyticsRecordingsPage() {
  const [searchParams] = useSearchParams();
  const memberId = searchParams['member'];
  const [response] = createResource(async () => {
    if (isServer) return undefined;
    return adminApiClient.getTeamAnalyticsRecordings('7d');
  });
  const snapshot = createMemo(() => {
    const data = response();
    return data ? teamRecordingsResponseToSnapshot(data) : null;
  });

  return (
    <>
      <Title>Conversation Recordings - Agent Harbor Admin</Title>

      <Show
        when={!response.error}
        fallback={
          <div class="rounded-lg border border-red-500/30 bg-red-900/20 p-4 text-sm text-red-400">
            Failed to load conversation recordings. Please try again later.
          </div>
        }
      >
        <Show
          when={!response.loading}
          fallback={
            <div class="flex items-center justify-center py-12">
              <div class="h-8 w-8 animate-spin rounded-full border-4 border-brand border-t-transparent" />
              <span class="ml-2 text-gray-400">Loading conversation recordings...</span>
            </div>
          }
        >
          <ConversationRecordingsBrowser
            snapshot={snapshot()}
            initialMemberId={typeof memberId === 'string' ? memberId : undefined}
          />
        </Show>
      </Show>
    </>
  );
}
