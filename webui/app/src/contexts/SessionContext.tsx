/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import {
  createContext,
  useContext,
  createSignal,
  Component,
  JSX,
  createEffect,
  createMemo,
  onCleanup,
  onMount,
} from 'solid-js';
import { Effect } from 'effect';
import { format, t, type Msg } from '@agent-harbor/webui-shared/l10n';

import { useToast } from './ToastContext';
import { type Session } from '../lib/api.js';
import { type SessionsResponse } from '../lib/server-data';
import { getLiveClock } from '@agent-harbor/webui-shared/services/clock';
import { getLiveStore } from '~/state/live-store';

/**
 * One status filter option. The label is a getter so it is formatted when it
 * is read (in the current locale), never at module load.
 */
const statusOption = <V extends string>(value: V, label: Msg) => ({
  value,
  get label(): string {
    return format(label);
  },
});

const STATUS_OPTIONS = [
  statusOption('', t`All Sessions`),
  statusOption('running', t({ ctx: 'session status' })`Running`),
  statusOption('queued', t({ ctx: 'session status' })`Queued`),
  statusOption('provisioning', t({ ctx: 'session status' })`Provisioning`),
  statusOption('paused', t({ ctx: 'session status' })`Paused`),
  statusOption('pausing', t({ ctx: 'session status' })`Pausing`),
  statusOption('resuming', t({ ctx: 'session status' })`Resuming`),
  statusOption('stopping', t({ ctx: 'session status' })`Stopping`),
  statusOption('stopped', t({ ctx: 'session status' })`Stopped`),
  statusOption('interrupted', t({ ctx: 'session status' })`Interrupted`),
  statusOption('completed', t({ ctx: 'session status' })`Completed`),
  statusOption('failed', t({ ctx: 'session status' })`Failed`),
  statusOption('cancelled', t({ ctx: 'session status' })`Cancelled`),
] as const;

interface SessionContextValue {
  selectedSessionId: () => string | undefined;
  setSelectedSessionId: (id: string | undefined) => void;
  sessionsData: () => SessionsResponse;
  filteredSessions: () => Session[];
  setInitialSessions: (data: SessionsResponse | undefined) => void;
  statusFilter: () => string;
  setStatusFilter: (value: string) => void;
  statusOptions: typeof STATUS_OPTIONS;
  repoFilter: () => string;
  setRepoFilter: (value: string) => void;
  /** The task list's order: newest first, or the inbox's order (waiting sessions first). */
  sortOrder: () => SessionSortOrder;
  setSortOrder: (value: SessionSortOrder) => void;
  requestSessionsRefresh: () => void;
  /**
   * Load the next page of sessions (the newest are loaded first). Whether
   * there are more to load is `sessionsData().total` against the loaded
   * items.
   */
  loadMoreSessions: () => void;
  stopSession: (sessionId: string) => Promise<void>;
  cancelSession: (sessionId: string) => void;
}

/** Sessions loaded per page of the dashboard's list. */
export const SESSIONS_PAGE_SIZE = 50;
/** The most sessions the list loads (the server's page limit is 1000). */
export const SESSIONS_MAX_LOADED = 1000;

/** How the task list is ordered (`Inbox order`: specs/Inbox-Prioritization.md § "WebUI Changes"). */
export type SessionSortOrder = 'newest' | 'inbox';

export const SessionContext = createContext<SessionContextValue>();

interface SessionProviderProps {
  children: JSX.Element;
}

