/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sign-out page's live services: the hub's session endpoint, and the
 * sign-in page to land on — the login route the app resolved at start
 * (WSIGN-AREQ1), or, while that is not settled yet, the hub's own page for
 * its mode.
 */

import {
  PASSKEY_SIGN_IN_ROUTE,
  PASSWORD_SIGN_IN_ROUTE,
  getLoginRedirectPolicy,
  getLoginRoute,
} from '../../lib/auth-redirect';
import { fetchSignInMethods } from '../../lib/passkey-sign-in';
import { signOut } from '../../lib/webui-session';
import type { SignOutServices } from './services';

export function createLiveSignOutServices(): SignOutServices {
  return {
    signOut,
    signInPage: async () => {
      if (getLoginRedirectPolicy() === 'enabled') return getLoginRoute();
      const methods = await fetchSignInMethods().catch(() => null);
      return methods?.mode === 'passkey' ? PASSKEY_SIGN_IN_ROUTE : PASSWORD_SIGN_IN_ROUTE;
    },
    leave: url => window.location.replace(url),
  };
}
