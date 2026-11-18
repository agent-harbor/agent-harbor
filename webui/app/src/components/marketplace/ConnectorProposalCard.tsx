/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A read-only card of a held write-gated connector tool call (Department SaaS
 * Connectors M6, `specs/Department-SaaS-Connectors.md` "WebUI Surface" item
 * 2). It renders a {@link ProposalCard} view-model: the exact API parameters
 * that run on approval, the requesting session, the required authority
 * badge, the role spend envelope (operator decision R: whether each route
 * level's per-request envelope covers the amount), the approval route, the
 * decision and the execution receipt.
 *
 * It offers no decision: the Approve and Reject actions (operator decision
 * Q) are not built yet.
 */

import { For, Show } from 'solid-js';
import type {
  ExecutionTone,
  ProposalCard,
  SpendEnvelopeSummary,
} from '~/viewmodel/connector-proposal-card-vm';

const STATUS_CLASS: Record<ProposalCard['status'], string> = {
  pending: 'bg-amber-400/15 text-amber-400',
  approved: 'bg-emerald-400/15 text-emerald-400',
  rejected: 'bg-red-400/15 text-red-400',
};

const TONE_CLASS: Record<ExecutionTone, string> = {
  idle: 'text-secondary',
  running: 'text-cyan-300',
  done: 'text-emerald-400',
  failed: 'text-red-400',
  unknown: 'text-amber-400',
};

function formatUsd(amount: number): string {
  return new Intl.NumberFormat('en-US', { style: 'currency', currency: 'USD' }).format(amount);
}

/** The role spend envelope: why none applies, or each level's coverage. */
function SpendEnvelopeView(props: { envelope: SpendEnvelopeSummary }) {
  const reason = () =>
    props.envelope.kind === 'not-applicable' ? props.envelope.reason : undefined;
  const levels = () => (props.envelope.kind === 'per-request' ? props.envelope.levels : undefined);
  return (
    <>
      <Show when={reason()}>
        {text => (
          <p class="mt-1 text-xs text-muted" data-testid="proposal-spend-envelope">
            {text()}
          </p>
        )}
      </Show>
      <Show when={levels()}>
        {rows => (
          <ul class="mt-1 space-y-0.5 text-xs" data-testid="proposal-spend-envelope">
            <For
              each={rows()}
              fallback={<li class="text-muted">No role in the route carries an envelope.</li>}
            >
              {row => (
                <li class={row.covers ? 'text-emerald-400' : 'text-amber-400'}>{row.label}</li>
              )}
            </For>
          </ul>
        )}
      </Show>
    </>
  );
}

export function ConnectorProposalCardView(props: { card: ProposalCard }) {
  const card = () => props.card;
  const titleId = () => `proposal-${card().id}-title`;
  return (
    <article
      class="rounded-xl border border-bdr-subtle bg-surface-overlay p-4"
      aria-labelledby={titleId()}
      data-testid={`proposal-card-${card().id}`}
    >
      <header class="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h4 id={titleId()} class="font-mono text-sm font-semibold text-heading">
            {card().tool}
          </h4>
          <p class="mt-0.5 text-xs text-secondary">{card().summary}</p>
          <p class="mt-0.5 font-mono text-[11px] text-muted">
            {card().extension} · {card().department} · {card().id}
          </p>
        </div>
        <div class="flex flex-wrap items-center gap-1.5">
          <span
            class="rounded-full bg-cyan-400/15 px-2 py-0.5 font-mono text-xs text-cyan-300"
            data-testid="proposal-authority"
            title="The authority an approver must hold"
          >
            {card().approvalCategory}
          </span>
          <span
            class={`rounded-full px-2 py-0.5 text-xs ${STATUS_CLASS[card().status]}`}
            data-testid="proposal-status"
          >
            {card().status}
          </span>
        </div>
      </header>

      <dl class="mt-3 grid gap-x-4 gap-y-1 text-xs sm:grid-cols-2">
        <Show when={card().amountUsd !== undefined}>
          <div>
            <dt class="inline text-muted">Amount: </dt>
            <dd class="inline font-mono text-heading" data-testid="proposal-amount">
              {formatUsd(card().amountUsd!)}
            </dd>
          </div>
        </Show>
        <div>
          <dt class="inline text-muted">Requesting session: </dt>
          <dd class="inline font-mono text-heading" data-testid="proposal-session">
            {card().sessionId ?? 'unknown'}
          </dd>
        </div>
        <div>
          <dt class="inline text-muted">Held: </dt>
          <dd class="inline font-mono text-secondary">{card().createdAt}</dd>
        </div>
        <div>
          <dt class="inline text-muted">Artifact: </dt>
          <dd class="inline font-mono text-secondary">{card().artifactPath}</dd>
        </div>
      </dl>

      <section class="mt-3" aria-label="API parameters">
        <h5 class="text-xs font-semibold text-heading">API parameters (run exactly on approval)</h5>
        <table class="mt-1 w-full table-fixed text-left font-mono text-[11px]">
          <thead class="sr-only">
            <tr>
              <th scope="col">Parameter</th>
              <th scope="col">Value</th>
            </tr>
          </thead>
          <tbody data-testid="proposal-arguments">
            <For each={card().arguments}>
              {row => (
                <tr class={row.isAmount ? 'bg-amber-400/10' : ''}>
                  <th scope="row" class="w-2/5 truncate py-0.5 pr-2 font-normal text-secondary">
                    {row.path}
                  </th>
                  <td class="py-0.5 break-all text-heading">{row.value}</td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
        <Show when={card().hiddenArgumentCount > 0}>
          <p class="mt-1 text-[11px] text-amber-400">
            {card().hiddenArgumentCount} more parameter(s) not shown; the artifact holds the full
            call.
          </p>
        </Show>
        <Show when={card().supportingDocuments.length > 0}>
          <p class="mt-1 text-[11px] text-muted">
            Cites:{' '}
            <span class="font-mono text-secondary">{card().supportingDocuments.join(', ')}</span>
          </p>
        </Show>
      </section>

      <section class="mt-3" aria-label="Role spend envelope">
        <h5 class="text-xs font-semibold text-heading">Role spend envelope</h5>
        <SpendEnvelopeView envelope={card().spendEnvelope} />
      </section>

      <section class="mt-3" aria-label="Approval route">
        <h5 class="text-xs font-semibold text-heading">
          Approval route{' '}
          <span class="font-mono font-normal text-muted">({card().routeOutcome})</span>
        </h5>
        <ol class="mt-1 space-y-0.5 text-xs" data-testid="proposal-route">
          <For
            each={card().routeLevels}
            fallback={<li class="text-muted">No escalation level is recorded.</li>}
          >
            {(level, index) => (
              <li class="text-secondary">
                <span class="font-mono text-heading">
                  {index() + 1}. {level.role}
                </span>
                {': '}
                {level.people.length > 0 ? level.people.join(', ') : 'nobody holds this role'}
                <Show when={level.covering.length > 0}>
                  <span class="text-muted"> · covers the amount: {level.covering.join(', ')}</span>
                </Show>
                <Show when={level.notified}>
                  <span class="ml-1 rounded bg-cyan-400/15 px-1 text-[10px] text-cyan-300">
                    notified
                  </span>
                </Show>
              </li>
            )}
          </For>
        </ol>
        <Show when={card().escalations.length > 0}>
          <ul
            class="mt-1 space-y-0.5 text-[11px] text-amber-400"
            data-testid="proposal-escalations"
          >
            <For each={card().escalations}>
              {escalation => (
                <li>
                  {escalation.from} was over their envelope at {escalation.at}; escalated to{' '}
                  {escalation.to ?? 'no level that covers the amount'}
                </li>
              )}
            </For>
          </ul>
        </Show>
      </section>

      <Show when={card().decision}>
        {decision => (
          <p class="mt-3 text-xs text-secondary" data-testid="proposal-decision">
            Decided by <span class="font-mono text-heading">{decision().by}</span> at{' '}
            <span class="font-mono">{decision().at}</span>
            <Show when={decision().note}>{note => <span>: “{note()}”</span>}</Show>
          </p>
        )}
      </Show>

      <section class="mt-3" aria-label="Execution">
        <p class="text-xs" data-testid="proposal-execution">
          <span class="text-muted">Execution: </span>
          <span class={`font-mono ${TONE_CLASS[card().execution.tone]}`}>
            {card().execution.state}
          </span>
          <Show when={card().execution.retryable !== undefined}>
            <span class="text-muted">
              {card().execution.retryable ? ' · nothing was sent' : ' · not retryable'}
            </span>
          </Show>
          <Show when={card().execution.reason}>
            {reason => <span class="text-amber-400"> · {reason()}</span>}
          </Show>
        </p>
        <Show when={card().execution.receipt}>
          {receipt => (
            <div class="mt-1 rounded bg-surface-hover p-2" data-testid="proposal-receipt">
              <p class="font-mono text-[11px] text-secondary">
                {receipt().outcome}
                <Show when={receipt().httpStatus !== undefined}>
                  {' '}
                  · HTTP {receipt().httpStatus}
                </Show>
                {' · '}
                {receipt().attempts} attempt(s) · key {receipt().idempotencyKey} · {receipt().at}
              </p>
              <pre class="mt-1 max-h-40 overflow-auto font-mono text-[11px] text-heading">
                {receipt().response}
              </pre>
            </div>
          )}
        </Show>
      </section>
    </article>
  );
}
