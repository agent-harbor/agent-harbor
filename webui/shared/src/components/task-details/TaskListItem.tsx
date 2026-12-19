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
import { format, t } from '../../l10n';
import {
  ProgressDot,
  progressDotTone,
  stateWithPercentDone,
  toneLabel,
  type ProgressDotTone,
} from './ProgressDot.js';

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
   * The session's compact cost chip (M12a; WUI-AREQ1: its cost, in subscription-equivalent
   * dollars by default): the figure alone, no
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
function statusStyleOf(status: string): Omit<StatusStyle, 'tone'> {
  switch (status) {
    case 'running':
      return { pulse: true, label: toneLabel('running') };
    case 'completed':
      return { label: toneLabel('done') };
    case 'failed':
      return { label: toneLabel('failed') };
    case 'paused':
      return { label: toneLabel('paused') };
    case 'stopping':
      return { label: format(t({ ctx: 'session state' })`Stopping`) };
    case 'cancelled':
      return { label: toneLabel('cancelled') };
    case 'provisioning':
      return { pulse: true, label: toneLabel('starting') };
    default:
      // `queued`, and a status this list does not know.
      return { label: format(t({ ctx: 'session state' })`Queued`) };
  }
}

/** The status dot's tooltip: the state, and the progress when there is some. */
function statusTitle(state: string, percent: number | undefined, progress: string | undefined) {
  if (percent == null) return state;
  if (progress === undefined) return stateWithPercentDone(state, Math.round(percent));
  return format(
    t({
      comment:
        'state: a session state such as Running; progress: a short progress label such as "2/5 milestones"',
    })`${state} · ${progress}`,
  );
}

export function TaskListItem(props: TaskListItemProps): JSX.Element {
  const statusStyle = (): StatusStyle => ({
    ...statusStyleOf(props.status),
    tone: progressDotTone(props.status),
  });

  return (
    <button
      onClick={() => props.onClick?.(props.sessionId)}
      class={`
        w-full text-start px-3 py-2 rounded-lg
        transition-colors duration-fast cursor-pointer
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
          title={statusTitle(statusStyle().label, props.progressPercent, props.progressLabel)}
          testId={`task-list-item-status-${props.sessionId}`}
        />
        <span
          class={`
            text-xs font-mono truncate
            ${props.isSelected ? 'text-primary' : 'text-secondary'}
          `}
          dir="auto"
        >
          {props.prompt}
        </span>
        <Show when={props.agentName}>
          <span class="chip chip-neutral" data-testid={`task-list-item-agent-${props.sessionId}`}>
            {props.agentName}
          </span>
        </Show>
        <Show when={props.costChip}>
          {chip => (
            <span
              class="flex-shrink-0 font-mono text-[10px] text-muted"
              data-testid={`task-list-item-cost-${props.sessionId}`}
              aria-label={chip().ariaLabel}
              title={chip().title}
            >
              {chip().text}
            </span>
          )}
        </Show>
      </div>

      <Show when={props.handle}>
        {handle => (
          <div
            class={`ms-4 mt-0.5 truncate font-mono text-[10px] text-muted ${
              handle().superseded ? 'line-through opacity-70' : ''
            }`}
            title={handle().text}
            dir="ltr"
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
