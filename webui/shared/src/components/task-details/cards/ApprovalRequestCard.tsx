/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ApprovalRequestCard — WebUI blocked-bucket "APPROVAL REQUIRED" card for an
 * {@link ApprovalRequest} (specs/Interactive-Login-Requests.md § Approval
 * requests, APR-AREQ2: "an inbox card"). It renders each pending request with
 * what the person must judge, with nothing summarized away:
 *
 *   - the step's kind, one-line summary, counterparty and exact text;
 *   - its labelled details, site and amount;
 *   - the evidence the agent gathered (label, reference, excerpt);
 *   - the expiry (a countdown) and the Organizational-Context category a
 *     decider must hold.
 *
 * and the decisions: Approve, Edit and approve (a step with text only) and
 * Reject with a required reason. A granted step in its cancel window shows only
 * when it runs and a Cancel action. The card is a thin renderer over
 * {@link ApprovalRequestVM}, which makes every decision and validation; the
 * server enforces who may approve and the card shows its refusal.
 */

import { For, Show, createSignal, type Accessor, type JSX } from 'solid-js';

import type { ApprovalRequest } from '@agent-harbor/rest-client';

import { format, t } from '../../../l10n';
import {
  ApprovalRequestVM,
  formatAmount,
  formatTimeLeft,
  isEditableStep,
  isGrantedStep,
  settledByLabel,
  settledRunsAt,
} from '../../../viewmodel/approval-request-vm.js';
import { MESSAGE_SLOT, SlottedText } from '../../common/message-slot.js';
import { approvalActionLabel, rejectLabel } from './card-labels.js';

/**
 * Whether `at` has passed at `nowMs`, by the rule `formatTimeLeft` uses for
 * its "expired" (less than a second left). The card asks this instead of
 * comparing that function's text, which is localized.
 */
function isPast(at: string | undefined, nowMs: number): boolean {
  if (!at) return false;
  const ms = Date.parse(at);
  return !Number.isNaN(ms) && Math.floor((ms - nowMs) / 1000) <= 0;
}

/**
 * When a granted step runs: "Runs at <time> unless cancelled." or, with a
 * countdown, "Runs at <time> unless cancelled (in 5m)." with the parenthetical
 * in its own element.
 */
function RunsAtSentence(props: { time: string; countdown: string | undefined }): JSX.Element {
  const sentence = () => {
    const time = props.time;
    const countdown = MESSAGE_SLOT;
    return format(
      t({
        comment:
          'time: when the approved step runs; countdown: a parenthetical such as "(in 5m)" or "(running now)"',
      })`Runs at ${time} unless cancelled ${countdown}.`,
    );
  };
  return (
    <Show
      when={props.countdown}
      fallback={(() => {
        const time = props.time;
        return format(
          t({ comment: 'time: when the approved step runs' })`Runs at ${time} unless cancelled.`,
        );
      })()}
    >
      {countdown => (
        <SlottedText
          text={sentence()}
          slots={[() => <span data-testid="approval-request-countdown">{countdown()}</span>]}
        />
      )}
    </Show>
  );
}

export interface ApprovalRequestCardProps {
  /** The view model driving the card(s). */
  vm: ApprovalRequestVM;
  /** Fired after a decision was accepted or a granted step cancelled. */
  onResolved?: (requestId: string) => void;
  /** Host poll revision, folded into reads so a refreshed set re-renders. */
  revision?: Accessor<unknown>;
  /** Clock for the expiry countdown (ms); defaults to `Date.now`. Tests inject one. */
  now?: () => number;
}

