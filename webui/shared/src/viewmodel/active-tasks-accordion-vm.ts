/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Active Tasks Accordion ViewModel
 *
 * Pure presentation model shared by editor sidebars. It accepts task/session
 * projections plus optional session events and exposes stable ordering and
 * counts for an accordion-style active task list.
 */

import type { SessionEvent } from '../api.js';

export type ActiveTaskBucket = 'blocked' | 'running' | 'queued' | 'completed';

export interface ActiveTasksAccordionSessionInput {
  sessionId: string;
  status: string;
  events?: SessionEvent[];
}

export interface ActiveTasksAccordionTaskInput {
  taskId: string;
  title: string;
  sessions: ActiveTasksAccordionSessionInput[];
  updatedAt?: string;
}

export interface ActiveTasksAccordionCounts {
  blocked: number;
  running: number;
  queued: number;
  completed: number;
  total: number;
}

export interface ActiveTasksAccordionItem {
  taskId: string;
  title: string;
  status: ActiveTaskBucket;
  agentCount: number;
  sessionCount: number;
  sessionIds: string[];
  updatedAt: string;
  counts: ActiveTasksAccordionCounts;
}

export interface ActiveTasksAccordionConfig {
  tasks: ActiveTasksAccordionTaskInput[];
}

const STATUS_PRIORITY: Record<ActiveTaskBucket, number> = {
  blocked: 0,
  running: 1,
  queued: 2,
  completed: 3,
};

const BLOCKED_STATUSES = new Set([
  'blocked',
  'feedback_required',
  'input_required',
  'needs_input',
  'paused',
  'waiting_for_input',
]);

const RUNNING_STATUSES = new Set(['provisioning', 'running', 'pausing', 'resuming', 'stopping']);

const QUEUED_STATUSES = new Set(['pending', 'queued']);
// `finished` (work ended, resources still held) and `reclaimed` (resources
// released) are the resource-axis terminal states added in M3 of
// `milestones/2026-10-01-agentic-ux-improvements.milestones.org`. Both are
// terminal; a status missing from a terminal list is a session the UI treats as
// still going for ever. Mirrors `SessionStatus::is_terminal`
// (`crates/ah-rest-api-contract/src/types.rs`).
const COMPLETED_STATUSES = new Set([
  'completed',
  'failed',
  'cancelled',
  'stopped',
  'interrupted',
  'finished',
  'reclaimed',
]);

function eventTimestamp(event: SessionEvent): number {
  const record = event as unknown as Record<string, unknown>;
  const ts = record['ts'];
  if (typeof ts === 'string') {
    const parsed = Date.parse(ts);
    return Number.isFinite(parsed) ? parsed : 0;
  }
  const timestamp = record['timestamp'];
  return typeof timestamp === 'number' ? timestamp : 0;
}

function statusFromEvent(event: SessionEvent): string | undefined {
  const record = event as unknown as Record<string, unknown>;
  if (record['type'] !== 'status' || typeof record['status'] !== 'string') {
    return undefined;
  }
  return record['status'];
}

function eventIndicatesBlocked(event: SessionEvent): boolean {
  const type = (event as unknown as Record<string, unknown>)['type'];
  // `agent_question` (AQA M6): a synchronous blocking question parks the session
  // (agent STOPPED). It buckets into `blocked` like an awaiting-input point,
  // ahead of async feedback — so a session stopped on an unanswered question
  // routes to the Input-Required inbox blocked bucket (inbox-on-stop).
  return (
    type === 'feedback_request' ||
    type === 'input_required' ||
    type === 'permission_request' ||
    type === 'agent_question'
  );
}

export function bucketForStatus(status: string): ActiveTaskBucket {
  const normalized = status.trim().toLowerCase();
  if (BLOCKED_STATUSES.has(normalized)) return 'blocked';
  if (RUNNING_STATUSES.has(normalized)) return 'running';
  if (QUEUED_STATUSES.has(normalized)) return 'queued';
  if (COMPLETED_STATUSES.has(normalized)) return 'completed';
  return 'running';
}

export function bucketForSession(session: ActiveTasksAccordionSessionInput): ActiveTaskBucket {
  let latestStatus = session.status;
  let latestStatusTimestamp = -1;
  for (const event of session.events ?? []) {
    if (eventIndicatesBlocked(event)) {
      return 'blocked';
    }
    const status = statusFromEvent(event);
    if (status === undefined) {
      continue;
    }
    const timestamp = eventTimestamp(event);
    if (timestamp >= latestStatusTimestamp) {
      latestStatus = status;
      latestStatusTimestamp = timestamp;
    }
  }
  return bucketForStatus(latestStatus);
}

export function bucketForTask(task: ActiveTasksAccordionTaskInput): ActiveTaskBucket {
  const sessionBuckets = task.sessions.map(bucketForSession);
  if (sessionBuckets.includes('blocked')) return 'blocked';
  if (sessionBuckets.includes('running')) return 'running';
  if (sessionBuckets.includes('queued')) return 'queued';
  return 'completed';
}

function emptyCounts(): ActiveTasksAccordionCounts {
  return {
    blocked: 0,
    running: 0,
    queued: 0,
    completed: 0,
    total: 0,
  };
}

function increment(counts: ActiveTasksAccordionCounts, bucket: ActiveTaskBucket): void {
  counts[bucket] += 1;
  counts.total += 1;
}

function latestEventIso(task: ActiveTasksAccordionTaskInput): string {
  let latest = Date.parse(task.updatedAt ?? '');
  for (const session of task.sessions) {
    for (const event of session.events ?? []) {
      latest = Math.max(latest, eventTimestamp(event));
    }
  }
  if (!Number.isFinite(latest) || latest <= 0) {
    return task.updatedAt ?? new Date(0).toISOString();
  }
  return new Date(latest).toISOString();
}

export class ActiveTasksAccordionVM {
  private _tasks: ActiveTasksAccordionTaskInput[];

  constructor(config: ActiveTasksAccordionConfig) {
    this._tasks = config.tasks.map(task => ({
      ...task,
      sessions: task.sessions.map(session => ({
        ...session,
        events: [...(session.events ?? [])],
      })),
    }));
  }

  get items(): ActiveTasksAccordionItem[] {
    const items = this._tasks.map(task => {
      const counts = emptyCounts();
      for (const session of task.sessions) {
        increment(counts, bucketForSession(session));
      }
      const status = bucketForTask(task);
      return {
        taskId: task.taskId,
        title: task.title,
        status,
        agentCount: task.sessions.length,
        sessionCount: task.sessions.length,
        sessionIds: task.sessions.map(session => session.sessionId),
        updatedAt: latestEventIso(task),
        counts,
      };
    });

    return items.sort((left, right) => {
      const priority = STATUS_PRIORITY[left.status] - STATUS_PRIORITY[right.status];
      if (priority !== 0) return priority;
      const time = Date.parse(right.updatedAt) - Date.parse(left.updatedAt);
      if (time !== 0) return time;
      return left.title.localeCompare(right.title);
    });
  }

  get counts(): ActiveTasksAccordionCounts {
    const counts = emptyCounts();
    for (const task of this._tasks) {
      increment(counts, bucketForTask(task));
    }
    return counts;
  }

  applySessionEvent(taskId: string, sessionId: string, event: SessionEvent): void {
    const task = this._tasks.find(candidate => candidate.taskId === taskId);
    if (!task) {
      return;
    }
    let session = task.sessions.find(candidate => candidate.sessionId === sessionId);
    if (!session) {
      session = { sessionId, status: 'queued', events: [] };
      task.sessions.push(session);
    }
    session.events = [...(session.events ?? []), event];
  }
}
