/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Task Details Page
 *
 * Displays a session's details including modified files, agent activity,
 * and file diffs. Integrates with SSE events via `useSessionDetails` for
 * live updates when a session is active, falling back to mock data when
 * the SSE connection has no file data (e.g., for completed sessions where
 * we haven't yet implemented historical event replay).
 *
 * **M0.5 Integration**: The `useSessionDetails` hook orchestrates two
 * SSE-to-ViewModel adapters:
 * - `useActivityTimeline` -> powers the AgentActivity panel
 * - `useModifiedFiles` -> powers the ModifiedFiles panel and file diffs
 *
 * **M5 Integration**: The `useTokenUsage` hook subscribes to TurnComplete
 * SSE events, accumulates token counts, and publishes snapshots to the
 * TokenUsageContext so the Footer can display context window usage.
 *
 * The SSE manager deduplicates connections, so all hooks share a single
 * EventSource per session.
 */

import {
  Show,
  For,
  createSignal,
  createMemo,
  createResource,
  createEffect,
  onCleanup,
  onMount,
} from 'solid-js';
import { useNavigate, useParams } from '@solidjs/router';

import { useBreadcrumbs } from '../../../contexts/BreadcrumbContext';
import { apiClient } from '../../../lib/api.js';
import {
  mockModifiedFiles,
  getDiffContentForFile,
} from '../../../components/task-details/mock-data';
import type { ModifiedFile } from '../../../components/task-details/file-types';
import { ModifiedFiles } from '../../../components/task-details/ModifiedFiles';
import { ActivityTimeline } from '../../../components/task-details/ActivityTimeline';
import { InstructionsCard } from '../../../components/task-details/InstructionsCard';
import { FileDiff } from '../../../components/task-details/FileDiff';
import { useSessionDetails } from '../../../hooks/useSessionDetails';
import { useTokenUsage } from '../../../hooks/useTokenUsage';
import type { StatusFilter } from '../../../viewmodel/modified-files-vm';

export default function TaskDetailsPage() {
  const params = useParams();
  const navigate = useNavigate();
  const { setBreadcrumbs } = useBreadcrumbs();

  const taskId = createMemo(() => params['id']);
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal<string>('all');

  // Fetch session metadata from the REST API
  const [taskData] = createResource(taskId, async id => {
    if (!id) return null;
    try {
      return await apiClient.getSession(id);
    } catch (error) {
      console.error('Failed to load task details:', error);
      return null;
    }
  });
  const task = () => taskData();

  // SSE-driven state: subscribes to live session events for both
  // the activity timeline and modified files panels.
  const sessionDetails = useSessionDetails(taskId, {
    autoSubscribe: true,
    onError: err => {
      console.error('[TaskDetails] SSE error:', err);
    },
    onConnectionStateChange: state => {
      console.log('[TaskDetails] SSE connection:', state);
    },
  });

  // M5: Token usage accumulation from TurnComplete SSE events.
  // Subscribes to the same session's SSE stream (deduplicated by SSE manager)
  // and publishes token snapshots to the TokenUsageContext for the Footer.
  useTokenUsage(taskId);

  // Breadcrumb management
  createEffect(() => {
    const currentTask = task();
    const currentTaskId = taskId();

    if (currentTaskId && currentTask) {
      setBreadcrumbs([
        {
          label: 'workspace',
          onClick: () => navigate('/'),
        },
        {
          label: `session-${currentTaskId}`,
        },
        {
          label: `Task ${currentTaskId}`,
        },
      ]);
    } else {
      setBreadcrumbs([]);
    }
  });

  onCleanup(() => {
    setBreadcrumbs([]);
  });

  // Synchronize the search query and status filter with the ModifiedFilesVM.
  // The VM handles filtering/sorting internally, so we push filter state
  // into the VM and then read the filtered results back.
  createEffect(() => {
    const vm = sessionDetails.modifiedFiles();
    vm.setFilterQuery(searchQuery());

    const status = statusFilter();
    // The VM uses a StatusFilter union type; 'all' is a valid value
    vm.setStatusFilter(status as StatusFilter);
  });

  /**
   * Whether the SSE-driven ModifiedFilesVM has any files.
   *
   * When the SSE connection is active and file_edit events have been
   * received, this will be true. For completed sessions or when no
   * file edits have arrived yet, this will be false and we fall back
   * to mock data.
   */
  const hasLiveFiles = createMemo(() => {
    // Access the update trigger to establish a reactive dependency
    // so this memo re-evaluates when SSE events arrive
    sessionDetails.filesUpdateTrigger();
    return sessionDetails.modifiedFiles().hasFiles;
  });

  /**
   * The list of modified files to display, drawn from either live SSE
   * data or mock data.
   *
   * When live SSE data is available (at least one file_edit event has
   * been received), uses the VM's filtered and sorted results. Otherwise,
   * applies the search query and status filter manually to mock data.
   */
  const filteredModifiedFiles = createMemo((): ModifiedFile[] => {
    if (hasLiveFiles()) {
      // Use SSE-driven VM data (already filtered and sorted by the VM)
      sessionDetails.filesUpdateTrigger(); // reactive dependency
      return sessionDetails.modifiedFiles().filteredFiles;
    }

    // Fallback: use mock data with manual filtering
    const query = searchQuery().toLowerCase();
    const status = statusFilter();

    return mockModifiedFiles.filter(file => {
      const matchesSearch = query === '' || file.path.toLowerCase().includes(query);
      const matchesStatus = status === 'all' || file.status === status;
      return matchesSearch && matchesStatus;
    });
  });

  const handleFileClick = (filePath: string) => {
    const anchorId = filePath.replace(/[^a-zA-Z0-9]/g, '-').toLowerCase();
    const element = document.getElementById(anchorId);

    if (element) {
      element.scrollIntoView({ behavior: 'smooth', block: 'start' });
    }
  };

  const handleNavigateToFile = (direction: 'prev' | 'next', currentIndex: number) => {
    const files = filteredModifiedFiles();
    const targetIndex = direction === 'prev' ? currentIndex - 1 : currentIndex + 1;

    if (targetIndex >= 0 && targetIndex < files.length) {
      const targetFile = files[targetIndex];
      if (targetFile) {
        handleFileClick(targetFile.path);
      }
    }
  };

  onMount(() => {
    if (typeof window === 'undefined') return;

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape') {
        event.preventDefault();
        navigate('/');
      }
    };

    window.addEventListener('keydown', handleKeyDown);
    onCleanup(() => window.removeEventListener('keydown', handleKeyDown));
  });

  return (
    <Show
      when={task()}
      fallback={
        <div class="flex min-h-screen items-center justify-center bg-surface-page">
          <div class="text-center">
            <h2 class="mb-2 text-xl font-semibold text-heading">Task not found</h2>
            <p class="text-secondary">The requested task could not be loaded.</p>
          </div>
        </div>
      }
    >
      <div class="min-h-screen bg-surface-page" data-testid="task-details">
        <div class="flex h-[calc(100vh-80px)]">
          <div class="flex w-3/10 flex-col border-r border-default bg-surface-card">
            <ModifiedFiles
              files={filteredModifiedFiles()}
              searchQuery={searchQuery()}
              onSearchChange={setSearchQuery}
              statusFilter={statusFilter()}
              onStatusFilterChange={setStatusFilter}
              onFileSelect={file => handleFileClick(file.path)}
            />
            <ActivityTimeline sessionId={taskId() ?? ''} class="flex-1 min-h-0" />
            <div class="border-t border-default">
              <InstructionsCard
                onSubmit={text => {
                  console.log('[TaskDetails] Submit instructions:', text);
                  // TODO: Wire to apiClient.submitInstructions(taskId(), text)
                }}
                onStop={() => {
                  console.log('[TaskDetails] Stop requested');
                  // TODO: Wire to apiClient.stopSession(taskId())
                }}
                isProcessing={false}
              />
            </div>
          </div>
          <div class="w-7/10 bg-surface-card">
            <div class="h-full overflow-y-auto">
              <For each={filteredModifiedFiles()}>
                {(file, index) => (
                  <FileDiff
                    file={file}
                    index={index()}
                    totalFiles={filteredModifiedFiles().length}
                    onNavigate={handleNavigateToFile}
                    diffContent={getDiffContentForFile(file.path)}
                  />
                )}
              </For>
            </div>
          </div>
        </div>
      </div>
    </Show>
  );
}
