/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ13 (specs/WebUI-Task-Details-Page.md): the sessions sidebar
 * highlights the session the route names, and the highlight follows the route
 * when it changes: it is derived from the route parameter, with no selection of
 * its own that could say something else than the URL.
 *
 * The production route is rendered over fake services whose task has two
 * sessions, in a memory router (the route id is read from the router, as the
 * live services read it). The route moves from the first session to the second
 * and back, and after each move exactly the session the URL names is marked
 * current.
 *
 * Mocks: the services (fixtures) and the memory router.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory, useParams } from '@solidjs/router';
import { afterEach, describe, expect, it } from 'vitest';

import TaskDetailsRoute from '../../routes/(app)/tasks/[id]';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stories/pages/task-details-mock-services';
import { TaskDetailsServicesProvider } from '../task-details/services-context';

afterEach(cleanup);

const FIRST = 'highlight-first';
const SECOND = 'highlight-second';

function fixtureWithTwoSessions() {
  const base = defaultTaskDetailsFixture();
  const entry = (id: string) => ({
    id,
    role: 'implementation',
    status: 'running',
    started_at: '2026-01-26T10:22:00Z',
    prompt: id,
  });
  return {
    ...base,
    taskId: FIRST,
    session: { ...base.session, id: FIRST },
    sessions: {
      task_id: 'task-highlight',
      total: 2,
      sessions: [entry(FIRST), entry(SECOND)],
    } as never,
  };
}

const item = (id: string) => screen.queryByTestId(`task-list-item-${id}`);

describe('the sessions sidebar highlight', () => {
  it('tdp_areq13_highlight_follows_route_parameter', async () => {
    const services = createMockTaskDetailsServices(fixtureWithTwoSessions());
    const history = createMemoryHistory();
    history.set({ value: `/tasks/${FIRST}` });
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

    // The URL names the first session: it is the current item, the second is not.
    await waitFor(() => expect(item(FIRST)?.getAttribute('aria-current')).toBe('page'));
    expect(item(SECOND)?.getAttribute('aria-current')).toBeNull();

    // The URL moves to the second session: the highlight moves with it.
    history.set({ value: `/tasks/${SECOND}` });
    await waitFor(() => expect(item(SECOND)?.getAttribute('aria-current')).toBe('page'));
    expect(item(FIRST)?.getAttribute('aria-current')).toBeNull();

    // And back.
    history.set({ value: `/tasks/${FIRST}` });
    await waitFor(() => expect(item(FIRST)?.getAttribute('aria-current')).toBe('page'));
    expect(item(SECOND)?.getAttribute('aria-current')).toBeNull();
  });
});
