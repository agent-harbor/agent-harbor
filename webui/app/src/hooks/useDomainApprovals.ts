/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useDomainApprovals — Solid hook that wraps {@link DomainApprovalVM} with
 * reactive signals, polls the focused session's pending domain-approval stream
 * (the EG1 `GET /sessions/{id}/domain-approvals` endpoint), and binds the
 * decision resolver to `apiClient.resolveDomainApproval` (the EG1
 * `POST .../{rid}/decision` endpoint). The egress analog of
 * {@link useSudoApprovals}.
 *
 * This is the "auto-mount" host hook: it auto-raises the `DomainApprovalCard`
 * whenever the egress broker escalates a domain request for the focused session,
 * and removes it once every request is resolved. A domain grant needs no
 * credential, so there is no password state to manage.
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
import { DomainApprovalVM } from '@agent-harbor/webui-shared/viewmodel/domain-approval-vm';
import type { DomainApproval, ResolveDomainApprovalRequest } from '@agent-harbor/rest-client';

export interface UseDomainApprovalsOptions {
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
   * through the real api client). Defaults to `apiClient.listDomainApprovals`.
   */
  fetcher?: (sessionId: string) => Promise<DomainApproval[]>;
  /**
   * Inject a custom resolver (used by tests). Defaults to
   * `apiClient.resolveDomainApproval`, returning the contract's `resolved` flag.
   */
  resolver?: (
    sessionId: string,
    requestId: number,
    request: ResolveDomainApprovalRequest,
  ) => Promise<boolean>;
}

export interface UseDomainApprovalsResult {
  /** The view model driving the `DomainApprovalCard`. */
  vm: DomainApprovalVM;
  /** Whether there is at least one pending request to surface (reactive). */
  hasPending: Accessor<boolean>;
  /** Current pending approvals (reactive). */
  approvals: Accessor<readonly DomainApproval[]>;
  /** Imperative refresh of the pending list from the fetcher. */
  refresh: () => Promise<void>;
  /**
   * Re-sync the reactive signals from the VM. Call this after the
   * `DomainApprovalCard` resolves a request (via its `onResolved` callback) so
   * the host's `hasPending()` immediately reflects the VM having dismissed it
   * (without waiting for the next poll).
   */
  sync: () => void;
}

const DEFAULT_POLL_MS = 2_000;

export function useDomainApprovals(opts: UseDomainApprovalsOptions): UseDomainApprovalsResult {
  const api = opts.api ?? apiClient;
  const pollMs = opts.pollMs ?? DEFAULT_POLL_MS;

  const fetcher =
    opts.fetcher ??
    (async (sessionId: string): Promise<DomainApproval[]> => {
      const resp = await api.listDomainApprovals(sessionId);
      return resp.items;
    });

  const resolver =
    opts.resolver ??
    (async (
      sessionId: string,
      requestId: number,
      request: ResolveDomainApprovalRequest,
    ): Promise<boolean> => {
      const resp = await api.resolveDomainApproval(sessionId, requestId, request);
      return resp.resolved;
    });

  // A single VM is kept across the hook's lifetime. Both seams ignore the VM's
  // construction-time session id and instead target the LIVE focused session
  // (`opts.sessionId()`), so decisions always go to the session the displayed
  // request belongs to even if focus changed.
  const vm = new DomainApprovalVM({
    sessionId: opts.sessionId() ?? '',
    fetchApprovals: () => fetcher(vmSessionId()),
    resolveApproval: (_sessionId, requestId, request) =>
      resolver(vmSessionId(), requestId, request),
  });

  const [approvals, setApprovals] = createSignal<readonly DomainApproval[]>([]);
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
