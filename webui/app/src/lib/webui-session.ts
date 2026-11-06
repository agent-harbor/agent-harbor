/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser's view of its own WebUI session on a single-user hub
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ1 and WSIGN-AREQ3): whether the cookie it
 * holds is a live session, and how to end it.
 *
 * `GET /api/v1/auth/webui/session` is asked once per page load, before any page
 * reads the API, so a signed-out visit goes to sign-in without drawing the page
 * first. For a "keep me signed in" session the same answer re-sends the cookie
 * with a fresh lifetime, so the browser's copy slides as the hub's does
 * (WSIGN-AREQ4). Nothing here reads or stores the cookie: it is `HttpOnly`.
 */

/** The cookie's own session. */
export const WEBUI_SESSION_ROUTE = '/api/v1/auth/webui/session';
/** Ends the cookie's own session and clears the cookie. */
export const WEBUI_SIGN_OUT_ROUTE = '/api/v1/auth/webui/sign-out';

/** A live web session, as the hub describes it. */
export interface WebSession {
  /** How it was signed in: `password`, `passkey` or `login-link`. */
  method: string;
  /** Whether it is a long, "keep me signed in" session. */
  keepSignedIn: boolean;
  /** When it ends without further use, in Unix seconds. */
  expiresAt: number;
}

/** What the session check found. */
export type WebSessionStatus =
  | { kind: 'signed-in'; session: WebSession }
  | { kind: 'signed-out' }
  /** The hub could not be asked (a network error, or an unexpected answer). */
  | { kind: 'unknown' };

/**
 * Ask the hub whether this browser's cookie is a live session. A `401` is
 * `signed-out`; any other failure is `unknown`, which the caller treats as
 * signed out on a hub that requires sign-in (it fails closed: the sign-in page
 * then says whether the hub can be reached).
 */
export async function fetchWebSession(): Promise<WebSessionStatus> {
  let response: Response;
  try {
    response = await fetch(WEBUI_SESSION_ROUTE, { credentials: 'same-origin' });
  } catch {
    return { kind: 'unknown' };
  }
  if (response.status === 401) {
    return { kind: 'signed-out' };
  }
  if (!response.ok) {
    return { kind: 'unknown' };
  }
  try {
    const body = (await response.json()) as Partial<WebSession>;
    return {
      kind: 'signed-in',
      session: {
        method: typeof body.method === 'string' ? body.method : 'password',
        keepSignedIn: body.keepSignedIn === true,
        expiresAt: typeof body.expiresAt === 'number' ? body.expiresAt : 0,
      },
    };
  } catch {
    return { kind: 'unknown' };
  }
}

/**
 * End this browser's session on the hub. Resolves `true` when the hub ended it
 * (or it had already ended), `false` when the hub could not be reached or
 * refused, so the caller can say so instead of pretending.
 */
export async function signOut(): Promise<boolean> {
  try {
    const response = await fetch(WEBUI_SIGN_OUT_ROUTE, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: '{}',
    });
    return response.ok || response.status === 401;
  } catch {
    return false;
  }
}
