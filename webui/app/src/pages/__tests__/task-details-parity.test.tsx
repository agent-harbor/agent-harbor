/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ7 (specs/WebUI-Testing-Architecture.md): the task details route and
 * its Storybook story render the same page. The operator found the Storybook
 * designs "much better than the production page", which could only happen
 * because the two were different implementations; this test fails if they ever
 * differ again.
 *
 * Both are rendered for real against the same fake services. (a) is the
 * production route component, supplied the services through its provider.
 * (b) is the `Default` story's own render function. Each page's regions are
 * reduced to a structural signature (test id, role, label, landmark, hidden and
 * inert state; no text, class or style) and the signatures must be equal.
 * The negative control renders a story that opens the page collapsed and
 * requires its signature to differ, so equality is not vacuous.
 *
 * Mocks: none beyond the services (fixtures), the router (a memory router, as
 * Storybook's global decorator provides) and the Storybook context providers
 * the page's children read.
 */

import { AppFrame } from '../../components/layout/AppFrame';
import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import TaskDetailsRoute from '../../routes/(app)/tasks/[id]';
import { StorybookProviders } from '../../stories/MockProviders';
import { FakeInboxProvider } from '../../stories/fixtures/inbox';
import {
  createMockTaskDetailsServices,
  defaultTaskDetailsFixture,
} from '../../stories/pages/task-details-mock-services';
import { CenterOnly, Default } from '../../stories/pages/TaskDetails.stories';
import { TaskDetailsServicesProvider } from '../task-details/services-context';
import { firstDifference, structuralSignature } from '../structural-signature';

afterEach(cleanup);

const fixture = defaultTaskDetailsFixture();

/** Renders `page` at the task route and returns the page's root element once its content settled. */
async function renderAtRoute(
  page: () => JSX.Element,
  options: { filesPanel: boolean } = { filesPanel: true },
): Promise<Element> {
  const history = createMemoryHistory();
  history.set({ value: `/tasks/${fixture.taskId}` });
  render(() => (
    <StorybookProviders>
      <MemoryRouter history={history}>
        <Route path="/tasks/:id" component={page} />
      </MemoryRouter>
    </StorybookProviders>
  ));
  const root = await screen.findByTestId('task-details');
  // Settled: the fixture's events reached the activity feed.
  await waitFor(() =>
    expect(screen.getByTestId('task-details-activity-panel').textContent).toContain(
      'data validation module',
    ),
  );
  // ...and the Manager hook's first read of the task's sessions arrived (the live-agents row).
  await screen.findByTestId('active-agents-row');
  // ...and the right sidebar (the changes sidebar) read its scope and opened on what needs
  // the operator (RS-AREQ13).
  if (options.filesPanel) await screen.findAllByTestId('areqs-needs-approval');
  // ...and the usage stream's frame reached the spend chip (no "$ —" left).
  await waitFor(() => expect(screen.getByTestId('status-chip-cost').textContent).not.toBe('$ —'));
  return root;
}

function routePage(): JSX.Element {
  // The app gives the route an inbox (its InboxProvider); the stories give the fake one.
  // The app frame, as the `(app)` layout gives it: the page's status bar is its footer's.
  return (
    <FakeInboxProvider>
      <AppFrame>
        <TaskDetailsServicesProvider services={createMockTaskDetailsServices(fixture)}>
          <TaskDetailsRoute />
        </TaskDetailsServicesProvider>
      </AppFrame>
    </FakeInboxProvider>
  );
}

const storyPage =
  (story: { render?: (args: never, context: never) => JSX.Element }) => (): JSX.Element =>
    story.render!({} as never, {} as never);

// The page renders a recorded run (WTA-AREQ13), heavier in jsdom than the
// hand-written events it replaced.
vi.setConfig({ testTimeout: 30_000 });

describe('task details: route and story are the same page', () => {
  it('wta_areq7_task_details_route_and_story_have_equal_structure', async () => {
    const route = structuralSignature(await renderAtRoute(routePage));
    cleanup();
    const story = structuralSignature(await renderAtRoute(storyPage(Default)));
    expect(route.split('\n').length, 'the signature has many regions').toBeGreaterThan(15);
    expect(firstDifference(route, story), 'first difference, route vs story').toBeNull();
  });

  it('wta_areq7_a_collapsed_story_differs_from_the_route', async () => {
    const route = structuralSignature(await renderAtRoute(routePage));
    cleanup();
    const collapsed = structuralSignature(
      await renderAtRoute(storyPage(CenterOnly), { filesPanel: false }),
    );
    expect(firstDifference(route, collapsed)).not.toBeNull();
  });
});
