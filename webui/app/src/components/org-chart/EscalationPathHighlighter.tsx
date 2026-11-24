/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Escalation Path Highlighter (Workspace-Templates M6,
 * `specs/Workspace-Templates.md` "WebUI Surface" item 2).
 *
 * One toggle per request category the workspace has an escalation chain for.
 * Selecting a category highlights its deterministic fallback chain
 * (`OrgContext::escalation_chain`) on the topology graph; this panel states the
 * chain in words, in priority order, and says whether it is the category's own
 * or the `default` fallback.
 */

import { For, Show } from 'solid-js';
import type { WorkspaceOrgChartResponse } from '@agent-harbor/rest-client';

import type { HighlightedChain } from '~/viewmodel/org-chart-vm';

export interface EscalationPathHighlighterProps {
  chart: WorkspaceOrgChartResponse;
  highlighted: HighlightedChain | undefined;
  /** The category currently highlighted. */
  category: string | undefined;
  onToggle: (category: string) => void;
}

export const EscalationPathHighlighter = (props: EscalationPathHighlighterProps) => (
  <section
    aria-labelledby="escalation-heading"
    data-testid="escalation-highlighter"
    class="space-y-2"
  >
    <h2 id="escalation-heading" class="text-lg font-semibold text-heading">
      Escalation paths
    </h2>
    <Show
      when={props.chart.escalationChains.length > 0}
      fallback={
        <p class="text-sm text-secondary" data-testid="no-escalation">
          This workspace declares no escalation chains.
        </p>
      }
    >
      <div class="flex flex-wrap gap-1" role="group" aria-label="Request category">
        <For each={props.chart.escalationChains}>
          {chain => (
            <button
              type="button"
              class="rounded-full border px-3 py-1 font-mono text-xs transition-colors focus-visible:ring-2 focus-visible:ring-brand"
              classList={{
                'border-brand bg-brand/15 text-heading': props.category === chain.category,
                'border-bdr-interactive text-secondary hover:text-heading':
                  props.category !== chain.category,
              }}
              aria-pressed={props.category === chain.category}
              data-testid={`escalation-toggle-${chain.category}`}
              onClick={() => props.onToggle(chain.category)}
            >
              {chain.category}
            </button>
          )}
        </For>
      </div>
      <Show
        when={props.highlighted}
        fallback={
          <p class="text-sm text-secondary">
            Select a request category to highlight who is asked, in order.
          </p>
        }
      >
        {chain => (
          <div
            class="rounded-lg border border-brand-primary/40 bg-brand-primary/5 p-3 text-sm"
            data-testid="escalation-chain"
          >
            <p class="text-heading">
              <span class="font-mono">{chain().category}</span> is asked, in order:{' '}
              <span data-testid="escalation-chain-roles" class="font-mono">
                {chain().roles.join(' → ')}
              </span>
            </p>
            <p class="mt-1 text-secondary">
              People:{' '}
              <span data-testid="escalation-chain-people">
                {chain().people.length > 0
                  ? chain().people.join(' → ')
                  : 'nobody holds these roles'}
              </span>
            </p>
            <p class="mt-1 text-xs text-muted" data-testid="escalation-chain-source">
              {chain().source === 'default'
                ? 'No chain of its own: this category falls back to the default chain.'
                : 'This category has its own chain.'}
            </p>
          </div>
        )}
      </Show>
    </Show>
  </section>
);
