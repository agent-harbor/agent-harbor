/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * ConversationRecordingsBrowser renders session recordings as member folders.
 * Selecting a folder shows the S3-backed session recording files for that team
 * member. This stays view-only until the recording index endpoint exists.
 */

import { For, Show, createMemo, createSignal } from 'solid-js';
import { A } from '@solidjs/router';

import {
  TeamManagementObservabilityVM,
  formatCompactNumber,
  type TeamObservabilitySnapshot,
} from '~/viewmodel/team-management-observability-vm';

export interface ConversationRecordingsBrowserProps {
  snapshot: TeamObservabilitySnapshot | null;
  initialMemberId?: string | undefined;
  onOpenRecording?: (s3Uri: string) => void;
}

function formatDateTime(isoString: string | null): string {
  if (!isoString) return 'No recordings';
  try {
    return new Date(isoString).toLocaleString('en-US', {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
    });
  } catch {
    return isoString;
  }
}

function formatDuration(seconds: number): string {
  const minutes = Math.floor(seconds / 60);
  const remainingSeconds = seconds % 60;
  if (minutes < 60) return `${minutes}m ${remainingSeconds}s`;
  const hours = Math.floor(minutes / 60);
  return `${hours}h ${minutes % 60}m`;
}

function getRecordingFileName(s3Uri: string, id: string): string {
  const pathParts = s3Uri.split('/').filter(Boolean);
  const lastPart = pathParts[pathParts.length - 1];
  return lastPart ? `${lastPart}.session-recording.jsonl` : `${id}.session-recording.jsonl`;
}

