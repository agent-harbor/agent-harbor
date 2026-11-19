/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PMON-P1: the promotion panel on the Analytics screen, below the screen's own
 * tiles (the reference it must look like it belongs with), over the real
 * 2026-11-04 snapshot: across the grid row, as its `span: "row"` asks, and in
 * one cell, as a panel without `span` is placed. The first story is the reference alone. The
 * tiles' figures are hand-made; the panel is the plugin's own `renderWeb`
 * frame (see PromotionInContext).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { PromotionInContext } from './PromotionInContext';
import { REAL } from './fixtures';

const meta = {
  title: 'Promotion Monitor/On the Analytics screen',
  component: PromotionInContext,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof PromotionInContext>;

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
