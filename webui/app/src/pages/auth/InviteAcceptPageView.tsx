/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page: the shared sign-in view with the invitation's details,
 * Accept (or, under another account, "Sign in as <invited email>"), sign-in
 * and sign-up links, on a deployment with hosted auth (`PlatformOnly`). It
 * reads the invitation once, on mount.
 */

import { onMount, type JSX } from 'solid-js';
import { InviteAcceptView } from '@agent-harbor/webui-shared/components/sign-in/index';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { InviteAcceptPageVM } from './invite-accept-page-vm';

export function InviteAcceptPageView(props: { vm: InviteAcceptPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="auth" featureLabel={format(t`Authentication`)}>
      <InvitePage vm={props.vm} />
    </PlatformOnly>
  );
}

/**
 * The page inside the gate: it reads the invitation on mount, so a deployment
 * without hosted auth (the upgrade note) asks the server nothing.
 */
function InvitePage(props: { vm: InviteAcceptPageVM }): JSX.Element {
  onMount(() => void props.vm.load());
  return (
    <InviteAcceptView
      state={props.vm.state()}
      hasToken={props.vm.hasToken()}
      message={props.vm.message()}
      invitation={props.vm.invitation()}
      signedInEmail={props.vm.signedInEmail()}
      needsAccount={props.vm.needsAccount()}
      onAccept={() => void props.vm.accept()}
      onSwitchAccount={() => void props.vm.switchAccount()}
      signInHref={props.vm.signInHref()}
      signUpHref={props.vm.signUpHref()}
    />
  );
}
