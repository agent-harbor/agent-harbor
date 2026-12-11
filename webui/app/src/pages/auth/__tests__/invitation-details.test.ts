/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Reading `GET /api/v1/auth/invite/:token` into the invitation page's shape
 * (specs/Design-System/WebUI/auth.md AUTH-40, AUTH-43, AUTH-44): the server's
 * answers, its 404 and 410, and answers the page must not draw.
 */

import { ApiClientError } from '@agent-harbor/rest-client';
import { describe, expect, it } from 'vitest';

import {
  lookUpInvitation,
  parseInvitationDetails,
  roleLabel,
  sameEmail,
} from '../invitation-details';

const SERVER_DETAILS = {
  orgName: 'Acme Corp',
  orgSlug: 'acme',
  email: 'alice@example.com',
  role: 'member',
  expiresAt: '2026-12-31T00:00:00.000Z',
  status: 'pending',
};

const answering = (answer: () => Promise<unknown>) => ({
  getInvitationDetails: (_token: string) => answer(),
});

describe('the invitation lookup', () => {
  it('reads the server details, with the inviter when the server sends one', async () => {
    expect(
      await lookUpInvitation(
        answering(async () => SERVER_DETAILS),
        't',
      ),
    ).toEqual({
      kind: 'found',
      details: {
        organization: 'Acme Corp',
        email: 'alice@example.com',
        role: 'member',
        status: 'pending',
      },
    });
    const withInviter = parseInvitationDetails({ ...SERVER_DETAILS, inviterName: 'Jane Smith' });
    expect(withInviter?.inviter).toBe('Jane Smith');
    // A blank inviter is no inviter.
    expect(parseInvitationDetails({ ...SERVER_DETAILS, inviterName: '  ' })).not.toHaveProperty(
      'inviter',
    );
  });

  it('tells a 404 (revoked or unknown) from a 410 (expired) from an unreachable server', async () => {
    const refusing = (status: number) =>
      answering(async () => {
        throw new ApiClientError('refused', status);
      });
    expect(await lookUpInvitation(refusing(404), 't')).toEqual({ kind: 'not-found' });
    expect(await lookUpInvitation(refusing(410), 't')).toEqual({ kind: 'expired' });
    expect(await lookUpInvitation(refusing(500), 't')).toEqual({ kind: 'unavailable' });
    expect(
      await lookUpInvitation(
        answering(async () => {
          throw new TypeError('Failed to fetch');
        }),
        't',
      ),
    ).toEqual({ kind: 'unavailable' });
    // No token is never sent.
    expect(
      await lookUpInvitation(
        answering(async () => {
          throw new Error('asked');
        }),
        '',
      ),
    ).toEqual({ kind: 'not-found' });
  });

  it('draws no half-read invitation', async () => {
    for (const broken of [
      null,
      'Acme',
      { ...SERVER_DETAILS, orgName: '' },
      { ...SERVER_DETAILS, email: undefined },
      { ...SERVER_DETAILS, role: 7 },
      { ...SERVER_DETAILS, status: 'revoked' },
    ]) {
      expect(parseInvitationDetails(broken)).toBeNull();
      expect(
        await lookUpInvitation(
          answering(async () => broken),
          't',
        ),
      ).toEqual({
        kind: 'unavailable',
      });
    }
  });

  it('compares addresses without case or surrounding space, and writes roles for people', () => {
    expect(sameEmail(' Alice@Example.com', 'alice@example.com')).toBe(true);
    expect(sameEmail('bob@example.com', 'alice@example.com')).toBe(false);
    expect(roleLabel('member')).toBe('Member');
    expect(roleLabel('org_admin')).toBe('Org admin');
  });
});
