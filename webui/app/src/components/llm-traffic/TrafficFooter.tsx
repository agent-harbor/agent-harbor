/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The list's sticky footer (specs/LLM-Traffic-Visualizer.md LTV-AREQ2): the
 * totals of the visible rows, so a filter is also an aggregation, with the
 * prompt's cached share drawn and what the provider's cache saved (LTV-AREQ10).
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '@agent-harbor/webui-shared/l10n';

import type { TrafficTotals } from '~/viewmodel/llm-traffic-table';
import { CacheBar } from './CacheBar';

export function TrafficFooter(props: { totals: TrafficTotals; line: string }): JSX.Element {
  return (
    <div
      class="flex h-7 flex-none items-center gap-2 border-t border-bdr-subtle px-2 font-mono text-xs tabular-nums text-secondary"
      data-shown={props.totals.shown}
      title={format(
        t`Totals of the visible exchanges; cost, cache share and savings are computed (savings: the same calls priced without the prompt cache)`,
      )}
    >
      <Show when={props.totals.prompt > 0 && props.totals.cached + props.totals.written > 0}>
        <CacheBar
          split={{
            total: props.totals.prompt,
            read: { tokens: props.totals.cached, usd: undefined },
            write: { tokens: props.totals.written, usd: undefined },
            uncached: {
              tokens: Math.max(0, props.totals.prompt - props.totals.cached - props.totals.written),
              usd: undefined,
            },
          }}
          width={36}
        />
      </Show>
      <span class="truncate" data-testid="llm-traffic-footer">
        {props.line}
      </span>
    </div>
  );
}
