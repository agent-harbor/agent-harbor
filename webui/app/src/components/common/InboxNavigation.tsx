/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The inbox's bell and Next in inbox
 * (specs/Inbox-Prioritization.md § "Navigation: Prev and Next beside the
 * Bell"; specs/WebUI-PRD.md, the Input Required Indicator). They replace the
 * Input Required Modal: Next opens the top item of the server's order on its
 * own page, Prev (Alt+[, no button) walks back through the items visited. The bell keeps its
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
 *
 * The pages put it at the left edge of their status bar (the operator,
 * 2026-11-19: "put the bell on the [left] edge of the status bar and show only
 * few shortcuts that follow it"), every page: it fits the bar's one line, and
 * the list opens upward, fixed to the viewport so the bar (which clips) does
 * not cut it, from the bell's left edge, and no taller than the room above
 * the bar. No top bar carries inbox controls.
 */

import {
  For,
  Show,
  createEffect,
  createSignal,
  onCleanup,
  onMount,
  useContext,
  type JSX,
} from 'solid-js';

import {
  anchoredPopupPosition,
  anchoredPopupStyle,
  followAnchor,
  type AnchoredPopupPosition,
} from '@agent-harbor/webui-shared/lib/popup-position';
import { barIconToneClass } from '@agent-harbor/webui-shared/components/task-details/bar-icon-button';
import {
  STATUS_BAR_CHIP_CLASS,
  StatusBarSlotContext,
} from '@agent-harbor/webui-shared/components/task-details/PageStatusBar';
import { Tooltip } from '@agent-harbor/webui-shared/components/common/Tooltip/Tooltip';
import {
  inboxSessionTitle,
  inboxSessionTooltip,
  liveExplanation,
  type InboxIndexing,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { useInbox, type InboxReadStatus } from '../../contexts/InboxContext';
import { InputRequiredIndicator } from '@agent-harbor/webui-shared/components/common/InputRequiredIndicator';
import { BudgetPauseCard } from '../task-details/BudgetPauseCard';
import { ShortcutButton } from '../layout/status-bar-shortcuts';

/** Whether the browser runs on macOS (its keys read ⌥, not Alt). */
const onMac = () =>
  typeof navigator !== 'undefined' && /mac/i.test(navigator.platform || navigator.userAgent);

/** The shortcut of an inbox step as the bar shows it: ⌥[ on macOS, Alt+[ elsewhere. */
export const keyLabel = (bracket: '[' | ']'): string => `${onMac() ? '⌥' : 'Alt+'}${bracket}`;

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

/** The status bar's own buttons (Retry): the bar's 12 px text. */
const compactButtonClass = `h-5 rounded-md border border-bdr-interactive bg-surface-hover px-1.5 text-xs leading-none disabled:opacity-40 ${barIconToneClass()}`;

/** The gap between the status bar and the list opened above it, and the list's margin from the viewport's edges. */
/** The list's width (POP-7). */
const LIST_WIDTH_PX = 448;

/**
 * The inbox as the status bar draws it, on every page (the page's bar's
 * `trailing`, or the frame's footer on a page with no bar): compact, its list
 * opening upward. There is one placement; no top bar carries inbox controls.
 */
export function StatusBarInbox(): JSX.Element {
  const inbox = useInbox();
  // In the frame's footer the page's `start` group, and with it the inbox
  // item strip ("Inbox · <reason> · 1 of 3"), shows only from 2xl.
  const inFooter = !!useContext(StatusBarSlotContext);
  const [open, setOpen] = createSignal(false);
  // The list is fixed to the viewport where the controls are when it opens.
  const [anchor, setAnchor] = createSignal<AnchoredPopupPosition>();
  let root: HTMLDivElement | undefined;
  const place = () => {
    if (!root) return;
    setAnchor(
      anchoredPopupPosition(root, LIST_WIDTH_PX, {
        side: 'above',
        bar: root.closest<HTMLElement>('footer, [role="contentinfo"]') ?? undefined,
      }),
    );
  };
  const toggle = () => {
    if (!open()) place();
    setOpen(value => !value);
  };
  const listStyle = (): JSX.CSSProperties | undefined => {
    const a = anchor();
    if (!a) return undefined;
    return anchoredPopupStyle(a);
  };

  // The fixed list follows the controls (the bar re-flows, the window resizes).
  createEffect(() => {
    if (open()) onCleanup(followAnchor(() => root, place));
  });

  onMount(() => {
    // A click elsewhere, or Escape, closes the list.
    const onPointer = (event: PointerEvent) => {
      if (open() && root && !root.contains(event.target as Node)) setOpen(false);
    };
    const onKey = (event: KeyboardEvent) => {
      // Consumed only when it closed something, so a page-level Escape (a
      // widened sidebar's narrowing) does not also act on the same press.
      if (event.key === 'Escape' && open()) {
        setOpen(false);
        event.preventDefault();
      }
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
                  line().kind === 'failed' ? 'text-status-waiting-text' : 'text-muted'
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
                    class={compactButtonClass}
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
        const waiting = () => inbox().items().length;
        // The item on screen and its place, when the strip would say "n of N".
        const compactPosition = () => {
          const place = inbox().arrivedByNavigation() ? inbox().position() : null;
          const current = inbox().current();
          if (!place || !current) return null;
          const explanation = liveExplanation(current, inbox().serverNow());
          return { ...place, explanation, reason: `Inbox · ${explanation}` };
        };
        // In the status bar Next has nothing to walk while nothing waits.
        const idle = () => waiting() === 0;
        const bell = () => (
          <InputRequiredIndicator
            blockedCount={stopped()}
            feedbackCount={feedback()}
            onActivate={toggle}
            open={open()}
            compact
          />
        );
        return (
          <div
            class="relative flex items-center gap-1.5 text-xs"
            data-testid="inbox-navigation"
            data-placement="above"
            ref={root}
          >
            {/* The status bar's group, at its left edge (the operator,
                  2026-11-19): the bell with its count, then "⌥] Next in inbox"
                  (Alt+] elsewhere), a button like every shortcut of the bar.
                  Prev has no button; Alt+[ still steps back (All shortcuts
                  lists it). */}
            {statusLine('bar')}
            {indexingLine('bar')}
            {bell()}
            {/* Below 2xl the footer hides the item strip, so the item's place
                ("1 of 3") is beside the bell, its reason in the tooltip (the
                operator, 2026-11-25). `2xl:hidden` is the strip's own
                breakpoint, so the two never show together. */}
            <Show when={inFooter && compactPosition()}>
              {place => (
                <span class="inline-flex 2xl:hidden" data-testid="inbox-position-compact">
                  <Tooltip content={place().reason} position="top" maxWidth="360px">
                    <span
                      class={`${STATUS_BAR_CHIP_CLASS} font-sans tabular-nums focus-ring `}
                      tabindex="0"
                      role="note"
                      aria-label={`Inbox item ${place().index} of ${place().total}: ${place().explanation}`}
                      data-testid="inbox-position-compact-label"
                    >
                      {place().index} of {place().total}
                    </span>
                  </Tooltip>
                </span>
              )}
            </Show>
            <ShortcutButton
              shortcut={{
                id: 'next-in-inbox',
                keys: keyLabel(']'),
                ariaKeys: 'Alt+]',
                label: 'Next in inbox',
                run: () => inbox().next(),
                enabled: () => !idle() && inbox().canNext(),
              }}
              testId="inbox-next"
            />
            <Show when={open()}>
              <div
                class="popup-surface fixed z-50 flex flex-col overflow-hidden"
                style={listStyle()}
                role="menu"
                aria-label="Waiting for you"
                data-testid="inbox-list"
              >
                {/* The rows scroll inside the frame, with a fade while more
                    are below (.popup-scroll). */}
                <div class="popup-scroll popup-list">
                  <h3 class="popup-section-label">Waiting for you</h3>
                  {statusLine('list')}
                  {indexingLine('list')}
                  <For each={inbox().degraded()}>
                    {missing => (
                      <p
                        class="px-3 py-2 text-xs text-status-waiting-text"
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
                        <p class="popup-item-meta px-2.5 py-1.5">Nothing waits for you.</p>
                      </Show>
                    }
                  >
                    <For each={inbox().items()}>
                      {item => (
                        <div data-testid="inbox-list-entry" data-kind={item.kind}>
                          <button
                            type="button"
                            role="menuitem"
                            class="popup-item flex-col items-start gap-0.5"
                            data-testid="inbox-list-item"
                            data-session-id={item.session.id}
                            onClick={() => {
                              setOpen(false);
                              inbox().open(item);
                            }}
                          >
                            <span class="flex w-full min-w-0 items-baseline gap-2">
                              <span class="w-5 shrink-0 text-right tabular-nums text-secondary">
                                {item.position}.
                              </span>
                              <span
                                class="min-w-0 truncate"
                                title={inboxSessionTooltip(item.session)}
                                data-testid="inbox-list-item-label"
                              >
                                {inboxSessionTitle(item.session)}
                              </span>
                              <Show when={item.server}>
                                {server => (
                                  <span
                                    class="popup-item-meta shrink-0 font-mono"
                                    data-testid="inbox-list-item-server"
                                  >
                                    on {server()}
                                  </span>
                                )}
                              </Show>
                            </span>
                            <span class="self-stretch pl-7 pr-1 text-xs text-secondary">
                              {liveExplanation(item, inbox().serverNow())}
                            </span>
                            <Show when={item.question}>
                              {question => (
                                <span class="popup-item-meta line-clamp-2 self-stretch pl-7 pr-1 [overflow-wrap:anywhere]">
                                  {question()}
                                </span>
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
              </div>
            </Show>
          </div>
        );
      }}
    </Show>
  );
}
