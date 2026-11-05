/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The promotion-monitor web panel as the Analytics screen shows it: the
 * plugin's own `renderWeb` frame, applied by the WebUI's mini-LiveView client
 * runtime into the panel grid `LivePluginPanels` lays plugin boxes out in.
 * Nothing of the panel is drawn here; this component only feeds the frame the
 * worker would push over SSE.
 *
 * A phase chip click goes, as in production, from the runtime's delegated
 * `data-ah-action` handler to `send`; here `send` applies the plugin's own
 * `reduceEvent` and pushes the next `renderWeb` frame, standing in for the
 * worker round-trip.
 */

import { onMount } from 'solid-js';
import { createRuntime, type RuntimeEvent } from '@agent-harbor/plugin-host/client-runtime';
import { PluginPanelGrid } from '~/components/plugins/LivePluginPanels';
import { reduceEvent } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/panel-state.mjs';
import { renderWeb } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/render-web.mjs';
import type { PanelState } from './fixtures';

/** The contribution id the plugin host gives the panel (`<plugin>:<panel>`). */
export const PROMOTIONS_CONTRIBUTION = 'promotion-monitor:promotions';

export interface PromotionPanelBoxProps {
  /** The panel state the frame is rendered from. */
  state: PanelState;
}

export function PromotionPanelBox(props: PromotionPanelBoxProps) {
  let grid!: HTMLDivElement;

  onMount(() => {
    let state = props.state;
    const push = (): void =>
      runtime.applyWebFrame({
        contributionId: PROMOTIONS_CONTRIBUTION,
        html: renderWeb(state),
        morph: 'outer',
      });
    const send = (event: RuntimeEvent): void => {
      const next = reduceEvent(state, event);
      if (next) {
        state = next;
        push();
      }
    };
    const runtime = createRuntime({ document, root: grid, send });
    push();
  });

  return (
    // The Analytics screen's plugin section: page surface, LivePluginPanels' padding.
    <div class="min-h-screen bg-surface-page px-6 py-6 text-primary">
      <PluginPanelGrid
        ref={el => {
          grid = el;
        }}
      />
    </div>
  );
}
