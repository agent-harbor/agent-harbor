/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared Task Details layout shell.
 *
 * The Storybook Task Details designs are the canonical visual target for this
 * page. This shell keeps the live route and Storybook stories on the same
 * three-column layout contract while letting each host provide its own data
 * sources for the task list, activity timeline, and file diff panels.
 */

import { Show, type JSX } from 'solid-js';

import type { TaskDetailsLayoutVM } from '../../viewmodel/task-details-layout-vm.js';

export interface TaskDetailsShellProps {
  layout: TaskDetailsLayoutVM;
  taskList: JSX.Element;
  center: JSX.Element;
  files: JSX.Element;
  class?: string;
  testId?: string;
  /**
   * Show the task-list column at every width. By default it shows from the
   * `lg` breakpoint up; a page whose list is its only navigation (the home
   * page's tree) keeps it on narrow windows too.
   */
  taskListAlwaysVisible?: boolean;
}

export interface TaskDetailsSidebarToggleButtonProps {
  side: 'left' | 'right';
  active: boolean;
  onClick: () => void;
  label?: string;
  class?: string;
}

export function TaskDetailsSidebarToggleButton(
  props: TaskDetailsSidebarToggleButtonProps,
): JSX.Element {
  const label = () =>
    props.label ?? (props.side === 'left' ? 'Toggle task list' : 'Toggle files panel');
  const guideX = () => (props.side === 'left' ? '9' : '15');

  return (
    <button
      type="button"
      onClick={props.onClick}
      class={`
        rounded p-1.5 transition-colors duration-150 cursor-pointer
        focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400
        ${props.active ? 'text-brand' : 'text-muted hover:text-primary'}
        ${props.class ?? ''}
      `}
      title={label()}
      aria-label={label()}
      aria-pressed={props.active}
      data-testid={`task-details-${props.side}-sidebar-toggle`}
    >
      <svg class="h-4 w-4" fill="none" stroke="currentColor" viewBox="0 0 24 24">
        <rect x="3" y="3" width="18" height="18" rx="2" stroke-width="1.5" />
        <line x1={guideX()} y1="3" x2={guideX()} y2="21" stroke-width="1.5" />
      </svg>
    </button>
  );
}

export function TaskDetailsShell(props: TaskDetailsShellProps): JSX.Element {
  return (
    <div
      class={`flex h-full min-h-0 min-w-0 overflow-hidden bg-surface-page ${props.class ?? ''}`}
      data-testid={props.testId ?? 'task-details-shell'}
    >
      <Show when={props.layout.isTaskListVisible}>
        <aside
          class={`
            ${props.taskListAlwaysVisible ? 'flex' : 'hidden'} w-72 flex-shrink-0 flex-col overflow-hidden border-r ${props.taskListAlwaysVisible ? '' : 'lg:flex'}
            border-bdr-subtle bg-surface-overlay
          `}
          data-testid="task-details-task-list-panel"
        >
          {props.taskList}
        </aside>
      </Show>

      <section
        class={`
          flex min-w-0 flex-1 flex-col overflow-hidden bg-surface-overlay
          ${props.layout.isFilesVisible ? 'xl:border-r xl:border-bdr-subtle' : ''}
        `}
        data-testid="task-details-activity-panel"
      >
        {props.center}
      </section>

      <Show when={props.layout.isFilesVisible}>
        <aside
          class="hidden min-w-0 w-96 flex-none flex-col overflow-hidden bg-surface-page xl:flex"
          data-testid="task-details-files-panel"
        >
          {props.files}
        </aside>
      </Show>
    </div>
  );
}

export default TaskDetailsShell;
