/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Dashboard page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5 and
 * WTA-AREQ9). Every story renders the production `DashboardPageView` driven by
 * the production `createDashboardPageVM`, in the production `AppFrame`, over fake
 * services and fixture contexts (`stand-ins/dashboard.ts`). A story declares
 * no component and no layout: a variant is a fixture.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import { createDashboardPageVM } from '../../pages/dashboard/dashboard-page-vm';
import { DashboardPageView } from '../../pages/dashboard/DashboardPageView';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';
import {
  createMockDashboardServices,
  defaultDashboardFixture,
  type DashboardFixture,
} from '../../stand-ins/dashboard';
import { standInServices } from '../../stand-ins';

const meta = {
  title: 'Pages/Dashboard',
  component: DashboardPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof DashboardPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The page over a fixture, in the app frame. One place builds it, so every story is the same page. */
function page(fixture: DashboardFixture) {
  return (
    <StorybookProviders sessions={fixture.sessions} drafts={fixture.drafts}>
      {/* The dashboard routes render the app's Navbar above the page (DASH-1). */}
      <AppPageFrame title="Dashboard">
        <DashboardPageView
          vm={createDashboardPageVM(standInServices(createMockDashboardServices(fixture)))}
        />
      </AppPageFrame>
    </StorybookProviders>
  );
}

/**
 * The dashboard as the operator reviews it: a draft, and sessions in several
 * states. Its bottom row is the home and task pages' one-line status bar
 * (TDP-AREQ21; operator, 2026-11-21): the inbox's bell and Next, New
 * conversation and All shortcuts at the left, the focused element's hints at
 * the right.
 */
export const Default: Story = { render: () => page(defaultDashboardFixture()) };

/** Nothing yet: no draft and no session. */
export const Empty: Story = {
  render: () => page({ ...defaultDashboardFixture(), sessions: [], drafts: [] }),
};

/**
 * The top bar's search box on the dashboard (HSS4), "flaky" typed in: the
 * hub's sessions drop down under the box, as on task details.
 */
export const SearchResults: Story = {
  render: () => page(defaultDashboardFixture()),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const input = await within(canvasElement).findByTestId('session-search-input');
    await userEvent.type(input, 'flaky');
    await waitFor(() =>
      expect(
        within(canvasElement.ownerDocument.body).getByTestId('session-search-results'),
      ).toBeVisible(),
    );
  },
};

/** The same in the light theme. */
export const SearchResultsLight: Story = { ...SearchResults, globals: { theme: 'light' } };
