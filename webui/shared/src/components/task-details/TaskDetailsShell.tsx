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

import { Show, createSignal, onCleanup, onMount, type JSX } from 'solid-js';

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
  /**
   * Resizable sidebars (the operator's design, 2026-11-18): drag handles
   * between the columns, and either sidebar can be widened to the full
   * width, with a fast animation; each sidebar is a CSS container, so its
   * content reflows into columns of cards as it grows. Absent: the fixed
   * widths above.
   */
  resizable?: boolean;
  /** The sidebar shown at the full width, when one is (`resizable` only). */
  expanded?: 'left' | 'right' | null;
  /** Called when a handle's double-click or Escape changes `expanded`. */
  onExpandedChange?: (side: 'left' | 'right' | null) => void;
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
    <Show when={props.resizable} fallback={<FixedShell {...props} />}>
      <ResizableShell {...props} />
    </Show>
  );
}

const MIN_SIDEBAR = 220;
const MIN_CENTER = 360;

/** A drag handle between two columns; double-click widens its sidebar to the full width. */
function ResizeHandle(props: {
  side: 'left' | 'right';
  onDrag: (dx: number) => void;
  onDragEnd: () => void;
  onToggleFull: () => void;
}): JSX.Element {
  const start = (e: PointerEvent) => {
    e.preventDefault();
    let last = e.clientX;
    const move = (ev: PointerEvent) => {
      props.onDrag(ev.clientX - last);
      last = ev.clientX;
    };
    const up = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      props.onDragEnd();
    };
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
  };
  return (
    <div
      role="separator"
      aria-orientation="vertical"
      aria-label={props.side === 'left' ? 'Resize the left sidebar' : 'Resize the right sidebar'}
      title="Drag to resize; double-click for full width"
      class="group relative w-1 flex-none cursor-col-resize bg-bdr-subtle/40 transition-colors hover:bg-brand/50"
      data-testid={`task-details-${props.side}-resize-handle`}
      onPointerDown={start}
      onDblClick={() => props.onToggleFull()}
    />
  );
}

function ResizableShell(props: TaskDetailsShellProps): JSX.Element {
  let root: HTMLDivElement | undefined;
  const [left, setLeft] = createSignal(288);
  const [right, setRight] = createSignal(384);
  const [dragging, setDragging] = createSignal(false);
  const width = () => root?.clientWidth ?? 1440;
  const clamp = (w: number, other: number) =>
    Math.max(MIN_SIDEBAR, Math.min(w, width() - other - MIN_CENTER));
  const otherWidth = (side: 'left' | 'right') =>
    side === 'left'
      ? props.layout.isFilesVisible
        ? right()
        : 0
      : props.layout.isTaskListVisible
        ? left()
        : 0;
  const toggleFull = (side: 'left' | 'right') =>
    props.onExpandedChange?.(props.expanded === side ? null : side);
  // Dragging a sidebar past the centre's minimum widens it to the full width.
  const drag = (side: 'left' | 'right', dx: number) => {
    setDragging(true);
    if (props.expanded) return;
    const raw = side === 'left' ? left() + dx : right() - dx;
    if (raw > width() - otherWidth(side) - MIN_CENTER + 80) {
      props.onExpandedChange?.(side);
      return;
    }
    (side === 'left' ? setLeft : setRight)(clamp(raw, otherWidth(side)));
  };
  onMount(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && props.expanded && !e.defaultPrevented) {
        e.preventDefault();
        props.onExpandedChange?.(null);
      }
    };
    document.addEventListener('keydown', onKey);
    onCleanup(() => document.removeEventListener('keydown', onKey));
  });
  const sideStyle = (side: 'left' | 'right') => {
    const full = props.expanded === side;
    const hidden = props.expanded !== null && props.expanded !== undefined && !full;
    return {
      width: full ? '100%' : hidden ? '0px' : `${side === 'left' ? left() : right()}px`,
      transition: dragging() ? 'none' : 'width 160ms ease-out',
    };
  };
  const centerHidden = () => props.expanded === 'left' || props.expanded === 'right';
  return (
    <div
      ref={root}
      class={`flex h-full min-h-0 min-w-0 overflow-hidden bg-surface-page ${props.class ?? ''}`}
      data-testid={props.testId ?? 'task-details-shell'}
      data-expanded={props.expanded ?? undefined}
    >
      <Show when={props.layout.isTaskListVisible}>
        <aside
          class="@container flex flex-none flex-col overflow-hidden border-r border-bdr-subtle bg-surface-overlay"
          style={sideStyle('left')}
          data-testid="task-details-task-list-panel"
        >
          {props.taskList}
        </aside>
        <Show when={!props.expanded}>
          <ResizeHandle
            side="left"
            onDrag={dx => drag('left', dx)}
            onDragEnd={() => setDragging(false)}
            onToggleFull={() => toggleFull('left')}
          />
        </Show>
      </Show>

      <section
        class="flex min-w-0 flex-1 flex-col overflow-hidden bg-surface-overlay"
        classList={{ hidden: centerHidden() }}
        data-testid="task-details-activity-panel"
      >
        {props.center}
      </section>

      <Show when={props.layout.isFilesVisible}>
        <Show when={!props.expanded}>
          <ResizeHandle
            side="right"
            onDrag={dx => drag('right', dx)}
            onDragEnd={() => setDragging(false)}
            onToggleFull={() => toggleFull('right')}
          />
        </Show>
        <aside
          class="@container flex min-w-0 flex-none flex-col overflow-hidden bg-surface-page"
          style={sideStyle('right')}
          data-testid="task-details-files-panel"
        >
          {props.files}
        </aside>
      </Show>
    </div>
  );
}

function FixedShell(props: TaskDetailsShellProps): JSX.Element {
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
