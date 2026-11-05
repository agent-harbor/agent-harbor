/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, Show, createMemo } from 'solid-js';
import { sessionOrigin, type Session } from '../../../lib/api.js';
import type { SessionsResponse } from '../../../lib/server-data.js';

import { SessionCard } from './SessionCard';
import { useDrafts } from '../../../contexts/DraftContext';
import { useSession } from '../../../contexts/SessionContext';
import { useInbox } from '../../../contexts/InboxContext';
import { sortByInbox } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

interface TaskFeedSessionsSectionProps {
  /** Initial sessions for SSR rendering - bypasses context for immediate availability */
  initialSessions?: SessionsResponse | undefined;
  /**
   * Show only the fleet sessions the local daemon lists (Self-Hosted-Fleet
   * M15), with no empty state: the dashboard's task view lists this
   * machine's work as tasks, and the fleet's sessions below it.
   */
  fleetOnly?: boolean;
}

export const TaskFeedSessionsSection = (props: TaskFeedSessionsSectionProps) => {
  const { drafts } = useDrafts();
  const {
    filteredSessions: contextFilteredSessions,
    sessionsData: contextSessionsData,
    statusFilter,
    sortOrder,
  } = useSession();
  const inbox = useInbox();

  const draftsCount = () => drafts().length;

  // During SSR, use initialSessions prop directly if available.
  // This avoids the reactive signal update timing issue where the context
  // memos are evaluated before setInitialSessions() is called.
  const visibleSessions = createMemo<Session[]>(() => {
    // Prefer prop sessions for SSR (they're available synchronously)
    const propSessions = props.initialSessions?.items ?? [];
    const contextSessions = contextFilteredSessions();

    // Use prop sessions if available and context is empty
    // This handles the SSR case where context hasn't been updated yet
    if (propSessions.length > 0 && contextSessions.length === 0) {
      const filter = statusFilter();
      if (!filter) {
        return propSessions;
      }
      return propSessions.filter(session => session.status === filter);
    }

    // Otherwise use context (client-side with reactive updates)
    return contextSessions;
  });
  const filteredSessions = createMemo<Session[]>(() => {
    const sessions = props.fleetOnly
      ? visibleSessions().filter(session => sessionOrigin(session) !== undefined)
      : visibleSessions();
    // "Inbox order": the waiting sessions first, in the server's order.
    return sortOrder() === 'inbox' && inbox ? sortByInbox(sessions, inbox.items()) : sessions;
  });

  const sessionsInfo = createMemo<SessionsResponse>(() => {
    const propData = props.initialSessions;
    const contextData = contextSessionsData();

    // Use prop data if available and context is empty
    if (propData && propData.items.length > 0 && (contextData.items?.length ?? 0) === 0) {
      return propData;
    }
    return contextData;
  });

  return (
    <>
      <Show when={filteredSessions().length > 0}>
        <div class={draftsCount() > 0 ? 'mt-6' : ''}>
          <ul role="listbox" class="grid grid-cols-1 lg:grid-cols-2 gap-3">
            <For each={filteredSessions()}>
              {session => (
                <li role="option">
                  <SessionCard session={session} />
                </li>
              )}
            </For>
          </ul>

          <Show when={!props.fleetOnly && (sessionsInfo().total ?? 0) > filteredSessions().length}>
            <div class="mt-4 text-center text-sm text-muted" role="status">
              Showing {filteredSessions().length} of {sessionsInfo().total ?? 0} sessions
            </div>
          </Show>
        </div>
      </Show>

      <Show
        when={
          !props.fleetOnly && sessionsInfo().items.length > 0 && filteredSessions().length === 0
        }
      >
        <div class="py-8 text-center text-sm text-muted" role="status">
          No sessions match the selected filter.
        </div>
      </Show>

      <Show when={!props.fleetOnly && sessionsInfo().items.length === 0 && draftsCount() === 0}>
        <div class="py-8 text-center" role="status">
          <svg
            class="mx-auto h-12 w-12 text-secondary"
            fill="none"
            viewBox="0 0 24 24"
            stroke="currentColor"
            aria-hidden="true"
          >
            <path
              stroke-linecap="round"
              stroke-linejoin="round"
              stroke-width="2"
              d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
            />
          </svg>
          <h3 class="mt-2 text-sm font-medium text-gray-900">No tasks</h3>
          <p class="mt-1 text-sm text-muted">Get started by creating a new task.</p>
        </div>
      </Show>
    </>
  );
};
