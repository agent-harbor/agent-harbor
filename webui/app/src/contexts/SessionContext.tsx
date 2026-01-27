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
  requestSessionsRefresh: () => void;
  stopSession: (sessionId: string) => Promise<void>;
  cancelSession: (sessionId: string) => void;
}

const SessionContext = createContext<SessionContextValue>();

interface SessionProviderProps {
  children: JSX.Element;
}

export const SessionProvider: Component<SessionProviderProps> = props => {
  const { addToast, addToastWithActions } = useToast();
  const [selectedSessionId, setSelectedSessionId] = createSignal<string | undefined>();
  const [statusFilter, setStatusFilter] = createSignal('');
  const [refreshTrigger, setRefreshTrigger] = createSignal(0);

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

  // Pending initial sessions: saved when setInitialSessions is called before store is ready.
  // Applied via createEffect when the store becomes available.
  let pendingInitialSessions: SessionsResponse | undefined;
  // Flag to suppress the first auto-refresh when SSR-provided sessions are being used.
  // Without this, refreshSessions() would immediately overwrite the initial data with
  // an empty result (because the client-side API call doesn't include tenant/project params).
  let suppressNextRefresh = false;

  // Apply pending initial sessions when store becomes available
  createEffect(() => {
    const s = store();
    if (s && pendingInitialSessions) {
      s.initialize({ sessions: pendingInitialSessions.items });
      pendingInitialSessions = undefined;
      // Trigger reactivity update for sessionsData memo
      setRefreshTrigger(prev => prev + 1);
    }
  });

  // Derive sessions from LiveStore
  const sessionsData = createMemo<SessionsResponse>(() => {
    if (!store()) {
      return { items: [], total: 0 };
    }

    // Trigger recomputation when refresh is requested
    refreshTrigger();

    const items = store()!.listSessions();
    return {
      items,
      total: items.length,
    };
  });

  const filteredSessions = createMemo<Session[]>(() => {
    const filter = statusFilter();
    const items = sessionsData().items ?? [];
    if (!filter) {
      return items;
    }
    return items.filter(session => session.status === filter);
  });

  const setInitialSessions = (data: SessionsResponse | undefined) => {
    if (!data) return;
    if (store()) {
      // Store is ready — initialize immediately
      store()!.initialize({ sessions: data.items });
    } else {
      // Store not ready yet — save for deferred initialization
      pendingInitialSessions = data;
    }
    // Suppress the next refresh to avoid overwriting SSR data with an empty
    // result from a client-side API call that lacks tenant/project params.
    if (data.items.length > 0) {
      suppressNextRefresh = true;
    }
  };

  const requestSessionsRefresh = () => {
    setRefreshTrigger(prev => prev + 1);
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
      setRefreshTrigger(prev => prev + 1);
    } catch (error) {
      console.error('Failed to refresh sessions:', error);
      addToast('error', 'Failed to refresh session list. Please try again.');
    }
  };

  createEffect(() => {
    refreshTrigger();
    if (typeof window !== 'undefined') {
      void refetchSessions();
    }
  });

  onMount(() => {
    const clock = getLiveClock();
    const interval = Effect.runSync(
      clock.setInterval(() => {
        requestSessionsRefresh();
      }, 30000),
    );

    onCleanup(() => {
      Effect.runSync(clock.clearInterval(interval));
    });
  });

  const stopSession = async (sessionId: string) => {
    if (!store()) return;

    try {
      // Use LiveStore's stopSession method
      await Effect.runPromise(store()!.stopSession(sessionId));
      // Trigger recomputation of derived state
      setRefreshTrigger(prev => prev + 1);
    } catch (error) {
      console.error('Failed to stop session:', error);
      addToast('error', 'Failed to stop session. Please try again.');
    }
  };

  const cancelSession = (sessionId: string) => {
    if (!store()) return;

    addToastWithActions('warning', 'Cancel session?', [
      {
        label: 'Cancel Session',
        onClick: async () => {
          try {
            // Use LiveStore's cancelSession method
            await Effect.runPromise(store()!.cancelSession(sessionId));
            // Trigger recomputation of derived state
            setRefreshTrigger(prev => prev + 1);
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
