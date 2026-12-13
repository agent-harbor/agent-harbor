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
 * The page is `DeviceVerificationPageView` over
 * `createDeviceVerificationPageVM` (which delegates the state machine and the
 * transport to the platform device-verification viewmodel and draws the
 * shared `DeviceVerificationView`); this route supplies the services and the
 * link's parameters.
 */

import { Title } from '@solidjs/meta';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { useSearchParams } from '@solidjs/router';

import { DeviceVerificationPageView } from '../../pages/auth/DeviceVerificationPageView';
import { createDeviceVerificationPageVM } from '../../pages/auth/device-verification-page-vm';
import { useAuthPageServices } from '../../pages/auth/services-context';

const param = (value: unknown) =>
  typeof value === 'string' && value.length > 0 ? value : undefined;

export default function DeviceVerificationRoute() {
  const [searchParams] = useSearchParams();
  const vm = createDeviceVerificationPageVM(useAuthPageServices(), () => ({
    userCode: param(searchParams['user_code']),
    deviceName: param(searchParams['device_name']),
    fingerprint: param(searchParams['fingerprint']),
  }));
  return (
    <>
      <Title>{format(t`Approve Device - Agent Harbor`)}</Title>
      <DeviceVerificationPageView vm={vm} />
    </>
  );
}
