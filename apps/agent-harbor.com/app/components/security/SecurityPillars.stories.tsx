/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stories for the three capabilities the Sandboxing & Security page leads with:
 * copy-on-write snapshots, permission gating and cgroups v2 limits.
 */

import type { Meta, StoryObj } from '@storybook/nextjs';
import SecurityPillars from './SecurityPillars';

const meta = {
  title: 'Security/SecurityPillars',
  component: SecurityPillars,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof SecurityPillars>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};

/** One column, as the pillars stack below the `lg` breakpoint. */
export const Narrow: Story = {
  decorators: [
    Story => (
      <div className="max-w-sm">
        <Story />
      </div>
    ),
  ],
};
