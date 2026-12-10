/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Stories for the head-to-head comparison matrix of the Sandboxing & Security
 * page: every capability, and each capability group the filter narrows to.
 */

import type { Meta, StoryObj } from '@storybook/nextjs';
import ComparisonMatrix from './ComparisonMatrix';

const meta = {
  title: 'Security/ComparisonMatrix',
  component: ComparisonMatrix,
  parameters: { layout: 'padded' },
} satisfies Meta<typeof ComparisonMatrix>;

export default meta;
type Story = StoryObj<typeof meta>;

export const AllCapabilities: Story = {};

export const CopyOnWriteSnapshots: Story = { args: { initialHighlight: 'snapshots' } };

/** Includes the planned file-access approval row and its Planned label. */
export const PermissionGating: Story = { args: { initialHighlight: 'gating' } };

export const CgroupsV2Limits: Story = { args: { initialHighlight: 'limits' } };

export const IsolationAndNetwork: Story = { args: { initialHighlight: 'isolation' } };
