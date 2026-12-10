/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page: the shared sign-in view with the invitation's
 * details, Accept, the switch to the invited account, and the sign-in and
 * sign-up links, on a deployment with hosted auth (`PlatformOnly`).
 */

import type { JSX } from 'solid-js';
import { InviteAcceptView } from '@agent-harbor/webui-shared/components/sign-in/index';

import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { InviteAcceptPageVM } from './invite-accept-page-vm';

export function InviteAcceptPageView(props: { vm: InviteAcceptPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="auth" featureLabel="Authentication">
      <InviteAcceptView
        state={props.vm.state()}
        hasToken={props.vm.hasToken()}
        link={props.vm.link()}
        details={props.vm.invitation()}
        signedInEmail={props.vm.signedInEmail()}
        signedInAsInvited={props.vm.signedInAsInvited()}
        onSwitchAccount={() => void props.vm.switchAccount()}
        switching={props.vm.switching()}
        switchError={props.vm.switchError()}
        message={props.vm.message()}
        needsAccount={props.vm.needsAccount()}
        onAccept={() => void props.vm.accept()}
        signInHref={props.vm.signInHref()}
        signUpHref={props.vm.signUpHref()}
      />
    </PlatformOnly>
  );
}
