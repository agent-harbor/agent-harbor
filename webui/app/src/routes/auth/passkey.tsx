/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Passkey (WebAuthn) sign-in and enrolment of the OSS single-user hub
 * (`specs/Self-Hosted-Fleet.md` §3.9, step 2b), drawn by the shared
 * `PasskeySignInView` on `SignInShell` (`specs/WebUI-PRD.md`, WSIGN-AREQ2). The
 * ceremony lives in `~/lib/passkey-sign-in`; the page's state is its
 * ViewModel (pages/sign-in/passkey-sign-in-page-vm.ts), and this route
 * supplies the services and where a signed-in viewer goes.
 *
 * Sign-in needs no session, and offers "Keep me signed in" (unchecked on every
 * visit, sent only when checked, WSIGN-AREQ4). Enrolment needs a WebUI session,
 * so a browser that has not signed in gets the hub's refusal, and the page says
 * to sign in first. A passkey is offered only on an `https` origin or on
 * localhost, because a browser runs WebAuthn only in a secure context.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useSearchParams } from '@solidjs/router';

import { resolvePostLoginTarget } from '~/lib/auth-redirect';
import { PasskeySignInPageView } from '~/pages/sign-in/PasskeySignInPageView';
import { createPasskeySignInPageVM } from '~/pages/sign-in/passkey-sign-in-page-vm';
import { useSignInPageServices } from '~/pages/sign-in/services-context';

export default function PasskeySignInRoute() {
  const [searchParams] = useSearchParams();
  const services = useSignInPageServices();
  const vm = createPasskeySignInPageVM(services, {
    // `next` is honoured only for a path on this document.
    onSignedIn: () => {
      const next = typeof searchParams['next'] === 'string' ? searchParams['next'] : undefined;
      services.location.replace(resolvePostLoginTarget('/', next));
    },
  });
  return (
    <>
      <Title>{format(t`Passkey Sign In - Agent Harbor`)}</Title>
      <PasskeySignInPageView vm={vm} />
    </>
  );
}
