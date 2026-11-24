/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Dashboard page stories (specs/WebUI-Testing-Architecture.md, WTA-AREQ5 and
 * WTA-AREQ9). Every story renders the production `DashboardPageView` driven by
 * the production `createDashboardPageVM`, in the production `AppFrame`, over fake
 * services and fixture contexts (`dashboard-mock-services.ts`). A story declares
 * no component and no layout: a variant is a fixture.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { InboxNavigation } from '../../components/common/InboxNavigation';
import { AppFrame } from '../../components/layout/AppFrame';
import { Navbar } from '../../components/layout/Navbar';
import { createDashboardPageVM } from '../../pages/dashboard/dashboard-page-vm';
import { DashboardPageView } from '../../pages/dashboard/DashboardPageView';
import { StorybookProviders } from '../MockProviders';
import { FakeInboxProvider } from '../fixtures/inbox';
import {
  createMockDashboardServices,
  defaultDashboardFixture,
  type DashboardFixture,
} from './dashboard-mock-services';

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
      <FakeInboxProvider>
        {/* The dashboard routes render the app's Navbar above the page, as
            `routes/(app).tsx` does (DASH-1; it carries the window-controls
            safe area, WUI-SH-9). */}
        <AppFrame navbar={<Navbar inputRequired={<InboxNavigation />} />}>
          <DashboardPageView vm={createDashboardPageVM(createMockDashboardServices(fixture))} />
        </AppFrame>
      </FakeInboxProvider>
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
