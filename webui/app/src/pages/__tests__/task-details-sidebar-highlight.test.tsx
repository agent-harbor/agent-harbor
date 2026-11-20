/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ13 (specs/WebUI-Task-Details-Page.md): the left sidebar (the home
 * page's own, over its stand-in tree) highlights the session the route names, and the highlight follows the route
 * when it changes: it is derived from the route parameter, with no selection of
 * its own that could say something else than the URL.
 *
 * The production route is rendered over fake services whose task has two
 * sessions, both rows of the sidebar's tree, in a memory router (the route id is read from the router, as the
 * live services read it). The route moves from the first session to the second
 * and back, and after each move exactly the session the URL names is marked
 * current.
 *
 * Mocks: the services (fixtures) and the memory router.
 */

import { cleanup, render, waitFor } from '@solidjs/testing-library';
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

// Two sessions of the stand-in tree's Other sessions group.
const FIRST = 'sess-typeahead';
const SECOND = 'sess-hub-https';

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

/** The rows the shown page's sidebar marks current (warm pages are hidden). */
const current = () =>
  [...document.querySelectorAll('[data-testid="left-sidebar"] [aria-current="page"]')]
    .filter(el => !el.closest('[hidden]'))
    .map(el => el.closest('[data-id]')!.getAttribute('data-id'));

describe('the left sidebar highlight', () => {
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

    // The URL names the first session: it is the current row, and the only one.
    await waitFor(() => expect(current()).toEqual([FIRST]));

    // The URL moves to the second session: the highlight moves with it.
    history.set({ value: `/tasks/${SECOND}` });
    await waitFor(() => expect(current()).toEqual([SECOND]));

    // And back.
    history.set({ value: `/tasks/${FIRST}` });
    await waitFor(() => expect(current()).toEqual([FIRST]));
  });
});
