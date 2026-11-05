/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Native notifications for pinned accounts (`specs/Account-Limits-Dashboard.md`
 * § Electron app, milestone AL21).
 *
 * When the operator turns them on (`gui.accountLimitsNotifications`, off by
 * default) and pins accounts (`gui.pinnedAccounts`), the app notifies when a
 * pinned account becomes available again after being limited, or when one of
 * its windows crosses 90 %. The events come from the daemon's account limits
 * stream, `GET /api/v1/account-limits/events`, which the main process reads
 * with the GUI token (the same credential the window's data requests carry;
 * it never enters a renderer).
 *
 * The module has two parts, both without an `electron` import so they are
 * unit-tested directly (`__tests__/account-limits-notifications.test.ts`):
 *
 * - {@link AccountLimitsNotifier}, the pure decision: it follows every
 *   account's availability and window percentages across events and says
 *   which notifications to show;
 * - {@link AccountLimitsEventFeed}, the stream reader: an SSE client over
 *   `fetch` (EventSource cannot send the `Authorization` header) that
 *   reconnects with backoff.
 *
 * On the hub view (AL41; spec § Electron app, "On the hub view"): from AL40
 * the daemon's stream relays the hub's fleet view, so a reading of another
 * device (an executor, another workstation) notifies here too. When the hub
 * is lost or comes back, the stream sends a `view` event and then a fresh
 * `snapshot` of the other origin (the local copy, or the hub's view). That
 * snapshot is a baseline, as the first snapshot of a new connection is: the
 * two origins can disagree about an account (the copy lags the hub), and a
 * switch between them is no change of the account, so it never notifies.
 *
 * Privacy: a notification names the account by its display name and a window
 * by its kind, nothing else. It never carries a token, a credential detail,
 * a device id or a percentage the provider reported beyond the 90 % mark.
 */

import type {
  AccountAvailability,
  AccountLimitWindow,
  AccountLimitsEvent,
  AccountLimitsList,
} from '@agent-harbor/rest-client';
import { windowLabel } from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';

import { UI_TOKEN_SCHEME, type GuiCredential } from './daemon-ui-token';

// ============================================================================
// Decision
// ============================================================================

/** The used percentage at or above which a window is "near its limit". */
export const CROSSING_PERCENT = 90;

/**
 * The shortest interval between two notifications of the same kind for the
 * same account (and window): an account whose availability or percentage
 * flaps across the line is notified about once, not on every flap.
 */
export const NOTIFICATION_DEBOUNCE_MS = 30 * 60_000;

/** The settings the decision reads (the `gui` section of the app config). */
export interface AccountLimitsNotificationSettings {
  /** `gui.accountLimitsNotifications`; off by default. */
  enabled: boolean;
  /** `gui.pinnedAccounts`: dashboard account ids (`<agent>:<name>`). */
  pinnedAccounts: readonly string[];
}

/** One notification to show. */
export interface AccountLimitNotification {
  accountId: string;
  /** `available`: limited, now usable again; `crossed`: a window reached 90 %. */
  kind: 'available' | 'crossed';
  /** The window that crossed (`<window_kind>:<scope>`), for `crossed` only. */
  windowKey?: string;
  title: string;
  body: string;
}

/** How an account's availability reads for the "available again" rule. */
type AvailabilityClass = 'available' | 'limited' | 'unknown';

/**
 * `now` is available; `at` (limited until a known time) and an unknown state
 * because the limit's reset is unknown are limited; anything else (signed out,
 * stale, no source) says nothing about the limit.
 */
export function availabilityClass(availability: AccountAvailability): AvailabilityClass {
  if (availability.state === 'now') return 'available';
  if (availability.state === 'at' || availability.reason === 'limited_reset_unknown') {
    return 'limited';
  }
  return 'unknown';
}

/**
 * A window's used percentage for the 90 % rule, `null` when it has none: a
 * credits balance is never a percentage, and a rolled-over window reads 0 %.
 */
function percentOf(window: AccountLimitWindow): number | null {
  if (window.window_kind === 'credits') return null;
  if (window.freshness === 'rolled_over') return 0;
  return typeof window.used_percent === 'number' && Number.isFinite(window.used_percent)
    ? window.used_percent
    : null;
}

function windowKey(window: AccountLimitWindow): string {
  return `${window.window_kind}:${window.scope}`;
}

interface AccountState {
  /** The account's display name (`AccountLimits.name`). */
  name: string;
  /**
   * The last availability that said something about the limit: an `unknown`
   * reading (stale, signed out) does not replace it, so an account that was
   * limited, went stale and came back available is "available again".
   */
  lastKnown: AvailabilityClass;
  /** The last used percentage seen per window key. */
  percents: Map<string, number>;
}

/** The display name from an account id when no list named it (`claude:work-a` -> `work-a`). */
function nameFromId(accountId: string): string {
  const colon = accountId.indexOf(':');
  return colon >= 0 ? accountId.slice(colon + 1) : accountId;
}

/**
 * Follows the account limits stream and decides which notifications to
 * show. It keeps state for every account, pinned or not, so pinning an
 * account or turning notifications on mid-session never fires on a change
 * that happened earlier: the first reading of an account or a window is a
 * baseline, not a transition.
 */
export class AccountLimitsNotifier {
  private readonly accounts = new Map<string, AccountState>();
  private readonly lastNotifiedAt = new Map<string, number>();
  private readonly now: () => number;
  private readonly debounceMs: number;
  /**
   * The origin of the data last applied (`view.origin`; AL41), `null` until
   * an event said; an answer without `view` (a daemon older than AL40) reads
   * as `local`.
   */
  private origin: string | null = null;
  /** The next `snapshot` is a baseline: a new connection, or another origin. */
  private baselineNext = false;

  constructor(options: { now?: () => number; debounceMs?: number } = {}) {
    this.now = options.now ?? Date.now;
    this.debounceMs = options.debounceMs ?? NOTIFICATION_DEBOUNCE_MS;
  }

  /**
   * Forget every account (not the debounce), so the next reading is a
   * baseline again. Called when the stream stops because notifications were
   * turned off: turning them on later must not report what changed meanwhile.
   */
  reset(): void {
    this.accounts.clear();
    this.origin = null;
    this.baselineNext = false;
  }

  /**
   * The stream (re)connected: its first `snapshot` is a baseline (spec
   * § Electron app: reconnecting the stream does not notify). The accounts
   * are kept, so a change after it is still a transition.
   */
  rebaseline(): void {
    this.baselineNext = true;
  }

  /** Apply one stream event; returns the notifications to show now. */
  handle(
    event: AccountLimitsEvent,
    settings: AccountLimitsNotificationSettings,
  ): AccountLimitNotification[] {
    const candidates: AccountLimitNotification[] = [];
    switch (event.type) {
      case 'view':
        // AL41: the hub was lost or is back; the fresh `snapshot` that
        // follows is of the other origin, and a baseline.
        this.noteOrigin(event.data.origin);
        break;
      case 'snapshot': {
        // A snapshot whose own view names another origin than the data so
        // far is a baseline too, whether or not a `view` event came first
        // (a relayed subscriber's first snapshot comes from a list read).
        this.noteOrigin(event.data.view?.origin ?? 'local');
        if (this.baselineNext) {
          this.baselineNext = false;
          // Applied into a list that is dropped: the readings become the
          // accounts' state, and no transition is reported.
          this.applyList(event.data, []);
        } else {
          this.applyList(event.data, candidates);
        }
        break;
      }
      case 'window_updated':
        this.applyAvailability(event.data.account_id, null, event.data.availability, candidates);
        this.applyWindow(event.data.account_id, event.data.window, candidates);
        break;
      case 'credentials_updated':
        this.applyAvailability(event.data.account_id, null, event.data.availability, candidates);
        break;
      default:
        // Refresh progress, sync and device status, and the hub's
        // acknowledgement of a refresh say nothing about availability.
        break;
    }
    return this.admit(candidates, settings);
  }

  /** Record the data's origin; a change makes the next snapshot a baseline. */
  private noteOrigin(origin: string): void {
    if (this.origin !== null && this.origin !== origin) this.baselineNext = true;
    this.origin = origin;
  }

  private applyList(list: AccountLimitsList, out: AccountLimitNotification[]): void {
    for (const account of list.accounts) {
      this.applyAvailability(account.account_id, account.name, account.availability, out);
      for (const window of account.windows) this.applyWindow(account.account_id, window, out);
    }
  }

  private stateOf(accountId: string, name: string | null): AccountState {
    let state = this.accounts.get(accountId);
    if (state === undefined) {
      state = {
        name: name ?? nameFromId(accountId),
        lastKnown: 'unknown',
        percents: new Map(),
      };
      this.accounts.set(accountId, state);
    } else if (name !== null) {
      state.name = name;
    }
    return state;
  }

  private applyAvailability(
    accountId: string,
    name: string | null,
    availability: AccountAvailability,
    out: AccountLimitNotification[],
  ): void {
    const state = this.stateOf(accountId, name);
    const next = availabilityClass(availability);
    if (next === 'unknown') return;
    if (state.lastKnown === 'limited' && next === 'available') {
      out.push({
        accountId,
        kind: 'available',
        title: `Account available: ${state.name}`,
        body: `${state.name} can be used again.`,
      });
    }
    state.lastKnown = next;
  }

  private applyWindow(
    accountId: string,
    window: AccountLimitWindow,
    out: AccountLimitNotification[],
  ): void {
    const state = this.stateOf(accountId, null);
    const percent = percentOf(window);
    if (percent === null) return;
    const key = windowKey(window);
    const previous = state.percents.get(key);
    if (previous !== undefined && previous < CROSSING_PERCENT && percent >= CROSSING_PERCENT) {
      // The kind only: a scope names a model or a feature, which the
      // notification does not need.
      const label = windowLabel({ ...window, scope: '' });
      out.push({
        accountId,
        kind: 'crossed',
        windowKey: key,
        title: `Account near its limit: ${state.name}`,
        body: `${label} window of ${state.name} is above ${CROSSING_PERCENT} %.`,
      });
    }
    state.percents.set(key, percent);
  }

  /** Keep the notifications the settings allow and the debounce lets through. */
  private admit(
    candidates: AccountLimitNotification[],
    settings: AccountLimitsNotificationSettings,
  ): AccountLimitNotification[] {
    if (!settings.enabled || candidates.length === 0) return [];
    const pinned = new Set(settings.pinnedAccounts);
    const now = this.now();
    const admitted: AccountLimitNotification[] = [];
    for (const candidate of candidates) {
      if (!pinned.has(candidate.accountId)) continue;
      const debounceKey = `${candidate.accountId}\u0000${candidate.kind}\u0000${candidate.windowKey ?? ''}`;
      const last = this.lastNotifiedAt.get(debounceKey);
      if (last !== undefined && now - last < this.debounceMs) continue;
      this.lastNotifiedAt.set(debounceKey, now);
      admitted.push(candidate);
    }
    return admitted;
  }
}

// ============================================================================
// Stream
// ============================================================================

/**
 * The longest account limits event the stream reader holds, in characters. A
 * snapshot of every account is a few kilobytes; 4 Mi characters leaves room
 * for hundreds of accounts while keeping a runaway stream's memory bounded.
 */
export const MAX_EVENT_CHARS = 4 * 1024 * 1024;

/** One parsed server-sent event. */
export interface ServerSentEvent {
  event: string;
  data: string;
}

/**
 * An incremental parser of a `text/event-stream` body, after
 * <https://html.spec.whatwg.org/multipage/server-sent-events.html#event-stream-interpretation>:
 * lines end with CRLF, LF or CR; `event:` and `data:` fields (one optional
 * space after the colon), several `data:` lines joined by LF, a blank line
 * dispatching; comments and other fields are ignored.
 *
 * Memory is bounded: an event (its unfinished line and its `data:` lines)
 * longer than `maxEventChars` makes {@link push} throw, so a stream that never
 * ends a line or an event cannot grow the buffer without limit. The feed then
 * drops the stream and reopens it after its backoff.
 */
export class ServerSentEventParser {
  private buffer = '';
  private eventType = '';
  private dataLines: string[] = [];
  private dataChars = 0;
  private sawData = false;
  private readonly maxEventChars: number;

  constructor(maxEventChars: number = MAX_EVENT_CHARS) {
    this.maxEventChars = maxEventChars;
  }

  /** Feed a decoded chunk; returns the events it completed. */
  push(chunk: string): ServerSentEvent[] {
    this.buffer += chunk;
    const events: ServerSentEvent[] = [];
    for (;;) {
      const match = /\r\n|\r|\n/.exec(this.buffer);
      if (match === null) break;
      // A CR at the very end may be the first half of a CRLF still in flight.
      if (match[0] === '\r' && match.index === this.buffer.length - 1) break;
      const line = this.buffer.slice(0, match.index);
      this.buffer = this.buffer.slice(match.index + match[0].length);
      const event = this.line(line);
      if (event !== null) events.push(event);
    }
    if (this.buffer.length + this.dataChars > this.maxEventChars) {
      throw new Error(`an account limits event exceeds ${this.maxEventChars} characters`);
    }
    return events;
  }

  private line(line: string): ServerSentEvent | null {
    if (line === '') {
      const event = this.sawData
        ? { event: this.eventType || 'message', data: this.dataLines.join('\n') }
        : null;
      this.eventType = '';
      this.dataLines = [];
      this.dataChars = 0;
      this.sawData = false;
      return event;
    }
    if (line.startsWith(':')) return null;
    const colon = line.indexOf(':');
    const field = colon < 0 ? line : line.slice(0, colon);
    let value = colon < 0 ? '' : line.slice(colon + 1);
    if (value.startsWith(' ')) value = value.slice(1);
    if (field === 'event') this.eventType = value;
    else if (field === 'data') {
      this.dataLines.push(value);
      this.dataChars += value.length + 1;
      this.sawData = true;
      if (this.dataChars > this.maxEventChars) {
        throw new Error(`an account limits event exceeds ${this.maxEventChars} characters`);
      }
    }
    return null;
  }
}

/** The event types of the account limits stream. */
const ACCOUNT_LIMITS_EVENT_TYPES = new Set<string>([
  'snapshot',
  'window_updated',
  'credentials_updated',
  'refresh_started',
  'refresh_finished',
  'sync_status',
  // AL41: where the data comes from (the hub's view or a local copy).
  'view',
]);

/** A server-sent event as an account limits event, `null` for anything else. */
export function toAccountLimitsEvent(event: ServerSentEvent): AccountLimitsEvent | null {
  if (!ACCOUNT_LIMITS_EVENT_TYPES.has(event.event)) return null;
  try {
    return { type: event.event, data: JSON.parse(event.data) } as AccountLimitsEvent;
  } catch {
    return null;
  }
}

/** The account limits stream URL under the daemon base URL of a credential. */
export function accountLimitsEventsUrl(credential: GuiCredential): string {
  return new URL('api/v1/account-limits/events', credential.url).href;
}

export interface AccountLimitsEventFeedOptions {
  fetchImpl?: typeof fetch;
  setTimeoutImpl?: typeof setTimeout;
  clearTimeoutImpl?: typeof clearTimeout;
  /** The first reconnect delay; doubled per failure up to {@link maxRetryMs}. */
  retryMs?: number;
  maxRetryMs?: number;
  /** The longest event held, in characters (default {@link MAX_EVENT_CHARS}). */
  maxEventChars?: number;
  logger?: Pick<Console, 'warn'>;
  /**
   * Called when a stream is open (the daemon answered `200`), before its
   * first event: the notifier makes that stream's first `snapshot` a
   * baseline ({@link AccountLimitsNotifier.rebaseline}).
   */
  onOpen?: () => void;
}

/**
 * Reads the account limits stream with the GUI token and hands each event to
 * `onEvent`. A refused or dropped stream is reopened after a backoff
 * (5 s doubling to 5 min); a stream that delivered an event resets it.
 * Logs carry the status or the error message, never the token.
 */
export class AccountLimitsEventFeed {
  private readonly onEvent: (event: AccountLimitsEvent) => void;
  private readonly fetchImpl: typeof fetch;
  private readonly setTimeoutImpl: typeof setTimeout;
  private readonly clearTimeoutImpl: typeof clearTimeout;
  private readonly retryMs: number;
  private readonly maxRetryMs: number;
  private readonly maxEventChars: number;
  private readonly logger: Pick<Console, 'warn'>;
  private readonly onOpen: () => void;

  private credential: GuiCredential | null = null;
  private controller: AbortController | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private nextRetryMs: number;
  private generation = 0;

  constructor(
    onEvent: (event: AccountLimitsEvent) => void,
    options: AccountLimitsEventFeedOptions = {},
  ) {
    this.onEvent = onEvent;
    this.fetchImpl = options.fetchImpl ?? fetch;
    this.setTimeoutImpl = options.setTimeoutImpl ?? setTimeout;
    this.clearTimeoutImpl = options.clearTimeoutImpl ?? clearTimeout;
    this.retryMs = options.retryMs ?? 5_000;
    this.maxRetryMs = options.maxRetryMs ?? 5 * 60_000;
    this.maxEventChars = options.maxEventChars ?? MAX_EVENT_CHARS;
    this.logger = options.logger ?? console;
    this.onOpen = options.onOpen ?? (() => {});
    this.nextRetryMs = this.retryMs;
  }

  /** Whether the feed is reading (or waiting to reopen) a stream. */
  isRunning(): boolean {
    return this.credential !== null;
  }

  /** Read the stream of `credential`'s daemon, replacing any earlier one. */
  start(credential: GuiCredential): void {
    if (
      this.credential !== null &&
      this.credential.url === credential.url &&
      this.credential.token === credential.token
    ) {
      return;
    }
    this.stop();
    this.credential = credential;
    this.nextRetryMs = this.retryMs;
    void this.connect(this.generation);
  }

  /** Close the stream and cancel any reconnect. */
  stop(): void {
    this.generation += 1;
    this.credential = null;
    if (this.timer !== null) {
      this.clearTimeoutImpl(this.timer);
      this.timer = null;
    }
    this.controller?.abort();
    this.controller = null;
  }

  private async connect(generation: number): Promise<void> {
    const credential = this.credential;
    if (credential === null || generation !== this.generation) return;
    const controller = new AbortController();
    this.controller = controller;
    try {
      const response = await this.fetchImpl(accountLimitsEventsUrl(credential), {
        headers: {
          accept: 'text/event-stream',
          authorization: `${UI_TOKEN_SCHEME} ${credential.token}`,
        },
        signal: controller.signal,
        // The token is for the daemon only: a redirect, to whatever origin,
        // is a failure, never a request that might carry it elsewhere.
        redirect: 'error',
      });
      if (!response.ok || response.body === null) {
        throw new Error(`the account limits stream answered ${response.status}`);
      }
      if (generation === this.generation) this.onOpen();
      const parser = new ServerSentEventParser(this.maxEventChars);
      const decoder = new TextDecoder();
      const reader = response.body.getReader();
      for (;;) {
        const { done, value } = await reader.read();
        if (done || generation !== this.generation) break;
        for (const sse of parser.push(decoder.decode(value, { stream: true }))) {
          const event = toAccountLimitsEvent(sse);
          if (event === null) continue;
          this.nextRetryMs = this.retryMs;
          try {
            this.onEvent(event);
          } catch (error) {
            this.logger.warn(
              '[account-limits] notification handler failed:',
              error instanceof Error ? error.message : String(error),
            );
          }
        }
      }
    } catch (error) {
      if (!controller.signal.aborted) {
        this.logger.warn(
          '[account-limits] stream unavailable:',
          error instanceof Error ? error.message : String(error),
        );
      }
    } finally {
      // Release the response body whatever ended the read (an oversized
      // event, a handler error): an abandoned body would stay open.
      controller.abort();
      if (this.controller === controller) this.controller = null;
      if (generation === this.generation && this.credential !== null) {
        const delay = this.nextRetryMs;
        this.nextRetryMs = Math.min(this.nextRetryMs * 2, this.maxRetryMs);
        this.timer = this.setTimeoutImpl(() => {
          this.timer = null;
          void this.connect(generation);
        }, delay);
      }
    }
  }
}
