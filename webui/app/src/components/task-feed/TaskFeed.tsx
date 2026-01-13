/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createEffect, onCleanup, onMount } from 'solid-js';
import { useNavigate } from '@solidjs/router';

import { useFocus } from '../../contexts/FocusContext';
import { useSession } from '../../contexts/SessionContext';
import { useDrafts } from '../../contexts/DraftContext';
import { TaskFeedHeader } from './TaskFeedHeader';
import { TaskFeedDraftsSection } from './draft/TaskFeedDraftsSection';
import { TaskFeedSessionsSection } from './session/TaskFeedSessionsSection';

type TaskFeedProps = {
  onDraftTaskCreated?: (taskId: string) => void;
  onDraftTaskRemoved?: (draftId: string) => void;
};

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
  const { drafts, registerDraftCallbacks, requestDraftsRefresh } = useDrafts();
  const { filteredSessions, statusFilter, requestSessionsRefresh, setSelectedSessionId } =
    useSession();

  onMount(() => {
    // Refresh data from LiveStore
    requestSessionsRefresh();
    requestDraftsRefresh();

    registerDraftCallbacks({
      onTaskCreated: taskId => {
        props.onDraftTaskCreated?.(taskId);
        requestSessionsRefresh();
        // Navigate to the task details page
        navigate(`/tasks/${taskId}`);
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
      aria-label="Task feed"
    >
      <TaskFeedHeader />

      <section
        class="flex-1 overflow-y-auto"
        role="region"
        tabindex="0"
        aria-activedescendant={getActiveDescendantId()}
        aria-label="Task list navigation"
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
          <TaskFeedDraftsSection />

          <TaskFeedSessionsSection />
        </div>
      </section>
    </section>
  );
};