export function ApprovalRequestCard(props: ApprovalRequestCardProps): JSX.Element {
  const [tick, setTick] = createSignal(0);
  const bump = (): void => {
    setTick(n => n + 1);
  };
  // Any VM mutation or host revision change re-reads the VM.
  const gate = (): void => {
    void tick();
    void props.revision?.();
  };
  const now = (): number => (props.now ?? Date.now)();

  const requests = (): ApprovalRequest[] => {
    gate();
    return props.vm.requests;
  };

  async function run(requestId: string, action: () => Promise<boolean>): Promise<void> {
    const pending = action();
    bump(); // show the submitting state
    const ok = await pending;
    bump();
    if (ok) props.onResolved?.(requestId);
  }

  return (
    <div data-testid="approval-request-dialog">
      <Show
        when={requests().length > 0}
        fallback={
          <div class="text-muted py-2 text-xs" data-testid="approval-request-empty">
            {format(t`No pending approval requests.`)}
          </div>
        }
      >
        <For each={requests()}>
          {request => {
            const mode = () => (gate(), props.vm.getMode(request.id));
            const submitting = () => (gate(), props.vm.isSubmitting(request.id));
            const error = () => (gate(), props.vm.getError(request.id));
            const left = () => (gate(), formatTimeLeft(request.expiresAt, now()));
            const amount = () => formatAmount(request.step.amountMinor, request.step.currency);
            const granted = () => isGrantedStep(request);

            return (
              <div
                class="mb-3 rounded-lg border border-question-border bg-question-bg px-4 py-3"
                data-testid="approval-request-item"
                data-request-id={request.id}
                data-status={request.status}
              >
                {/* Header: label, step kind, required category */}
                <div class="mb-2 flex flex-wrap items-center gap-2">
                  <span
                    class="h-2 w-2 flex-shrink-0 animate-pulse rounded-full bg-status-waiting"
                    aria-hidden="true"
                  />
                  <span
                    class="text-xs font-bold tracking-wider text-question-fg uppercase"
                    data-testid="approval-request-label"
                  >
                    {granted() ? format(t`STEP STARTING SOON`) : format(t`APPROVAL REQUIRED`)}
                  </span>
                  <span
                    class="rounded-full border border-bdr bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                    data-testid="approval-request-kind"
                  >
                    {request.step.kind}
                  </span>
                  <span
                    class="rounded-full border border-bdr bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                    data-testid="approval-request-category"
                    title={format(
                      t`The Organizational-Context grant needed to decide this request`,
                    )}
                  >
                    {request.category}
                  </span>
                  <Show when={left()}>
                    {value => (
                      <span
                        class="ms-auto text-xs text-muted"
                        data-testid="approval-request-expiry"
                        title={request.expiresAt}
                      >
                        {(() => {
                          if (isPast(request.expiresAt, now())) return format(t`Expired`);
                          const remaining = value();
                          return format(
                            t({
                              comment: 'remaining: the time left, e.g. 1h 5m',
                            })`Expires in ${remaining}`,
                          );
                        })()}
                      </span>
                    )}
                  </Show>
                </div>

                <p
                  class="mb-2 text-sm font-medium break-words text-primary"
                  dir="auto"
                  data-testid="approval-request-summary"
                >
                  {request.step.summary}
                </p>

                {/* What exactly will happen */}
                <dl class="mb-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-xs">
                  <Show when={request.step.counterparty}>
                    <dt class="text-muted">{format(t({ ctx: 'recipient' })`To`)}</dt>
                    <dd
                      class="break-words text-primary"
                      dir="auto"
                      data-testid="approval-request-counterparty"
                    >
                      {request.step.counterparty}
                    </dd>
                  </Show>
                  <Show when={request.step.site}>
                    <dt class="text-muted">{format(t`Site`)}</dt>
                    <dd
                      class="break-words text-primary"
                      dir="ltr"
                      data-testid="approval-request-site"
                    >
                      {request.step.site}
                    </dd>
                  </Show>
                  <Show when={amount()}>
                    <dt class="text-muted">{format(t`Amount`)}</dt>
                    <dd class="text-primary" data-testid="approval-request-amount">
                      {amount()}
                    </dd>
                  </Show>
                  <For each={request.step.details ?? []}>
                    {detail => (
                      <>
                        <dt class="text-muted" dir="auto">
                          {detail.label}
                        </dt>
                        <dd
                          class="break-words text-primary"
                          dir="auto"
                          data-testid="approval-request-detail"
                        >
                          {detail.value}
                        </dd>
                      </>
                    )}
                  </For>
                </dl>

                {/* The step's exact text, or the editor in its place */}
                <Show when={request.step.text}>
                  <Show
                    when={mode() === 'editing'}
                    fallback={
                      <pre
                        class="mb-2 max-h-60 overflow-auto rounded border border-bdr bg-surface-hover p-2 text-xs break-words whitespace-pre-wrap text-primary"
                        dir="auto"
                        data-testid="approval-request-text"
                      >
                        {request.step.text}
                      </pre>
                    }
                  >
                    <textarea
                      class="mb-2 h-32 w-full rounded border border-bdr bg-surface-hover p-2 text-xs text-primary"
                      aria-label={format(t`Edited text`)}
                      dir="auto"
                      data-testid="approval-request-edit-input"
                      value={props.vm.getEditText(request.id)}
                      onInput={e => {
                        props.vm.setEditText(request.id, e.currentTarget.value);
                        bump();
                      }}
                    />
                  </Show>
                </Show>

                {/* Evidence the agent gathered */}
                <Show when={(request.evidence ?? []).length > 0}>
                  <div class="mb-2" data-testid="approval-request-evidence">
                    <div class="text-xs font-semibold text-secondary">{format(t`Evidence`)}</div>
                    <ul class="mt-1 space-y-1 text-xs">
                      <For each={request.evidence ?? []}>
                        {item => (
                          <li data-testid="approval-request-evidence-item">
                            <span class="text-primary" dir="auto">
                              {item.label}
                            </span>
                            <span class="ms-1 text-muted">({item.kind})</span>
                            <Show when={item.reference}>
                              <div class="break-all text-brand" dir="ltr">
                                {item.reference}
                              </div>
                            </Show>
                            <Show when={item.excerpt}>
                              <blockquote
                                class="border-s-2 border-bdr ps-2 break-words text-secondary"
                                dir="auto"
                              >
                                {item.excerpt}
                              </blockquote>
                            </Show>
                          </li>
                        )}
                      </For>
                    </ul>
                  </div>
                </Show>

                <Show when={request.requestedBy}>
                  <div class="mb-2 text-xs text-muted" data-testid="approval-request-requester">
                    {(() => {
                      const requester = request.requestedBy;
                      return format(
                        t({
                          comment: 'requester: who raised the approval request',
                        })`Raised by ${requester}`,
                      );
                    })()}
                  </div>
                </Show>

                {/* Reject reason */}
                <Show when={mode() === 'rejecting'}>
                  <textarea
                    class="mb-2 h-20 w-full rounded border border-bdr bg-surface-hover p-2 text-xs text-primary"
                    aria-label={format(t`Reason for rejecting`)}
                    placeholder={format(t`Why is this rejected? (required)`)}
                    dir="auto"
                    data-testid="approval-request-reason-input"
                    value={props.vm.getReason(request.id)}
                    onInput={e => {
                      props.vm.setReason(request.id, e.currentTarget.value);
                      bump();
                    }}
                  />
                </Show>

                <Show when={error()}>
                  <p
                    class="mb-2 text-xs text-status-error"
                    role="alert"
                    data-testid="approval-request-error"
                  >
                    {error()}
                  </p>
                </Show>

                <Show
                  when={!granted()}
                  fallback={
                    <div
                      class="flex flex-wrap items-center gap-2"
                      data-testid="approval-request-actions"
                    >
                      <span
                        class="rounded-full border border-bdr bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                        data-testid="approval-request-settled-by"
                      >
                        {settledByLabel(request)}
                      </span>
                      <span class="text-xs text-secondary" data-testid="approval-request-runs-at">
                        <RunsAtSentence
                          time={settledRunsAt(request) ?? ''}
                          countdown={(() => {
                            const runsAt = settledRunsAt(request);
                            const nowMs = (gate(), now());
                            const remaining = formatTimeLeft(runsAt, nowMs);
                            if (remaining === undefined) return undefined;
                            if (isPast(runsAt, nowMs)) return format(t`(running now)`);
                            return format(
                              t({
                                comment: 'remaining: the time left, e.g. 5m',
                              })`(in ${remaining})`,
                            );
                          })()}
                        />
                      </span>
                      <button
                        type="button"
                        disabled={submitting()}
                        onClick={() => void run(request.id, () => props.vm.cancelGrant(request.id))}
                        class="cursor-pointer rounded-lg border border-status-error/40 bg-status-error/20 px-3 py-1.5 text-sm font-medium text-status-error-text hover:bg-status-error/30 disabled:cursor-not-allowed disabled:opacity-50"
                        data-testid="approval-request-cancel-step"
                      >
                        {format(t`Cancel step`)}
                      </button>
                    </div>
                  }
                >
                  <div class="flex flex-wrap gap-2" data-testid="approval-request-actions">
                    <Show when={mode() === 'idle'}>
                      <button
                        type="button"
                        disabled={submitting()}
                        onClick={() => void run(request.id, () => props.vm.approve(request.id))}
                        class="cursor-pointer rounded-lg border border-status-success/40 bg-status-success/20 px-3 py-1.5 text-sm font-medium text-status-success-text hover:bg-status-success/30 disabled:cursor-not-allowed disabled:opacity-50"
                        data-testid="approval-request-approve"
                      >
                        {approvalActionLabel('approve')}
                      </button>
                      <Show when={isEditableStep(request)}>
                        <button
                          type="button"
                          disabled={submitting()}
                          onClick={() => {
                            props.vm.beginEdit(request.id);
                            bump();
                          }}
                          class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-primary hover:bg-surface-active disabled:cursor-not-allowed disabled:opacity-50"
                          data-testid="approval-request-edit"
                        >
                          {format(t`Edit and approve`)}
                        </button>
                      </Show>
                      <button
                        type="button"
                        disabled={submitting()}
                        onClick={() => {
                          props.vm.beginReject(request.id);
                          bump();
                        }}
                        class="cursor-pointer rounded-lg border border-status-error/40 bg-status-error/20 px-3 py-1.5 text-sm font-medium text-status-error-text hover:bg-status-error/30 disabled:cursor-not-allowed disabled:opacity-50"
                        data-testid="approval-request-reject"
                      >
                        {rejectLabel()}
                      </button>
                    </Show>
                    <Show when={mode() === 'editing'}>
                      <button
                        type="button"
                        disabled={submitting()}
                        onClick={() =>
                          void run(request.id, () => props.vm.approveEdited(request.id))
                        }
                        class="cursor-pointer rounded-lg border border-status-success/40 bg-status-success/20 px-3 py-1.5 text-sm font-medium text-status-success-text hover:bg-status-success/30 disabled:cursor-not-allowed disabled:opacity-50"
                        data-testid="approval-request-approve-edited"
                      >
                        {format(t`Approve edited text`)}
                      </button>
                    </Show>
                    <Show when={mode() === 'rejecting'}>
                      <button
                        type="button"
                        disabled={submitting()}
                        onClick={() => void run(request.id, () => props.vm.reject(request.id))}
                        class="cursor-pointer rounded-lg border border-status-error/40 bg-status-error/20 px-3 py-1.5 text-sm font-medium text-status-error-text hover:bg-status-error/30 disabled:cursor-not-allowed disabled:opacity-50"
                        data-testid="approval-request-reject-confirm"
                      >
                        {format(t`Confirm rejection`)}
                      </button>
                    </Show>
                    <Show when={mode() !== 'idle'}>
                      <button
                        type="button"
                        disabled={submitting()}
                        onClick={() => {
                          props.vm.discard(request.id);
                          bump();
                        }}
                        class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm text-secondary disabled:cursor-not-allowed disabled:opacity-50"
                        data-testid="approval-request-back"
                      >
                        {format(t({ ctx: 'navigation' })`Back`)}
                      </button>
                    </Show>
                  </div>
                </Show>
              </div>
            );
          }}
        </For>
      </Show>
    </div>
  );
}

export default ApprovalRequestCard;
