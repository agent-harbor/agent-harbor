/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Show, For, createSignal, createMemo, createEffect, onCleanup, onMount } from 'solid-js';
import { useNavigate, useParams } from '@solidjs/router';

import { useBreadcrumbs } from '../../../contexts/BreadcrumbContext';
import { useStore } from '../../../livestore/LiveStoreProvider';
import { sessionByIdQuery, type SessionRow } from '../../../livestore/schema';
import {
  mockModifiedFiles,
  getDiffContentForFile,
} from '../../../components/task-details/mock-data';
import { ModifiedFiles } from '../../../components/task-details/ModifiedFiles';
import { AgentActivity } from '../../../components/task-details/AgentActivity';
import { ChatBox } from '../../../components/task-details/ChatBox';
import { FileDiff } from '../../../components/task-details/FileDiff';

export default function TaskDetailsPage() {
  const params = useParams();
  const navigate = useNavigate();
  const { setBreadcrumbs } = useBreadcrumbs();
  const store = useStore();

  const taskId = createMemo(() => params['id']);
  const [searchQuery, setSearchQuery] = createSignal('');
  const [statusFilter, setStatusFilter] = createSignal('all');

  // Query session from LiveStore
  const task = createMemo(() => {
    const id = taskId();
    if (!id) return null;

    try {
      // Query the sessions table directly from LiveStore
      const query = sessionByIdQuery(id);
      const sessions = store.query(query);
      const session = sessions[0] as SessionRow | undefined;

      if (!session) return null;

      // Convert to display format
      return {
        id: session.id,
        status: session.status,
        prompt: session.prompt,
        repoUrl: session.repoUrl,
        repoBranch: session.repoBranch,
        agentType: session.agentType,
        agentVersion: session.agentVersion,
        createdAt: session.createdAt,
      };
    } catch (error) {
      console.error('Failed to load task details:', error);
      return null;
    }
  });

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

  const filteredModifiedFiles = createMemo(() => {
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
        <div class="flex min-h-screen items-center justify-center bg-gray-50">
          <div class="text-center">
            <h2 class="mb-2 text-xl font-semibold text-gray-900">Task not found</h2>
            <p class="mb-4 text-gray-600">The requested task could not be loaded.</p>
            <button
              onClick={() => navigate('/')}
              class="rounded bg-blue-600 px-4 py-2 text-white hover:bg-blue-700"
            >
              Back to Dashboard
            </button>
          </div>
        </div>
      }
    >
      <div class="min-h-screen bg-gray-50" data-testid="task-details">
        {/* Task header */}
        <div class="border-b border-gray-200 bg-white px-6 py-4">
          <div class="flex items-center justify-between">
            <div>
              <h1 class="text-lg font-semibold text-gray-900">Task: {taskId()}</h1>
              <p class="mt-1 text-sm text-gray-600">{task()?.prompt || 'No description'}</p>
            </div>
            <div class="flex items-center gap-4">
              <span
                class="rounded-full px-3 py-1 text-sm font-medium"
                classList={{
                  'bg-green-100 text-green-800': task()?.status === 'completed',
                  'bg-blue-100 text-blue-800': task()?.status === 'running',
                  'bg-yellow-100 text-yellow-800': task()?.status === 'queued',
                  'bg-red-100 text-red-800': task()?.status === 'failed',
                  'bg-gray-100 text-gray-800': ![
                    'completed',
                    'running',
                    'queued',
                    'failed',
                  ].includes(task()?.status || ''),
                }}
              >
                {task()?.status || 'Unknown'}
              </span>
              <button
                onClick={() => navigate('/')}
                class="rounded border border-gray-300 px-3 py-1.5 text-sm text-gray-700 hover:bg-gray-50"
              >
                ← Back
              </button>
            </div>
          </div>
        </div>

        <div class="flex h-[calc(100vh-140px)]">
          <div class="flex w-3/10 flex-col border-r border-gray-200 bg-white">
            <ModifiedFiles
              files={filteredModifiedFiles()}
              searchQuery={searchQuery()}
              onSearchChange={setSearchQuery}
              statusFilter={statusFilter()}
              onStatusFilterChange={setStatusFilter}
              onFileSelect={file => handleFileClick(file.path)}
            />
            <AgentActivity />
            <ChatBox />
          </div>
          <div class="w-7/10 bg-white">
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
