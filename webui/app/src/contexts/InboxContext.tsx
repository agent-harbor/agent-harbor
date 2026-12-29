/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * The inbox for the whole app (specs/Inbox-Prioritization.md § "Navigation:
 * Prev and Next beside the Bell"): the server's order, fetched from
 * `GET /api/v1/inbox`, and the operator's place in it.
 *
 * The order is fetched when the app opens, whenever the session list changes,
 * at the response's `nextChangeAt` (when a boost ends or a cache changes state
 * on its own), and after the operator changes a priority. There is no inbox
 * stream yet (Front-End-Surfaces FES-M13), so a newly waiting session shows
 * up with the session list's next refresh, within 30 s. The item on screen
 * is kept by {@link InboxNavigator}, so a fresh order never replaces it. A
 * one-second tick drives the countdowns.
 */

import { useLocation, useNavigate } from '@solidjs/router';
import { Effect } from 'effect';
import {
  createContext,
  createEffect,
  createSignal,
  on,
  onCleanup,
  onMount,
  useContext,
  type JSX,
} from 'solid-js';
import { isServer } from 'solid-js/web';

import type {
  ApproveBudgetRequest,
  ApproveBudgetResponse,
  InboxItem,
  SessionPriority,
} from '@agent-harbor/rest-client';
import { readSpendApprovalRefusal } from '@agent-harbor/rest-client';
import {
  approvalTarget,
  budgetItemFor,
} from '@agent-harbor/webui-shared/viewmodel/budget-approval-vm';
import {
  InboxNavigator,
  inboxItemKey,
  type InboxDegradedServer,
  type InboxIndexing,
  type NavigatorPlace,
} from '@agent-harbor/webui-shared/viewmodel/inbox-vm';
import { getLiveClock } from '@agent-harbor/webui-shared/services/clock';
import { apiClient } from '../lib/api';
import {
  followInboxHref,
  inboxItemHref,
  inboxNoteKeyOfPage,
  inboxPageHref,
  requestScopeQuery,
} from '../lib/inbox-page-path';
import { createViewingHeartbeat } from '../lib/viewing-heartbeat';
import { currentRequestScope } from '../state/live-store';
import { SessionContext } from './SessionContext';

export interface InboxContextValue {
  /** The server's order (re-read on every change). */
  items: () => readonly InboxItem[];
  /** The item on screen, if the operator is on an inbox item's page. */
  current: () => InboxItem | null;
  /** The connected servers whose items are missing (DAPP-AREQ3 item 3). */
  degraded: () => readonly InboxDegradedServer[];
  /**
   * How complete the server's wait state is: sessions not indexed yet may
   * wait without being listed (specs/REST-Service/API.md § Inbox).
   */
  completeness: () => InboxIndexing;
  /** The waiting item of `sessionId`, if it waits. */
  itemFor: (sessionId: string) => InboxItem | null;
  /** "2 of 5" for the item on screen ("2 of 3 matching" with a search active). */
  position: () => { index: number; total: number } | null;
  /**
   * The tab's inbox search (WINBOX-REQ4; specs/Inbox-Prioritization.md
   * § Searching the inbox): one per tab, shared by the bell's list, Prev /
   * Next and the inbox page, whose `?q=` sets it. `''` while none.
   */
  search: () => string;
  /** Whether a search narrows the list and Prev / Next. */
  searchActive: () => boolean;
  /** Sets the tab's search (`''` clears it). */
  setSearch: (query: string) => void;
  /**
   * Sets the tab's search and opens the inbox page on it with its first match
   * focused (`/inbox?item=…&q=…`; a pill, INBP-17).
   */
  openSearch: (query: string) => void;
  /**
   * Clears the tab's search; on the inbox page it also drops `?q=`, so the
   * page shows every card again (the bell's **Clear search**, WINBOX-REQ4).
   */
  clearSearch: () => void;
  /** The items matching the search, in the server's order (every item without one). */
  matching: () => readonly InboxItem[];
  /** Whether the operator arrived on this page through Prev / Next. */
  arrivedByNavigation: () => boolean;
  canNext: () => boolean;
  /** The session Next would open, so its page can be kept warm (TDP-AREQ1). */
  nextSessionId: () => string | null;
  /** The session Prev / Next is opening, until the page reaches it. */
  openingSessionId: () => string | null;
  /** The session Prev would open. */
  prevSessionId: () => string | null;
  canPrev: () => boolean;
  next: () => void;
  prev: () => void;
  /** Open `item` (from the bell's list): it becomes the item on screen. */
  open: (item: InboxItem) => void;
  /**
   * The task-details page focuses `sessionId`: it is on screen. (The Notes
   * page focusing a note is followed from the URL: its item's key.)
   */
  show: (sessionId: string) => void;
  /** The server's now, ticking once a second (countdowns read it). */
  serverNow: () => number;
  /** Change a session's priority and re-read the order; the level stored. */
  setPriority: (sessionId: string, priority: SessionPriority) => Promise<SessionPriority>;
  /** Re-read the order now. */
  refresh: () => void;
  /**
   * The `budget_approval_required` item holding `sessionId`'s budget pause:
   * its own, or the campaign's item it is a sibling in.
   */
  budgetItemFor: (sessionId: string) => InboxItem | null;
  /**
   * Approve a budget top-up for `sessionId`'s pause and resume every session
   * paused on it (specs/Spend-Circuit-Breakers.md § "Authority Check and
   * Audit Trail"), then re-read the order and the session list. A refusal
   * rejects with the client's error (`readSpendApprovalRefusal` reads it).
   */
  approveBudget: (
    sessionId: string,
    request: ApproveBudgetRequest,
  ) => Promise<ApproveBudgetResponse>;
  /**
   * How the last read of the order went: one in flight (since when, by
   * {@link InboxContextValue.localNow}'s clock), the last one failed (why), or
   * the order is current. A slow or failed read must not look like an empty
   * inbox (issues/2026-11-17-the-hub-inbox-is-empty-until-its-first-read-hydrates-every-session.org).
   */
  readStatus: () => InboxReadStatus;
  /** Whether any read has succeeded since the app opened. */
  loaded: () => boolean;
  /** This browser's now, ticking once a second (a pending read's age reads it). */
  localNow: () => number;
}

