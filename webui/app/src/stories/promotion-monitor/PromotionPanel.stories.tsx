/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1 prototypes: the promotion-monitor web panel, the full-width table
 * the operator chose (round 2, direction A). Each story mounts the plugin's own
 * `renderWeb` frame for one fixture state in the panel grid of
 * `LivePluginPanels` (see PromotionPanelBox), its box stretched over the grid
 * row by the `span: "row"` its manifest declares; one story leaves `span` off
 * to show the table inside a narrow box, one grid cell. Stories over the
 * real 2026-11-04 snapshot say "Real"; the others say "Hand-made". Switch the
 * theme with the toolbar's paintbrush.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { PromotionPanelBox } from './PromotionPanelBox';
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
} from './fixtures';

const meta = {
  title: 'Promotion Monitor/Web panel',
  component: PromotionPanelBox,
  parameters: { layout: 'fullscreen' },
  args: { span: 'row' },
} satisfies Meta<typeof PromotionPanelBox>;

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
