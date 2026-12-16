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

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { SignOutPageView } from '../../pages/sign-out/SignOutPageView';
import { useSignOutServices } from '../../pages/sign-out/services-context';
import { createSignOutPageVM } from '../../pages/sign-out/sign-out-page-vm';

export default function SignOutRoute() {
  const vm = createSignOutPageVM(useSignOutServices());
  return (
    <>
      <Title>{format(t`Sign Out - Agent Harbor`)}</Title>
      <SignOutPageView vm={vm} />
    </>
  );
}
