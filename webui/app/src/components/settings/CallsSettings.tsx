/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Calls (specs/WebUI-PRD.md WCALL-AREQ8; settings.md SET-50). It
 * holds, for now, "Notify me of calls when this tab is in the background"
 * (WCALL-AREQ3): system notifications are asked for only here, by its Turn on
 * button, and once granted a ring while the page is hidden raises one
 * (lib/voice/calls/ring-alert.ts). The tab's other WCALL-AREQ8 rows follow
 * as their features land.
 */

import { Match, Show, Switch, createSignal, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { apiClient } from '../../lib/api.js';
import {
  createBrowserDeviceNameService,
  createBrowserLargeScreenService,
} from '../../lib/voice/calls/api-services';
import type { LargeScreenService } from '../../lib/voice/calls/large-screen-mode';
import type { DeviceNameService } from '../../lib/voice/calls/device-name';

import {
  browserNotificationApi,
  createNotifyPermission,
  type NotificationPermissionApi,
} from '../../lib/voice/calls/notify-permission';

export interface CallsSettingsProps {
  /** The browser's Notification; tests pass a fake. Absent prop: the browser's. */
  notifications?: NotificationPermissionApi | undefined;
  /** "This device's name"; tests pass a fake. Absent: this browser's. */
  deviceName?: DeviceNameService | undefined;
  /** Large-screen mode on this device; tests pass a fake. Absent: this browser's. */
  largeScreen?: LargeScreenService | undefined;
}

export function CallsSettings(props: CallsSettingsProps): JSX.Element {
  const permission = createNotifyPermission(
    'notifications' in props ? props.notifications : browserNotificationApi(),
  );
  const deviceName = props.deviceName ?? createBrowserDeviceNameService(apiClient);
  const largeScreen = props.largeScreen ?? createBrowserLargeScreenService(apiClient);
  const [name, setName] = createSignal(deviceName.current());
  const [saved, setSaved] = createSignal<'idle' | 'saving' | 'saved' | 'failed'>('idle');
  const saveName = async () => {
    setSaved('saving');
    try {
      await deviceName.save(name());
      setName(deviceName.current());
      setSaved('saved');
    } catch {
      setSaved('failed');
    }
  };
  return (
    <div class="max-w-2xl space-y-6" data-testid="calls-settings-tab">
      <section class="space-y-2" data-testid="calls-notify">
        <h3 class="text-base font-semibold">
          {format(t`Notify me of calls when this tab is in the background`)}
        </h3>
        <p class="text-sm text-secondary">
          {format(
            t`A call rings in every open tab. With this on, one system notification also appears while the tab is in the background, and clicking it brings the tab forward.`,
          )}
        </p>
        <Switch>
          <Match when={permission.state() === 'off'}>
            <button
              type="button"
              class="btn btn-primary"
              onClick={() => void permission.turnOn()}
              data-testid="calls-notify-turn-on"
            >
              {format(t`Turn on`)}
            </button>
          </Match>
          <Match when={permission.state() === 'on'}>
            <p class="text-sm" data-testid="calls-notify-on">
              {format(t`On in this browser.`)}
            </p>
          </Match>
          <Match when={permission.state() === 'blocked'}>
            <p class="text-sm text-secondary" data-testid="calls-notify-blocked">
              {format(
                t`Notifications are blocked for this site. Allow them in the browser's site settings, then come back here.`,
              )}
            </p>
          </Match>
          <Match when={permission.state() === 'unsupported'}>
            <p class="text-sm text-secondary" data-testid="calls-notify-unsupported">
              {format(t`This browser cannot show notifications.`)}
            </p>
          </Match>
        </Switch>
      </section>
      <section class="space-y-2" data-testid="calls-large-screen">
        <h3 class="text-base font-semibold">{format(t`Large-screen mode`)}</h3>
        <p class="text-sm text-secondary">
          {format(
            t`Calls on this device are shown alone and in large type, for a TV or a monitor seen from across a room.`,
          )}
        </p>
        <label class="flex items-center gap-2 text-sm">
          <input
            type="checkbox"
            checked={largeScreen.enabled()}
            onChange={event => void largeScreen.set(event.currentTarget.checked)}
            data-testid="calls-large-screen-toggle"
          />
          {format(t`On this device`)}
        </label>
      </section>
      <section class="space-y-2" data-testid="calls-device-name">
        <h3 class="text-base font-semibold">{format(t`This device's name`)}</h3>
        <p class="text-sm text-secondary">
          {(() => {
            const defaultName = deviceName.defaultName;
            return format(
              t({
                comment:
                  '"Answered on" quotes the call banner other devices show; defaultName is the generated browser and system name, e.g. "Firefox on Linux".',
              })`Other tabs and devices say "Answered on" this name when a call is answered here. By default it is the browser and the system (${defaultName}).`,
            );
          })()}
        </p>
        <div class="flex flex-wrap items-center gap-2">
          <input
            class="input w-72"
            aria-label={format(t`This device's name`)}
            maxLength={80}
            value={name()}
            onInput={event => {
              setName(event.currentTarget.value);
              setSaved('idle');
            }}
            data-testid="calls-device-name-input"
          />
          <button
            type="button"
            class="btn btn-secondary"
            disabled={saved() === 'saving'}
            onClick={() => void saveName()}
            data-testid="calls-device-name-save"
          >
            {format(t({ ctx: 'verb' })`Save`)}
          </button>
          <Show when={saved() === 'saved'}>
            <span
              class="text-sm text-secondary"
              role="status"
              data-testid="calls-device-name-saved"
            >
              {format(t`Saved.`)}
            </span>
          </Show>
          <Show when={saved() === 'failed'}>
            <span class="text-sm text-status-error" role="alert">
              {format(t`Saved in this browser; the hub did not take it yet.`)}
            </span>
          </Show>
        </div>
      </section>
    </div>
  );
}
