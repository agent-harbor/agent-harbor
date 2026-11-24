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

import type { AuthPageServices } from '../pages/auth/services';

export type StandInOutcome<T> = { ok: true; result: T } | { ok: false; error: string } | 'pending';

export interface StandInAuthOptions {
  verifyEmail?: StandInOutcome<{ message: string }>;
  acceptInvitation?: StandInOutcome<{ message: string }>;
  /** The device decision's result; default: the decision taken. */
  decideDevice?: SubmitDecisionResult | 'pending';
}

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
  return {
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
  };
}
