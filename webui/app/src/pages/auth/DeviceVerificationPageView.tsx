/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The device-approval page (RFC 8628): the shared sign-in view with the user
 * code, the requesting device and Approve / Deny. The approving user must be
 * signed in to the platform, so the page is `PlatformOnly`: in local or
 * open-source mode it shows the upgrade note instead.
 */

import { onMount, type JSX } from 'solid-js';
import { DeviceVerificationView } from '@agent-harbor/webui-shared/components/sign-in/index';

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { PlatformOnly } from '../../components/platform/PlatformOnly';
import type { DeviceVerificationPageVM } from './device-verification-page-vm';

function Content(props: { vm: DeviceVerificationPageVM }): JSX.Element {
  onMount(() => props.vm.start());
  return (
    <DeviceVerificationView
      state={props.vm.state()}
      userCode={props.vm.userCode()}
      onUserCodeInput={props.vm.setUserCode}
      device={props.vm.device()}
      message={props.vm.message()}
      onDecide={decision => void props.vm.decide(decision)}
    />
  );
}

export function DeviceVerificationPageView(props: { vm: DeviceVerificationPageVM }): JSX.Element {
  return (
    <PlatformOnly feature="auth" featureLabel={format(t`Authentication`)}>
      <Content vm={props.vm} />
    </PlatformOnly>
  );
}