/** {@link InboxContextValue.readStatus}. */
export type InboxReadStatus =
  | { state: 'current' }
  | { state: 'loading'; sinceMs: number }
  | { state: 'failed'; message: string };

export const InboxContext = createContext<InboxContextValue>();

/** The page an item opens: its session's task-details page. */
export function inboxItemPath(item: InboxItem): string {
  // The page keeps the scope it was opened in (`org_id`, `project_id`).
  return inboxItemHref(item, requestScopeQuery());
}

/** The inbox page (WINBOX-REQ1), in the scope the current page was opened in. */
export function inboxPagePath(search = '', item?: string): string {
  const q = search.trim();
  return inboxPageHref(item, { ...requestScopeQuery(), ...(q ? { q } : {}) });
}

/** Where a page load carries the operator's place (per tab, per page load). */
const PLACE_KEY = 'ah.inbox.place';

interface SavedPlace {
  place: NavigatorPlace;
  /**
   * The item Prev / Next opened, so the page shows its position; `null` when
   * the item on screen was reached another way (the browser's Back, a link).
   */
  navigated: string | null;
}

function savePlace(navigator: InboxNavigator, navigated: string | null): void {
  try {
    const saved: SavedPlace = { place: navigator.place(), navigated };
    window.sessionStorage.setItem(PLACE_KEY, JSON.stringify(saved));
  } catch {
    // Storage unavailable: the next page starts a fresh inbox pass.
  }
}

/** The place the previous page saved, once: it is removed as it is read. */
function takePlace(): SavedPlace | null {
  try {
    const raw = window.sessionStorage.getItem(PLACE_KEY);
    window.sessionStorage.removeItem(PLACE_KEY);
    if (!raw) return null;
    const saved = JSON.parse(raw) as Partial<SavedPlace>;
    const place = saved.place;
    if (
      (typeof saved.navigated !== 'string' && saved.navigated !== null) ||
      !place ||
      !Array.isArray(place.visited) ||
      !Array.isArray(place.items)
    ) {
      return null;
    }
    return saved as SavedPlace;
  } catch {
    return null;
  }
}

/** Whether the last segment of `pathname` is the item `id` (as written in a URL, or decoded). */
function namesItem(pathname: string, id: string): boolean {
  const segment = pathname.replace(/\/+$/, '').split('/').pop() ?? '';
  if (segment === encodeURIComponent(id)) return true;
  try {
    return decodeURIComponent(segment) === id;
  } catch {
    return false;
  }
}

