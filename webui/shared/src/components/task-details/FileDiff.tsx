/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { getStatusBadge, type ModifiedFile } from './file-types.js';
import { DiffViewer } from './DiffViewer.js';
import { Show } from 'solid-js';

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
  diffContent: string;
  preview?: FilePreviewState;
};

export const FileDiff = (props: FileDiffProps) => {
  const file = () => props.file;
  const anchorId = () => {
    const currentFile = file();
    return currentFile.path.replace(/[^a-zA-Z0-9]/g, '-').toLowerCase();
  };
  const badge = () => getStatusBadge(file().status);
  const handleLoadFullFile = () => props.onLoadFullFile?.(file());
  const preview = () => props.preview;

  return (
    <div
      id={anchorId()}
      class={`
        border-b border-bdr
        last:border-b-0
      `}
    >
      <div class="sticky top-0 z-10 border-b border-white/[0.04] bg-surface-card px-4 py-2 backdrop-blur-sm">
        <div
          class="flex flex-wrap items-start justify-between gap-2"
          data-testid="file-diff-header"
        >
          <div class="flex min-w-0 flex-1 flex-wrap items-center gap-x-2 gap-y-1">
            <span
              class={`
                inline-flex flex-none items-center rounded-full border px-2 py-1 text-xs
                font-medium
              `}
              classList={{
                [badge().bg]: true,
                [badge().text]: true,
                [badge().border]: true,
              }}
            >
              {badge().icon} {badge().label}
            </span>
            <h3
              class="min-w-[12rem] flex-1 basis-[18rem] break-all font-mono text-sm font-semibold text-heading"
              data-testid="file-diff-path"
              title={file().path}
            >
              {file().path}
            </h3>
            <span class="flex-none whitespace-nowrap text-sm text-secondary">
              {file().binary ? (
                <span class="text-yellow-300">binary</span>
              ) : (
                <>
                  <span class="text-green-400">+{file().linesAdded}</span>{' '}
                  <span class="text-red-400">-{file().linesRemoved}</span> <span>lines</span>
                </>
              )}
            </span>
          </div>
          <div class="flex flex-none flex-wrap justify-end gap-2">
            <Show when={props.onLoadFullFile}>
              <button
                class={`
                  whitespace-nowrap rounded px-2 py-1 text-xs text-muted
                  transition-colors duration-150
                  hover:text-brand
                  disabled:cursor-not-allowed disabled:opacity-30
                `}
                disabled={preview()?.loading}
                onClick={handleLoadFullFile}
                data-testid={`load-full-file-${anchorId()}`}
              >
                {preview()?.loading ? 'Loading...' : 'Load Full File'}
              </button>
            </Show>
            <button
              class={`
                whitespace-nowrap rounded px-2 py-1 text-xs text-muted
                transition-colors duration-150
                hover:text-primary
                disabled:cursor-not-allowed disabled:opacity-30 disabled:text-muted
              `}
              disabled={props.index === 0}
              onClick={() => props.onNavigate('prev', props.index)}
            >
              Previous
            </button>
            <button
              class={`
                whitespace-nowrap rounded px-2 py-1 text-xs text-muted
                transition-colors duration-150
                hover:text-primary
                disabled:cursor-not-allowed disabled:opacity-30 disabled:text-muted
              `}
              disabled={props.index === props.totalFiles - 1}
              onClick={() => props.onNavigate('next', props.index)}
            >
              Next
            </button>
          </div>
        </div>
      </div>

      <div class="p-4">
        <div class="overflow-x-auto rounded-lg bg-surface-card">
          <DiffViewer content={props.diffContent} filePath={props.file.path} />
        </div>
        <Show when={preview()}>
          {state => (
            <div
              class="mt-3 rounded border border-bdr bg-surface-hover/40 p-3 text-xs text-secondary"
              data-testid={`file-preview-${anchorId()}`}
            >
              <Show when={state().error}>
                <div class="text-status-error" data-testid="file-preview-error">
                  {state().error}
                </div>
              </Show>
              <Show when={!state().error && state().metadata}>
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
              </Show>
            </div>
          )}
        </Show>
      </div>
    </div>
  );
};
