/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskListItem — Compact single-line task entry for the task history sidebar.
 *
 * Renders a task as a compact row: status dot + truncated prompt. With
 * milestone progress the dot is a small pie (`ProgressDot`): the state's colour,
 * the part done a brighter wedge, so the row stays one line (operator,
 * 2026-11-18). Used in the collapsible left sidebar of the 3-column Task
 * Details layout and in the home tree.
 */

import { Show, type JSX } from 'solid-js';

import type { SessionHandleDisplay } from '../../lib/session-handle.js';
import type { CompactCostChip } from '../../viewmodel/watch-stream-vm.js';
import { ProgressDot, progressDotTone, type ProgressDotTone } from './ProgressDot.js';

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

interface StatusStyle {
  tone: ProgressDotTone;
  pulse?: boolean;
  label: string;
}

/** The label and pulse of a status; its colour is the shared status tone's. */
const STATUS_STYLES: Record<string, Omit<StatusStyle, 'tone'>> = {
  running: { pulse: true, label: 'Running' },
  completed: { label: 'Done' },
  failed: { label: 'Failed' },
  queued: { label: 'Queued' },
  paused: { label: 'Paused' },
  stopping: { label: 'Stopping' },
  cancelled: { label: 'Cancelled' },
  provisioning: { pulse: true, label: 'Starting' },
};

export function TaskListItem(props: TaskListItemProps): JSX.Element {
  const statusStyle = (): StatusStyle => ({
    ...(STATUS_STYLES[props.status] ?? { label: 'Queued' }),
    tone: progressDotTone(props.status),
  });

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
        <ProgressDot
          tone={statusStyle().tone}
          fraction={props.progressPercent != null ? props.progressPercent / 100 : undefined}
          pulse={statusStyle().pulse === true && props.progressPercent == null}
          title={
            props.progressPercent != null
              ? `${statusStyle().label} · ${props.progressLabel ?? `${Math.round(props.progressPercent)}% done`}`
              : statusStyle().label
          }
          testId={`task-list-item-status-${props.sessionId}`}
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
    </button>
  );
}

export default TaskListItem;
