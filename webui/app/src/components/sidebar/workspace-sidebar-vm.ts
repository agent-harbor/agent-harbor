/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The left sidebar's ViewModel (specs/WebUI-PRD.md, WHOME-AREQ2/3): ONE
 * sidebar, which the home page and the task page both render (operator,
 * 2026-11-18: "There is only one sidebar, both pages should get the same").
 * It reads the workspace tree (conversations, the active branches with their
 * plans and sessions, history) and polls it while its page is on
 * screen, keeps which rows show their nested sessions, the History group's
 * search, and the progress popup. The only per-page input is what is selected:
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

import { sortByLastActivity } from '../../lib/chat-history-time';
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
const TREE_READ_NAMES = {
  conversations: 'conversations',
  initiatives: 'active branches',
  sessions: 'sessions',
} as const;

function treeReadError(results: PromiseSettledResult<unknown>[]): TreeReadError | undefined {
  const failed = TREE_READS.filter((_, i) => results[i]?.status === 'rejected');
  if (failed.length === 0) return undefined;
  const reasons = results.flatMap(r => (r.status === 'rejected' ? [message(r.reason)] : []));
  const detail = reasons.join('\n');
  const status = /\b([45]\d\d)\b/.exec(reasons[0] ?? '')?.[1];
  return {
    title:
      failed.length === TREE_READS.length
        ? "Couldn't load the sidebar"
        : `Couldn't load ${failed.map(name => TREE_READ_NAMES[name]).join(' or ')}`,
    summary: status ? `Server error ${status}` : 'The server did not answer.',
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

  // A read applies only if no later read started meanwhile: a slow poll must
  // not undo what a later read brought.
  let treeSeq = 0;
  let lastTreeRead = 0;
  const refresh = async () => {
    const seq = ++treeSeq;
    lastTreeRead = Date.now();
    const [c, i, s] = await Promise.allSettled([
      services.tree.listConversations(),
      services.tree.listInitiatives(),
      services.tree.listSessions(),
    ]);
    // The first reads have answered, one way or the other: the tree stops
    // showing them as loading even when one failed (the error says so).
    setLoaded(true);
    if (seq !== treeSeq) return;
    if (c.status === 'fulfilled') setConversations(c.value);
    if (i.status === 'fulfilled') setInitiatives(i.value);
    if (s.status === 'fulfilled') setSessions(s.value);
    setError(treeReadError([c, i, s]));
  };

  // Reads run in the browser only, and only while the page is on screen.
  createEffect(() => {
    if (!active()) return;
    // Shown (again): read now unless a read is recent enough.
    if (lastTreeRead === 0 || (services.pollMs > 0 && Date.now() - lastTreeRead >= services.pollMs))
      void refresh();
    if (services.pollMs <= 0) return;
    let inFlight = false;
    const timer = setInterval(() => {
      // A tab in the background is not read every few seconds; it reads again
      // on the first tick after it is shown.
      if (inFlight || (typeof document !== 'undefined' && document.hidden)) return;
      inFlight = true;
      void refresh().finally(() => (inFlight = false));
    }, services.pollMs);
    onCleanup(() => clearInterval(timer));
  });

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
    const t = tree();
    const forests = [...t.initiatives.flatMap(initiativeSessions), ...t.history];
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
    /** The tree's reads a fixture serves. */
    mocked: () => services.mocked?.() ?? [],
    /** Re-reads the tree now. */
    refresh,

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
      services.cards
        .stop(id)
        .catch(error => setNotice({ kind: 'error', message: `Stop failed: ${message(error)}` }));
    },
    cancelSession: (id: string) => {
      services.cards
        .cancel(id)
        .catch(error => setNotice({ kind: 'error', message: `Cancel failed: ${message(error)}` }));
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
