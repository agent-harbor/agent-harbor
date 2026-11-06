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
 * `reduceEvent` and pushes the next `renderWeb` frame, standing
 * in for the worker round-trip.
 *
 * `span: 'row'` stretches the runtime's box over the whole grid row
 * (`grid-column: 1 / -1`), as the host would if a panel could ask for a
 * full-width placement. A panel cannot today (its manifest has `minSize`
 * only; the PMON-M0 open decision on the panel's width), so the stories use it
 * to show the table as the operator chose it; `cell` shows today's placement.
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
  /** `row`: the box spans the grid row (a placement the host does not offer yet). */
  span?: 'cell' | 'row';
}

/**
 * The plugin-panel grid with the promotion panel's box in it, fed by the
 * runtime; without the page padding, so it can sit inside another screen.
 */
export function PromotionPanelGrid(props: PromotionPanelBoxProps) {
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
    if (props.span === 'row') {
      runtime.boxFor(PROMOTIONS_CONTRIBUTION).style.gridColumn = '1 / -1';
    }
    push();
  });

  return (
    <PluginPanelGrid
      ref={el => {
        grid = el;
      }}
    />
  );
}

export function PromotionPanelBox(props: PromotionPanelBoxProps) {
  return (
    // The Analytics screen's plugin section: page surface, LivePluginPanels' padding.
    <div class="min-h-screen bg-surface-page px-6 py-6 text-primary">
      <PromotionPanelGrid {...props} />
    </div>
  );
}
