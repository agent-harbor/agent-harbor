/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useSuggestionApprovals — Solid hook that wraps {@link SuggestionApprovalVM}
 * with reactive signals, polls the focused session's pending moderated-driving
 * queue (Session-Sharing M9 `GET /sessions/{id}/suggestions`), and binds the
 * approve / dismiss resolvers to `apiClient.approveSuggestion` /
 * `apiClient.dismissSuggestion`. The moderated-driving analog of
 * {@link useDomainApprovals}.
 *
 * This is the "auto-mount" host hook: it auto-raises the `SuggestionApprovalCard`
 * whenever a proposal is pending for the focused session, and removes it once
 * every proposal is resolved. It also exposes `pendingCount` so the presence
 * strip can surface the queue depth.
 */

import { createSignal, onCleanup, onMount, type Accessor } from 'solid-js';
import { apiClient } from '~/lib/api';
import { SuggestionApprovalVM } from '~/viewmodel/suggestion-approval-vm';
import type { Suggestion } from '@agent-harbor/rest-client';

export interface UseSuggestionApprovalsOptions {
  /** The session whose approval queue we surface. */
  sessionId: Accessor<string | undefined>;
  /**
   * Override the polling cadence (ms). Defaults to 2s. Setting `pollMs` to 0
   * disables polling entirely (tests / Storybook drive `refresh()` manually).
   */
  pollMs?: number;
  /** The approver's display name, sent as `approverName` on approve. */
  approverName?: string;
  /**
   * Inject a custom fetcher (used by tests). Defaults to
   * `apiClient.listSuggestions`.
   */
  fetcher?: (sessionId: string) => Promise<Suggestion[]>;
  /**
   * Inject a custom approve resolver (used by tests). Defaults to
   * `apiClient.approveSuggestion`, returning the contract's `delivered` flag.
   */
  approveResolver?: (
    sessionId: string,
    suggestionId: string,
    options: { editedBody?: string; approverName?: string },
  ) => Promise<boolean>;
  /**
   * Inject a custom dismiss resolver (used by tests). Defaults to
   * `apiClient.dismissSuggestion`.
   */
  dismissResolver?: (
    sessionId: string,
    suggestionId: string,
    options: { reason?: string },
  ) => Promise<boolean>;
}

export interface UseSuggestionApprovalsResult {
  /** The view model driving the `SuggestionApprovalCard`. */
  vm: SuggestionApprovalVM;
  /** Whether there is at least one pending proposal to surface (reactive). */
  hasPending: Accessor<boolean>;
  /** Number of pending proposals (reactive) — for the presence-strip count. */
  pendingCount: Accessor<number>;
  /** Current pending proposals (reactive). */
  suggestions: Accessor<readonly Suggestion[]>;
  /** Imperative refresh of the pending list from the fetcher. */
  refresh: () => Promise<void>;
  /** Re-sync the reactive signals from the VM (call after a resolve). */
  sync: () => void;
}

const DEFAULT_POLL_MS = 2_000;

export function useSuggestionApprovals(
  opts: UseSuggestionApprovalsOptions,
): UseSuggestionApprovalsResult {
  const pollMs = opts.pollMs ?? DEFAULT_POLL_MS;

  const fetcher =
    opts.fetcher ??
    (async (sessionId: string): Promise<Suggestion[]> => {
      const resp = await apiClient.listSuggestions(sessionId);
      return resp.suggestions;
    });

  const approveResolver =
    opts.approveResolver ??
    (async (
      sessionId: string,
      suggestionId: string,
      options: { editedBody?: string; approverName?: string },
    ): Promise<boolean> => {
      const resp = await apiClient.approveSuggestion(sessionId, suggestionId, options);
      return resp.delivered;
    });

  const dismissResolver =
    opts.dismissResolver ??
    (async (
      sessionId: string,
      suggestionId: string,
      options: { reason?: string },
    ): Promise<boolean> => {
      const resp = await apiClient.dismissSuggestion(sessionId, suggestionId, options);
      // A dismiss never delivers; treat a returned proposal as resolved.
      return resp.suggestion.status === 'dismissed';
    });

  function vmSessionId(): string {
    return opts.sessionId() ?? '';
  }

  // A single VM is kept across the hook's lifetime. Both seams ignore the VM's
  // construction-time session id and instead target the LIVE focused session, so
  // decisions always go to the session the displayed proposal belongs to even if
  // focus changed.
  const vm = new SuggestionApprovalVM({
    sessionId: opts.sessionId() ?? '',
    ...(opts.approverName !== undefined ? { approverName: opts.approverName } : {}),
    fetchSuggestions: () => fetcher(vmSessionId()),
    approveSuggestion: (_sessionId, suggestionId, options) =>
      approveResolver(vmSessionId(), suggestionId, options),
    dismissSuggestion: (_sessionId, suggestionId, options) =>
      dismissResolver(vmSessionId(), suggestionId, options),
  });

  const [suggestions, setSuggestions] = createSignal<readonly Suggestion[]>([]);
  const [hasPending, setHasPending] = createSignal(false);
  const [pendingCount, setPendingCount] = createSignal(0);

  let lastSessionId = opts.sessionId();

  function syncFromVm(): void {
    setSuggestions([...vm.suggestions]);
    setHasPending(vm.hasPending);
    setPendingCount(vm.pendingCount);
  }

  async function refresh(): Promise<void> {
    const id = opts.sessionId();
    if (id !== lastSessionId) {
      lastSessionId = id;
      vm.setSuggestions([]);
      syncFromVm();
    }
    if (!id) {
      if (vm.hasPending) {
        vm.setSuggestions([]);
        syncFromVm();
      }
      return;
    }
    try {
      await vm.refresh();
      syncFromVm();
    } catch {
      // Silent — leaving the last-known pending state is better than crashing the
      // task view on a transient list-endpoint failure.
    }
  }

  let pollTimer: ReturnType<typeof setTimeout> | null = null;

  function schedulePoll(): void {
    if (pollMs === 0) return;
    if (pollTimer) clearTimeout(pollTimer);
    pollTimer = setTimeout(async () => {
      await refresh();
      schedulePoll();
    }, pollMs);
  }

  onMount(() => {
    void refresh();
    schedulePoll();
  });

  onCleanup(() => {
    if (pollTimer) clearTimeout(pollTimer);
  });

  return {
    vm,
    hasPending,
    pendingCount,
    suggestions,
    refresh: async () => {
      await refresh();
    },
    sync: syncFromVm,
  };
}
