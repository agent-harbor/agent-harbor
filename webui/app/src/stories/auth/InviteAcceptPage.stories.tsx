/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Accept-invitation page stories (WTA-AREQ5): the production
 * InviteAcceptPageView over createInviteAcceptPageVM and the stand-in auth
 * services (`stand-ins/auth.ts`), on a hosted deployment; the play functions
 * press Accept.
 *
 * States covered: ValidInvitation (the details and Accept), LoadingDetails
 * (the details' skeleton), Loading (the acceptance in flight),
 * ExpiredInvitation (the server refuses it), ExpiredDetails (the details say
 * it expired), InvalidLink (no token: an error
 * and no Accept), NoLongerValid (a token the server does not know),
 * AlreadyUsed (an accepted invitation: "Sign in"), UsedSignedIn (the
 * same, signed in as the invited account: "Go to dashboard"), AnotherAccount
 * (signed in as another email than the invited one), SignOutFails (its
 * switch could not sign out).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';

import { InviteAcceptPageView } from '../../pages/auth/InviteAcceptPageView';
import { createInviteAcceptPageVM } from '../../pages/auth/invite-accept-page-vm';
import { standInServices } from '../../stand-ins';
import {
  STAND_IN_INVITATION,
  createStandInAuthPageServices,
  type StandInAuthOptions,
} from '../../stand-ins/auth';
import { AuthPageFrame } from './auth-page';

function page(token: string, options: StandInAuthOptions = {}) {
  const vm = createInviteAcceptPageVM(
    standInServices(createStandInAuthPageServices(options)),
    () => token,
    // A story stays on the page after accepting.
    () => undefined,
  );
  return (
    <AuthPageFrame>
      <InviteAcceptPageView vm={vm} />
    </AuthPageFrame>
  );
}

const meta = {
  title: 'Pages/Auth/InviteAccept',
  component: InviteAcceptPageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof InviteAcceptPageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** Press Accept once the page has rendered. */
async function pressAccept({ canvasElement }: { canvasElement: HTMLElement }) {
  const canvas = within(canvasElement);
  await userEvent.click(await canvas.findByRole('button', { name: 'Accept invitation' }));
}

/** A valid invitation: who invited you, to which organization, as what; ready to accept. */
export const ValidInvitation: Story = {
  render: () => page('invite-abc-123'),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByTestId('invite-details');
  },
};

/** The invitation's details while they load: a skeleton of their lines, no Accept. */
export const LoadingDetails: Story = {
  render: () => page('invite-details-loading', { invitation: 'pending' }),
};

/** Accepting: the play function presses Accept; the request never answers. */
export const Loading: Story = {
  render: () => page('invite-loading', { acceptInvitation: 'pending' }),
  play: pressAccept,
};

/** Expired invitation: the play function presses Accept and the server refuses it. */
export const ExpiredInvitation: Story = {
  render: () =>
    page('invite-expired', {
      acceptInvitation: {
        ok: false,
        error: 'This invitation has expired. Please ask the organization admin to send a new one.',
      },
    }),
  play: async (context: { canvasElement: HTMLElement }) => {
    await pressAccept(context);
    await within(context.canvasElement).findByText(/has expired/i);
  },
};

/** Invalid link: no token in the URL path. */
export const InvalidLink: Story = { render: () => page('') };

/** A token the server does not know (revoked or mistyped): no longer valid, no Accept. */
export const NoLongerValid: Story = {
  render: () => page('invite-revoked', { invitation: 'not-found' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByText(/no longer valid/i);
  },
};

/** An invitation whose details say it expired: no Accept to press. */
export const ExpiredDetails: Story = {
  render: () =>
    page('invite-expired-details', { invitation: { ...STAND_IN_INVITATION, status: 'expired' } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByText(/has expired/i);
  },
};

/** An invitation already accepted: it says so and offers "Sign in", no Accept. */
export const AlreadyUsed: Story = {
  render: () => page('invite-used', { invitation: { ...STAND_IN_INVITATION, status: 'accepted' } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByRole('link', { name: 'Sign in' });
  },
};

/**
 * Signed in as bob@example.com, the invitation is for alice@example.com: the
 * card names both and offers to sign in as the invited one.
 */
export const AnotherAccount: Story = {
  render: () => page('invite-another-account', { signedInEmail: 'bob@example.com' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByRole('button', { name: 'Sign in as alice@example.com' });
  },
};

/** An invitation already accepted, opened by the invited account: the way on is the dashboard. */
export const UsedSignedIn: Story = {
  render: () =>
    page('invite-used-signed-in', {
      invitation: { ...STAND_IN_INVITATION, status: 'accepted' },
      signedInEmail: STAND_IN_INVITATION.email,
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByRole('link', { name: 'Go to dashboard' });
  },
};

/** The switch to the invited account could not sign out: the page says so and stays. */
export const SignOutFails: Story = {
  render: () => page('invite-sign-out-fails', { signedInEmail: 'bob@example.com', signOut: false }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await userEvent.click(
      await canvas.findByRole('button', { name: 'Sign in as alice@example.com' }),
    );
    await canvas.findByText(/could not sign out/i);
  },
};
