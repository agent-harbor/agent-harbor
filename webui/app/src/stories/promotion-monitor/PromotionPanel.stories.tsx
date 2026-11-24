/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1: the promotion-monitor web panel, the full-width table the operator
 * chose (round 2, direction A). Each story is the production plugin panel
 * container (`LivePluginPanels`) over a stand-in plugin host
 * (`stand-ins/plugins.ts`) that pushes the plugin's own `renderWeb` frame for
 * one fixture state and answers a chip click with the plugin's own
 * `reduceEvent`; the box is stretched over the grid row by the
 * `span: "row"` the manifest declares; one story leaves `span` off
 * to show the table inside a narrow box, one grid cell. Stories over the
 * real 2026-11-04 snapshot say "Real"; the others say "Hand-made". Switch the
 * theme with the toolbar's paintbrush.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { JSX } from 'solid-js';

import LivePluginPanels from '~/components/plugins/LivePluginPanels';
import { createPromotionPanelTransport } from '~/stand-ins/plugins';
import {
  HAND_EMPTY,
  HAND_FORGE_ERROR,
  HAND_HUB_UNREACHABLE,
  HAND_LOADING,
  HAND_OVERFLOW,
  HAND_SESSIONS_ON_HUB,
  REAL,
  REAL_FILTERED_PR_GREEN,
  REAL_FILTERED_PR_RED,
  type PanelState,
} from './fixtures';

interface PromotionPanelArgs {
  /** The panel state the frames are rendered from. */
  state: PanelState;
  /** `row`: the frames carry `span: "row"`; `cell`: no `span`. */
  span?: 'cell' | 'row';
}

/** The production panel container, its frames from the stand-in plugin host. */
function panel(args: PromotionPanelArgs): JSX.Element {
  return (
    <div class="min-h-screen bg-surface-page py-6 text-primary">
      <LivePluginPanels
        framesUrl=""
        eventsUrl=""
        scopes={[{ tier: 'global', label: 'Global' }]}
        transport={createPromotionPanelTransport(args.state, args.span ?? 'cell')}
      />
    </div>
  );
}

const meta = {
  title: 'Promotion Monitor/Web panel',
  render: (args: PromotionPanelArgs) => panel(args),
  parameters: { layout: 'fullscreen' },
  args: { span: 'row' },
} satisfies Meta<PromotionPanelArgs>;

export default meta;
type Story = StoryObj<typeof meta>;

export const RealSnapshot: Story = {
  name: 'Real: 2026-11-04 snapshot (83 repos)',
  args: { state: REAL },
};

export const RealFilteredPrRed: Story = {
  name: 'Real: filtered to pr-red',
  args: { state: REAL_FILTERED_PR_RED },
};

export const RealFilteredPrGreen: Story = {
  name: 'Real: filtered to pr-green (passing checks)',
  args: { state: REAL_FILTERED_PR_GREEN },
};

export const RealOneCell: Story = {
  name: 'Real: in one grid cell (a panel without span)',
  args: { state: REAL, span: 'cell' },
};

export const HandSessionsOnHub: Story = {
  name: 'Hand-made: sessions on the hub, one awaiting input',
  args: { state: HAND_SESSIONS_ON_HUB },
};

export const HandEmpty: Story = {
  name: 'Hand-made: empty (no repositories configured)',
  args: { state: HAND_EMPTY },
};

export const HandLoading: Story = {
  name: 'Hand-made: loading',
  args: { state: HAND_LOADING },
};

export const HandForgeError: Story = {
  name: 'Hand-made: forge error',
  args: { state: HAND_FORGE_ERROR },
};

export const HandHubUnreachable: Story = {
  name: 'Hand-made: hub unreachable (real rows)',
  args: { state: HAND_HUB_UNREACHABLE },
};

export const HandOverflow: Story = {
  name: 'Hand-made: 166-repository overflow',
  args: { state: HAND_OVERFLOW },
};
