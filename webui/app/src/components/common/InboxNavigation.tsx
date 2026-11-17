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
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';

import { inboxSessionLabel, liveExplanation } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { useInbox } from '../../contexts/InboxContext';
import { InputRequiredIndicator } from './InputRequiredIndicator';
import { BudgetPauseCard } from '../task-details/BudgetPauseCard';

const buttonClass =
  'rounded px-2 py-1 font-mono text-xs text-secondary transition-colors hover:bg-surface-hover/50 hover:text-heading disabled:cursor-not-allowed disabled:opacity-40 focus-visible:ring-2 focus-visible:ring-cyan-400';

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
                    <Show when={inbox().degraded().length === 0}>
                      <p class="px-3 py-2 text-xs text-muted">Nothing waits for you.</p>
                    </Show>
                  }
                >
                  <For each={inbox().items()}>
                    {item => (
                      <div data-testid="inbox-list-entry" data-kind={item.kind}>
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
                        {/* A budget pause is approved from the list too: the
                          one-click top-ups beside its item (the actions are
                          not inside the item's button). */}
                        <Show when={item.kind === 'budget_approval_required' && item.budget}>
                          <BudgetPauseCard
                            compact
                            sessionId={item.session.id}
                            item={item}
                            serverNowMs={inbox().serverNow()}
                            approve={request => inbox().approveBudget(item.session.id, request)}
                            onStale={() => inbox().refresh()}
                          />
                        </Show>
                      </div>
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
