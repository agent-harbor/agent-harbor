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

export interface AuthPageServices {
  /** The account calls the platform's sign-in, sign-up and password-reset forms make. */
  api: AuthApi;
  verifyEmail: (token: string) => Promise<AuthSubmissionState<{ message: string }>>;
  acceptInvitation: (
    token: string,
  ) => Promise<AuthSubmissionState<{ message: string; orgId?: string }>>;
  decideDevice: (decision: DeviceDecision, userCode: string) => Promise<SubmitDecisionResult>;
}
