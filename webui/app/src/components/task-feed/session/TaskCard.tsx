/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TaskCard — Dashboard card for active/completed/failed tasks.
 *
 * Shows progress, milestone, executive summary, timed activity,
 * and input-state color coding. Max-width 400px, auto-fill grid.
 */

import { Show, For, type JSX } from 'solid-js';

// =============================================================================
// Types
// =============================================================================

export type InputState = 'normal' | 'blocked' | 'feedback';

export interface ActivityLine {
  text: string;
  elapsed: string;
  type: 'thinking' | 'tool' | 'file_edit' | 'read';
}

export interface TaskCardProps {
  taskId: string;
  title: string;
  agentName: string;
  currentMilestone?: string;
  progress?: { completed: number; total: number };
  executiveSummary?: string;
  activity: ActivityLine[];
  inputState: InputState;
  feedbackPreview?: string;
  status: 'running' | 'paused' | 'completed' | 'failed' | 'queued';
  onClick?: () => void;
  onProgressClick?: () => void;
  onStop?: () => void;
}

// =============================================================================
// Constants
// =============================================================================

const TYPE_ICON: Record<ActivityLine['type'], string> = {
  thinking: '◐',
  tool: '$',
  file_edit: '±',
  read: '◎',
};

const TYPE_COLOR: Record<ActivityLine['type'], string> = {
  thinking: 'text-purple-400/80',
  tool: 'text-cyan-400/80',
  file_edit: 'text-green-400/80',
  read: 'text-blue-400/80',
};

// =============================================================================
// Component
// =============================================================================

export function TaskCard(props: TaskCardProps): JSX.Element {
  const isTerminal = () => props.status === 'completed' || props.status === 'failed';

  const borderClass = () => {
    if (props.inputState === 'blocked') return 'border-amber-500/25 bg-amber-500/[0.06]';
    if (props.inputState === 'feedback') return 'border-cyan-500/20 bg-cyan-500/[0.05]';
    if (props.status === 'failed')
      return 'border-white/[0.08] bg-white/[0.05] border-l-2 border-l-red-500/40';
    if (props.status === 'completed') return 'border-white/[0.06] bg-white/[0.03]';
    return 'border-white/[0.08] bg-white/[0.05]';
  };

  const pct = () => {
    if (!props.progress || props.progress.total === 0) return 0;
    return Math.round((props.progress.completed / props.progress.total) * 100);
  };

  return (
    <div
      class={`rounded-lg border px-4 py-3 transition-colors hover:border-white/[0.14] cursor-pointer ${borderClass()}`}
      style={{ ...(isTerminal() ? {} : { 'min-height': '120px' }) }}
      onClick={() => props.onClick?.()}
      data-testid={`task-card-${props.taskId}`}
    >
      {/* Title row */}
      <div class="flex items-start gap-2 mb-1.5">
        <Show
          when={props.status !== 'completed'}
          fallback={
            <svg
              class="w-4 h-4 text-emerald-400 flex-shrink-0 mt-0.5"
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
            class={`w-2 h-2 rounded-full flex-shrink-0 mt-1.5 ${
              props.status === 'running'
                ? 'bg-emerald-400 animate-pulse'
                : props.status === 'failed'
                  ? 'bg-red-400'
                  : props.status === 'paused'
                    ? 'bg-amber-400'
                    : 'bg-gray-500'
            }`}
          />
        </Show>
        <span class="text-[13px] font-semibold text-primary/90 leading-snug flex-1 line-clamp-2 tracking-[-0.01em]">
          {props.title}
        </span>
        <span class="text-[10px] text-white/30 flex-shrink-0 mt-0.5">{props.agentName}</span>
      </div>

      {/* Progress + milestone */}
      <Show when={props.progress}>
        <div class="flex items-center gap-2 mb-1.5 pl-4">
          <button
            onClick={e => {
              e.stopPropagation();
              props.onProgressClick?.();
            }}
            class="flex items-center gap-1.5 cursor-pointer group"
            title="View milestones & sessions"
          >
            <div class="w-16 h-1.5 bg-white/[0.06] rounded-full overflow-hidden group-hover:bg-white/[0.1] transition-colors">
              <div class="h-full bg-blue-400/60 rounded-full" style={{ width: `${pct()}%` }} />
            </div>
            <span class="text-[10px] text-gray-500 group-hover:text-gray-400 font-mono tabular-nums">
              {props.progress!.completed}/{props.progress!.total}
            </span>
          </button>
          <Show when={props.currentMilestone}>
            <span class="text-[10px] text-gray-500 truncate">· {props.currentMilestone}</span>
          </Show>
        </div>
      </Show>

      {/* Executive summary */}
      <Show when={props.executiveSummary}>
        <p class="text-[11px] text-gray-400 leading-relaxed mb-1.5 pl-4 truncate">
          {props.executiveSummary}
        </p>
      </Show>

      {/* Input state banner */}
      <Show when={props.inputState === 'blocked'}>
        <div class="flex items-center gap-1.5 mb-1.5 ml-4 px-2 py-1 rounded bg-amber-500/8 border border-amber-500/15">
          <span class="w-1.5 h-1.5 rounded-full bg-amber-400 animate-pulse" />
          <span class="text-[10px] text-amber-400 font-medium">Needs input</span>
          <Show when={props.feedbackPreview}>
            <span class="text-[10px] text-amber-300/60 truncate flex-1">
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>
      <Show when={props.inputState === 'feedback'}>
        <div class="flex items-center gap-1.5 mb-1.5 ml-4 px-2 py-1 rounded bg-cyan-500/8 border border-cyan-500/15">
          <span class="w-1.5 h-1.5 rounded-full bg-cyan-400" />
          <span class="text-[10px] text-cyan-400 font-medium">Feedback</span>
          <Show when={props.feedbackPreview}>
            <span class="text-[10px] text-cyan-300/60 truncate flex-1">
              — {props.feedbackPreview}
            </span>
          </Show>
        </div>
      </Show>

      {/* Activity */}
      <Show when={props.activity.length > 0}>
        <div class="mt-1.5 pl-4 space-y-0.5">
          <For each={props.activity.slice(0, 3)}>
            {line => (
              <div class="flex items-center gap-1.5 text-[10px] leading-snug">
                <span class={`w-3.5 text-center flex-shrink-0 font-mono ${TYPE_COLOR[line.type]}`}>
                  {TYPE_ICON[line.type]}
                </span>
                <span class="text-gray-400 truncate flex-1">{line.text}</span>
                <span class="text-gray-500 flex-shrink-0 font-mono tabular-nums w-8 text-right">
                  {line.elapsed}
                </span>
              </div>
            )}
          </For>
        </div>
      </Show>

      {/* Stop action */}
      <Show when={props.onStop && !isTerminal()}>
        <div class="flex justify-end mt-1.5">
          <button
            onClick={e => {
              e.stopPropagation();
              props.onStop?.();
            }}
            class="text-[10px] text-gray-300 hover:text-red-400 cursor-pointer px-2.5 py-0.5 rounded bg-white/[0.05] hover:bg-red-500/15 border border-white/[0.12] hover:border-red-500/25 transition-colors"
          >
            Stop
          </button>
        </div>
      </Show>
    </div>
  );
}

export default TaskCard;
