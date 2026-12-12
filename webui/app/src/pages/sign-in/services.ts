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

import type { SignInNotice } from '@agent-harbor/webui-shared/components/sign-in/index';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

import type { EnrolOutcome, PasskeyOutcome, SignInMethods } from '../../lib/passkey-sign-in';
import type { PasswordSignInOutcome } from '../../lib/password-sign-in';

/** What the page says when the hub does not answer. */
export const UNREACHABLE_MESSAGE: Msg = t`The hub could not be reached. Try again.`;

/**
 * A sign-in notice as the viewmodels hold it: the text is a message, formatted
 * only when the page reads it (`formatNotice`), so a locale change re-renders
 * it. Text that arrives already formatted (a lib helper, a server reason) is
 * carried with `verbatim`.
 */
export type SignInNoticeMsg = Omit<SignInNotice, 'text'> & { text: Msg };

/** The view's notice for a viewmodel's message notice. */
export function formatNotice(notice: SignInNoticeMsg | null): SignInNotice | null {
  return notice === null ? null : { ...notice, text: format(notice.text) };
}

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
