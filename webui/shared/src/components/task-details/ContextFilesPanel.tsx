/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Context Files Panel
 *
 * Collapsible panel displaying files currently loaded in the agent's context,
 * grouped by reason (agents_md, referenced_guide, requested).
 */

import { For, Show, createSignal } from 'solid-js';
import type { ContextFileInfo, ContextFilesGrouped } from '../../viewmodel/context-files-vm.js';
import { formatFileCount } from '../../viewmodel/context-files-vm.js';

export type ContextFilesPanelProps = {
  /** Grouped context files */
  grouped: ContextFilesGrouped;
  /** Total number of files */
  totalCount: number;
};

/** Section label and description for each reason group */
const REASON_SECTIONS: Array<{
  key: keyof ContextFilesGrouped;
  label: string;
  description: string;
}> = [
  { key: 'agentsMd', label: 'Agent Instructions', description: 'AGENTS.md / CLAUDE.md files' },
  {
    key: 'referencedGuides',
    label: 'Referenced Guides',
    description: 'Documentation referenced by specs',
  },
  { key: 'requested', label: 'Requested Files', description: 'Explicitly selected context files' },
];

const FileRow = (props: { file: ContextFileInfo }) => (
  <div
    class="flex items-center gap-2 rounded px-2 py-1 text-xs text-gray-300 hover:bg-gray-800/50 transition-colors duration-150"
    title={props.file.path}
  >
    <span class="text-gray-500">
      <svg
        class="h-3.5 w-3.5"
        fill="none"
        viewBox="0 0 24 24"
        stroke="currentColor"
        stroke-width="2"
      >
        <path
          stroke-linecap="round"
          stroke-linejoin="round"
          d="M9 12h6m-6 4h6m2 5H7a2 2 0 01-2-2V5a2 2 0 012-2h5.586a1 1 0 01.707.293l5.414 5.414a1 1 0 01.293.707V19a2 2 0 01-2 2z"
        />
      </svg>
    </span>
    <span class="truncate font-mono">{props.file.path}</span>
  </div>
);

const FileSection = (props: { label: string; description: string; files: ContextFileInfo[] }) => (
  <Show when={props.files.length > 0}>
    <div
      class="mt-2"
      data-testid={`context-files-section-${props.label.toLowerCase().replace(/\s+/g, '-')}`}
    >
      <div class="mb-1 flex items-center gap-2 px-2">
        <span class="text-xs font-medium text-gray-400">{props.label}</span>
        <span class="text-[10px] text-gray-600">{props.description}</span>
      </div>
      <For each={props.files}>{file => <FileRow file={file} />}</For>
    </div>
  </Show>
);

export const ContextFilesPanel = (props: ContextFilesPanelProps) => {
  const [expanded, setExpanded] = createSignal(false);

  return (
    <div class="border-b border-gray-800" data-testid="context-files-panel">
      {/* Header */}
      <button
        class="flex w-full cursor-pointer items-center justify-between px-4 py-2.5 text-left hover:bg-gray-800/30 transition-colors duration-150"
        onClick={() => setExpanded(prev => !prev)}
        aria-expanded={expanded()}
      >
        <div class="flex items-center gap-2">
          <span class="text-xs text-gray-500">{expanded() ? '\u25BC' : '\u25B6'}</span>
          <span class="text-sm font-semibold text-white">Context Files</span>
          <Show when={props.totalCount > 0}>
            <span class="rounded-full bg-cyan-400/10 px-1.5 py-0.5 text-[10px] font-medium text-cyan-400 border border-cyan-400/20">
              {props.totalCount}
            </span>
          </Show>
        </div>
        <span class="text-xs text-gray-500">{formatFileCount(props.totalCount)}</span>
      </button>

      {/* Body */}
      <Show when={expanded()}>
        <div class="px-4 pb-3" data-testid="context-files-body">
          <Show
            when={props.totalCount > 0}
            fallback={
              <div class="py-3 text-center text-xs text-gray-500">No context files loaded</div>
            }
          >
            <For each={REASON_SECTIONS}>
              {section => (
                <FileSection
                  label={section.label}
                  description={section.description}
                  files={props.grouped[section.key]}
                />
              )}
            </For>
          </Show>
        </div>
      </Show>
    </div>
  );
};
