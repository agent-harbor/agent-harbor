/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  ActiveTasksAccordionVM,
  bucketForSession,
  bucketForStatus,
  type ActiveTasksAccordionTaskInput,
} from './active-tasks-accordion-vm.js';
import type { SessionEvent } from '../api.js';

function statusEvent(sessionId: string, status: string, ts: string): SessionEvent {
  return {
    type: 'status',
    sessionId,
    status,
    ts,
  } as SessionEvent;
}

function task(
  taskId: string,
  title: string,
  status: string,
  updatedAt: string,
  events: SessionEvent[] = [],
): ActiveTasksAccordionTaskInput {
  return {
    taskId,
    title,
    updatedAt,
    sessions: [{ sessionId: `${taskId}-session`, status, events }],
  };
}

describe('ActiveTasksAccordionVM', () => {
  it('orders blocked, running, queued, then completed and exposes accurate task counts', () => {
    const vm = new ActiveTasksAccordionVM({
      tasks: [
        task('completed-task', 'Completed task', 'completed', '2026-05-14T10:00:00.000Z'),
        task('queued-task', 'Queued task', 'queued', '2026-05-14T10:01:00.000Z'),
        task('running-task', 'Running task', 'running', '2026-05-14T10:02:00.000Z'),
        task('blocked-task', 'Blocked task', 'running', '2026-05-14T10:03:00.000Z', [
          statusEvent('blocked-task-session', 'running', '2026-05-14T10:03:00.000Z'),
          statusEvent('blocked-task-session', 'blocked', '2026-05-14T10:04:00.000Z'),
        ]),
      ],
    });

    expect(vm.items.map(item => item.taskId)).toEqual([
      'blocked-task',
      'running-task',
      'queued-task',
      'completed-task',
    ]);
    expect(vm.items.map(item => item.status)).toEqual([
      'blocked',
      'running',
      'queued',
      'completed',
    ]);
    expect(vm.counts).toEqual({
      blocked: 1,
      running: 1,
      queued: 1,
      completed: 1,
      total: 4,
    });
  });

  it('counts sessions inside each task item by bucket', () => {
    const vm = new ActiveTasksAccordionVM({
      tasks: [
        {
          taskId: 'mixed-task',
          title: 'Mixed task',
          updatedAt: '2026-05-14T10:00:00.000Z',
          sessions: [
            { sessionId: 's1', status: 'completed' },
            { sessionId: 's2', status: 'queued' },
            { sessionId: 's3', status: 'running' },
          ],
        },
      ],
    });

    expect(vm.items[0]?.status).toBe('running');
    expect(vm.items[0]?.agentCount).toBe(3);
    expect(vm.items[0]?.counts).toEqual({
      blocked: 0,
      running: 1,
      queued: 1,
      completed: 1,
      total: 3,
    });
  });

  it('updates ordering when a streamed session event changes status', () => {
    const vm = new ActiveTasksAccordionVM({
      tasks: [
        task('task-a', 'Task A', 'completed', '2026-05-14T10:00:00.000Z'),
        task('task-b', 'Task B', 'queued', '2026-05-14T10:00:00.000Z'),
      ],
    });

    vm.applySessionEvent(
      'task-a',
      'task-a-session',
      statusEvent('task-a-session', 'running', '2026-05-14T10:05:00.000Z'),
    );
    vm.applySessionEvent(
      'task-b',
      'task-b-session',
      statusEvent('task-b-session', 'blocked', '2026-05-14T10:06:00.000Z'),
    );

    expect(vm.items.map(item => [item.taskId, item.status])).toEqual([
      ['task-b', 'blocked'],
      ['task-a', 'running'],
    ]);
    expect(vm.counts).toEqual({
      blocked: 1,
      running: 1,
      queued: 0,
      completed: 0,
      total: 2,
    });
  });

  it('classifies known raw statuses defensively', () => {
    expect(bucketForStatus('paused')).toBe('blocked');
    expect(bucketForStatus('provisioning')).toBe('running');
    expect(bucketForStatus('pending')).toBe('queued');
    expect(bucketForStatus('failed')).toBe('completed');
    expect(bucketForSession({ sessionId: 's', status: 'running' })).toBe('running');
  });
});
