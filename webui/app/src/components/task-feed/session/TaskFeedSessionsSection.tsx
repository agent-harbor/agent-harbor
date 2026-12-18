/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, Show, createMemo } from 'solid-js';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import type { Session } from '../../../lib/api.js';
import type { SessionsResponse } from '../../../lib/server-data.js';

import { SessionCard } from './SessionCard';
import { CARD_GRID } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';
import { BLANK_DRAFT, useDrafts } from '../../../contexts/DraftContext';
import { SESSIONS_MAX_LOADED, useSession } from '../../../contexts/SessionContext';
import { useInbox } from '../../../contexts/InboxContext';
import { sortByInbox } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

interface TaskFeedSessionsSectionProps {
  /** Initial sessions for SSR rendering - bypasses context for immediate availability */
  initialSessions?: SessionsResponse | undefined;
  /**
   * Listed below the dashboard's tasks: the ids of the sessions those tasks
   * already show. Every other session is listed — the fleet's sessions the
   * local daemon lists, the direct sessions other machines registered with
   * this server, sessions started from the CLI — with no empty state of its
   * own (`specs/WebUI-PRD.md`, "Sessions beside tasks").
   */
  besideTasks?: ReadonlySet<string> | undefined;
}

export const TaskFeedSessionsSection = (props: TaskFeedSessionsSectionProps) => {
  const { drafts, createDraft } = useDrafts();
  const {
    filteredSessions: contextFilteredSessions,
    sessionsData: contextSessionsData,
    statusFilter,
    sortOrder,
    loadMoreSessions,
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
    const owned = props.besideTasks;
    const sessions = owned
      ? visibleSessions().filter(session => !owned.has(session.id))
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
          {/* The masonry card grid (CARD_GRID): as many 320 px columns as fit. */}
          <ul role="listbox" class={CARD_GRID}>
            <For each={filteredSessions()}>
              {session => (
                <li role="option">
                  <SessionCard session={session} />
                </li>
              )}
            </For>
          </ul>
        </div>
      </Show>

      {/* The newest sessions are loaded first, the rest a page at a time. Shown
          whether or not any of the loaded ones is listed here: below the
          tasks, the loaded page may be all task sessions. */}
      <Show when={(sessionsInfo().total ?? 0) > sessionsInfo().items.length}>
        <div class="mt-4 flex items-center justify-center gap-3 text-sm text-muted">
          <span role="status">
            {(() => {
              const loaded = sessionsInfo().items.length;
              const count = sessionsInfo().total ?? 0;
              return format(
                tn(
                  'Loaded the newest {$loaded} of {$count} session',
                  'Loaded the newest {$loaded} of {$count} sessions',
                  { count, loaded },
                  { comment: 'loaded: the sessions shown so far; count: every session' },
                ),
              );
            })()}
          </span>
          <Show when={sessionsInfo().items.length < SESSIONS_MAX_LOADED}>
            <button
              type="button"
              data-testid="sessions-show-more"
              class="btn btn-secondary btn-sm"
              onClick={() => loadMoreSessions()}
            >
              {format(t`Show more`)}
            </button>
          </Show>
        </div>
      </Show>

      <Show
        when={
          !props.besideTasks && sessionsInfo().items.length > 0 && filteredSessions().length === 0
        }
      >
        <div class="py-8 text-center text-sm text-muted" role="status">
          {format(t`No sessions match the selected filter.`)}
        </div>
      </Show>

      <Show when={!props.besideTasks && sessionsInfo().items.length === 0 && draftsCount() === 0}>
        {/* DASH-27: in the upper third, with the primary action (a new draft). */}
        <div class="pt-12 pb-8 text-center" role="status">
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
          <h3 class="mt-2 text-sm font-semibold text-heading">{format(t`No tasks`)}</h3>
          <p class="mt-1 text-sm text-secondary">
            {format(t`Get started by creating a new task.`)}
          </p>
          <button
            type="button"
            class="btn btn-primary mt-4"
            data-testid="dashboard-empty-new"
            onClick={() => void createDraft(BLANK_DRAFT)}
          >
            {format(t`New conversation`)}
          </button>
        </div>
      </Show>
    </>
  );
};
