/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Connector credential health view-model (Department SaaS Connectors M6,
 * operator decision R). Pure functions over wire credential-status fixtures;
 * `loadCredentialHealth` is given a plain function standing in for
 * `apiClient.getExtensionCredentialStatus`, because its contract is how it
 * maps an answer or a refusal to a state, and the endpoint is tested over a
 * real server and a real vault in
 * `crates/ah-rest-server/tests/connector_credentials.rs`.
 */

import { describe, expect, it } from 'vitest';
import type { ExtensionCredentialStatusResponse } from '@agent-harbor/rest-client';
import {
  credentialHealth,
  credentialRow,
  loadCredentialHealth,
} from '../connector-credential-health-vm';
import {
  CREDENTIAL_STATUSES,
  DOCUSIGN_NEEDS_SETUP,
  HUBSPOT_EXPIRED,
  STRIPE_CONNECTED,
  STRIPE_FROM_AN_OLDER_SERVER,
  STRIPE_WRITE_KEY_MISSING,
} from '~/test/fixtures/department-connectors';

function badgeOf(status: ExtensionCredentialStatusResponse): string | undefined {
  const health = credentialHealth(status);
  return health.kind === 'badge' ? health.badge : undefined;
}

describe('credentialHealth', () => {
  it('is Connected when every credential is sealed, unexpired and released somewhere', () => {
    expect(badgeOf(STRIPE_CONNECTED)).toBe('Connected');
    const unexpired: ExtensionCredentialStatusResponse = {
      ...HUBSPOT_EXPIRED,
      credentials: [
        {
          ...HUBSPOT_EXPIRED.credentials[0]!,
          oauth: { expiresAt: 4102444800, expired: false, refreshTokenStored: false },
        },
        HUBSPOT_EXPIRED.credentials[1]!,
      ],
    };
    expect(badgeOf(unexpired)).toBe('Connected');
  });

  it('is Token Expired for an expired OAuth access token, refresh token or not', () => {
    expect(badgeOf(HUBSPOT_EXPIRED)).toBe('Token Expired');
    const withoutRefresh: ExtensionCredentialStatusResponse = {
      ...HUBSPOT_EXPIRED,
      credentials: [
        {
          ...HUBSPOT_EXPIRED.credentials[0]!,
          oauth: { expiresAt: 1, expired: true, refreshTokenStored: false },
        },
      ],
    };
    expect(badgeOf(withoutRefresh)).toBe('Token Expired');
  });

  it('is Needs Setup for a missing, ambiguous or hostless credential, before Token Expired', () => {
    expect(badgeOf(DOCUSIGN_NEEDS_SETUP)).toBe('Needs Setup');
    const ambiguous: ExtensionCredentialStatusResponse = {
      ...STRIPE_CONNECTED,
      credentials: [{ name: 'stripe-restricted-key', kind: 'api_key', state: 'ambiguous' }],
    };
    expect(badgeOf(ambiguous)).toBe('Needs Setup');
    const hostless: ExtensionCredentialStatusResponse = {
      ...STRIPE_CONNECTED,
      credentials: [{ ...STRIPE_CONNECTED.credentials[0]!, intersectedHosts: [] }],
    };
    expect(badgeOf(hostless)).toBe('Needs Setup');
    // One expired and one missing: setup comes first.
    const both: ExtensionCredentialStatusResponse = {
      ...HUBSPOT_EXPIRED,
      credentials: [
        ...HUBSPOT_EXPIRED.credentials,
        { name: 'other', kind: 'api_key', state: 'missing' },
      ],
    };
    expect(badgeOf(both)).toBe('Needs Setup');
    // An absent vault: everything is missing.
    expect(
      badgeOf({
        name: 'stripe-finance',
        vault: 'absent',
        credentials: [{ name: 'stripe-restricted-key', kind: 'api_key', state: 'missing' }],
      }),
    ).toBe('Needs Setup');
  });

  it('is Needs Setup for a missing executor credential, the session one sealed', () => {
    expect(badgeOf(STRIPE_WRITE_KEY_MISSING)).toBe('Needs Setup');
    const health = credentialHealth(STRIPE_WRITE_KEY_MISSING);
    expect(
      health.kind === 'badge' && health.credentials.map(row => [row.name, row.role, row.problem]),
    ).toEqual([
      ['stripe-restricted-key', 'session', undefined],
      ['stripe-write-key', 'executor', 'not sealed in the vault'],
    ]);
    // An expired executor token is Token Expired, as a session one is.
    const expiredWrite: ExtensionCredentialStatusResponse = {
      ...HUBSPOT_EXPIRED,
      credentials: [
        {
          ...HUBSPOT_EXPIRED.credentials[0]!,
          oauth: { expiresAt: 4102444800, expired: false, refreshTokenStored: true },
        },
        {
          ...HUBSPOT_EXPIRED.credentials[1]!,
          oauth: { expiresAt: 1, expired: true, refreshTokenStored: true },
        },
      ],
    };
    expect(badgeOf(expiredWrite)).toBe('Token Expired');
  });

  it('gives QuickBooks, whose only credential is the executor’s, a badge: Needs Setup unsealed', () => {
    const quickbooks = credentialHealth(CREDENTIAL_STATUSES['quickbooks-accounting']!);
    expect(quickbooks.kind).toBe('badge');
    expect(quickbooks.kind === 'badge' && quickbooks.badge).toBe('Needs Setup');
    expect(quickbooks.kind === 'badge' && quickbooks.credentials[0]).toMatchObject({
      name: 'qbo-write-oauth',
      role: 'executor',
      state: 'missing',
    });
    const sealed = credentialHealth({
      name: 'quickbooks-accounting',
      vault: 'readable',
      credentials: [
        {
          name: 'qbo-write-oauth',
          role: 'executor',
          kind: 'oauth_subscription',
          state: 'sealed',
          service: 'quickbooks',
          oauth: { expiresAt: 4102444800, expired: false, refreshTokenStored: true },
          intersectedHosts: ['quickbooks.api.intuit.com'],
        },
      ],
    });
    expect(sealed.kind === 'badge' && sealed.badge).toBe('Connected');
  });

  it('reads an entry without a role (a server from before it) as a session credential', () => {
    const health = credentialHealth(STRIPE_FROM_AN_OLDER_SERVER);
    expect(health.kind === 'badge' && health.badge).toBe('Connected');
    expect(health.kind === 'badge' && health.credentials[0]!.role).toBe('session');
    expect(credentialRow({ name: 'x', kind: 'api_key', state: 'missing' }).role).toBe('session');
  });

  it('shows no badge with no declared credential or an unreadable vault', () => {
    expect(credentialHealth(CREDENTIAL_STATUSES['mercury-brex-treasury']!)).toEqual({
      kind: 'none-declared',
    });
    const locked = credentialHealth(CREDENTIAL_STATUSES['notion-knowledge']!);
    expect(locked.kind).toBe('unavailable');
    expect(locked.kind === 'unavailable' && locked.reason).toContain('cannot unlock its vault');
    expect(locked.kind === 'unavailable' && locked.reason).toContain('no OS keystore entry');
    const unreadable = credentialHealth({
      ...STRIPE_CONNECTED,
      vault: 'unreadable',
      credentials: [{ name: 'stripe-restricted-key', kind: 'api_key', state: 'unknown' }],
    });
    expect(unreadable.kind === 'unavailable' && unreadable.reason).toContain('cannot read');
  });
});

