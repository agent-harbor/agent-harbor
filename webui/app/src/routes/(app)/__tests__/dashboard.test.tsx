/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

const createAsyncMock = vi.hoisted(() => vi.fn());
const taskFeedPropsMock = vi.hoisted(() => vi.fn());
const setSearchParamsMock = vi.hoisted(() => vi.fn());
const platformUserMock = vi.hoisted(() => vi.fn());
const platformActiveTeamMock = vi.hoisted(() => vi.fn());
const selectTeamMock = vi.hoisted(() => vi.fn());
const listTasksMock = vi.hoisted(() => vi.fn());
const listSessionsMock = vi.hoisted(() => vi.fn());

vi.mock('@solidjs/router', () => ({
  createAsync: createAsyncMock,
  // The server-rendered variant's data functions are defined with `cache` when
  // the services module loads; this test never calls them.
  cache: (fn: unknown) => fn,
  useSearchParams: () => [{}, setSearchParamsMock],
}));

vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    user: platformUserMock,
    activeTeam: platformActiveTeamMock,
    selectTeam: selectTeamMock,
  }),
}));

vi.mock('~/lib/api.js', () => ({
  apiClient: {
    listTasks: listTasksMock,
    listSessions: listSessionsMock,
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

import Dashboard from '../dashboard.csr';

describe('Dashboard route', () => {
  beforeEach(() => {
    createAsyncMock.mockReset();
    taskFeedPropsMock.mockReset();
    setSearchParamsMock.mockReset();
    platformUserMock.mockReset().mockReturnValue(null);
    platformActiveTeamMock.mockReset().mockReturnValue(undefined);
    selectTeamMock.mockReset().mockReturnValue(false);
    listTasksMock.mockReset();
    listSessionsMock.mockReset();
    createAsyncMock.mockReturnValue(() => undefined);
  });

  it('renders only live explicit teams and selects a non-default team', () => {
    platformActiveTeamMock.mockReturnValue('11111111-1111-4111-8111-111111111111');
    selectTeamMock.mockImplementation(teamId =>
      ['11111111-1111-4111-8111-111111111111', '22222222-2222-4222-8222-222222222222'].includes(
        teamId,
      ),
    );
    platformUserMock.mockReturnValue({
      id: 'user-1',
      teams: [
        {
          org_id: 'org-1',
          team_id: '11111111-1111-4111-8111-111111111111',
          name: 'Production',
          label: 'Agent Harbor / Production',
          role: 'member',
        },
        {
          org_id: 'org-1',
          team_id: '22222222-2222-4222-8222-222222222222',
          name: 'Research',
          label: 'Agent Harbor / Research',
          role: 'member',
        },
      ],
    });

    render(() => (
      <MetaProvider>
        <Dashboard />
      </MetaProvider>
    ));

    expect(screen.getByTestId('team-switcher')).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'All teams' })).toBeNull();
    expect(screen.getAllByTestId('team-option')).toHaveLength(2);
    expect(screen.getByRole('button', { name: 'Agent Harbor / Production' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    screen.getByRole('button', { name: 'Agent Harbor / Research' }).click();
    expect(selectTeamMock).toHaveBeenCalledWith('22222222-2222-4222-8222-222222222222');
    expect(setSearchParamsMock).toHaveBeenCalledWith({
      team: '22222222-2222-4222-8222-222222222222',
    });
  });

  it('passes the selected team to task and session data requests', async () => {
    const callbacks: Array<() => Promise<unknown>> = [];
    createAsyncMock.mockImplementation(callback => {
      callbacks.push(callback);
      return () => undefined;
    });
    platformActiveTeamMock.mockReturnValue('22222222-2222-4222-8222-222222222222');
    listTasksMock.mockResolvedValue({ tasks: [{ id: 'task-research' }], total: 1 });
    listSessionsMock.mockResolvedValue({ items: [{ id: 'session-research' }], total: 1 });

    render(() => (
      <MetaProvider>
        <Dashboard />
      </MetaProvider>
    ));

    await callbacks[0]!();
    await callbacks[1]!();
    expect(listTasksMock).toHaveBeenCalledWith({
      limit: 50,
      activeTeam: '22222222-2222-4222-8222-222222222222',
    });
    expect(listSessionsMock).toHaveBeenCalledWith({
      perPage: 50,
      activeTeam: '22222222-2222-4222-8222-222222222222',
    });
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
        repo: { mode: 'none' },
        agents: [],
        runtime: { type: 'local' },
        delivery: { mode: 'patch' },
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
