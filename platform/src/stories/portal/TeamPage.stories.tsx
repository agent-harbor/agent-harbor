/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Team Management Page.
 *
 * Two-tab layout (Members and Invitations) with invite modal.
 * The component uses hardcoded mock data internally, so stories
 * render the default state with all mock members and invitations.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import TeamRoute from '~/routes/portal/team';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Portal/TeamPage',
  component: TeamRoute,
  decorators: [withPageLayout, withMockApi({})],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof TeamRoute>;

type Story = StoryObj<typeof TeamRoute>;

/**
 * Members tab with sample data (3 members: admin, operator, viewer).
 * This is the default view when the page loads.
 */
export const MembersTab: Story = {};
