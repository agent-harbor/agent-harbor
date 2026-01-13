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
} from 'solid-js';

import { useToast } from './ToastContext';
import type { Session as ApiSession } from '../lib/api';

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
  const { addToast, addToastWithActions } = useToast();
  const [selectedSessionId, setSelectedSessionId] = createSignal<string | undefined>();
  const [statusFilter, setStatusFilter] = createSignal('');
  const [clientSessions, _setClientSessions] = createSignal<Session[]>([]);
  const [refreshTrigger, setRefreshTrigger] = createSignal(0);

  const sessionsData = createMemo<SessionsResponse>(() => {
    const items = clientSessions();
    const sortedItems = [...items].sort(
      (a, b) => new Date(b.createdAt).getTime() - new Date(a.createdAt).getTime(),
    );
    return {
      items: sortedItems,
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
    setRefreshTrigger(prev => prev + 1);
  };

  // In a LiveStore-based setup, sessions come from the store via queries
  // For now, we start with an empty list and data will be populated via LiveStore events
  createEffect(() => {
    refreshTrigger();
    // Sessions are now managed by LiveStore - this is a placeholder for compatibility
    // The actual session data will come from LiveStore queries in components
  });

  const stopSession = async (sessionId: string) => {
    try {
      // TODO: Implement via LiveStore event or API call
      console.log('Stop session:', sessionId);
      addToast('info', 'Session stop requested');
      requestSessionsRefresh();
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
            // TODO: Implement via LiveStore event or API call
            console.log('Cancel session:', sessionId);
            requestSessionsRefresh();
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
