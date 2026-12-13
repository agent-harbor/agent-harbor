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
import { format, t } from '@agent-harbor/webui-shared/l10n';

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
      {format(t`Escalation paths`)}
    </h2>
    <Show
      when={props.chart.escalationChains.length > 0}
      fallback={
        <p class="text-sm text-secondary" data-testid="no-escalation">
          {format(t`This workspace declares no escalation chains.`)}
        </p>
      }
    >
      <div class="flex flex-wrap gap-1" role="group" aria-label={format(t`Request category`)}>
        <For each={props.chart.escalationChains}>
          {chain => (
            <button
              type="button"
              class="rounded-full border px-3 py-1 font-mono text-xs transition-colors focus-ring"
              classList={{
                'border-brand bg-brand/15 text-heading': props.category === chain.category,
                'border-bdr-interactive text-secondary hover:text-heading':
                  props.category !== chain.category,
              }}
              aria-pressed={props.category === chain.category}
              dir="ltr"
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
            {format(t`Select a request category to highlight who is asked, in order.`)}
          </p>
        }
      >
        {chain => (
          <div
            class="rounded-lg border border-brand-primary/40 bg-brand-primary/5 p-3 text-sm"
            data-testid="escalation-chain"
          >
            <p class="text-heading">
              {(() => {
                const category = chain().category;
                return format(
                  t({
                    comment:
                      'Followed by the roles asked, joined by arrows. category is a request category identifier such as "secrets".',
                  })`${category} is asked, in order:`,
                );
              })()}{' '}
              <span data-testid="escalation-chain-roles" class="font-mono" dir="ltr">
                {chain().roles.join(' → ')}
              </span>
            </p>
            <p class="mt-1 text-secondary">
              {format(
                t({
                  comment: 'Followed by the people holding the escalation roles, in order.',
                })`People:`,
              )}{' '}
              <span data-testid="escalation-chain-people">
                {chain().people.length > 0 ? (
                  <span dir="ltr">{chain().people.join(' → ')}</span>
                ) : (
                  format(t`nobody holds these roles`)
                )}
              </span>
            </p>
            <p class="mt-1 text-xs text-muted" data-testid="escalation-chain-source">
              {chain().source === 'default'
                ? format(t`No chain of its own: this category falls back to the default chain.`)
                : format(t`This category has its own chain.`)}
            </p>
          </div>
        )}
      </Show>
    </Show>
  </section>
);
