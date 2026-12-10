/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hosted auth pages' stand-in services (WTA-AREQ10). Each answer is the
 * platform contract's submission result for one outcome the server gives:
 * a story chooses the outcome; `pending` never answers (a request in flight).
 * A missing token is refused as the contract refuses it, before any request.
 */

import type { AuthSubmissionState } from '@agent-harbor/platform-contract/viewmodel/auth-vm';
import type { SubmitDecisionResult } from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

import type { AuthPageServices, InvitationDetails } from '../pages/auth/services';

export type StandInOutcome<T> = { ok: true; result: T } | { ok: false; error: string } | 'pending';

export interface StandInAuthOptions {
  verifyEmail?: StandInOutcome<{ message: string }>;
  acceptInvitation?: StandInOutcome<{ message: string }>;
  /** The account calls' refusal (e.g. wrong password); default: each succeeds. */
  accountError?: string;
  /** The device decision's result; default: the decision taken. */
  decideDevice?: SubmitDecisionResult | 'pending';
  /**
   * The invitation's details (`GET /api/v1/auth/invite/:token`): the server
   * does not know the token (`not-found`) or never answers (`pending`);
   * default: a pending invitation to Acme Corp for alice@example.com.
   */
  invitation?: InvitationDetails | 'not-found' | 'pending';
  /** The signed-in account's email; default: nobody signed in. */
  signedInEmail?: string | null;
  /** Whether the sign-out ends the session; default: it does. */
  signOut?: boolean;
}

/** The stand-in invitation: pending, to Acme Corp, from Jane Smith. */
export const STAND_IN_INVITATION: InvitationDetails = {
  organization: 'Acme Corp',
  role: 'member',
  email: 'alice@example.com',
  inviter: 'Jane Smith',
  status: 'pending',
  expiresAt: '2026-12-24T12:00:00.000Z',
};

const never = <T>() => new Promise<T>(() => {});

function submission<T>(outcome: StandInOutcome<T>): Promise<AuthSubmissionState<T>> {
  if (outcome === 'pending') return never();
  return Promise.resolve(
    outcome.ok
      ? { status: 'success', fieldErrors: {}, serverError: '', result: outcome.result }
      : { status: 'error', fieldErrors: {}, serverError: outcome.error, result: null },
  );
}

function missingToken<T>(message: string): Promise<AuthSubmissionState<T>> {
  return Promise.resolve({
    status: 'error',
    fieldErrors: { token: message },
    serverError: '',
    result: null,
  });
}

export function createStandInAuthPageServices(options: StandInAuthOptions = {}): AuthPageServices {
  const account = async <T>(result: T): Promise<T> => {
    if (options.accountError) throw new Error(options.accountError);
    return result;
  };
  return {
    api: {
      signup: data =>
        account({ message: 'Check your email to verify your account.', userId: `u-${data.email}` }),
      signinBrowser: data =>
        account({ user: { id: 'u-1', email: data.email, name: 'Ada Lovelace' } }),
      resetPassword: () =>
        account({ message: 'If the address has an account, a reset link is on its way.' }),
      confirmResetPassword: () => account({ message: 'Password changed.' }),
      verifyEmail: () => account({ message: 'Email verified' }),
      acceptInvitation: () => account({ message: 'Invitation accepted.' }),
    },
    verifyEmail: token =>
      token
        ? submission(options.verifyEmail ?? { ok: true, result: { message: 'Email verified' } })
        : missingToken('No verification token found. Please use the link from your email.'),
    acceptInvitation: token =>
      token
        ? submission(
            options.acceptInvitation ?? { ok: true, result: { message: 'Invitation accepted.' } },
          )
        : missingToken('This invitation link is invalid.'),
    decideDevice: async decision => {
      const result = options.decideDevice;
      if (result === 'pending') return never();
      if (result) return result;
      return decision === 'approve'
        ? { state: 'approved', message: 'Device approved. You can return to your device.' }
        : { state: 'denied', message: 'Device denied. The login request was rejected.' };
    },
    readInvitation: async () => {
      const invitation = options.invitation ?? STAND_IN_INVITATION;
      if (invitation === 'pending') return never();
      return invitation;
    },
    signedInEmail: async () => options.signedInEmail ?? null,
    signOut: async () => options.signOut ?? true,
  };
}
