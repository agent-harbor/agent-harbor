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
 * The trigger itself (the breadcrumb's workspace item, TOP-60) leads with its
 * ▾ (TOP-64: the chevron on the left of the label) and shows the current
 * workspace's two counters after its name, asked for when it mounts and
 * whenever the current workspace changes or the popup opens:
 * [▾ avatar name] [issues] [AREQs]. The trigger (▾ and name) opens the popup;
 * each counter is a link to its browse page.
 */

import { createEffect, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import type { Workspace, WorkspaceIndexSummary } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import {
  formatRepoCount,
  getWorkspaceInitials,
  sortWorkspaces,
} from '@agent-harbor/webui-shared/viewmodel/workspace-vm';
import { barIconToneClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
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
   * Absent: no counters at all, in the rows or beside the trigger.
   */
  loadIndexSummary?: (workspace: Workspace) => Promise<WorkspaceIndexSummary | null>;
}

/**
 * Asks the loader for a workspace's counts. A loader that throws synchronously
 * counts as one that rejects: the counters are hidden and the page still
 * renders (WSIX-AREQ2).
 */
function askIndexSummary(
  load: NonNullable<WorkspaceSwitcherProps['loadIndexSummary']>,
  workspace: Workspace,
): Promise<WorkspaceIndexSummary | null> {
  return new Promise<WorkspaceIndexSummary | null>(resolve => resolve(load(workspace)));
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
      askIndexSummary(load, workspace).then(
        summary =>
          set(workspace.id, summary ? { kind: 'ready', summary } : { kind: 'unavailable' }),
        () => set(workspace.id, { kind: 'unavailable' }),
      );
    }
  };

  // The trigger's own counts: the current workspace's, asked for
  // on mount and when the current workspace changes; the popup's answer for
  // the current row refreshes them too. Kept while a new answer loads, so the
  // crumb does not flash back to a skeleton.
  const [currentCounts, setCurrentCounts] = createSignal<WorkspaceCountsState | undefined>();
  let currentGeneration = 0;
  const loadCurrentCounts = (workspace: Workspace) => {
    const load = props.loadIndexSummary;
    if (!load) return;
    const mine = ++currentGeneration;
    const set = (state: WorkspaceCountsState) => {
      if (mine === currentGeneration) setCurrentCounts(state);
    };
    askIndexSummary(load, workspace).then(
      summary => set(summary ? { kind: 'ready', summary } : { kind: 'unavailable' }),
      () => set({ kind: 'unavailable' }),
    );
  };
  createEffect(
    on(
      () => [props.loadIndexSummary, props.currentWorkspace.id] as const,
      ([load]) => {
        if (!load) {
          setCurrentCounts(undefined);
          return;
        }
        setCurrentCounts({ kind: 'loading' });
        loadCurrentCounts(props.currentWorkspace);
      },
    ),
  );
  const countsShown = () => Boolean(props.loadIndexSummary);

  const setIsOpen = (open: boolean) => {
    if (open && !isOpen()) {
      loadCounts();
      loadCurrentCounts(props.currentWorkspace);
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
      class={`${props.compact ? 'h-3 w-3' : 'h-4 w-4'} flex-none transition-transform duration-base ${isOpen() ? 'rotate-180' : ''}`}
      fill="none"
      viewBox="0 0 24 24"
      stroke="currentColor"
      stroke-width="2"
      aria-hidden="true"
    >
      <path stroke-linecap="round" stroke-linejoin="round" d="M19 9l-7 7-7-7" />
    </svg>
  );

  /** The trigger's name and tooltip: the current workspace's name, which its owner chose. */
  const triggerLabel = () => {
    const name = props.currentWorkspace.name;
    return format(
      t({ comment: 'name: the workspace’s name, as its owner chose it' })`Workspace: ${name}`,
    );
  };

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
      class={`relative flex min-w-0 flex-none items-center whitespace-nowrap ${props.compact ? '' : 'ms-4'}`}
      data-testid="workspace-switcher"
    >
      {/* Trigger button */}
      <button
        type="button"
        // The bar's one trigger look: sans name, the shared hover, pressed
        // fill while open and focus ring (POP-13).
        class={`flex min-w-0 items-center rounded-md font-sans font-medium ${
          props.compact
            ? // The ▾ leads with 2 px before it, so the menu's glyph and the ▾
              // are as far apart as the sidebar toggle and the menu (TOP-68);
              // the name at the breadcrumb size, 13 px 500 (TOP-10).
              `h-7 gap-1.5 pe-1.5 text-[13px] ${hasMultiple() ? 'ps-0.5' : 'ps-1.5'}`
            : 'h-8 gap-2 px-2 text-sm'
        } ${barIconToneClass(isOpen())}`}
        onClick={() => setIsOpen(!isOpen())}
        aria-expanded={isOpen()}
        aria-haspopup="dialog"
        title={triggerLabel()}
        // The compact crumb hides the name on a phone: the label keeps it named.
        aria-label={triggerLabel()}
        data-testid="workspace-switcher-trigger"
      >
        {/* The ▾ leads the label (TOP-64, the operator 2026-11-24): only when
            there is something to switch to or create. */}
        <Show when={hasMultiple()}>
          <span class="flex flex-none" data-testid="workspace-switcher-chevron">
            <Chevron />
          </span>
        </Show>
        {/* Workspace initials avatar */}
        <span
          class={`flex h-5 w-5 flex-none items-center justify-center rounded bg-brand-primary/20 font-sans font-bold text-brand-primary ${
            props.compact ? 'text-[10px]' : 'text-[11px]'
          }`}
          aria-hidden="true"
        >
          {getWorkspaceInitials(props.currentWorkspace.name)}
        </span>

        <span
          class={
            props.compact
              ? // The name in the primary text colour, as the crumbs' text
                // (TOP-10), not the bar icons' quieter tone.
                `hidden truncate text-primary ${
                  // TOP-61: with the counters beside it the name yields first:
                  // below 1024 px only the initials stay (the name is the
                  // trigger's tooltip and accessible name), so the title keeps
                  // its 120 px at 900 px (TOP-37).
                  countsShown()
                    ? 'max-w-[7.5rem] lg:inline xl:max-w-[10rem]'
                    : 'max-w-[10rem] sm:inline'
                }`
              : ''
          }
          data-testid="workspace-switcher-name"
          dir="auto"
        >
          {props.currentWorkspace.name}
        </span>
      </button>

      {/* The current workspace's counters in the crumb (TOP-60), after the
          name. Hidden on a phone with the name. */}
      <Show when={countsShown()}>
        <span
          class="hidden flex-none items-center gap-1 ps-0.5 sm:flex"
          data-testid="workspace-crumb-counters"
          data-state={currentCounts()?.kind ?? 'none'}
        >
          <WorkspaceIndexCounters
            workspaceId={props.currentWorkspace.id}
            state={currentCounts()}
            dense
          />
        </span>
      </Show>

      {/* Dropdown menu */}
      <Show when={isOpen()}>
        {/* Backdrop for closing */}
        <div class="fixed inset-0 z-40" onClick={() => setIsOpen(false)} aria-hidden="true" />

        <div
          // TOP-11's 256 px; with the counters (WSIX-AREQ1) the next step of
          // the width scale, 320 px (POP-7), so a name keeps ~140 px.
          class={`popup-surface absolute start-0 top-full z-50 mt-1 max-w-[calc(100vw-1rem)] overflow-hidden whitespace-normal ${
            props.loadIndexSummary ? 'w-80' : 'w-64'
          }`}
          role="dialog"
          aria-label={format(t`Select workspace`)}
          data-testid="workspace-switcher-popup"
        >
          {/* With the counters, a caption names their columns (WSI-50); its
              slots match the counters' (52 px, left-aligned) and the row's end
              inset (the list's and the row's 4 px). */}
          <Show when={props.loadIndexSummary}>
            <div
              class="popup-section-label flex items-end gap-1 pb-0 pe-2"
              aria-hidden="true"
              data-testid="workspace-switcher-columns"
            >
              <span class="min-w-0 flex-1 truncate">{format(t`Workspaces`)}</span>
              <span class="w-[3.25rem] flex-none px-1 tracking-normal">{format(t`Issues`)}</span>
              <span class="w-[3.25rem] flex-none px-1 tracking-normal">
                {format(
                  t({ comment: 'AREQs: acceptance requirements, a column of counts' })`AREQs`,
                )}
              </span>
            </div>
          </Show>
          {/* Workspace list */}
          <ul class="popup-list popup-scroll max-h-80" aria-label={format(t`Workspaces`)}>
            <For each={sorted()}>
              {workspace => {
                const isCurrent = () => workspace.id === props.currentWorkspace.id;
                return (
                  // One row: its fill (hover, current, keyboard) spans the
                  // counters beside the row's button (.popup-row).
                  <li class="popup-row" data-testid="workspace-switcher-row">
                    <button
                      type="button"
                      aria-current={isCurrent() ? 'true' : undefined}
                      class="popup-item"
                      onClick={() => handleSelect(workspace)}
                    >
                      {/* Initials avatar */}
                      <span
                        class={`
                        flex h-5 w-5 shrink-0 items-center justify-center rounded
                        text-[11px] font-bold
                        ${isCurrent() ? 'bg-brand-primary/30 text-brand-primary' : 'bg-surface-hover text-secondary'}
                      `}
                        aria-hidden="true"
                      >
                        {getWorkspaceInitials(workspace.name)}
                      </span>

                      {/* Name and repo count */}
                      <div class="min-w-0 flex-1">
                        <div class="truncate font-medium" dir="auto">
                          {workspace.name}
                        </div>
                        {/* One line: the count truncates before it wraps, the
                            default badge beside it keeps its width. */}
                        <div class="popup-item-meta flex min-w-0 items-center gap-1.5">
                          <span class="min-w-0 truncate">
                            {formatRepoCount(workspace.repoCount)}
                          </span>
                          <Show when={workspace.isDefault}>
                            <span class="chip chip-brand flex-none">
                              {format(t({ comment: 'A badge on the default workspace' })`default`)}
                            </span>
                          </Show>
                        </div>
                      </div>

                      {/* Current indicator, in its own 16 px column on every row */}
                      <span class="flex h-4 w-4 flex-none items-center justify-center">
                        <Show when={isCurrent()}>
                          <svg
                            class="h-4 w-4 text-brand-primary"
                            fill="none"
                            viewBox="0 0 24 24"
                            stroke="currentColor"
                            stroke-width="2"
                            aria-hidden="true"
                          >
                            <path
                              stroke-linecap="round"
                              stroke-linejoin="round"
                              d="M5 13l4 4L19 7"
                            />
                          </svg>
                        </Show>
                      </span>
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
            <div class="popup-list border-t border-bdr-subtle">
              <button type="button" class="popup-item" onClick={handleCreate}>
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
                {format(t`Create Workspace`)}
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
