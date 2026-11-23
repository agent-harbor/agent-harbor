/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The list's sticky footer (specs/LLM-Traffic-Visualizer.md LTV-AREQ2): the
 * totals of the visible rows, so a filter is also an aggregation.
 */

import type { JSX } from 'solid-js';

import type { TrafficTotals } from '~/viewmodel/llm-traffic-table';

export function TrafficFooter(props: { totals: TrafficTotals; line: string }): JSX.Element {
  return (
    <div
      class="flex h-6 flex-none items-center truncate border-t border-bdr-subtle px-2 font-mono text-[11px] text-muted"
      data-testid="llm-traffic-footer"
      data-shown={props.totals.shown}
      title="Totals of the visible exchanges; cost and cache share are computed"
    >
      {props.line}
    </div>
  );
}
