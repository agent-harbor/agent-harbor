/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The cloud-fit monitor's TUI panel: the plugin's own `renderTui` ANSI frame,
 * written into an `@xterm/xterm` terminal exactly the size of the box the TUI
 * gives the panel in its Analytics band (6 rows of content by the band's
 * width), as the promotion monitor's band story does.
 */

import { renderTui } from '../../../../../js-libs/plugin-host/plugins/cloud-fit-monitor/render-tui.mjs';
import type { PanelState } from './fixtures';
import { AnsiScreen } from '../tui/AnsiScreen';

export interface CloudFitTuiBandProps {
  state: PanelState;
  cols: number;
  rows: number;
  caption: string;
}

export function CloudFitTuiBand(props: CloudFitTuiBandProps) {
  return (
    <div class="min-h-screen bg-surface-page p-6 text-primary">
      <p class="mb-2 text-xs text-muted" data-testid="tui-band-caption">
        {props.caption}
      </p>
      <div
        class="inline-block rounded border border-bdr bg-surface-inset p-1"
        data-testid="tui-band"
        data-cols={props.cols}
        data-rows={props.rows}
      >
        <AnsiScreen
          ansi={renderTui(props.state, { cols: props.cols, rows: props.rows })}
          cols={props.cols}
          rows={props.rows}
          testId="tui-band-screen"
        />
      </div>
    </div>
  );
}
