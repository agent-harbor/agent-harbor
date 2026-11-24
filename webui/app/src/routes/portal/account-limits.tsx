/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Portal Account limits page (`specs/Account-Limits-Dashboard.md` § WebUI
 * dashboard; milestones AL5 and AL11b).
 *
 * Data flow:
 * - On mount it reads `GET /api/v1/account-limits`, then subscribes to
 *   `GET /api/v1/account-limits/events`: the `snapshot` replaces the list,
 *   `window_updated` and `credentials_updated` apply in place, and an update
 *   for an account the list does not hold (a new registry account) re-reads
 *   the list.
 * - While the stream is unavailable (EventSource missing, an error, a closed
 *   connection) the list is re-read every 60 s, and polling stops when the
 *   stream delivers again. A stream the browser gave up on is reopened after
 *   the next successful poll.
 * - A one-second tick re-renders the countdowns against the server's clock
 *   (`serverNowMs`, re-based on every list and event).
 * - A `401 data-auth-required` (this WebUI has not signed in to the daemon,
 *   SDS5) shows the sign-in notice naming `ah webui --open`, never an empty
 *   list. The Electron app's window presents its GUI token instead
 *   (`electron-app/src/main/daemon-ui-token.ts`).
 * - A fragment `#<account_id>` (the Credentials page links each account so,
 *   AL7) marks that account's card and scrolls to it once the list is drawn.
 * - Manual refresh (AL11b): a card's Refresh button posts
 *   `POST /api/v1/account-limits/{account_id}/refresh`, "Refresh all"
 *   `POST /api/v1/account-limits/refresh`, through `refreshAccountLimits`,
 *   which sends `X-AH-Requested-With: webui` (the browser adds
 *   `Sec-Fetch-Site: same-origin` itself; the daemon accepts the session
 *   cookie on these two POSTs only with both, spec § Open Questions 1). The
 *   Electron window's GUI token is attached to the same requests by the main
 *   process. The `202`/`409` and the stream's `refresh_started` /
 *   `refresh_finished` drive each card's button and outcome line
 *   (`RefreshStates` in the view model); the refreshed windows arrive as
 *   `window_updated` and update the meters in place.
 * - Live refresh (AL26): the daemon's staleness trigger (AL25) is the page's
 *   auto-refresh. Every `refresh_started` (the daemon's own too) marks its
 *   card "Refreshing…", `refresh_finished` clears the mark, and
 *   `refresh_recorded` updates the card's last refresh and last fallback. The
 *   page never POSTs a refresh on its own: a POST is an operator's refresh,
 *   outside the trigger's bounds.
 * - Order (AL28): the page opens in the saved sort, or the 5h
 *   underutilization order when none is saved, and saves a new choice in
 *   `localStorage` (`SORT_STORAGE_KEY`), as the theme is kept.
 * - The hub's view (AL41; spec § WebUI dashboard, "The view line"): from
 *   AL40 the daemon's answers are the hub's fleet view, relayed, or its
 *   local copy, and say which in `view`. The page's requests do not change.
 *   The view line follows the list's and the snapshot's `view` and the
 *   stream's `view` event (a fresh `snapshot` follows it).
 *   `device_status_updated` (another device's collector state or refreshes
 *   changed) re-reads the accounts it names and applies their refresh marks
 *   and records in place, one re-read at a time (the events that arrive
 *   meanwhile are re-read together after it, so a burst costs two rounds);
 *   it re-reads the list when it names an account the page does not hold,
 *   or many. While the page shows a named hub's view, a manual refresh's
 *   outcome line waits for the daemon's `refresh_pushed` before it says the
 *   hub has the reading.
 * - One adaptive layout (operator principle of 2026-11-02; spec § WebUI
 *   dashboard, "One adaptive layout"): the page draws the one dashboard in
 *   every data state. Before the first list it is the same table with a
 *   loading placeholder, and after a failed first read an "unavailable"
 *   one under the error banner; there is no separate loading or error
 *   layout. Only the sign-in notice replaces it: without a signed-in
 *   window there is no data to adapt to.
 */

import { Title } from '@solidjs/meta';
import { useLocation } from '@solidjs/router';
import { createEffect, createMemo, createSignal, onCleanup, onMount, Show } from 'solid-js';
import type {
  AccountLimits,
  AccountLimitsDeviceStatusUpdated,
  AccountLimitsEvent,
} from '@agent-harbor/rest-client';

import { AccountLimitsDashboard, type LiveMode } from '~/components/portal';
import { apiClient } from '~/lib/api';
import { SIGN_IN_COMMAND, isSignInRequiredError } from '~/lib/chat-history-access';
import {
  COUNTDOWN_TICK_MS,
  DEFAULT_FILTERS,
  POLL_FALLBACK_INTERVAL_MS,
  SORT_STORAGE_KEY,
  accountIdFromHash,
  applyCredentialsUpdated,
  applyDeviceStatus,
  applyRefreshActivityFinished,
  applyRefreshActivityStarted,
  applyRefreshFinished,
  applyRefreshPushed,
  applyRefreshRecorded,
  applyRefreshStarted,
  applySyncStatus,
  applyView,
  parseSortPreference,
  applyWindowUpdated,
  refreshAccepted,
  refreshFailed,
  refreshFailureMessage,
  refreshRefused,
  refreshRequested,
  serverNowMs,
  toRefreshAllModel,
  type RefreshAllState,
  type RefreshStates,
  stateFromList,
  toDashboardModel,
  toPendingDashboardModel,
  type AccountLimitsFilters,
  type AccountLimitsSortMode,
  type AccountLimitsState,
} from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

type LoadStatus = 'loading' | 'ready' | 'sign-in' | 'error';

/**
 * The most accounts one `device_status_updated` re-reads one by one (AL41);
 * an event naming more re-reads the list in one request instead.
 */
const DEVICE_STATUS_REREAD_LIMIT = 8;

/** The saved sort, or the default when none is saved or storage cannot be read. */
function readSortPreference(): AccountLimitsSortMode {
  try {
    return parseSortPreference(
      typeof window === 'undefined' ? null : window.localStorage.getItem(SORT_STORAGE_KEY),
    );
  } catch {
    return parseSortPreference(null);
  }
}

export default function PortalAccountLimitsPage() {
  const [data, setData] = createSignal<AccountLimitsState | null>(null);
  const [status, setStatus] = createSignal<LoadStatus>('loading');
  const [error, setError] = createSignal<string | undefined>(undefined);
  const [live, setLive] = createSignal<LiveMode>('connecting');
  // The chosen order is a per-browser preference (AL28), kept in
  // `localStorage` as the theme is; the default is the 5-hour
  // underutilization order. Storage may be unavailable (a private window, a
  // policy), which leaves the default and is never an error.
  const [sort, setSortSignal] = createSignal<AccountLimitsSortMode>(readSortPreference());
  const setSort = (next: AccountLimitsSortMode) => {
    setSortSignal(next);
    try {
      window.localStorage.setItem(SORT_STORAGE_KEY, next);
    } catch {
      // Not saved; the choice still applies to this page.
    }
  };
  const [filters, setFilters] = createSignal<AccountLimitsFilters>(DEFAULT_FILTERS);
  const [localNow, setLocalNow] = createSignal(Date.now());
  const [refreshStates, setRefreshStates] = createSignal<RefreshStates>({});
  const [refreshAllState, setRefreshAllState] = createSignal<RefreshAllState>({ phase: 'idle' });
  // The account a link opened the page on (`#<account_id>`, from the
  // Credentials page, AL7). Its card is marked, and scrolled to once it is
  // drawn: the list arrives after the browser looked for the fragment. Read
  // from the router's location, which a client-side navigation updates
  // before `window.location` (the page mounts first).
  const location = useLocation();
  const focusAccountId = createMemo(() => accountIdFromHash(location.hash));
  let scrolledTo: string | null = null;

  let stream: EventSource | undefined;
  let pollTimer: ReturnType<typeof setInterval> | undefined;
  let disposed = false;

  /** Re-read the list. Returns false when this WebUI must sign in first. */
  const reload = async (): Promise<boolean> => {
    try {
      const list = await apiClient.listAccountLimits();
      if (disposed) return true;
      setData(stateFromList(list, Date.now()));
      setStatus('ready');
      setError(undefined);
      return true;
    } catch (caught) {
      if (disposed) return true;
      if (isSignInRequiredError(caught)) {
        // Nothing more can be read until the user signs in (a new window).
        stream?.close();
        stopPolling();
        setStatus('sign-in');
        return false;
      }
      // Keep the last list on screen; say that it could not be refreshed.
      setError(caught instanceof Error ? caught.message : String(caught));
      if (data() === null) setStatus('error');
      return true;
    }
  };

  const startPolling = () => {
    setLive('polling');
    if (pollTimer !== undefined) return;
    pollTimer = setInterval(() => {
      void reload().then(signedIn => {
        // The browser retries a dropped stream itself, but gives up for good
        // on a refused one (a non-200 answer, e.g. while the daemon restarts).
        // Once a poll succeeds the daemon answers again, so open a new stream
        // rather than polling for as long as the page stays open.
        if (
          signedIn &&
          !disposed &&
          stream !== undefined &&
          stream.readyState === EventSource.CLOSED
        ) {
          stream.close();
          stream = undefined;
          subscribe();
        }
      });
    }, POLL_FALLBACK_INTERVAL_MS);
  };

  const stopPolling = () => {
    if (pollTimer !== undefined) clearInterval(pollTimer);
    pollTimer = undefined;
  };

  const onEvent = (event: AccountLimitsEvent) => {
    const receivedAt = Date.now();
    stopPolling();
    setLive('live');
    setStatus('ready');
    const current = data();
    if (event.type === 'snapshot') {
      setData(stateFromList(event.data, receivedAt));
      return;
    }
    // Manual-refresh progress (AL11b), of this page's refreshes and anyone
    // else's: the button and outcome line. The refreshed windows arrive as
    // `window_updated`.
    // AL26: every refresh, the daemon's own included, also marks its card
    // "Refreshing…" live and clears the mark when it ends; the page never
    // asks for a refresh on its own (spec § "The WebUI refreshes live").
    if (event.type === 'refresh_started') {
      setRefreshStates(states => applyRefreshStarted(states, event.data));
      if (current !== null) {
        const result = applyRefreshActivityStarted(current, event.data);
        if (result.applied) setData(result.state);
      }
      return;
    }
    if (event.type === 'refresh_finished') {
      // AL41: under the hub's view the reading is in once the hub has it
      // (`refresh_pushed`), not when the refresh ends on this device. Only a
      // daemon relaying a named hub pushes: a hub marks its own answers
      // without a name, and sends no `refresh_pushed` (its readings are in).
      const awaitPush =
        current?.view?.origin === 'hub' &&
        typeof current.view.hub === 'string' &&
        current.view.hub !== '';
      setRefreshStates(states => applyRefreshFinished(states, event.data, { awaitPush }));
      if (current !== null) {
        const result = applyRefreshActivityFinished(current, event.data);
        if (result.applied) setData(result.state);
      }
      return;
    }
    // AL26: the account's last refresh and last fallback.
    if (event.type === 'refresh_recorded') {
      if (current !== null) {
        const result = applyRefreshRecorded(current, event.data, receivedAt);
        if (result.applied) setData(result.state);
      }
      return;
    }
    // The daemon's server synchronization (AL16): the header line.
    if (event.type === 'sync_status') {
      if (current !== null) setData(applySyncStatus(current, event.data));
      return;
    }
    // AL40/AL41: the data now comes from another origin (the hub was lost,
    // or is back). The view line changes at once; the fresh `snapshot` that
    // follows replaces the accounts.
    if (event.type === 'view') {
      if (current !== null) setData(applyView(current, event.data));
      return;
    }
    // AL41: the hub acknowledged a manual refresh's rows, or not.
    if (event.type === 'refresh_pushed') {
      setRefreshStates(states => applyRefreshPushed(states, event.data));
      return;
    }
    // AL39/AL41: a device's collector state or refreshes changed on the hub;
    // the event names the accounts only, so they are re-read.
    if (event.type === 'device_status_updated') {
      queueDeviceStatus(event.data, receivedAt);
      return;
    }
    if (current === null) {
      void reload();
      return;
    }
    const result =
      event.type === 'window_updated'
        ? applyWindowUpdated(current, event.data, receivedAt)
        : applyCredentialsUpdated(current, event.data, receivedAt);
    if (result.applied) setData(result.state);
    else void reload();
  };

  /**
   * The `device_status_updated` events not yet re-read: the union of the
   * accounts they name, with the latest event's time. A hub sends one per
   * accepted push of every device (each device pushes on every local write,
   * debounced 250 ms), so a fleet's busy minute is a burst of them.
   */
  let deviceStatusPending: {
    deviceId: string;
    accounts: Set<string>;
    nowMs: number;
    receivedAt: number;
  } | null = null;
  /** A re-read is in flight; events meanwhile wait in {@link deviceStatusPending}. */
  let deviceStatusRunning = false;

  /**
   * Queue a `device_status_updated` and drain the queue: at most one re-read
   * (of at most {@link DEVICE_STATUS_REREAD_LIMIT} accounts, or the list) is
   * in flight at a time, and the events that arrive meanwhile are re-read
   * together once it ends, so a burst costs two rounds, not one per event,
   * and an older answer never lands after a newer one.
   */
  const queueDeviceStatus = (event: AccountLimitsDeviceStatusUpdated, receivedAt: number) => {
    const pending = deviceStatusPending ?? {
      deviceId: event.device_id,
      accounts: new Set<string>(),
      nowMs: event.now_ms,
      receivedAt,
    };
    for (const accountId of event.accounts) pending.accounts.add(accountId);
    pending.deviceId = event.device_id;
    pending.nowMs = event.now_ms;
    pending.receivedAt = receivedAt;
    deviceStatusPending = pending;
    if (deviceStatusRunning) return;
    deviceStatusRunning = true;
    void (async () => {
      try {
        while (deviceStatusPending !== null && !disposed) {
          const batch = deviceStatusPending;
          deviceStatusPending = null;
          await applyDeviceStatusEvent(
            { device_id: batch.deviceId, accounts: [...batch.accounts], now_ms: batch.nowMs },
            batch.receivedAt,
          );
        }
      } finally {
        deviceStatusRunning = false;
      }
    })();
  };

  /**
   * `device_status_updated`: re-read the accounts it names (the hub's view,
   * through the daemon) and apply their refresh marks and records. The list
   * is re-read instead when the event names many accounts, when a re-read
   * fails, or when an account is not on the page.
   */
  const applyDeviceStatusEvent = async (
    event: AccountLimitsDeviceStatusUpdated,
    receivedAt: number,
  ): Promise<void> => {
    if (data() === null || event.accounts.length > DEVICE_STATUS_REREAD_LIMIT) {
      await reload();
      return;
    }
    let reread: AccountLimits[];
    try {
      reread = await Promise.all(
        event.accounts.map(accountId => apiClient.getAccountLimits(accountId)),
      );
    } catch {
      if (!disposed) await reload();
      return;
    }
    if (disposed) return;
    // The state as it is now: other events may have arrived meanwhile.
    const latest = data();
    if (latest === null) return;
    const result = applyDeviceStatus(latest, event, reread, receivedAt);
    if (result.applied) setData(result.state);
    else await reload();
  };

  const subscribe = () => {
    if (typeof EventSource === 'undefined') {
      startPolling();
      return;
    }
    try {
      stream = apiClient.subscribeAccountLimits(onEvent);
    } catch {
      startPolling();
      return;
    }
    // The browser retries a dropped stream by itself; poll meanwhile, and
    // stop once it delivers again (`onEvent`). A refused stream closes for good.
    stream.addEventListener('error', () => startPolling());
  };

  onMount(() => {
    const tick = setInterval(() => setLocalNow(Date.now()), COUNTDOWN_TICK_MS);
    onCleanup(() => clearInterval(tick));
    void reload().then(signedIn => {
      if (signedIn && !disposed) subscribe();
    });
  });

  onCleanup(() => {
    disposed = true;
    stream?.close();
    stopPolling();
  });

  /** The server's time now: refresh states and `until_ms` are on its clock. */
  const serverNow = (): number => {
    const state = data();
    return state === null ? Date.now() : serverNowMs(state, Date.now());
  };

  /** The HTTP status of an error the REST client threw, `null` for none (a network failure). */
  const statusOf = (caught: unknown): number | null => {
    const status = (caught as { status?: unknown } | null)?.status;
    return typeof status === 'number' ? status : null;
  };

  /** A card's Refresh button. */
  const refreshAccount = async (accountId: string): Promise<void> => {
    setRefreshStates(states => refreshRequested(states, accountId, serverNow()));
    try {
      const result = await apiClient.refreshAccountLimits(accountId);
      if (disposed) return;
      setRefreshStates(states =>
        result.status === 'accepted'
          ? refreshAccepted(states, result.accepted, serverNow())
          : refreshRefused(states, accountId, result.refused, serverNow()),
      );
    } catch (caught) {
      if (disposed) return;
      setRefreshStates(states =>
        refreshFailed(states, accountId, refreshFailureMessage(statusOf(caught)), serverNow()),
      );
    }
  };

  /** "Refresh all": every card it started or skipped says how it went. */
  const refreshAll = async (): Promise<void> => {
    setRefreshAllState({ phase: 'requesting' });
    try {
      const result = await apiClient.refreshAccountLimits();
      if (disposed) return;
      if (result.status === 'accepted') {
        setRefreshStates(states => refreshAccepted(states, result.accepted, serverNow()));
        setRefreshAllState({
          phase: 'accepted',
          started: result.accepted.accounts.length,
          skipped: result.accepted.skipped?.length ?? 0,
        });
      } else {
        // The all-accounts route answers 202 even when it starts nothing; a
        // refusal here is a server this page does not know.
        setRefreshAllState({ phase: 'failed', message: refreshFailureMessage(409) });
      }
    } catch (caught) {
      if (disposed) return;
      setRefreshAllState({ phase: 'failed', message: refreshFailureMessage(statusOf(caught)) });
    }
  };

  const model = createMemo(() => {
    const state = data();
    // No list yet: the same dashboard with the table's loading placeholder,
    // or, once the first read failed, its "could not be read" one. Keyed on
    // the error, not the load status: a stream event that carries no list
    // (a `view` change) sets the status to `ready` while nothing has been
    // read, and the placeholder must agree with the error banner above it.
    if (state === null)
      return toPendingDashboardModel(error() !== undefined ? 'unavailable' : 'loading');
    return toDashboardModel(state.accounts, sort(), filters(), serverNowMs(state, localNow()), {
      refreshStates: refreshStates(),
      ...(state.syncStatus ? { syncStatus: state.syncStatus } : {}),
      ...(state.view ? { view: state.view } : {}),
      live: live(),
    });
  });

  const refreshAllModel = createMemo(() => {
    const state = data();
    const now = state === null ? localNow() : serverNowMs(state, localNow());
    const button = toRefreshAllModel(refreshAllState(), refreshStates(), now);
    // Until the list is read there is nothing to refresh: the button stays
    // in its place (one layout), unusable.
    return state === null ? { ...button, disabled: true } : button;
  });

  createEffect(() => {
    const target = focusAccountId();
    // Tracks the model (rebuilt every second, and on a filter change) as
    // before; no row exists while it is a placeholder.
    if (model().placeholder !== null || target === null || target === scrolledTo) return;
    // After this render, so the card exists. An account the page does not
    // list (removed from the registry, or filtered out) is not scrolled to.
    queueMicrotask(() => {
      const card = document.getElementById(target);
      if (card === null) return;
      scrolledTo = target;
      card.scrollIntoView({ block: 'center' });
      card.focus({ preventScroll: true });
    });
  });

  return (
    <>
      <Title>Account limits - Agent Harbor Portal</Title>
      <div class="space-y-6" data-testid="account-limits-page">
        <div>
          <h2 class="text-xl font-semibold text-heading">Agent account limits</h2>
          <p class="mt-1 text-sm text-secondary">
            Usage-limit windows, reset times and credential expiry for every agent account.
          </p>
        </div>

        <Show when={status() === 'sign-in'}>
          <div
            role="status"
            data-testid="account-limits-sign-in-required"
            class={`rounded-lg border ${SESSION_CARD_SURFACE} px-4 py-3 text-sm text-secondary`}
          >
            <p class="font-medium text-primary">Sign in to see your account limits</p>
            <p class="mt-1">
              This window is not signed in to the Agent Harbor daemon, so it cannot show your
              accounts. Run <code class="font-mono">{SIGN_IN_COMMAND}</code> in a terminal to open a
              signed-in window.
            </p>
          </div>
        </Show>

        <Show when={error()}>
          <div
            role="alert"
            class="rounded-lg border border-status-error/30 bg-status-error/10 px-4 py-2 text-xs text-status-error"
            data-testid="account-limits-error"
          >
            Could not read the account limits: {error()}
          </div>
        </Show>

        {/*
          One adaptive layout (spec § WebUI dashboard, "One adaptive
          layout"): the dashboard is drawn in every data state, loading and
          an unreadable list included; only its banners, lines, cells and
          the table body's placeholder change. The sign-in notice is not a
          data state: it is the page's gate, and shows instead.
        */}
        <Show when={status() !== 'sign-in'}>
          <AccountLimitsDashboard
            model={model()}
            sort={sort()}
            onSortChange={setSort}
            filters={filters()}
            onFiltersChange={setFilters}
            live={live()}
            focusAccountId={focusAccountId()}
            onRefresh={accountId => void refreshAccount(accountId)}
            onRefreshAll={() => void refreshAll()}
            refreshAll={refreshAllModel()}
          />
        </Show>
      </div>
    </>
  );
}
