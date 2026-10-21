/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the WebUI's step-up client (SDS6). Responses are real `Response`
 * objects shaped as the daemon answers (`crates/ah-rest-server/src/error.rs`,
 * `crates/ah-rest-server/src/data_access/handlers.rs`).
 *
 * Mock justification: the `fetch` passed in records each request and returns
 * a canned daemon answer, because what is under test is the request the
 * WebUI builds and how it reads the answer; the daemon's side of the same
 * exchange is tested over real HTTP in
 * `crates/ah-rest-server/tests/data_access_step_up.rs`. The passkey test's
 * credentials container stands in for a platform authenticator, which a test
 * browser does not have.
 */

import { describe, expect, it } from 'vitest';

import {
  STEP_UP_LOCKED_OUT_PROBLEM,
  STEP_UP_REQUIRED_PROBLEM,
  auditPrincipalLabel,
  fromBase64Url,
  stepUpRequirement,
  stepUpWithPassphrase,
  stepUpWithPasskey,
  toBase64Url,
} from './data-access';

function problem(status: number, body: Record<string, unknown>): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'content-type': 'application/problem+json' },
  });
}

interface Recorded {
  url: string;
  init: RequestInit | undefined;
}

function recordingFetch(answers: Response[]): { fetcher: typeof fetch; requests: Recorded[] } {
  const requests: Recorded[] = [];
  const fetcher = (async (input: RequestInfo | URL, init?: RequestInit) => {
    requests.push({ url: String(input), init });
    const answer = answers.shift();
    if (!answer) throw new Error('no canned answer left');
    return answer;
  }) as typeof fetch;
  return { fetcher, requests };
}

describe('stepUpRequirement', () => {
  it('reads the usable methods of a step-up refusal and leaves the body readable', async () => {
    const response = problem(403, {
      type: STEP_UP_REQUIRED_PROBLEM,
      detail: 'the sessions-per-hour read budget is exhausted',
      errors: { stepUpMethods: ['history-passphrase', 'retina-scan', 'passkey'] },
    });
    expect(await stepUpRequirement(response)).toEqual({
      methods: ['history-passphrase', 'passkey'],
      detail: 'the sessions-per-hour read budget is exhausted',
    });
    expect(((await response.json()) as { type: string }).type).toBe(STEP_UP_REQUIRED_PROBLEM);
  });

  it('is null for every other answer', async () => {
    expect(
      await stepUpRequirement(problem(403, { type: 'https://docs.example.com/errors/forbidden' })),
    ).toBeNull();
    expect(await stepUpRequirement(problem(401, { type: STEP_UP_REQUIRED_PROBLEM }))).toBeNull();
    expect(await stepUpRequirement(new Response('not json', { status: 403 }))).toBeNull();
    expect(await stepUpRequirement(new Response('{}', { status: 200 }))).toBeNull();
  });
});

describe('stepUpWithPassphrase', () => {
  it('posts the passphrase to the step-up route and returns the grant', async () => {
    const { fetcher, requests } = recordingFetch([
      new Response(
        JSON.stringify({
          grant: { method: 'history-passphrase', expiresAt: '2026-10-21T10:15:00+00:00' },
        }),
        { status: 200, headers: { 'content-type': 'application/json' } },
      ),
    ]);
    const result = await stepUpWithPassphrase('invented-passphrase', fetcher);
    expect(result).toEqual({
      ok: true,
      method: 'history-passphrase',
      expiresAt: '2026-10-21T10:15:00+00:00',
    });
    expect(requests).toHaveLength(1);
    expect(requests[0]!.url).toBe('/api/v1/auth/step-up');
    expect(requests[0]!.init?.method).toBe('POST');
    expect(requests[0]!.init?.credentials).toBe('same-origin');
    expect(JSON.parse(String(requests[0]!.init?.body))).toEqual({
      method: 'history-passphrase',
      passphrase: 'invented-passphrase',
    });
  });

  it('reports a wrong passphrase and a lockout', async () => {
    const { fetcher } = recordingFetch([
      problem(403, {
        type: 'https://docs.example.com/errors/step-up-failed',
        detail: 'the history-passphrase step-up failed: the passphrase is wrong',
      }),
      problem(429, { type: STEP_UP_LOCKED_OUT_PROBLEM, detail: 'try again in 540 seconds' }),
    ]);
    expect(await stepUpWithPassphrase('wrong', fetcher)).toEqual({
      ok: false,
      reason: 'the history-passphrase step-up failed: the passphrase is wrong',
      lockedOut: false,
    });
    expect(await stepUpWithPassphrase('wrong', fetcher)).toEqual({
      ok: false,
      reason: 'try again in 540 seconds',
      lockedOut: true,
    });
  });
});

