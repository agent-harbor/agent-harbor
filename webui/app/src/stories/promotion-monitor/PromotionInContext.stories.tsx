/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1: the promotion panel on the Analytics screen: the production Analytics
 * page (AnalyticsPageView over createAnalyticsPageVM) over the stand-in
 * Analytics services (`stand-ins/analytics.ts`: a hand-made rollup that fills
 * the tiles) with the experimental plugins on and the stand-in promotion
 * monitor (`stand-ins/plugins.ts`) feeding its panel, in the app frame:
 * across the grid row, as its `span: "row"` asks, and in one cell, as a panel
 * without `span` is placed. The first story is the reference alone.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import { AnalyticsPageView } from '~/pages/analytics/AnalyticsPageView';
import { createAnalyticsPageVM } from '~/pages/analytics/analytics-page-vm';
import { standInServices } from '~/stand-ins';
import { createStandInAnalyticsServices } from '~/stand-ins/analytics';
import { createPromotionPanelTransport } from '~/stand-ins/plugins';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';
import { REAL, type PanelState } from './fixtures';

interface InContextArgs {
  /** The promotion panel's state; absent: no plugin, the tiles alone. */
  state?: PanelState;
  span?: 'cell' | 'row';
}

/** The Analytics page over the stand-ins, with the promotion panel when `state` is given. */
function analytics(args: InContextArgs): JSX.Element {
  const services = createStandInAnalyticsServices(
    args.state
      ? { pluginPanels: createPromotionPanelTransport(args.state, args.span ?? 'cell') }
      : {},
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Analytics">
        <AnalyticsPageView vm={createAnalyticsPageVM(standInServices(services))} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Promotion Monitor/On the Analytics screen',
  render: (args: InContextArgs) => analytics(args),
  parameters: { layout: 'fullscreen' },
} satisfies Meta<InContextArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

export const ReferenceTiles: Story = {
  name: 'Reference: the Analytics tiles alone (hand-made figures)',
  args: {},
};

export const FullRow: Story = {
  name: 'Full row (real snapshot)',
  args: { state: REAL, span: 'row' },
};

export const OneCell: Story = {
  name: 'One cell, a panel without span (real snapshot)',
  args: { state: REAL, span: 'cell' },
};
