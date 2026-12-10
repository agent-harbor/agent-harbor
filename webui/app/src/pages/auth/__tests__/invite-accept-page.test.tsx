/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page (auth.md § 2.5): the production View over the
 * production ViewModel and the stand-in auth services. The card names the
 * organization, the inviter, the role and the invited email (AUTH-40); a
 * signed-in account with another email is told so and offered to sign in as
 * the invited one (AUTH-46); an expired, unknown or used invitation shows its
 * state with no Accept (AUTH-43, AUTH-44, AUTH-47). Each test writes its log
 * before it waits for the page, so a wait that times out names it too.
 */

import { mkdirSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { randomUUID } from 'node:crypto';

import { cleanup, fireEvent, render, screen } from '@solidjs/testing-library';
import { createRoot, createSignal } from 'solid-js';
import { afterEach, describe, expect, it } from 'vitest';

import { FixedPlatformProvider } from '../../../contexts/PlatformContext';
import { createStandInAuthPageServices, type StandInAuthOptions } from '../../../stand-ins/auth';
import { HOSTED_CAPABILITIES } from '../../../stand-ins/capabilities';
import { InviteAcceptPageView } from '../InviteAcceptPageView';
import { createInviteAcceptPageVM, roleLabel } from '../invite-accept-page-vm';
import type { AuthPageServices, InvitationDetails } from '../services';

afterEach(cleanup);

const settle = () => new Promise(done => setTimeout(done, 0));

/** A test's log file: written at once, rewritten by `add`; `path` goes in every message. */
function testLog(name: string) {
  const logDir = resolve(process.cwd(), '../../target/test-logs/webui');
  mkdirSync(logDir, { recursive: true });
  const file = resolve(logDir, `invite-accept-${name}-${Date.now()}-${randomUUID()}.log`);
  const lines: string[] = [`test: ${name}`];
  writeFileSync(file, `${lines.join('\n')}\n`);
  return {
    path: `log: ${file}`,
    add(...more: string[]) {
      lines.push(...more);
      writeFileSync(file, `${lines.join('\n')}\n`);
    },
  };
}

/** Await a `findBy…`, naming the log when it times out. */
async function found<T>(log: { path: string }, query: Promise<T>): Promise<T> {
  try {
    return await query;
  } catch (error) {
    throw new Error(`${error instanceof Error ? error.message : String(error)}\n${log.path}`);
  }
}

const ALICE = {
  organization: 'Acme Corp',
  role: 'member',
  email: 'alice@example.com',
  inviter: 'Jane Smith',
  status: 'pending' as const,
  expiresAt: '2026-12-24T12:00:00.000Z',
};

function setup(
  options: StandInAuthOptions,
  token: () => string = () => 'tok-1',
  change: (services: AuthPageServices) => void = () => undefined,
) {
  const services = createStandInAuthPageServices(options);
  change(services);
  let signOuts = 0;
  const signOut = services.signOut;
  services.signOut = async () => {
    signOuts += 1;
    return signOut();
  };
  const visits: string[] = [];
  const vm = createInviteAcceptPageVM(services, token, path => visits.push(path));
  return { vm, visits, signOuts: () => signOuts };
}

function renderPage(
  options: StandInAuthOptions,
  change: (services: AuthPageServices) => void = () => undefined,
) {
  let page!: ReturnType<typeof setup>;
  // A hosted deployment, as the stories' AuthPageFrame: the page needs the auth feature.
  render(() => {
    page = setup(options, () => 'tok-1', change);
    return (
      <FixedPlatformProvider capabilities={HOSTED_CAPABILITIES}>
        <InviteAcceptPageView vm={page.vm} />
      </FixedPlatformProvider>
    );
  });
  return page;
}

const card = () => screen.getByTestId('invite-accept');
const footerLink = () => screen.queryByRole('link', { name: 'Sign in to a different account' });

describe('the invitation page (auth.md § 2.5)', () => {
  it('an_invitation_for_another_email_offers_to_switch_account', async () => {
    const vmLog = testLog('another-account-vm');
    await createRoot(async dispose => {
      const { vm, visits, signOuts } = setup({
        invitation: ALICE,
        signedInEmail: 'bob@example.com',
      });
      await settle();
      vmLog.add(`link=${vm.link()} mismatch=${JSON.stringify(vm.mismatch())}`);
      expect(vm.link(), vmLog.path).toBe('another-account');
      expect(vm.mismatch(), vmLog.path).toEqual({
        invited: 'alice@example.com',
        signedIn: 'bob@example.com',
      });
      await vm.switchAccount();
      vmLog.add(`signOuts=${signOuts()} visits=${JSON.stringify(visits)}`);
      expect(signOuts(), vmLog.path).toBe(1);
      // Back to this invitation, its token kept, through the sign-in page.
      expect(visits, vmLog.path).toEqual(['/auth/login?invite=tok-1']);
      dispose();
    });

    const log = testLog('another-account-view');
    renderPage({ invitation: ALICE, signedInEmail: 'bob@example.com' });
    const switchButton = await found(
      log,
      screen.findByRole('button', { name: 'Sign in as alice@example.com' }),
    );
    log.add(card().textContent ?? '');
    expect(card().textContent, log.path).toContain(
      'This invitation is for alice@example.com; you are signed in as bob@example.com.',
    );
    expect(switchButton.className, log.path).toContain('btn-primary');
    expect(screen.queryByRole('button', { name: 'Accept invitation' }), log.path).toBeNull();
    // The card's own sign-in replaces the footer's.
    expect(footerLink(), log.path).toBeNull();
  });

  it('signed in as the invited email, Accept invitation is the primary action (control)', async () => {
    const log = testLog('same-account');
    renderPage({ invitation: ALICE, signedInEmail: 'Alice@Example.com' });
    const accept = await found(log, screen.findByRole('button', { name: 'Accept invitation' }));
    log.add(card().textContent ?? '');
    expect(screen.queryByRole('button', { name: /^Sign in as/ }), log.path).toBeNull();
    expect(accept.className, log.path).toContain('btn-primary');
  });

  it('a sign-out that fails says so, keeps the page and moves focus to the message', async () => {
    const log = testLog('sign-out-fails');
    let answer!: (signedOut: boolean) => void;
    const { visits } = renderPage({ invitation: ALICE, signedInEmail: 'bob@example.com' }, s => {
      s.signOut = () => new Promise<boolean>(done => (answer = done));
    });
    const button = await found(
      log,
      screen.findByRole('button', { name: 'Sign in as alice@example.com' }),
    );
    fireEvent.click(button);
    await settle();
    log.add(
      `busy: ${button.textContent ?? ''} disabled=${String(button.hasAttribute('disabled'))}`,
    );
    expect(button.textContent, log.path).toBe('Signing out…');
    expect(button.hasAttribute('disabled'), log.path).toBe(true);
    answer(false);
    const message = await found(log, screen.findByTestId('invite-switch-error'));
    await settle();
    log.add(`message: ${message.textContent ?? ''}`, `visits=${JSON.stringify(visits)}`);
    expect(message.textContent, log.path).toContain('Could not sign out');
    expect(document.activeElement, log.path).toBe(message);
    expect(visits, log.path).toEqual([]);
  });

  it('an_invitation_names_its_organization_inviter_and_role', async () => {
    const log = testLog('names');
    renderPage({ invitation: ALICE, signedInEmail: null });
    // While the details load: a still skeleton of the lines, no Accept (AUTH-41, AUTH-113).
    const skeleton = card().querySelector('[data-skeleton]');
    log.add(`loading: ${card().innerHTML}`);
    expect(skeleton, log.path).not.toBeNull();
    expect(skeleton?.querySelector('.animate-pulse'), log.path).toBeNull();
    expect(screen.queryByRole('button', { name: 'Accept invitation' }), log.path).toBeNull();
    const accept = await found(log, screen.findByRole('button', { name: 'Accept invitation' }));
    const details = screen.getByTestId('invite-details');
    log.add(card().textContent ?? '');
    expect(details.textContent, log.path).toContain(
      'Jane Smith invited you to join Acme Corp as Member',
    );
    expect(details.textContent, log.path).toContain('alice@example.com');
    expect(screen.getByTestId('invite-read-status').textContent, log.path).toBe(
      'Invitation to Acme Corp loaded.',
    );
    // The heading names the organization (AUTH-3).
    expect(screen.getByRole('heading', { level: 1 }).textContent, log.path).toBe('Join Acme Corp');
    // The details come before the accept action.
    expect(
      details.compareDocumentPosition(accept) & Node.DOCUMENT_POSITION_FOLLOWING,
      log.path,
    ).toBeTruthy();
  });

  it('an invitation without an inviter names the organization and role', async () => {
    const log = testLog('no-inviter');
    const { inviter: _inviter, ...noInviter } = ALICE;
    renderPage({ invitation: noInviter, signedInEmail: null });
    await found(log, screen.findByRole('button', { name: 'Accept invitation' }));
    log.add(card().textContent ?? '');
    expect(screen.getByTestId('invite-details').textContent, log.path).toContain(
      "You've been invited to join Acme Corp as Member",
    );
  });

  it('details that cannot be read leave Accept with the generic copy', async () => {
    const log = testLog('unreadable');
    renderPage({ signedInEmail: null }, s => {
      s.readInvitation = () => Promise.reject(new Error('The invitation could not be read (500).'));
    });
    await found(log, screen.findByRole('button', { name: 'Accept invitation' }));
    log.add(card().textContent ?? '');
    expect(screen.queryByTestId('invite-details'), log.path).toBeNull();
    expect(card().textContent, log.path).toContain('You have been invited to join an organization');
    expect(screen.getByRole('heading', { level: 1 }).textContent, log.path).toBe(
      'Join an organization',
    );
  });

  it('an expired, unknown or accepted invitation shows its state and no Accept (control)', async () => {
    const cases: {
      name: string;
      options: StandInAuthOptions;
      text: RegExp;
      link?: [string, string];
    }[] = [
      {
        name: 'expired',
        options: { invitation: { ...ALICE, status: 'expired' }, signedInEmail: null },
        text: /has expired/i,
      },
      {
        name: 'not-found',
        options: { invitation: 'not-found', signedInEmail: null },
        text: /no longer valid/i,
      },
      {
        // Signed out: the plain sign-in, since the invitation's own leads back here.
        name: 'accepted',
        options: { invitation: { ...ALICE, status: 'accepted' }, signedInEmail: null },
        text: /already been used/i,
        link: ['Sign in', '/auth/login'],
      },
      {
        name: 'accepted-signed-in',
        options: {
          invitation: { ...ALICE, status: 'accepted' },
          // The invited account, whatever the case of its email.
          signedInEmail: 'Alice@Example.com',
        },
        text: /already been used/i,
        link: ['Go to dashboard', '/'],
      },
      {
        // Another account is not a member: no dashboard to promise it.
        name: 'accepted-other-account',
        options: {
          invitation: { ...ALICE, status: 'accepted' },
          signedInEmail: 'bob@example.com',
        },
        text: /already been used/i,
        link: ['Sign in', '/auth/login'],
      },
    ];
    for (const { name, options, text, link } of cases) {
      const log = testLog(`state-${name}`);
      renderPage(options);
      // The visible message, not the status region that announces it.
      await found(log, screen.findByText(text, { ignore: '.sr-only, script, style' }));
      log.add(card().textContent ?? '');
      expect(screen.queryByRole('button', { name: 'Accept invitation' }), log.path).toBeNull();
      if (link) {
        expect(screen.getByRole('link', { name: link[0] }).getAttribute('href'), log.path).toBe(
          link[1],
        );
        expect(footerLink(), log.path).toBeNull();
        expect(screen.getByTestId('invite-read-status').textContent, log.path).toBe(
          'The invitation to Acme Corp has already been used.',
        );
      }
      cleanup();
    }
  });

  it('a new token starts afresh and drops the answers for the old one', async () => {
    const log = testLog('token-change');
    const reads = new Map<string, (details: InvitationDetails | 'not-found') => void>();
    let accepted!: (result: Awaited<ReturnType<AuthPageServices['acceptInvitation']>>) => void;
    let signedOut!: (done: boolean) => void;
    let accountReads = 0;
    const [token, setToken] = createSignal('tok-a');
    await createRoot(async dispose => {
      const { vm, visits } = setup({}, token, s => {
        s.readInvitation = t => new Promise(done => reads.set(t, done));
        // bob for tok-a's and tok-b's reads, both before the sign-out ends;
        // nobody once it has.
        s.signedInEmail = async () => {
          accountReads += 1;
          return accountReads <= 2 ? 'bob@example.com' : null;
        };
        s.acceptInvitation = () => new Promise(done => (accepted = done));
        s.signOut = () => new Promise(done => (signedOut = done));
      });
      await settle();
      // tok-a: its details, an acceptance and a sign-out all still in flight.
      void vm.accept();
      void vm.switchAccount();
      log.add(`tok-a: link=${vm.link()} state=${vm.state()} switching=${vm.switching()}`);
      expect(vm.state(), log.path).toBe('submitting');
      expect(vm.switching(), log.path).toBe(true);

      // tok-b: its account read answers bob at once; its details wait.
      setToken('tok-b');
      await settle();
      log.add(`tok-b: link=${vm.link()} state=${vm.state()} switching=${vm.switching()}`);
      expect(vm.link(), log.path).toBe('loading');
      expect(vm.state(), log.path).toBe('idle');
      expect(vm.switching(), log.path).toBe(false);

      // The sign-out ends the session after tok-b's account read: the account
      // is read again, and nothing navigates.
      signedOut(true);
      await settle();
      log.add(`after sign-out: accountReads=${accountReads} visits=${JSON.stringify(visits)}`);
      expect(accountReads, log.path).toBe(3);

      // tok-b's details land first, tok-a's late answers after them.
      reads.get('tok-b')?.({ ...ALICE, organization: 'Beta Ltd' });
      await settle();
      reads.get('tok-a')?.('not-found');
      accepted({ status: 'success', fieldErrors: {}, serverError: '', result: { message: 'ok' } });
      await settle();
      log.add(
        `end: link=${vm.link()} org=${vm.invitation()?.organization ?? ''} state=${vm.state()}`,
        `signedIn=${String(vm.signedInEmail())} visits=${JSON.stringify(visits)}`,
      );
      // Not tok-a's not-found, and not bob, who signed out before tok-b's read answered.
      expect(vm.link(), log.path).toBe('ready');
      expect(vm.invitation()?.organization, log.path).toBe('Beta Ltd');
      expect(vm.signedInEmail(), log.path).toBeNull();
      expect(vm.state(), log.path).toBe('idle');
      expect(vm.switching(), log.path).toBe(false);
      expect(visits, log.path).toEqual([]);
      dispose();
    });
  });

  it('a sign-out that ends after the new token was read shows nobody signed in', async () => {
    const log = testLog('sign-out-after-read');
    let signedOut!: (done: boolean) => void;
    let accountReads = 0;
    const [token, setToken] = createSignal('tok-a');
    await createRoot(async dispose => {
      const { vm, visits } = setup({ invitation: ALICE }, token, s => {
        // bob until the sign-out ends; nobody after it.
        s.signedInEmail = async () => {
          accountReads += 1;
          return accountReads <= 2 ? 'bob@example.com' : null;
        };
        s.signOut = () => new Promise(done => (signedOut = done));
      });
      await settle();
      void vm.switchAccount();
      // tok-b is read completely, as bob, while the sign-out is still in flight.
      setToken('tok-b');
      await settle();
      log.add(`tok-b read: link=${vm.link()} signedIn=${String(vm.signedInEmail())}`);
      expect(vm.link(), log.path).toBe('another-account');
      expect(vm.signedInEmail(), log.path).toBe('bob@example.com');

      // The session ends: the page reads the account again and shows its answer.
      signedOut(true);
      await settle();
      log.add(
        `after sign-out: link=${vm.link()} signedIn=${String(vm.signedInEmail())}`,
        `accountReads=${accountReads} visits=${JSON.stringify(visits)}`,
      );
      expect(vm.signedInEmail(), log.path).toBeNull();
      expect(vm.link(), log.path).toBe('ready');
      expect(visits, log.path).toEqual([]);
      dispose();
    });
  });

  it('a refused acceptance moves focus to its message', async () => {
    const log = testLog('accept-refused');
    renderPage({
      invitation: ALICE,
      signedInEmail: 'alice@example.com',
      acceptInvitation: { ok: false, error: 'This invitation has expired.' },
    });
    fireEvent.click(await found(log, screen.findByRole('button', { name: 'Accept invitation' })));
    const message = await found(log, screen.findByTestId('invite-accept-error'));
    await settle();
    log.add(`message: ${message.textContent ?? ''}`);
    expect(message.textContent, log.path).toContain('This invitation has expired.');
    expect(document.activeElement, log.path).toBe(message);
  });

  it('a role reads as words with a capital', () => {
    const log = testLog('role-label');
    const labels = ['member', 'org_admin', 'team-admin'].map(roleLabel);
    log.add(JSON.stringify(labels));
    expect(labels, log.path).toEqual(['Member', 'Org admin', 'Team admin']);
  });

  it('Accept still accepts once the details are read', async () => {
    const log = testLog('accept');
    const { visits } = renderPage({ invitation: ALICE, signedInEmail: 'alice@example.com' });
    fireEvent.click(await found(log, screen.findByRole('button', { name: 'Accept invitation' })));
    await settle();
    log.add(`visits=${JSON.stringify(visits)}`);
    expect(visits, log.path).toEqual(['/']);
  });
});
