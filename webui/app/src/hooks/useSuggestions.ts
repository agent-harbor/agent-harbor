/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useSuggestions — Solid hook that wraps {@link SuggestionVM} with reactive
 * signals, polls the focused session's pending moderated-driving proposal queue
 * (the Session-Sharing M9 `GET /sessions/{id}/suggestions` endpoint), and binds
 * the approve / edit-and-approve / dismiss decisions to
 * `apiClient.approveSuggestion` / `apiClient.dismissSuggestion` (and the
 * suggest-mode composer to `apiClient.submitSuggestion`). The moderated-driving
 * analog of {@link useDomainApprovals}.
 *
 * This is the "auto-mount" host hook: it auto-raises the {@link SuggestionCard}
 * approver surface whenever a `suggest`-mode participant submits a proposal for
 * the focused session, and removes it once every proposal is resolved. It also
 * exposes the reactive `pendingCount` for the pending-proposal count indicator.
 */

import { createEffect, createSignal, on, onCleanup, onMount, type Accessor } from 'solid-js';
import {
  isEndpointMissing,
  POLL_HIDDEN_MS,
  POLL_IDLE_MS,
  startBackedOffPoll,
  type BackedOffPoll,
} from '../lib/backed-off-poll';
import { apiClient } from '~/lib/api';
import { SuggestionVM } from '@agent-harbor/webui-shared/viewmodel/suggestion-vm';
import type {
  Suggestion,
  SubmitSuggestionRequest,
  SubmitSuggestionResponse,
} from '@agent-harbor/rest-client';

export interface UseSuggestionsOptions {
  /**
   * The REST client. Defaults to the app's; the task details page passes its
   * services' client (WTA-AREQ4) so a story or a test can supply a fake.
   */
  api?: typeof apiClient;
  /** The session whose pending proposal queue we surface. */
  sessionId: Accessor<string | undefined>;
  /**
   * Override the polling cadence (ms). Defaults to 2s. Setting `pollMs` to 0
   * disables polling entirely (tests / Storybook drive `refresh()` manually).
   */
  pollMs?: number;
  /** Inject a custom fetcher (used by tests). Defaults to `apiClient.listSuggestions`. */
  fetcher?: (sessionId: string) => Promise<Suggestion[]>;
  /** Inject a custom approver (used by tests). Defaults to `apiClient.approveSuggestion`. */
  approver?: (
    sessionId: string,
    suggestionId: string,
    editedBody: string | undefined,
  ) => Promise<Suggestion>;
  /** Inject a custom dismisser (used by tests). Defaults to `apiClient.dismissSuggestion`. */
  dismisser?: (
    sessionId: string,
    suggestionId: string,
    reason: string | undefined,
  ) => Promise<Suggestion>;
  /** Inject a custom submitter (used by tests). Defaults to `apiClient.submitSuggestion`. */
  submitter?: (
    sessionId: string,
    body: SubmitSuggestionRequest,
  ) => Promise<SubmitSuggestionResponse>;
}

export interface UseSuggestionsResult {
  /** The view model driving the `SuggestionCard` / `SuggestComposer`. */
  vm: SuggestionVM;
  /** Whether there is at least one pending proposal to surface (reactive). */
  hasPending: Accessor<boolean>;
  /** Count of pending proposals (reactive) — the pending-count indicator. */
  pendingCount: Accessor<number>;
  /** Current pending proposals (reactive). */
  suggestions: Accessor<readonly Suggestion[]>;
  /** Imperative refresh of the pending queue from the fetcher. */
  refresh: () => Promise<void>;
  /** Re-sync the reactive signals from the VM (call after a card mutation). */
  sync: () => void;
}

const DEFAULT_POLL_MS = 2_000;

export function useSuggestions(opts: UseSuggestionsOptions): UseSuggestionsResult {
  const api = opts.api ?? apiClient;
  const pollMs = opts.pollMs ?? DEFAULT_POLL_MS;

  const fetcher =
    opts.fetcher ??
    (async (sessionId: string): Promise<Suggestion[]> => {
      const resp = await api.listSuggestions(sessionId);
      return resp.suggestions;
    });

  const approver =
    opts.approver ??
    (async (
      sessionId: string,
      suggestionId: string,
      editedBody: string | undefined,
    ): Promise<Suggestion> => {
      const resp = await api.approveSuggestion(
        sessionId,
        suggestionId,
        editedBody !== undefined ? { editedBody } : {},
      );
      return resp.suggestion;
    });

  const dismisser =
    opts.dismisser ??
    (async (
      sessionId: string,
      suggestionId: string,
      reason: string | undefined,
    ): Promise<Suggestion> => {
      const resp = await api.dismissSuggestion(
        sessionId,
        suggestionId,
        reason !== undefined ? { reason } : {},
      );
      return resp.suggestion;
    });

  const submitter =
    opts.submitter ??
    ((sessionId: string, body: SubmitSuggestionRequest): Promise<SubmitSuggestionResponse> =>
      api.submitSuggestion(sessionId, body));

  // A single VM across the hook's lifetime. Every seam ignores the VM's
  // construction-time session id and targets the LIVE focused session, so
  // decisions always go to the session the displayed proposal belongs to even
  // when focus changed.
  const vm = new SuggestionVM({
    sessionId: opts.sessionId() ?? '',
    fetchSuggestions: () => fetcher(vmSessionId()),
    approveSuggestion: (_sid, suggestionId, editedBody) =>
      approver(vmSessionId(), suggestionId, editedBody),
    dismissSuggestion: (_sid, suggestionId, reason) =>
      dismisser(vmSessionId(), suggestionId, reason),
    submitSuggestion: (_sid, body) => submitter(vmSessionId(), body),
  });

  const [suggestions, setSuggestions] = createSignal<readonly Suggestion[]>([]);
  const [hasPending, setHasPending] = createSignal(false);
  const [pendingCount, setPendingCount] = createSignal(0);

  let lastSessionId = opts.sessionId();
  function vmSessionId(): string {
    return opts.sessionId() ?? '';
  }

  function syncFromVm(): void {
    setSuggestions([...vm.suggestions]);
    setHasPending(vm.hasPending);
    setPendingCount(vm.pendingCount);
  }

  // The endpoint answered 404 for the current session (a hub session the daemon does not
  // relay it for): the poll parks until the session changes.
  let missing = false;
  async function refresh(): Promise<void> {
    const id = opts.sessionId();
    // Focused session changed: drop the previous session's queue before
    // fetching, so a stale card never lingers on the new session.
    if (id !== lastSessionId) {
      lastSessionId = id;
      missing = false;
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
      missing = false;
      syncFromVm();
    } catch (error) {
      missing = isEndpointMissing(error);
      // Silent — leaving the last-known state is better than crashing the task
      // view on a transient list-endpoint failure.
    }
  }

  let poller: BackedOffPoll | undefined;

  onMount(() => {
    if (pollMs === 0) {
      void refresh();
      return;
    }
    // Polls at once, then backs off while nothing is pending (PLB-AREQ10).
    poller = startBackedOffPoll({
      poll: async () => {
        await refresh();
        if (missing) return 'gone';
        return hasPending() ? 'busy' : 'quiet';
      },
      activeMs: pollMs,
      idleMs: POLL_IDLE_MS,
      hiddenMs: POLL_HIDDEN_MS,
    });
  });

  // A new session is asked once, even when the last one was parked on a 404.
  createEffect(
    on(
      opts.sessionId,
      () => {
        poller?.pollNow();
      },
      { defer: true },
    ),
  );

  onCleanup(() => poller?.stop());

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
