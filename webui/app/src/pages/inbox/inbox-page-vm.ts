/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The inbox page's ViewModel (specs/WebUI-PRD.md, WINBOX-REQ1): every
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
 * - **Searched by tag or session** (WINBOX-REQ4; inbox-page.md INBP-14..18).
 *   The page's `?q=` is the search; the cards are the matching items, in the
 *   server's order, and `j` / `k`, Back / Next and the next card after an
 *   answer walk the matches only. A card that stops matching keeps its slot
 *   until the held read is applied ("1 no longer matching"); changing the
 *   search applies the last read's matches at once.
 *
 * It reaches the world only through {@link InboxPageServices}.
 */

import { createEffect, createMemo, createSignal, on, onCleanup, type Accessor } from 'solid-js';
import { isServer } from 'solid-js/web';
import type { InboxItem } from '@agent-harbor/rest-client';
import { format, t, tn } from '@agent-harbor/webui-shared/l10n';
import {
  InboxNavigator,
  inboxItemKey,
  type InboxDegradedServer,
  type InboxIndexing,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { inboxSearchMatcher } from '@agent-harbor/webui-shared/viewmodel/inbox-search';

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
import { inboxItemHref, inboxPageHref } from '../../lib/inbox-page-path';
import type { InboxPageServices } from './services';

/** How often the page reads the inbox while the tab is visible (WINBOX-REQ1, "Refresh"). */
export const INBOX_PAGE_REFRESH_MS = 60_000;

/** Where the viewer's Expand all / Collapse all choice is kept (INBP-9). */
export const INBOX_CARDS_STORAGE_KEY = 'ah.inbox.cards';

/** The longest wait between reads while they keep failing (the minute, doubled, capped). */
export const INBOX_PAGE_BACKOFF_MAX_MS = 5 * 60_000;

/** A card as the page draws it: the item, and whether it still waits. */
export interface InboxCard {
  item: InboxItem;
  /** `false` once a read no longer lists it (answered, ended): shown until the order is applied. */
  waiting: boolean;
  /**
   * `false` once its item, still waiting, no longer matches the search (an
   * agent changed its tags): shown until the order is applied (INBP-18).
   */
  matches: boolean;
}

/** What a read changed that the page holds back until it is applied. */
export interface InboxPending {
  /** Items listed now that no card shows. */
  added: number;
  /** Whether the items both lists hold are in another order. */
  reordered: boolean;
  /** Cards whose items are no longer listed. */
  left: number;
  /** Cards whose items still wait but no longer match the search (INBP-18). */
  unmatched: number;
}

/**
 * The cards for the order `shown` with the latest read `latest` applied in
 * place: each card's item replaced by its fresh copy (keyed by
 * {@link inboxItemKey}: its session, or its own id when no session raised it), a
 * card no longer listed kept and marked; and what is held back.
 */
export function reconcileInbox(
  shown: readonly InboxItem[],
  latest: readonly InboxItem[],
  /** Cards whose form has unsent input or the focus: they keep the item they show. */
  held: ReadonlySet<string> = new Set(),
  /** The search's matcher (WINBOX-REQ4); every item matches without one. */
  matches: (item: InboxItem) => boolean = () => true,
): { cards: InboxCard[]; pending: InboxPending } {
  const fresh = new Map(
    latest
      .filter(item => !held.has(inboxItemKey(item)))
      .map(item => [inboxItemKey(item), item] as const),
  );
  for (const item of latest) {
    if (held.has(inboxItemKey(item))) {
      const kept = shown.find(s => inboxItemKey(s) === inboxItemKey(item));
      fresh.set(inboxItemKey(item), kept ?? item);
    }
  }
  const shownIds = new Set(shown.map(item => inboxItemKey(item)));
  const cards = shown.map(item => {
    const now = fresh.get(inboxItemKey(item));
    return now
      ? { item: now, waiting: true, matches: matches(now) }
      : { item, waiting: false, matches: true };
  });
  const stillShown = shown.filter(item => fresh.has(inboxItemKey(item))).map(i => inboxItemKey(i));
  const latestShown = latest
    .filter(item => shownIds.has(inboxItemKey(item)))
    .map(i => inboxItemKey(i));
  return {
    cards,
    pending: {
      // Only a new item that matches is news while a search is active.
      added: latest.filter(item => !shownIds.has(inboxItemKey(item)) && matches(item)).length,
      reordered: stillShown.some((id, index) => latestShown[index] !== id),
      left: cards.filter(card => !card.waiting).length,
      unmatched: cards.filter(card => card.waiting && !card.matches).length,
    },
  };
}

/** The held new items' part of the control ("2 new"). */
function addedLabel(count: number): string {
  return format(tn('{$count} new', '{$count} new', { count }));
}

/** The part for the cards whose items left ("1 no longer waiting"). */
function leftLabel(count: number): string {
  return format(tn('{$count} no longer waiting', '{$count} no longer waiting', { count }));
}

/** The part for the cards that stopped matching the search ("1 no longer matching"). */
function unmatchedLabel(count: number): string {
  return format(tn('{$count} no longer matching', '{$count} no longer matching', { count }));
}

/** The control's text, or `null` when nothing is held ("2 new · order changed · 1 answered"). */
export function pendingLabel(pending: InboxPending): string | null {
  // Each part stands alone (the control lists them like badges).
  const parts = [
    ...(pending.added > 0 ? [addedLabel(pending.added)] : []),
    ...(pending.reordered ? [format(t`order changed`)] : []),
    ...(pending.left > 0 ? [leftLabel(pending.left)] : []),
    ...(pending.unmatched > 0 ? [unmatchedLabel(pending.unmatched)] : []),
  ];
  return parts.length > 0 ? parts.join(' · ') : null;
}

const message = (error: unknown) =>
  error instanceof Error && error.message
    ? error.message
    : typeof error === 'string'
      ? error
      : format(t({ comment: 'Why a read failed when no reason is known' })`unavailable`);

const documentHidden = () =>
  typeof document !== 'undefined' && document.visibilityState === 'hidden';

export interface InboxPageOptions {
  /** The focused item's key ({@link inboxItemKey}), from `?item=`. */
  item: Accessor<string | undefined>;
  /** The search, from `?q=` (WINBOX-REQ4); absent or blank: no search. */
  query?: Accessor<string | undefined>;
  /** The sidebars shown at first (a story's starting point); default both, none on a phone. */
  sidebars?: { left?: boolean; right?: boolean };
  /** The refresh period (tests); default {@link INBOX_PAGE_REFRESH_MS}. */
  refreshMs?: number;
  /** The longest wait while reads fail (tests); default {@link INBOX_PAGE_BACKOFF_MAX_MS}. */
  backoffMaxMs?: number;
}

/** The order a held read shows once applied: `latest`, with held cards that left kept in place. */
export function applyOrder(
  shown: readonly InboxItem[],
  latest: readonly InboxItem[],
  held: ReadonlySet<string>,
): InboxItem[] {
  const before = new Map(shown.map(item => [inboxItemKey(item), item] as const));
  // A held card keeps the copy it shows, wherever the new order puts it.
  const next = latest.map(item =>
    held.has(inboxItemKey(item)) ? (before.get(inboxItemKey(item)) ?? item) : item,
  );
  const listed = new Set(latest.map(item => inboxItemKey(item)));
  shown.forEach((item, index) => {
    if (held.has(inboxItemKey(item)) && !listed.has(inboxItemKey(item))) {
      next.splice(Math.min(index, next.length), 0, item);
    }
  });
  return next;
}

const readStorage = (storage: InboxPageServices['storage'], key: string): string | null => {
  try {
    return storage?.getItem(key) ?? null;
  } catch {
    return null;
  }
};
const writeStorage = (storage: InboxPageServices['storage'], key: string, value: string) => {
  try {
    storage?.setItem(key, value);
  } catch {
    // A blocked storage only forgets the choice.
  }
};

/** Whether two lists of keys are the same keys in the same order. */
const sameKeys = (left: readonly string[], right: readonly string[]) =>
  left.length === right.length && left.every((key, index) => right[index] === key);

export function createInboxPageVM(services: InboxPageServices, opts: InboxPageOptions) {
  const now = services.now ?? (() => Date.now());
  const isHidden = services.isHidden ?? documentHidden;
  const refreshMs = opts.refreshMs ?? INBOX_PAGE_REFRESH_MS;
  const backoffMaxMs = Math.max(refreshMs, opts.backoffMaxMs ?? INBOX_PAGE_BACKOFF_MAX_MS);
  const navigator = new InboxNavigator(now);
  /** The search as the URL holds it, and its matcher (`null`: no search). */
  const query = () => opts.query?.()?.trim() ?? '';
  const matcher = createMemo(() => inboxSearchMatcher(query()));
  const matches = (item: InboxItem) => matcher()?.(item) ?? true;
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

  // The cards' own state (WINBOX-REQ2/3): expanded or collapsed (the
  // toolbar's choice, remembered, and each card's own), answered, holding a
  // form the person is working in, peeking.
  const [expandAll, setExpandAll] = createSignal(
    readStorage(services.storage, INBOX_CARDS_STORAGE_KEY) !== 'collapsed',
  );
  const [expandedOwn, setExpandedOwn] = createSignal<ReadonlyMap<string, boolean>>(new Map());
  const [answered, setAnswered] = createSignal<ReadonlySet<string>>(new Set());
  const [held, setHeld] = createSignal<ReadonlySet<string>>(new Set());
  const [peek, setPeek] = createSignal<string | null>(null);
  /** The card whose first control takes the keyboard next (after an answer). */
  const [focusFormOf, setFocusFormOf] = createSignal<string | null>(null);
  const withKey = (set: ReadonlySet<string>, key: string, on: boolean) => {
    if (set.has(key) === on) return set;
    const next = new Set(set);
    if (on) next.add(key);
    else next.delete(key);
    return next;
  };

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
        if (shown().length === 0) setShown(navigator.items().filter(matches));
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

  const reconciled = createMemo(() => reconcileInbox(shown(), latest(), held(), matches));
  const cards = () => reconciled().cards;
  // The same array while a read only updates the cards in place, so the list
  // does not re-run its reveal (which would scroll back to the focused card).
  const keys = createMemo(() => cards().map(card => inboxItemKey(card.item)), [], {
    equals: sameKeys,
  });
  const cardFor = (key: string): InboxCard | undefined =>
    cards().find(card => inboxItemKey(card.item) === key);

  /** The page's query beside `item`: the request scope and the search. */
  const pageQuery = (q: string = query()) => ({
    ...(services.scopeQuery?.() ?? {}),
    ...(q ? { q } : {}),
  });
  const select = (key: string | undefined) =>
    services.navigate(inboxPageHref(key, pageQuery()), { replace: true });
  /**
   * The cards `j` / `k`, Back / Next and the next card after an answer walk:
   * every card, or with a search only those that match (a card that stopped
   * matching keeps its slot but is stepped over).
   */
  const walkKeys = createMemo(
    () =>
      cards()
        .filter(card => card.matches)
        .map(card => inboxItemKey(card.item)),
    [],
    { equals: sameKeys },
  );
  const move = (delta: number) => {
    const next = moveSelection(walkKeys(), opts.item(), delta);
    if (next !== undefined && next !== opts.item()) select(next);
  };
  /** The focused card's place among the cards walked, 0-based; -1 for none. */
  const placeOf = () => {
    const item = opts.item();
    return item === undefined ? -1 : walkKeys().indexOf(item);
  };
  /** Focus a card and show its contents in the right sidebar. */
  const open = (key: string) => {
    if (key !== opts.item()) select(key);
    // A collapsed card expands on a click (INBP-9).
    if (!isExpanded(key)) setExpanded(key, true);
    shell.showContents();
  };

  const onKey = (key: string, typing: boolean, columns = 1): KeyOutcome =>
    cardListKey(key, typing, columns, {
      move,
      // `/` focuses the search field (INBP-14).
      filter: true,
      // Enter moves the keyboard into the focused card's form (INBP-11),
      // expanding a collapsed card first.
      open: () => {
        const item = opts.item();
        if (!item) return false;
        if (!isExpanded(item)) setExpanded(item, true);
        return 'focus-card';
      },
      clear: () => {
        if (peek() !== null) {
          setPeek(null);
          return true;
        }
        if (!opts.item()) return false;
        select(undefined);
        return true;
      },
      peek: () => {
        const item = opts.item();
        if (!item) return false;
        setPeek(open => (open === item ? null : item));
        return true;
      },
    }) ?? null;

  /** Applies the last read, keeping the cards whose form is in use (INBP-5). */
  const applyHeld = () => {
    const keep = held();
    setShown(applyOrder(shown(), latest().filter(matches), keep));
    // An answered card leaves with the read that no longer lists it.
    const listed = new Set(latest().map(item => inboxItemKey(item)));
    setAnswered(set => new Set([...set].filter(key => listed.has(key) || keep.has(key))));
  };

  const isExpanded = (key: string) => expandedOwn().get(key) ?? expandAll();
  const setExpanded = (key: string, on: boolean) =>
    setExpandedOwn(own => new Map(own).set(key, on));
  /** The next card after `key` that still waits for an answer (and matches the search). */
  const nextOpen = (key: string) => {
    const list = walkKeys();
    const done = answered();
    for (let index = list.indexOf(key) + 1; index < list.length; index += 1) {
      if (!done.has(list[index]!)) return list[index];
    }
    return undefined;
  };

  const focused = () => {
    const key = opts.item();
    return key ? (cardFor(key) ?? null) : null;
  };

  // Changing the search is the person's own act: the last read's matches
  // show at once (INBP-18), the cards whose form is in use kept.
  createEffect(on(matcher, () => applyHeld(), { defer: true }));

  /**
   * Sets the search (`?q=`), keeping the focused item when it still matches.
   * With `focusFirst` (a pill, INBP-17) a focused item that does not match
   * gives way to the first waiting card that does.
   */
  const searchFor = (next: string, focusFirst: boolean) => {
    const q = next.trim();
    const keep = opts.item();
    const matcherFor = inboxSearchMatcher(q);
    const fits = (item: InboxItem) => matcherFor === null || matcherFor(item);
    const card = keep === undefined ? undefined : cardFor(keep);
    const stays = card !== undefined && fits(card.item);
    const first = focusFirst ? cards().find(c => c.waiting && fits(c.item)) : undefined;
    const focus = stays ? keep : first && inboxItemKey(first.item);
    services.navigate(inboxPageHref(focus, pageQuery(q)), { replace: true });
  };
  const setSearch = (next: string) => searchFor(next, false);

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
    applyPending: () => applyHeld(),
    /** Reads now (Retry), shows what it read, and brings the minute's cadence back. */
    refresh: async () => {
      if (poll && !isHidden()) {
        // Through the poll, so its cadence restarts from the minute.
        forceNext = true;
        poll.pollNow();
      }
      await read(true);
      applyHeld();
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

    /** The search as the URL holds it (`''`: none; WINBOX-REQ4). */
    search: query,
    /** Whether a search narrows the cards. */
    searchActive: () => matcher() !== null,
    setSearch,
    /** A pill's search (INBP-17): as `setSearch`, focusing the first match. */
    openSearch: (next: string) => searchFor(next, true),
    /** Clears the search: every card again (INBP-16). */
    clearSearch: () => setSearch(''),
    /** Whether an item matches the search (every item does without one). */
    matches,
    /** The cards walked by `j` / `k` and Back / Next. */
    walkKeys,
    /**
     * The focused card's place among the cards walked and their number
     * ("2 of 5 matching"); `index` 0 when no card is focused.
     */
    walkPosition: () => ({ index: placeOf() + 1, total: walkKeys().length }),
    /** Back / Next (INBP-15): the previous or next card walked; disabled at its end. */
    back: () => move(-1),
    next: () => move(1),
    canBack: () => placeOf() > 0,
    // With nothing focused (or the focused card stepped over), Next opens the
    // first card walked.
    canNext: () => {
      const place = placeOf();
      return place < 0 ? walkKeys().length > 0 : place < walkKeys().length - 1;
    },
    /**
     * A search no waiting item matches (INBP-16): the page shows the empty
     * match instead of cards. Not before the first read answers.
     */
    noMatches: () => loaded() && matcher() !== null && cards().length === 0,
    open,
    focused,
    /** Opens the item's page: its session's task page, or a note's Notes page. */
    openSession: (item: InboxItem) => services.openItem(item),
    /** The item's page (the card's link, for a middle click or a new tab; {@link inboxItemHref}). */
    itemHref: (item: InboxItem) => inboxItemHref(item, services.scopeQuery?.() ?? {}),
    /** Opens another session's page (one the changes sidebar names). */
    openSessionId: (sessionId: string) =>
      services.navigate(`/tasks/${encodeURIComponent(sessionId)}`),
    approveBudget: services.approveBudget,
    changes: services.changes,
    onKey,

    /** The per-kind reads and calls of the cards. */
    cardServices: services.cards ?? {},
    /** The toolbar's choice: every card expanded (default) or collapsed (INBP-9). */
    expandAll,
    /** Sets every card expanded or collapsed, and remembers it in this browser. */
    setExpandAll: (on: boolean) => {
      setExpandAll(on);
      setExpandedOwn(new Map());
      writeStorage(services.storage, INBOX_CARDS_STORAGE_KEY, on ? 'expanded' : 'collapsed');
    },
    isExpanded,
    /** Expands or collapses one card. */
    setExpanded,
    /** Whether the card's form was sent (it shows "Answered" until the next read applies). */
    isAnswered: (key: string) => answered().has(key),
    /**
     * The card's form was sent: it collapses to its "Answered" line, keeps its
     * slot, and the keyboard moves to the next waiting card's first control.
     */
    markAnswered: (key: string) => {
      setAnswered(set => withKey(set, key, true));
      setHeld(set => withKey(set, key, false));
      const next = nextOpen(key);
      if (next !== undefined) {
        select(next);
        setFocusFormOf(next);
      }
    },
    /** Undo: the answer was withdrawn, the form is the card's again. */
    unmarkAnswered: (key: string) => setAnswered(set => withKey(set, key, false)),
    /** The card holds a form with unsent input or the focus: a read does not replace it. */
    setHeld: (key: string, on: boolean) => setHeld(set => withKey(set, key, on)),
    isHeld: (key: string) => held().has(key),
    focusFormOf,
    /** The View moved the keyboard into the card's form. */
    formFocused: () => setFocusFormOf(null),
    /** The card whose peek is open (one at a time, WINBOX-REQ3). */
    peek,
    togglePeek: (key: string) => setPeek(open => (open === key ? null : key)),
    closePeek: () => setPeek(null),
  };
}

export type InboxPageVM = ReturnType<typeof createInboxPageVM>;
