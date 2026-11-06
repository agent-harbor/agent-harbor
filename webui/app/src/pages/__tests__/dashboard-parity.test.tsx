/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ7 (specs/WebUI-Testing-Architecture.md): the dashboard route and its
 * Storybook story render the same page. The operator found the Storybook
 * designs "much better than the production page", which could only happen
 * because the two were different implementations; this test fails if they ever
 * differ again.
 *
 * Both are rendered for real against the same fixture. (a) is the production
 * route component (`index.csr`, the variant the deployed CSR build serves),
 * supplied the fake services through its provider. (b) is the `Default` story's
 * own render function. Each page's feed is reduced to a structural signature
 * (test id, role, label, landmark, hidden and inert state; no text, class or
 * style) and the signatures must be equal. The negative control renders the
 * `Empty` story and requires its signature to differ, so equality is not
 * vacuous.
 *
 * Mocks: none beyond the services (the fixture), the memory router (as
 * Storybook's global decorator provides) and the fixture contexts the feed reads.
 */

import { cleanup, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import type { JSX } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import DashboardRoute from '../../routes/(app)/index.csr';
import { StorybookProviders } from '../../stories/MockProviders';
import {
  createMockDashboardServices,
  defaultDashboardFixture,
} from '../../stories/pages/dashboard-mock-services';
import { Default, Empty } from '../../stories/pages/Dashboard.stories';
import { DashboardServicesProvider } from '../dashboard/services-context';
import { firstDifference, structuralSignature } from '../structural-signature';

afterEach(cleanup);

const fixture = defaultDashboardFixture();

/** Renders `page` at the root route and returns the feed's root once its cards are there. */
async function renderAtRoute(page: () => JSX.Element, expectCards: boolean): Promise<Element> {
  cleanup();
  const history = createMemoryHistory();
  history.set({ value: '/' });
  render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route path="/" component={page} />
      </MemoryRouter>
    </MetaProvider>
  ));
  const feed = await screen.findByTestId('task-feed');
  if (expectCards)
    await waitFor(() => expect(screen.queryAllByTestId('task-card').length).toBeGreaterThan(0));
  return feed;
}

function routePage(): JSX.Element {
  return (
    <StorybookProviders sessions={fixture.sessions} drafts={fixture.drafts}>
      <DashboardServicesProvider factory={() => createMockDashboardServices(fixture)}>
        <DashboardRoute />
      </DashboardServicesProvider>
    </StorybookProviders>
  );
}

const storyPage =
  (story: { render?: (args: never, context: never) => JSX.Element }) => (): JSX.Element =>
    story.render!({} as never, {} as never);

describe('dashboard: route and story are the same page', () => {
  it('wta_areq7_dashboard_route_and_story_have_equal_structure', async () => {
    const route = structuralSignature(await renderAtRoute(routePage, true));
    const story = structuralSignature(await renderAtRoute(storyPage(Default), true));
    expect(route.split('\n').length, 'the signature has many regions').toBeGreaterThan(10);
    expect(firstDifference(route, story), 'first difference, route vs story').toBeNull();
  });

  it('wta_areq7_an_empty_story_differs_from_the_route', async () => {
    const route = structuralSignature(await renderAtRoute(routePage, true));
    const empty = structuralSignature(await renderAtRoute(storyPage(Empty), false));
    expect(firstDifference(route, empty)).not.toBeNull();
  });
});