describe('passkey step-up', () => {
  it('round-trips base64url', () => {
    const bytes = new Uint8Array([0, 1, 2, 250, 251, 252, 253, 254, 255]);
    const text = toBase64Url(bytes);
    expect(text).not.toMatch(/[+/=]/);
    expect(Array.from(fromBase64Url(text))).toEqual(Array.from(bytes));
  });

  it('signs the daemon challenge and posts the assertion', async () => {
    const challenge = toBase64Url(new Uint8Array([9, 8, 7, 6]));
    const credentialId = toBase64Url(new Uint8Array([1, 2, 3]));
    const { fetcher, requests } = recordingFetch([
      new Response(
        JSON.stringify({
          challengeId: 'challenge-1',
          challenge,
          rpId: 'localhost',
          allowCredentials: [credentialId],
          userId: 'dXNlcg',
        }),
        { status: 200 },
      ),
      new Response(JSON.stringify({ grant: { method: 'passkey', expiresAt: 'later' } }), {
        status: 200,
      }),
    ]);
    let asked: CredentialRequestOptions | undefined;
    const clientData = JSON.stringify({
      type: 'webauthn.get',
      challenge,
      origin: 'http://localhost:3001',
    });
    const container = {
      get: async (options: CredentialRequestOptions) => {
        asked = options;
        return {
          rawId: new Uint8Array([1, 2, 3]).buffer,
          response: {
            authenticatorData: new Uint8Array([5, 5]).buffer,
            clientDataJSON: new TextEncoder().encode(clientData).buffer,
            signature: new Uint8Array([6, 6]).buffer,
          },
        };
      },
    } as unknown as CredentialsContainer;
    const result = await stepUpWithPasskey(fetcher, container);
    expect(result).toEqual({ ok: true, method: 'passkey', expiresAt: 'later' });
    expect(asked?.publicKey?.rpId).toBe('localhost');
    expect(Array.from(new Uint8Array(asked?.publicKey?.challenge as ArrayBuffer))).toEqual([
      9, 8, 7, 6,
    ]);
    expect(JSON.parse(String(requests[0]!.init?.body))).toEqual({ purpose: 'step-up' });
    expect(JSON.parse(String(requests[1]!.init?.body))).toEqual({
      method: 'passkey',
      challengeId: 'challenge-1',
      assertion: {
        credentialId,
        authenticatorData: toBase64Url(new Uint8Array([5, 5])),
        clientDataJson: clientData,
        signature: toBase64Url(new Uint8Array([6, 6])),
      },
    });
  });
});

describe('auditPrincipalLabel', () => {
  it('names agents by session and UIs by credential prefix', () => {
    const base = {
      seq: 1,
      decidedAt: '',
      verb: 'data-source.read',
      decision: 'allow' as const,
      reason: '',
    };
    expect(
      auditPrincipalLabel({
        ...base,
        detail: { principal: { kind: 'agent-session', sessionId: 's-1' } },
      }),
    ).toBe('agent-session:s-1');
    expect(
      auditPrincipalLabel({
        ...base,
        detail: { principal: { kind: 'human-ui', credential: '0a1b' } },
      }),
    ).toBe('human-ui:0a1b');
    expect(auditPrincipalLabel({ ...base, detail: null })).toBe('-');
  });
});
