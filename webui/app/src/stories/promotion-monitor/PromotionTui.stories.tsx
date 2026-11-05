/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1 prototypes: the promotion-monitor panel in the TUI's Analytics band.
 * Each story writes the plugin's own `renderTui` frame into an xterm.js
 * terminal of the panel box's size (see PromotionTuiBand): 6 rows (the band's
 * 7 minus the tab strip) by the band's width, which is the terminal's width
 * minus the Analytics border's 2 columns.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { PromotionTuiBand } from './PromotionTuiBand';
import {
  HAND_FORGE_ERROR,
  HAND_HUB_UNREACHABLE,
  HAND_LOADING,
  HAND_SESSIONS_ON_HUB,
  REAL,
} from './fixtures';

const meta = {
  title: 'Promotion Monitor/TUI band',
  component: PromotionTuiBand,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PromotionTuiBand>;

export default meta;
type Story = StoryObj<typeof meta>;

const WIDE = { cols: 118, rows: 6, caption: 'Wide: a 120-column terminal (118 x 6 box)' };
const STANDARD = { cols: 78, rows: 6, caption: 'Standard: an 80-column terminal (78 x 6 box)' };
const NARROW = { cols: 40, rows: 6, caption: 'Narrow: the panel minimum width (40 x 6 box)' };

export const RealWide: Story = { name: 'Real: wide', args: { state: REAL, ...WIDE } };

export const RealStandard: Story = {
  name: 'Real: 80 columns',
  args: { state: REAL, ...STANDARD },
};

export const RealNarrow: Story = {
  name: 'Real: narrow (counts per phase)',
  args: { state: REAL, ...NARROW },
};

export const HandSessionsWide: Story = {
  name: 'Hand-made: session awaiting input, wide',
  args: { state: HAND_SESSIONS_ON_HUB, ...WIDE },
};

export const HandLoadingWide: Story = {
  name: 'Hand-made: loading, wide',
  args: { state: HAND_LOADING, ...WIDE },
};

export const HandForgeErrorNarrow: Story = {
  name: 'Hand-made: forge error, narrow',
  args: { state: HAND_FORGE_ERROR, ...NARROW },
};

export const HandHubUnreachableWide: Story = {
  name: 'Hand-made: hub unreachable, wide',
  args: { state: HAND_HUB_UNREACHABLE, ...WIDE },
};
