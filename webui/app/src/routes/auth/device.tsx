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
 * The view delegates all state-machine + transport logic to the platform
 * device-verification viewmodel; it owns only the Solid signals + markup.
 */

import { createSignal, onMount, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { A, useSearchParams } from '@solidjs/router';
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
    <div class="flex min-h-screen items-center justify-center bg-surface-page px-4">
        <div class="w-full max-w-md">
          {/* Logo */}
          <div class="mb-8 text-center">
            <h1 class="font-mono text-2xl font-bold text-brand-primary">Agent Harbor</h1>
            <p class="mt-2 text-sm text-secondary">Approve a Device</p>
          </div>

          {/* Card */}
          <div class="rounded-lg border border-bdr bg-surface-card p-8">
            {/* Idle / error: show the code + device review + Approve/Deny. */}
            <Show when={state() === 'idle' || state() === 'error' || state() === 'submitting'}>
              <p class="mb-4 text-center text-sm text-secondary">
                A device is requesting access to your account. Confirm the code shown on that device
                matches below, then approve or deny.
              </p>

              {/* User code */}
              <label
                for="user-code"
                class="mb-1 block font-mono text-xs uppercase tracking-wide text-secondary"
              >
                Device code
              </label>
              <input
                id="user-code"
                type="text"
                autocomplete="off"
                spellcheck={false}
                value={userCode()}
                onInput={e => setUserCode(e.currentTarget.value)}
                disabled={state() === 'submitting'}
                class="mb-4 w-full rounded-md border border-bdr bg-surface-page px-3 py-2 text-center font-mono text-lg tracking-[0.3em] text-primary focus:border-brand-primary focus:outline-none"
              />

              {/* Requesting-device consent panel */}
              <Show when={device()}>
                {dev => (
                  <div class="mb-4 rounded-md border border-bdr bg-surface-page px-4 py-3">
                    <p class="font-mono text-xs uppercase tracking-wide text-secondary">
                      Requesting device
                    </p>
                    <p class="mt-1 font-mono text-sm text-primary">{dev().name}</p>
                    <Show when={dev().fingerprint}>
                      <p class="mt-2 font-mono text-xs uppercase tracking-wide text-secondary">
                        Key fingerprint
                      </p>
                      <p class="mt-1 break-all font-mono text-xs text-secondary">
                        {dev().fingerprint}
                      </p>
                    </Show>
                  </div>
                )}
              </Show>

              {/* Error banner (retryable) */}
              <Show when={state() === 'error'}>
                <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                  {message()}
                </div>
              </Show>

              {/* Actions */}
              <div class="flex gap-3">
                <button
                  type="button"
                  onClick={() => decide('deny')}
                  disabled={state() === 'submitting'}
                  class="flex-1 rounded-md border border-bdr bg-surface-page px-4 py-2 font-mono text-sm text-primary hover:border-status-error disabled:opacity-50"
                >
                  Deny
                </button>
                <button
                  type="button"
                  onClick={() => decide('approve')}
                  disabled={state() === 'submitting'}
                  class="flex-1 rounded-md bg-brand-primary px-4 py-2 font-mono text-sm text-white hover:bg-brand-hover disabled:opacity-50"
                >
                  <Show when={state() === 'submitting'} fallback="Approve">
                    Working...
                  </Show>
                </button>
              </div>
            </Show>

            {/* Approved */}
            <Show when={state() === 'approved'}>
              <div class="rounded-md border border-green-800 bg-green-900/20 px-4 py-3 text-center text-sm text-status-success">
                {message()}
              </div>
              <p class="mt-4 text-center">
                <A href="/" class="font-mono text-sm text-brand-primary hover:text-brand-hover">
                  Back to dashboard
                </A>
              </p>
            </Show>

            {/* Denied */}
            <Show when={state() === 'denied'}>
              <div class="rounded-md border border-bdr bg-surface-page px-4 py-3 text-center text-sm text-secondary">
                {message()}
              </div>
              <p class="mt-4 text-center">
                <A href="/" class="font-mono text-sm text-brand-primary hover:text-brand-hover">
                  Back to dashboard
                </A>
              </p>
            </Show>

            {/* Expired / already decided */}
            <Show when={state() === 'expired'}>
              <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-center text-sm text-status-error">
                {message()}
              </div>
              <p class="mt-4 text-center">
                <A href="/" class="font-mono text-sm text-brand-primary hover:text-brand-hover">
                  Back to dashboard
                </A>
              </p>
            </Show>
          </div>
        </div>
    </div>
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
