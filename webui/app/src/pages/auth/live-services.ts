/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hosted auth pages' live services: the platform contract's submissions
 * (the commercial implementations when the platform submodule is built in,
 * its open-source stubs otherwise) over the cookie-session-aware API client.
 * The invitation's details and the signed-in account are read with plain
 * same-origin requests, not the client's 401-to-sign-in transport: an
 * invitee who is not signed in stays on the invitation.
 */

import {
  submitAcceptInvitation,
  submitVerifyEmail,
} from '@agent-harbor/platform-contract/viewmodel/auth-vm';
import { submitDeviceDecision } from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

import { apiClient } from '../../lib/api';
import { signOut } from '../../lib/webui-session';
import type { AuthPageServices, InvitationDetails } from './services';

const STATUSES: readonly InvitationDetails['status'][] = ['pending', 'accepted', 'expired'];

/** How long a read waits before the page gives up on it and carries on without it. */
const READ_TIMEOUT_MS = 15_000;

const text = (value: unknown): string | undefined =>
  typeof value === 'string' && value !== '' ? value : undefined;

/**
 * `GET /api/v1/auth/invite/:token` (the platform's `InvitationDetailsResponse`,
 * camelCase): `orgName`, `email`, `role`, `expiresAt`, `status`, and the
 * inviter's display name as `inviterName` when the server sends one. A 404 is
 * a token the server does not know; any other failure, and no answer within
 * {@link READ_TIMEOUT_MS}, rejects.
 */
async function readInvitation(token: string): Promise<InvitationDetails | 'not-found'> {
  const response = await fetch(`/api/v1/auth/invite/${encodeURIComponent(token)}`, {
    credentials: 'same-origin',
    headers: { Accept: 'application/json' },
    signal: AbortSignal.timeout(READ_TIMEOUT_MS),
  });
  if (response.status === 404) return 'not-found';
  if (!response.ok) throw new Error(`The invitation could not be read (${response.status}).`);
  const body = (await response.json()) as Record<string, unknown>;
  const organization = text(body['orgName']);
  const email = text(body['email']);
  const role = text(body['role']);
  const status = STATUSES.find(known => known === body['status']);
  if (!organization || !email || !role || !status) {
    throw new Error('The invitation details are incomplete.');
  }
  const inviter = text(body['inviterName']);
  return {
    organization,
    email,
    role,
    status,
    expiresAt: text(body['expiresAt']) ?? '',
    ...(inviter ? { inviter } : {}),
  };
}

/**
 * `GET /api/v1/user/me`'s email; `null` when nobody is signed in or it cannot
 * be read within {@link READ_TIMEOUT_MS}.
 */
async function signedInEmail(): Promise<string | null> {
  try {
    const response = await fetch('/api/v1/user/me', {
      credentials: 'same-origin',
      headers: { Accept: 'application/json' },
      signal: AbortSignal.timeout(READ_TIMEOUT_MS),
    });
    if (!response.ok) return null;
    const body = (await response.json()) as Record<string, unknown>;
    return text(body['email']) ?? null;
  } catch {
    return null;
  }
}

export function createLiveAuthPageServices(): AuthPageServices {
  return {
    api: apiClient,
    verifyEmail: token => submitVerifyEmail(apiClient, token),
    acceptInvitation: token => submitAcceptInvitation(apiClient, token),
    decideDevice: (decision, userCode) => submitDeviceDecision(decision, userCode),
    readInvitation,
    signedInEmail,
    signOut,
  };
}
