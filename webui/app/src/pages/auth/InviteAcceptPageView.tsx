/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The invitation page: the shared sign-in view with Accept, sign-in and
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
        message={props.vm.message()}
        needsAccount={props.vm.needsAccount()}
        onAccept={() => void props.vm.accept()}
        signInHref={props.vm.signInHref()}
        signUpHref={props.vm.signUpHref()}
      />
    </PlatformOnly>
  );
}
