/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The device-approval page's ViewModel (RFC 8628): the user code (from the
 * verification link, or typed), the requesting device the link names, and
 * the approve / deny decision, which ends in a terminal state.
 */

import { createSignal } from 'solid-js';
import {
  initialModel,
  isTerminal,
  normalizeUserCode,
  type DeviceVerificationState,
  type RequestingDevice,
} from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

import type { AuthPageServices } from './services';

/** What the verification link carries: `?user_code=`, `?device_name=`, `?fingerprint=`. */
export interface DeviceLinkParams {
  userCode?: string | undefined;
  deviceName?: string | undefined;
  fingerprint?: string | undefined;
}

export interface DeviceVerificationPageVM {
  state: () => DeviceVerificationState;
  userCode: () => string;
  setUserCode: (code: string) => void;
  device: () => RequestingDevice | null;
  message: () => string;
  /** Takes the link's parameters (the page calls it once, on mount). */
  start: () => void;
  decide: (decision: 'approve' | 'deny') => Promise<void>;
}

export function createDeviceVerificationPageVM(
  services: AuthPageServices,
  link: () => DeviceLinkParams = () => ({}),
): DeviceVerificationPageVM {
  const seed = initialModel();
  const [state, setState] = createSignal<DeviceVerificationState>(seed.state);
  const [userCode, setUserCode] = createSignal(seed.userCode);
  const [message, setMessage] = createSignal(seed.message);
  // Device metadata is supplied by the verification link; the page works without it.
  const [device, setDevice] = createSignal<RequestingDevice | null>(null);
  return {
    state,
    userCode,
    setUserCode,
    device,
    message,
    start: () => {
      const params = link();
      if (params.userCode) setUserCode(normalizeUserCode(params.userCode));
      if (params.deviceName)
        setDevice({ name: params.deviceName, fingerprint: params.fingerprint ?? '' });
    },
    decide: async decision => {
      if (state() === 'submitting' || isTerminal(state())) return;
      setState('submitting');
      setMessage('');
      const result = await services.decideDevice(decision, userCode());
      setState(result.state);
      setMessage(result.message);
    },
  };
}
