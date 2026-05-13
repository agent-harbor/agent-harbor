/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import type { TaskSessionInfo } from '~/lib/api';
import { resolveSelectedLeafSessionId } from '../task-details-session-resolution-vm';

function session(overrides: Partial<TaskSessionInfo> & { id: string }): TaskSessionInfo {
  return {
    status: 'running',
    started_at: '2026-05-13T10:00:00Z',
    ...overrides,
  };
}

describe('test_task_details_selected_leaf_session_resolution', () => {
  it('uses the root session when the task only has one root session', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'task-1',
        sessions: [session({ id: 'root-session' })],
      }),
    ).toBe('root-session');
  });

  it('walks from a route session id to its single leaf descendant', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'root-session',
        sessions: [
          session({ id: 'root-session' }),
          session({ id: 'implementation-leaf', parentSessionIds: ['root-session'] }),
        ],
      }),
    ).toBe('implementation-leaf');
  });

  it('honors a selected leaf in a multi-leaf task graph', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'task-1',
        selectedSessionId: 'review-leaf',
        sessions: [
          session({ id: 'root-session' }),
          session({ id: 'implementation-leaf', parentSessionIds: ['root-session'] }),
          session({ id: 'review-leaf', parentSessionIds: ['root-session'] }),
        ],
      }),
    ).toBe('review-leaf');
  });

  it('does not use the task id or stale selection as a session id', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'task-1',
        selectedSessionId: 'deleted-session',
        sessions: [
          session({ id: 'root-session', status: 'completed' }),
          session({
            id: 'older-completed-leaf',
            parentSessionIds: ['root-session'],
            status: 'completed',
            started_at: '2026-05-13T10:01:00Z',
          }),
          session({
            id: 'active-leaf',
            parentSessionIds: ['root-session'],
            status: 'running',
            started_at: '2026-05-13T10:02:00Z',
          }),
        ],
      }),
    ).toBe('active-leaf');
  });

  it('treats compaction continuations as leaf descendants of their source session', () => {
    expect(
      resolveSelectedLeafSessionId({
        taskId: 'root-session',
        sessions: [
          session({ id: 'root-session', status: 'completed' }),
          session({
            id: 'root-session-continuation',
            continuesFrom: 'root-session',
            status: 'running',
            started_at: '2026-05-13T10:03:00Z',
          }),
        ],
      }),
    ).toBe('root-session-continuation');
  });
});
