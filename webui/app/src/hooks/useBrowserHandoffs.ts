/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * useBrowserHandoffs — Solid hook that wraps {@link BrowserHandoffVM} with
 * reactive signals and polls the operator role's notifications for pending
 * browser handoffs (BRW-AREQ2, specs/Browser-Automation/Browser-Command.md
 * § "Handing the page to a person").
 *
 * The routes are the daemon's Notification Routing surface:
 *
 * - `GET /api/v1/notifications?recipient_role=operator&open=true&kind=<handoff
 *   kinds>&limit=100` lists the open handoff requests, and the same without
 *   `open` (`limit=20`) the recent ones with their final timings (the VM keeps
 *   the person-answered ones). The daemon selects the kinds and the open
 *   state before its row limit, so other notifications of the role never
 *   crowd a handoff out of the page;
 * - `POST /api/v1/notifications/{id}/respond` sends the person's answer.
 *
 * Both are same-origin requests carrying the WebUI session cookie: the daemon
 * accepts a handoff answer only with the person's UI credential, which for the
 * WebUI is that cookie on a request its own page made (`Sec-Fetch-Site:
 * same-origin`, which the browser sets for a same-origin `fetch`). A daemon
 * without the routes (404) parks the poll instead of retrying it.
 */

import { createSignal, onCleanup, onMount, type Accessor } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';
import { CSRF_COOKIE_NAME, CSRF_HEADER, readCookie } from '@agent-harbor/rest-client';

import {
  isEndpointMissing,
  POLL_HIDDEN_MS,
  POLL_IDLE_MS,
  startBackedOffPoll,
  type BackedOffPoll,
} from '../lib/backed-off-poll';
import { createAuthAwareFetch } from '../lib/auth-redirect';
import {
  BrowserHandoffVM,
  HANDOFF_KINDS,
  type HandoffResponseBody,
  type RoutedNotification,
} from '@agent-harbor/webui-shared/viewmodel/browser-handoff-vm';

/** The page of open handoffs one poll reads. */
const LIST_LIMIT = 100;
/** The page of handoffs (open or ended) a poll reads for the recent ones. */
const RECENT_LIMIT = 20;
const DEFAULT_POLL_MS = 3_000;

export interface UseBrowserHandoffsOptions {
  /** Polling cadence (ms); `0` disables polling (tests drive `refresh()`). */
  pollMs?: number;
  /** Inject a fetcher (tests). Defaults to the operator-role listing. */
  fetcher?: () => Promise<RoutedNotification[]>;
  /** Inject a responder (tests). Defaults to `POST …/respond`. */
  responder?: (id: string, body: HandoffResponseBody) => Promise<void>;
  /** The fetch the defaults use (tests); the WebUI's 401-to-sign-in transport otherwise. */
  fetch?: typeof fetch;
  /**
   * The clock (tests); the current time otherwise. It is what the VM measures
   * the recent-handoffs window against, so an injected clock reaches it.
   */
  now?: () => Date;
}

interface UseBrowserHandoffsResult {
  vm: BrowserHandoffVM;
  handoffs: Accessor<readonly RoutedNotification[]>;
  refresh: () => Promise<void>;
  /** Re-sync the signals from the VM (call after a card mutation). */
  sync: () => void;
}

/** An `Error` carrying the response's HTTP status, as the VM and poll expect. */
async function httpError(
  response: Response,
  describe: (status: number, detail: string) => string,
): Promise<Error> {
  const detail = await response.text().catch(() => '');
  return Object.assign(new Error(describe(response.status, detail).trim()), {
    status: response.status,
  });
}

/** The default operator-role listing. */
export function listOperatorNotifications(
  doFetch: typeof fetch,
): () => Promise<RoutedNotification[]> {
  const kinds = HANDOFF_KINDS.join(',');
  const page = async (query: string): Promise<RoutedNotification[]> => {
    const response = await doFetch(
      `/api/v1/notifications?recipient_role=operator&${query}&kind=${kinds}`,
      { credentials: 'same-origin', headers: { Accept: 'application/json' } },
    );
    if (!response.ok)
      throw await httpError(response, (status, detail) =>
        format(
          t({
            comment: 'status: the HTTP status code; detail: the server response body, verbatim',
          })`Listing the handoffs failed (${status}) ${detail}`,
        ),
      );
    const rows: unknown = await response.json();
    return Array.isArray(rows) ? (rows as RoutedNotification[]) : [];
  };
  return async () => {
    const [open, recent] = await Promise.all([
      page(`open=true&limit=${LIST_LIMIT}`),
      page(`limit=${RECENT_LIMIT}`),
    ]);
    return [...open, ...recent];
  };
}

/** The default answer: `POST /api/v1/notifications/{id}/respond`. */
export function respondToNotification(
  doFetch: typeof fetch,
): (id: string, body: HandoffResponseBody) => Promise<void> {
  return async (id, body) => {
    const headers: Record<string, string> = { 'Content-Type': 'application/json' };
    // The hosted platform's cookie sessions also want the CSRF mirror echoed.
    const csrf = readCookie(CSRF_COOKIE_NAME);
    if (csrf) headers[CSRF_HEADER] = csrf;
    const response = await doFetch(`/api/v1/notifications/${encodeURIComponent(id)}/respond`, {
      method: 'POST',
      credentials: 'same-origin',
      headers,
      body: JSON.stringify(body),
    });
    if (!response.ok)
      throw await httpError(response, (status, detail) =>
        format(
          t({
            comment: 'status: the HTTP status code; detail: the server response body, verbatim',
          })`Answering the handoff failed (${status}) ${detail}`,
        ),
      );
  };
}

export function useBrowserHandoffs(opts: UseBrowserHandoffsOptions = {}): UseBrowserHandoffsResult {
  const pollMs = opts.pollMs ?? DEFAULT_POLL_MS;
  const doFetch = opts.fetch ?? createAuthAwareFetch();
  const vm = new BrowserHandoffVM({
    fetchNotifications: opts.fetcher ?? listOperatorNotifications(doFetch),
    respond: opts.responder ?? respondToNotification(doFetch),
  });
  const [handoffs, setHandoffs] = createSignal<readonly RoutedNotification[]>([]);

  function sync(): void {
    setHandoffs(vm.handoffs);
  }

  async function refresh(): Promise<void> {
    await vm.refresh(opts.now?.());
    sync();
  }

  let poller: BackedOffPoll | undefined;
  onMount(() => {
    if (pollMs === 0) {
      void refresh().catch(() => undefined);
      return;
    }
    poller = startBackedOffPoll({
      poll: async () => {
        try {
          await refresh();
        } catch (error) {
          // A daemon without the routes parks the poll; any other failure
          // keeps the last-known set and tries again later.
          return isEndpointMissing(error) ? 'gone' : 'quiet';
        }
        return vm.hasPending ? 'busy' : 'quiet';
      },
      activeMs: pollMs,
      idleMs: POLL_IDLE_MS,
      hiddenMs: POLL_HIDDEN_MS,
    });
  });
  onCleanup(() => poller?.stop());

  return { vm, handoffs, refresh, sync };
}
