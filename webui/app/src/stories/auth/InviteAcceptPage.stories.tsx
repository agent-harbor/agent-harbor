/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Accept-invitation page stories (WTA-AREQ5): the production
 * InviteAcceptPageView over createInviteAcceptPageVM and the stand-in auth
 * services (`stand-ins/auth.ts`), on a hosted deployment; the play functions
 * press Accept.
 *
 * States covered: ValidInvitation (ready to accept), Loading (the acceptance
 * in flight), ExpiredInvitation (the server refuses it), InvalidLink (no
 * token: an error and no Accept).
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';

import { InviteAcceptPageView } from '../../pages/auth/InviteAcceptPageView';
import { createInviteAcceptPageVM } from '../../pages/auth/invite-accept-page-vm';
import { standInServices } from '../../stand-ins';
import { createStandInAuthPageServices, type StandInAuthOptions } from '../../stand-ins/auth';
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

/** A valid invitation, ready to accept. */
export const ValidInvitation: Story = { render: () => page('invite-abc-123') };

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
