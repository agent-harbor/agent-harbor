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
  createMemo,
  onMount,
} from 'solid-js';

import { useToast } from './ToastContext';
import type { Session as ApiSession } from '../lib/api';
import { useStore } from '../livestore/LiveStoreProvider';
import { allSessionsQuery, events, type SessionRow } from '../livestore/schema';

// Re-export the API Session type for consistency
export type Session = ApiSession;

// Sessions response type for compatibility
export interface SessionsResponse {
  items: Session[];
  pagination: {
    page: number;
    perPage: number;
    total: number;
    totalPages: number;
  };
}

/** Convert a LiveStore SessionRow to a Session */
const rowToSession = (row: SessionRow): Session => ({
  id: row.id,
  status: row.status as Session['status'],
  createdAt: row.createdAt.toISOString(),
  prompt: row.prompt,
  repo: {
    url: row.repoUrl || '',
    branch: row.repoBranch || 'main',
  },
  runtime: {
    type: 'devcontainer',
  },
  agent: {
    type: row.agentType,
    version: row.agentVersion,
  },
  links: {},
});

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
  const store = useStore();
  const { addToast, addToastWithActions } = useToast();
  const [selectedSessionId, setSelectedSessionId] = createSignal<string | undefined>();
  const [statusFilter, setStatusFilter] = createSignal('');
  const [sessionsFromStore, setSessionsFromStore] = createSignal<Session[]>([]);

  // Use a reactive subscription to query sessions from LiveStore
  onMount(() => {
    // Initial query
    try {
      const initialRows = store.query(allSessionsQuery);
      setSessionsFromStore(initialRows.map(rowToSession));
    } catch (err) {
      console.error('[SessionContext] Failed initial sessions query:', err);
    }

    // Set up subscription for reactive updates
    // Note: We use a polling interval as a workaround since direct subscriptions
    // have compatibility issues with SolidJS's reactivity system
    // Using a longer interval to avoid excessive UI updates
    const pollInterval = setInterval(() => {
      try {
        const rows = store.query(allSessionsQuery);
        // Only update if the data has actually changed
        const newSessions = rows.map(rowToSession);
        const currentSessions = sessionsFromStore();
        if (JSON.stringify(newSessions) !== JSON.stringify(currentSessions)) {
          setSessionsFromStore(newSessions);
        }
      } catch (err) {
        console.error('[SessionContext] Failed to poll sessions:', err);
      }
    }, 2000); // Poll every 2 seconds

    return () => clearInterval(pollInterval);
  });

  const sessionsData = createMemo<SessionsResponse>(() => {
    const items = sessionsFromStore();
    return {
      items,
      pagination: { page: 1, perPage: 50, total: items.length, totalPages: 1 },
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

  const requestSessionsRefresh = () => {
    // With subscriptions, the UI updates automatically
    // This is kept for API compatibility
  };

  const stopSession = async (sessionId: string) => {
    try {
      // Update session status via LiveStore
      store.commit(
        events.sessionStatusChanged({
          id: sessionId,
          status: 'stopping',
          updatedAt: new Date(),
        }),
      );
      addToast('info', 'Session stop requested');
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
            // Update session status via LiveStore
            store.commit(
              events.sessionStatusChanged({
                id: sessionId,
                status: 'cancelled',
                updatedAt: new Date(),
              }),
            );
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
