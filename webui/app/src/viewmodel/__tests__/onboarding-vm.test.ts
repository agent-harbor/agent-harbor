/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account onboarding view model (specs/Account-Onboarding.md OB6): the
 * picker from the server's listing with a fallback, the key form from the
 * descriptor's declared fields, defensive parsing of unknown method kinds,
 * and the request a form submits. No DOM, no mocks.
 */

import { describe, expect, it } from 'vitest';
import type { LoginCapabilitiesResponse } from '@agent-harbor/rest-client';

import {
  FALLBACK_PROVIDERS,
  createAccountRequest,
  describeCreated,
  missingFields,
  onboardingForm,
  pickerProviders,
} from '../onboarding-vm';

function caps(overrides: Partial<LoginCapabilitiesResponse> = {}): LoginCapabilitiesResponse {
  return {
    provider: 'minimax',
    displayName: 'MiniMax',
    keepSignedIn: { available: false },
    issuedToken: { available: false },
    defaultAutonomy: 'human_always',
    onboardingMethods: [
      {
        kind: 'api_key',
        credentialKind: 'static-key',
        custody: 'shared',
        preferred: true,
        label: 'API key',
        helpUrl: 'https://platform.minimax.io',
        fields: [
          { name: 'api_key', label: 'API key', required: true, secret: true },
          {
            name: 'group_id',
            label: 'Group ID',
            required: true,
            secret: false,
            helpUrl: 'https://platform.minimax.io',
          },
        ],
      },
    ],
    ...overrides,
  };
}

describe('onboarding view model (OB6)', () => {
  it('lists the server’s providers, else the built-ins', () => {
    expect(pickerProviders(null)).toBe(FALLBACK_PROVIDERS);
    expect(pickerProviders({ providers: [] })).toBe(FALLBACK_PROVIDERS);
    expect(
      pickerProviders({
        providers: [
          { provider: 'claude', displayName: 'Claude', preferredMethod: 'setup_token' },
          { provider: 'minimax', displayName: 'MiniMax', preferredMethod: 'api_key' },
        ],
      }),
    ).toEqual([
      { id: 'claude', label: 'Claude', hint: 'Sign in' },
      { id: 'minimax', label: 'MiniMax', hint: 'Paste an API key' },
    ]);
  });

  it('builds the key form from the declared fields, the secret as a password input', () => {
    const form = onboardingForm(caps());
    expect(form.kind).toBe('api_key');
    if (form.kind !== 'api_key') return;
    expect(form.helpUrl).toBe('https://platform.minimax.io');
    expect(form.fields.map(f => [f.name, f.inputType])).toEqual([
      ['api_key', 'password'],
      ['group_id', 'text'],
    ]);
    expect(missingFields(form, { api_key: 'k' })).toEqual(['Group ID']);
    expect(missingFields(form, { api_key: 'k', group_id: ' g ' })).toEqual([]);
  });

  it('keeps the sign-in flow for login methods and an older server, and degrades unknown kinds', () => {
    // An older server sends no `onboardingMethods` at all.
    const legacy = caps();
    delete legacy.onboardingMethods;
    expect(onboardingForm(legacy).kind).toBe('login');
    expect(
      onboardingForm(
        caps({
          onboardingMethods: [
            {
              kind: 'setup_token',
              credentialKind: 'long-lived-issued-token',
              custody: 'shared',
              preferred: true,
              label: 'setup-token',
            },
          ],
        }),
      ).kind,
    ).toBe('login');
    expect(
      onboardingForm(
        caps({
          onboardingMethods: [
            {
              // A kind a newer server might send.
              kind: 'quantum_handshake' as never,
              credentialKind: 'rotating-token',
              custody: 'executor-scoped',
              label: 'Something newer',
            },
          ],
        }),
      ),
    ).toEqual({ kind: 'unsupported', label: 'Something newer' });
  });

  it('submits exactly the declared fields, trimmed, and an optional label', () => {
    const form = onboardingForm(caps());
    if (form.kind !== 'api_key') throw new Error('key form');
    expect(
      createAccountRequest('minimax', form, { api_key: ' k ', group_id: 'g', extra: 'x' }, ''),
    ).toEqual({ provider: 'minimax', method: 'api_key', fields: { api_key: 'k', group_id: 'g' } });
    expect(createAccountRequest('minimax', form, { api_key: 'k' }, ' mm ').label).toBe('mm');
  });

  it('describes the outcome without any field value', () => {
    const base = {
      label: 'mm',
      provider: 'minimax',
      accountId: 'opencode:mm',
      method: 'api_key',
      credentialKind: 'static-key',
      changed: true,
    };
    expect(
      describeCreated({ ...base, probe: { status: 'verified', windows: 2, limitsKnown: false } }),
    ).toBe(
      'Added mm (opencode:mm); the provider accepted the key. Its limits are not readable yet.',
    );
    expect(describeCreated({ ...base, probe: { status: 'unchanged' }, changed: false })).toBe(
      'mm (opencode:mm) already holds this key; nothing changed.',
    );
  });
});
