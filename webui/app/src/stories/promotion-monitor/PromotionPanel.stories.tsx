/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1 prototypes: the promotion-monitor web panel on the Analytics screen.
 * Each story mounts the plugin's own `renderWeb` frame for one fixture state in
 * the panel grid of `LivePluginPanels` (see PromotionPanelBox). Stories over
 * the real 2026-11-04 snapshot say "Real"; the others say "Hand-made".
 * Switch the theme with the toolbar's paintbrush.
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
  REAL_FILTERED_PR_RED,
} from './fixtures';

const meta = {
  title: 'Promotion Monitor/Web panel',
  component: PromotionPanelBox,
  parameters: { layout: 'fullscreen' },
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
