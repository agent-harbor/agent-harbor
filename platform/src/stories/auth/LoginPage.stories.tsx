/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Login Page.
 *
 * Renders the sign-in route component with mock API responses for
 * various states: idle, validation errors, loading, and server error.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import LoginRoute from '~/routes/auth/login';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Auth/LoginPage',
  component: LoginRoute,
  decorators: [
    withPageLayout,
    withMockApi({
      '/api/v1/auth/signin': {
        accessToken: 'mock-token',
        refreshToken: 'mock-refresh',
        user: { id: 'u-1', email: 'test@example.com' },
      },
    }),
  ],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof LoginRoute>;

type Story = StoryObj<typeof LoginRoute>;

/**
 * Empty form (default idle state).
 * User sees email and password inputs with OAuth placeholder buttons.
 */
export const Default: Story = {};

/**
 * Error state: simulates wrong credentials by returning a failed response.
 * The user must interact with the form to trigger the error display.
 */
export const WithServerError: Story = {
  decorators: [
    withMockApi({
      '/api/v1/auth/signin': (_url: string, _init?: RequestInit) => {
        throw new Error('Invalid email or password');
      },
    }),
  ],
};
