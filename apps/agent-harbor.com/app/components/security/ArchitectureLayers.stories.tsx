/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stories for the security architecture overview of the "Secure Autonomy for
 * AI Agents" solution brief.
 */

import type { Meta, StoryObj } from '@storybook/nextjs';
import ArchitectureLayers from './ArchitectureLayers';

const meta = {
  title: 'Security/ArchitectureLayers',
  component: ArchitectureLayers,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof ArchitectureLayers>;

export default meta;
type Story = StoryObj<typeof meta>;

export const Default: Story = {};
