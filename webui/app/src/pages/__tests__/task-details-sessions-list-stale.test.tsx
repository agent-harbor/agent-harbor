/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ12 (specs/WebUI-Task-Details-Page.md): when a read of the history list
 * fails, the left sidebar's History group keeps the last good list and says it
 * is stale, with a Retry
 * that reads again; the notice goes when a read succeeds. "After I clicked many
 * times on the Next button, eventually the sidebar that lists the active
 * sessions got empty" (operator, 2026-11-05).
 *
 * The production route is rendered over fake services whose sidebar's history
 * list reads through a function the test controls: first a success, then a network failure,
 * then a success again. The store itself (the state machine) is the production
 * one.
 *
 * Mocks: the services (fixtures; only the list read is the test's) and the
 * memory router.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory, useParams } from '@solidjs/router';
import { afterEach, describe, expect, it } from 'vitest';

import TaskDetailsRoute from '../../routes/(app)/tasks/[id]';
import {
  createStandInWorkspaceSidebarServices,
  standInHistoryItems,
} from '../../components/sidebar/stand-in';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stories/pages/task-details-mock-services';
import { TaskDetailsServicesProvider } from '../task-details/services-context';

afterEach(cleanup);

describe('the left sidebar when a history read fails', () => {
  it('tdp_areq12_stale_notice_and_retry_render', async () => {
    const fixture = defaultTaskDetailsFixture();
    const items = standInHistoryItems();
    const kept = items[0]!;
    let mode: 'ok' | 'fail' = 'ok';
    const sidebar = createStandInWorkspaceSidebarServices({
      readHistory: async () =>
        mode === 'ok'
          ? { ok: true, items }
          : { ok: false, error: new TypeError('Failed to fetch') },
    });
    const base = createMockTaskDetailsServices(fixture);
    const history = createMemoryHistory();
    history.set({ value: `/tasks/${fixture.taskId}` });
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
                    ...base,
                    sidebar,
                    router: { ...base.router, routeId: () => params['id'] },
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

    // A good list is on screen once History is open, and nothing says it is stale.
    fireEvent.click(await screen.findByTestId('sidebar-history-toggle'));
    expect(await screen.findByText(kept.title!)).toBeTruthy();
    expect(screen.queryByTestId('sessions-list-stale')).toBeNull();

    // A read fails (the network): the list stays, and the sidebar says so.
    mode = 'fail';
    await sidebar.history.list.refresh({ q: 'again' });
    expect(await screen.findByTestId('sessions-list-stale')).toBeTruthy();
    expect(screen.queryByText(kept.title!), 'the last good list is kept').toBeTruthy();

    // Retry reads again; the read succeeds, and the notice goes with the list kept.
    mode = 'ok';
    fireEvent.click(screen.getByTestId('sessions-list-retry'));
    await waitFor(() => expect(screen.queryByTestId('sessions-list-stale')).toBeNull());
    expect(screen.queryByText(kept.title!)).toBeTruthy();
  });
});
