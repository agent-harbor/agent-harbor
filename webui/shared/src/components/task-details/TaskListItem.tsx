/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskListItem — Compact single-line task entry for the task history sidebar.
 *
 * Renders a task as a compact row: status dot + truncated prompt + optional
 * progress bar. Used in the collapsible left sidebar of the 3-column Task
 * Details layout.
 */

import { Show, type JSX } from 'solid-js';

import type { SessionHandleDisplay } from '../../lib/session-handle.js';
import type { CompactCostChip } from '../../viewmodel/watch-stream-vm.js';

export interface TaskListItemProps {
  /** Unique session identifier */
  sessionId: string;
  /** Task prompt (will be truncated) */
  prompt: string;
  /** Session status */
  status:
    | 'running'
    | 'completed'
    | 'failed'
    | 'queued'
    | 'paused'
    | 'stopping'
    | 'cancelled'
    | 'provisioning';
  /** Whether this is the currently viewed task */
  isSelected?: boolean;
  /** Milestone progress percentage (0-100), if available */
  progressPercent?: number;
  /** Short progress label (e.g., "2/5 milestones") */
  progressLabel?: string;
  /** Agent software label, when known */
  agentName?: string;
  /** The handle the server sent, shown as a second muted line (WSID-AREQ1). */
  handle?: SessionHandleDisplay;
  /**
   * The session's compact cost chip (M12a; WUI-AREQ1 exception): the figure alone, no
   * rate and no popup. Absent or `null` when the session's list item has no `cost`.
   */
  costChip?: CompactCostChip | null;
  /** Callback when clicked */
  onClick?: (sessionId: string) => void;
}

const DEFAULT_STYLE = { dot: 'bg-status-neutral', label: 'Queued' };

const STATUS_STYLES: Record<string, { dot: string; label: string }> = {
  running: { dot: 'bg-status-active animate-pulse', label: 'Running' },
  completed: { dot: 'bg-status-success', label: 'Done' },
  failed: { dot: 'bg-status-error', label: 'Failed' },
  queued: DEFAULT_STYLE,
  paused: { dot: 'bg-status-warning', label: 'Paused' },
  stopping: { dot: 'bg-status-warning', label: 'Stopping' },
  cancelled: { dot: 'bg-status-neutral', label: 'Cancelled' },
  provisioning: { dot: 'bg-brand animate-pulse', label: 'Starting' },
};

export function TaskListItem(props: TaskListItemProps): JSX.Element {
  const statusStyle = () => STATUS_STYLES[props.status] ?? DEFAULT_STYLE;

  return (
    <button
      onClick={() => props.onClick?.(props.sessionId)}
      class={`
        w-full text-left px-3 py-2 rounded-lg
        transition-colors duration-150 cursor-pointer
        ${
          props.isSelected
            ? 'bg-surface-hover border border-brand/30'
            : 'hover:bg-surface-hover/50 border border-transparent'
        }
      `}
      title={props.prompt}
      data-testid={`task-list-item-${props.sessionId}`}
      aria-current={props.isSelected ? 'page' : undefined}
    >
      {/* Main row: status dot + prompt */}
      <div class="flex items-center gap-2 min-w-0">
        <span
          class={`w-2 h-2 rounded-full flex-shrink-0 ${statusStyle().dot}`}
          title={statusStyle().label}
        />
        <span
          class={`
            text-xs font-mono truncate
            ${props.isSelected ? 'text-primary' : 'text-secondary'}
          `}
        >
          {props.prompt}
        </span>
        <Show when={props.agentName}>
          <span
            class="flex-shrink-0 rounded border border-bdr-subtle bg-surface-hover px-1.5 py-0.5 text-[9px] font-medium uppercase tracking-wide text-muted"
            data-testid={`task-list-item-agent-${props.sessionId}`}
          >
            {props.agentName}
          </span>
        </Show>
        <Show when={props.costChip}>
          {chip => (
            <span
              class="flex-shrink-0 font-mono text-[10px] text-muted"
              data-testid={`task-list-item-cost-${props.sessionId}`}
              aria-label={chip().ariaLabel}
            >
              {chip().text}
            </span>
          )}
        </Show>
      </div>

      <Show when={props.handle}>
        {handle => (
          <div
            class={`ml-4 mt-0.5 truncate font-mono text-[10px] text-muted ${
              handle().superseded ? 'line-through opacity-70' : ''
            }`}
            title={handle().text}
            data-testid={`task-list-item-handle-${props.sessionId}`}
          >
            {handle().text}
          </div>
        )}
      </Show>

      {/* Progress bar (shown for running tasks with milestone data) */}
      <Show when={props.progressPercent != null}>
        <div class="mt-1.5 ml-4">
          <div class="flex items-center gap-2">
            <div class="flex-1 h-1 rounded-full bg-surface-hover overflow-hidden">
              <div
                class="h-full rounded-full bg-brand transition-all duration-500"
                style={{ width: `${props.progressPercent}%` }}
              />
            </div>
            <Show when={props.progressLabel}>
              <span class="text-[9px] text-muted whitespace-nowrap">{props.progressLabel}</span>
            </Show>
          </div>
        </div>
      </Show>
    </button>
  );
}

export default TaskListItem;
