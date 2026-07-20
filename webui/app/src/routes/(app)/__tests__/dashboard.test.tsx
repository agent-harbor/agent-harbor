/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

const createAsyncMock = vi.hoisted(() => vi.fn());
const taskFeedPropsMock = vi.hoisted(() => vi.fn());

vi.mock('@solidjs/router', () => ({
  createAsync: createAsyncMock,
  useSearchParams: () => [{}],
}));

vi.mock('~/lib/api.js', () => ({
  apiClient: {
    listTasks: vi.fn(),
    listSessions: vi.fn(),
    listDrafts: vi.fn(),
    listAgents: vi.fn(),
  },
}));

vi.mock('../../../components/task-feed/TaskFeed', () => ({
  TaskFeed: (props: unknown) => {
    taskFeedPropsMock(props);
    return <div data-testid="task-feed" />;
  },
}));

import Dashboard from '../index.csr';

describe('Dashboard route', () => {
  beforeEach(() => {
    createAsyncMock.mockReset();
    taskFeedPropsMock.mockReset();
    createAsyncMock.mockReturnValue(() => undefined);
  });

  afterEach(() => {
    cleanup();
  });

  it('renders a loading state while session data is still pending', () => {
    render(() => (
      <MetaProvider>
        <Dashboard />
      </MetaProvider>
    ));

    expect(screen.getByTestId('dashboard-loading')).toBeTruthy();
    expect(screen.getByText('Loading sessions...')).toBeTruthy();
  });

  it('passes logical task API data to the task feed when dashboard data is ready', () => {
    const tasks = {
      tasks: [
        {
          id: 'task-loop-1',
          prompt: 'Run an issue-fixing dogfooding campaign until the Rust test suite is green',
          loop_type: 'CUSTOM',
          loop_state: {
            phase: 'implementation',
            activeSessionId: 'session-active-1',
            sessionIds: ['session-startup-1', 'session-active-1'],
          },
          iteration: 0,
          status: 'running',
          workspace_path: '/workspaces/agent-harbor',
          session_count: 2,
          created_at: '2026-07-05T01:55:13Z',
          updated_at: '2026-07-05T02:00:13Z',
          links: {
            self: '/api/v1/tasks/task-loop-1',
            sessions: '/api/v1/tasks/task-loop-1/sessions',
            events: '/api/v1/tasks/task-loop-1/events',
          },
          phase: 'implementation',
          elapsed_ms: 300000,
        },
      ],
      total: 1,
    };
    const sessions = {
      items: [
        {
          id: 'session-active-1',
          prompt: 'Implementation agent session',
          status: 'running',
          createdAt: '2026-07-05T01:55:20Z',
        },
      ],
      total: 1,
    };
    const drafts = [
      {
        id: 'draft-1',
        prompt: 'New task',
        repo: { mode: 'git', url: '', branch: 'main' },
        agents: [],
        runtime: { type: 'devcontainer' },
        delivery: { mode: 'pr' },
        createdAt: '2026-07-05T01:55:00Z',
        updatedAt: '2026-07-05T01:55:00Z',
      },
    ];

    createAsyncMock
      .mockReturnValueOnce(() => tasks)
      .mockReturnValueOnce(() => sessions)
      .mockReturnValueOnce(() => drafts)
      .mockReturnValueOnce(() => ({
        items: [
          { type: 'codex', versions: ['latest'] },
          { type: 'claude-code', versions: ['latest'] },
        ],
      }));

    render(() => (
      <MetaProvider>
        <Dashboard />
      </MetaProvider>
    ));

    expect(screen.getByTestId('task-feed')).toBeTruthy();
    expect(taskFeedPropsMock).toHaveBeenCalledTimes(1);
    expect(taskFeedPropsMock).toHaveBeenCalledWith(
      expect.objectContaining({
        initialTasks: tasks,
        initialSessions: sessions,
        initialDrafts: drafts,
        availableModels: ['Codex latest', 'Claude-code latest'],
      }),
    );
  });
});