export function InboxProvider(props: { children: JSX.Element }) {
  // The session list, when the app has one: its changes re-read the order.
  // Without it (a shell rendered alone) the inbox still works on its own
  // timers and actions.
  const sessions = useContext(SessionContext);
  const navigate = useNavigate();
  const location = useLocation();
  const clock = getLiveClock();
  const readNow = () => Effect.runSync(clock.now);
  const navigator = new InboxNavigator(readNow);
  // The navigator is plain state; this version tells Solid it changed.
  const [version, setVersion] = createSignal(0);
  const [tick, setTick] = createSignal(readNow());
  const [navigated, setNavigated] = createSignal<string | null>(null);
  const [readStatus, setReadStatus] = createSignal<InboxReadStatus>({ state: 'current' });
  const [loaded, setLoaded] = createSignal(false);
  // A place saved by the page that loaded this one (Prev / Next between two
  // task pages): the item it opened is on screen.
  const saved = isServer ? null : takePlace();
  if (saved) {
    navigator.restore(saved.place);
    setNavigated(saved.navigated);
  }
  const changed = () => setVersion(value => value + 1);
  const read = <T,>(f: () => T): T => {
    version();
    return f();
  };

  let pending: Promise<void> | null = null;
  let again = false;
  let nextChangeTimer: ReturnType<typeof setTimeout> | undefined;
  // Set at unmount: a refresh still in flight then arms no timer.
  let disposed = false;
  // The session Prev / Next is opening, until its page reports it.
  const [opening, setOpening] = createSignal<string | null>(null);
  const refresh = () => {
    if (isServer || disposed) return;
    if (pending) {
      again = true;
      return;
    }
    setReadStatus({ state: 'loading', sinceMs: readNow() });
    pending = (async () => {
      try {
        // The page's scope, as the session list reads it.
        const response = await apiClient.getInbox(currentRequestScope());
        if (disposed) return;
        navigator.update(response);
        setLoaded(true);
        setReadStatus({ state: 'current' });
        changed();
        if (nextChangeTimer) clearTimeout(nextChangeTimer);
        if (response.nextChangeAt) {
          const wait = Date.parse(response.nextChangeAt) - navigator.serverNow();
          // At least a second, so a deadline the clocks disagree on does not
          // spin; at most a day, the timer's range.
          nextChangeTimer = setTimeout(refresh, Math.min(Math.max(wait, 1000), 86_400_000));
        }
      } catch (error) {
        // An inbox that cannot be read leaves the last order in place, and
        // says so, with a retry: the next session-list change tries again too.
        if (!disposed) {
          setReadStatus({
            state: 'failed',
            message: error instanceof Error && error.message ? error.message : String(error),
          });
        }
      } finally {
        pending = null;
        if (again) {
          again = false;
          refresh();
        }
      }
    })();
  };

  // The session list changes when sessions start, stop or park.
  createEffect(() => {
    sessions?.sessionsData();
    refresh();
  });

  // Off the task-details pages nothing is on screen. On them the page
  // reports the session it focuses ([`InboxContextValue.show`]): a task
  // route names a task, whose focused session the page resolves.
  // Only a change of the URL runs this (not a change of `opening`): pressing Next
  // sets `opening` while the URL still names the old item, and clearing it then
  // would drop the very page about to be shown (TDP-AREQ1).
  createEffect(
    on(
      () => [location.pathname, location.search] as const,
      ([pathname, search]) => {
        // The inbox page's `?q=` is the tab's search (INBP-14).
        if (pathname.replace(/\/+$/, '') === '/inbox') {
          const query = new URLSearchParams(search).get('q') ?? '';
          if (query !== navigator.search()) {
            navigator.setSearch(query);
            changed();
          }
        }
        const target = opening();
        const note = inboxNoteKeyOfPage(pathname, search);
        // The operator went somewhere other than the page Prev / Next opened.
        if (target !== null && !namesItem(pathname, target) && note !== target) {
          setOpening(null);
        }
        // The Notes page focused on a note shows that note's item: it is on
        // screen (the effect after [`show`]), like the session a task page shows.
        if (
          note === null &&
          !pathname.startsWith('/tasks/') &&
          navigator.currentSessionId() !== null
        ) {
          navigator.leave();
          setNavigated(null);
          changed();
        }
      },
    ),
  );

  const show = (sessionId: string) => {
    // While Prev / Next opens a page, the page being left may still report
    // its session; only the target counts until the page reaches it.
    if (opening() !== null) {
      if (sessionId !== opening()) return;
      setOpening(null);
    }
    if (sessionId === navigator.currentSessionId()) return;
    navigator.show(sessionId);
    if (navigated() !== sessionId) setNavigated(null);
    // Saved here too, not only by Prev / Next: the browser's Back moves the
    // place without them, and a reload must find the place the operator is
    // at, with every item Prev walks back through (Instant Next: "reload and
    // the browser's Back still open the same item").
    if (!isServer) savePlace(navigator, navigated());
    changed();
  };

  // The note the Notes page focuses is the item on screen, as the session a
  // task page reports is ([`show`]); a note no item stands for is not.
  createEffect(
    on(
      () => inboxNoteKeyOfPage(location.pathname, location.search),
      note => {
        if (note !== null) show(note);
      },
    ),
  );

  const go = (item: InboxItem | null) => {
    if (!item) return;
    const key = inboxItemKey(item);
    setOpening(key);
    setNavigated(key);
    changed();
    const path = inboxItemPath(item);
    // Always a router navigation (TDP-AREQ14): the task-details page is keyed
    // on its route id, so it builds a fresh page for the next session without
    // reloading the document, and the app-level state (the sessions sidebar's
    // list, this navigator) survives. A reload here restarted the sidebar from
    // empty on every press and aborted its list read. The place is still saved
    // so a page load (a refresh, a pasted link) can restore it.
    savePlace(navigator, key);
    // A connected server's note opens on its own hub, a document load.
    followInboxHref(path, navigate);
  };

  onMount(() => {
    const interval = Effect.runSync(clock.setInterval(() => setTick(readNow()), 1000));
    const stopKeys = listenForInboxKeys(step =>
      go(step === 'next' ? navigator.next() : navigator.prev()),
    );
    onCleanup(() => {
      Effect.runSync(clock.clearInterval(interval));
      disposed = true;
      stopKeys();
      if (nextChangeTimer) clearTimeout(nextChangeTimer);
    });
  });

  const value: InboxContextValue = {
    items: () => read(() => navigator.items()),
    current: () => read(() => navigator.current()),
    degraded: () => read(() => navigator.degraded()),
    completeness: () => read(() => navigator.completeness()),
    itemFor: sessionId =>
      read(() => navigator.items().find(item => item.session?.id === sessionId) ?? null),
    position: () => read(() => navigator.position()),
    search: () => read(() => navigator.search()),
    searchActive: () => read(() => navigator.searchActive()),
    setSearch: query => {
      navigator.setSearch(query);
      changed();
    },
    matching: () => read(() => navigator.matching()),
    openSearch: query => {
      navigator.setSearch(query);
      changed();
      const first = navigator.matching()[0];
      navigate(inboxPagePath(query, first ? inboxItemKey(first) : undefined));
    },
    clearSearch: () => {
      navigator.setSearch('');
      changed();
      // On the inbox page `?q=` is the search: drop it too, keeping the rest of
      // the URL (the focused item, the request scope).
      if (location.pathname.replace(/\/+$/, '') === '/inbox') {
        const params = new URLSearchParams(location.search);
        if (params.has('q')) {
          params.delete('q');
          const rest = params.toString();
          navigate(`${location.pathname}${rest ? `?${rest}` : ''}`, { replace: true });
        }
      }
    },
    arrivedByNavigation: () =>
      read(() => navigated() !== null && navigated() === navigator.currentSessionId()),
    canNext: () => read(() => navigator.peekNext() !== null),
    openingSessionId: () => opening(),
    nextSessionId: () => read(() => navigator.peekNext()?.session?.id ?? null),
    prevSessionId: () => read(() => navigator.peekPrev()?.session?.id ?? null),
    canPrev: () => read(() => navigator.canPrev()),
    next: () => go(navigator.next()),
    prev: () => go(navigator.prev()),
    open: item => {
      navigator.show(inboxItemKey(item));
      go(item);
    },
    show,
    serverNow: () => {
      tick();
      return read(() => navigator.serverNow());
    },
    setPriority: async (sessionId, priority) => {
      const session = await apiClient.updateSessionPriority(
        sessionId,
        priority,
        currentRequestScope(),
      );
      sessions?.requestSessionsRefresh();
      refresh();
      return session.priority ?? priority;
    },
    refresh,
    budgetItemFor: sessionId => read(() => budgetItemFor(navigator.items(), sessionId) ?? null),
    approveBudget: async (sessionId, request) => {
      const item = budgetItemFor(navigator.items(), sessionId);
      const target = approvalTarget(item, sessionId);
      const done = () => {
        sessions?.requestSessionsRefresh();
        refresh();
      };
      try {
        // A campaign's pause of several sessions is approved on the campaign
        // (`POST /tasks/{taskId}/approve-budget`), which resumes them all.
        const response =
          target.kind === 'task'
            ? await apiClient.approveTaskBudget(target.taskId, request, currentRequestScope())
            : await apiClient.approveSessionBudget(
                target.sessionId,
                request,
                currentRequestScope(),
              );
        done();
        return response;
      } catch (error) {
        // The campaign's sessions stand on more than one ceiling: this
        // session's pause is still approvable on its own, which resumes the
        // sessions paused on the same ceiling.
        if (
          target.kind === 'task' &&
          readSpendApprovalRefusal(error).code === 'spend_approval_ambiguous'
        ) {
          const response = await apiClient.approveSessionBudget(
            sessionId,
            request,
            currentRequestScope(),
          );
          done();
          return response;
        }
        throw error;
      }
    },
    readStatus,
    loaded,
    localNow: () => tick(),
  };

  // The item on screen holds its place with the Manager while the tab is
  // visible: the viewing heartbeat (specs/Manager-Agent.md § The evaluation
  // scheduler, "What holds an item: viewer heartbeats"). The task page and the
  // item reached from the bell's list are both "the item on screen".
  if (!isServer) {
    const viewing = createViewingHeartbeat(sessionId => apiClient.putSessionViewing(sessionId));
    createEffect(() => viewing.show(value.current()?.session?.id ?? null));
    onCleanup(() => viewing.stop());
  }

  return <InboxContext.Provider value={value}>{props.children}</InboxContext.Provider>;
}

