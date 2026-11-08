/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the browser side of the OSS hub's passkey sign-in and enrolment
 * (`~/lib/passkey-sign-in`, `specs/Self-Hosted-Fleet.md` §3.9, step 2b).
 *
 * Mock justification: `fetch` and `navigator.credentials` are replaced. These
 * unit tests run without a browser authenticator or a hub, and a real WebAuthn
 * prompt cannot run in a test. The hub's side (origin, RP ID, challenge,
 * counter, cookie) is covered end to end in
 * `crates/ah-rest-server/tests/webui_passkey_sign_in.rs`, with a real ES256
 * software authenticator. The credential bytes here are invented fixtures.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { submitPassword } from '~/lib/password-sign-in';
import {
  base64UrlToBytes,
  bytesToBase64Url,
  enrolPasskey,
  fetchSignInMethods,
  passkeyContextAllows,
  PASSKEY_REGISTRATION_ROUTE,
  PASSKEY_SIGN_IN_ROUTE,
  signInWithPasskey,
} from '~/lib/passkey-sign-in';

afterEach(() => {
  vi.unstubAllGlobals();
});

function bytes(text: string): ArrayBuffer {
  return new TextEncoder().encode(text).buffer as ArrayBuffer;
}

/** A canned WebAuthn `get` result, with invented bytes. */
function assertionCredential() {
  return {
    id: 'Y3JlZA',
    type: 'public-key',
    response: {
      clientDataJSON: bytes('{"type":"webauthn.get"}'),
      authenticatorData: bytes('auth'),
      signature: bytes('sig'),
    },
  };
}

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

/** Stub `fetch` to answer each call in turn, and `navigator.credentials`. */
function stubHub(answers: Response[], credentials: { get?: unknown; create?: unknown } = {}) {
  const fetchMock = vi.fn();
  for (const answer of answers) {
    fetchMock.mockResolvedValueOnce(answer);
  }
  vi.stubGlobal('fetch', fetchMock);
  vi.stubGlobal('navigator', { credentials });
  return fetchMock;
}

function bodyOf(fetchMock: ReturnType<typeof vi.fn>, call: number): Record<string, unknown> {
  const init = fetchMock.mock.calls[call]?.[1] as { body?: string } | undefined;
  return JSON.parse(init?.body ?? '{}') as Record<string, unknown>;
}

const OPTIONS = {
  challenge: bytesToBase64Url(bytes('challenge-bytes')),
  rpId: 'macbook-2012.home.arpa',
  timeout: 300000,
  userVerification: 'required',
  allowCredentials: [{ type: 'public-key', id: 'Y3JlZA' }],
};

describe('base64url', () => {
  it('round-trips bytes without padding or the standard alphabet', () => {
    const original = new Uint8Array([251, 255, 191, 0, 1, 2]);
    const text = bytesToBase64Url(original);
    expect(text).not.toMatch(/[+/=]/);
    expect(Array.from(base64UrlToBytes(text))).toEqual(Array.from(original));
  });
});

describe('passkeyContextAllows', () => {
  it('offers a passkey on https and on localhost in a secure context', () => {
    expect(passkeyContextAllows(new URL('https://macbook-2012.home.arpa/auth/passkey'), true)).toBe(
      true,
    );
    expect(passkeyContextAllows(new URL('http://localhost:3001/auth/passkey'), true)).toBe(true);
  });

  it('offers no passkey on a plain-HTTP origin that is not localhost (OQ-PWL1)', () => {
    expect(passkeyContextAllows(new URL('http://macbook-2012.home.arpa/auth/passkey'), false)).toBe(
      false,
    );
    expect(passkeyContextAllows(new URL('http://macbook-2012.home.arpa/auth/passkey'), true)).toBe(
      false,
    );
  });

  it('offers no passkey when the browser reports no secure context', () => {
    expect(passkeyContextAllows(new URL('https://macbook-2012.home.arpa/'), false)).toBe(false);
  });
});

describe('fetchSignInMethods', () => {
  it('reads the mode, the offers and whether enrolment is offered', async () => {
    stubHub([json({ mode: 'password+passkey', password: true, passkey: true, enrol: true })]);
    await expect(fetchSignInMethods()).resolves.toEqual({
      mode: 'password+passkey',
      password: true,
      passkey: true,
      enrol: true,
      required: false,
    });
  });

  it('reads whether the hub requires sign-in (WSIGN-AREQ1)', async () => {
    stubHub([
      json({ mode: 'password', password: true, passkey: false, enrol: false, required: true }),
    ]);
    await expect(fetchSignInMethods()).resolves.toMatchObject({ required: true });
  });
});

