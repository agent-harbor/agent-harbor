/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser side of the OSS single-user hub's password sign-in
 * (`specs/Self-Hosted-Fleet.md` §3.9, step 2a): one POST of the password, and
 * the reading of its answer.
 *
 * The password goes only in the JSON body of that same-origin POST. It is not
 * stored, not put in the URL and not logged. A wrong password and a hub with no
 * usable password are told apart (`specs/CLI/server.md`, SETPW-AREQ3): the
 * latter answers `password_not_set` with the exact command that sets one on
 * this hub, which the page shows.
 */

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

/** The hub's password sign-in route, same-origin in the browser. */
export const PASSWORD_SESSION_ROUTE = '/api/v1/auth/password/session';

/** What an attempt to sign in came to. */
export type PasswordSignInOutcome =
  /** The hub set the session cookie. */
  | { kind: 'signed-in' }
  /** The password is right and a passkey must follow (`password+passkey`). */
  | { kind: 'ticket'; ticket: string }
  /** A wrong password. */
  | { kind: 'refused' }
  /**
   * The hub has no usable password (SETPW-AREQ3). `command` is the exact command
   * that sets one on this hub and `user` the account the hub runs as; either is
   * empty when the hub did not send it.
   */
  | { kind: 'not-set'; command: string; user: string }
  /** The hub makes this address wait before its next attempt. */
  | { kind: 'throttled'; retryAfterSeconds: number }
  /** Any other answer. */
  | { kind: 'failed'; status: number };

/** The command that sets the password when the hub sent none. */
export const DEFAULT_SET_PASSWORD_COMMAND = 'ah server set-password';

/**
 * Send `password` to the hub and report what came back. Only the outcome is
 * returned, never the password. `keepSignedIn` asks for the long session
 * ("Keep me signed in", WSIGN-AREQ4) and is sent only when `true`, so a hub that
 * does not know the field sees the request it always did. A network failure
 * rejects, and the caller shows it.
 */
export async function submitPassword(
  password: string,
  keepSignedIn = false,
): Promise<PasswordSignInOutcome> {
  const body: { password: string; keepSignedIn?: true } = { password };
  if (keepSignedIn) {
    body.keepSignedIn = true;
  }
  const response = await fetch(PASSWORD_SESSION_ROUTE, {
    method: 'POST',
    credentials: 'same-origin',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  });
  if (response.status === 200) {
    const answer = (await response.json()) as { ticket?: unknown };
    if (typeof answer.ticket === 'string') {
      return { kind: 'ticket', ticket: answer.ticket };
    }
    return { kind: 'failed', status: response.status };
  }
  if (response.ok) {
    return { kind: 'signed-in' };
  }
  if (response.status === 401) {
    return refusal(response);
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

/**
 * Read a `401`: `password_not_set` with its command, or any other refusal. A body
 * that is not the hub's JSON is a plain refusal.
 */
async function refusal(response: Response): Promise<PasswordSignInOutcome> {
  let answer: { error?: unknown; command?: unknown; user?: unknown } = {};
  try {
    answer = (await response.json()) as typeof answer;
  } catch {
    return { kind: 'refused' };
  }
  if (answer.error !== 'password_not_set') {
    return { kind: 'refused' };
  }
  return {
    kind: 'not-set',
    command:
      typeof answer.command === 'string' && answer.command.trim() !== ''
        ? answer.command
        : DEFAULT_SET_PASSWORD_COMMAND,
    user: typeof answer.user === 'string' ? answer.user : '',
  };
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

/**
 * The line a throttled attempt shows while it waits, `seconds` from now
 * (WSIGN-AREQ2). The page counts it down once a second. With `until` (a wait
 * of a minute or more, see {@link throttleEndsAt}) it also names the local time
 * the wait ends: "Try again in 75 s, until 14:05." The number and its
 * unit are joined by a no-break space, so a narrow screen never splits them.
 */
export function throttledMessage(seconds: number, until?: string): string {
  // Both messages hold a literal no-break space (U+00A0) between the number
  // and its unit, since t`…` text cannot carry the \u00a0 escape.
  /* eslint-disable no-irregular-whitespace */
  return until
    ? format(
        t({
          comment:
            'seconds: a countdown in whole seconds; until: a local clock time such as 14:05. Keep the no-break space before "s".',
        })`Too many attempts. Try again in ${seconds} s, until ${until}.`,
      )
    : format(
        t({
          comment: 'seconds: a countdown in whole seconds. Keep the no-break space before "s".',
        })`Too many attempts. Try again in ${seconds} s.`,
      );
  /* eslint-enable no-irregular-whitespace */
}

/**
 * The second line of a throttled attempt. An operator read a lockout as a
 * forgotten password; the wait is the throttle's, and the password is as it was.
 */
export const THROTTLED_PASSWORD_UNCHANGED: Msg = t`Your password was not changed.`;

/** Waits this long or longer name the time they end. */
export const THROTTLE_END_TIME_FROM_SECONDS = 60;

/**
 * The local time (hours and minutes, in the viewer's locale) at which a wait of
 * `seconds` that starts at `now` ends, or `undefined` for a wait under
 * {@link THROTTLE_END_TIME_FROM_SECONDS}, which the countdown alone covers.
 */
export function throttleEndsAt(seconds: number, now: Date = new Date()): string | undefined {
  if (seconds < THROTTLE_END_TIME_FROM_SECONDS) {
    return undefined;
  }
  return new Intl.DateTimeFormat(undefined, { hour: '2-digit', minute: '2-digit' }).format(
    new Date(now.getTime() + seconds * 1000),
  );
}

/** The line the page shows for an outcome that is not a sign-in. */
export function passwordSignInMessage(outcome: PasswordSignInOutcome): string {
  switch (outcome.kind) {
    case 'signed-in':
      return '';
    case 'ticket':
      return '';
    case 'refused': {
      // The command is shown in backquotes, as code, and never translated.
      const command = `\`${DEFAULT_SET_PASSWORD_COMMAND}\``;
      return format(
        t({
          comment: 'command: the shell command that sets the password, verbatim',
        })`The password was not recognized. If the hub has no password yet, run ${command} on the hub.`,
      );
    }
    case 'not-set':
      return format(t`No password is set on this hub yet.`);
    case 'throttled':
      return throttledMessage(outcome.retryAfterSeconds);
    case 'failed': {
      const status = outcome.status;
      return format(
        t({ comment: 'status: the HTTP status code' })`Sign-in failed (HTTP ${status}).`,
      );
    }
  }
}
