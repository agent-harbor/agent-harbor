/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The promotion-monitor TUI panel: the plugin's own `renderTui` ANSI frame,
 * written into an `@xterm/xterm` terminal exactly the size of the box the TUI
 * gives the panel in its Analytics band (`crates/ah-tui/src/view/
 * analytics_view.rs`: 7 rows, the first the container's tab strip, so 6 rows
 * of content by the band's width).
 *
 * The terminal (AnsiScreen) takes its background, foreground and font from
 * the WebUI's design tokens, so it follows the theme; the 16 ANSI colours the
 * frame uses stay xterm's standard palette, as in a real terminal.
 */

import { renderTui } from '../../../../../js-libs/plugin-host/plugins/promotion-monitor/render-tui.mjs';
import type { PanelState } from './fixtures';
import { AnsiScreen } from '../tui/AnsiScreen';

export interface PromotionTuiBandProps {
  state: PanelState;
  /** The box width in cells. */
  cols: number;
  /** The box height in cells. */
  rows: number;
  /** What the size stands for, shown above the terminal. */
  caption: string;
}

export function PromotionTuiBand(props: PromotionTuiBandProps) {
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
