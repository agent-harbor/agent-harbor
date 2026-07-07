/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TaskFeedTasksSection } from './TaskFeedTasksSection';
import type { TaskResponse } from '../../../lib/api';

vi.mock('@solidjs/router', () => ({
  useNavigate: () => vi.fn(),
}));

describe('TaskFeedTasksSection', () => {
  afterEach(() => {
    cleanup();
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
});