describe('signInWithPasskey', () => {
  it('sends the ticket and the assertion, and reports a sign-in on 204', async () => {
    const get = vi.fn(async (_options: { publicKey: Record<string, unknown> }) =>
      assertionCredential(),
    );
    const fetchMock = stubHub([json(OPTIONS), new Response(null, { status: 204 })], { get });

    await expect(signInWithPasskey('ticket-1')).resolves.toEqual({ kind: 'signed-in' });

    const requested = get.mock.calls[0]?.[0] as { publicKey: Record<string, unknown> };
    expect(requested.publicKey['rpId']).toBe('macbook-2012.home.arpa');
    expect(requested.publicKey['userVerification']).toBe('required');
    expect(fetchMock.mock.calls[1]?.[0]).toBe(PASSKEY_SIGN_IN_ROUTE);
    const body = bodyOf(fetchMock, 1);
    expect(body['ticket']).toBe('ticket-1');
    const credential = body['credential'] as { id: string; response: Record<string, string> };
    expect(credential.id).toBe('Y3JlZA');
    expect(Object.keys(credential.response).sort()).toEqual([
      'authenticatorData',
      'clientDataJSON',
      'signature',
    ]);
  });

  it('reports a refusal on 401 and a throttle on 429', async () => {
    const get = vi.fn(async () => assertionCredential());
    stubHub([json(OPTIONS), json({ error: 'invalid_passkey' }, 401)], { get });
    await expect(signInWithPasskey()).resolves.toEqual({ kind: 'refused' });

    stubHub([json(OPTIONS), new Response('{}', { status: 429, headers: { 'Retry-After': '7' } })], {
      get,
    });
    await expect(signInWithPasskey()).resolves.toEqual({ kind: 'throttled', retryAfterSeconds: 7 });
  });

  it('reports not-offered when the hub refuses the options with 404', async () => {
    stubHub([new Response('{}', { status: 404 })], { get: vi.fn() });
    await expect(signInWithPasskey()).resolves.toEqual({ kind: 'not-offered' });
  });

  it('reports a cancelled prompt without contacting the sign-in route', async () => {
    const get = vi.fn(async () => {
      throw new Error('NotAllowedError');
    });
    const fetchMock = stubHub([json(OPTIONS)], { get });
    await expect(signInWithPasskey()).resolves.toEqual({ kind: 'cancelled' });
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});

describe('submitPassword with both factors required', () => {
  it('returns the ticket from a 200 answer, and no session', async () => {
    stubHub([json({ ticket: 'ticket-1', next: 'passkey' }, 200)]);
    await expect(submitPassword('a-password')).resolves.toEqual({
      kind: 'ticket',
      ticket: 'ticket-1',
    });
  });
});

describe('enrolPasskey', () => {
  it('creates a credential from the hub options and posts it with the nickname', async () => {
    const create = vi.fn(async () => ({
      id: 'Y3JlZA',
      type: 'public-key',
      response: { clientDataJSON: bytes('{}'), attestationObject: bytes('att') },
    }));
    const fetchMock = stubHub(
      [
        json({
          challenge: OPTIONS.challenge,
          rp: { id: 'macbook-2012.home.arpa', name: 'Agent Harbor hub' },
          user: { id: 'b3duZXI', name: 'owner', displayName: 'Hub owner' },
          pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
          authenticatorSelection: { residentKey: 'preferred', userVerification: 'required' },
          excludeCredentials: [],
          attestation: 'none',
          timeout: 300000,
        }),
        json({ id: 'Y3JlZA' }, 201),
      ],
      { create },
    );

    await expect(enrolPasskey('laptop')).resolves.toEqual({ kind: 'enrolled', id: 'Y3JlZA' });
    expect(fetchMock.mock.calls[1]?.[0]).toBe(PASSKEY_REGISTRATION_ROUTE);
    expect(bodyOf(fetchMock, 1)['nickname']).toBe('laptop');
  });

  it('reports a refused enrolment when no session exists', async () => {
    stubHub([json({ error: 'unauthorized' }, 401)], { create: vi.fn() });
    await expect(enrolPasskey('laptop')).resolves.toEqual({ kind: 'failed', status: 401 });
  });
});
