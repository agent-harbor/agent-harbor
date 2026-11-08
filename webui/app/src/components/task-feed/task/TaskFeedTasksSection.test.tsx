/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TaskFeedTasksSection, taskSessionIds } from './TaskFeedTasksSection';
import type { TaskResponse } from '../../../lib/api';

const navigateMock = vi.hoisted(() => vi.fn());

vi.mock('@solidjs/router', () => ({
  useNavigate: () => navigateMock,
}));

describe('TaskFeedTasksSection', () => {
  afterEach(() => {
    cleanup();
    navigateMock.mockClear();
  });

  it('renders loop task metadata from the logical task API response', () => {
    const task: TaskResponse = {
      id: 'task-loop-1',
      prompt: 'Run an issue-fixing dogfooding campaign until the Rust test suite is green',
      loop_type: 'CUSTOM',
      loop_state: {
        phase: 'implementation',
        activeSessionId: 'f2055644-8c76-4c12-9011-b761d901f528',
        sessionIds: [
          'f2055644-8c76-4c12-9011-b761d901f528',
          '5309e874-8c6f-429e-acbb-3aaa066c8cf1',
        ],
      },
      iteration: 0,
      status: 'running',
      workspace_path: '/workspaces/agent-harbor',
      session_count: 2,
      created_at: '2026-07-04T19:03:46Z',
      updated_at: '2026-07-04T19:04:46Z',
      links: {
        self: '/api/v1/tasks/task-loop-1',
        sessions: '/api/v1/tasks/task-loop-1/sessions',
        events: '/api/v1/tasks/task-loop-1/events',
      },
      phase: 'implementation',
      executive_summary: 'Working through the current high-priority failure cluster',
      elapsed_ms: 120000,
    };

    render(() => <TaskFeedTasksSection tasks={[task]} />);

    expect(screen.getByTestId('task-card-task-loop-1')).toBeTruthy();
    expect(screen.getByText('Implementation')).toBeTruthy();
    expect(screen.getByText('CUSTOM · 2 sessions')).toBeTruthy();
    expect(
      screen.getByText('Working through the current high-priority failure cluster'),
    ).toBeTruthy();
    expect(screen.getByText('Strategy: CUSTOM')).toBeTruthy();
    expect(screen.getByText('Sessions: 2 total, active f2055644')).toBeTruthy();
  });

  it('renders failed loop task cards as keyboard-openable controls with visible status', () => {
    const task: TaskResponse = {
      id: 'task-loop-failed',
      prompt:
        'Read the campaign context and keep fixing failing Rust tests until the suite is green',
      loop_type: 'CUSTOM',
      loop_state: {
        phase: 'implementation',
        activeSessionId: null,
        sessionIds: [
          'f57229c8-9f0e-4abe-9007-9c15f3351930',
          'b9692c4c-fe8b-4951-b2ac-07d956819dff',
        ],
      },
      iteration: 0,
      status: 'failed',
      workspace_path: '/workspaces/agent-harbor',
      session_count: 2,
      created_at: '2026-07-07T19:03:46Z',
      updated_at: '2026-07-07T19:08:46Z',
      links: {
        self: '/api/v1/tasks/task-loop-failed',
        sessions: '/api/v1/tasks/task-loop-failed/sessions',
        events: '/api/v1/tasks/task-loop-failed/events',
      },
      phase: 'implementation',
      elapsed_ms: 300000,
    };

    render(() => <TaskFeedTasksSection tasks={[task]} />);

    const card = screen.getByRole('button', {
      name: /open task failed: read the campaign context/i,
    });
    expect(card).toHaveAttribute('tabindex', '0');
    expect(screen.getByLabelText('Status: Failed')).toHaveTextContent('Failed');
    expect(screen.getByText('CUSTOM · 2 sessions')).toBeTruthy();

    card.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
    expect(navigateMock).toHaveBeenLastCalledWith('/tasks/task-loop-failed');

    card.dispatchEvent(new KeyboardEvent('keydown', { key: ' ', bubbles: true }));
    expect(navigateMock).toHaveBeenCalledTimes(2);
  });
});

describe('taskSessionIds', () => {
  const task = (id: string, loopState: unknown): TaskResponse =>
    ({
      id,
      prompt: id,
      loop_type: 'ONE_OFF',
      loop_state: loopState,
      iteration: 0,
      status: 'running',
      session_count: 0,
      created_at: '2026-11-05T10:00:00Z',
      updated_at: '2026-11-05T10:00:00Z',
      links: { self: '', sessions: '', events: '' },
    }) as unknown as TaskResponse;

  it('names every session the listed tasks show, and nothing else', () => {
    // The server lists each task's sessions in its loop state; a session no
    // task names (a direct session another machine registered, a CLI
    // session) is listed on the dashboard beside the tasks.
    const ids = taskSessionIds([
      task('t1', { activeSessionId: 's1', sessionIds: ['s1', 's2'] }),
      task('t2', { activeSessionId: 's3' }),
      task('t3', null),
    ]);
    expect([...ids].sort()).toEqual(['s1', 's2', 's3']);
  });
});
