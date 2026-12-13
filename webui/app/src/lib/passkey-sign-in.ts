/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser side of the OSS single-user hub's passkey (WebAuthn) sign-in and
 * enrolment (`specs/Self-Hosted-Fleet.md` §3.9, step 2b).
 *
 * The hub sends and checks the ceremony's options; the browser runs
 * `navigator.credentials.get` / `create` and posts the result back as
 * base64url fields. The hub checks the origin, the RP ID, the challenge and the
 * signature, so this module only moves bytes and reports the answer.
 *
 * A passkey needs a secure context. The page does not offer one unless the
 * browser reports `isSecureContext`, and the hub's RP origin is `https`.
 */

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { throttledMessage } from './password-sign-in';

/** Which sign-in methods the hub offers (`GET`, no session needed). */
export const SIGN_IN_METHODS_ROUTE = '/api/v1/auth/webui/sign-in';
/** A fresh challenge for a passkey sign-in. */
export const PASSKEY_SIGN_IN_OPTIONS_ROUTE = '/api/v1/auth/passkey/sign-in/options';
/** The passkey assertion that signs the browser in. */
export const PASSKEY_SIGN_IN_ROUTE = '/api/v1/auth/passkey/sign-in/session';
/** A challenge to enrol a passkey. Needs a WebUI session. */
export const PASSKEY_REGISTRATION_OPTIONS_ROUTE = '/api/v1/auth/passkey/registration/options';
/** The new passkey. Needs a WebUI session. */
export const PASSKEY_REGISTRATION_ROUTE = '/api/v1/auth/passkey/registration';

/** The sign-in methods the hub reports. */
export interface SignInMethods {
  /** `password`, `passkey` or `password+passkey`. */
  mode: string;
  /** Whether the password form is offered. */
  password: boolean;
  /** Whether passkey sign-in is offered (a relying party is configured). */
  passkey: boolean;
  /** Whether a passkey can be enrolled (a relying party is configured). */
  enrol: boolean;
  /**
   * Whether the server is a single-user hub that requires sign-in (REST
   * authentication configured), so a page visited signed out goes to sign-in
   * (`specs/WebUI-PRD.md`, WSIGN-AREQ1). `false` when an older hub omits it.
   */
  required: boolean;
}

/** What a passkey step came to. */
export type PasskeyOutcome =
  /** The hub set the session cookie. */
  | { kind: 'signed-in' }
  /** The hub refused the passkey (or the ticket). It does not say which. */
  | { kind: 'refused' }
  /** The browser has no passkey, or the user dismissed the prompt. */
  | { kind: 'cancelled' }
  /** The hub makes this address wait before its next attempt. */
  | { kind: 'throttled'; retryAfterSeconds: number }
  /** The hub does not offer passkey sign-in. */
  | { kind: 'not-offered' }
  /** Any other answer. */
  | { kind: 'failed'; status: number };

/**
 * Encode bytes as base64url without padding, as WebAuthn serializes them.
 */
export function bytesToBase64Url(bytes: ArrayBuffer | Uint8Array): string {
  const view = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
  let binary = '';
  for (const byte of view) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary).replace(/\+/g, '-').replace(/\//g, '_').replace(/=+$/, '');
}

/** Decode a base64url string (padding optional) to bytes. */
export function base64UrlToBytes(text: string): Uint8Array {
  const padded = text
    .replace(/-/g, '+')
    .replace(/_/g, '/')
    .padEnd(text.length + ((4 - (text.length % 4)) % 4), '=');
  const binary = atob(padded);
  const bytes = new Uint8Array(binary.length);
  for (let index = 0; index < binary.length; index += 1) {
    bytes[index] = binary.charCodeAt(index);
  }
  return bytes;
}

/**
 * Whether a passkey may be offered on the page at `url`. A browser runs WebAuthn
 * only in a secure context: `https`, or a loopback host. A plain-HTTP origin on
 * the LAN gets no passkey, as the hub's RP origin is `https` (OQ-PWL1).
 */
export function passkeyContextAllows(url: URL, secureContext: boolean): boolean {
  if (!secureContext) {
    return false;
  }
  return url.protocol === 'https:' || ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
}

/** Read the sign-in methods the hub offers. */
export async function fetchSignInMethods(): Promise<SignInMethods> {
  const response = await fetch(SIGN_IN_METHODS_ROUTE, { credentials: 'same-origin' });
  if (!response.ok) {
    throw new Error(`sign-in methods: HTTP ${response.status}`);
  }
  const body = (await response.json()) as Partial<SignInMethods>;
  return {
    mode: typeof body.mode === 'string' ? body.mode : 'password',
    password: body.password === true,
    passkey: body.passkey === true,
    enrol: body.enrol === true,
    required: body.required === true,
  };
}

/** The browser API this module uses, typed narrowly so a test can stand in for it. */
export interface CredentialsApi {
  get(options: { publicKey: Record<string, unknown> }): Promise<Credential | null>;
  create(options: { publicKey: Record<string, unknown> }): Promise<Credential | null>;
}

/** The credential's response fields the module reads. */
interface PublicKeyResponse {
  id: string;
  rawId: ArrayBuffer;
  type: string;
  // The fields of an assertion (`get`) or of a registration (`create`).
  response: {
    clientDataJSON: ArrayBuffer;
    authenticatorData?: ArrayBuffer;
    signature?: ArrayBuffer;
    attestationObject?: ArrayBuffer;
  };
}

/** A field the browser always returns for this ceremony. */
function requiredField(field: ArrayBuffer | undefined): ArrayBuffer {
  if (field === undefined) {
    throw new Error('the authenticator returned no field the hub needs');
  }
  return field;
}

