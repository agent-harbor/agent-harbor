/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useLoginRequests — Solid hook that wraps {@link LoginRequestVM} with reactive
 * signals, polls the durable login-request stream (the Interactive-Login-Requests
 * `GET /api/v1/login-requests?status=pending` endpoint), and binds the Cancel
 * action to `apiClient.transitionLoginRequest` (→ `withdrawn`). The login analog
 * of {@link useDomainApprovals}.
 *
 * This is the "auto-mount" host hook: it auto-raises the `LoginRequiredCard`
 * whenever a durable `LoginRequest` is `pending` for the current task, and keeps
 * a just-`completed` request visible long enough for the card to render its
 * explicit ✓ success state in place before the host removes it.
 *
 * The requests are filtered to the focused task when a task id is provided (so a
 * task detail view only shows its own login blockers); a task-less caller (a
 * bare `ah ask`) surfaces every pending request.
 */

import { createSignal, onCleanup, onMount, type Accessor } from 'solid-js';
import {
  POLL_HIDDEN_MS,
  POLL_IDLE_MS,
  startBackedOffPoll,
  type BackedOffPoll,
} from '../lib/backed-off-poll';
import { apiClient } from '~/lib/api';
import { LoginRequestVM } from '@agent-harbor/webui-shared/viewmodel/login-request-vm';
import type { LoginRequest, LoginStatus, TransitionLoginRequest } from '@agent-harbor/rest-client';

export interface UseLoginRequestsOptions {
  /**
   * The REST client. Defaults to the app's; the task details page passes its
   * services' client (WTA-AREQ4) so a story or a test can supply a fake.
   */
  api?: typeof apiClient;
  /**
   * Optional task whose login blockers we surface. When provided, only requests
   * whose `taskId` matches are shown; when omitted, every pending (and
   * just-completed) request is surfaced.
   */
  taskId?: Accessor<string | undefined>;
  /**
   * Override the polling cadence (ms). Defaults to 2s. Setting `pollMs` to 0
   * disables polling (tests / Storybook drive `refresh()` manually).
   */
  pollMs?: number;
  /** Inject a custom fetcher (used by tests). Defaults to `apiClient.listLoginRequests`. */
  fetcher?: () => Promise<LoginRequest[]>;
  /** Inject a custom transitioner (used by tests). Defaults to `apiClient.transitionLoginRequest`. */
  transitioner?: (requestId: string, request: TransitionLoginRequest) => Promise<LoginStatus>;
}

export interface UseLoginRequestsResult {
  /** The view model driving the `LoginRequiredCard`. */
  vm: LoginRequestVM;
  /** Whether there is at least one request to surface (reactive). */
  hasPending: Accessor<boolean>;
  /** Current surfaced requests (reactive). */
  requests: Accessor<readonly LoginRequest[]>;
  /** Imperative refresh of the request set from the fetcher. */
  refresh: () => Promise<void>;
  /** Re-sync the reactive signals from the VM (call after a card mutation). */
  sync: () => void;
}

const DEFAULT_POLL_MS = 2_000;

export function useLoginRequests(opts: UseLoginRequestsOptions = {}): UseLoginRequestsResult {
  const api = opts.api ?? apiClient;
  const pollMs = opts.pollMs ?? DEFAULT_POLL_MS;

  const fetcher =
    opts.fetcher ??
    (async (): Promise<LoginRequest[]> => {
      // Fetch pending requests. Completed ones are surfaced transiently by the
      // VM (kept from the previous poll) so the ✓ success state can render; the
      // list endpoint only needs to return the live/pending ones.
      const resp = await api.listLoginRequests('pending');
      return resp.items;
    });

  const transitioner =
    opts.transitioner ??
    (async (requestId: string, request: TransitionLoginRequest): Promise<LoginStatus> => {
      const resp = await api.transitionLoginRequest(requestId, request);
      return resp.status;
    });

  const vm = new LoginRequestVM({
    fetchRequests: () => fetchScoped(),
    transitionRequest: (requestId, request) => transitioner(requestId, request),
  });

  const [requests, setRequests] = createSignal<readonly LoginRequest[]>([]);
  const [hasPending, setHasPending] = createSignal(false);

  function scopedTaskId(): string | undefined {
    return opts.taskId?.();
  }

  async function fetchScoped(): Promise<LoginRequest[]> {
    const items = await fetcher();
    const taskId = scopedTaskId();
    if (!taskId) return items;
    return items.filter(r => r.taskId === taskId);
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
        return hasPending() ? 'busy' : 'quiet';
      },
      activeMs: pollMs,
      idleMs: POLL_IDLE_MS,
      hiddenMs: POLL_HIDDEN_MS,
    });
  });

  onCleanup(() => poller?.stop());

  return {
    vm,
    hasPending,
    requests,
    refresh: async () => {
      await refresh();
    },
    sync: syncFromVm,
  };
}
