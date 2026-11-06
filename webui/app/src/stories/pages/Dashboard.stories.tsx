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

import { AppFrame } from '../../components/layout/AppFrame';
import { createDashboardPageVM } from '../../pages/dashboard/dashboard-page-vm';
import { DashboardPageView } from '../../pages/dashboard/DashboardPageView';
import { StorybookProviders } from '../MockProviders';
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
      <AppFrame>
        <DashboardPageView vm={createDashboardPageVM(createMockDashboardServices(fixture))} />
      </AppFrame>
    </StorybookProviders>
  );
}

/** The dashboard as the operator reviews it: a draft, and sessions in several states. */
export const Default: Story = { render: () => page(defaultDashboardFixture()) };

/** Nothing yet: no draft and no session. */
export const Empty: Story = {
  render: () => page({ ...defaultDashboardFixture(), sessions: [], drafts: [] }),
};
