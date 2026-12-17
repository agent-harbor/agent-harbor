/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CFM-P1: the cloud-fit monitor's web panel, a full-width table (CFM-AREQ2).
 * Each story is the production plugin panel container (`LivePluginPanels`)
 * over a stand-in plugin host (`transport.ts`) that pushes the plugin's own
 * `renderWeb` frame for one synthetic state and answers a click (tier,
 * verdict, freshness, sort, expand, show more) or the search box with the
 * plugin's own `reduceEvent`. The frames carry the `span: "row"` the manifest
 * declares; one story leaves it off to show the table in one grid cell. Every
 * state is synthetic (see fixtures.ts). Switch the theme with the toolbar's
 * paintbrush.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import LivePluginPanels from '~/components/plugins/LivePluginPanels';
import { createCloudFitPanelTransport } from './transport';
import {
  EMPTY,
  ERROR,
  LOADING,
  SYNTHETIC,
  SYNTHETIC_BY_BUNDLE,
  SYNTHETIC_CURSOR,
  SYNTHETIC_DEVSET,
  SYNTHETIC_DEVSET_MISSING,
  SYNTHETIC_EXPANDED,
  SYNTHETIC_INCOMPLETE,
  SYNTHETIC_MONTH_LATER,
  type PanelState,
} from './fixtures';

interface CloudFitPanelArgs {
  state: PanelState;
  span?: 'cell' | 'row';
}

function panel(args: CloudFitPanelArgs): JSX.Element {
  return (
    <div class="min-h-screen bg-surface-page py-6 text-primary">
      <LivePluginPanels
        framesUrl=""
        eventsUrl=""
        scopes={[{ tier: 'global', label: 'Global' }]}
        transport={createCloudFitPanelTransport(args.state, args.span ?? 'row')}
      />
    </div>
  );
}

const meta = {
  title: 'Cloud Fit Monitor/Web panel',
  render: (args: CloudFitPanelArgs) => panel(args),
  parameters: { layout: 'fullscreen' },
  args: { span: 'row' },
} satisfies Meta<CloudFitPanelArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Workspace: Story = {
  name: 'Synthetic workspace, Claude Code Web',
  args: { state: SYNTHETIC },
};
export const CursorTier: Story = {
  name: 'Synthetic: Cursor Cloud selected',
  args: { state: SYNTHETIC_CURSOR },
};
export const Incomplete: Story = {
  name: 'Synthetic: filtered to incomplete',
  args: { state: SYNTHETIC_INCOMPLETE },
};
export const ByBundle: Story = {
  name: 'Synthetic: sorted by bundle size',
  args: { state: SYNTHETIC_BY_BUNDLE },
};
export const Expanded: Story = {
  name: 'Synthetic: a stale repository expanded',
  args: { state: SYNTHETIC_EXPANDED },
};
export const DevelopSet: Story = {
  name: 'Synthetic: develop set and dependency overlap, Codex Plus',
  args: { state: SYNTHETIC_DEVSET },
};
export const DevelopSetMissing: Story = {
  name: 'Synthetic: develop set, no closure recorded',
  args: { state: SYNTHETIC_DEVSET_MISSING },
};
export const MonthLater: Story = {
  name: 'Synthetic: a month later, every measurement stale',
  args: { state: SYNTHETIC_MONTH_LATER },
};
export const OneCell: Story = {
  name: 'Synthetic: in one grid cell (no span)',
  args: { state: SYNTHETIC, span: 'cell' },
};
export const Empty: Story = { name: 'Nothing measured yet', args: { state: EMPTY } };
export const Loading: Story = {
  name: 'Loading: the first read in flight',
  args: { state: LOADING },
};
export const ReadError: Story = {
  name: 'Reading the series failed, last rows kept',
  args: { state: ERROR },
};
