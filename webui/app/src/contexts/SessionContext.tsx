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

import { useToast } from './ToastContext';
import { type Session } from '../lib/api.js';
import { type SessionsResponse } from '../lib/server-data';
import { getLiveClock } from '~/services/clock';
import { getLiveStore } from '~/state/live-store';

const STATUS_OPTIONS = [
  { value: '', label: 'All Sessions' },
  { value: 'running', label: 'Running' },
  { value: 'queued', label: 'Queued' },
  { value: 'provisioning', label: 'Provisioning' },
  { value: 'paused', label: 'Paused' },
  { value: 'pausing', label: 'Pausing' },
  { value: 'resuming', label: 'Resuming' },
  { value: 'stopping', label: 'Stopping' },
  { value: 'stopped', label: 'Stopped' },
  { value: 'completed', label: 'Completed' },
  { value: 'failed', label: 'Failed' },
  { value: 'cancelled', label: 'Cancelled' },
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
  stopSession: (sessionId: string) => Promise<void>;
  cancelSession: (sessionId: string) => void;
}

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
      total: items.length,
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

  const refetchSessions = async () => {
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
      await Effect.runPromise(store()!.refreshSessions());
      // Trigger recomputation of derived state
      bumpDataVersion();
    } catch (error) {
      console.error('Failed to refresh sessions:', error);
      addToast('error', 'Failed to refresh session list. Please try again.');
    }
  };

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
      addToast('error', 'Failed to stop session. Please try again.');
    }
  };

  const cancelSession = (sessionId: string) => {
    addToastWithActions('warning', 'Cancel session?', [
      {
        label: 'Cancel Session',
        onClick: async () => {
          try {
            const s = await resolveStore();
            await Effect.runPromise(s.cancelSession(sessionId));
            // Trigger recomputation of derived state
            bumpDataVersion();
            addToast('success', 'Session cancelled successfully');
          } catch (error) {
            console.error('Failed to cancel session:', error);
            addToast('error', 'Failed to cancel session. Please try again.');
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
