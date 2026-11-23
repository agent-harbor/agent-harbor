/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WorkspaceSwitcher component.
 *
 * Dropdown in the navbar for switching between workspaces.
 * Shows the current workspace name; clicking opens a list of all workspaces
 * with initials, name, and repository count. Includes a "Create Workspace"
 * option at the bottom. When a `templatePicker` is supplied, "Create Workspace"
 * opens the Workspace Template Picker modal (Workspace-Templates M6) instead of
 * calling `onCreate`.
 *
 * With `loadIndexSummary`, each row also shows the workspace's live issues and
 * outstanding AREQs (specs/Workspace-Index.md, WSIX-AREQ1 to WSIX-AREQ3),
 * asked for when the popup opens; each counter links to the browse page and
 * closes the popup. The rows are a list of buttons beside those links, in a
 * dialog, since a listbox option may not contain links.
 *
 * With `inlineCounts` as well (the `workspace-counts` top-bar layout, TOP-60),
 * the crumb itself shows the current workspace's two counters between its
 * name and its ▾, asked for when it mounts and whenever the current workspace
 * changes or the popup opens: [avatar name] [issues] [AREQs] [▾]. The name and
 * the ▾ open the popup; each counter is a link to its browse page.
 */

import { createEffect, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import type { Workspace, WorkspaceIndexSummary } from '@agent-harbor/rest-client';

import {
  formatRepoCount,
  getWorkspaceInitials,
  sortWorkspaces,
} from '../../viewmodel/workspace-vm';
import { WorkspaceTemplatePicker } from './WorkspaceTemplatePicker';
import { WorkspaceIndexCounters } from './WorkspaceIndexCounters';
import type { WorkspaceCountsState } from '../../viewmodel/workspace-index-vm';
import type {
  LoadTemplates,
  SubmitWorkspaceTemplate,
} from '../../viewmodel/workspace-template-picker-vm';

// =============================================================================
// Props
// =============================================================================

export interface WorkspaceSwitcherProps {
  /** All available workspaces */
  workspaces: Workspace[];
  /** Currently active workspace */
  currentWorkspace: Workspace;
  /** Called when the user selects a different workspace */
  onSwitch?: (workspace: Workspace) => void;
  /** Called when the user clicks "Create Workspace" */
  onCreate?: () => void;
  /**
   * The New Workspace template picker. When present, "Create Workspace" opens
   * the picker modal (Workspace-Templates M6) instead of calling `onCreate`.
   */
  templatePicker?: {
    loadTemplates: LoadTemplates;
    onSubmit: SubmitWorkspaceTemplate;
  };
  /**
   * The breadcrumb look: the page top bar's 28 px control height, a smaller
   * avatar and no leading margin (the first crumb of the task, home and
   * conversation pages).
   */
  compact?: boolean;
  /**
   * A workspace's index counts (`GET /api/v1/workspaces/{id}/index`). A
   * rejection, or `null`, means they cannot be had: the row shows no counters.
   * Absent: no counters at all.
   */
  loadIndexSummary?: (workspace: Workspace) => Promise<WorkspaceIndexSummary | null>;
  /**
   * The current workspace's counters in the crumb itself (the
   * `workspace-counts` top-bar layout, TOP-60..TOP-63). Needs `loadIndexSummary`.
   */
  inlineCounts?: boolean;
}

// =============================================================================
// Component
// =============================================================================

export const WorkspaceSwitcher = (props: WorkspaceSwitcherProps) => {
  const [isOpen, setOpenSignal] = createSignal(false);
  const [counts, setCounts] = createSignal<Record<string, WorkspaceCountsState>>({});
  let generation = 0;

  // Counts are asked for when the popup opens, once per workspace, and kept
  // while it is open (WSIX-AREQ2); a late answer to an earlier opening is dropped.
  const loadCounts = () => {
    const load = props.loadIndexSummary;
    if (!load) return;
    const mine = ++generation;
    const set = (id: string, state: WorkspaceCountsState) => {
      if (mine === generation) setCounts(prev => ({ ...prev, [id]: state }));
    };
    setCounts(Object.fromEntries(props.workspaces.map(w => [w.id, { kind: 'loading' as const }])));
    for (const workspace of props.workspaces) {
      load(workspace).then(
        summary =>
          set(workspace.id, summary ? { kind: 'ready', summary } : { kind: 'unavailable' }),
        () => set(workspace.id, { kind: 'unavailable' }),
      );
    }
  };

  // The crumb's own counts (inlineCounts): the current workspace's, asked for
  // on mount and when the current workspace changes; the popup's answer for
  // the current row refreshes them too. Kept while a new answer loads, so the
  // crumb does not flash back to a skeleton.
  const [currentCounts, setCurrentCounts] = createSignal<WorkspaceCountsState | undefined>();
  let currentGeneration = 0;
  const loadCurrentCounts = (workspace: Workspace) => {
    const load = props.loadIndexSummary;
    if (!load || !props.inlineCounts) return;
    const mine = ++currentGeneration;
    const set = (state: WorkspaceCountsState) => {
      if (mine === currentGeneration) setCurrentCounts(state);
    };
    load(workspace).then(
      summary => set(summary ? { kind: 'ready', summary } : { kind: 'unavailable' }),
      () => set({ kind: 'unavailable' }),
    );
  };
  createEffect(
    on(
      () => [props.inlineCounts, props.loadIndexSummary, props.currentWorkspace.id] as const,
      ([inline, load]) => {
        if (!inline || !load) {
          setCurrentCounts(undefined);
          return;
        }
        setCurrentCounts({ kind: 'loading' });
        loadCurrentCounts(props.currentWorkspace);
      },
    ),
  );
  const inlineCountsShown = () => Boolean(props.inlineCounts && props.loadIndexSummary);

  const setIsOpen = (open: boolean) => {
    if (open && !isOpen()) {
      loadCounts();
      if (inlineCountsShown()) loadCurrentCounts(props.currentWorkspace);
    }
    if (!open) generation++;
    setOpenSignal(open);
  };

  const onKeyDown = (event: KeyboardEvent) => {
    if (event.key === 'Escape' && isOpen()) setIsOpen(false);
  };
  if (typeof document !== 'undefined') {
    document.addEventListener('keydown', onKeyDown);
    onCleanup(() => document.removeEventListener('keydown', onKeyDown));
  }

  const Chevron = () => (
    <svg
      class={`${props.compact ? 'h-3 w-3' : 'h-4 w-4'} flex-none transition-transform duration-200 ${isOpen() ? 'rotate-180' : ''}`}
      fill="none"
      viewBox="0 0 24 24"
      stroke="currentColor"
      stroke-width="2"
      aria-hidden="true"
    >
      <path stroke-linecap="round" stroke-linejoin="round" d="M19 9l-7 7-7-7" />
    </svg>
  );

  const sorted = () => sortWorkspaces(props.workspaces);
  const canCreate = () => Boolean(props.onCreate || props.templatePicker);
  const hasMultiple = () => props.workspaces.length > 1 || canCreate();
  const [pickerOpen, setPickerOpen] = createSignal(false);

  const handleSelect = (workspace: Workspace) => {
    if (workspace.id !== props.currentWorkspace.id) {
      props.onSwitch?.(workspace);
    }
    setIsOpen(false);
  };

  const handleCreate = () => {
    if (props.templatePicker) {
      setPickerOpen(true);
    } else {
      props.onCreate?.();
    }
    setIsOpen(false);
  };

  return (
    <div
      class={props.compact ? 'relative flex min-w-0 flex-none items-center' : 'relative ml-4'}
      data-testid="workspace-switcher"
    >
      {/* Trigger button */}
      <button
        type="button"
        class={`
          flex min-w-0 items-center rounded-lg font-mono font-medium text-secondary
          ${props.compact ? 'h-7 gap-1.5 px-1.5 text-xs' : 'gap-2 px-3 py-1.5 text-sm'}
          transition-all duration-200
          hover:bg-surface-hover/50 hover:text-heading
          focus-visible:ring-2 focus-visible:ring-cyan-400
          focus-visible:ring-offset-2 focus-visible:ring-offset-surface-page
        `}
        onClick={() => setIsOpen(!isOpen())}
        aria-expanded={isOpen()}
        aria-haspopup="dialog"
        title={`Workspace: ${props.currentWorkspace.name}`}
        // The compact crumb hides the name on a phone: the label keeps it named.
        aria-label={`Workspace: ${props.currentWorkspace.name}`}
        data-testid="workspace-switcher-trigger"
      >
        {/* Workspace initials avatar */}
        <span
          class={`flex flex-none items-center justify-center rounded bg-brand-primary/20 font-bold text-brand-primary ${
            props.compact ? 'h-5 w-5 text-[10px]' : 'h-6 w-6 text-xs'
          }`}
          aria-hidden="true"
        >
          {getWorkspaceInitials(props.currentWorkspace.name)}
        </span>

        <span
          class={
            props.compact
              ? `hidden truncate ${
                  // TOP-61: with the counters beside it the name yields first:
                  // below 1024 px only the initials stay (the name is the
                  // trigger's tooltip and accessible name), so the title keeps
                  // its 120 px at 900 px (TOP-37).
                  inlineCountsShown()
                    ? 'max-w-[7.5rem] lg:inline xl:max-w-[10rem]'
                    : 'max-w-[10rem] sm:inline'
                }`
              : ''
          }
          data-testid="workspace-switcher-name"
        >
          {props.currentWorkspace.name}
        </span>

        {/* Dropdown chevron (only if multiple workspaces or create available);
            with the inline counters it follows them instead. */}
        <Show when={!inlineCountsShown() && hasMultiple()}>
          <Chevron />
        </Show>
      </button>

      {/* The current workspace's counters in the crumb (TOP-60), then its ▾,
          a second way to open the popup that the keyboard skips (the name is
          the one tab stop that opens it). Hidden on a phone with the name. */}
      <Show when={inlineCountsShown()}>
        <span
          class="hidden flex-none items-center gap-1 pl-0.5 sm:flex"
          data-testid="workspace-crumb-counters"
          data-state={currentCounts()?.kind ?? 'none'}
        >
          <WorkspaceIndexCounters
            workspaceId={props.currentWorkspace.id}
            state={currentCounts()}
            dense
          />
        </span>
        <Show when={hasMultiple()}>
          <button
            type="button"
            tabIndex={-1}
            aria-hidden="true"
            class="flex h-7 w-5 flex-none items-center justify-center rounded-lg text-secondary transition-colors hover:bg-surface-hover/50 hover:text-heading"
            onClick={() => setIsOpen(!isOpen())}
            data-testid="workspace-switcher-chevron"
          >
            <Chevron />
          </button>
        </Show>
      </Show>

      {/* Dropdown menu */}
      <Show when={isOpen()}>
        {/* Backdrop for closing */}
        <div class="fixed inset-0 z-40" onClick={() => setIsOpen(false)} aria-hidden="true" />

        <div
          class={`popup-surface absolute left-0 top-full z-50 mt-1 overflow-hidden ${
            props.loadIndexSummary ? 'w-[24rem] max-w-[calc(100vw-1rem)]' : 'w-64'
          }`}
          role="dialog"
          aria-label="Select workspace"
          data-testid="workspace-switcher-popup"
        >
          {/* Workspace list */}
          <ul class="max-h-80 overflow-y-auto py-1" aria-label="Workspaces">
            <For each={sorted()}>
              {workspace => {
                const isCurrent = () => workspace.id === props.currentWorkspace.id;
                return (
                  <li
                    class={`
                      flex items-center gap-2 pr-3 transition-colors duration-150
                      ${isCurrent() ? 'bg-surface-hover text-heading' : 'text-secondary hover:bg-surface-hover/50 hover:text-heading'}
                    `}
                    data-testid="workspace-switcher-row"
                  >
                    <button
                      type="button"
                      aria-current={isCurrent() ? 'true' : undefined}
                      class="flex min-w-0 flex-1 items-center gap-3 py-2 pl-3 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-brand-primary"
                      onClick={() => handleSelect(workspace)}
                    >
                      {/* Initials avatar */}
                      <span
                        class={`
                        flex h-8 w-8 shrink-0 items-center justify-center rounded
                        text-xs font-bold
                        ${isCurrent() ? 'bg-brand-primary/30 text-brand-primary' : 'bg-surface-hover text-muted'}
                      `}
                        aria-hidden="true"
                      >
                        {getWorkspaceInitials(workspace.name)}
                      </span>

                      {/* Name and repo count */}
                      <div class="min-w-0 flex-1">
                        <div class="truncate font-mono text-sm font-medium">{workspace.name}</div>
                        <div class="flex items-center gap-1.5 text-xs text-muted">
                          {formatRepoCount(workspace.repoCount)}
                          {/* Default badge, beside the repository count so the name keeps its width */}
                          <Show when={workspace.isDefault}>
                            <span class="shrink-0 rounded bg-brand-primary/10 px-1 text-[10px] font-medium leading-4 text-brand-primary">
                              default
                            </span>
                          </Show>
                        </div>
                      </div>

                      {/* Current indicator */}
                      <Show when={isCurrent()}>
                        <svg
                          class="h-4 w-4 shrink-0 text-brand-primary"
                          fill="none"
                          viewBox="0 0 24 24"
                          stroke="currentColor"
                          stroke-width="2"
                          aria-hidden="true"
                        >
                          <path stroke-linecap="round" stroke-linejoin="round" d="M5 13l4 4L19 7" />
                        </svg>
                      </Show>
                    </button>
                    <Show when={props.loadIndexSummary}>
                      <WorkspaceIndexCounters
                        workspaceId={workspace.id}
                        state={counts()[workspace.id]}
                        // After the router has read the click: the link leaves the DOM with the popup.
                        onOpen={() => queueMicrotask(() => setIsOpen(false))}
                      />
                    </Show>
                  </li>
                );
              }}
            </For>
          </ul>

          {/* Create workspace option */}
          <Show when={canCreate()}>
            <div class="border-t border-bdr-subtle">
              <button
                type="button"
                class="flex w-full items-center gap-2 px-3 py-2 text-left text-sm text-secondary transition-colors duration-150 hover:bg-surface-hover/50 hover:text-heading"
                onClick={handleCreate}
              >
                <svg
                  class="h-4 w-4"
                  fill="none"
                  viewBox="0 0 24 24"
                  stroke="currentColor"
                  stroke-width="2"
                  aria-hidden="true"
                >
                  <path stroke-linecap="round" stroke-linejoin="round" d="M12 4v16m8-8H4" />
                </svg>
                Create Workspace
              </button>
            </div>
          </Show>
        </div>
      </Show>
      {/* Portalled: the navbar's backdrop blur makes it the containing block of
          fixed descendants, which would clip the modal to the header. */}
      <Show when={pickerOpen() && props.templatePicker}>
        {picker => (
          <Portal>
            <WorkspaceTemplatePicker
              loadTemplates={picker().loadTemplates}
              onSubmit={picker().onSubmit}
              onClose={() => setPickerOpen(false)}
            />
          </Portal>
        )}
      </Show>
    </div>
  );
};
