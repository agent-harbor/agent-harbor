/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The install banner (specs/Phone-PWA.md § Installing): at the bottom of the
 * app's pages on a phone's browser, it offers Chrome's install prompt on
 * Android and the Share → Add to Home Screen guide on iOS. What it offers, and
 * when nothing is offered, is decided by the install offer
 * (`lib/pwa/install-offer.ts`); this component only draws it.
 */

import { Match, Switch, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import { appInstallOffer, type InstallOffer } from '../../lib/pwa/install-offer';

export interface InstallAppBannerProps {
  /** The offer to draw; the app's own by default (stories pass a stand-in). */
  offer?: InstallOffer;
}

export function InstallAppBanner(props: InstallAppBannerProps): JSX.Element {
  const offer = props.offer ?? appInstallOffer();
  const frame = (body: JSX.Element) => (
    <div
      role="region"
      aria-label={format(t`Install the app`)}
      data-testid="install-app-banner"
      data-offer={offer.current()}
      // Above the page, clear of the phone's home indicator.
      class="fixed inset-x-3 z-50 flex items-center gap-3 rounded-lg border bg-surface-popup p-3 text-sm shadow-lg"
      style={{ bottom: 'calc(0.75rem + env(safe-area-inset-bottom))' }}
    >
      <div class="flex-1">{body}</div>
      <button
        type="button"
        class="btn btn-sm btn-secondary"
        data-testid="install-app-not-now"
        onClick={() => offer.dismiss()}
      >
        {format(t`Not now`)}
      </button>
    </div>
  );
  return (
    <Switch>
      <Match when={offer.current() === 'prompt'}>
        {frame(
          <div class="flex items-center gap-3">
            <span class="flex-1">{format(t`Install Agent Harbor on this phone.`)}</span>
            <button
              type="button"
              class="btn btn-sm btn-primary"
              data-testid="install-app-install"
              onClick={() => void offer.install()}
            >
              {format(t({ ctx: 'verb' })`Install`)}
            </button>
          </div>,
        )}
      </Match>
      <Match when={offer.current() === 'ios-guide'}>
        {frame(
          <span data-testid="install-app-ios-guide">
            {/* One sentence; Share and Add to Home Screen are iOS's own labels. */}
            {format(
              t({
                comment:
                  'Share and Add to Home Screen are the labels of Safari’s share sheet on iOS; use the labels iOS shows in your language',
              })`To install Agent Harbor, tap Share, then Add to Home Screen.`,
            )}
          </span>,
        )}
      </Match>
    </Switch>
  );
}
