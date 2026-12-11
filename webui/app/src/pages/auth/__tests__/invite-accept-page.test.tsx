/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page (specs/Design-System/WebUI/auth.md §2.5): the card names
 * who invited whom to what (AUTH-40), a link opened under another account says
 * so and offers to switch (AUTH-46), and a revoked, expired or used
 * invitation offers no Accept (AUTH-43, AUTH-44, AUTH-47). The ViewModel runs
 * over the stand-in auth services; the View is the production page.
 */

import { MetaProvider } from '@solidjs/meta';
import { MemoryRouter, Route, createMemoryHistory } from '@solidjs/router';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { FixedPlatformProvider } from '../../../contexts/PlatformContext';
import { HOSTED_CAPABILITIES } from '../../../stand-ins/capabilities';
import { createStandInAuthPageServices, type StandInAuthOptions } from '../../../stand-ins/auth';
import { InviteAcceptPageView } from '../InviteAcceptPageView';
import { createInviteAcceptPageVM, type InviteAcceptPageVM } from '../invite-accept-page-vm';
import type { InvitationLookup } from '../invitation-details';

afterEach(() => {
  cleanup();
});

const TOKEN = 'invite tok/1';

/** Acme Corp's pending invitation of alice@example.com, sent by Jane Smith. */
const PENDING: InvitationLookup = {
  kind: 'found',
  details: {
    organization: 'Acme Corp',
    inviter: 'Jane Smith',
    role: 'member',
    email: 'alice@example.com',
    status: 'pending',
  },
};

function vmFor(options: StandInAuthOptions): {
  vm: InviteAcceptPageVM;
  navigate: ReturnType<typeof vi.fn>;
} {
  const navigate = vi.fn();
  const vm = createInviteAcceptPageVM(
    createStandInAuthPageServices(options),
    () => TOKEN,
    navigate,
  );
  return { vm, navigate };
}

/** Render the production page over a loaded ViewModel on a hosted deployment. */
async function renderPage(options: StandInAuthOptions) {
  const { vm } = vmFor(options);
  const history = createMemoryHistory();
  history.set({ value: '/auth/invite/x' });
  const utils = render(() => (
    <MetaProvider>
      <MemoryRouter history={history}>
        <Route
          path="*"
          component={() => (
            <FixedPlatformProvider capabilities={HOSTED_CAPABILITIES}>
              <InviteAcceptPageView vm={vm} />
            </FixedPlatformProvider>
          )}
        />
      </MemoryRouter>
    </MetaProvider>
  ));
  await vi.waitFor(() => expect(vm.state()).not.toBe('loading'));
  return { ...utils, vm };
}

