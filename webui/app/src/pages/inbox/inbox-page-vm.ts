/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page's ViewModel (specs/WebUI-PRD.md, WINBOX-AREQ1): every
 * waiting item as a card in the browse page's card list, in the server's
 * order, the focused item (kept in the URL as `?item=<session id>`) in the
 * right sidebar, and the refresh rule.
 *
 * - **The order is the server's.** `GET /api/v1/inbox` orders the items (the
 *   next-item selector, Inbox-Prioritization.md); the page takes it through
 *   the app's {@link InboxNavigator}, as the bell does, and computes none.
 * - **Refreshed slowly.** The page reads the inbox when it opens, then every
 *   {@link INBOX_PAGE_REFRESH_MS} while the tab is visible, through the
 *   shared backed-off poll; while the tab is hidden it reads nothing, and
 *   coming back reads at once if the last read is a period old. A failed
 *   read doubles the wait, up to {@link INBOX_PAGE_BACKOFF_MAX_MS}; a read
 *   that answers (or Retry) brings the minute back.
 * - **Nothing moves under the reader.** A read updates the cards already
 *   shown in place (their explanation, priority, question), and marks a card
 *   whose item no longer waits; it never inserts, removes or reorders cards.
 *   New items, a changed order and the items that left are held, and counted
 *   by a quiet control at the top of the list ("2 new · order changed")
 *   that applies them. The focused card stays focused through it. An empty
 *   list takes a read as it comes (there is nothing to move).
 *
 * It reaches the world only through {@link InboxPageServices}.
 */

