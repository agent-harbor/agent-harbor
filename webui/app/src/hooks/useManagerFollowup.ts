/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useManagerFollowup — Solid hook that wraps ManagerFollowupVM with reactive
 * signals, polls the task's session DAG, and binds the submitter to
 * `apiClient.appendContextFile` for the `instructions` inbox.
 *
 * Intentionally simple v1: polls `getTaskSessions(taskId)` every 5s while
 * the popup is closed and every 2s while it's open. SSE-driven updates can
 * replace the polling later without changing this hook's public shape.
 */

import { createEffect, createSignal, on, onCleanup, onMount, type Accessor } from 'solid-js';
import { apiClient } from '~/lib/api';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import {
  ManagerFollowupVM,
  deriveActiveAgents,
  type ManagerSubmissionState,
} from '~/viewmodel/manager-followup-vm';
import type { ActiveAgent } from '@agent-harbor/webui-shared/components/task-details/agent-roles';

export interface UseManagerFollowupOptions {
  /**
   * The REST client. Defaults to the app's; the task details page passes its
   * services' client (WTA-AREQ4) so a story or a test can supply a fake.
   */
  api?: typeof apiClient;
  /** The task whose Manager session we're addressing. */
  taskId: Accessor<string | undefined>;
  /**
   * Override the default polling cadence. Defaults to 5s closed / 2s open.
   * Setting `pollMs` to 0 disables polling entirely (tests / Storybook).
   */
  pollMsClosed?: number;
  pollMsOpen?: number;
  /**
   * Override the inbox file name. Defaults to `'instructions'` to match the
   * example in `Long-Horizon-Task-Execution.md` §Context Files API.
   */
  inboxName?: string;
  /**
   * Inject a custom submitter (used by Storybook and by integration tests
   * that don't want to round-trip through the API client).
   */
  submitter?: (text: string) => Promise<void>;
}

export interface UseManagerFollowupResult {
  /** Live agents for the task (manager + leaves). */
  activeAgents: Accessor<readonly ActiveAgent[]>;
  /** The manager agent, if any is currently active. */
  managerAgent: Accessor<ActiveAgent | undefined>;
  /** Currently-focused agent id (target of the bottom InstructionsCard). */
  focusedAgentId: Accessor<string>;
  setFocusedAgentId: (id: string) => void;
  /** Popup state for the Manager chevron. */
  isPopupOpen: Accessor<boolean>;
  openPopup: () => void;
  closePopup: () => void;
  togglePopup: () => void;
  /** Stable callback the InstructionsCard's `registerPromptTextarea` accepts. */
  registerTextarea: (el: HTMLTextAreaElement) => void;
  /** Focus the registered textarea (called after Solid commits popup open). */
  focusTextarea: () => void;
  /** Submit instructions to the Manager. Returns true on success. */
  submitManagerInstruction: (text: string) => Promise<boolean>;
  submissionState: Accessor<ManagerSubmissionState>;
  lastError: Accessor<string | undefined>;
  /** Imperative refresh for the active agents list (e.g. after submit). */
  refreshActiveAgents: () => Promise<void>;
  /** Direct VM handle for advanced cases (tests, debugging). */
  vm: ManagerFollowupVM;
}

const DEFAULT_INBOX_NAME = 'instructions';

export function useManagerFollowup(opts: UseManagerFollowupOptions): UseManagerFollowupResult {
  const api = opts.api ?? apiClient;
  const inboxName = opts.inboxName ?? DEFAULT_INBOX_NAME;
  const pollMsClosed = opts.pollMsClosed ?? 5_000;
  const pollMsOpen = opts.pollMsOpen ?? 2_000;

  const vm = new ManagerFollowupVM({});

  // Default submitter: append to the manager's instruction inbox. The route
  // may inject a different submitter via `opts.submitter` for tests.
  vm.setSubmitter(
    opts.submitter ??
      (async (text: string) => {
        const id = opts.taskId();
        if (!id) throw new Error(format(t`No task selected`));
        await api.appendContextFile(id, inboxName, { text });
      }),
  );

  // ---------------------------------------------------------------------------
  // Reactive accessors
  // ---------------------------------------------------------------------------

  const [activeAgents, setActiveAgents] = createSignal<readonly ActiveAgent[]>([]);
  const [focusedAgentId, setFocusedAgentIdSig] = createSignal<string>('');
  const [isPopupOpen, setIsPopupOpen] = createSignal(false);
  const [submissionState, setSubmissionState] = createSignal<ManagerSubmissionState>('idle');
  const [lastError, setLastError] = createSignal<string | undefined>(undefined);

  function syncFromVm(): void {
    setActiveAgents([...vm.activeAgents]);
    setFocusedAgentIdSig(vm.focusedAgentId);
    setIsPopupOpen(vm.isPopupOpen);
    setSubmissionState(vm.submissionState);
    setLastError(vm.lastError);
  }

  // ---------------------------------------------------------------------------
  // Polling
  // ---------------------------------------------------------------------------

  let pollTimer: ReturnType<typeof setTimeout> | null = null;

  async function refreshActiveAgents(): Promise<void> {
    const id = opts.taskId();
    if (!id) return;
    try {
      const resp = await api.getTaskSessions(id);
      vm.setActiveAgents(deriveActiveAgents(resp.sessions));
      syncFromVm();
    } catch {
      // Silent — leaving stale data is better than blowing up the toolbar.
    }
  }

  function schedulePoll(): void {
    if (pollMsClosed === 0 && pollMsOpen === 0) return;
    if (pollTimer) clearTimeout(pollTimer);
    const delay = vm.isPopupOpen ? pollMsOpen : pollMsClosed;
    pollTimer = setTimeout(async () => {
      await refreshActiveAgents();
      schedulePoll();
    }, delay);
  }

  // Read as soon as the task id is known, and again when it changes. The page
  // resolves the id after it mounts, so a read made only on mount found no id
  // and the row of live agents waited for the first poll.
  createEffect(
    on(opts.taskId, id => {
      if (id) void refreshActiveAgents();
    }),
  );

  onMount(() => {
    schedulePoll();
  });

  onCleanup(() => {
    if (pollTimer) clearTimeout(pollTimer);
  });

  // ---------------------------------------------------------------------------
  // Public API
  // ---------------------------------------------------------------------------

  const managerAgent = (): ActiveAgent | undefined =>
    activeAgents().find(a => a.role === 'manager');

  return {
    activeAgents,
    managerAgent,
    focusedAgentId,
    setFocusedAgentId: (id: string) => {
      vm.setFocusedAgentId(id);
      syncFromVm();
    },
    isPopupOpen,
    openPopup: () => {
      vm.openPopup();
      syncFromVm();
    },
    closePopup: () => {
      vm.closePopup();
      syncFromVm();
    },
    togglePopup: () => {
      vm.togglePopup();
      syncFromVm();
    },
    registerTextarea: (el: HTMLTextAreaElement) => vm.registerTextarea(el),
    focusTextarea: () => vm.focusTextarea(),
    submitManagerInstruction: async (text: string): Promise<boolean> => {
      const ok = await vm.submitManagerInstruction(text);
      syncFromVm();
      if (ok) void refreshActiveAgents();
      return ok;
    },
    submissionState,
    lastError,
    refreshActiveAgents,
    vm,
  };
}
