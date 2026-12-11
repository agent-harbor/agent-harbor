/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the hosted auth pages' ViewModels may reach (WTA-AREQ3, WTA-AREQ10):
 * verifying an email address, reading and accepting an invitation (and, for
 * one opened under another account, the signed-in address and signing out:
 * auth.md AUTH-46), and approving or denying a device (RFC 8628). Each answer is the platform contract's
 * submission result; the route supplies the live services (the contract's
 * functions over the API client), a story the stand-in (`stand-ins/auth.ts`).
 */

import type { AuthApi } from '@agent-harbor/platform-contract/auth';
import type { AuthSubmissionState } from '@agent-harbor/platform-contract/viewmodel/auth-vm';
import type {
  DeviceDecision,
  SubmitDecisionResult,
} from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

import type { InvitationLookup } from './invitation-details';

export interface AuthPageServices {
  /** The account calls the platform's sign-in, sign-up and password-reset forms make. */
  api: AuthApi;
  verifyEmail: (token: string) => Promise<AuthSubmissionState<{ message: string }>>;
  acceptInvitation: (
    token: string,
  ) => Promise<AuthSubmissionState<{ message: string; orgId?: string }>>;
  /** The invitation behind a token (`GET /api/v1/auth/invite/:token`). */
  invitationDetails: (token: string) => Promise<InvitationLookup>;
  /** The signed-in account's email address; `null` when signed out or unknown. */
  signedInEmail: () => Promise<string | null>;
  /** Ends this browser's session; `false` when the server could not confirm it. */
  signOut: () => Promise<boolean>;
  decideDevice: (decision: DeviceDecision, userCode: string) => Promise<SubmitDecisionResult>;
}
