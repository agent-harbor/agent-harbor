/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * BrowserHandoffCard — the WebUI inbox card of a browser handoff (BRW-AREQ2,
 * specs/Browser-Automation/Browser-Command.md § "Handing the page to a
 * person"). For each pending handoff it shows what the agent asked for, the
 * site and profile, and three actions:
 *
 *   - **Open live page**: the daemon's authenticated proxy of the page's
 *     remote view, in a new tab ({@link handoffViewUrl}); the raw loopback
 *     view URL is never rendered;
 *   - **Done** / **Decline**: the person's answer, sent from the WebUI's own
 *     page (`POST /api/v1/notifications/{id}/respond`).
 *
 * A thin renderer over {@link BrowserHandoffVM}; the daemon decides who may
 * answer and the card shows its refusal.
 */

import { For, Show, createSignal, type Accessor, type JSX } from 'solid-js';

import {
  BrowserHandoffVM,
  handoffKindLabel,
  handoffViewUrl,
  type HandoffChoice,
} from '../../viewmodel/browser-handoff-vm.js';

export interface BrowserHandoffCardProps {
  /** The view model holding the pending handoffs. */
  vm: BrowserHandoffVM;
  /** Host poll revision, folded into reads so a refreshed set re-renders. */
  revision?: Accessor<unknown>;
  /** Fired after an answer was accepted. */
  onAnswered?: (id: string) => void;
}

export function BrowserHandoffCard(props: BrowserHandoffCardProps): JSX.Element {
  const [tick, setTick] = createSignal(0);
  const gate = (): void => {
    void tick();
    void props.revision?.();
  };
  const bump = (): void => {
    setTick(t => t + 1);
  };

  async function answer(id: string, choice: HandoffChoice): Promise<void> {
    const pending = props.vm.answer(id, choice);
    bump(); // show the submitting state
    const ok = await pending;
    bump();
    if (ok) props.onAnswered?.(id);
  }

  const handoffs = () => (gate(), props.vm.handoffs);

  return (
    <Show when={handoffs().length > 0}>
      <section data-testid="browser-handoffs" aria-label="Browser handoffs" class="mb-3">
        <For each={handoffs()}>
          {handoff => {
            const submitting = () => (gate(), props.vm.getState(handoff.id) === 'submitting');
            const error = () => (gate(), props.vm.getError(handoff.id));
            const measured = handoff.payload.extras?.handoff;
            return (
              <div
                class="mb-2 rounded-lg border border-amber-500/40 bg-amber-950/20 px-4 py-3"
                data-testid="browser-handoff-item"
                data-notification-id={handoff.id}
              >
                <div class="mb-2 flex flex-wrap items-center gap-2">
                  <span
                    class="h-2 w-2 flex-shrink-0 animate-pulse rounded-full bg-amber-400"
                    aria-hidden="true"
                  />
                  <span class="text-xs font-bold tracking-wider text-amber-300 uppercase">
                    BROWSER HANDOFF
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
                >
                  {handoff.payload.title}
                </p>
                <Show when={handoff.payload.body}>
                  {body => <p class="mb-1 text-xs break-words text-secondary">{body()}</p>}
                </Show>
                <Show when={measured?.site || measured?.profile}>
                  <p class="mb-2 text-xs text-muted" data-testid="browser-handoff-site">
                    {[measured?.site, measured?.profile ? `profile ${measured.profile}` : '']
                      .filter(Boolean)
                      .join(' · ')}
                  </p>
                </Show>
                <div class="flex flex-wrap gap-2">
                  <a
                    href={handoffViewUrl(handoff.id)}
                    target="_blank"
                    rel="noopener noreferrer"
                    class="rounded-lg border border-brand/40 bg-brand/20 px-3 py-1.5 text-sm font-medium text-primary hover:bg-brand/30"
                    data-testid="browser-handoff-open"
                  >
                    Open live page
                  </a>
                  <button
                    type="button"
                    disabled={submitting()}
                    onClick={() => void answer(handoff.id, 'done')}
                    class="cursor-pointer rounded-lg border border-green-500/40 bg-green-500/20 px-3 py-1.5 text-sm font-medium text-green-300 hover:bg-green-500/30 disabled:cursor-not-allowed disabled:opacity-50"
                    data-testid="browser-handoff-done"
                  >
                    Done
                  </button>
                  <button
                    type="button"
                    disabled={submitting()}
                    onClick={() => void answer(handoff.id, 'decline')}
                    class="cursor-pointer rounded-lg border border-bdr bg-surface-hover px-3 py-1.5 text-sm font-medium text-primary hover:bg-surface-active disabled:cursor-not-allowed disabled:opacity-50"
                    data-testid="browser-handoff-decline"
                  >
                    Decline
                  </button>
                </div>
                <Show when={error()}>
                  {message => (
                    <p
                      class="mt-2 text-xs text-red-300"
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
      </section>
    </Show>
  );
}