/** The inbox, inside {@link InboxProvider}; `undefined` outside it. */
export function useInbox(): InboxContextValue | undefined {
  return useContext(InboxContext);
}

/** Whether `target` takes typed text (the keys must not steal from it). */
/**
 * The inbox step a key press asks for: Alt+] Next and Alt+[ Prev, by the
 * physical key (BracketRight, BracketLeft), so Option+] works on macOS. Any
 * other modifier, or another key: none.
 */
export function inboxStepForKey(
  event: Pick<KeyboardEvent, 'altKey' | 'ctrlKey' | 'metaKey' | 'code'>,
): 'next' | 'prev' | null {
  if (!event.altKey || event.ctrlKey || event.metaKey) return null;
  if (event.code === 'BracketRight') return 'next';
  if (event.code === 'BracketLeft') return 'prev';
  return null;
}

/**
 * Alt+[ and Alt+] walk the inbox, in a text field too (the operator,
 * 2026-11-19): matched on the physical key (`event.code`), as on macOS
 * Option+[ types a quote character, not `[`. A keydown on the window gets the
 * presses that bubble up from inputs; the default (the character the field
 * would type) is prevented. One step per press: a held key does not race
 * through the inbox. The inbox provider and the stories' stand-in inbox both
 * listen through this. Returns the detach.
 */
export function listenForInboxKeys(step: (step: 'next' | 'prev') => void): () => void {
  const onKey = (event: KeyboardEvent) => {
    const which = inboxStepForKey(event);
    if (!which || event.defaultPrevented) return;
    event.preventDefault();
    if (event.repeat) return;
    step(which);
  };
  window.addEventListener('keydown', onKey);
  return () => window.removeEventListener('keydown', onKey);
}

export function isTextEntry(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable) return true;
  const tag = target.tagName;
  if (tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (tag !== 'INPUT') return false;
  const type = (target as HTMLInputElement).type;
  return !['button', 'checkbox', 'radio', 'submit', 'reset', 'range', 'color'].includes(type);
}
