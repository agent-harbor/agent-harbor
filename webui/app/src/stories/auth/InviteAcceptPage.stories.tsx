/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * cspell:words inviteaccept
 *
 * Accept-invitation page stories (WTA-AREQ5): the production
 * InviteAcceptPageView over createInviteAcceptPageVM and the stand-in auth
 * services (`stand-ins/auth.ts`), on a hosted deployment; the play functions
 * press Accept.
 *
 * States covered (specs/Design-System/WebUI/auth.md §2.5): ValidInvitation
 * (the card names the inviter, the organization, the role and the email,
 * AUTH-40), DetailsLoading (the details skeleton, AUTH-41), Loading (the
 * acceptance in flight), ExpiredInvitation (AUTH-44), RefusedAcceptance (the
 * server refuses Accept), InvalidLink (no token) and RevokedInvitation (a
 * token the server answers with 404), both AUTH-43, AlreadyAccepted
 * (AUTH-47), and AnotherAccount (signed in as another address, AUTH-46).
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

/** The stand-in's invitation (Jane Smith invites alice@example.com to Acme Corp). */
function invitation() {
  if (STAND_IN_INVITATION.kind !== 'found') throw new Error('the stand-in invitation is found');
  return STAND_IN_INVITATION.details;
}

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

/** A valid invitation, ready to accept. */
export const ValidInvitation: Story = { render: () => page('invite-abc-123') };

/** The invitation's details are still being read: the skeleton (AUTH-41). */
export const DetailsLoading: Story = {
  render: () => page('invite-details-loading', { invitationDetails: 'pending' }),
};

/** Accepting: the play function presses Accept; the request never answers. */
export const Loading: Story = {
  render: () => page('invite-loading', { acceptInvitation: 'pending' }),
  play: pressAccept,
};

/** Expired invitation: the server reports it expired; no Accept (AUTH-44). */
export const ExpiredInvitation: Story = {
  render: () =>
    page('invite-expired', {
      invitationDetails: {
        kind: 'found',
        details: { ...invitation(), status: 'expired' },
      },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByText(/has expired/i);
  },
};

/** The server refuses Accept: the play function presses it and the reason is shown. */
export const RefusedAcceptance: Story = {
  render: () =>
    page('invite-refused', {
      acceptInvitation: { ok: false, error: 'Seat limit reached for this plan' },
    }),
  play: async (context: { canvasElement: HTMLElement }) => {
    await pressAccept(context);
    await within(context.canvasElement).findByText(/seat limit reached/i);
  },
};

/** Invalid link: no token in the URL path (AUTH-43). */
export const InvalidLink: Story = { render: () => page('') };

/** A revoked (or mistyped) invitation: the server answers 404 (AUTH-43). */
export const RevokedInvitation: Story = {
  render: () => page('invite-revoked', { invitationDetails: { kind: 'not-found' } }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByText(/no longer valid/i);
  },
};

/** An invitation already used: a "Sign in" link and no Accept (AUTH-47). */
export const AlreadyAccepted: Story = {
  render: () =>
    page('invite-accepted', {
      invitationDetails: {
        kind: 'found',
        details: { ...invitation(), status: 'accepted' },
      },
    }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByText(/already been used/i);
  },
};

/**
 * Opened under another account (`pages-auth-inviteaccept--another-account`):
 * the invitation is for alice@example.com, the browser is signed in as
 * bob@example.com; the card names both and offers "Sign in as
 * alice@example.com" (AUTH-46).
 */
export const AnotherAccount: Story = {
  render: () => page('invite-abc-123', { signedInEmail: 'bob@example.com' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    await within(canvasElement).findByRole('button', { name: 'Sign in as alice@example.com' });
  },
};
