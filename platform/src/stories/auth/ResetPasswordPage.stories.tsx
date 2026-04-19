/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Password Reset Page.
 *
 * Two modes:
 * - Request mode (no token): email input form
 * - Confirm mode (with token): new password form
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import ResetPasswordRoute from '~/routes/auth/reset-password';
import { withMockApi, withPageLayout } from '../decorators';

export default {
  title: 'Platform/Auth/ResetPasswordPage',
  component: ResetPasswordRoute,
  decorators: [
    withPageLayout,
    withMockApi({
      '/api/v1/auth/reset-password': {
        message: 'If an account exists with that email, a reset link has been sent.',
      },
      '/api/v1/auth/confirm-reset': { message: 'Password has been reset successfully.' },
    }),
  ],
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof ResetPasswordRoute>;

type Story = StoryObj<typeof ResetPasswordRoute>;

/**
 * Request mode: email input form to request a password reset link.
 * This is the default view when no token is present in the URL.
 */
export const RequestMode: Story = {};

/**
 * Error state: simulates a server-side failure on the request.
 */
export const RequestWithError: Story = {
  decorators: [
    withMockApi({
      '/api/v1/auth/reset-password': () => {
        throw new Error('Request failed. Please try again.');
      },
    }),
  ],
};
