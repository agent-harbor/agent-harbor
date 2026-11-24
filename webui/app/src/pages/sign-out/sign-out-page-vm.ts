/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sign-out page's ViewModel (specs/WebUI-PRD.md, WSIGN-AREQ3): nothing
 * happens on load; the user's click asks the hub to end the session, then
 * leaves for the sign-in page. When the hub cannot be reached the page says
 * so and the button stays, rather than showing a sign-in page while the
 * session is still live.
 */

import { createSignal } from 'solid-js';

import type { SignOutServices } from './services';

export interface SignOutPageVM {
  busy: () => boolean;
  failed: () => boolean;
  signOut: () => Promise<void>;
}

export function createSignOutPageVM(services: SignOutServices): SignOutPageVM {
  const [failed, setFailed] = createSignal(false);
  const [busy, setBusy] = createSignal(false);
  return {
    busy,
    failed,
    signOut: async () => {
      if (busy()) return;
      setBusy(true);
      setFailed(false);
      if (await services.signOut()) {
        services.leave(await services.signInPage());
        return;
      }
      setBusy(false);
      setFailed(true);
    },
  };
}
