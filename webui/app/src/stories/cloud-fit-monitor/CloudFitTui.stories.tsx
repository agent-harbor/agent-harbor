/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CFM-P1: the cloud-fit monitor in the TUI's Analytics band, for the box
 * sizes the TUI reports (PF-AREQ3): 118 x 6 in a 120-column terminal, 78 x 6
 * in an 80-column one, and the narrow layout (counts only) below 60 columns.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { CloudFitTuiBand } from './CloudFitTuiBand';
import { LOADING, SYNTHETIC, SYNTHETIC_DEVSET, SYNTHETIC_MONTH_LATER } from './fixtures';

const meta = {
  title: 'Cloud Fit Monitor/TUI band',
  component: CloudFitTuiBand,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof CloudFitTuiBand>;

export default meta;
type Story = StoryObj<typeof meta>;

const WIDE = { cols: 118, rows: 6, caption: 'Wide: a 120-column terminal (118 x 6 box)' };
const STANDARD = { cols: 78, rows: 6, caption: 'Standard: an 80-column terminal (78 x 6 box)' };
const NARROW = { cols: 58, rows: 6, caption: 'Narrow: below 60 columns, counts only (58 x 6 box)' };

export const Wide: Story = { name: 'Synthetic: wide', args: { state: SYNTHETIC, ...WIDE } };
export const Standard: Story = {
  name: 'Synthetic: 80 columns',
  args: { state: SYNTHETIC, ...STANDARD },
};
export const Narrow: Story = { name: 'Synthetic: narrow', args: { state: SYNTHETIC, ...NARROW } };
export const StaleWide: Story = {
  name: 'Synthetic: every measurement stale, wide',
  args: { state: SYNTHETIC_MONTH_LATER, ...WIDE },
};
export const DevelopSetTall: Story = {
  name: 'Synthetic: develop set chosen in the web panel, 118 x 10',
  args: {
    state: SYNTHETIC_DEVSET,
    cols: 118,
    rows: 10,
    caption: 'A taller band (118 x 10): the develop set line under the rental summary',
  },
};
export const LoadingWide: Story = { name: 'Loading, wide', args: { state: LOADING, ...WIDE } };
