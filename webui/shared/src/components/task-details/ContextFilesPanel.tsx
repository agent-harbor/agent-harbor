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
import { format, t } from '../../l10n';

export type ContextFilesPanelProps = {
  /** Grouped context files */
  grouped: ContextFilesGrouped;
  /** Total number of files */
  totalCount: number;
  /** Opens expanded (Storybook shows the grouped rows). */
  initialExpanded?: boolean;
};

/**
 * Section label and description for each reason group. The texts are getters,
 * formatted in the current locale when read; `testId` stays English.
 */
const REASON_SECTIONS: ReadonlyArray<{
  key: keyof ContextFilesGrouped;
  testId: string;
  readonly label: string;
  readonly description: string;
}> = [
  {
    key: 'agentsMd',
    testId: 'agent-instructions',
    get label() {
      return format(t`Agent Instructions`);
    },
    get description() {
      return format(t`AGENTS.md / CLAUDE.md files`);
    },
  },
  {
    key: 'referencedGuides',
    testId: 'referenced-guides',
    get label() {
      return format(t`Referenced Guides`);
    },
    get description() {
      return format(t`Documentation referenced by specs`);
    },
  },
  {
    key: 'requested',
    testId: 'requested-files',
    get label() {
      return format(t`Requested Files`);
    },
    get description() {
      return format(t`Explicitly selected context files`);
    },
  },
];

const FileRow = (props: { file: ContextFileInfo }) => (
  <div
    class="flex min-h-6 items-center gap-2 rounded px-2 text-xs text-secondary transition-colors duration-fast hover:bg-surface-hover"
    title={props.file.path}
  >
    <span class="text-muted">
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
    <span class="truncate font-mono" dir="ltr">
      {props.file.path}
    </span>
  </div>
);

const FileSection = (props: {
  label: string;
  description: string;
  testId: string;
  files: ContextFileInfo[];
}) => (
  <Show when={props.files.length > 0}>
    <div class="mt-2" data-testid={`context-files-section-${props.testId}`}>
      <div class="mb-1 flex items-center gap-2 px-2">
        <span class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
          {props.label}
        </span>
        <span class="min-w-0 truncate text-[11px] text-muted">{props.description}</span>
      </div>
      <For each={props.files}>{file => <FileRow file={file} />}</For>
    </div>
  </Show>
);

export const ContextFilesPanel = (props: ContextFilesPanelProps) => {
  const [expanded, setExpanded] = createSignal(props.initialExpanded ?? false);

  // RSB-42: the diff panels' tokens and type (one panel family), not gray-*.
  return (
    <div class="border-b border-bdr-subtle" data-testid="context-files-panel">
      {/* Header */}
      <button
        type="button"
        class="flex min-h-9 w-full cursor-pointer items-center justify-between px-4 text-start transition-colors duration-fast hover:bg-surface-hover"
        onClick={() => setExpanded(prev => !prev)}
        aria-expanded={expanded()}
      >
        {/* The sidebar's one block heading (11 px uppercase, RSB-12); the count
            once, as "N files" on the right. */}
        <div class="flex items-center gap-2">
          <span
            class={`inline-block text-[11px] text-muted ${expanded() ? '' : 'rtl:-scale-x-100'}`}
            aria-hidden="true"
          >
            {expanded() ? '\u25BE' : '\u25B8'}
          </span>
          <span class="text-[11px] font-semibold uppercase tracking-wide text-secondary">
            {format(t`Context Files`)}
          </span>
        </div>
        <span class="text-xs text-muted">{formatFileCount(props.totalCount)}</span>
      </button>

      {/* Body */}
      <Show when={expanded()}>
        <div class="px-4 pb-3" data-testid="context-files-body">
          <Show
            when={props.totalCount > 0}
            fallback={
              <div class="py-3 text-xs text-muted">{format(t`No context files loaded`)}</div>
            }
          >
            <For each={REASON_SECTIONS}>
              {section => (
                <FileSection
                  label={section.label}
                  description={section.description}
                  testId={section.testId}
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
