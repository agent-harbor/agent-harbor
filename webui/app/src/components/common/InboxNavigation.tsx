/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * ‹ Prev and Next › beside the notifications bell
 * (specs/Inbox-Prioritization.md § "Navigation: Prev and Next beside the
 * Bell"; specs/WebUI-PRD.md, the Input Required Indicator). They replace the
 * Input Required Modal: Next opens the top item of the server's order on its
 * own page, Prev walks back through the items visited. The bell keeps its
 * counter and the two urgency levels (amber while an agent is stopped on the
 * operator, cyan for feedback only); clicking it lists the waiting items in a
 * dropdown, in the server's order, each opening its page.
 *
 * On a daemon connected to a hub the list is the merged inbox (DAPP-AREQ3
 * item 3, specs/Agent-Harbor-GUI.md): a hub item names its server, and a
 * server the daemon could not read is named, so an unreachable hub does not
 * look like an empty inbox.
 *
 * Neither does a read that is slow or failed: until the first order arrives,
 * and while a re-read takes longer than a few seconds, the bell says the inbox
 * is loading and for how long (a cold hub reads every session's history and
 * took minutes); a failed read says why and offers a retry
 * (issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org).
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';

import {
  inboxSessionLabel,
  liveExplanation,
  type InboxIndexing,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { useInbox, type InboxReadStatus } from '../../contexts/InboxContext';
import { InputRequiredIndicator } from './InputRequiredIndicator';

const buttonClass =
  'rounded px-2 py-1 font-mono text-xs text-secondary transition-colors hover:bg-surface-hover/50 hover:text-heading disabled:cursor-not-allowed disabled:opacity-40 focus-visible:ring-2 focus-visible:ring-cyan-400';

/** How long a re-read of an order already shown runs before the bell says so. */
export const SLOW_READ_MS = 3_000;

/** The read status line, or `null` when the order shown is current. */
export function readStatusText(
  status: InboxReadStatus,
  loaded: boolean,
  nowMs: number,
): { kind: 'loading' | 'failed'; text: string; hint?: string } | null {
  if (status.state === 'failed') {
    return { kind: 'failed', text: `The inbox could not be read: ${status.message}` };
  }
  if (status.state !== 'loading') return null;
  const elapsedMs = Math.max(0, nowMs - status.sinceMs);
  if (loaded && elapsedMs < SLOW_READ_MS) return null;
  const seconds = Math.floor(elapsedMs / 1000);
  const text = `Loading the inbox… ${seconds} s`;
  // The server gives no progress; after a while the hint says what the wait is.
  return seconds >= 10
    ? {
        kind: 'loading',
        text,
        hint: 'The server is reading every session’s history (after a restart this can take minutes).',
      }
    : { kind: 'loading', text };
}

/**
 * The line that says the order may be incomplete, or `null` when every
 * session's wait is known: the server is still building the wait state of
 * the sessions it had before it kept one, and the sessions not indexed yet
 * may wait without being listed (specs/REST-Service/API.md § Inbox,
 * `backfill` and `unknown`; specs/Session-Activity-States.md § The wait
 * state is kept per session).
 */
export function indexingText(indexing: InboxIndexing): string | null {
  const { backfill, unknown } = indexing;
  const sessions = (count: number) => (count === 1 ? '1 session' : `${count} sessions`);
  if (unknown > 0 && backfill) {
    return `${sessions(unknown)} not yet indexed (${backfill.done}/${backfill.total})`;
  }
  if (unknown > 0) return `${sessions(unknown)} not yet indexed`;
  if (backfill) return `Indexing sessions… ${backfill.done}/${backfill.total}`;
  return null;
}

export function InboxNavigation() {
  const inbox = useInbox();
  const [open, setOpen] = createSignal(false);
  let root: HTMLDivElement | undefined;

  onMount(() => {
    // A click elsewhere, or Escape, closes the list.
    const onPointer = (event: PointerEvent) => {
      if (open() && root && !root.contains(event.target as Node)) setOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') setOpen(false);
    };
    document.addEventListener('pointerdown', onPointer);
    document.addEventListener('keydown', onKey);
    onCleanup(() => {
      document.removeEventListener('pointerdown', onPointer);
      document.removeEventListener('keydown', onKey);
    });
  });

  return (
    <Show when={inbox}>
      {inbox => {
        const stopped = () =>
          inbox()
            .items()
            .filter(item => item.kind !== 'async_feedback').length;
        const feedback = () => inbox().items().length - stopped();
        const status = () =>
          readStatusText(inbox().readStatus(), inbox().loaded(), inbox().localNow());
        const indexing = () => (inbox().loaded() ? indexingText(inbox().completeness()) : null);
        const indexingLine = (where: 'bar' | 'list') => (
          <Show when={indexing()}>
            {text => (
              <span
                class={`text-xs text-muted ${where === 'list' ? 'block px-3 py-2' : 'max-w-[16rem] truncate px-1'}`}
                role="status"
                data-testid={`inbox-indexing${where === 'list' ? '-list' : ''}`}
                title="The inbox lists only the sessions whose wait is known; the server builds the others’ in the background."
              >
                {text()}
              </span>
            )}
          </Show>
        );
        const statusLine = (where: 'bar' | 'list') => (
          <Show when={status()}>
            {line => (
              <span
                class={`flex items-center gap-2 text-xs ${
                  line().kind === 'failed' ? 'text-amber-400' : 'text-muted'
                } ${where === 'list' ? 'px-3 py-2' : 'px-1'}`}
                role="status"
                data-testid={`inbox-read-${line().kind}${where === 'list' ? '-list' : ''}`}
                title={line().hint ?? line().text}
              >
                <span class={where === 'bar' ? 'max-w-[16rem] truncate' : ''}>{line().text}</span>
                <Show when={where === 'list' && line().hint}>
                  {hint => <span class="text-[11px] text-muted">{hint()}</span>}
                </Show>
                <Show when={line().kind === 'failed'}>
                  <button
                    type="button"
                    class={buttonClass}
                    onClick={() => inbox().refresh()}
                    data-testid={`inbox-retry${where === 'list' ? '-list' : ''}`}
                  >
                    Retry
                  </button>
                </Show>
              </span>
            )}
          </Show>
        );
        return (
          <div class="relative flex items-center gap-0.5" data-testid="inbox-navigation" ref={root}>
            <button
              type="button"
              class={buttonClass}
              disabled={!inbox().canPrev()}
              onClick={() => inbox().prev()}
              title="Previous visited item ([)"
              aria-label="Previous inbox item"
              data-testid="inbox-prev"
            >
              ‹ Prev
            </button>
            {statusLine('bar')}
            {indexingLine('bar')}
            <InputRequiredIndicator
              blockedCount={stopped()}
              feedbackCount={feedback()}
              onActivate={() => setOpen(value => !value)}
            />
            <button
              type="button"
              class={buttonClass}
              disabled={!inbox().canNext()}
              onClick={() => inbox().next()}
              title="Next item waiting for you (])"
              aria-label="Next inbox item"
              data-testid="inbox-next"
            >
              Next ›
            </button>
            <Show when={open()}>
              <div
                class="absolute right-0 top-full z-40 mt-1 max-h-[70vh] w-[28rem] max-w-[90vw] overflow-auto rounded-lg border border-bdr bg-surface-card p-1 shadow-xl"
                role="menu"
                aria-label="Waiting for you"
                data-testid="inbox-list"
              >
                {statusLine('list')}
                {indexingLine('list')}
                <For each={inbox().degraded()}>
                  {missing => (
                    <p
                      class="px-3 py-2 text-xs text-amber-400"
                      data-testid="inbox-list-degraded"
                      title={missing.reason}
                    >
                      {missing.server} could not be read: its items are not shown.
                    </p>
                  )}
                </For>
                <Show
                  when={inbox().items().length > 0}
                  fallback={
                    <Show
                      when={
                        inbox().degraded().length === 0 && inbox().loaded() && indexing() === null
                      }
                    >
                      <p class="px-3 py-2 text-xs text-muted">Nothing waits for you.</p>
                    </Show>
                  }
                >
                  <For each={inbox().items()}>
                    {item => (
                      <button
                        type="button"
                        role="menuitem"
                        class="flex w-full flex-col items-start gap-0.5 rounded px-3 py-2 text-left hover:bg-surface-hover/50"
                        data-testid="inbox-list-item"
                        data-session-id={item.session.id}
                        onClick={() => {
                          setOpen(false);
                          inbox().open(item);
                        }}
                      >
                        <span class="flex w-full min-w-0 items-baseline gap-2 text-xs text-primary">
                          <span class="font-mono text-muted">{item.position}.</span>
                          <span class="min-w-0 truncate" data-testid="inbox-list-item-label">
                            {inboxSessionLabel(item.session)}
                          </span>
                          <Show when={item.server}>
                            {server => (
                              <span
                                class="shrink-0 font-mono text-[11px] text-muted"
                                data-testid="inbox-list-item-server"
                              >
                                on {server()}
                              </span>
                            )}
                          </Show>
                        </span>
                        <span class="text-[11px] text-secondary">
                          {liveExplanation(item, inbox().serverNow())}
                        </span>
                        <Show when={item.question}>
                          {question => (
                            <span class="line-clamp-2 text-[11px] text-muted">{question()}</span>
                          )}
                        </Show>
                      </button>
                    )}
                  </For>
                </Show>
              </div>
            </Show>
          </div>
        );
      }}
    </Show>
  );
}
