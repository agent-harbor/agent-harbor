/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Notifications → "This device" (specs/Phone-PWA.md § Push):
 * turn notifications on or off for this browser under an editable label, and
 * the user's devices, each removable, with a test notification. Drawn from
 * `createThisDeviceVM` (`lib/push/push-devices.ts`).
 */

import { For, Match, Show, Switch, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { ThisDeviceVM } from '../../lib/push/push-devices';

export function ThisDeviceNotifications(props: { vm: ThisDeviceVM }): JSX.Element {
  const vm = props.vm;
  return (
    <section class="max-w-2xl space-y-4" data-testid="this-device-notifications">
      <h3 class="text-base font-semibold">{format(t`This device`)}</h3>
      <Switch>
        <Match when={vm.state() === 'loading'}>
          <p class="text-sm text-secondary">{format(t`Checking this device…`)}</p>
        </Match>
        <Match when={vm.state() === 'unsupported'}>
          <p class="text-sm text-secondary" data-testid="push-unsupported">
            {format(
              t`This browser cannot receive notifications. On an iPhone, add Agent Harbor to the Home Screen and open it from there.`,
            )}
          </p>
        </Match>
        <Match when={vm.state() === 'not-configured'}>
          <p class="text-sm text-secondary" data-testid="push-not-configured">
            {format(t`Notifications are not set up on this hub (it has no Web Push key).`)}
          </p>
        </Match>
        <Match when={vm.state() === 'blocked'}>
          <p class="text-sm text-secondary" data-testid="push-blocked">
            {format(
              t`Notifications are blocked for this site. Allow them in the browser's site settings, then come back here.`,
            )}
          </p>
        </Match>
        <Match when={vm.state() === 'off' || vm.state() === 'on'}>
          <div class="flex flex-wrap items-end gap-3">
            <label class="flex flex-col gap-1 text-sm">
              <span>{format(t`Device name`)}</span>
              <input
                class="input"
                data-testid="push-device-label"
                value={vm.label()}
                maxLength={64}
                disabled={vm.state() === 'on' || vm.busy()}
                onInput={event => vm.setLabel(event.currentTarget.value)}
              />
            </label>
            <Show
              when={vm.state() === 'on'}
              fallback={
                <button
                  type="button"
                  class="btn btn-primary"
                  data-testid="push-turn-on"
                  disabled={vm.busy()}
                  onClick={() => void vm.turnOn()}
                >
                  {format(t`Turn on notifications`)}
                </button>
              }
            >
              <button
                type="button"
                class="btn btn-secondary"
                data-testid="push-turn-off"
                disabled={vm.busy()}
                onClick={() => void vm.turnOff()}
              >
                {format(t`Turn off`)}
              </button>
            </Show>
          </div>
        </Match>
      </Switch>
      <Show when={vm.message()}>
        {message => (
          <p class="text-sm" role="status" data-testid="push-message">
            {message()}
          </p>
        )}
      </Show>
      <Show when={vm.devices().length > 0}>
        <div>
          <h4 class="mb-2 text-sm font-semibold">{format(t`Your devices`)}</h4>
          <ul class="divide-y divide-bdr rounded border" data-testid="push-devices">
            <For each={vm.devices()}>
              {device => (
                <li class="flex items-center gap-3 p-3 text-sm" data-testid="push-device">
                  <span class="flex-1">
                    {device.device_label || device.platform}
                    <span class="ms-2 text-secondary" dir="ltr">
                      {device.platform}
                    </span>
                  </span>
                  <button
                    type="button"
                    class="btn btn-sm btn-secondary"
                    data-testid="push-device-test"
                    disabled={vm.busy()}
                    onClick={() => void vm.sendTest(device.id)}
                  >
                    {format(t`Send a test notification`)}
                  </button>
                  <button
                    type="button"
                    class="btn btn-sm btn-secondary"
                    data-testid="push-device-remove"
                    disabled={vm.busy()}
                    onClick={() => void vm.removeDevice(device.id)}
                  >
                    {format(t`Remove`)}
                  </button>
                </li>
              )}
            </For>
          </ul>
        </div>
      </Show>
    </section>
  );
}
