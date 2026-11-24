/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the hub's sign-in pages (`/auth/password`, `/auth/passkey`;
 * WSIGN-AREQ2) are given (WTA-AREQ4): the hub's sign-in methods, the password
 * and passkey steps, passkey enrolment, and the page's address (whether it is
 * secure enough for a passkey or a password, and leaving for the signed-in
 * target). The live set talks to the hub and the browser; a story or test
 * supplies a stand-in.
 */

import type { EnrolOutcome, PasskeyOutcome, SignInMethods } from '../../lib/passkey-sign-in';
import type { PasswordSignInOutcome } from '../../lib/password-sign-in';

/** What the page says when the hub does not answer. */
export const UNREACHABLE_MESSAGE = 'The hub could not be reached. Try again.';

export interface SignInPageServices {
  /** The sign-in methods the hub offers (`GET /api/v1/auth/webui/sign-in`). */
  methods: () => Promise<SignInMethods>;
  /** The password step; `keepSignedIn` asks for the long session. */
  submitPassword: (password: string, keepSignedIn: boolean) => Promise<PasswordSignInOutcome>;
  /** The passkey step, alone or completing a password ticket. */
  signInWithPasskey: (ticket: string | undefined, keepSignedIn: boolean) => Promise<PasskeyOutcome>;
  /** Enrol a passkey under `nickname` (needs a WebUI session). */
  enrolPasskey: (nickname: string) => Promise<EnrolOutcome>;
  /** The page's address. */
  location: {
    url: () => URL;
    isSecureContext: () => boolean;
    /** Leave the sign-in page for `path` (a full navigation: the session cookie is new). */
    replace: (path: string) => void;
  };
}
