/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page (auth.md § 2.5): the production View over the
 * production ViewModel and the stand-in auth services. The card names the
 * organization, the inviter, the role and the invited email (AUTH-40); a
 * signed-in account with another email is told so and offered to sign in as
 * the invited one (AUTH-46); an expired, unknown or used invitation shows its
 * state with no Accept (AUTH-43, AUTH-44, AUTH-47).
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createRoot } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { FixedPlatformProvider } from '../../../contexts/PlatformContext';
import { createStandInAuthPageServices, type StandInAuthOptions } from '../../../stand-ins/auth';
import { HOSTED_CAPABILITIES } from '../../../stand-ins/capabilities';
import { InviteAcceptPageView } from '../InviteAcceptPageView';
import { createInviteAcceptPageVM } from '../invite-accept-page-vm';

afterEach(cleanup);

const settle = () => new Promise(done => setTimeout(done, 0));

/** A unique log file for one test; its path goes in the assertion messages. */
function writeTestLog(name: string, lines: string[]): string {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const path = resolve(logDir, `invite-accept-${name}-${Date.now()}-${randomUUID()}.log`);
  writeFileSync(path, `${lines.join('\n')}\n`);
  return `log: ${path}`;
}

const ALICE = {
  organization: 'Acme Corp',
  role: 'member',
  email: 'alice@example.com',
  inviter: 'Jane Smith',
  status: 'pending' as const,
  expiresAt: '2026-12-24T12:00:00.000Z',
};

function setup(options: StandInAuthOptions, token = 'tok-1') {
  const services = createStandInAuthPageServices(options);
  let signOuts = 0;
  const signOut = services.signOut;
  services.signOut = async () => {
    signOuts += 1;
    return signOut();
  };
  const visits: string[] = [];
  const vm = createInviteAcceptPageVM(
    services,
    () => token,
    path => visits.push(path),
  );
  return { vm, visits, signOuts: () => signOuts };
}

function renderPage(options: StandInAuthOptions, token = 'tok-1') {
  const page = setup(options, token);
  // A hosted deployment, as the stories' AuthPageFrame: the page needs the auth feature.
  render(() => (
    <FixedPlatformProvider capabilities={HOSTED_CAPABILITIES}>
      <InviteAcceptPageView vm={page.vm} />
    </FixedPlatformProvider>
  ));
  return page;
}

const card = () => screen.getByTestId('invite-accept');

describe('the invitation page (auth.md § 2.5)', () => {
  it('an_invitation_for_another_email_offers_to_switch_account', async () => {
    const lines = ['invitation=alice@example.com; signed in as bob@example.com'];
    await createRoot(async dispose => {
      const { vm, visits, signOuts } = setup({
        invitation: ALICE,
        signedInEmail: 'bob@example.com',
      });
      await settle();
      lines.push(`link=${vm.link()} mismatch=${JSON.stringify(vm.mismatch())}`);
      const log = writeTestLog('another-account-vm', lines);
      expect(vm.link(), log).toBe('another-account');
      expect(vm.mismatch(), log).toEqual({
        invited: 'alice@example.com',
        signedIn: 'bob@example.com',
      });
      await vm.switchAccount();
      expect(signOuts(), log).toBe(1);
      // Back to this invitation, its token kept, through the sign-in page.
      expect(visits, log).toEqual(['/auth/login?invite=tok-1']);
      dispose();
    });

    renderPage({ invitation: ALICE, signedInEmail: 'bob@example.com' });
    const switchButton = await screen.findByRole('button', {
      name: 'Sign in as alice@example.com',
    });
    const log = writeTestLog('another-account-view', [card().textContent ?? '']);
    expect(card().textContent, log).toContain(
      'This invitation is for alice@example.com; you are signed in as bob@example.com.',
    );
    expect(switchButton.className, log).toContain('btn-primary');
    expect(screen.queryByRole('button', { name: 'Accept invitation' }), log).toBeNull();
  });

  it('signed in as the invited email, Accept invitation is the primary action (control)', async () => {
    renderPage({ invitation: ALICE, signedInEmail: 'Alice@Example.com' });
    const accept = await screen.findByRole('button', { name: 'Accept invitation' });
    const log = writeTestLog('same-account', [card().textContent ?? '']);
    expect(screen.queryByRole('button', { name: /^Sign in as/ }), log).toBeNull();
    expect(accept.className, log).toContain('btn-primary');
  });

  it('an_invitation_names_its_organization_inviter_and_role', async () => {
    renderPage({ invitation: ALICE, signedInEmail: null });
    // While the details load: a skeleton of the lines, no Accept (AUTH-41).
    expect(card().querySelector('[data-skeleton]')).not.toBeNull();
    const accept = await screen.findByRole('button', { name: 'Accept invitation' });
    const details = screen.getByTestId('invite-details');
    const log = writeTestLog('names', [card().textContent ?? '']);
    expect(details.textContent, log).toContain(
      'Jane Smith invited you to join Acme Corp as Member',
    );
    expect(details.textContent, log).toContain('alice@example.com');
    // The details come before the accept action.
    expect(
      details.compareDocumentPosition(accept) & Node.DOCUMENT_POSITION_FOLLOWING,
      log,
    ).toBeTruthy();
  });

  it('an invitation without an inviter names the organization and role', async () => {
    const { inviter: _inviter, ...noInviter } = ALICE;
    renderPage({ invitation: noInviter, signedInEmail: null });
    await screen.findByRole('button', { name: 'Accept invitation' });
    const log = writeTestLog('no-inviter', [card().textContent ?? '']);
    expect(screen.getByTestId('invite-details').textContent, log).toContain(
      "You've been invited to join Acme Corp as Member",
    );
  });

  it('an expired, unknown or accepted invitation shows its state and no Accept (control)', async () => {
    const lines: string[] = [];
    const cases: { name: string; options: StandInAuthOptions; text: RegExp }[] = [
      {
        name: 'expired',
        options: { invitation: { ...ALICE, status: 'expired' } },
        text: /expired/i,
      },
      { name: 'not-found', options: { invitation: 'not-found' }, text: /no longer valid/i },
      {
        name: 'accepted',
        options: { invitation: { ...ALICE, status: 'accepted' } },
        text: /already been used/i,
      },
    ];
    for (const { name, options, text } of cases) {
      renderPage({ ...options, signedInEmail: null });
      await screen.findByText(text);
      lines.push(`${name}: ${card().textContent ?? ''}`);
      const log = writeTestLog(`state-${name}`, lines);
      expect(screen.queryByRole('button', { name: 'Accept invitation' }), log).toBeNull();
      if (name === 'accepted') {
        expect(screen.getByRole('link', { name: 'Sign in' }).getAttribute('href'), log).toBe(
          '/auth/login?invite=tok-1',
        );
      }
      cleanup();
    }
  });

  it('Accept still accepts once the details are read', async () => {
    const { visits } = renderPage({ invitation: ALICE, signedInEmail: 'alice@example.com' });
    fireEvent.click(await screen.findByRole('button', { name: 'Accept invitation' }));
    await settle();
    const log = writeTestLog('accept', [`visits=${JSON.stringify(visits)}`]);
    expect(visits, log).toEqual(['/']);
  });
});
