/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Email-verification page stories (WTA-AREQ5): the production
 * VerifyEmailPageView over createVerifyEmailPageVM and the stand-in auth
 * services (`stand-ins/auth.ts`), on a hosted deployment. A story is the
 * link's token and the server's answer.
 *
 * States covered: Loading (the request in flight), Success, Error (an
 * expired token), MissingToken (no token in the link).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { VerifyEmailPageView } from '../../pages/auth/VerifyEmailPageView';
import { createVerifyEmailPageVM } from '../../pages/auth/verify-email-page-vm';
import { standInServices } from '../../stand-ins';
import { createStandInAuthPageServices, type StandInAuthOptions } from '../../stand-ins/auth';
import { AuthPageFrame } from './auth-page';

function page(token: string, options: StandInAuthOptions = {}) {
  const vm = createVerifyEmailPageVM(
    standInServices(createStandInAuthPageServices(options)),
    () => token,
  );
  return (
    <AuthPageFrame>
      <VerifyEmailPageView vm={vm} />
    </AuthPageFrame>
  );
}

const meta = {
  title: 'Pages/Auth/VerifyEmail',
  component: VerifyEmailPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof VerifyEmailPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Loading state: token present, verification in progress (the request never answers). */
export const Loading: Story = { render: () => page('abc123', { verifyEmail: 'pending' }) };

/** Success state: token verified successfully. */
export const Success: Story = {
  render: () =>
    page('valid-token-123', { verifyEmail: { ok: true, result: { message: 'Email verified' } } }),
};

/** Error state: verification failed (an expired token). */
export const Error: Story = {
  render: () =>
    page('expired-token', {
      verifyEmail: {
        ok: false,
        error: 'Verification token has expired. Please request a new verification email.',
      },
    }),
};

/** Missing token: no ?token= in the link. */
export const MissingToken: Story = { render: () => page('') };
