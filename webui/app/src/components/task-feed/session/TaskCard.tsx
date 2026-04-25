/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskCard — Redesigned dashboard card for active tasks.
 *
 * Shows: title, progress bar + current milestone, executive summary,
 * timed activity preview, input-state color coding.
 * Designed from scratch for the new dashboard layout.
 */

import { Show, For, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

export type InputState = 'normal' | 'blocked' | 'feedback';

export interface ActivityLine {
  text: string;
  /** How long ago, e.g., "2m", "30s", "1h" */
  elapsed: string;
  type: 'thinking' | 'tool' | 'file_edit' | 'read';
}

export interface TaskCardProps {
  taskId: string;
  title: string;
  agentName: string;
  /** Current milestone name */
  currentMilestone?: string;
  /** Progress: completed / total milestones */
  progress?: { completed: number; total: number };
  /** One-line executive summary (max 120 chars) */
  executiveSummary?: string;
  /** Last 3 activity lines with elapsed times */
  activity: ActivityLine[];
  /** Input state for color coding */
  inputState: InputState;
  /** Feedback question preview (when inputState is 'feedback' or 'blocked') */
  feedbackPreview?: string;
  /** Status */
  status: 'running' | 'paused' | 'completed' | 'failed' | 'queued';
  /** Click handlers */
  onClick?: () => void;
  onProgressClick?: () => void;
  onStop?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

const ACTIVITY_ICONS: Record<ActivityLine['type'], string> = {
  thinking: '◐',
  tool: '$',
  file_edit: '±',
  read: '◎',
};

const ACTIVITY_COLORS: Record<ActivityLine['type'], string> = {
  thinking: 'text-purple-400',
  tool: 'text-cyan-400',
  file_edit: 'text-green-400',
  read: 'text-blue-400',
};

// =============================================================================
// Component
// =============================================================================

export function TaskCard(props: TaskCardProps): JSX.Element {
  const borderClass = () => {
    switch (props.inputState) {
      case 'blocked':
        return 'border-amber-500/40 bg-amber-500/[0.03]';
      case 'feedback':
        return 'border-cyan-500/25 bg-cyan-500/[0.02]';
      default:
        return 'border-white/[0.06] bg-surface-page';
    }
  };

  const progressPercent = () => {
    if (!props.progress || props.progress.total === 0) return 0;
    return Math.round((props.progress.completed / props.progress.total) * 100);
  };

  const statusDot = () => {
    switch (props.status) {
      case 'running':
        return 'bg-green-400';
      case 'paused':
        return 'bg-yellow-400';
      case 'completed':
        return 'bg-green-400';
      case 'failed':
        return 'bg-red-400';
      case 'queued':
        return 'bg-gray-400';
      default:
        return 'bg-gray-400';
    }
  };

  return (
    <div
      class={`rounded-lg border p-3 transition-colors hover:border-white/[0.12] cursor-pointer ${borderClass()}`}
      style={{
        ...(props.status !== 'completed' && props.status !== 'failed'
          ? { 'min-height': '120px' }
          : {}),
      }}
      onClick={() => props.onClick?.()}
      data-testid={`task-card-${props.taskId}`}
    >
      {/* Row 1: Status indicator + Title + Agent */}
      <div class="flex items-center gap-2 mb-1.5">
        <Show
          when={props.status !== 'completed'}
          fallback={
            <svg
              class="w-3 h-3 text-green-400 flex-shrink-0"
              fill="none"
              stroke="currentColor"
              viewBox="0 0 24 24"
            >
              <path
                stroke-linecap="round"
                stroke-linejoin="round"
                stroke-width="2.5"
                d="M5 13l4 4L19 7"
              />
            </svg>
          }
        >
          <span
            class={`w-2 h-2 rounded-full flex-shrink-0 ${statusDot()} ${props.status === 'running' ? 'animate-pulse' : ''}`}
          />
        </Show>
        <span class="text-xs font-medium text-primary truncate flex-1">{props.title}</span>
        <span class="text-[9px] text-muted flex-shrink-0">{props.agentName}</span>
      </div>

      {/* Row 2: Progress bar + Current milestone */}
      <Show when={props.progress}>
        <div class="flex items-center gap-2 mb-1.5">
          <button
            onClick={e => {
              e.stopPropagation();
              props.onProgressClick?.();
            }}
            class="flex items-center gap-1.5 cursor-pointer group"
            title="View milestones & sessions"
          >
            <div class="w-16 h-1 bg-gray-800 rounded-full overflow-hidden group-hover:bg-gray-700 transition-colors">
              <div
                class="h-full bg-cyan-400 rounded-full transition-all"
                style={{ width: `${progressPercent()}%` }}
              />
            </div>
            <span class="text-[8px] text-muted group-hover:text-primary transition-colors">
              {props.progress!.completed}/{props.progress!.total}
            </span>
          </button>
          <Show when={props.currentMilestone}>
            <span class="text-[9px] text-secondary truncate">· {props.currentMilestone}</span>
          </Show>
        </div>
      </Show>

      {/* Row 3: Executive summary */}
      <Show when={props.executiveSummary}>
        <p class="text-[9px] text-muted leading-relaxed mb-1.5 truncate">
          {props.executiveSummary}
        </p>
      </Show>

      {/* Blocked/feedback indicator */}
      <Show when={props.inputState === 'blocked'}>
        <div class="flex items-center gap-1.5 mb-1.5 mx-0.5 px-1.5 py-1 rounded bg-amber-500/10 border border-amber-500/20">
          <span class="w-1.5 h-1.5 rounded-full bg-amber-400 animate-pulse" />
          <span class="text-[9px] text-amber-400 font-medium">Needs your input</span>
          <Show when={props.feedbackPreview}>
            <span class="text-[9px] text-amber-300/70 truncate flex-1">
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>
      <Show when={props.inputState === 'feedback'}>
        <div class="flex items-center gap-1.5 mb-1.5 mx-0.5 px-1.5 py-1 rounded bg-cyan-500/8 border border-cyan-500/15">
          <span class="w-1.5 h-1.5 rounded-full bg-cyan-400" />
          <span class="text-[9px] text-cyan-400 font-medium">Feedback requested</span>
          <Show when={props.feedbackPreview}>
            <span class="text-[9px] text-cyan-300/60 truncate flex-1">
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>

      {/* Activity preview with elapsed times */}
      <Show when={props.activity.length > 0}>
        <div class="space-y-0.5 mt-1">
          <For each={props.activity.slice(0, 3)}>
            {line => (
              <div class="flex items-center gap-1.5 text-[9px]">
                <span class={`flex-shrink-0 font-mono ${ACTIVITY_COLORS[line.type]}`}>
                  {ACTIVITY_ICONS[line.type]}
                </span>
                <span class="text-secondary truncate flex-1">{line.text}</span>
                <span class="text-[8px] text-muted flex-shrink-0 font-mono">{line.elapsed}</span>
              </div>
            )}
          </For>
        </div>
      </Show>

      {/* Actions */}
      <Show when={props.onStop && (props.status === 'running' || props.status === 'paused')}>
        <div class="flex justify-end mt-1.5">
          <button
            onClick={e => {
              e.stopPropagation();
              props.onStop?.();
            }}
            class="text-[9px] text-muted hover:text-red-400 cursor-pointer px-1.5 py-0.5 rounded hover:bg-red-500/10 transition-colors"
          >
            Stop
          </button>
        </div>
      </Show>
    </div>
  );
}

export default TaskCard;
