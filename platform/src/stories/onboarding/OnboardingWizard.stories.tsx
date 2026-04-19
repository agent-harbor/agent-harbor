/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Onboarding Wizard.
 *
 * Multi-step wizard: Create Organization -> Choose Plan -> Invite Team.
 * The component manages its own step state, so stories start at step 1.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import OnboardingRoute from '~/routes/onboarding';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Onboarding/OnboardingWizard',
  component: OnboardingRoute,
  decorators: [
    withPageLayout,
    withMockApi({
      '/api/v1/orgs': { id: 'org-new', name: 'New Org', slug: 'new-org' },
      '/api/v1/orgs/org-new/invitations': { ok: true },
    }),
  ],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof OnboardingRoute>;

type Story = StoryObj<typeof OnboardingRoute>;

/**
 * Step 1: Create Organization.
 * The initial state with organization name and slug inputs.
 */
export const Step1CreateOrganization: Story = {};

/**
 * Error state: simulates a server error when creating the organization.
 */
export const WithServerError: Story = {
  decorators: [
    withMockApi({
      '/api/v1/orgs': () => {
        throw new Error('Organization slug is already taken');
      },
    }),
  ],
};
