/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useSudoApprovals — Solid hook that wraps {@link SudoApprovalVM} with reactive
 * signals, polls the focused session's pending sudo-approval stream (the M6
 * `GET /sessions/{id}/sudo-approvals` endpoint), and binds the decision
 * resolver to `apiClient.resolveSudoApproval` (the M6
 * `POST .../{rid}/decision` endpoint).
 *
 * This is the M5 "auto-mount" host hook: it auto-raises the `SudoApprovalCard`
 * whenever the broker escalates a privileged command for the focused session,
 * and removes it once every request is resolved. It mirrors `useManagerFollowup`
 * (the established WebUI live-card polling idiom): a pure ViewModel bound to
 * reactive signals, all async ops driven through the injected api client so the
 * hook is deterministically testable.
 *
 * Intentionally simple v1: polls `listSudoApprovals(sessionId)` on a fixed
 * cadence (faster than the manager poll because a blocked agent is waiting on a
 * human). SSE-driven updates can replace the polling later without changing this
 * hook's public shape (the VM already exposes the `fetchApprovals`/`refresh`
 * seam).
 */

import { createEffect, createSignal, on, onCleanup, onMount, type Accessor } from 'solid-js';
import {
  isEndpointMissing,
  POLL_HIDDEN_MS,
  APPROVAL_POLL_IDLE_MS,
  startBackedOffPoll,
  type BackedOffPoll,
} from '../lib/backed-off-poll';
import { apiClient } from '~/lib/api';
import { SudoApprovalVM } from '@agent-harbor/webui-shared/viewmodel/sudo-approval-vm';
import type { ResolveSudoApprovalRequest, SudoApproval } from '@agent-harbor/rest-client';

export interface UseSudoApprovalsOptions {
  /**
   * The REST client. Defaults to the app's; the task details page passes its
   * services' client (WTA-AREQ4) so a story or a test can supply a fake.
   */
  api?: typeof apiClient;
  /** The session whose broker pending-approval stream we surface. */
  sessionId: Accessor<string | undefined>;
  /**
   * Override the polling cadence (ms). Defaults to 2s. Setting `pollMs` to 0
   * disables polling entirely (tests / Storybook drive `refresh()` manually).
   */
  pollMs?: number;
  /**
   * Inject a custom fetcher (used by tests that don't want to round-trip
   * through the real api client). Defaults to `apiClient.listSudoApprovals`.
   */
  fetcher?: (sessionId: string) => Promise<SudoApproval[]>;
  /**
   * Inject a custom resolver (used by tests). Defaults to
   * `apiClient.resolveSudoApproval`, returning the contract's `resolved` flag.
   */
  resolver?: (
    sessionId: string,
    requestId: number,
    request: ResolveSudoApprovalRequest,
  ) => Promise<boolean>;
}

export interface UseSudoApprovalsResult {
  /** The view model driving the `SudoApprovalCard`. */
  vm: SudoApprovalVM;
  /** Whether there is at least one pending request to surface (reactive). */
  hasPending: Accessor<boolean>;
  /** Current pending approvals (reactive). */
  approvals: Accessor<readonly SudoApproval[]>;
  /** Imperative refresh of the pending list from the fetcher. */
  refresh: () => Promise<void>;
  /**
   * Re-sync the reactive signals from the VM. Call this after the
   * `SudoApprovalCard` resolves a request (via its `onResolved` callback) so the
   * host's `hasPending()` immediately reflects the VM having dismissed it
   * (without waiting for the next poll).
   */
  sync: () => void;
}

const DEFAULT_POLL_MS = 2_000;

export function useSudoApprovals(opts: UseSudoApprovalsOptions): UseSudoApprovalsResult {
  const api = opts.api ?? apiClient;
  const pollMs = opts.pollMs ?? DEFAULT_POLL_MS;

  const fetcher =
    opts.fetcher ??
    (async (sessionId: string): Promise<SudoApproval[]> => {
      const resp = await api.listSudoApprovals(sessionId);
      return resp.items;
    });

  const resolver =
    opts.resolver ??
    (async (
      sessionId: string,
      requestId: number,
      request: ResolveSudoApprovalRequest,
    ): Promise<boolean> => {
      const resp = await api.resolveSudoApproval(sessionId, requestId, request);
      return resp.resolved;
    });

  // A single VM is kept across the hook's lifetime so transient per-request
  // password/submission state survives polls. Both the fetch and resolve seams
  // ignore the VM's construction-time session id and instead target the LIVE
  // focused session (`opts.sessionId()`), mirroring how `useManagerFollowup`'s
  // submitter reads `opts.taskId()` at call time — so decisions always go to
  // the session the displayed request belongs to even if focus changed.
  const vm = new SudoApprovalVM({
    sessionId: opts.sessionId() ?? '',
    fetchApprovals: () => fetcher(vmSessionId()),
    resolveApproval: (_sessionId, requestId, request) =>
      resolver(vmSessionId(), requestId, request),
  });

  const [approvals, setApprovals] = createSignal<readonly SudoApproval[]>([]);
  const [hasPending, setHasPending] = createSignal(false);

  // The session id the VM should be querying. When the focused session changes
  // we clear the stale pending list and start fetching the new session.
  let lastSessionId = opts.sessionId();
  function vmSessionId(): string {
    return opts.sessionId() ?? '';
  }

  function syncFromVm(): void {
    setApprovals([...vm.approvals]);
    setHasPending(vm.hasPending);
  }

  // The endpoint answered 404 for the current session (a hub session the daemon does not
  // relay it for): the poll parks until the session changes.
  let missing = false;
  async function refresh(): Promise<void> {
    const id = opts.sessionId();
    // Focused session changed: drop the previous session's pending requests
    // before fetching, so a stale card never lingers on the new session.
    if (id !== lastSessionId) {
      lastSessionId = id;
      missing = false;
      vm.setApprovals([]);
      syncFromVm();
    }
    if (!id) {
      // No focused session → nothing to surface.
      if (vm.hasPending) {
        vm.setApprovals([]);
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
      // Silent — leaving the last-known pending state is better than crashing
      // the task view on a transient list-endpoint failure.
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
      idleMs: APPROVAL_POLL_IDLE_MS,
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
    approvals,
    refresh: async () => {
      await refresh();
    },
    sync: syncFromVm,
  };
}
