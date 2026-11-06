/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests of the browser side of the OSS hub's password sign-in
 * (`~/lib/password-sign-in`, `specs/Self-Hosted-Fleet.md` §3.9).
 *
 * Mock justification: `fetch` is replaced with a stub that returns a canned
 * answer, because these unit tests run without a hub. The hub's side, with the
 * real cookie, throttle and password file, is covered end to end by
 * `crates/ah-rest-server/tests/webui_password_sign_in.rs`. The password here is
 * an invented fixture.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  PASSWORD_SESSION_ROUTE,
  isInsecureRemoteOrigin,
  passwordSignInMessage,
  submitPassword,
} from '~/lib/password-sign-in';

const PASSWORD = 'an-invented-password-for-tests';

afterEach(() => {
  vi.unstubAllGlobals();
});

function stubFetchAnswer(response: Response) {
  const fetchMock = vi.fn(async () => response);
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

describe('submitPassword', () => {
  it('posts the password as JSON to the same-origin route and reports a sign-in', async () => {
    const fetchMock = stubFetchAnswer(new Response(null, { status: 204 }));

    await expect(submitPassword(PASSWORD)).resolves.toEqual({ kind: 'signed-in' });

    const [url, init] = fetchMock.mock.calls[0] as unknown as [string, RequestInit];
    expect(url).toBe(PASSWORD_SESSION_ROUTE);
    expect(url).not.toContain(PASSWORD);
    expect(init.method).toBe('POST');
    expect(init.credentials).toBe('same-origin');
    expect(JSON.parse(String(init.body))).toEqual({ password: PASSWORD });
  });

  it('reports a wrong password as refused', async () => {
    stubFetchAnswer(new Response(JSON.stringify({ error: 'invalid_password' }), { status: 401 }));
    await expect(submitPassword(PASSWORD)).resolves.toEqual({ kind: 'refused' });
  });

  it("reports a 401 whose body is not the hub's JSON as refused", async () => {
    stubFetchAnswer(new Response('<html>', { status: 401 }));
    await expect(submitPassword(PASSWORD)).resolves.toEqual({ kind: 'refused' });
  });

  it('tells a hub with no password apart, with its command (SETPW-AREQ3)', async () => {
    stubFetchAnswer(
      new Response(
        JSON.stringify({
          error: 'password_not_set',
          message: 'no WebUI password is set on this hub',
          command: 'ah server set-password --db-path /srv/ah/daemon.sqlite',
          user: 'ah',
        }),
        { status: 401 },
      ),
    );
    await expect(submitPassword(PASSWORD)).resolves.toEqual({
      kind: 'not-set',
      command: 'ah server set-password --db-path /srv/ah/daemon.sqlite',
      user: 'ah',
    });
  });

  it('falls back to the plain command when the hub sent none', async () => {
    stubFetchAnswer(new Response(JSON.stringify({ error: 'password_not_set' }), { status: 401 }));
    await expect(submitPassword(PASSWORD)).resolves.toEqual({
      kind: 'not-set',
      command: 'ah server set-password',
      user: '',
    });
  });

  it('sends keepSignedIn only when it is asked for (WSIGN-AREQ4)', async () => {
    const fetchMock = stubFetchAnswer(new Response(null, { status: 204 }));
    await submitPassword(PASSWORD, false);
    await submitPassword(PASSWORD, true);
    const bodies = fetchMock.mock.calls.map(call =>
      JSON.parse(String((call as unknown as [string, RequestInit])[1].body)),
    );
    expect(bodies).toEqual([{ password: PASSWORD }, { password: PASSWORD, keepSignedIn: true }]);
  });

  it('reads Retry-After in whole seconds for a throttled attempt', async () => {
    stubFetchAnswer(
      new Response(JSON.stringify({ error: 'too_many_attempts' }), {
        status: 429,
        headers: { 'Retry-After': '7' },
      }),
    );
    await expect(submitPassword(PASSWORD)).resolves.toEqual({
      kind: 'throttled',
      retryAfterSeconds: 7,
    });
  });

  it('treats an unreadable Retry-After as one second', async () => {
    stubFetchAnswer(new Response(null, { status: 429, headers: { 'Retry-After': 'soon' } }));
    await expect(submitPassword(PASSWORD)).resolves.toEqual({
      kind: 'throttled',
      retryAfterSeconds: 1,
    });
  });

  it('reports any other answer as failed, with its status', async () => {
    stubFetchAnswer(new Response(null, { status: 403 }));
    await expect(submitPassword(PASSWORD)).resolves.toEqual({ kind: 'failed', status: 403 });
  });
});

describe('isInsecureRemoteOrigin', () => {
  it('flags plain HTTP on a name or address other than the loopback', () => {
    expect(isInsecureRemoteOrigin(new URL('http://hub.home.arpa:3001/auth/password'))).toBe(true);
    expect(isInsecureRemoteOrigin(new URL('http://192.168.1.20:3001/'))).toBe(true);
  });

  it('does not flag loopback over HTTP, or any HTTPS origin', () => {
    expect(isInsecureRemoteOrigin(new URL('http://localhost:3001/'))).toBe(false);
    expect(isInsecureRemoteOrigin(new URL('http://127.0.0.1:3001/'))).toBe(false);
    expect(isInsecureRemoteOrigin(new URL('https://hub.example.test/'))).toBe(false);
  });
});

describe('passwordSignInMessage', () => {
  it('tells the viewer how to set a password when the hub refuses', () => {
    expect(passwordSignInMessage({ kind: 'refused' })).toContain('ah server set-password');
  });

  it('says how long to wait when throttled, in the countdown wording (WSIGN-AREQ2)', () => {
    expect(passwordSignInMessage({ kind: 'throttled', retryAfterSeconds: 30 })).toBe(
      'Too many attempts. Try again in 30\u00a0s.',
    );
  });
});
