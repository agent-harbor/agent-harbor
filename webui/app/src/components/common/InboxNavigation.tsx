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
 */

import { For, Show, createSignal, onCleanup, onMount } from 'solid-js';

import { liveExplanation } from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { useInbox } from '../../contexts/InboxContext';
import { InputRequiredIndicator } from './InputRequiredIndicator';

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
                <Show
                  when={inbox().items().length > 0}
                  fallback={<p class="px-3 py-2 text-xs text-muted">Nothing waits for you.</p>}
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
                          <span class="min-w-0 truncate">
                            {item.session.title ?? item.session.id}
                          </span>
                          <Show when={item.session.host}>
                            {host => <span class="ml-auto shrink-0 text-muted">{host()}</span>}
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
