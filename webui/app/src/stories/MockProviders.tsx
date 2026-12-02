/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook mock context providers.
 *
 * Provides static/noop mock values for all context providers so that
 * Storybook stories can render components without a running backend
 * or LiveStore initialization.
 */

import { type Component, type JSX, createSignal } from 'solid-js';

import { BreadcrumbProvider } from '../contexts/BreadcrumbContext';
import { TokenUsageProvider } from '../contexts/TokenUsageContext';
import { ToastContext } from '../contexts/ToastContext';
import { SessionContext } from '../contexts/SessionContext';
import { FocusContext } from '../contexts/FocusContext';
import { DraftContext } from '../contexts/DraftContext';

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
  { value: 'interrupted', label: 'Interrupted' },
  { value: 'completed', label: 'Completed' },
  { value: 'failed', label: 'Failed' },
  { value: 'cancelled', label: 'Cancelled' },
] as const;

const mockToastValue = {
  toasts: () => [] as never[],
  addToast: () => {},
  addToastWithActions: () => {},
  removeToast: () => {},
};

const [selectedSessionId, setSelectedSessionId] = createSignal<string | undefined>(undefined);
const [statusFilter, setStatusFilter] = createSignal('');
const [repoFilter, setRepoFilter] = createSignal('');
const [sortOrder, setSortOrder] = createSignal<'newest' | 'inbox'>('newest');
const [keyboardSelectedIndex, setKeyboardSelectedIndex] = createSignal(-1);

const mockSessionValue = {
  selectedSessionId,
  setSelectedSessionId,
  sessionsData: () => ({ items: [] as never[], total: 0 }),
  filteredSessions: () => [] as never[],
  setInitialSessions: () => {},
  statusFilter,
  setStatusFilter,
  statusOptions: STATUS_OPTIONS,
  repoFilter,
  setRepoFilter,
  sortOrder,
  setSortOrder,
  requestSessionsRefresh: () => {},
  loadMoreSessions: () => {},
  stopSession: async () => {},
  cancelSession: () => {},
};

const mockDraftValue = {
  error: () => null,
  drafts: () => [] as never[],
  availableExtensions: () => [],
  fleetServers: () => [],
  fleetServersError: () => undefined,
  fleetLaunches: () => [],
  recordFleetLaunches: () => {},
  setInitialDrafts: () => {},
  requestDraftsRefresh: () => {},
  handleDraftTaskCreated: async () => {},
  registerDraftCallbacks: () => {},
  createDraft: async () => null,
  createTaskFromDraft: async () => null,
  removeDraft: async () => false,
  updateDraft: async () => false,
};

const mockFocusValue = {
  focusState: () => ({ focusedElement: 'none' as const }),
  setDraftFocus: () => {},
  setSessionFocus: () => {},
  updateDraftAgentCount: () => {},
  clearFocus: () => {},
  isDraftFocused: () => false,
  isSessionFocused: () => false,
  keyboardSelectedIndex,
  setKeyboardSelectedIndex,
  handleKeyboardNavigation: () => {},
  getActiveDescendantId: () => undefined,
  registerCollections: () => {},
};

/**
 * Wraps all context providers needed by real components in a Storybook-safe way.
 *
 * Uses mock context values instead of real providers to avoid LiveStore
 * initialization and backend dependencies.
 */
/**
 * `sessions` and `drafts` fill the session and draft state the task feed reads
 * (the page's services, specs/WebUI-Testing-Architecture.md, WTA-AREQ5); a story
 * that passes neither renders the empty state, as before.
 */
export const StorybookProviders: Component<{
  children: JSX.Element;
  sessions?: readonly unknown[];
  drafts?: readonly unknown[];
  /** The status filter the story starts with (default: none, "All Sessions"). */
  statusFilter?: string;
}> = props => {
  // A story that starts filtered gets a status filter of its own.
  const [status, setStatus] = createSignal(props.statusFilter ?? '');
  const filtered =
    props.statusFilter !== undefined
      ? { ...mockSessionValue, statusFilter: status, setStatusFilter: setStatus }
      : mockSessionValue;
  const sessionValue = () =>
    props.sessions
      ? {
          ...filtered,
          sessionsData: () => ({
            items: [...props.sessions!] as never[],
            total: props.sessions!.length,
          }),
          filteredSessions: () => [...props.sessions!] as never[],
        }
      : filtered;
  const draftValue = () =>
    props.drafts
      ? { ...mockDraftValue, drafts: () => [...props.drafts!] as never[] }
      : mockDraftValue;
  // Note: Router is NOT included here because Storybook's preview.tsx
  // already wraps every story in a <Router> + <Route> decorator.
  return (
    <ToastContext.Provider value={mockToastValue}>
      <SessionContext.Provider value={sessionValue()}>
        <DraftContext.Provider value={draftValue()}>
          <FocusContext.Provider value={mockFocusValue}>
            <BreadcrumbProvider>
              <TokenUsageProvider>{props.children}</TokenUsageProvider>
            </BreadcrumbProvider>
          </FocusContext.Provider>
        </DraftContext.Provider>
      </SessionContext.Provider>
    </ToastContext.Provider>
  );
};
