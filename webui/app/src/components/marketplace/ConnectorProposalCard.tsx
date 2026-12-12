/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The card of a held write-gated connector tool call (Department SaaS
 * Connectors M6, `specs/Department-SaaS-Connectors.md` "WebUI Surface" item
 * 2). It renders a {@link ProposalCard} view-model: the exact API parameters
 * that run on approval, the requesting session, the required authority
 * badge, the role spend envelope (operator decision R: whether each route
 * level's per-request envelope covers the amount), the approval route, the
 * decision and the execution receipt.
 *
 * A pending card offers **Approve & Execute** (confirmed first, with an
 * optional note) and **Reject with Feedback** (the feedback is required),
 * operator decision Q. The decision logic is the view-model's
 * ({@link decideProposal}); after an answer the card shows the proposal the
 * server returned, and a refusal is shown beside the actions.
 */

import { createSignal, For, Show } from 'solid-js';
import { format, t, tn, type Msg } from '@agent-harbor/webui-shared/l10n';
import {
  approveConfirmation,
  decideProposal,
  feedbackError,
  type DecideConnectorProposals,
  type ExecutionTone,
  type ProposalCard,
  type ProposalDecisionRequest,
  type SpendEnvelopeSummary,
} from '~/viewmodel/connector-proposal-card-vm';

const STATUS_CLASS: Record<ProposalCard['status'], string> = {
  pending: 'bg-status-waiting-bg text-status-waiting-text',
  approved: 'bg-status-success-bg text-status-success-text',
  rejected: 'bg-status-error-bg text-status-error-text',
};

/** A proposal's decision state in words: the status chip and the queue's filter. */
export const PROPOSAL_STATUS_LABEL: Record<ProposalCard['status'], Msg> = {
  pending: t({ comment: "A held connector call's decision state." })`pending`,
  approved: t({ comment: "A held connector call's decision state." })`approved`,
  rejected: t({ comment: "A held connector call's decision state." })`rejected`,
};

const TONE_CLASS: Record<ExecutionTone, string> = {
  idle: 'text-secondary',
  running: 'text-brand',
  done: 'text-status-success-text',
  failed: 'text-status-error-text',
  unknown: 'text-status-waiting-text',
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
              fallback={
                <li class="text-muted">{format(t`No role in the route carries an envelope.`)}</li>
              }
            >
              {row => (
                <li class={row.covers ? 'text-status-success-text' : 'text-status-waiting-text'}>
                  {row.label}
                </li>
              )}
            </For>
          </ul>
        )}
      </Show>
    </>
  );
}

/** One escalation of the route: who was over their envelope, when, and the level it went to. */
function escalationLine(escalation: ProposalCard['escalations'][number]): string {
  const from = escalation.from;
  const at = escalation.at;
  const to = escalation.to;
  return to === undefined
    ? format(
        t`${from} was over their envelope at ${at}; escalated to no level that covers the amount`,
      )
    : format(
        t({
          comment: 'The last placeholder is the role the approval escalated to.',
        })`${from} was over their envelope at ${at}; escalated to ${to}`,
      );
}

/** Who decided the proposal, how they proved it, when, and their note. */
function decisionLine(decision: NonNullable<ProposalCard['decision']>): string {
  const by = decision.by;
  const at = decision.at;
  const credential = decision.credential;
  const decided =
    credential === undefined
      ? format(t`Decided by ${by} at ${at}`)
      : format(
          t({
            comment: 'The credential is how the owner proved it, e.g. "the desktop app".',
          })`Decided by ${by} with ${credential} at ${at}`,
        );
  const note = decision.note;
  if (!note) return decided;
  return format(
    t({
      comment: 'A decision line ("Decided by …") followed by the approver\'s note, quoted.',
    })`${decided}: “${note}”`,
  );
}

/** The execution receipt's line: the outcome, the HTTP status, the attempts, the key and the time. */
function receiptLine(receipt: NonNullable<ProposalCard['execution']['receipt']>): string {
  const count = receipt.attempts;
  const key = receipt.idempotencyKey;
  const httpStatus = receipt.httpStatus;
  const parts = [receipt.outcome];
  if (httpStatus !== undefined) {
    parts.push(
      format(t({ comment: 'The HTTP status code the connector answered.' })`HTTP ${httpStatus}`),
    );
  }
  parts.push(format(tn('{$count} attempt', '{$count} attempts', { count })));
  parts.push(format(t({ comment: "The call's idempotency key." })`key ${key}`));
  parts.push(receipt.at);
  return parts.join(' · ');
}