describe('WBG-M8: an invitation opened under another account says so', () => {
  it('an_invitation_for_another_email_offers_to_switch_account', async () => {
    const { vm, navigate } = vmFor({
      invitationDetails: PENDING,
      signedInEmail: 'bob@example.com',
      signOut: true,
    });
    await vm.load();

    // The mismatch, with both emails, and the switch as the only action.
    expect(vm.state()).toBe('other-account');
    expect(vm.invitation()?.email).toBe('alice@example.com');
    expect(vm.signedInEmail()).toBe('bob@example.com');
    expect(vm.primaryAction()).toBe('switch-account');
    // The switch signs out and returns to this invitation with its token.
    expect(vm.switchAccountHref()).toBe(`/auth/login?invite=${encodeURIComponent(TOKEN)}`);
    await vm.switchAccount();
    expect(navigate).toHaveBeenCalledWith(`/auth/login?invite=${encodeURIComponent(TOKEN)}`, {
      replace: true,
    });

    // A sign-out the server cannot confirm keeps the page and says so.
    const stuck = vmFor({
      invitationDetails: PENDING,
      signedInEmail: 'bob@example.com',
      signOut: false,
    });
    await stuck.vm.load();
    await stuck.vm.switchAccount();
    expect(stuck.navigate).not.toHaveBeenCalled();
    expect(stuck.vm.state()).toBe('other-account');
    expect(stuck.vm.message()).toMatch(/could not sign out/i);

    // Control: signed in as the invited address (in another case), Accept is the primary action.
    const same = vmFor({ invitationDetails: PENDING, signedInEmail: 'Alice@Example.com' });
    await same.vm.load();
    expect(same.vm.state()).toBe('idle');
    expect(same.vm.primaryAction()).toBe('accept');
  });

  it('an_invitation_names_its_organization_inviter_and_role', async () => {
    await renderPage({ invitationDetails: PENDING, signedInEmail: null });

    // AUTH-3/40: the heading names the organization; the card names the
    // inviter, the role and the invited email, before the accept action.
    expect(screen.getByRole('heading', { level: 1 }).textContent).toBe('Join Acme Corp');
    const details = screen.getByTestId('invite-details');
    expect(details.textContent).toContain('Jane Smith invited you to join Acme Corp as Member');
    expect(details.textContent).toContain('alice@example.com');
    const accept = screen.getByRole('button', { name: 'Accept invitation' });
    expect(details.compareDocumentPosition(accept) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    cleanup();

    // Control: expired (AUTH-44), revoked or unknown (404, AUTH-43) and
    // already accepted (AUTH-47) each show their own state and no Accept.
    const expired = await renderPage({
      invitationDetails: { kind: 'found', details: { ...PENDING.details, status: 'expired' } },
    });
    expect(expired.container.textContent).toMatch(/invitation has expired/i);
    expect(expired.container.textContent).toMatch(/ask the organization admin/i);
    expect(screen.queryByRole('button', { name: 'Accept invitation' })).toBeNull();
    cleanup();

    const revoked = await renderPage({ invitationDetails: { kind: 'not-found' } });
    expect(revoked.container.textContent).toMatch(/no longer valid/i);
    expect(revoked.container.textContent).toMatch(/ask the organization admin/i);
    expect(screen.queryByRole('button', { name: 'Accept invitation' })).toBeNull();
    cleanup();

    const accepted = await renderPage({
      invitationDetails: { kind: 'found', details: { ...PENDING.details, status: 'accepted' } },
    });
    expect(accepted.container.textContent).toMatch(/already been used/i);
    expect(screen.getByRole('link', { name: 'Sign in' })).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Accept invitation' })).toBeNull();
  });

  it('a_refused_acceptance_under_another_account_shows_the_switch_state', async () => {
    // The page could not tell at load (the account was unknown); the server
    // refuses the acceptance, and the account is then another one.
    const emails = [null, 'bob@example.com'];
    const { vm } = vmFor({
      invitationDetails: PENDING,
      signedInEmail: () => emails.shift() ?? null,
      acceptInvitation: { ok: false, error: 'This invitation was sent to a different email.' },
    });
    await vm.load();
    expect(vm.primaryAction()).toBe('accept');
    await vm.accept();
    expect(vm.state()).toBe('other-account');
    expect(vm.signedInEmail()).toBe('bob@example.com');
    expect(vm.primaryAction()).toBe('switch-account');

    // Control: a refusal while signed in as the invited address stays a plain error.
    const same = vmFor({
      invitationDetails: PENDING,
      signedInEmail: 'alice@example.com',
      acceptInvitation: { ok: false, error: 'Seat limit reached for this plan' },
    });
    await same.vm.load();
    await same.vm.accept();
    expect(same.vm.state()).toBe('error');
    expect(same.vm.message()).toBe('Seat limit reached for this plan');
  });

  it('an_invitation_whose_lookup_rejects_still_offers_accept', async () => {
    // Services that reject (not the live ones, which answer `unavailable`)
    // must not leave the page loading: it offers Accept without the details.
    const services = createStandInAuthPageServices({});
    const vm = createInviteAcceptPageVM(
      { ...services, invitationDetails: () => Promise.reject(new Error('offline')) },
      () => TOKEN,
      vi.fn(),
    );
    await vm.load();
    expect(vm.state()).toBe('idle');
    expect(vm.invitation()).toBeNull();
    expect(vm.primaryAction()).toBe('accept');
  });
});
