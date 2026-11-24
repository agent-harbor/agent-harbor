/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Device Verification Page (RFC 8628 `/device` approval VIEW)
 *
 * The user is already authenticated against the platform (this page reuses the
 * existing browser session). They confirm the short `user_code` printed by a
 * headless `ah login` device, review the requesting device's name + key
 * fingerprint (the M3 UMK-rewrap consent panel), and Approve or Deny. Approval
 * POSTs to /api/v1/auth/device/approve; denial to /api/v1/auth/device/deny.
 *
 * Pre-fills ?user_code= from the verification_uri_complete the device printed.
 * The route delegates all state-machine + transport logic to the platform
 * device-verification viewmodel and draws the shared `DeviceVerificationView`
 * (the sign-in family's `SignInShell`); it owns only the Solid signals.
 */

import { createSignal, onMount } from 'solid-js';
import { Title } from '@solidjs/meta';
import { useSearchParams } from '@solidjs/router';
import { DeviceVerificationView } from '@agent-harbor/webui-shared/components/sign-in/index';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  submitDeviceDecision,
  normalizeUserCode,
  initialModel,
  isTerminal,
  type DeviceVerificationState,
  type RequestingDevice,
} from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

/**
 * Device-approval view (RFC 8628). The approving user must be authenticated
 * against the platform, so the default route export wraps this in a
 * `PlatformOnly` guard — in local/OSS mode it renders the UpgradeCTA instead.
 */
function DeviceVerificationContent() {
  const [searchParams] = useSearchParams();

  const seed = initialModel();
  const [state, setState] = createSignal<DeviceVerificationState>(seed.state);
  const [userCode, setUserCode] = createSignal(seed.userCode);
  const [message, setMessage] = createSignal(seed.message);
  // Device metadata is supplied by the verification link (and, in a later
  // milestone, a lookup endpoint). Optional -- the page still works without it.
  const [device, setDevice] = createSignal<RequestingDevice | null>(null);

  onMount(() => {
    const codeParam = searchParams['user_code'];
    if (typeof codeParam === 'string' && codeParam.length > 0) {
      setUserCode(normalizeUserCode(codeParam));
    }
    const nameParam = searchParams['device_name'];
    const fpParam = searchParams['fingerprint'];
    if (typeof nameParam === 'string' && nameParam.length > 0) {
      setDevice({
        name: nameParam,
        fingerprint: typeof fpParam === 'string' ? fpParam : '',
      });
    }
  });

  async function decide(decision: 'approve' | 'deny') {
    if (state() === 'submitting' || isTerminal(state())) return;
    setState('submitting');
    setMessage('');
    const result = await submitDeviceDecision(decision, userCode());
    setState(result.state);
    setMessage(result.message);
  }

  return (
    <DeviceVerificationView
      state={state()}
      userCode={userCode()}
      onUserCodeInput={setUserCode}
      device={device()}
      message={message()}
      onDecide={decision => void decide(decision)}
    />
  );
}

export default function DeviceVerificationRoute() {
  return (
    <>
      <Title>Approve Device - Agent Harbor</Title>
      <PlatformOnly feature="auth" featureLabel="Authentication">
        <DeviceVerificationContent />
      </PlatformOnly>
    </>
  );
}
