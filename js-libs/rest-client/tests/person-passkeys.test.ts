/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Contract tests for the hosted person credential's REST client wrappers
 * (`personPasskeyRegistrationOptions` / `registerPersonPasskey` /
 * `personPasskeyAssertionOptions` / `assertPersonPasskey`;
 * specs/Interactive-Login-Requests.md APR-AREQ6, the hosted passkey).
 *
 * The routes are those registered in `crates/ah-rest-server/src/server.rs`
 * (`/person-passkeys/...`); the shapes are the schemas of
 * `public-repo/api/openapi.json` generated from
 * `crates/ah-rest-api-contract/src/person_passkeys.rs`. The first group checks
 * the request line the client sends; the second checks fully populated
 * documents typed with the client's own types against the generated schemas,
 * so a renamed or missing field on either side fails here.
 */

import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  PersonPasskeyAssertion,
  PersonPasskeyAssertionOptionsRequest,
  PersonPasskeyConfirmation,
  PersonPasskeyOptions,
  PersonPasskeyRegistered,
  RegisterPersonPasskey,
} from '../src/types.js';

interface Recorded {
  url: string;
  method: string;
  body: unknown;
}

function clientRecording(response: unknown): { client: ApiClient; calls: Recorded[] } {
  const calls: Recorded[] = [];
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({
      url: typeof input === 'string' ? input : input.toString(),
      method: init?.method ?? 'GET',
      body: init?.body === undefined ? undefined : JSON.parse(String(init.body)),
    });
    return new Response(JSON.stringify(response), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  });
  const client = new ApiClient({
    baseUrl: 'http://localhost:8080/api/v1',
    fetch: fetchMock as typeof fetch,
  });
  return { client, calls };
}

const OPTIONS: PersonPasskeyOptions = {
  publicKey: { challenge: 'YWJj', rpId: 'app.example.test', userVerification: 'required' },
  expiresAt: '2026-11-17T10:05:00.000Z',
};

const REGISTRATION: RegisterPersonPasskey = {
  nickname: 'laptop',
  credential: {
    id: 'Y3JlZA',
    type: 'public-key',
    response: { clientDataJSON: 'e30', attestationObject: 'oA' },
  },
};

const REGISTERED: PersonPasskeyRegistered = { credentialId: 'Y3JlZA', nickname: 'laptop' };

const ASSERTION_OPTIONS: PersonPasskeyAssertionOptionsRequest = {
  purpose: 'approval_request',
  requestId: '7',
};

const ASSERTION: PersonPasskeyAssertion = {
  credential: {
    id: 'Y3JlZA',
    type: 'public-key',
    response: {
      clientDataJSON: 'e30',
      authenticatorData: 'AA',
      signature: 'MEU',
      userHandle: 'dXNlcg',
    },
  },
};

const CONFIRMATION: PersonPasskeyConfirmation = {
  purpose: 'approval_request',
  requestId: '7',
  expiresAt: '2026-11-17T10:15:00.000Z',
};

describe('test_rest_client_person_passkey_wrappers', () => {
  it('posts the four ceremony calls to /person-passkeys/...', async () => {
    const { client, calls } = clientRecording(OPTIONS);
    await expect(client.personPasskeyRegistrationOptions()).resolves.toEqual(OPTIONS);
    await client.registerPersonPasskey(REGISTRATION);
    await client.personPasskeyAssertionOptions(ASSERTION_OPTIONS);
    await client.assertPersonPasskey(ASSERTION);
    expect(calls).toEqual([
      {
        url: 'http://localhost:8080/api/v1/person-passkeys/registration/options',
        method: 'POST',
        body: {},
      },
      {
        url: 'http://localhost:8080/api/v1/person-passkeys/registration',
        method: 'POST',
        body: REGISTRATION,
      },
      {
        url: 'http://localhost:8080/api/v1/person-passkeys/assertion/options',
        method: 'POST',
        body: { purpose: 'approval_request', requestId: '7' },
      },
      {
        url: 'http://localhost:8080/api/v1/person-passkeys/assertion',
        method: 'POST',
        body: ASSERTION,
      },
    ]);
  });
});

describe('test_rest_client_person_passkey_types_match_openapi', () => {
  type Schema = {
    properties?: Record<string, unknown>;
    required?: string[];
    enum?: string[];
  };
  const spec = JSON.parse(
    readFileSync(
      fileURLToPath(new URL('../../../public-repo/api/openapi.json', import.meta.url)),
      'utf8',
    ),
  ) as { components: { schemas: Record<string, Schema> } };

  function expectKeysMatch(schemaName: string, value: object): void {
    const schema = spec.components.schemas[schemaName];
    expect(schema, `schema ${schemaName} is in openapi.json`).toBeDefined();
    const properties = Object.keys(schema?.properties ?? {}).sort();
    expect(Object.keys(value).sort(), schemaName).toEqual(properties);
    for (const required of schema?.required ?? []) {
      expect(Object.keys(value), `${schemaName}.${required} is required`).toContain(required);
    }
  }

  it('matches the generated schemas field for field', () => {
    expectKeysMatch('PersonPasskeyOptions', OPTIONS);
    expectKeysMatch('RegisterPersonPasskey', REGISTRATION);
    expectKeysMatch('PersonPasskeyAttestationCredential', REGISTRATION.credential);
    expectKeysMatch('PersonPasskeyAttestationResponse', REGISTRATION.credential.response);
    expectKeysMatch('PersonPasskeyRegistered', REGISTERED);
    expectKeysMatch('PersonPasskeyAssertionOptionsRequest', ASSERTION_OPTIONS);
    expectKeysMatch('PersonPasskeyAssertion', ASSERTION);
    expectKeysMatch('PersonPasskeyAssertionCredential', ASSERTION.credential);
    expectKeysMatch('PersonPasskeyAssertionResponse', ASSERTION.credential.response);
    expectKeysMatch('PersonPasskeyConfirmation', CONFIRMATION);
  });

  it('spells the purposes as the server does', () => {
    expect(spec.components.schemas.PersonPasskeyPurpose?.enum).toEqual([
      'approval_request',
      'payment_capability',
      'passkey_registration',
    ]);
  });
});
