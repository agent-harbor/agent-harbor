/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BrowserHandoffCard — the WebUI inbox card of a browser handoff (BRW-AREQ2,
 * specs/Browser-Automation/Browser-Command.md § "Handing the page to a
 * person"). For each pending handoff it shows what the agent asked for, the
 * site and profile, its timings (requested and how long it has waited, when
 * the person took over, the person's time so far; BRW-AREQ2's measurements,
 * {@link handoffTimings}), and three actions:
 *
 *   - **Open live page**: the daemon's authenticated proxy of the page's
 *     remote view, in a new tab ({@link handoffViewUrl}); the raw loopback
 *     view URL is never rendered;
 *   - **Done** / **Decline**: the person's answer, sent from the WebUI's own
 *     page (`POST /api/v1/notifications/{id}/respond`).
 *
 * Below them, the handoffs that ended in the last day with their final
 * timings (taken over after, the person's time, how it ended and whether the
 * flow completed), so the cost of a browser path in the person's time is
 * visible where they answer.
 *
 * A thin renderer over {@link BrowserHandoffVM}; the daemon decides who may
 * answer and the card shows its refusal.
 */

import { For, Show, createSignal, type Accessor, type JSX } from 'solid-js';

import {
  BrowserHandoffVM,
  handoffKindLabel,
  handoffTimings,
  handoffViewUrl,
  type HandoffChoice,
  type HandoffMeasurements,
} from '../../viewmodel/browser-handoff-vm.js';
import { format, t } from '../../l10n';

/** The site line: the site and the browser profile, either one alone when the other is absent. */
function siteLine(site: string | undefined, profile: string | undefined): string {
  const profileText = profile
    ? format(t({ comment: 'profile: the name of the browser profile' })`profile ${profile}`)
    : '';
  return [site, profileText].filter(Boolean).join(' · ');
}

export interface BrowserHandoffCardProps {
  /** The view model holding the pending handoffs. */
  vm: BrowserHandoffVM;
  /** Host poll revision, folded into reads so a refreshed set re-renders. */
  revision?: Accessor<unknown>;
  /** Fired after an answer was accepted. */
  onAnswered?: (id: string) => void;
  /** The clock the timings are read against (tests); the wall clock otherwise. */
  now?: (() => Date) | undefined;
}

/** A handoff's timings as a definition list. */
function HandoffTimingList(props: {
  measured: HandoffMeasurements | undefined;
  now: () => Date;
  testId: string;
}): JSX.Element {
  const timings = () => handoffTimings(props.measured, props.now());
  return (
    <Show when={timings().length > 0}>
      <dl
        class="mb-2 grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5 text-xs text-secondary"
        data-testid={props.testId}
      >
        <For each={timings()}>
          {timing => (
            <>
              <dt class="text-muted">{timing.label}</dt>
              <dd data-testid={`browser-handoff-timing-${timing.key}`}>{timing.value}</dd>
            </>
          )}
        </For>
      </dl>
    </Show>
  );
}

export function BrowserHandoffCard(props: BrowserHandoffCardProps): JSX.Element {
  const [tick, setTick] = createSignal(0);
  const gate = (): void => {
    void tick();
    void props.revision?.();
  };
  const bump = (): void => {
    setTick(value => value + 1);
  };

  async function answer(id: string, choice: HandoffChoice): Promise<void> {
    const pending = props.vm.answer(id, choice);
    bump(); // show the submitting state
    const ok = await pending;
    bump();
    if (ok) props.onAnswered?.(id);
  }

  const handoffs = () => (gate(), props.vm.handoffs);
  const recent = () => (gate(), props.vm.recent);
  const recentSummary = () => {
    // A string, so the count is shown as written, not as a grouped number.
    const count = String(recent().length);
    return format(
      t({
        comment: 'count: the number of handoffs that ended in the last day',
      })`Recent handoffs (${count})`,
    );
  };
  // Read on each poll (the revision), so a waiting time keeps counting.
  const now = (): Date => (gate(), props.now?.() ?? new Date());

  return (
    <Show when={handoffs().length > 0 || recent().length > 0}>
      <section data-testid="browser-handoffs" aria-label={format(t`Browser handoffs`)} class="mb-3">
        <For each={handoffs()}>
          {handoff => {
            const submitting = () => (gate(), props.vm.getState(handoff.id) === 'submitting');
            const error = () => (gate(), props.vm.getError(handoff.id));
            const measured = handoff.payload.extras?.handoff;
            return (
              <div
                class="mb-2 rounded-lg border border-status-waiting/40 bg-status-waiting-bg px-4 py-3"
                data-testid="browser-handoff-item"
                data-notification-id={handoff.id}
              >
                <div class="mb-2 flex flex-wrap items-center gap-2">
                  <span
                    class="h-2 w-2 flex-shrink-0 animate-pulse rounded-full bg-status-waiting"
                    aria-hidden="true"
                  />
                  <span class="text-xs font-bold tracking-wider text-status-waiting-text uppercase">
                    {format(t`BROWSER HANDOFF`)}
                  </span>
                  <span
                    class="rounded-full border border-bdr bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                    data-testid="browser-handoff-kind"
                  >
                    {handoffKindLabel(handoff.kind)}
                  </span>
                </div>
                <p
                  class="mb-1 text-sm font-medium break-words text-primary"
                  data-testid="browser-handoff-title"
                  dir="auto"
                >
                  {handoff.payload.title}
                </p>
                <Show when={handoff.payload.body}>
                  {body => (
                    <p class="mb-1 text-xs break-words text-secondary" dir="auto">
                      {body()}
                    </p>
                  )}
                </Show>
                <Show when={measured?.site || measured?.profile}>
                  <p class="mb-2 text-xs text-muted" data-testid="browser-handoff-site">
                    {siteLine(measured?.site, measured?.profile)}
                  </p>
                </Show>
                <HandoffTimingList measured={measured} now={now} testId="browser-handoff-timings" />
                <div class="flex flex-wrap gap-2">
                  <a
                    href={handoffViewUrl(handoff.id)}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="rounded-lg border border-brand/40 bg-brand/20 px-3 py-1.5 text-sm font-medium text-primary hover:bg-brand/30"
                    data-testid="browser-handoff-open"
                  >
                    {format(t`Open live page`)}
                  </a>
                  <button
                    type="button"
                    disabled={submitting()}
                    onClick={() => void answer(handoff.id, 'done')}
                    class="cursor-pointer rounded-lg border border-status-success/40 bg-status-success/20 px-3 py-1.5 text-sm font-medium text-status-success-text hover:bg-status-success/30 disabled:cursor-not-allowed disabled:opacity-50"
                    data-testid="browser-handoff-done"
                  >
                    {format(t({ ctx: 'the person finished the handoff' })`Done`)}
                  </button>
                  <button
                    type="button"
                    disabled={submitting()}
                    onClick={() => void answer(handoff.id, 'decline')}
                    class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-primary hover:bg-surface-active disabled:cursor-not-allowed disabled:opacity-50"
                    data-testid="browser-handoff-decline"
                  >
                    {format(t({ ctx: 'verb' })`Decline`)}
                  </button>
                </div>
                <Show when={error()}>
                  {message => (
                    <p
                      class="mt-2 text-xs text-status-error-text"
                      role="alert"
                      data-testid="browser-handoff-error"
                    >
                      {message()}
                    </p>
                  )}
                </Show>
              </div>
            );
          }}
        </For>
        <Show when={recent().length > 0}>
          <details class="mt-1" data-testid="browser-handoffs-recent">
            <summary class="cursor-pointer text-xs text-muted">{recentSummary()}</summary>
            <For each={recent()}>
              {handoff => {
                const measured = handoff.payload.extras?.handoff;
                return (
                  <div
                    class="mt-2 rounded-lg border border-bdr px-4 py-2"
                    data-testid="browser-handoff-recent-item"
                    data-notification-id={handoff.id}
                  >
                    <p class="mb-1 text-xs font-medium break-words text-primary">
                      <span dir="auto">{handoff.payload.title}</span>
                      <Show when={measured?.site}>
                        {site => <span class="text-muted"> · {site()}</span>}
                      </Show>
                    </p>
                    <HandoffTimingList
                      measured={measured}
                      now={now}
                      testId="browser-handoff-recent-timings"
                    />
                  </div>
                );
              }}
            </For>
          </details>
        </Show>
      </section>
    </Show>
  );
}