describe('credentialRow', () => {
  it('lists the service, the expiry as an instant, the hosts and what is wrong', () => {
    expect(credentialRow(HUBSPOT_EXPIRED.credentials[0]!)).toEqual({
      name: 'hubspot-oauth',
      role: 'session',
      kind: 'oauth_subscription',
      state: 'sealed',
      service: 'hubspot',
      expiresAt: '2025-11-15T00:00:00.000Z',
      intersectedHosts: ['api.hubapi.com'],
      problem: 'the access token has expired',
    });
    expect(credentialRow(STRIPE_CONNECTED.credentials[0]!).problem).toBeUndefined();
    expect(credentialRow(DOCUSIGN_NEEDS_SETUP.credentials[1]!).problem).toBe(
      'not sealed in the vault',
    );
  });
});

describe('loadCredentialHealth', () => {
  it('asks for the named connector and computes its badge', async () => {
    const asked: string[] = [];
    const health = await loadCredentialHealth(async name => {
      asked.push(name);
      return STRIPE_CONNECTED;
    }, 'stripe-finance');
    expect(asked).toEqual(['stripe-finance']);
    expect(health.kind === 'badge' && health.badge).toBe('Connected');
  });

  it('turns a 404 and any other failure into an unavailable state, never a rejection', async () => {
    const notServed = await loadCredentialHealth(async () => {
      throw Object.assign(new Error('Not Found'), { status: 404 });
    }, 'x');
    expect(notServed.kind === 'unavailable' && notServed.reason).toContain(
      'does not report credential status',
    );
    const failed = await loadCredentialHealth(async () => {
      throw new Error('boom');
    }, 'x');
    expect(failed).toEqual({ kind: 'unavailable', reason: 'boom', credentials: [] });
  });
});