/** Which form of the decision actions is open. */
type DecisionStep = 'choose' | 'confirm-approve' | 'reject-feedback';

/**
 * Approve & Execute and Reject with Feedback for a pending card. `onDecided`
 * receives the card the server answered; `onSettled` is told whether the
 * queue should be loaded again.
 */
function DecisionActions(props: {
  card: ProposalCard;
  decide: DecideConnectorProposals;
  onDecided: (card: ProposalCard) => void;
  onSettled?: ((reload: boolean) => void) | undefined;
}) {
  const [step, setStep] = createSignal<DecisionStep>('choose');
  const [note, setNote] = createSignal('');
  const [feedback, setFeedback] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [refusal, setRefusal] = createSignal<string | undefined>();
  const id = () => props.card.id;

  const submit = async (request: ProposalDecisionRequest) => {
    setBusy(true);
    setRefusal(undefined);
    const outcome = await decideProposal(props.decide, id(), request);
    setBusy(false);
    if (outcome.kind === 'decided') {
      props.onDecided(outcome.card);
      props.onSettled?.(true);
      return;
    }
    setRefusal(outcome.message);
    if (outcome.reload) props.onSettled?.(true);
  };

  const cancel = () => {
    setStep('choose');
    setRefusal(undefined);
  };

  return (
    <section
      class="mt-3 space-y-2"
      aria-label={format(
        t({
          ctx: 'noun',
          comment: 'The section holding the approve and reject actions.',
        })`Decision`,
      )}
      data-testid="proposal-actions"
    >
      <Show when={step() === 'choose'}>
        <div class="flex flex-wrap gap-2">
          <button
            type="button"
            class="btn btn-primary btn-sm"
            disabled={busy()}
            onClick={() => {
              setRefusal(undefined);
              setStep('confirm-approve');
            }}
          >
            {format(t`Approve & Execute`)}
          </button>
          <button
            type="button"
            class="btn btn-danger btn-sm"
            disabled={busy()}
            onClick={() => {
              setRefusal(undefined);
              setStep('reject-feedback');
            }}
          >
            {format(t`Reject with Feedback`)}
          </button>
        </div>
      </Show>

      <Show when={step() === 'confirm-approve'}>
        <form
          class="space-y-1.5 rounded border border-status-success/30 p-2"
          data-testid="proposal-approve-confirm"
          onSubmit={event => {
            event.preventDefault();
            void submit({ verdict: 'approve', note: note() });
          }}
        >
          <p class="text-xs text-heading">{approveConfirmation(props.card)}</p>
          <label class="block text-[11px] text-secondary">
            {format(t`Note (optional)`)}
            <input
              type="text"
              class="mt-0.5 w-full rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-xs text-heading focus-ring"
              value={note()}
              onInput={event => setNote(event.currentTarget.value)}
              disabled={busy()}
            />
          </label>
          <div class="flex gap-2">
            <button
              type="submit"
              class="btn btn-primary btn-sm"
              disabled={busy()}
              aria-busy={busy() ? 'true' : undefined}
            >
              {busy() ? format(t`Approving…`) : format(t`Confirm Approve & Execute`)}
            </button>
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              disabled={busy()}
              onClick={cancel}
            >
              {format(t`Cancel`)}
            </button>
          </div>
        </form>
      </Show>

      <Show when={step() === 'reject-feedback'}>
        <form
          class="space-y-1.5 rounded border border-status-error/30 p-2"
          data-testid="proposal-reject-form"
          onSubmit={event => {
            event.preventDefault();
            void submit({ verdict: 'reject', feedback: feedback() });
          }}
        >
          <label class="block text-[11px] text-secondary">
            {format(t`Feedback for the agent (required)`)}
            <textarea
              class="mt-0.5 w-full rounded border border-bdr-subtle bg-surface-page px-2 py-1 text-xs text-heading focus-ring"
              rows={3}
              value={feedback()}
              onInput={event => setFeedback(event.currentTarget.value)}
              disabled={busy()}
            />
          </label>
          <div class="flex gap-2">
            <button
              type="submit"
              class="btn btn-danger btn-sm"
              disabled={busy() || feedbackError(feedback()) !== undefined}
            >
              {busy() ? format(t`Rejecting…`) : format(t({ ctx: 'verb' })`Reject`)}
            </button>
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              disabled={busy()}
              onClick={cancel}
            >
              {format(t`Cancel`)}
            </button>
          </div>
        </form>
      </Show>

      <Show when={refusal()}>
        {message => (
          <p
            role="alert"
            class="text-xs text-status-error-text"
            data-testid="proposal-decision-error"
            dir="auto"
          >
            {message()}
          </p>
        )}
      </Show>
    </section>
  );
}

