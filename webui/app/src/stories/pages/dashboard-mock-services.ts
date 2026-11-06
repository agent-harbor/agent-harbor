/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Fake dashboard services over a fixture (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ5 and WTA-AREQ9). Storybook page stories and tests render the
 * production `DashboardPageView` through
 * `createDashboardPageVM(createMockDashboardServices(fixture))`: "StoryBook is
 * supposed to mock only services used by the ViewModels" (operator,
 * 2026-11-05), and this module is that mock, the only one.
 *
 * The dashboard's services are two things. The reads of `DashboardServices`
 * (tasks, sessions, drafts, agents) are answered here from the fixture. The
 * sessions and drafts the task feed shows are app-wide state that the feed
 * reads from contexts, and `StorybookProviders` fills them from the same
 * fixture (`sessions`, `drafts`), so one fixture feeds both and the two cannot
 * disagree. Nothing touches the network, the browser storage or the router.
 */

import type { DraftTask, Session } from '@agent-harbor/rest-client';

import type { SessionsResponse, TasksResponse } from '../../lib/server-data.js';
import type { AgentsResponse, DashboardServices } from '../../pages/dashboard/services';
import type {
  SessionDiffRead,
  SessionShareCreate,
  SessionEventsSubscribe,
} from '../../contexts/SessionCardServicesContext';
import { mockSession } from '../fixtures/task-details';

/** Everything a story varies: the page's data and what the services offer. */
export interface DashboardFixture {
  sessions: Session[];
  drafts: DraftTask[];
  tasks: TasksResponse;
  agents: AgentsResponse;
  /** The session event subscription; the default follows no events. */
  events?: SessionEventsSubscribe;
  /** A finished session card's change summary; the default is a small one. */
  diffSession?: SessionDiffRead;
  /** The share dialog's link minting; the default mints a fixed link. */
  createShare?: SessionShareCreate;
  /** Offered when the fixture has teams (the switcher). */
  teams?: NonNullable<DashboardServices['teams']>;
  /** Offered when the fixture turns the plugin inbox on. */
  pluginInbox?: NonNullable<DashboardServices['pluginInbox']>;
}

/** A session of the fixture: `extra` is what makes it differ from the base record (events, awaiting input). */
function session(
  id: string,
  prompt: string,
  status: Session['status'],
  createdAt: string,
  extra: Record<string, unknown> = {},
): Session {
  return {
    ...mockSession,
    id,
    prompt,
    status,
    createdAt,
    updatedAt: createdAt,
    ...extra,
  } as Session;
}

function draft(id: string, prompt: string): DraftTask {
  return {
    id,
    prompt,
    repo: {
      mode: 'git',
      url: 'https://github.com/agent-harbor/agent-harbor.git',
      branch: 'agents',
    },
    agents: [{ type: 'claude', version: 'opus-4-6', instances: 1 }],
    runtime: { type: 'local' },
    delivery: { mode: 'branch' },
    createdAt: '2026-01-26T09:00:00Z',
    updatedAt: '2026-01-26T09:00:00Z',
  } as DraftTask;
}

/** The default fixture: a few sessions in different states and one draft. */
export function defaultDashboardFixture(): DashboardFixture {
  return {
    sessions: [
      session(
        'session-1',
        'Add unit tests for the authentication module',
        'running',
        '2026-01-26T10:22:00Z',
        {
          recent_events: [
            { type: 'thinking', thought: 'Analyzing test coverage of the token store' },
            { type: 'tool_execution', tool_name: 'grep', tool_output: 'refreshToken' },
            {
              type: 'file_edit',
              file_path: 'tests/auth.test.ts',
              lines_added: 50,
              lines_removed: 0,
            },
          ],
        },
      ),
      session(
        'session-2',
        'Refactor database queries for better performance',
        'running',
        '2026-01-26T10:05:00Z',
        {
          recent_events: [
            { type: 'thinking', thought: 'Identifying the slow queries' },
            { type: 'tool_execution', tool_name: 'explain analyze', tool_output: 'Seq Scan' },
          ],
        },
      ),
      session(
        'session-3',
        'Migrate the user table schema and update the API endpoints',
        'paused',
        '2026-01-26T09:45:00Z',
        {
          awaiting_input: true,
          awaiting_input_source: 'request',
          recent_events: [
            { type: 'thinking', thought: 'Waiting for confirmation on the destructive migration' },
            { type: 'tool_execution', tool_name: 'read', tool_output: '002_alter_users.sql' },
          ],
        },
      ),
      session(
        'session-4',
        'Fix TypeScript compilation errors in the dashboard component',
        'completed',
        '2026-01-26T09:30:00Z',
      ),
      session(
        'session-5',
        'Deploy the application to the staging environment',
        'failed',
        '2026-01-26T08:00:00Z',
      ),
    ],
    drafts: [draft('draft-1', 'Coordinate the Q4 enterprise launch checklist')],
    tasks: { tasks: [], total: 0 },
    agents: { items: [{ type: 'claude', versions: ['opus-4-6', 'sonnet-4-6'] }] } as never,
  };
}

/** The fake services: every read answers from the fixture, at once. */
export function createMockDashboardServices(
  fixture: DashboardFixture = defaultDashboardFixture(),
): DashboardServices {
  const sessions: SessionsResponse = {
    items: fixture.sessions,
    total: fixture.sessions.length,
  } as never;
  return {
    data: {
      tasks: () => fixture.tasks,
      sessions: () => sessions,
      drafts: () => fixture.drafts,
      agents: () => fixture.agents,
    },
    // The cards follow their sessions through this, not an EventSource of their own.
    events: fixture.events ?? (() => () => undefined),
    diffSession:
      fixture.diffSession ??
      (async () => ({ filesChanged: 3, linesAdded: 42, linesRemoved: 18 }) as never),
    createShare:
      fixture.createShare ?? (async () => ({ url: 'agent-harbor://fs/story-share' }) as never),
    ...(fixture.teams ? { teams: fixture.teams } : {}),
    ...(fixture.pluginInbox ? { pluginInbox: fixture.pluginInbox } : {}),
  };
}
