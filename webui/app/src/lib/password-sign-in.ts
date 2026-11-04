/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser side of the OSS single-user hub's password sign-in
 * (`specs/Self-Hosted-Fleet.md` §3.9, step 2a): one POST of the password, and
 * the reading of its answer.
 *
 * The password goes only in the JSON body of that same-origin POST. It is not
 * stored, not put in the URL and not logged. The hub gives the same `401` for a
 * wrong password and for a password that is not set, so this module reports
 * what an answer means and nothing more.
 */

/** The hub's password sign-in route, same-origin in the browser. */
export const PASSWORD_SESSION_ROUTE = '/api/v1/auth/password/session';

/** What an attempt to sign in came to. */
export type PasswordSignInOutcome =
  /** The hub set the session cookie. */
  | { kind: 'signed-in' }
  /** The password is right and a passkey must follow (`password+passkey`). */
  | { kind: 'ticket'; ticket: string }
  /** A wrong password, or none set yet: the hub does not say which. */
  | { kind: 'refused' }
  /** The hub makes this address wait before its next attempt. */
  | { kind: 'throttled'; retryAfterSeconds: number }
  /** Any other answer. */
  | { kind: 'failed'; status: number };

/**
 * Send `password` to the hub and report what came back. Only the outcome is
 * returned, never the password. A network failure rejects, and the caller
 * shows it.
 */
export async function submitPassword(password: string): Promise<PasswordSignInOutcome> {
  const response = await fetch(PASSWORD_SESSION_ROUTE, {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ password }),
  });
  if (response.status === 200) {
    const body = (await response.json()) as { ticket?: unknown };
    if (typeof body.ticket === 'string') {
      return { kind: 'ticket', ticket: body.ticket };
    }
    return { kind: 'failed', status: response.status };
  }
  if (response.ok) {
    return { kind: 'signed-in' };
  }
  if (response.status === 401) {
    return { kind: 'refused' };
  }
  if (response.status === 429) {
    const seconds = Number(response.headers.get('Retry-After'));
    return {
      kind: 'throttled',
      retryAfterSeconds: Number.isFinite(seconds) && seconds > 0 ? Math.ceil(seconds) : 1,
    };
  }
  return { kind: 'failed', status: response.status };
}

/** Hosts a browser treats as a secure context over plain HTTP. */
const LOOPBACK_HOSTS = new Set(['localhost', '127.0.0.1', '[::1]']);

/**
 * Whether a page at `url` would send the password over an unencrypted,
 * non-loopback connection. The page warns then, because the password would
 * cross the LAN in the clear.
 */
export function isInsecureRemoteOrigin(url: URL): boolean {
  return url.protocol === 'http:' && !LOOPBACK_HOSTS.has(url.hostname);
}

/** The line the page shows for an outcome that is not a sign-in. */
export function passwordSignInMessage(outcome: PasswordSignInOutcome): string {
  switch (outcome.kind) {
    case 'signed-in':
      return '';
    case 'ticket':
      return '';
    case 'refused':
      return 'The password was not recognized. If the hub has no password yet, run `ah server set-password` on the hub.';
    case 'throttled':
      return `Too many attempts. Wait ${outcome.retryAfterSeconds} seconds and try again.`;
    case 'failed':
      return `Sign-in failed (HTTP ${outcome.status}).`;
  }
}
