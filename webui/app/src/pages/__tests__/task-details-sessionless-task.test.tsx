/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ22, "A request with no session" (specs/WebUI-Task-Details-Page.md;
 * ah-manager-questions q6, approved 2026-12-10): a feedback request that names
 * no session, such as a human-response wait's, is a row of its task's page,
 * and the page opens for a task with no session.
 * - The rows and the open form work as on any task page.
 * - The activity feed is empty and says why in one line.
 * - There is no Instructions Card, no terminal, no live-agents row and no
 *   running-items line.
 *
 * Before this, the route took such a task's id for a standalone session. Its
 * session read failed, the task's questions were never read, and the page said
 * "Task not found".
 *
 * Mocks: the page's services (the stand-in fixtures). A task with no session
 * answers `GET /tasks/{id}/sessions` with no sessions and `GET /sessions/{id}`
 * with a failure, as the server does; its one open question names no session.
 * A real server is not reachable from jsdom, and the stand-ins are the
 * services Storybook renders the same page over (WTA-AREQ3).
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory, useParams } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { FeedbackResponseItem } from '~/lib/api';
import TaskDetailsRoute from '../../routes/(app)/tasks/[id]';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stand-ins/task-details';
import { TaskDetailsServicesProvider } from '../task-details/services-context';

afterEach(cleanup);

const TASK = 'task-waits-for-you';
const STAMP = '2026-12-12T10:00:00Z';

/** The human-response wait's question: it names the task and no session. */
const question = {
  id: 'fb-wait',
  taskId: TASK,
  status: 'pending',
  type: 'question',
  question: 'Ship the release to production?',
  createdAt: STAMP,
  updatedAt: STAMP,
  links: { self: '' },
} as unknown as FeedbackResponseItem;

/** Mounts `/tasks/<TASK>` for a task with no session and one open question. */
function mountTaskWithNoSession() {
  const base = defaultTaskDetailsFixture();
  const services = createMockTaskDetailsServices({ ...base, taskId: TASK, feedback: [question] });
  const feedbackReads: string[] = [];
  const overrides: Record<string, unknown> = {
    // The server's answers for a task with no session.
    getTaskSessions: async () => ({ task_id: TASK, sessions: [], total: 0 }),
    getSession: async (id: string) => {
      throw new Error(`session ${id} not found`);
    },
    listSessions: async () => ({ items: [], total: 0 }),
    listFeedback: async (taskId: string, query?: { status?: string }) => {
      feedbackReads.push(taskId);
      return services.api.listFeedback(taskId, query);
    },
  };
  const api = new Proxy(services.api, {
    get: (target, name, receiver) =>
      overrides[name as string] ?? Reflect.get(target, name, receiver),
  });
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${TASK}` });
  render(() => (
    <StorybookProviders>
      <MemoryRouter history={history}>
        <Route
          path="/tasks/:id"
          component={() => {
            const params = useParams();
            return (
              <TaskDetailsServicesProvider
                services={{
                  ...services,
                  api,
                  router: { ...services.router, routeId: () => params['id'] },
                }}
              >
                <TaskDetailsRoute />
              </TaskDetailsServicesProvider>
            );
          }}
        />
      </MemoryRouter>
    </StorybookProviders>
  ));
  return { feedbackReads };
}

vi.setConfig({ testTimeout: 30_000 });

describe('a task with no session', () => {
  it('tdp22_sessionless_renders_its_questions_and_an_empty_feed', async () => {
    const page = mountTaskWithNoSession();

    // The question is a row at the top of the centre column, read by the task's id.
    const row = await screen.findByTestId(`feedback-request-row-${question.id}`, undefined, {
      timeout: 10_000,
    });
    expect(page.feedbackReads).toContain(TASK);
    expect(screen.queryByText('Task not found')).toBeNull();
    expect(screen.queryByTestId('task-details-loading')).toBeNull();

    // The empty feed says why, and nothing that needs a session is drawn.
    expect(screen.getByText('No session yet. This task waits for your answer.')).toBeTruthy();
    for (const absent of [
      'instructions-card',
      'instructions-card-host',
      'terminal-panel',
      'active-agents-row',
      'activity-running',
    ]) {
      expect(screen.queryByTestId(absent), absent).toBeNull();
    }

    // The row's header opens it into its form, as on any task page.
    fireEvent.click(within(row).getByTestId(`feedback-request-${question.id}`));
    await waitFor(() =>
      expect(screen.queryByTestId(`feedback-request-form-${question.id}`)).not.toBeNull(),
    );
  });
});
