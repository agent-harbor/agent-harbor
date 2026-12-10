/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stories for the label that says whether a capability ships today.
 */

import type { Meta, StoryObj } from '@storybook/nextjs';
import AvailabilityBadge from './AvailabilityBadge';

const meta = {
  title: 'Security/AvailabilityBadge',
  component: AvailabilityBadge,
  parameters: { layout: 'centered' },
} satisfies Meta<typeof AvailabilityBadge>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Available: Story = { args: { availability: 'shipped' } };

export const Planned: Story = { args: { availability: 'planned' } };
