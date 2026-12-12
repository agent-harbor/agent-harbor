/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The budget approval card of a session paused by a spend circuit-breaker
 * (specs/Spend-Circuit-Breakers.md § "Smart Inbox Escalation & Notification
 * Routing", item 1, and § "Resuming via CLI, REST, and WebUI"): the
 * `PausedByBudget` banner, the breakdown of what consumed the tripped window,
 * the prompt-cache countdown, and the **Approve +$10 / +$50 & Resume**,
 * **Custom Top-Up…** and **Cancel Session** actions.
 *
 * Its data is the session's `budget_approval_required` inbox item
 * (`GET /api/v1/inbox`, `InboxItem.budget`): the item's page is the
 * session's task-details page, and a sibling session of a campaign pause
 * finds the campaign's item through `pausedSessions`. Every word comes from
 * the budget approval view model. Money is in WUI-AREQ1's allowed forms
 * (specs/WebUI-PRD.md; the operator's decision for this card, 2026-11-25):
 * the details give the window's spend as the real (subscription-equivalent)
 * cost and the labelled API-equivalent one (`data-money="detail"`), and the
 * top-ups are budget amounts the operator authorizes (`data-money="top-up"`).
 *
 * The `compact` card is the bell list's: the banner line, the countdown and
 * the one-click top-ups, so an approval does not need the page.
 *
 * An approval that would leave other ceilings of the session tripping again
 * (an ancestor level's, the session's own, or another window of the tripped
 * level) is refused with each level's minimum
 * (`spend_ancestor_top_up_required`). The card then asks for an amount per
 * level, starting at its minimum, in the Custom Top-Up grammar (an addition,
 * or a new USD ceiling such as `$30`), and approves again with those
 * explicit top-ups (`topUps`); nothing is topped up without the operator's
 * amount.
 */

import { For, Show, createSignal, createUniqueId, type JSX } from 'solid-js';

import type {
  ApproveBudgetRequest,
  ApproveBudgetResponse,
  InboxItem,
} from '@agent-harbor/rest-client';
import { readSpendApprovalRefusal } from '@agent-harbor/rest-client';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import {
  ancestorFieldKey,
  approvedMessage,
  breakdownRows,
  budgetHeadline,
  budgetSpendRows,
  cacheLine,
  parseTopUp,
  quickTopUps,
  refusalMessage,
  spenderRows,
  suggestedTopUpText,
  withAncestorTopUps,
  type RefusalMessage,
} from '@agent-harbor/webui-shared/viewmodel/budget-approval-vm';

export interface BudgetPauseCardProps {
  /** The paused session the card is shown for. */
  sessionId: string;
  /** The inbox item holding its pause; `undefined` until the inbox has it. */
  item: InboxItem | undefined;
  /** The server's now in milliseconds (the countdown's reference). */
  serverNowMs: number;
  /** The bell list's card: banner, countdown and one-click top-ups only. */
  compact?: boolean;
  /** Approve `request` for the item (the inbox context's approval). */
  approve: (request: ApproveBudgetRequest) => Promise<ApproveBudgetResponse>;
  /** Cancel the session (the app's confirmed cancellation); absent hides the button. */
  onCancel?: () => void;
  /** Read the inbox again (after a refusal that says the pause changed). */
  onStale?: () => void;
}

const actionClass =
  'rounded border px-2.5 py-1 text-xs font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-50 focus-ring';
const approveClass = `${actionClass} border-status-success/50 bg-status-success-bg text-status-success-text hover:bg-status-success/25`;
const secondaryClass = `${actionClass} border-bdr bg-surface-card text-secondary hover:bg-surface-hover/50 hover:text-heading`;
const cancelClass = `${actionClass} border-status-error/40 bg-transparent text-status-error-text hover:bg-status-error-bg`;

/** The banner: the pause, with its headline once the pause is known. */
const bannerText = (headline: string | undefined): string =>
  headline === undefined
    ? format(t`Paused by budget`)
    : format(
        t({
          comment:
            'The budget pause banner; headline says which budget tripped and how much is used',
        })`Paused by budget: ${headline}`,
      );

/** A top spender's token figure, already formatted (e.g. 1.2M). */
const tokensText = (tokens: string): string =>
  format(
    t({
      comment: "A top spender's token use; tokens is a formatted figure such as 1.2M",
    })`(${tokens} tokens)`,
  );

export function BudgetPauseCard(props: BudgetPauseCardProps): JSX.Element {
  const [pending, setPending] = createSignal(false);
  const [approved, setApproved] = createSignal<string | null>(null);
  const [refused, setRefused] = createSignal<RefusalMessage | null>(null);
  const [custom, setCustom] = createSignal(false);
  const [customText, setCustomText] = createSignal('');
  const [reason, setReason] = createSignal('');
  const [customError, setCustomError] = createSignal<string | null>(null);
  // The approval the server last refused, which an ancestor top-up form
  // approves again with its levels' amounts.
  const [lastRequest, setLastRequest] = createSignal<ApproveBudgetRequest | null>(null);
  const [ancestorTexts, setAncestorTexts] = createSignal<Record<string, string>>({});
  const [ancestorError, setAncestorError] = createSignal<string | null>(null);
  // The custom form's help text id, unique per card (SSR-stable).
  const helpId = `budget-custom-help-${createUniqueId()}`;

  const pause = () => props.item?.budget?.pause;
  const spend = () => props.item?.budget?.spend;
  const cache = () => (props.item ? cacheLine(props.item, props.serverNowMs) : null);
  const headline = () => {
    const current = pause();
    return current ? budgetHeadline(current) : undefined;
  };
  // The window's spend in money, in the full card's details only.
  const moneyRows = () => {
    const current = pause();
    return !props.compact && current ? budgetSpendRows(current, spend()) : [];
  };

  const run = async (request: ApproveBudgetRequest) => {
    if (pending()) return;
    setPending(true);
    setRefused(null);
    setApproved(null);
    try {
      const response = await props.approve(request);
      setApproved(approvedMessage(response));
      setCustom(false);
    } catch (error) {
      const message = refusalMessage(readSpendApprovalRefusal(error), props.sessionId, request);
      setLastRequest(request);
      setAncestorError(null);
      // Each level's field starts at the minimum the server named, or at
      // the amount the operator typed before when it is still enough.
      const before = ancestorTexts();
      setAncestorTexts(
        Object.fromEntries(
          (message.ancestors ?? []).map(field => [
            ancestorFieldKey(field),
            before[ancestorFieldKey(field)] ?? field.minimumText,
          ]),
        ),
      );
      setRefused(message);
      if (message.refresh) props.onStale?.();
    } finally {
      setPending(false);
    }
  };

  const submitCustom = (event: Event) => {
    event.preventDefault();
    const current = pause();
    if (!current) return;
    const parsed = parseTopUp(customText(), current.unit, reason());
    if (!parsed.ok) {
      setCustomError(parsed.error);
      return;
    }
    setCustomError(null);
    void run(parsed.request);
  };

  const submitAncestors = (event: Event) => {
    event.preventDefault();
    const request = lastRequest();
    const fields = refused()?.ancestors;
    if (!request || !fields) return;
    // The refused approval's own top-ups, if any, are replaced by the form's.
    const parsed = withAncestorTopUps(request, fields, ancestorTexts());
    if (!parsed.ok) {
      setAncestorError(parsed.error);
      return;
    }
    setAncestorError(null);
    void run(parsed.request);
  };

  return (
    <section
      class="border-b border-status-waiting/30 bg-status-waiting-bg px-4 py-2 text-xs"
      role="region"
      aria-label={format(t`Paused by budget`)}
      data-testid="budget-pause-card"
      data-session-id={props.sessionId}
      data-compact={props.compact ? 'true' : 'false'}
    >
      <p class="font-semibold text-status-waiting-text" data-testid="budget-pause-banner">
        <span aria-hidden="true">⏸ </span>
        {bannerText(headline())}
      </p>
      <Show when={(props.item?.budget?.pausedSessions.length ?? 0) > 1}>
        <p class="text-secondary" data-testid="budget-pause-siblings">
          {(() => {
            const count = props.item?.budget?.pausedSessions.length ?? 0;
            return format(
              tn(
                '{$count} session is paused on this budget; one approval resumes it.',
                '{$count} sessions are paused on this budget; one approval resumes them all.',
                { count },
              ),
            );
          })()}
        </p>
      </Show>
      <Show when={cache()}>
        {line => (
          <p class="text-status-warning-text" data-testid="budget-cache-countdown">
            {line()}
          </p>
        )}
      </Show>

      <Show when={moneyRows().length > 0}>
        <dl
          class="mt-2 grid w-fit grid-cols-[auto_auto] gap-x-3"
          data-testid="budget-spend-money"
          data-money="detail"
        >
          <For each={moneyRows()}>
            {row => (
              <>
                <dt class="text-secondary" title={row.title}>
                  {row.label}
                </dt>
                <dd class="tabular-nums text-heading" data-figure={row.key}>
                  {row.value}
                </dd>
              </>
            )}
          </For>
        </dl>
      </Show>

      <Show when={!props.compact && spend()}>
        {current => (
          <div class="mt-2 grid gap-3 sm:grid-cols-3" data-testid="budget-cost-breakdown">
            <div>
              <p class="font-medium text-heading">{format(t`Tokens by category`)}</p>
              <ul>
                <For each={breakdownRows(current())}>
                  {row => (
                    <li data-testid="budget-breakdown-row" data-category={row.key}>
                      {row.label}: <span class="font-mono">{row.tokens}</span>{' '}
                      <span class="text-muted">({row.percent}%)</span>
                    </li>
                  )}
                </For>
              </ul>
            </div>
            <div>
              <p class="font-medium text-heading">{format(t`Top sessions`)}</p>
              <ul>
                <For each={spenderRows(current().topSessions, current(), pause()?.unit ?? '')}>
                  {row => (
                    <li data-testid="budget-top-session" data-id={row.id}>
                      <span class="font-mono" dir="ltr">
                        {row.id}
                      </span>{' '}
                      {row.share} <span class="text-muted">{tokensText(row.tokens)}</span>
                    </li>
                  )}
                </For>
              </ul>
            </div>
            <div>
              <p class="font-medium text-heading">{format(t`Top models`)}</p>
              <ul>
                <For each={spenderRows(current().topModels, current(), pause()?.unit ?? '')}>
                  {row => (
                    <li data-testid="budget-top-model" data-id={row.id}>
                      <span class="font-mono" dir="ltr">
                        {row.id}
                      </span>{' '}
                      {row.share} <span class="text-muted">{tokensText(row.tokens)}</span>
                    </li>
                  )}
                </For>
              </ul>
            </div>
          </div>
        )}
      </Show>

      <div
        class="mt-2 flex flex-wrap items-center gap-2"
        data-testid="budget-actions"
        data-money="top-up"
      >
        <Show when={pause()}>
          {current => (
            <For each={quickTopUps(current())}>
              {quick => (
                <button
                  type="button"
                  class={approveClass}
                  disabled={pending()}
                  onClick={() => void run(quick.request)}
                  data-testid="budget-approve-quick"
                  data-amount={quick.request.amount}
                >
                  {quick.label}
                </button>
              )}
            </For>
          )}
        </Show>
        <Show when={!props.compact && pause()}>
          {current => (
            <button
              type="button"
              class={secondaryClass}
              disabled={pending()}
              aria-expanded={custom()}
              onClick={() => {
                if (!custom()) setCustomText(suggestedTopUpText(current()));
                setCustom(value => !value);
              }}
              data-testid="budget-custom-toggle"
            >
              {format(t`Custom Top-Up…`)}
            </button>
          )}
        </Show>
        <Show when={!props.compact && props.onCancel}>
          {cancel => (
            <button
              type="button"
              class={cancelClass}
              disabled={pending()}
              onClick={() => cancel()()}
              data-testid="budget-cancel-session"
            >
              {format(t`Cancel Session`)}
            </button>
          )}
        </Show>
      </div>

      <Show when={custom() && !props.compact}>
        <form
          class="mt-2 flex flex-wrap items-end gap-2"
          onSubmit={submitCustom}
          data-testid="budget-custom-form"
          data-money="top-up"
        >
          <label class="flex flex-col gap-0.5 text-secondary">
            {format(t({ ctx: 'noun' })`Top-up`)}
            <input
              class="w-36 rounded border border-bdr bg-surface-page px-2 py-1 font-mono text-primary"
              dir="ltr"
              value={customText()}
              onInput={event => setCustomText(event.currentTarget.value)}
              aria-describedby={helpId}
              data-testid="budget-custom-amount"
            />
          </label>
          <label class="flex min-w-48 flex-1 flex-col gap-0.5 text-secondary">
            {format(t`Reason (kept in the audit log)`)}
            <input
              class="rounded border border-bdr bg-surface-page px-2 py-1 text-primary"
              value={reason()}
              onInput={event => setReason(event.currentTarget.value)}
              dir="auto"
              data-testid="budget-custom-reason"
            />
          </label>
          <button
            type="submit"
            class={approveClass}
            disabled={pending()}
            data-testid="budget-custom-submit"
          >
            {format(t`Approve & Resume`)}
          </button>
          <p id={helpId} class="w-full text-muted">
            {format(
              t({
                comment:
                  'Help for the top-up field; +$25, $150 and +2M-tokens are input syntax and stay as they are',
              })`+$25 adds to the ceiling, $150 sets it, +2M-tokens adds tokens.`,
            )}
          </p>
          <Show when={customError()}>
            {error => (
              <p
                class="w-full text-status-error-text"
                role="alert"
                data-testid="budget-custom-error"
              >
                {error()}
              </p>
            )}
          </Show>
        </form>
      </Show>

      <Show when={approved()}>
        {message => (
          <p
            class="mt-2 text-status-success-text"
            role="status"
            data-testid="budget-approved"
            data-money="top-up"
          >
            {message()}
          </p>
        )}
      </Show>
      <Show when={refused()}>
        {message => (
          <div class="mt-2 text-status-error-text" role="alert" data-testid="budget-refusal">
            <p data-testid="budget-refusal-title">{message().title}</p>
            <Show when={message().command}>
              {command => (
                <code
                  class="mt-1 block select-all rounded bg-surface-page px-2 py-1 font-mono text-primary"
                  dir="ltr"
                  data-testid="budget-refusal-command"
                  data-money="top-up"
                >
                  {command()}
                </code>
              )}
            </Show>
            <Show when={message().askNext}>
              {next => (
                <p data-testid="budget-refusal-next">
                  {(() => {
                    const approver = next();
                    return format(
                      t({
                        comment:
                          'Who can approve the top-up instead; approver is a role and user, e.g. product-owner (maria)',
                      })`Ask ${approver} to approve it.`,
                    );
                  })()}
                </p>
              )}
            </Show>
            <Show when={message().ancestors}>
              {fields => (
                <form
                  class="mt-1 flex flex-wrap items-end gap-2 text-secondary"
                  onSubmit={submitAncestors}
                  data-testid="budget-ancestor-form"
                  data-money="top-up"
                >
                  <For each={fields()}>
                    {field => (
                      <label class="flex flex-col gap-0.5">
                        {(() => {
                          const level = field.label;
                          const minimum = field.minimumText;
                          return format(
                            t({
                              comment:
                                "A budget level's top-up field; level is the level name (e.g. Role), minimum an amount such as +$1.50",
                            })`${level} (at least ${minimum})`,
                          );
                        })()}
                        <input
                          class="w-32 rounded border border-bdr bg-surface-page px-2 py-1 font-mono text-primary"
                          dir="ltr"
                          value={ancestorTexts()[ancestorFieldKey(field)] ?? ''}
                          onInput={event => {
                            const value = event.currentTarget.value;
                            setAncestorTexts(texts => ({
                              ...texts,
                              [ancestorFieldKey(field)]: value,
                            }));
                          }}
                          data-testid="budget-ancestor-amount"
                          data-level={field.level}
                          data-unit={field.unit}
                        />
                      </label>
                    )}
                  </For>
                  <button
                    type="submit"
                    class={approveClass}
                    disabled={pending()}
                    data-testid="budget-ancestor-submit"
                  >
                    {format(t`Approve with these top-ups & Resume`)}
                  </button>
                  <Show when={ancestorError()}>
                    {error => (
                      <p
                        class="w-full text-status-error-text"
                        role="alert"
                        data-testid="budget-ancestor-error"
                      >
                        {error()}
                      </p>
                    )}
                  </Show>
                </form>
              )}
            </Show>
            <Show when={message().detail}>
              {detail => (
                <p class="text-muted" data-testid="budget-refusal-detail" data-money="detail">
                  {detail()}
                </p>
              )}
            </Show>
          </div>
        )}
      </Show>
    </section>
  );
}
