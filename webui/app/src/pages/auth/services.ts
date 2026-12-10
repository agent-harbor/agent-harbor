/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the hosted auth pages' ViewModels may reach (WTA-AREQ3, WTA-AREQ10):
 * verifying an email address, accepting an invitation, and approving or
 * denying a device (RFC 8628). Each answer is the platform contract's
 * submission result; the route supplies the live services (the contract's
 * functions over the API client), a story the stand-in (`stand-ins/auth.ts`).
 */

import type { AuthApi } from '@agent-harbor/platform-contract/auth';
import type { AuthSubmissionState } from '@agent-harbor/platform-contract/viewmodel/auth-vm';
import type {
  DeviceDecision,
  SubmitDecisionResult,
} from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

/**
 * An invitation as `GET /api/v1/auth/invite/:token` describes it, before
 * acceptance (AUTH-40, AUTH-44, AUTH-47).
 */
export interface InvitationDetails {
  organization: string;
  /** The role the invitation grants, as the server names it (`member`). */
  role: string;
  /** The email the invitation was issued to. */
  email: string;
  /** The inviter's display name, when the server names one. */
  inviter?: string;
  /** `pending` (acceptable), `accepted` (already used) or `expired`. */
  status: 'pending' | 'accepted' | 'expired';
  /** The invitation's expiry, ISO-8601 UTC. */
  expiresAt: string;
}

export interface AuthPageServices {
  /** The account calls the platform's sign-in, sign-up and password-reset forms make. */
  api: AuthApi;
  verifyEmail: (token: string) => Promise<AuthSubmissionState<{ message: string }>>;
  acceptInvitation: (
    token: string,
  ) => Promise<AuthSubmissionState<{ message: string; orgId?: string }>>;
  decideDevice: (decision: DeviceDecision, userCode: string) => Promise<SubmitDecisionResult>;
  /**
   * The invitation behind a token: its details, or `not-found` when the
   * server does not know the token (a mistyped or revoked invitation, AUTH-43).
   * Rejects when the details cannot be read for another reason.
   */
  readInvitation: (token: string) => Promise<InvitationDetails | 'not-found'>;
  /** The signed-in account's email, or `null` when nobody is signed in. */
  signedInEmail: () => Promise<string | null>;
  /** End this browser's session; `false` when it could not be ended. */
  signOut: () => Promise<boolean>;
}
