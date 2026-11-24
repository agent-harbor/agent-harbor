/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Present } from '../common/Present';
import {
  LINES_ADDED_CLASS,
  LINES_REMOVED_CLASS,
  getStatusBadge,
  type ModifiedFile,
} from './file-types.js';
import { DiffViewer } from './DiffViewer.js';
import { For, Show, onCleanup, onMount } from 'solid-js';

export type FilePreviewState = {
  loading: boolean;
  error?: string;
  metadata?: {
    binary: boolean;
    contentType?: string;
    sizeBytes?: number;
    snapshotId?: string;
  };
  text?: string;
  bytesLoaded?: number;
  contentRange?: string;
};

type FileDiffProps = {
  file: ModifiedFile;
  index: number;
  totalFiles: number;
  onNavigate: (direction: 'prev' | 'next', currentIndex: number) => void;
  onLoadFullFile?: (file: ModifiedFile) => void;
  onLoadDiff?: ((file: ModifiedFile) => void) | undefined;
  diffContent: string;
  diffState?:
    | {
        loading?: boolean | undefined;
        error?: string | undefined;
      }
    | undefined;
  preview?: FilePreviewState;
};

export const FileDiff = (props: FileDiffProps) => {
  let root: HTMLDivElement | undefined;
  let requestedDiffPath: string | undefined;
  const file = () => props.file;
  const anchorId = () => {
    const currentFile = file();
    return currentFile.path.replace(/[^a-zA-Z0-9]/g, '-').toLowerCase();
  };
  const badge = () => getStatusBadge(file().status);
  const handleLoadFullFile = () => props.onLoadFullFile?.(file());
  const requestDiff = (force = false) => {
    const currentFile = file();
    if (!props.onLoadDiff) return;
    if (!force) {
      if (props.diffContent) return;
      if (props.diffState?.loading) return;
      if (requestedDiffPath === currentFile.path) return;
    }
    requestedDiffPath = currentFile.path;
    props.onLoadDiff(currentFile);
  };
  const preview = () => props.preview;

  onMount(() => {
    if (!root || !props.onLoadDiff || typeof IntersectionObserver === 'undefined') return;
    const observer = new IntersectionObserver(
      entries => {
        if (!entries.some(entry => entry.isIntersecting)) return;
        requestDiff();
      },
      { rootMargin: '480px 0px' },
    );
    observer.observe(root);
    onCleanup(() => observer.disconnect());
  });

  return (
    <div
      ref={root}
      id={anchorId()}
      class={`
        border-b border-bdr
        last:border-b-0
      `}
    >
      {/* RSB-31/37: the status chip, the path (breaking at "/") and the line
          counts on one line (the path wraps, never the counts); the actions
          (Previous / Next as 24 px icon buttons) wrap under the path when the
          panel is narrow, never over it. */}
      <div class="sticky top-0 z-10 border-b border-bdr-subtle bg-surface-card px-3 py-2">
        <div class="flex flex-wrap items-center gap-x-3 gap-y-1.5" data-testid="file-diff-header">
          <div class="flex min-w-0 flex-[1_1_14rem] items-start gap-x-2">
            <span class={`chip flex-none ${badge().chip}`} data-testid="file-diff-status">
              {badge().label}
            </span>
            <h3
              class="min-w-0 flex-1 break-words font-mono text-[13px] font-semibold leading-snug text-heading"
              data-testid="file-diff-path"
              title={file().path}
            >
              <For each={file().path.split('/')}>
                {(segment, index) => (
                  <>
                    <Show when={index() > 0}>
                      /<wbr />
                    </Show>
                    {segment}
                  </>
                )}
              </For>
            </h3>
            <span class="flex-none whitespace-nowrap font-mono text-[11px] leading-[1.375rem] text-secondary">
              {file().binary ? (
                <span>binary</span>
              ) : (
                <>
                  <span class={LINES_ADDED_CLASS}>+{file().linesAdded}</span>{' '}
                  <span class={LINES_REMOVED_CLASS}>−{file().linesRemoved}</span>
                </>
              )}
            </span>
          </div>
          <div class="ml-auto flex flex-none items-center gap-1" data-testid="file-diff-actions">
            <Show when={props.onLoadFullFile}>
              <button
                type="button"
                class="btn btn-ghost btn-sm whitespace-nowrap"
                disabled={preview()?.loading}
                onClick={handleLoadFullFile}
                data-testid={`load-full-file-${anchorId()}`}
              >
                {preview()?.loading ? 'Loading…' : 'Load Full File'}
              </button>
            </Show>
            <button
              type="button"
              class="btn btn-ghost btn-sm w-6 px-0"
              aria-label="Previous file"
              disabled={props.index === 0}
              onClick={() => props.onNavigate('prev', props.index)}
              title="Previous file"
            >
              <svg
                class="h-3.5 w-3.5"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M5 15l7-7 7 7"
                />
              </svg>
            </button>
            <button
              type="button"
              class="btn btn-ghost btn-sm w-6 px-0"
              aria-label="Next file"
              disabled={props.index === props.totalFiles - 1}
              onClick={() => props.onNavigate('next', props.index)}
              title="Next file"
            >
              <svg
                class="h-3.5 w-3.5"
                fill="none"
                stroke="currentColor"
                viewBox="0 0 24 24"
                aria-hidden="true"
              >
                <path
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  stroke-width="2"
                  d="M19 9l-7 7-7-7"
                />
              </svg>
            </button>
          </div>
        </div>
      </div>

      <div class="p-2">
        <div class="overflow-x-auto rounded-md border border-bdr-subtle bg-surface-overlay">
          <Show
            when={props.diffContent || !props.onLoadDiff}
            fallback={
              <div
                class="flex min-h-24 flex-col items-start justify-center gap-2 px-4 py-3 text-sm text-secondary"
                data-testid={`file-diff-lazy-placeholder-${anchorId()}`}
              >
                <Present
                  when={props.diffState?.error}
                  fallback={
                    <span data-testid={`file-diff-loading-state-${anchorId()}`}>
                      {props.diffState?.loading ? 'Loading diff…' : 'Diff not loaded'}
                    </span>
                  }
                >
                  {error => (
                    <span class="text-status-error" data-testid={`file-diff-error-${anchorId()}`}>
                      {error()}
                    </span>
                  )}
                </Present>
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  disabled={props.diffState?.loading}
                  onClick={() => requestDiff(true)}
                  data-testid={`load-diff-${anchorId()}`}
                >
                  {props.diffState?.loading ? 'Loading…' : 'Load diff'}
                </button>
              </div>
            }
          >
            <DiffViewer content={props.diffContent} filePath={props.file.path} />
          </Show>
        </div>
        <Present when={preview()}>
          {state => (
            <div
              class="mt-2 rounded-md border border-bdr-subtle bg-surface-inset p-3 text-xs text-secondary"
              data-testid={`file-preview-${anchorId()}`}
            >
              <Show when={state().error}>
                <div class="text-status-error" data-testid="file-preview-error">
                  {state().error}
                </div>
              </Show>
              <Present when={!state().error && state().metadata}>
                {metadata => (
                  <>
                    <div class="mb-2 flex flex-wrap gap-x-4 gap-y-1 font-mono">
                      <span data-testid="file-preview-content-type">
                        {metadata().contentType ?? 'application/octet-stream'}
                      </span>
                      <span data-testid="file-preview-size">{metadata().sizeBytes ?? 0} bytes</span>
                      <span data-testid="file-preview-kind">
                        {metadata().binary ? 'binary' : 'text'}
                      </span>
                      <Show when={state().contentRange}>
                        <span data-testid="file-preview-range">{state().contentRange}</span>
                      </Show>
                    </div>
                    <Show when={state().text !== undefined}>
                      <pre
                        class="max-h-64 overflow-auto whitespace-pre-wrap rounded bg-surface-page p-2 font-mono text-xs text-heading"
                        data-testid="file-preview-text"
                      >
                        {state().text}
                      </pre>
                    </Show>
                    <Show when={metadata().binary}>
                      <div class="font-mono text-muted" data-testid="file-preview-binary">
                        {state().bytesLoaded ?? 0} bytes loaded from snapshot{' '}
                        {metadata().snapshotId ?? ''}
                      </div>
                    </Show>
                  </>
                )}
              </Present>
            </div>
          )}
        </Present>
      </div>
    </div>
  );
};
