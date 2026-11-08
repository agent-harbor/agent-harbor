/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { For, Show, createMemo } from 'solid-js';
import { useNavigate } from '@solidjs/router';

import type { TaskResponse } from '../../../lib/api.js';
import {
  TaskCard,
  type ActivityLine,
  type CardSize,
  type TaskCardProps,
  type TaskPhase,
} from '../session/TaskCard';

type TaskFeedTasksSectionProps = {
  tasks: TaskResponse[];
};

type LoopStateRecord = {
  phase?: unknown;
  activeSessionId?: unknown;
  sessionIds?: unknown;
};

const ACTIVE_PHASES = new Set(['research', 'planning', 'implementation', 'review', 'completed']);

function asLoopStateRecord(value: unknown): LoopStateRecord {
  return value != null && typeof value === 'object' ? (value as LoopStateRecord) : {};
}

function taskPhase(task: TaskResponse): TaskPhase {
  const state = asLoopStateRecord(task.loop_state);
  const raw = typeof task.phase === 'string' ? task.phase : state.phase;
  const phase = typeof raw === 'string' ? raw.toLowerCase() : '';
  if (ACTIVE_PHASES.has(phase)) return phase as TaskPhase;
  if (task.status === 'completed') return 'completed';
  return 'implementation';
}

function taskCardStatus(task: TaskResponse): TaskCardProps['status'] {
  switch (task.status) {
    case 'running':
    case 'paused':
    case 'completed':
    case 'failed':
      return task.status;
    case 'pending':
      return 'queued';
    case 'cancelled':
      return 'failed';
    default:
      return 'queued';
  }
}

function compactTitle(prompt: string): string {
  const firstLine = prompt.replace(/\s+/g, ' ').trim();
  return firstLine.length > 140 ? `${firstLine.slice(0, 137)}...` : firstLine;
}

function formatElapsed(ms: number | undefined): string | undefined {
  if (ms == null || !Number.isFinite(ms) || ms < 0) return undefined;
  const seconds = Math.floor(ms / 1000);
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  const remainder = minutes % 60;
  return remainder > 0 ? `${hours}h ${remainder}m` : `${hours}h`;
}

function sessionIds(task: TaskResponse): string[] {
  const state = asLoopStateRecord(task.loop_state);
  if (!Array.isArray(state.sessionIds)) return [];
  return state.sessionIds.filter((value): value is string => typeof value === 'string');
}

/**
 * The sessions the listed tasks show: each task's `sessionIds` (the server
 * fills them in every task response, filtered to what the caller may see)
 * and its active session. The dashboard lists every other session beside
 * the tasks (`specs/WebUI-PRD.md`, "Sessions beside tasks").
 */
export function taskSessionIds(tasks: readonly TaskResponse[]): Set<string> {
  const ids = new Set<string>();
  for (const task of tasks) {
    for (const id of sessionIds(task)) ids.add(id);
    const active = asLoopStateRecord(task.loop_state).activeSessionId;
    if (typeof active === 'string') ids.add(active);
  }
  return ids;
}

function shortId(id: string | undefined): string {
  if (!id) return 'none';
  return id.length <= 8 ? id : id.slice(0, 8);
}

function taskActivity(task: TaskResponse): ActivityLine[] {
  const state = asLoopStateRecord(task.loop_state);
  const activeSessionId =
    typeof state.activeSessionId === 'string' ? state.activeSessionId : undefined;
  const ids = sessionIds(task);
  const phase = taskPhase(task);

  return [
    {
      type: 'thinking',
      text: `Phase: ${phase}`,
      elapsed: 'now',
    },
    {
      type: 'tool',
      text: `Strategy: ${task.loop_type}`,
      elapsed: `${task.iteration}`,
    },
    {
      type: 'read',
      text: `Sessions: ${task.session_count || ids.length} total, active ${shortId(activeSessionId)}`,
      elapsed: `${ids.length}`,
    },
  ];
}

function cardSizeForTaskCount(count: number): CardSize {
  if (count <= 1) return 'hero';
  if (count <= 3) return 'expanded';
  return 'compact';
}

function taskAgentLabel(task: TaskResponse): string {
  const sessionCount = task.session_count === 1 ? '1 session' : `${task.session_count} sessions`;
  return `${task.loop_type} · ${sessionCount}`;
}

function taskProgress(task: TaskResponse): TaskCardProps['progress'] | undefined {
  if (task.status === 'completed') {
    return { completed: 1, total: 1 };
  }
  if (task.iteration > 0) {
    return { completed: task.iteration, total: task.iteration + 1 };
  }
  return undefined;
}

export const TaskFeedTasksSection = (props: TaskFeedTasksSectionProps) => {
  const navigate = useNavigate();
  const sortedTasks = createMemo(() =>
    [...props.tasks].sort((a, b) => (a.created_at < b.created_at ? 1 : -1)),
  );
  const size = createMemo(() => cardSizeForTaskCount(sortedTasks().length));
  const taskCardProps = (task: TaskResponse): TaskCardProps => {
    const elapsed = formatElapsed(task.elapsed_ms);
    const progress = taskProgress(task);
    return {
      taskId: task.id,
      title: compactTitle(task.prompt),
      agentName: taskAgentLabel(task),
      status: taskCardStatus(task),
      phase: taskPhase(task),
      inputState: 'normal',
      activity: taskActivity(task),
      cardSize: size(),
      onClick: () => navigate(`/tasks/${task.id}`),
      ...(elapsed ? { elapsed } : {}),
      ...(progress ? { progress } : {}),
      ...(task.iteration > 0 ? { currentMilestone: `Iteration ${task.iteration + 1}` } : {}),
      ...(task.executive_summary ? { executiveSummary: task.executive_summary } : {}),
    };
  };

  return (
    <Show when={sortedTasks().length > 0}>
      <div class="mt-1">
        {/* The reviewed design's grid: as many columns as fit at 320px each; a single
            hero card takes the row. */}
        <ul
          role="list"
          class="grid items-start gap-3"
          style={{
            'grid-template-columns':
              size() === 'hero' ? '1fr' : 'repeat(auto-fill, minmax(320px, 1fr))',
          }}
        >
          <For each={sortedTasks()}>
            {task => (
              <li>
                <TaskCard {...taskCardProps(task)} />
              </li>
            )}
          </For>
        </ul>
      </div>
    </Show>
  );
};