import { createMemo, createSignal, onCleanup, type Accessor } from 'solid-js';
import { isServer } from 'solid-js/web';
import type { InboxItem } from '@agent-harbor/rest-client';
import {
  InboxNavigator,
  type InboxDegradedServer,
  type InboxIndexing,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';

import { createBrowseShellVM } from '../../components/browse-page/browse-shell-vm';
import {
  cardListKey,
  moveSelection,
  type KeyOutcome,
} from '../../components/browse-page/card-list-keys';
import {
  startBackedOffPoll,
  type BackedOffPoll,
  type PollOutcome,
} from '../../lib/backed-off-poll';
import { inboxPageHref } from '../../lib/inbox-page-path';
import type { InboxPageServices } from './services';

/** How often the page reads the inbox while the tab is visible (WINBOX-AREQ1, "Refresh"). */
export const INBOX_PAGE_REFRESH_MS = 60_000;

/** The longest wait between reads while they keep failing (the minute, doubled, capped). */
export const INBOX_PAGE_BACKOFF_MAX_MS = 5 * 60_000;

/** A card as the page draws it: the item, and whether it still waits. */
export interface InboxCard {
  item: InboxItem;
  /** `false` once a read no longer lists it (answered, ended): shown until the order is applied. */
  waiting: boolean;
}

/** What a read changed that the page holds back until it is applied. */
export interface InboxPending {
  /** Items listed now that no card shows. */
  added: number;
  /** Whether the items both lists hold are in another order. */
  reordered: boolean;
  /** Cards whose items are no longer listed. */
  left: number;
}

/**
 * The cards for the order `shown` with the latest read `latest` applied in
 * place: each card's item replaced by its fresh copy (keyed by session), a
 * card no longer listed kept and marked; and what is held back.
 */
export function reconcileInbox(
  shown: readonly InboxItem[],
  latest: readonly InboxItem[],
): { cards: InboxCard[]; pending: InboxPending } {
  const fresh = new Map(latest.map(item => [item.session.id, item]));
  const shownIds = new Set(shown.map(item => item.session.id));
  const cards = shown.map(item => {
    const now = fresh.get(item.session.id);
    return now ? { item: now, waiting: true } : { item, waiting: false };
  });
  const stillShown = shown.filter(item => fresh.has(item.session.id)).map(i => i.session.id);
  const latestShown = latest.filter(item => shownIds.has(item.session.id)).map(i => i.session.id);
  return {
    cards,
    pending: {
      added: latest.filter(item => !shownIds.has(item.session.id)).length,
      reordered: stillShown.some((id, index) => latestShown[index] !== id),
      left: cards.filter(card => !card.waiting).length,
    },
  };
}

/** The control's text, or `null` when nothing is held ("2 new · order changed · 1 answered"). */
export function pendingLabel(pending: InboxPending): string | null {
  const parts = [
    ...(pending.added > 0 ? [`${pending.added} new`] : []),
    ...(pending.reordered ? ['order changed'] : []),
    ...(pending.left > 0 ? [`${pending.left} no longer waiting`] : []),
  ];
  return parts.length > 0 ? parts.join(' · ') : null;
}

const message = (error: unknown) =>
  error instanceof Error && error.message
    ? error.message
    : typeof error === 'string'
      ? error
      : 'unavailable';

const documentHidden = () =>
  typeof document !== 'undefined' && document.visibilityState === 'hidden';

export interface InboxPageOptions {
  /** The focused item's session id, from `?item=`. */
  item: Accessor<string | undefined>;
  /** The sidebars shown at first (a story's starting point); default both, none on a phone. */
  sidebars?: { left?: boolean; right?: boolean };
  /** The refresh period (tests); default {@link INBOX_PAGE_REFRESH_MS}. */
  refreshMs?: number;
  /** The longest wait while reads fail (tests); default {@link INBOX_PAGE_BACKOFF_MAX_MS}. */
  backoffMaxMs?: number;
}

/** Whether two lists of keys are the same keys in the same order. */
const sameKeys = (left: readonly string[], right: readonly string[]) =>
  left.length === right.length && left.every((key, index) => right[index] === key);

export function createInboxPageVM(services: InboxPageServices, opts: InboxPageOptions) {
  const now = services.now ?? (() => Date.now());
  const isHidden = services.isHidden ?? documentHidden;
  const refreshMs = opts.refreshMs ?? INBOX_PAGE_REFRESH_MS;
  const backoffMaxMs = Math.max(refreshMs, opts.backoffMaxMs ?? INBOX_PAGE_BACKOFF_MAX_MS);
  const navigator = new InboxNavigator(now);
  const shell = createBrowseShellVM(services, opts.sidebars ? { sidebars: opts.sidebars } : {});

  /** The order the cards show (applied), and the last read's. */
  const [shown, setShown] = createSignal<readonly InboxItem[]>([]);
  const [latest, setLatest] = createSignal<readonly InboxItem[]>([]);
  const [degraded, setDegraded] = createSignal<readonly InboxDegradedServer[]>([]);
  const [completeness, setCompleteness] = createSignal<InboxIndexing>({
    backfill: null,
    unknown: 0,
  });
  const [loaded, setLoaded] = createSignal(false);
  const [reading, setReading] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [lastReadAt, setLastReadAt] = createSignal<number | null>(null);
  // The countdowns ("cache warm, 3:12 left") follow the server's now.
  const [tick, setTick] = createSignal(now());

  let inFlight: Promise<void> | null = null;
  let disposed = false;
  let poll: BackedOffPoll | undefined;
  /** The poll's next read is Retry's: it reads whenever the last read was. */
  let forceNext = false;

  /** One read; `force` reads even when the last one is less than a period old. */
  const read = (force: boolean): Promise<void> => {
    if (inFlight) return inFlight;
    const last = lastReadAt();
    if (!force && last !== null && now() - last < refreshMs) return Promise.resolve();
    setReading(true);
    const run = async () => {
      try {
        const response = await services.readInbox();
        if (disposed) return;
        navigator.update(response);
        setLatest(navigator.items());
        setDegraded(navigator.degraded());
        setCompleteness(navigator.completeness());
        // An empty list (the first read, or nothing shown) takes the order at once.
        if (shown().length === 0) setShown(navigator.items());
        setLoaded(true);
        setError(null);
      } catch (cause) {
        // The last order stays on screen; the page says why it is not fresh.
        if (!disposed) setError(message(cause));
      } finally {
        if (!disposed) {
          setLastReadAt(now());
          setReading(false);
        }
      }
    };
    // Cleared after the assignment, even when the read fails at once.
    const pending = run().finally(() => {
      inFlight = null;
    });
    inFlight = pending;
    return pending;
  };

  if (!isServer) {
    poll = startBackedOffPoll({
      // No read while the tab is hidden; the poll's return to the front calls
      // again, and reads then if a period has passed. A read that answered
      // keeps the minute ('busy': the active cadence); a failed one counts as
      // quiet, which doubles the wait up to the ceiling, so a failing server
      // is not asked every minute.
      poll: async (): Promise<PollOutcome> => {
        if (isHidden()) return 'busy';
        const force = forceNext;
        forceNext = false;
        await read(force);
        return error() === null ? 'busy' : 'quiet';
      },
      activeMs: refreshMs,
      idleMs: backoffMaxMs,
      hiddenMs: refreshMs,
      isHidden,
    });
    const ticker = setInterval(() => setTick(now()), 1000);
    onCleanup(() => {
      disposed = true;
      poll?.stop();
      clearInterval(ticker);
    });
  }

  const reconciled = createMemo(() => reconcileInbox(shown(), latest()));
  const cards = () => reconciled().cards;
  // The same array while a read only updates the cards in place, so the list
  // does not re-run its reveal (which would scroll back to the focused card).
  const keys = createMemo(() => cards().map(card => card.item.session.id), [], {
    equals: sameKeys,
  });
  const cardFor = (key: string): InboxCard | undefined =>
    cards().find(card => card.item.session.id === key);

  const select = (key: string | undefined) =>
    services.navigate(inboxPageHref(key, services.scopeQuery?.() ?? {}), { replace: true });
  const move = (delta: number) => {
    const next = moveSelection(keys(), opts.item(), delta);
    if (next !== undefined && next !== opts.item()) select(next);
  };
  /** Focus a card and show its contents in the right sidebar. */
  const open = (key: string) => {
    if (key !== opts.item()) select(key);
    shell.showContents();
  };

  const onKey = (key: string, typing: boolean, columns = 1): KeyOutcome =>
    cardListKey(key, typing, columns, {
      move,
      open: () => {
        const item = opts.item();
        if (item) open(item);
        return !!item;
      },
      clear: () => {
        if (!opts.item()) return false;
        select(undefined);
        return true;
      },
    }) ?? null;

  const focused = () => {
    const key = opts.item();
    return key ? (cardFor(key) ?? null) : null;
  };

  return {
    ...shell,
    loaded,
    /** A read is in flight. */
    reading,
    /** Why the last read failed, or `null`. */
    error,
    /** The first read has not answered yet (nothing to show but skeletons). */
    loading: () => !loaded() && error() === null,
    /** The connected servers whose items are missing (DAPP-AREQ3 item 3). */
    degraded,
    completeness,
    cards,
    keys,
    cardFor,
    /** What the last reads changed that is held back. */
    pending: () => reconciled().pending,
    pendingLabel: () => pendingLabel(reconciled().pending),
    /** Shows the last read's order: new items in, the items that left out, the focus kept. */
    applyPending: () => setShown(latest()),
    /** Reads now (Retry), shows what it read, and brings the minute's cadence back. */
    refresh: async () => {
      if (poll && !isHidden()) {
        // Through the poll, so its cadence restarts from the minute.
        forceNext = true;
        poll.pollNow();
      }
      await read(true);
      setShown(latest());
    },
    /** When the last read finished (this browser's clock), or `null`. */
    lastReadAt,
    serverNow: () => {
      tick();
      return navigator.serverNow();
    },

    selected: opts.item,
    select,
    move,
    open,
    focused,
    /** Opens the item's session page (the task page). */
    openSession: (item: InboxItem) => services.openItem(item),
    /** The item's session page (the card's link, for a middle click or a new tab). */
    itemHref: (item: InboxItem) => {
      const query = new URLSearchParams(services.scopeQuery?.() ?? {}).toString();
      return `/tasks/${encodeURIComponent(item.session.id)}${query ? `?${query}` : ''}`;
    },
    /** Opens another session's page (one the changes sidebar names). */
    openSessionId: (sessionId: string) =>
      services.navigate(`/tasks/${encodeURIComponent(sessionId)}`),
    approveBudget: services.approveBudget,
    changes: services.changes,
    onKey,
  };
}

export type InboxPageVM = ReturnType<typeof createInboxPageVM>;
