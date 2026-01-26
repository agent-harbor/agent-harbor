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
  createResource,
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

  // Initialize LiveStore
  const [store] = createResource(async () => await getLiveStore());

  // Derive sessions from LiveStore
  const sessionsData = createMemo<SessionsResponse>(() => {
    if (!store()) {
      return { items: [], pagination: { page: 1, perPage: 50, total: 0, totalPages: 0 } };
    }

    // Trigger recomputation when refresh is requested
    refreshTrigger();

    const items = store()!.listSessions();
    return {
      items,
      pagination: {
        page: 1,
        perPage: 50,
        total: items.length,
        totalPages: Math.ceil(items.length / 50),
      },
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
    if (data && store()) {
      // Initialize LiveStore with server-side rendered sessions
      store()!.initialize({ sessions: data.items });
    }
  };

  const requestSessionsRefresh = () => {
    setRefreshTrigger(prev => prev + 1);
  };

  const refetchSessions = async () => {
    if (typeof window === 'undefined' || !store()) {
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
