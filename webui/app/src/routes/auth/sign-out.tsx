/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/auth/sign-out`: ends this browser's session on a single-user hub
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ3), on the user's click, and goes to the
 * hub's sign-in page.
 *
 * The page does nothing on load. It only offers a "Sign out" button: any site
 * can link to or open this address, and a page that signed out on load would
 * let it end the owner's session (the request would be the WebUI's own,
 * same-origin, so the hub's Fetch Metadata check could not tell). The top
 * bar's menu links here, as every menu entry is an ordinary link
 * (`HamburgerMenu`).
 *
 * The hub revokes the session before it answers and clears the cookie; the
 * page then goes to the current sign-in page (the password page, or the
 * passkey page on a hub in `passkey` mode). When the hub cannot be reached the
 * page says so and the button stays, rather than showing a sign-in page while
 * the session is still live.
 */

import { createSignal, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import {
  SignInButton,
  SignInMessage,
  SignInShell,
} from '@agent-harbor/webui-shared/components/sign-in/index';
import {
  PASSKEY_SIGN_IN_ROUTE,
  PASSWORD_SIGN_IN_ROUTE,
  getLoginRedirectPolicy,
  getLoginRoute,
} from '~/lib/auth-redirect';
import { fetchSignInMethods } from '~/lib/passkey-sign-in';
import { signOut } from '~/lib/webui-session';

/**
 * The sign-in page to land on after signing out: the login route the app
 * resolved at start (WSIGN-AREQ1), or, while that is not settled yet, the
 * hub's own page for its mode.
 */
async function signInPageAfterSignOut(): Promise<string> {
  if (getLoginRedirectPolicy() === 'enabled') {
    return getLoginRoute();
  }
  const methods = await fetchSignInMethods().catch(() => null);
  return methods?.mode === 'passkey' ? PASSKEY_SIGN_IN_ROUTE : PASSWORD_SIGN_IN_ROUTE;
}

export default function SignOutRoute() {
  const [failed, setFailed] = createSignal(false);
  const [busy, setBusy] = createSignal(false);

  const onSignOut = async () => {
    if (busy()) {
      return;
    }
    setBusy(true);
    setFailed(false);
    if (await signOut()) {
      window.location.replace(await signInPageAfterSignOut());
      return;
    }
    setBusy(false);
    setFailed(true);
  };

  return (
    <>
      <Title>Sign Out - Agent Harbor</Title>
      <SignInShell heading="Sign out" context="of the Agent Harbor hub">
        <p class="text-sm text-text-secondary">
          This ends this browser's session. You will need the hub's password (or your passkey) to
          sign in again.
        </p>
        <Show when={failed()}>
          <SignInMessage tone="error">
            The hub could not be reached, so this browser is still signed in. Try again.
          </SignInMessage>
        </Show>
        <SignInButton
          type="button"
          label="Sign out"
          busyLabel="Signing out…"
          busy={busy()}
          onClick={() => void onSignOut()}
        />
        <p class="text-center text-sm">
          <a
            href="/"
            class="font-medium text-brand underline-offset-2 hover:underline focus-visible:ring-1 focus-visible:ring-brand/60 focus-visible:outline-none"
          >
            Stay signed in
          </a>
        </p>
      </SignInShell>
    </>
  );
}
