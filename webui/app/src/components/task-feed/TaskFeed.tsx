/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Show, createEffect, onCleanup, onMount } from 'solid-js';
import { useNavigate } from '@solidjs/router';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import type { RepositoryCatalog } from '@agent-harbor/webui-shared/state/repository-catalog';

import { useFocus } from '../../contexts/FocusContext';
import { useSession } from '../../contexts/SessionContext';
import { useDrafts } from '../../contexts/DraftContext';
import { type DraftTask } from '../../lib/api.js';
import { type SessionsResponse, type TasksResponse } from '../../lib/server-data.js';
import { FleetLaunchNotices } from './FleetLaunchNotices';
import { TaskFeedHeader } from './TaskFeedHeader';
import { TaskFeedDraftsSection } from './draft/TaskFeedDraftsSection';
import { TaskFeedSessionsSection } from './session/TaskFeedSessionsSection';
import { TaskFeedTasksSection, taskSessionIds } from './task/TaskFeedTasksSection';

type TaskFeedProps = {
  draftTasks?: DraftTask[];
  onDraftTaskCreated?: (taskId: string) => void;
  onDraftTaskRemoved?: (draftId: string) => void;
  initialSessions?: SessionsResponse;
  initialTasks?: TasksResponse;
  initialDrafts?: DraftTask[];
  availableModels?: string[];
  /**
   * Repository / branch catalog for the draft cards' selectors. Supplied by the
   * dashboard route alongside `availableModels`; see
   * `state/repository-catalog.ts`.
   */
  repositoryCatalog?: RepositoryCatalog;
};

function initialSessionsKey(data: SessionsResponse | undefined): string | undefined {
  if (!data) return undefined;
  return [
    data.total,
    ...(data.items ?? []).map(
      session => `${session.id}:${session.status}:${session.createdAt ?? ''}`,
    ),
  ].join('|');
}

function initialDraftsKey(data: DraftTask[] | undefined): string | undefined {
  if (!data) return undefined;
  return data.map(draft => `${draft.id}:${draft.updatedAt}`).join('|');
}