export const SessionProvider: Component<SessionProviderProps> = props => {
  const { addToast, addToastWithActions } = useToast();
  const [selectedSessionId, setSelectedSessionId] = createSignal<string | undefined>();
  const [statusFilter, setStatusFilter] = createSignal('');
  const [repoFilter, setRepoFilter] = createSignal('');
  const [sortOrder, setSortOrder] = createSignal<SessionSortOrder>('newest');
  const [dataVersion, setDataVersion] = createSignal(0);
  const bumpDataVersion = () => setDataVersion(prev => prev + 1);

  // Initialize LiveStore (client-only).
  //
  // NOTE: We use a plain signal + onMount instead of createResource because
  // createResource serializes its SSR return value. Since the server returns
  // `undefined` (isServer === true), the client would hydrate with cached
  // `undefined` and never re-execute the fetcher, leaving the store permanently
  // unavailable. A signal + onMount avoids SSR serialization entirely.
  const [store, setStore] = createSignal<Awaited<ReturnType<typeof getLiveStore>> | undefined>(
    undefined,
  );

  onMount(async () => {
    try {
      const s = await getLiveStore();
      setStore(s);
    } catch (error) {
      console.error('[SessionContext] LiveStore initialization failed:', error);
    }
  });

  // SSR-provided initial sessions: used for rendering before the LiveStore is ready.
  // This signal allows SSR to render sessions immediately without waiting for client-side
  // store initialization. Once the store is ready, it takes over as the source of truth.
  const [ssrSessions, setSsrSessions] = createSignal<SessionsResponse>({ items: [], total: 0 });
  // How many of the newest sessions are loaded, and how many the server has
  // for the current status filter. A hub can list hundreds of sessions (the
  // fleet's direct sessions), so the list grows a page at a time, and the
  // status filter is the server's, not applied to the loaded page alone.
  const [sessionsLimit, setSessionsLimit] = createSignal(SESSIONS_PAGE_SIZE);
  const [sessionsTotal, setSessionsTotal] = createSignal<number | undefined>(undefined);
  // Flag to suppress the first auto-refresh when SSR-provided sessions are being used.
  // Without this, refreshSessions() would immediately overwrite the initial data with
  // an empty result (because the client-side API call doesn't include tenant/project params).
  let suppressNextRefresh = false;

  // Apply SSR sessions to the store when it becomes available
  createEffect(() => {
    const s = store();
    const ssr = ssrSessions();
    if (s && ssr.items.length > 0) {
      s.initialize({ sessions: ssr.items });
      // Clear SSR sessions now that store has taken over
      setSsrSessions({ items: [], total: 0 });
      // Trigger reactivity update for sessionsData memo
      bumpDataVersion();
    }
  });

  // Derive sessions from LiveStore, falling back to SSR-provided sessions
  const sessionsData = createMemo<SessionsResponse>(() => {
    // Trigger recomputation when refresh is requested
    dataVersion();

    // If store is not ready, use SSR-provided sessions for initial render
    if (!store()) {
      return ssrSessions();
    }

    const items = store()!.listSessions();
    return {
      items,
      total: Math.max(sessionsTotal() ?? items.length, items.length),
    };
  });

  const filteredSessions = createMemo<Session[]>(() => {
    const status = statusFilter();
    const repo = repoFilter();
    let items = sessionsData().items ?? [];
    if (status) {
      items = items.filter(session => session.status === status);
    }
    if (repo) {
      items = items.filter(session => {
        const vcs = session.vcs as Record<string, unknown> | undefined;
        return vcs?.['repo_url'] === repo;
      });
    }
    return items;
  });

  const setInitialSessions = (data: SessionsResponse | undefined) => {
    if (!data) return;
    // Set SSR sessions signal - this makes the data available immediately for rendering
    setSsrSessions(data);
    // The server's count, until the first refresh of the live store reports it.
    setSessionsTotal(data.total);
    if (store()) {
      // Store is ready — initialize immediately
      store()!.initialize({ sessions: data.items });
      bumpDataVersion();
    }
    // Suppress the next refresh to avoid overwriting SSR data with an empty
    // result from a client-side API call that lacks tenant/project params.
    if (data.items.length > 0) {
      suppressNextRefresh = true;
    }
  };

  const requestSessionsRefresh = () => {
    void refetchSessions();
  };

  // One refresh at a time: a request made while one is in flight (the
  // interval, a new status filter, "Show more") runs once it ends, with the
  // parameters of that moment, so an older answer never replaces a newer one.
  let refreshInFlight: Promise<void> | undefined;
  let refreshAgain = false;
  const refetchSessions = async (): Promise<void> => {
    if (refreshInFlight) {
      refreshAgain = true;
      return refreshInFlight;
    }
    refreshInFlight = (async () => {
      do {
        refreshAgain = false;
        await refetchSessionsOnce();
      } while (refreshAgain);
    })();
    try {
      await refreshInFlight;
    } finally {
      refreshInFlight = undefined;
    }
  };

  const refetchSessionsOnce = async () => {
    if (typeof window === 'undefined' || !store()) {
      return;
    }

    // Skip the first refresh when SSR-provided initial sessions are being used.
    // The client-side API call doesn't include tenant/project params, so it would
    // return an empty result and overwrite the SSR data.
    if (suppressNextRefresh) {
      suppressNextRefresh = false;
      return;
    }

    try {
      // Use LiveStore's refreshSessions method
      const total = await Effect.runPromise(
        store()!.refreshSessions({
          perPage: sessionsLimit(),
          ...(statusFilter() ? { status: statusFilter() } : {}),
        }),
      );
      setSessionsTotal(total);
      // Trigger recomputation of derived state
      bumpDataVersion();
    } catch (error) {
      console.error('Failed to refresh sessions:', error);
      addToast('error', format(t`Failed to refresh session list. Please try again.`));
    }
  };

  const loadMoreSessions = () => {
    if (sessionsLimit() >= SESSIONS_MAX_LOADED) return;
    setSessionsLimit(limit => Math.min(limit + SESSIONS_PAGE_SIZE, SESSIONS_MAX_LOADED));
    // An explicit request: never the refresh an SSR hand-over suppresses.
    suppressNextRefresh = false;
    void refetchSessions();
  };

  // A new status filter is the server's to apply: reload from the first page.
  let lastStatusFilter = statusFilter();
  createEffect(() => {
    const status = statusFilter();
    if (status === lastStatusFilter) return;
    lastStatusFilter = status;
    setSessionsLimit(SESSIONS_PAGE_SIZE);
    suppressNextRefresh = false;
    void refetchSessions();
  });

  let initialRefreshStarted = false;
  createEffect(() => {
    if (!store() || initialRefreshStarted) {
      return;
    }
    initialRefreshStarted = true;
    void refetchSessions();
  });

  onMount(() => {
    const clock = getLiveClock();
    const interval = Effect.runSync(
      clock.setInterval(() => {
        void refetchSessions();
      }, 30000),
    );

    onCleanup(() => {
      Effect.runSync(clock.clearInterval(interval));
    });
  });

  // Resolve the LiveStore for action handlers.
  //
  // The `store()` signal starts as `undefined` and is populated in
  // `onMount` after `getLiveStore()` resolves. The session card renders
  // before `onMount` completes (it uses SSR-provided sessions), so the
  // user can click Stop / Cancel while `store()` is still undefined.
  // Previously these handlers had `if (!store()) return;` which silently
  // swallowed the click — leaving no feedback, no toast, and a confusing
  // dead button. We instead await `getLiveStore()` (the same singleton
  // `onMount` calls) so the first click during the init window just
  // queues behind it. If init throws, the caller's catch surfaces the
  // standard error toast.
  const resolveStore = async () => {
    const s = store();
    if (s) return s;
    return await getLiveStore();
  };

  const stopSession = async (sessionId: string) => {
    try {
      const s = await resolveStore();
      await Effect.runPromise(s.stopSession(sessionId));
      // Trigger recomputation of derived state
      bumpDataVersion();
    } catch (error) {
      console.error('Failed to stop session:', error);
      addToast('error', format(t`Failed to stop session. Please try again.`));
    }
  };

  const cancelSession = (sessionId: string) => {
    addToastWithActions('warning', format(t`Cancel session?`), [
      {
        label: format(t`Cancel Session`),
        onClick: async () => {
          try {
            const s = await resolveStore();
            await Effect.runPromise(s.cancelSession(sessionId));
            // Trigger recomputation of derived state
            bumpDataVersion();
            addToast('success', format(t`Session cancelled successfully`));
          } catch (error) {
            console.error('Failed to cancel session:', error);
            addToast('error', format(t`Failed to cancel session. Please try again.`));
          }
        },
        variant: 'danger',
      },
    ]);
  };

  const value: SessionContextValue = {
    selectedSessionId,
    setSelectedSessionId,
    sessionsData,
    filteredSessions,
    setInitialSessions,
    statusFilter,
    setStatusFilter,
    statusOptions: STATUS_OPTIONS,
    repoFilter,
    setRepoFilter,
    sortOrder,
    setSortOrder,
    requestSessionsRefresh,
    loadMoreSessions,
    stopSession,
    cancelSession,
  };

  return <SessionContext.Provider value={value}>{props.children}</SessionContext.Provider>;
};

export const useSession = () => {
  const context = useContext(SessionContext);
  if (!context) {
    throw new Error('useSession must be used within a SessionProvider');
  }
  return context;
};
