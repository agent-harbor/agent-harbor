/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sign-in pages' live services: the hub's sign-in endpoints and the
 * browser's WebAuthn and location.
 */

import { enrolPasskey, fetchSignInMethods, signInWithPasskey } from '../../lib/passkey-sign-in';
import { submitPassword } from '../../lib/password-sign-in';
import type { SignInPageServices } from './services';

export function createLiveSignInPageServices(): SignInPageServices {
  return {
    methods: () => fetchSignInMethods(),
    submitPassword: (password, keepSignedIn) => submitPassword(password, keepSignedIn),
    signInWithPasskey: (ticket, keepSignedIn) => signInWithPasskey(ticket, keepSignedIn),
    enrolPasskey: nickname => enrolPasskey(nickname),
    location: {
      url: () => new URL(window.location.href),
      isSecureContext: () => window.isSecureContext,
      replace: path => window.location.replace(path),
    },
  };
}