function credentialsApi(): CredentialsApi | undefined {
  return (globalThis.navigator?.credentials as unknown as CredentialsApi | undefined) ?? undefined;
}

/**
 * Sign in with a passkey. `ticket` is the sign-in ticket the password step
 * returned, when both factors are required. `keepSignedIn` asks for the long
 * session (WSIGN-AREQ4) and is sent only when `true`; with a ticket the hub uses
 * the choice the password step recorded. Returns the outcome; never the
 * assertion.
 */
export async function signInWithPasskey(
  ticket?: string,
  keepSignedIn = false,
): Promise<PasskeyOutcome> {
  const options = await fetch(PASSKEY_SIGN_IN_OPTIONS_ROUTE, {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  });
  if (options.status === 404) {
    return { kind: 'not-offered' };
  }
  if (!options.ok) {
    return { kind: 'failed', status: options.status };
  }
  const challenge = (await options.json()) as {
    challenge: string;
    rpId: string;
    timeout: number;
    userVerification: string;
    allowCredentials: { type: string; id: string }[];
  };
  const api = credentialsApi();
  if (!api) {
    return { kind: 'cancelled' };
  }
  let credential: Credential | null;
  try {
    credential = await api.get({
      publicKey: {
        challenge: base64UrlToBytes(challenge.challenge),
        rpId: challenge.rpId,
        timeout: challenge.timeout,
        userVerification: challenge.userVerification,
        allowCredentials: challenge.allowCredentials.map(entry => ({
          type: entry.type,
          id: base64UrlToBytes(entry.id),
        })),
      },
    });
  } catch {
    return { kind: 'cancelled' };
  }
  if (!credential) {
    return { kind: 'cancelled' };
  }
  const assertion = credential as unknown as PublicKeyResponse;
  const body: Record<string, unknown> = {
    credential: {
      id: assertion.id,
      type: assertion.type,
      response: {
        clientDataJSON: bytesToBase64Url(assertion.response.clientDataJSON),
        authenticatorData: bytesToBase64Url(requiredField(assertion.response.authenticatorData)),
        signature: bytesToBase64Url(requiredField(assertion.response.signature)),
      },
    },
  };
  if (ticket !== undefined) {
    body['ticket'] = ticket;
  }
  if (keepSignedIn) {
    body['keepSignedIn'] = true;
  }
  const response = await fetch(PASSKEY_SIGN_IN_ROUTE, {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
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

/** The result of enrolling a passkey. */
export type EnrolOutcome =
  | { kind: 'enrolled'; id: string }
  | { kind: 'cancelled' }
  | { kind: 'refused'; message: string }
  | { kind: 'failed'; status: number };

/**
 * Enrol a passkey for this hub. The browser must hold a WebUI session (the hub
 * answers `401` otherwise, and the page says so). `nickname` names the passkey
 * in the hub's list.
 */
export async function enrolPasskey(nickname: string): Promise<EnrolOutcome> {
  const options = await fetch(PASSKEY_REGISTRATION_OPTIONS_ROUTE, {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  });
  if (!options.ok) {
    return { kind: 'failed', status: options.status };
  }
  const challenge = (await options.json()) as {
    challenge: string;
    rp: { id: string; name: string };
    user: { id: string; name: string; displayName: string };
    pubKeyCredParams: { type: string; alg: number }[];
    authenticatorSelection: Record<string, string>;
    excludeCredentials: { type: string; id: string }[];
    attestation: string;
    timeout: number;
  };
  const api = credentialsApi();
  if (!api) {
    return { kind: 'cancelled' };
  }
  let credential: Credential | null;
  try {
    credential = await api.create({
      publicKey: {
        challenge: base64UrlToBytes(challenge.challenge),
        rp: challenge.rp,
        user: { ...challenge.user, id: base64UrlToBytes(challenge.user.id) },
        pubKeyCredParams: challenge.pubKeyCredParams,
        authenticatorSelection: challenge.authenticatorSelection,
        excludeCredentials: challenge.excludeCredentials.map(entry => ({
          type: entry.type,
          id: base64UrlToBytes(entry.id),
        })),
        attestation: challenge.attestation,
        timeout: challenge.timeout,
      },
    });
  } catch {
    return { kind: 'cancelled' };
  }
  if (!credential) {
    return { kind: 'cancelled' };
  }
  const created = credential as unknown as PublicKeyResponse;
  const response = await fetch(PASSKEY_REGISTRATION_ROUTE, {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({
      nickname,
      credential: {
        id: created.id,
        type: created.type,
        response: {
          clientDataJSON: bytesToBase64Url(created.response.clientDataJSON),
          attestationObject: bytesToBase64Url(requiredField(created.response.attestationObject)),
        },
      },
    }),
  });
  if (response.status === 201) {
    const body = (await response.json()) as { id: string };
    return { kind: 'enrolled', id: body.id };
  }
  if (response.status === 400) {
    return { kind: 'refused', message: format(t`The hub did not accept the passkey. Try again.`) };
  }
  return { kind: 'failed', status: response.status };
}

/** The line the page shows for a passkey outcome that is not a sign-in. */
export function passkeyMessage(outcome: PasskeyOutcome): string {
  switch (outcome.kind) {
    case 'signed-in':
      return '';
    case 'refused':
      return format(t`The passkey was not recognized. Use the passkey enrolled for this hub.`);
    case 'cancelled':
      return format(t`The passkey prompt was closed. Try again to sign in with your passkey.`);
    case 'throttled':
      return throttledMessage(outcome.retryAfterSeconds);
    case 'not-offered':
      return format(t`Passkey sign-in is not offered by this hub.`);
    case 'failed': {
      const status = outcome.status;
      return format(
        t({ comment: 'status: the HTTP status code' })`Sign-in failed (HTTP ${status}).`,
      );
    }
  }
}
