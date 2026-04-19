/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Sign Up Page.
 *
 * Renders the registration route component with mock API responses.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import SignUpRoute from '~/routes/auth/signup';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Auth/SignupPage',
  component: SignUpRoute,
  decorators: [
    withPageLayout,
    withMockApi({
      '/api/v1/auth/signup': { message: 'Account created! Please check your email to verify.' },
    }),
  ],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof SignUpRoute>;

type Story = StoryObj<typeof SignUpRoute>;

/**
 * Empty form (default idle state).
 * Shows name, email, password, confirm password fields and terms checkbox.
 */
export const Default: Story = {};

/**
 * Error state: simulates a server-side registration failure.
 */
export const WithServerError: Story = {
  decorators: [
    withMockApi({
      '/api/v1/auth/signup': () => {
        throw new Error('An account with this email already exists');
      },
    }),
  ],
};
