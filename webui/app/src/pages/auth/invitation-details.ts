/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the invitation page knows about an invitation before it is accepted
 * (specs/Design-System/WebUI/auth.md §2.5, AUTH-40, AUTH-43, AUTH-44,
 * AUTH-47): the answer of `GET /api/v1/auth/invite/:token`, read into the
 * page's own shape. The platform's `InvitationDetailsResponse`
 * (`orgName`, `orgSlug`, `email`, `role`, `expiresAt`, `status`, and the
 * inviter's display name `inviterName` where the server sends it) is checked
 * field by field: an answer that is not that shape is treated as unreadable,
 * never drawn half-filled.
 */

import { ApiClientError } from '@agent-harbor/rest-client';

/** An invitation's lifecycle as the server reports it. */
export type InvitationStatus = 'pending' | 'accepted' | 'expired';

/** The invitation the card names (AUTH-40). */
export interface InvitationDetails {
  /** The inviting organization's display name. */
  organization: string;
  /** The inviter's display name; absent when the server does not send it. */
  inviter?: string;
  /** The role the invitation grants, as the server spells it (`member`). */
  role: string;
  /** The address the invitation was sent to. */
  email: string;
  status: InvitationStatus;
}

/**
 * The outcome of looking an invitation up by its token:
 * - `found`: the server described it;
 * - `not-found`: the server does not know the token (404: mistyped or
 *   revoked, AUTH-43);
 * - `expired`: the server answered 410 (AUTH-44);
 * - `unavailable`: the server could not be asked or gave an unreadable
 *   answer; the page then offers Accept without the details.
 */
export type InvitationLookup =
  | { kind: 'found'; details: InvitationDetails }
  | { kind: 'not-found' }
  | { kind: 'expired' }
  | { kind: 'unavailable' };

/** The slice of the API client the lookup uses. */
export interface InvitationDetailsApi {
  getInvitationDetails(token: string): Promise<unknown>;
}

const STATUSES: readonly InvitationStatus[] = ['pending', 'accepted', 'expired'];

function nonEmptyString(value: unknown): string | undefined {
  return typeof value === 'string' && value.trim() !== '' ? value.trim() : undefined;
}

/**
 * Read the server's invitation details, or `null` when the payload lacks an
 * organization, an email, a role or a known status.
 */
export function parseInvitationDetails(payload: unknown): InvitationDetails | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const record = payload as Record<string, unknown>;
  const organization = nonEmptyString(record['orgName']);
  const email = nonEmptyString(record['email']);
  const role = nonEmptyString(record['role']);
  const status = record['status'];
  if (!organization || !email || !role) return null;
  if (typeof status !== 'string' || !STATUSES.includes(status as InvitationStatus)) return null;
  const inviter = nonEmptyString(record['inviterName']);
  return {
    organization,
    email,
    role,
    status: status as InvitationStatus,
    ...(inviter ? { inviter } : {}),
  };
}

/** Look the invitation up by its token (`GET /api/v1/auth/invite/:token`). */
export async function lookUpInvitation(
  api: InvitationDetailsApi,
  token: string,
): Promise<InvitationLookup> {
  if (!token) return { kind: 'not-found' };
  try {
    const details = parseInvitationDetails(await api.getInvitationDetails(token));
    return details ? { kind: 'found', details } : { kind: 'unavailable' };
  } catch (error) {
    if (error instanceof ApiClientError) {
      if (error.status === 404) return { kind: 'not-found' };
      if (error.status === 410) return { kind: 'expired' };
    }
    return { kind: 'unavailable' };
  }
}

/** Two addresses name the same account: compared without case or surrounding space. */
export function sameEmail(a: string, b: string): boolean {
  return a.trim().toLowerCase() === b.trim().toLowerCase();
}

/** The role as the card writes it: `member` → `Member`, `org_admin` → `Org admin`. */
export function roleLabel(role: string): string {
  const words = role.trim().replace(/[_-]+/g, ' ');
  return words.charAt(0).toUpperCase() + words.slice(1);
}
