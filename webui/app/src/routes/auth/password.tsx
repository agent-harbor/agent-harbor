/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Password sign-in of the OSS single-user hub (`specs/Self-Hosted-Fleet.md`
 * §3.9, step 2a), drawn by the shared `PasswordSignInView` on `SignInShell`
 * (`specs/WebUI-PRD.md`, WSIGN-AREQ2). The request lives in
 * `~/lib/password-sign-in`; the page's state is its ViewModel
 * (pages/sign-in/password-sign-in-page-vm.ts), and this route supplies the
 * services and where a signed-in viewer goes.
 *
 * The password is cleared from the form at submit, so it is not left in the
 * page while the request is in flight, and it is never stored. "Keep me signed
 * in" starts unchecked on every visit and is sent only when checked
 * (WSIGN-AREQ4); the page stores nothing about it.
 *
 * When the hub requires both factors (`webui.sign-in = "password+passkey"`), the
 * password step returns a sign-in ticket held only in this page's memory, and
 * the passkey prompt follows on the same page; the hub carries the "keep me
 * signed in" choice with the ticket. When the hub offers a passkey alone, the
 * form is replaced by a link to `/auth/passkey`.
 *
 * A throttled attempt counts its wait down once a second, with the button
 * disabled, and the message clears at zero. That countdown is the page's only
 * timer, and it stops at zero.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useSearchParams } from '@solidjs/router';

import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import { PasswordSignInPageView } from '~/pages/sign-in/PasswordSignInPageView';
import { createPasswordSignInPageVM } from '~/pages/sign-in/password-sign-in-page-vm';
import { useSignInPageServices } from '~/pages/sign-in/services-context';

export default function PasswordSignInRoute() {
  const [searchParams] = useSearchParams();
  const services = useSignInPageServices();
  const vm = createPasswordSignInPageVM(services, {
    // `next` is honoured only for a path on this document (see
    // `resolvePostLoginTarget`), so it cannot send the viewer elsewhere.
    onSignedIn: () => {
      const next = typeof searchParams['next'] === 'string' ? searchParams['next'] : undefined;
      services.location.replace(resolvePostLoginTarget('/', next));
    },
  });
  return (
    <>
      <Title>{format(t`Sign In - Agent Harbor`)}</Title>
      <PasswordSignInPageView vm={vm} />
    </>
  );
}
