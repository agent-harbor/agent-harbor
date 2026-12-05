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

import { Match, Switch, type JSX } from 'solid-js';

import {
  browserNotificationApi,
  createNotifyPermission,
  type NotificationPermissionApi,
} from '../../lib/voice/calls/notify-permission';

export interface CallsSettingsProps {
  /** The browser's Notification; tests pass a fake. Absent prop: the browser's. */
  notifications?: NotificationPermissionApi | undefined;
}

export function CallsSettings(props: CallsSettingsProps): JSX.Element {
  const permission = createNotifyPermission(
    'notifications' in props ? props.notifications : browserNotificationApi(),
  );
  return (
    <div class="max-w-2xl space-y-6" data-testid="calls-settings-tab">
      <section class="space-y-2" data-testid="calls-notify">
        <h3 class="text-base font-semibold">
          Notify me of calls when this tab is in the background
        </h3>
        <p class="text-sm text-secondary">
          A call rings in every open tab. With this on, one system notification also appears while
          the tab is in the background, and clicking it brings the tab forward.
        </p>
        <Switch>
          <Match when={permission.state() === 'off'}>
            <button
              type="button"
              class="btn btn-primary"
              onClick={() => void permission.turnOn()}
              data-testid="calls-notify-turn-on"
            >
              Turn on
            </button>
          </Match>
          <Match when={permission.state() === 'on'}>
            <p class="text-sm" data-testid="calls-notify-on">
              On in this browser.
            </p>
          </Match>
          <Match when={permission.state() === 'blocked'}>
            <p class="text-sm text-secondary" data-testid="calls-notify-blocked">
              Notifications are blocked for this site. Allow them in the browser&apos;s site
              settings, then come back here.
            </p>
          </Match>
          <Match when={permission.state() === 'unsupported'}>
            <p class="text-sm text-secondary" data-testid="calls-notify-unsupported">
              This browser cannot show notifications.
            </p>
          </Match>
        </Switch>
      </section>
    </div>
  );
}
