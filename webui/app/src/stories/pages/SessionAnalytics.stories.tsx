/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Session Analytics page stories (WTA-AREQ5): the production
 * SessionAnalyticsPageView over createSessionAnalyticsPageVM and the stand-in
 * session and rollups (`stand-ins/analytics.ts`), in the app frame.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { SessionAnalyticsPageView } from '../../pages/session-analytics/SessionAnalyticsPageView';
import { createSessionAnalyticsPageVM } from '../../pages/session-analytics/session-analytics-page-vm';
import { standInServices } from '../../stand-ins';
import { createStandInSessionAnalyticsServices } from '../../stand-ins/analytics';
import { mockSession } from '../fixtures/task-details';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

function page(options: Parameters<typeof createStandInSessionAnalyticsServices>[0] = {}) {
  const vm = createSessionAnalyticsPageVM(
    standInServices(createStandInSessionAnalyticsServices(options)),
    { sessionId: () => mockSession.id },
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Session Analytics">
        <SessionAnalyticsPageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Session Analytics',
  component: SessionAnalyticsPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof SessionAnalyticsPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Opened from the session's "halts prevented" chip: the session's analytics. */
export const SessionScope: Story = { render: () => page() };

/** A session in no project: only the Session and Global tiers are offered. */
export const NoProject: Story = { render: () => page({ projectId: null }) };

/** The rollup has not arrived yet. */
export const Loading: Story = { render: () => page({ loading: true }) };

/** The reviewer switches to the installation-wide tier. */
export const SwitchToGlobal: Story = {
  render: () => page(),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(await canvas.findByTestId('analytics-scope-global'));
    await expect(await canvas.findByTestId('analytics-scope-global')).toHaveAttribute(
      'aria-selected',
      'true',
    );
  },
};
