/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar's ViewModel (specs/WebUI-PRD.md, WHOME-AREQ2/3): ONE
 * sidebar, which the home page and the task page both render (operator,
 * 2026-11-18: "There is only one sidebar, both pages should get the same").
 * It reads the workspace tree (conversations, the active branches with their
 * plans and sessions, history) while its page is on screen, follows the
 * sessions on the lifecycle feed and polls the rest slowly (OBS-M16), and
 * keeps which rows show their nested sessions, the History group's search,
 * and the progress popup. The only per-page input is what is selected:
 * the open conversation on the home page, the current session on the task page.
 *
 * Widening (the operator, 2026-11-18): "gradual resizing of the sessions
 * sidebar turns it into a card grid similar to the current dashboard". The
 * View reports the sidebar's width; from {@link CARD_MIN_WIDTH} up its rows are
 * the dashboard's session cards (and initiative, conversation and history
 * cards in the same frame), in more columns as it grows. Maximizing it (the
 * page's sidebar toggle, double-clicked) widens it in place: it never navigates.
 */

import {
  createEffect,
  createMemo,
  createSignal,
  on,
  onCleanup,
  untrack,
  type Accessor,
} from 'solid-js';
import { createStore, reconcile } from 'solid-js/store';

import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

import {
  emptyHistoryFacets,
  type HistoryFacets,
} from '@agent-harbor/webui-shared/lib/history-completion';
import {
  historyQueryToRestParams,
  parseHistoryQuery,
} from '@agent-harbor/webui-shared/lib/history-query';
import {
  addHistoryQueryFilterValue,
  historyQueryAdmitsLocalCodingSession,
} from '@agent-harbor/webui-shared/lib/history-query-edit';

import type { SessionLifecycleEvent } from '@agent-harbor/rest-client';

import { POLL_HIDDEN_MS, startBackedOffPoll } from '../../lib/backed-off-poll';
import { sortByLastActivity } from '../../lib/chat-history-time';
import type { LifecycleFeedListener } from '../../lib/session-lifecycle-feed';
import type { StepUpRequirement } from '../../lib/data-access';
import { HOME_PATH, INITIATIVES_SHOWN, conversationPath } from '../../pages/home/config';
import {
  buildHomeTree,
  calmBranchOrder,
  type BranchOrderState,
  type HomeTree,
  type SessionNode,
} from '../../pages/home/home-tree';
import {
  HistoryReadRefused,
  type ChatHistorySessionItemDto,
} from '../../pages/task-details/history-types';
import type { SessionInfo } from '@agent-harbor/webui-shared/viewmodel/session-breadcrumbs-vm';
import { staleMessage } from '../../viewmodel/session-list-state-vm';
import type { ConversationSummary, Initiative, TreeSession } from '../../pages/home/types';
import type { SessionCardServicesOverride } from '../../contexts/SessionCardServicesContext';
import { createFleetPulseVM } from '../fleet-pulse/fleet-pulse-vm';
import type { ProgressTarget, WorkspaceSidebarServices } from './workspace-sidebar-services';
import {
  applyLifecycleChange,
  flattenSessions,
  initiativeSessions,
  sessionCardRecord,
  sessionInfos,
  type ProgressPlan,
} from './workspace-tree';

/**
 * From this width (px) up the sidebar shows cards instead of rows: two columns
 * from here (about 640), three from 900, four from 1200 (the View's container
 * queries, which match it).
 */
export const CARD_MIN_WIDTH = 600;

/** What the page has open: the sidebar highlights it. */
export type SidebarSelection =
  | { kind: 'new' }
  | { kind: 'conversation'; id: string }
  | { kind: 'session'; id: string }
  | null;

export interface WorkspaceSidebarOptions {
  selection: Accessor<SidebarSelection>;
  /**
   * The sidebar is at the full width (its rows reflow into cards): the page's
   * layout. Absent (the sidebar alone), the ViewModel keeps it.
   */
  fullWidth?: Accessor<boolean>;
  /** The sidebar's page is on screen: only then does it read (a warm task page does not). */
  active?: Accessor<boolean>;
  /** Rows whose sub-tree starts collapsed (their sub-session count's key; a story's). */
  initialCollapsed?: readonly string[];
}

/** One entry of the History group. */
export type HistoryRow =
  | { kind: 'session'; node: SessionNode }
  | { kind: 'entry'; item: ChatHistorySessionItemDto };

/** Why the History group's list may be out of date, or cannot be read. */
export type HistoryNotice =
  | { kind: 'sign-in' }
  | { kind: 'step-up'; requirement: StepUpRequirement }
  | { kind: 'stale'; message: string };

/** The progress popup's contents. */
export interface ProgressPopup {
  title: string;
  plan: ProgressPlan | null;
  sessions: SessionInfo[];
}

/** The search box's query settles this long after the last keystroke. */
const QUERY_DEBOUNCE_MS = 200;
/** A history list read this recently with the same query is not read again. */
const HISTORY_MAX_AGE_MS = 60_000;

/** A session the lifecycle feed names that the tree lacks is read this long after the change. */
export const MISSING_SESSION_DEBOUNCE_MS = 300;
/** The first lists wait this long at most for the session list, to paint together. */
const FIRST_PAINT_WAIT_MS = 1_500;
/** More unknown sessions than this at once re-read the list instead of each. */
const MISSING_SESSIONS_MAX = 20;

const message = (error: unknown) => (error instanceof Error ? error.message : String(error));

/**
 * A failed tree read, as the sidebar says it (LSB-26): what could not be read
 * (`title`), the reason in words (`summary`: "Server error 500") and the raw
 * failure (`detail`: the request and its status, for a tooltip).
 */
export interface TreeReadError {
  title: string;
  summary: string;
  detail: string;
  /** The lists that could not be read. */
  failed: ReadonlySet<'conversations' | 'initiatives' | 'sessions'>;
}

const TREE_READS = ['conversations', 'initiatives', 'sessions'] as const;
/**
 * The error's title when some of the lists failed, keyed by the failed lists
 * in `TREE_READS` order (all three failed: "Couldn't load the sidebar").
 */
const TREE_READ_TITLES: Record<string, Msg> = {
  conversations: t`Couldn't load conversations`,
  initiatives: t`Couldn't load active branches`,
  sessions: t`Couldn't load sessions`,
  'conversations,initiatives': t`Couldn't load conversations or active branches`,
  'conversations,sessions': t`Couldn't load conversations or sessions`,
  'initiatives,sessions': t`Couldn't load active branches or sessions`,
};

function treeReadError(results: PromiseSettledResult<unknown>[]): TreeReadError | undefined {
  const failed = TREE_READS.filter((_, i) => results[i]?.status === 'rejected');
  if (failed.length === 0) return undefined;
  const reasons = results.flatMap(r => (r.status === 'rejected' ? [message(r.reason)] : []));
  const detail = reasons.join('\n');
  const status = /\b([45]\d\d)\b/.exec(reasons[0] ?? '')?.[1];
  return {
    title: format(
      failed.length === TREE_READS.length
        ? t`Couldn't load the sidebar`
        : (TREE_READ_TITLES[failed.join(',')] ?? t`Couldn't load the sidebar`),
    ),
    summary: status
      ? format(t({ comment: 'status is an HTTP status code such as 500' })`Server error ${status}`)
      : format(t`The server did not answer.`),
    detail,
    failed: new Set(failed),
  };
}

export function createWorkspaceSidebarVM(
  services: WorkspaceSidebarServices,
  options: WorkspaceSidebarOptions,
) {
  const active = options.active ?? (() => true);
  const fullWidth = options.fullWidth ?? (() => false);
  /** The sidebar's width as the View measured it (0 until measured). */
  const [width, setWidth] = createSignal(0);
  /** A session card's notice (a refused Stop, a copied share link). */
  const [notice, setNotice] = createSignal<{ kind: 'success' | 'error'; message: string } | null>(
    null,
  );
  /** The fleet pulse (the top row's strip and its dialog), when the page wires it. */
  const fleet = services.fleet ? createFleetPulseVM(services.fleet) : undefined;
  const cardServices: SessionCardServicesOverride = {
    subscribe: services.cards.events,
    diffSession: services.cards.diffSession,
    createShare: services.cards.createShare,
  };

  const [conversations, setConversations] = createSignal<ConversationSummary[]>();
  const [initiatives, setInitiatives] = createSignal<Initiative[]>();
  const [sessions, setSessions] = createSignal<TreeSession[]>();
  const [loaded, setLoaded] = createSignal(false);
  const [error, setError] = createSignal<TreeReadError>();

  // The rows whose sub-tree is collapsed (every row starts expanded).
  const [collapsed, setCollapsed] = createSignal<ReadonlySet<string>>(
    new Set(options.initialCollapsed ?? []),
  );
  const [historyOpen, setHistoryOpen] = createSignal(false);
  const [allInitiatives, setAllInitiatives] = createSignal(false);
  const urlQuery = services.urlQuery;
  const [query, setQuery] = createSignal(urlQuery?.read() ?? '');
  const [settledQuery, setSettledQuery] = createSignal(query());
  const [facets, setFacets] = createSignal<HistoryFacets>(emptyHistoryFacets());
  const [historyGeneration, setHistoryGeneration] = createSignal(0);
  const [stepUpDismissed, setStepUpDismissed] = createSignal(false);
  const [progress, setProgress] = createSignal<ProgressPopup | null>(null);

  // The tree's reads (OBS-M16). Conversations and initiatives have no feed:
  // they are read on show and then on the slow, backed-off poll. The
  // sessions are read once on show and on the lifecycle feed's `resync`, and
  // its changes are applied to the rows in place; only while the feed is
  // down are they polled too. Nothing is read while the tab is hidden or the
  // page is off screen.
  const now = () => Date.now();
  const hidden = () => typeof document !== 'undefined' && document.visibilityState === 'hidden';
  const readsAllowed = () => active() && !hidden();
  const pollMs = services.pollMs;
  const stale = (last: number) => last === 0 || (pollMs > 0 && now() - last >= pollMs);

  const results: Partial<Record<(typeof TREE_READS)[number], PromiseSettledResult<unknown>>> = {};
  const settled: PromiseSettledResult<unknown> = { status: 'fulfilled', value: undefined };
  const showError = () => setError(treeReadError(TREE_READS.map(name => results[name] ?? settled)));
  let listsAnswered = false;
  let sessionsAnswered = false;
  // The tree stops showing its lists as loading once each has answered, one
  // way or the other (the error says which failed).
  const answered = () => {
    if (listsAnswered && sessionsAnswered) setLoaded(true);
  };

  /** Optimistically inserted conversations not yet returned by `listConversations()`. */
  const optimisticConversations = new Map<string, ConversationSummary>();
  /** Optimistically inserted sessions not yet returned by `listSessions()`. */
  const optimisticSessions = new Map<string, TreeSession>();

  const mergeConversations = (fetched: ConversationSummary[]): ConversationSummary[] => {
    const known = new Set(fetched.map(c => c.id));
    for (const id of known) optimisticConversations.delete(id);
    if (optimisticConversations.size === 0) return fetched;
    return [...optimisticConversations.values(), ...fetched];
  };

  const mergeSessions = (fetched: TreeSession[]): TreeSession[] => {
    const known = new Set(fetched.map(s => s.id));
    for (const id of known) optimisticSessions.delete(id);
    if (optimisticSessions.size === 0) return fetched;
    return [...[...optimisticSessions.values()].filter(s => !removed.has(s.id)), ...fetched];
  };

  // A lists read applies only if no later one started meanwhile: a slow read
  // must not undo what a later read brought.
  let listsSeq = 0;
  let lastListsRead = 0;
  // The first paint waits for the session list (at most FIRST_PAINT_WAIT_MS),
  // so the tree does not draw its conversations and plans first and then
  // jump as the sessions arrive.
  let firstSessions!: () => void;
  const firstSessionsAnswered = new Promise<void>(resolve => (firstSessions = resolve));
  const readLists = async () => {
    const seq = ++listsSeq;
    lastListsRead = now();
    const [c, i] = await Promise.allSettled([
      services.tree.listConversations(),
      services.tree.listInitiatives(),
    ]);
    if (!sessionsAnswered) {
      let timer: ReturnType<typeof setTimeout> | undefined;
      await Promise.race([
        firstSessionsAnswered,
        new Promise<void>(resolve => (timer = setTimeout(resolve, FIRST_PAINT_WAIT_MS))),
      ]);
      clearTimeout(timer);
    }
    listsAnswered = true;
    answered();
    if (seq !== listsSeq) return;
    results.conversations = c;
    results.initiatives = i;
    if (c.status === 'fulfilled') setConversations(mergeConversations(c.value));
    if (i.status === 'fulfilled') setInitiatives(i.value);
    showError();
  };

  // The lifecycle feed: up (the sessions follow it), down (they are polled),
  // or not known yet. Without a feed it is always down.
  const lifecycle = services.lifecycle;
  let feedUp: boolean | undefined = lifecycle ? undefined : false;
  /** A `resync` (or a failed read) asked for the session list while it could not be read. */
  let sessionsWanted = !lifecycle;

  // Changes that arrive while the list is being read wait for it, then apply in order.
  let queued: SessionLifecycleEvent[] | undefined;
  let sessionsRead: Promise<void> | undefined;
  let sessionsAgain = false;
  let lastSessionsRead = 0;
  const readSessions = (): Promise<void> => {
    if (sessionsRead) {
      sessionsAgain = true;
      return sessionsRead;
    }
    sessionsRead = (async () => {
      do {
        sessionsAgain = false;
        sessionsWanted = false;
        lastSessionsRead = now();
        queued = [];
        const [s] = await Promise.allSettled([services.tree.listSessions()]);
        const pending = queued;
        queued = undefined;
        sessionsAnswered = true;
        firstSessions();
        results.sessions = s;
        if (s.status === 'fulfilled') {
          // The list replaces the rows; a removed session is not looked up any more.
          missing.clear();
          setSessions(mergeSessions(s.value));
        }
        for (const event of pending) applyChange(event);
        answered();
        showError();
      } while (sessionsAgain);
    })().finally(() => (sessionsRead = undefined));
    return sessionsRead;
  };

  // Sessions a change names that the tree does not hold: each is read once
  // (`GET /api/v1/sessions/{id}`), a short while after the change, together
  // with the others named meanwhile; and conversations and initiatives are
  // re-read once with them, since a new session may belong to a branch's plan
  // or a conversation's fork. Many at once read the list instead.
  const missing = new Set<string>();
  let missingTimer: ReturnType<typeof setTimeout> | undefined;
  const lookUpMissing = async (lists = true) => {
    missingTimer = undefined;
    if (missing.size === 0) return;
    if (!readsAllowed()) return; // When shown: `catchUp`.
    const ids = [...missing];
    missing.clear();
    if (lists) void readLists();
    const getSession = services.tree.getSession;
    if (!getSession || ids.length > MISSING_SESSIONS_MAX) {
      await readSessions();
      return;
    }
    const found = await Promise.allSettled(ids.map(id => getSession(id)));
    const fetched = new Map<string, TreeSession>();
    let failed = false;
    found.forEach(result => {
      if (result.status === 'fulfilled') fetched.set(result.value.id, result.value);
      // A session removed meanwhile answers 404: it is simply not shown.
      else if ((result.reason as { status?: unknown } | undefined)?.status !== 404) failed = true;
    });
    if (fetched.size > 0) {
      const rows = sessions() ?? [];
      const known = new Set(rows.map(s => s.id));
      setSessions([
        // A later read of a row the tree took meanwhile is the newer one.
        ...rows.map(s => fetched.get(s.id) ?? s),
        ...[...fetched.values()].filter(s => !known.has(s.id) && !removed.has(s.id)),
      ]);
    }
    if (failed) void readSessions();
  };
  const lookUp = (id: string) => {
    missing.add(id);
    missingTimer ??= setTimeout(() => void lookUpMissing(), MISSING_SESSION_DEBOUNCE_MS);
  };
  /** Sessions removed since they were named, so a late lookup does not bring them back. */
  const removed = new Set<string>();

  /** One lifecycle change, applied to the rows in place. */
  const applyChange = (event: SessionLifecycleEvent) => {
    if (queued) {
      queued.push(event);
      return;
    }
    const rows = sessions();
    // Nothing read yet: the first read brings the session as it is now.
    if (!rows) return;
    const id = event.sessionId;
    const index = rows.findIndex(s => s.id === id);
    if (event.kind === 'session_removed') {
      missing.delete(id);
      optimisticSessions.delete(id);
      removed.add(id);
      if (index >= 0) setSessions(rows.filter(s => s.id !== id));
      return;
    }
    removed.delete(id);
    if (index < 0) {
      lookUp(id);
      return;
    }
    const next = applyLifecycleChange(rows[index]!, event);
    if (next !== rows[index]) {
      if (optimisticSessions.has(id)) optimisticSessions.set(id, next);
      setSessions(rows.map((s, i) => (i === index ? next : s)));
    }
  };

  /** Read what is due: on show, on the slow poll's tick, after the feed changed. */
  const catchUp = async () => {
    if (!readsAllowed()) return;
    const reads: Promise<void>[] = [];
    const lists = stale(lastListsRead) || missing.size > 0;
    if (lists) reads.push(readLists());
    if (sessionsWanted || (feedUp === false && stale(lastSessionsRead))) reads.push(readSessions());
    if (missing.size > 0) {
      if (missingTimer !== undefined) clearTimeout(missingTimer);
      reads.push(lookUpMissing(false));
    }
    await Promise.all(reads);
  };

  const listener: LifecycleFeedListener = {
    lifecycle: applyChange,
    resync: () => {
      if (readsAllowed()) void readSessions();
      else sessionsWanted = true;
    },
    state: up => {
      feedUp = up;
      // Down: the sessions join the slow poll, starting now.
      if (!up) void catchUp();
    },
  };
  // The feed is followed while the sidebar exists (its changes cost no
  // request); the reads it asks for wait until the page is shown.
  if (lifecycle) {
    createEffect(() => {
      // Untracked: what the listener reads while it is told the feed's state
      // must not make this effect resubscribe.
      const leave = untrack(() => lifecycle(listener));
      onCleanup(() => {
        leave();
        if (missingTimer !== undefined) clearTimeout(missingTimer);
      });
    });
  }

  // Reads run in the browser only, and only while the page is on screen.
  createEffect(() => {
    if (!active()) return;
    if (pollMs <= 0) {
      // Read once on show (and when shown again), never polled.
      void untrack(catchUp);
      const onVisible = () => void catchUp();
      document.addEventListener('visibilitychange', onVisible);
      onCleanup(() => document.removeEventListener('visibilitychange', onVisible));
      return;
    }
    // The backed-off poll at its slow rates: shown, every `pollMs`; hidden, a
    // tick every `pollHiddenMs` that reads nothing; shown again, at once.
    // Untracked: the first poll runs at once, inside this effect.
    const poll = untrack(() =>
      startBackedOffPoll({
        activeMs: pollMs,
        idleMs: pollMs,
        hiddenMs: services.pollHiddenMs ?? POLL_HIDDEN_MS,
        poll: async () => {
          await catchUp();
          return 'quiet';
        },
      }),
    );
    onCleanup(() => poll.stop());
  });

  /** Re-reads the whole tree now. */
  const refresh = async () => {
    await Promise.all([readLists(), readSessions()]);
  };

  /**
   * Immediately inserts or updates a conversation in the sidebar tree (e.g.
   * right after `sendAndStay` creates one) so it shows up without waiting for
   * the next `listConversations()` round-trip; the follow-up `refresh()`
   * reconciles it with the server's authoritative list.
   */
  const upsertConversation = (summary: ConversationSummary) => {
    optimisticConversations.set(summary.id, summary);
    setConversations(prev => {
      const list = prev ?? [];
      const idx = list.findIndex(c => c.id === summary.id);
      if (idx >= 0) return list.map((c, i) => (i === idx ? summary : c));
      return [summary, ...list];
    });
  };

  /**
   * Immediately inserts or updates a session in the sidebar tree (e.g. right
   * after `sendAndStay` launches a coding task) so it appears immediately and
   * receives subsequent live status updates from the lifecycle feed and polls.
   */
  const upsertSession = (session: TreeSession) => {
    removed.delete(session.id);
    optimisticSessions.set(session.id, session);
    setSessions(prev => {
      const list = prev ?? [];
      const idx = list.findIndex(s => s.id === session.id);
      if (idx >= 0) return list.map((s, i) => (i === idx ? { ...s, ...session } : s));
      return [session, ...list];
    });
  };

  // The tree is a store reconciled by id: a refresh that brings the same
  // records keeps the same rows, so scroll, focus and expansion stay.
  const [view, setView] = createStore<{ tree: HomeTree }>({
    tree: buildHomeTree({ conversations: [], initiatives: [], sessions: [] }),
  });
  // The Active branches keep their order between reads (calmBranchOrder): a
  // re-sort waits for BRANCH_RESORT_MS, or for a row's inbox priority to change.
  let branchOrder: BranchOrderState | null = null;
  createEffect(() => {
    const built = buildHomeTree({
      conversations: conversations() ?? [],
      initiatives: initiatives() ?? [],
      sessions: sessions() ?? [],
      ...(services.inboxPriority ? { inboxPriority: services.inboxPriority } : {}),
    });
    const calm = calmBranchOrder(built.initiatives, branchOrder, (services.now ?? Date.now)());
    branchOrder = calm.state;
    setView('tree', reconcile({ ...built, initiatives: calm.rows }, { key: 'id', merge: true }));
  });
  const tree = () => view.tree;

  // The History group's search: the history list follows the query once typing pauses.
  createEffect(
    on(query, value => {
      const timer = setTimeout(() => setSettledQuery(value), QUERY_DEBOUNCE_MS);
      onCleanup(() => clearTimeout(timer));
    }),
  );
  const parsedQuery = createMemo(() => parseHistoryQuery(settledQuery()));

  // The settled query is mirrored in `?q=` (only by the page on screen: a warm
  // task page must not rewrite the shown page's URL). Back/forward or an edited
  // address changes `?q=` from outside; our own write comes back as the settled
  // value itself and is ignored.
  if (urlQuery) {
    createEffect(() => {
      const value = settledQuery();
      // Untracked: an outside change of `?q=` must not write the old query back.
      if (!active() || value === untrack(() => urlQuery.read())) return;
      urlQuery.write(value);
    });
    createEffect(
      on(
        () => urlQuery.read(),
        value => {
          if (value === settledQuery()) return;
          setQuery(value);
          setSettledQuery(value);
        },
        { defer: true },
      ),
    );
  }
  /** A sidebar route that keeps the current history query. */
  const withQuery = (path: string) => {
    const value = settledQuery();
    return urlQuery && value !== ''
      ? `${path}?${new URLSearchParams({ q: value }).toString()}`
      : path;
  };

  // Facets feed the search box's completion; they carry no content.
  createEffect(() => {
    if (!active()) return;
    let cancelled = false;
    void services.history.facets().then(
      value => {
        if (!cancelled) setFacets(value);
      },
      () => undefined,
    );
    onCleanup(() => (cancelled = true));
  });

  // The list store is app-wide and keeps one query, so only the page on screen
  // reads it. A retry (the generation moved) always reads; otherwise a list read
  // a minute ago with the same query is reused.
  let lastGeneration = historyGeneration();
  createEffect(() => {
    if (!active()) return;
    const params = historyQueryToRestParams(parsedQuery(), { limit: 100 });
    const generation = historyGeneration();
    const forced = generation !== lastGeneration;
    lastGeneration = generation;
    void services.history.list.refresh(params, forced ? {} : { maxAgeMs: HISTORY_MAX_AGE_MS });
  });

  /** Every session the tree holds, so the history list does not repeat one. */
  const treeSessionIds = createMemo(() => {
    const current = tree();
    const forests = [...current.initiatives.flatMap(initiativeSessions), ...current.history];
    return new Set(flattenSessions(forests).map(entry => entry.node.id));
  });

  /**
   * The History group: the tree's finished sessions the query admits, then what
   * the history search found that the tree does not hold (chats among them).
   */
  const historyRows = createMemo((): HistoryRow[] => {
    const parsed = parsedQuery();
    const finished = tree().history.filter(node =>
      historyQueryAdmitsLocalCodingSession(parsed, {
        provider: node.agent,
        searchTexts: [node.title, node.id, node.agent ?? ''],
      }),
    );
    const ids = treeSessionIds();
    const found = services.history.list.state().items.filter(item => !ids.has(item.id));
    const ordered = parsed.freeText.trim().length > 0 ? found : sortByLastActivity(found);
    return [
      ...finished.map(node => ({ kind: 'session' as const, node })),
      ...ordered.map(item => ({ kind: 'entry' as const, item })),
    ];
  });

  const historyNotice = createMemo((): HistoryNotice | null => {
    const status = services.history.list.state().status;
    if (status.kind !== 'stale') return null;
    const failure = status.error;
    if (failure instanceof HistoryReadRefused) {
      if (failure.signInRequired) return { kind: 'sign-in' };
      if (failure.stepUp && !stepUpDismissed())
        return { kind: 'step-up', requirement: failure.stepUp };
    }
    return { kind: 'stale', message: staleMessage(status.reason, failure) };
  });

  const retryHistory = () => {
    setStepUpDismissed(false);
    setHistoryGeneration(g => g + 1);
  };

  const selection = options.selection;
  const selectedSessionId = () => {
    const s = selection();
    return s?.kind === 'session' ? s.id : undefined;
  };
  const selectedConversationId = () => {
    const s = selection();
    return s?.kind === 'conversation' ? s.id : undefined;
  };

  let progressSeq = 0;
  const openProgress = (target: ProgressTarget) => {
    const seq = ++progressSeq;
    const [title, forest] =
      target.kind === 'session'
        ? [target.session.title, [target.session]]
        : target.kind === 'campaign'
          ? [target.campaign.title, target.campaign.sessions]
          : [target.initiative.title, initiativeSessions(target.initiative)];
    setProgress({ title, plan: null, sessions: sessionInfos(forest) });
    services.milestones(target).then(
      plan => {
        if (seq === progressSeq) setProgress(p => (p ? { ...p, plan } : p));
      },
      () => {
        if (seq === progressSeq) setProgress(p => (p ? { ...p, plan: { milestones: [] } } : p));
      },
    );
  };

  return {
    tree,
    /** The tree's first reads have all answered (successfully or not). */
    loaded,
    /** A tree read failed: the last good tree stays. */
    error,
    /** Re-reads the tree now. */
    refresh,
    /** Optimistically inserts/updates a conversation so it shows immediately. */
    upsertConversation,
    /** Optimistically inserts/updates a session so it shows immediately. */
    upsertSession,

    selectedSessionId,
    selectedConversationId,
    /** The new-conversation entry is what the page shows. */
    newSelected: () => selection()?.kind === 'new',

    /** A row shows its sub-tree (expanded unless its count was pressed to collapse it). */
    isExpanded: (key: string) => !collapsed().has(key),
    toggleExpanded: (key: string) =>
      setCollapsed(prev => {
        const next = new Set(prev);
        if (next.has(key)) next.delete(key);
        else next.add(key);
        return next;
      }),

    initiativesShown: INITIATIVES_SHOWN,
    allInitiatives,
    toggleAllInitiatives: () => setAllInitiatives(v => !v),

    /** The History group is open: toggled, or a query is typed. */
    historyOpen: () => historyOpen() || query() !== '',
    toggleHistory: () => setHistoryOpen(v => !v),
    /** The clock the History rows' relative dates read (`services.now`, else the system's). */
    now: () => new Date((services.now ?? Date.now)()),
    query,
    setQuery,
    facets,
    historyRows,
    historyNotice,
    retryHistory,
    dismissStepUp: () => setStepUpDismissed(true),

    progress,
    openProgress,
    closeProgress: () => {
      progressSeq++;
      setProgress(null);
    },

    /** The sidebar fills the page's width (widened in place; the URL stays). */
    fullWidth,
    /** The sidebar's measured width (px). */
    width,
    setWidth,
    /** The rows are cards: the sidebar is wide enough, or at the full width. */
    cards: () => fullWidth() || width() >= CARD_MIN_WIDTH,
    /** What the dashboard's session cards reach (their `SessionCardServicesProvider`). */
    cardServices,
    /** The REST record a session's card draws. */
    cardRecord: sessionCardRecord,
    stopSession: (id: string) => {
      services.cards.stop(id).catch(error => {
        const reason = message(error);
        setNotice({
          kind: 'error',
          message: format(
            t({
              comment: 'reason is the error the server or the browser reported',
            })`Stop failed: ${reason}`,
          ),
        });
      });
    },
    cancelSession: (id: string) => {
      services.cards.cancel(id).catch(error => {
        const reason = message(error);
        setNotice({
          kind: 'error',
          message: format(
            t({
              comment: 'reason is the error the server or the browser reported',
            })`Cancel failed: ${reason}`,
          ),
        });
      });
    },
    notice,
    notify: (kind: 'success' | 'error', text: string) => setNotice({ kind, message: text }),
    dismissNotice: () => setNotice(null),

    fleet,
    newConversation: () => services.navigate(withQuery(HOME_PATH)),
    openConversation: (id: string) => services.navigate(withQuery(conversationPath(id))),
    openSession: (id: string) => {
      setProgress(null);
      services.navigate(withQuery(`/tasks/${encodeURIComponent(id)}`));
    },
    /**
     * A row's tag adds its filter to the search (the spec: "Clicking a provider
     * or account tag on a sidebar item adds that filter"); a filter already
     * there is not added again.
     */
    addFilter: (key: 'provider' | 'account' | 'profile', value: string) =>
      setQuery(q => addHistoryQueryFilterValue(q, key, value)),
  };
}

export type WorkspaceSidebarVM = ReturnType<typeof createWorkspaceSidebarVM>;
