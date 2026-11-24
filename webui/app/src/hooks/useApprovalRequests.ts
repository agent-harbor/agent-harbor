/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useApprovalRequests — Solid hook that wraps {@link ApprovalRequestVM} with
 * reactive signals and polls the pending approval requests
 * (`GET /api/v1/approval-requests?status=pending`), the full request behind an
 * inbox item of kind `approval_request` (the item carries only a summary). It
 * binds the card's decisions to `apiClient.decideApprovalRequest` and the cancel
 * of a granted step to `apiClient.withdrawApprovalRequest`. The approval analog
 * of {@link useLoginRequests}.
 *
 * Requests are filtered to the focused task and/or session when given: a
 * request is shown when its `taskId` or its `sessionId` matches one of them.
 * With neither given, every pending request is surfaced.
 */

import { createSignal, onCleanup, onMount, type Accessor } from 'solid-js';
import {
  POLL_HIDDEN_MS,
  POLL_IDLE_MS,
  startBackedOffPoll,
  type BackedOffPoll,
} from '../lib/backed-off-poll';
import { apiClient } from '~/lib/api';
import { ApprovalRequestVM } from '@agent-harbor/webui-shared/viewmodel/approval-request-vm';
import type { ApprovalDecisionRequest, ApprovalRequest } from '@agent-harbor/rest-client';

export interface UseApprovalRequestsOptions {
  /** The REST client; the task details page passes its services' client. */
  api?: typeof apiClient;
  /** The focused task whose requests we surface. */
  taskId?: Accessor<string | undefined>;
  /** The focused session whose requests we surface. */
  sessionId?: Accessor<string | undefined>;
  /** Polling cadence (ms), default 2s; `0` disables polling (tests drive `refresh()`). */
  pollMs?: number;
  /** Inject a fetcher (tests). Defaults to `api.listApprovalRequests('pending')`. */
  fetcher?: () => Promise<ApprovalRequest[]>;
  /** Inject a decider (tests). Defaults to `api.decideApprovalRequest`. */
  decider?: (requestId: string, decision: ApprovalDecisionRequest) => Promise<unknown>;
  /** Inject a withdrawer (tests). Defaults to `api.withdrawApprovalRequest`. */
  withdrawer?: (requestId: string) => Promise<unknown>;
}

export interface UseApprovalRequestsResult {
  vm: ApprovalRequestVM;
  hasPending: Accessor<boolean>;
  requests: Accessor<readonly ApprovalRequest[]>;
  refresh: () => Promise<void>;
  /** Re-sync the signals from the VM (call after a card mutation). */
  sync: () => void;
}

const DEFAULT_POLL_MS = 2_000;

export function useApprovalRequests(
  opts: UseApprovalRequestsOptions = {},
): UseApprovalRequestsResult {
  const api = opts.api ?? apiClient;
  const pollMs = opts.pollMs ?? DEFAULT_POLL_MS;

  const fetcher =
    opts.fetcher ??
    (async (): Promise<ApprovalRequest[]> => (await api.listApprovalRequests('pending')).items);

  const vm = new ApprovalRequestVM({
    fetchRequests: () => fetchScoped(),
    decideRequest: opts.decider ?? ((id, decision) => api.decideApprovalRequest(id, decision)),
    withdrawRequest: opts.withdrawer ?? (id => api.withdrawApprovalRequest(id)),
  });

  const [requests, setRequests] = createSignal<readonly ApprovalRequest[]>([]);
  const [hasPending, setHasPending] = createSignal(false);

  async function fetchScoped(): Promise<ApprovalRequest[]> {
    const items = await fetcher();
    const taskId = opts.taskId?.();
    const sessionId = opts.sessionId?.();
    if (!taskId && !sessionId) return items;
    return items.filter(
      r => (!!taskId && r.taskId === taskId) || (!!sessionId && r.sessionId === sessionId),
    );
  }

  function syncFromVm(): void {
    setRequests([...vm.requests]);
    setHasPending(vm.hasPending);
  }

  async function refresh(): Promise<void> {
    try {
      await vm.refresh();
      syncFromVm();
    } catch {
      // Keep the last-known state rather than crash the task view on a
      // transient list-endpoint failure.
    }
  }

  let poller: BackedOffPoll | undefined;

  onMount(() => {
    if (pollMs === 0) {
      void refresh();
      return;
    }
    poller = startBackedOffPoll({
      poll: async () => {
        await refresh();
        return hasPending() ? 'busy' : 'quiet';
      },
      activeMs: pollMs,
      idleMs: POLL_IDLE_MS,
      hiddenMs: POLL_HIDDEN_MS,
    });
  });

  onCleanup(() => poller?.stop());

  return { vm, hasPending, requests, refresh, sync: syncFromVm };
}
