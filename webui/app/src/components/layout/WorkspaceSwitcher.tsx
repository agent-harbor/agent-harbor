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
 */

import { createSignal, For, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import type { Workspace } from '@agent-harbor/rest-client';

import {
  formatRepoCount,
  getWorkspaceInitials,
  sortWorkspaces,
} from '../../viewmodel/workspace-vm';
import { WorkspaceTemplatePicker } from './WorkspaceTemplatePicker';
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
}

// =============================================================================
// Component
// =============================================================================

export const WorkspaceSwitcher = (props: WorkspaceSwitcherProps) => {
  const [isOpen, setIsOpen] = createSignal(false);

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
      class={props.compact ? 'relative flex min-w-0 flex-none' : 'relative ml-4'}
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
        aria-haspopup="listbox"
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

        <span class={props.compact ? 'hidden max-w-[10rem] truncate sm:inline' : ''}>
          {props.currentWorkspace.name}
        </span>

        {/* Dropdown chevron (only if multiple workspaces or create available) */}
        <Show when={hasMultiple()}>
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
        </Show>
      </button>

      {/* Dropdown menu */}
      <Show when={isOpen()}>
        {/* Backdrop for closing */}
        <div class="fixed inset-0 z-40" onClick={() => setIsOpen(false)} aria-hidden="true" />

        <div
          class="absolute left-0 top-full z-50 mt-1 w-64 overflow-hidden rounded-lg border border-bdr-subtle bg-surface-page shadow-lg"
          role="listbox"
          aria-label="Select workspace"
        >
          {/* Workspace list */}
          <div class="max-h-64 overflow-y-auto py-1">
            <For each={sorted()}>
              {workspace => {
                const isCurrent = () => workspace.id === props.currentWorkspace.id;
                return (
                  <button
                    type="button"
                    role="option"
                    aria-selected={isCurrent()}
                    class={`
                      flex w-full items-center gap-3 px-3 py-2 text-left
                      transition-colors duration-150
                      ${isCurrent() ? 'bg-surface-hover text-heading' : 'text-secondary hover:bg-surface-hover/50 hover:text-heading'}
                    `}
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
                      <div class="text-xs text-muted">{formatRepoCount(workspace.repoCount)}</div>
                    </div>

                    {/* Default badge */}
                    <Show when={workspace.isDefault}>
                      <span class="shrink-0 rounded bg-brand-primary/10 px-1.5 py-0.5 text-[10px] font-medium text-brand-primary">
                        default
                      </span>
                    </Show>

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
                );
              }}
            </For>
          </div>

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