export function ConversationRecordingsBrowser(props: ConversationRecordingsBrowserProps) {
  const vm = createMemo(() => new TeamManagementObservabilityVM(props.snapshot));
  const firstFolderId = () => vm().recordingFolderRows[0]?.memberId ?? '';
  const [selectedMemberId, setSelectedMemberId] = createSignal(
    props.initialMemberId ?? firstFolderId(),
  );

  const selectedFolder = createMemo(
    () =>
      vm().recordingFolderRows.find(folder => folder.memberId === selectedMemberId()) ??
      vm().recordingFolderRows[0] ??
      null,
  );

  const selectedRecordings = createMemo(() => {
    const folder = selectedFolder();
    if (!folder) return [];
    return vm().recordingsForMember(folder.memberId);
  });

  function openRecording(s3Uri: string) {
    if (props.onOpenRecording) {
      props.onOpenRecording(s3Uri);
      return;
    }

    if (typeof window !== 'undefined') {
      window.open(s3Uri, '_blank', 'noopener,noreferrer');
    }
  }

  return (
    <div class="space-y-6">
      <div class="flex flex-col gap-3 sm:flex-row sm:items-end sm:justify-between">
        <div>
          <A href="/admin/team-analytics" class="text-sm font-medium text-brand hover:underline">
            Team Analytics
          </A>
          <h1 class="mt-1 text-2xl font-bold text-white">Conversation Recordings</h1>
          <p class="mt-2 max-w-3xl text-sm text-gray-400">
            Browse recording folders by team member and open individual session recording files from
            their S3 locations.
          </p>
        </div>
      </div>

      <Show
        when={vm().hasData}
        fallback={
          <div class="rounded-lg border border-gray-800 bg-[#0d1117] p-8 text-center">
            <h2 class="text-lg font-semibold text-white">No recording index available</h2>
            <p class="mt-2 text-sm text-gray-400">
              The conversation recording endpoint placeholder has not returned a snapshot yet.
            </p>
          </div>
        }
      >
        <div class="grid min-h-[560px] grid-cols-1 overflow-hidden rounded-lg border border-gray-800 bg-[#0d1117] lg:grid-cols-[320px_minmax(0,1fr)]">
          <aside class="border-b border-gray-800 bg-gray-900/60 lg:border-b-0 lg:border-r">
            <div class="border-b border-gray-800 px-4 py-3">
              <h2 class="text-sm font-semibold text-white">Member folders</h2>
              <p class="mt-1 text-xs text-gray-500">
                {vm().recordingFolderRows.length} folders indexed
              </p>
            </div>
            <div class="max-h-[520px] overflow-y-auto p-3">
              <For each={vm().recordingFolderRows}>
                {folder => (
                  <button
                    type="button"
                    onClick={() => setSelectedMemberId(folder.memberId)}
                    class={`mb-2 flex w-full items-start gap-3 rounded-lg border px-3 py-3 text-left cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand ${
                      selectedFolder()?.memberId === folder.memberId
                        ? 'border-brand/60 bg-brand/10'
                        : 'border-gray-800 bg-[#0d1117] hover:border-gray-700'
                    }`}
                  >
                    <div class="flex h-9 w-9 flex-shrink-0 items-center justify-center rounded-lg bg-brand/15 text-brand">
                      <svg class="h-5 w-5" fill="none" stroke="currentColor" viewBox="0 0 24 24">
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2V7z"
                        />
                      </svg>
                    </div>
                    <div class="min-w-0">
                      <div class="truncate text-sm font-medium text-white">{folder.memberName}</div>
                      <div class="mt-1 text-xs text-gray-500">
                        {folder.recordingCount} files, {formatCompactNumber(folder.totalTokens)}{' '}
                        tokens
                      </div>
                    </div>
                  </button>
                )}
              </For>
            </div>
          </aside>

          <section>
            <div class="border-b border-gray-800 px-4 py-3">
              <h2 class="text-sm font-semibold text-white">
                {selectedFolder()?.memberName ?? 'No member selected'}
              </h2>
              <p class="mt-1 text-xs text-gray-500">
                Latest recording {formatDateTime(selectedFolder()?.latestStartedAt ?? null)}
              </p>
            </div>

            <div class="divide-y divide-gray-800">
              <Show
                when={selectedRecordings().length > 0}
                fallback={
                  <div class="px-4 py-10 text-center text-sm text-gray-500">
                    This member folder has no session recording files.
                  </div>
                }
              >
                <For each={selectedRecordings()}>
                  {recording => (
                    <div class="grid gap-4 px-4 py-4 xl:grid-cols-[minmax(0,1fr)_auto] xl:items-center">
                      <div class="min-w-0">
                        <div class="flex flex-wrap items-center gap-2">
                          <span class="font-mono text-sm text-white">
                            {getRecordingFileName(recording.s3Uri, recording.id)}
                          </span>
                          <span class="rounded-md bg-gray-800 px-2 py-1 text-xs text-gray-300">
                            {recording.workspaceName}
                          </span>
                        </div>
                        <div class="mt-2 text-sm text-gray-300">{recording.title}</div>
                        <div class="mt-2 flex flex-wrap gap-x-4 gap-y-1 text-xs text-gray-500">
                          <span>
                            {recording.agentName} / {recording.modelName}
                          </span>
                          <span>{formatCompactNumber(recording.tokenCount)} tokens</span>
                          <span>{formatDuration(recording.durationSeconds)}</span>
                          <span>{formatDateTime(recording.startedAt)}</span>
                        </div>
                        <code class="mt-2 block break-all rounded bg-gray-900 px-2 py-1 font-mono text-xs text-gray-400">
                          {recording.s3Uri}
                        </code>
                      </div>
                      <button
                        type="button"
                        onClick={() => openRecording(recording.s3Uri)}
                        class="inline-flex items-center justify-center rounded-lg border border-gray-700 bg-gray-900 px-3 py-2 text-sm font-medium text-gray-200 cursor-pointer hover:border-brand/50 hover:text-brand focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-brand"
                      >
                        Open S3
                      </button>
                    </div>
                  )}
                </For>
              </Show>
            </div>
          </section>
        </div>
      </Show>
    </div>
  );
}