export const TaskFeed = (props: TaskFeedProps) => {
  const navigate = useNavigate();
  const {
    clearFocus,
    setSessionFocus,
    keyboardSelectedIndex,
    setKeyboardSelectedIndex,
    handleKeyboardNavigation,
    getActiveDescendantId,
    registerCollections,
  } = useFocus();
  const { drafts, setInitialDrafts, registerDraftCallbacks, requestDraftsRefresh } = useDrafts();
  const {
    filteredSessions,
    statusFilter,
    requestSessionsRefresh,
    setInitialSessions,
    setSelectedSessionId,
  } = useSession();

  let appliedInitialSessionsKey: string | undefined;
  const applyInitialSessions = (sessions: SessionsResponse | undefined) => {
    const nextKey = initialSessionsKey(sessions);
    if (!sessions || nextKey === appliedInitialSessionsKey) return;
    appliedInitialSessionsKey = nextKey;
    setInitialSessions(sessions);
  };

  // Initialize sessions immediately so they're available during SSR rendering.
  // This must be outside onMount because onMount only runs on the client.
  applyInitialSessions(props.initialSessions);

  let appliedInitialDraftsKey: string | undefined;
  const applyInitialDrafts = (drafts: DraftTask[] | undefined) => {
    const nextKey = initialDraftsKey(drafts);
    if (!drafts || nextKey === appliedInitialDraftsKey) return;
    appliedInitialDraftsKey = nextKey;
    setInitialDrafts(drafts);
  };

  // Drafts have the same SSR contract as sessions: route-loader values must be
  // installed while rendering, not deferred to onMount (which never runs for
  // no-JavaScript clients).
  applyInitialDrafts(props.initialDrafts ?? props.draftTasks);

  // Track prop changes to handle async data arrival during hydration
  createEffect(() => {
    applyInitialSessions(props.initialSessions);
    applyInitialDrafts(props.initialDrafts ?? props.draftTasks);
  });

  // ARIA live region announcement text for screen readers
  // Announces when user navigates between drafts and sessions using keyboard
  const announcementText = () => {
    const idx = keyboardSelectedIndex();
    const draftList = drafts();
    if (idx >= 0 && idx < draftList.length) {
      const prompt = draftList[idx]?.prompt;
      // The draft's prompt is the person's own text: shown as written.
      return prompt
        ? format(t({ comment: 'prompt: the draft task prompt' })`Selected draft: ${prompt}`)
        : format(t`Selected draft: New task`);
    }
    if (idx >= draftList.length) {
      const sessionIndex = idx - draftList.length;
      const session = filteredSessions()[sessionIndex];
      if (session) {
        const prompt = session.prompt;
        return format(t({ comment: 'prompt: the task prompt' })`Selected task: ${prompt}`);
      }
    }
    return '';
  };

  onMount(() => {
    // Note: setInitialSessions is called immediately above (outside onMount)
    // to ensure sessions are available during SSR rendering.
    requestSessionsRefresh();
    requestDraftsRefresh();

    registerDraftCallbacks({
      onTaskCreated: taskId => {
        props.onDraftTaskCreated?.(taskId);
        requestSessionsRefresh();
      },
      onDraftRemoved: draftId => {
        props.onDraftTaskRemoved?.(draftId);
      },
    });

    onCleanup(() => {
      registerDraftCallbacks({});
    });
  });

  createEffect(() => {
    statusFilter();
    setKeyboardSelectedIndex(-1);
    setSelectedSessionId(undefined);
    clearFocus();
  });

  createEffect(() => {
    registerCollections({
      drafts,
      sessions: filteredSessions,
      onDraftFocus: () => {
        setSelectedSessionId(undefined);
      },
      onSessionFocus: sessionId => {
        setSelectedSessionId(sessionId);
      },
    });
    onCleanup(() => {
      registerCollections({ drafts: () => [], sessions: () => [] });
    });
  });

  return (
    <section
      data-testid="task-feed"
      class="flex h-full flex-col"
      role="region"
      aria-label={format(t`Task feed`)}
    >
      {/* ARIA live region for screen reader announcements of keyboard navigation */}
      <div
        role="status"
        aria-live="polite"
        aria-atomic="true"
        class="sr-only"
        data-testid="keyboard-navigation-announcement"
      >
        {announcementText()}
      </div>

      <section
        class="flex-1 overflow-y-auto"
        role="region"
        tabindex="0"
        aria-activedescendant={getActiveDescendantId()}
        aria-label={format(t`Task list navigation`)}
        // FocusContext finds the region by this, not by its localized label.
        data-task-list-navigation
        onKeyDown={event => {
          handleKeyboardNavigation(event);
          if (event.key === 'Enter') {
            const idx = keyboardSelectedIndex();
            const draftList = drafts();
            if (idx >= draftList.length) {
              const sessionIndex = idx - draftList.length;
              const session = filteredSessions()[sessionIndex];
              if (session) {
                setSessionFocus(session.id);
                setSelectedSessionId(session.id);
                navigate(`/tasks/${session.id}`);
              }
            }
          }
        }}
      >
        <div class="p-4">
          <FleetLaunchNotices />
          <TaskFeedDraftsSection
            availableModels={props.availableModels ?? []}
            {...(props.repositoryCatalog ? { repositoryCatalog: props.repositoryCatalog } : {})}
          />

          {/* The filters sit between the drafts and the sessions they filter, as in
              the reviewed design (the Pages/Dashboard story). */}
          <TaskFeedHeader
            {...(props.initialSessions ? { initialSessions: props.initialSessions } : {})}
          />

          <Show
            when={(props.initialTasks?.tasks.length ?? 0) > 0}
            fallback={<TaskFeedSessionsSection initialSessions={props.initialSessions} />}
          >
            <TaskFeedTasksSection tasks={props.initialTasks!.tasks} />
            <TaskFeedSessionsSection
              initialSessions={props.initialSessions}
              besideTasks={taskSessionIds(props.initialTasks!.tasks)}
            />
          </Show>
        </div>
      </section>
    </section>
  );
};
