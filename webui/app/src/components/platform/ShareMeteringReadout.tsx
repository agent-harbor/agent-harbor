/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Share Metering Readout (Session-Sharing M11 — commercial-only chrome).
 *
 * A thin **Feature-Slot** shell that renders the hosted platform's concurrent
 * external-viewer / external-driver metering readout alongside the open-source
 * Share control. The open-source Share control (mint / Manage / revoke,
 * viewer / co-driving / moderated runtimes) ships in the core app and works with
 * no platform package; only this metering chrome is commercial.
 *
 * Per the WebUI Feature-Slots pattern, when the `sessionSharingPolicy`
 * capability is absent (open-source / local build) the slot degrades to an
 * {@link UpgradeCTA} rather than rendering a broken or empty panel. The actual
 * metering data comes from the commercial `@agent-harbor/platform` metering
 * backend; this component is only the OSS-side placement shell.
 */

import { Show, type JSX } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

import { PlatformOnly } from './PlatformOnly';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

export interface ShareMeteringReadoutProps {
  /** Current concurrent external viewers, as reported by the hosted meter. */
  viewers?: number;
  /** Current concurrent external drivers, as reported by the hosted meter. */
  drivers?: number;
  /** The tier's concurrent-viewer cap, if any (for the "N / cap" display). */
  viewerCap?: number | null;
}

export function ShareMeteringReadout(props: ShareMeteringReadoutProps): JSX.Element {
  return (
    <PlatformOnly feature="sessionSharingPolicy" featureLabel={format(t`Share metering`)}>
      <div
        class={`rounded-lg border ${SESSION_CARD_SURFACE} p-3`}
        data-testid="share-metering-readout"
      >
        <div class="mb-2 text-[10px] font-semibold uppercase tracking-wider text-muted">
          {format(t`Concurrent external audience`)}
        </div>
        <dl class="flex gap-6">
          <div>
            <dt class="text-[10px] text-muted">{format(t`Viewers`)}</dt>
            <dd class="text-lg font-semibold text-heading" data-testid="share-metering-viewers">
              {props.viewers ?? 0}
              <Show when={props.viewerCap != null}>
                <span class="text-xs text-muted"> / {props.viewerCap}</span>
              </Show>
            </dd>
          </div>
          <div>
            <dt class="text-[10px] text-muted">{format(t`Drivers`)}</dt>
            <dd class="text-lg font-semibold text-heading" data-testid="share-metering-drivers">
              {props.drivers ?? 0}
            </dd>
          </div>
        </dl>
        <p class="mt-2 text-[10px] text-muted">
          {format(
            t`Metered for billing per your plan tier. Read-only sharing within your org is not metered.`,
          )}
        </p>
      </div>
    </PlatformOnly>
  );
}

export default ShareMeteringReadout;
