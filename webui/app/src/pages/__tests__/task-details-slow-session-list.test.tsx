/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ14 (specs/WebUI-Task-Details-Page.md): the task page renders from the
 * single session and never waits on the session list. A standalone session
 * route reads `GET /sessions` (200 sessions) only to draw the session's
 * descendants; that read took 9 s on macOS while the session itself arrived in
 * 0.2 s, and the page showed nothing until it returned.
 *
 * The production route is rendered over fake services whose list read is held
 * open by the test. The header must be on screen while the read is pending, and
 * must stay (not blank) when the read finally returns.
 *
 * Mocks: the services (fixtures); the list read is a deferred promise so the
 * test, not a timer, decides when the slow read finishes.
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory, useParams } from '@solidjs/router';
import { afterEach, describe, expect, it, vi } from 'vitest';

import TaskDetailsRoute from '../../routes/(app)/tasks/[id]';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stories/pages/task-details-mock-services';
import { TaskDetailsServicesProvider } from '../task-details/services-context';

afterEach(cleanup);

/** Mounts a standalone session route whose list read is held open until `release`. */
function mountWithHeldList() {
  const base = defaultTaskDetailsFixture();
  const services = createMockTaskDetailsServices({ ...base, taskId: base.session.id });

  let releaseList: (value: { items: unknown[]; total: number }) => void = () => {};
  let listReads = 0;
  const heldList = new Promise<{ items: unknown[]; total: number }>(resolve => {
    releaseList = resolve;
  });

  const history = createMemoryHistory();
  history.set({ value: `/tasks/${base.session.id}` });
  const sessionReads: string[] = [];
  const child = { ...base.session, id: 'session-child', parentSessionIds: [base.session.id] };
  const overrides: Record<string, unknown> = {
    getSession: async (id: string) => {
      sessionReads.push(id);
      return id === child.id ? child : base.session;
    },
    // A raw session id: the task has no sessions of its own.
    getTaskSessions: async () => ({ task_id: base.session.id, sessions: [], total: 0 }),
    listSessions: () => {
      listReads += 1;
      return heldList;
    },
  };
  const withRoute = {
    ...services,
    // The fake client answers by name (a Proxy), so it is wrapped, not spread.
    api: new Proxy(services.api, {
      get: (target, name, receiver) =>
        overrides[name as string] ?? Reflect.get(target, name, receiver),
    }),
  };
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
                  ...withRoute,
                  router: { ...withRoute.router, routeId: () => params['id'] },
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
  return {
    base,
    child,
    sessionReads,
    listReads: () => listReads,
    release: () => releaseList({ items: [base.session, child], total: 2 }),
  };
}

// The page renders a recorded run (WTA-AREQ13), heavier in jsdom than the
// hand-written events it replaced.
vi.setConfig({ testTimeout: 30_000 });

describe('a slow session list', () => {
  it('plb_list_budget_the_page_renders_before_the_session_list_returns', async () => {
    const page = mountWithHeldList();

    // The session is on screen while the list read is still pending.
    await waitFor(() => expect(screen.queryByTestId('task-details-header')).not.toBeNull());
    expect(screen.queryByTestId('task-details-loading')).toBeNull();
    expect(page.listReads()).toBeGreaterThan(0);
    expect(page.sessionReads).toEqual([page.base.session.id]);

    // The slow read returning, with a descendant in it, never blanks the page: with nothing
    // done in the meantime, focus moves on to the descendant (the leaf) behind the header.
    page.release();
    await waitFor(() => expect(page.sessionReads).toContain(page.child.id));
    expect(screen.queryByTestId('task-details-header')).not.toBeNull();
    expect(screen.queryByTestId('task-details-loading')).toBeNull();
  });

  it('plb_list_budget_a_late_list_does_not_move_focus_after_the_operator_acted', async () => {
    const page = mountWithHeldList();
    await waitFor(() => expect(screen.queryByTestId('task-details-header')).not.toBeNull());

    // The operator clicks on the page before the list returns.
    fireEvent.pointerDown(screen.getByTestId('task-details'));

    page.release();
    // Let the late list land and the page settle.
    await new Promise(resolve => setTimeout(resolve, 100));
    expect(page.sessionReads).not.toContain(page.child.id);
    expect(screen.queryByTestId('task-details-header')).not.toBeNull();
    expect(screen.queryByTestId('task-details-loading')).toBeNull();
  });
});
