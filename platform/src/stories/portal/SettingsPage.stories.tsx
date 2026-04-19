/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Organization Settings Page.
 *
 * Displays org info (name, slug, plan, created date) with an editable
 * name field and a danger zone for deleting the organization.
 * The component uses hardcoded mock data (Acme Corp, team plan).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import SettingsRoute from '~/routes/portal/settings';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Portal/SettingsPage',
  component: SettingsRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof SettingsRoute>;

type Story = StoryObj<typeof SettingsRoute>;

/**
 * Default view showing organization information section
 * and danger zone with delete button.
 */
export const Default: Story = {};
