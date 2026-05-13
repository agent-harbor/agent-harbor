/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { getStatusBadge, type ModifiedFile } from './file-types';
import { DiffViewer } from './DiffViewer';

type FileDiffProps = {
  file: ModifiedFile;
  index: number;
  totalFiles: number;
  onNavigate: (direction: 'prev' | 'next', currentIndex: number) => void;
  onLoadFullFile?: (file: ModifiedFile) => void;
  diffContent: string;
};

export const FileDiff = (props: FileDiffProps) => {
  const file = () => props.file;
  const anchorId = () => {
    const currentFile = file();
    return currentFile.path.replace(/[^a-zA-Z0-9]/g, '-').toLowerCase();
  };
  const badge = () => getStatusBadge(file().status);
  const handleLoadFullFile = () => props.onLoadFullFile?.(file());

  return (
    <div
      id={anchorId()}
      class={`
        border-b border-bdr
        last:border-b-0
      `}
    >
      <div class="sticky top-0 z-10 border-b border-white/[0.04] bg-surface-card backdrop-blur-sm px-4 py-2">
        <div class="flex items-center justify-between">
          <div class="flex items-center space-x-2">
            <span
              class={`
                inline-flex items-center rounded-full border px-2 py-1 text-xs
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
            <h3 class="font-mono text-sm font-semibold text-heading">{file().path}</h3>
            <span class="text-sm text-secondary">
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
          <div class="flex space-x-2">
            <button
              class={`
                rounded px-2 py-1 text-xs text-muted
                transition-colors duration-150
                hover:text-brand
              `}
              onClick={handleLoadFullFile}
            >
              Load Full File
            </button>
            <button
              class={`
                rounded px-2 py-1 text-xs text-muted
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
                rounded px-2 py-1 text-xs text-muted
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
      </div>
    </div>
  );
};