export function ConnectorProposalCardView(props: {
  card: ProposalCard;
  /** Decides proposals; without it the card offers no decision. */
  decide?: DecideConnectorProposals | undefined;
  /** Called after a decision answer or a conflict, with whether to reload the queue. */
  onSettled?: ((reload: boolean) => void) | undefined;
}) {
  // The card the server last answered for this proposal, once decided here.
  const [answered, setAnswered] = createSignal<ProposalCard | undefined>();
  const card = () => answered() ?? props.card;
  const titleId = () => `proposal-${card().id}-title`;
  return (
    <article
      class="rounded-xl border border-bdr-subtle bg-surface-overlay p-4"
      aria-labelledby={titleId()}
      data-testid={`proposal-card-${card().id}`}
    >
      <header class="flex flex-wrap items-start justify-between gap-2">
        <div>
          <h4 id={titleId()} class="font-mono text-sm font-semibold text-heading" dir="ltr">
            {card().tool}
          </h4>
          <p class="mt-0.5 text-xs text-secondary" dir="auto">
            {card().summary}
          </p>
          <p class="mt-0.5 font-mono text-[11px] text-muted" dir="ltr">
            {card().extension} · {card().department} · {card().id}
          </p>
        </div>
        <div class="flex flex-wrap items-center gap-1.5">
          <span
            class="chip chip-brand"
            data-testid="proposal-authority"
            title={format(t`The authority an approver must hold`)}
            dir="ltr"
          >
            {card().approvalCategory}
          </span>
          <span
            class={`rounded-full px-2 py-0.5 text-xs ${STATUS_CLASS[card().status]}`}
            data-testid="proposal-status"
          >
            {format(PROPOSAL_STATUS_LABEL[card().status])}
          </span>
        </div>
      </header>

      <dl class="mt-3 grid gap-x-4 gap-y-1 text-xs sm:grid-cols-2">
        <Show when={card().amountUsd !== undefined}>
          <div>
            <dt class="inline text-muted">{format(t`Amount:`)} </dt>
            <dd class="inline font-mono text-heading" data-testid="proposal-amount" dir="ltr">
              {formatUsd(card().amountUsd!)}
            </dd>
          </div>
        </Show>
        <div>
          <dt class="inline text-muted">{format(t`Requesting session:`)} </dt>
          <dd class="inline font-mono text-heading" data-testid="proposal-session" dir="ltr">
            {card().sessionId ??
              format(t({ comment: 'No session is recorded for the call.' })`unknown`)}
          </dd>
        </div>
        <div>
          <dt class="inline text-muted">{format(t`Held:`)} </dt>
          <dd class="inline font-mono text-secondary" dir="ltr">
            {card().createdAt}
          </dd>
        </div>
        <div>
          <dt class="inline text-muted">{format(t`Artifact:`)} </dt>
          <dd class="inline font-mono text-secondary" dir="ltr">
            {card().artifactPath}
          </dd>
        </div>
      </dl>

      <section class="mt-3" aria-label={format(t`API parameters`)}>
        <h5 class="text-xs font-semibold text-heading">
          {format(t`API parameters (run exactly on approval)`)}
        </h5>
        <table class="mt-1 w-full table-fixed text-start font-mono text-[11px]">
          <thead class="sr-only">
            <tr>
              <th scope="col">{format(t`Parameter`)}</th>
              <th scope="col">{format(t`Value`)}</th>
            </tr>
          </thead>
          <tbody data-testid="proposal-arguments">
            <For each={card().arguments}>
              {row => (
                <tr class={row.isAmount ? 'bg-status-waiting-bg' : ''}>
                  <th
                    scope="row"
                    class="w-2/5 truncate py-0.5 pe-2 font-normal text-secondary"
                    dir="ltr"
                  >
                    {row.path}
                  </th>
                  <td class="py-0.5 break-all text-heading" dir="ltr">
                    {row.value}
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
        <Show when={card().hiddenArgumentCount > 0}>
          <p class="mt-1 text-[11px] text-status-waiting-text">
            {(() => {
              const count = card().hiddenArgumentCount;
              return format(
                tn(
                  '{$count} more parameter not shown; the artifact holds the full call.',
                  '{$count} more parameters not shown; the artifact holds the full call.',
                  { count },
                ),
              );
            })()}
          </p>
        </Show>
        <Show when={card().supportingDocuments.length > 0}>
          <p class="mt-1 text-[11px] text-muted">
            {format(t({ comment: 'Followed by the supporting documents the call cites.' })`Cites:`)}{' '}
            <span class="font-mono text-secondary" dir="ltr">
              {card().supportingDocuments.join(', ')}
            </span>
          </p>
        </Show>
      </section>

      <section class="mt-3" aria-label={format(t`Role spend envelope`)}>
        <h5 class="text-xs font-semibold text-heading">{format(t`Role spend envelope`)}</h5>
        <SpendEnvelopeView envelope={card().spendEnvelope} />
      </section>

      <section class="mt-3" aria-label={format(t`Approval route`)}>
        <h5 class="text-xs font-semibold text-heading">
          {format(t`Approval route`)}{' '}
          <span class="font-mono font-normal text-muted" dir="ltr">
            ({card().routeOutcome})
          </span>
        </h5>
        <ol class="mt-1 space-y-0.5 text-xs" data-testid="proposal-route">
          <For
            each={card().routeLevels}
            fallback={<li class="text-muted">{format(t`No escalation level is recorded.`)}</li>}
          >
            {(level, index) => (
              <li class="text-secondary">
                <span class="font-mono text-heading" dir="ltr">
                  {index() + 1}. {level.role}
                </span>
                {': '}
                {level.people.length > 0
                  ? level.people.join(', ')
                  : format(t`nobody holds this role`)}
                <Show when={level.covering.length > 0}>
                  <span class="text-muted">
                    {' · '}
                    {(() => {
                      const covering = level.covering.join(', ');
                      return format(
                        t({
                          comment: 'Followed by the people at this level whose envelope covers it.',
                        })`covers the amount: ${covering}`,
                      );
                    })()}
                  </span>
                </Show>
                <Show when={level.notified}>
                  <span class="ms-1 rounded bg-brand-primary/15 px-1 text-[10px] text-brand">
                    {format(t({ comment: "A route level's approvers were notified." })`notified`)}
                  </span>
                </Show>
              </li>
            )}
          </For>
        </ol>
        <Show when={card().escalations.length > 0}>
          <ul
            class="mt-1 space-y-0.5 text-[11px] text-status-waiting-text"
            data-testid="proposal-escalations"
          >
            <For each={card().escalations}>
              {escalation => <li>{escalationLine(escalation)}</li>}
            </For>
          </ul>
        </Show>
      </section>

      <Show when={card().decision}>
        {decision => (
          <p class="mt-3 text-xs text-secondary" data-testid="proposal-decision" dir="auto">
            {decisionLine(decision())}
          </p>
        )}
      </Show>

      <Show when={card().decidable && props.decide}>
        {decide => (
          <DecisionActions
            card={card()}
            decide={decide()}
            onDecided={setAnswered}
            onSettled={props.onSettled}
          />
        )}
      </Show>

      <section class="mt-3" aria-label={format(t`Execution`)}>
        <p class="text-xs" data-testid="proposal-execution">
          <span class="text-muted">{format(t`Execution:`)} </span>
          <span class={`font-mono ${TONE_CLASS[card().execution.tone]}`} dir="ltr">
            {card().execution.state}
          </span>
          <Show when={card().execution.retryable !== undefined}>
            <span class="text-muted">
              {' · '}
              {card().execution.retryable
                ? format(t`nothing was sent`)
                : format(t({ comment: 'The failed call cannot be retried.' })`not retryable`)}
            </span>
          </Show>
          <Show when={card().execution.reason}>
            {reason => (
              <span class="text-status-waiting-text">
                {' · '}
                <span dir="auto">{reason()}</span>
              </span>
            )}
          </Show>
        </p>
        <Show when={card().execution.receipt}>
          {receipt => (
            <div class="mt-1 rounded bg-surface-hover p-2" data-testid="proposal-receipt">
              <p class="font-mono text-[11px] text-secondary">{receiptLine(receipt())}</p>
              <pre class="mt-1 max-h-40 overflow-auto font-mono text-[11px] text-heading" dir="ltr">
                {receipt().response}
              </pre>
            </div>
          )}
        </Show>
      </section>
    </article>
  );
}
