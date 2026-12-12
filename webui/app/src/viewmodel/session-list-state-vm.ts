/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sessions sidebar's list state (specs/WebUI-Task-Details-Page.md,
 * TDP-AREQ12).
 *
 * The sidebar used to read its list with `catch { return null }`, so any
 * failed read (a 429 under rapid Next, a step-up challenge, a network error)
 * replaced the list with nothing and the sidebar fell back to the single
 * current session. The state here makes that impossible by construction:
 *
 * - `items` only ever changes on a *successful* read ({@link applySuccess}).
 * - A failed read leaves `items` as they were and turns `status` stale with a
 *   reason the UI can show ({@link applyFailure}).
 * - Only a successful read that returned no sessions renders an empty list.
 * - The focused session is always present in what is shown
 *   ({@link pinFocused}), so the list is never empty while a session is open.
 * - Rapid requests never stack: {@link SingleFlight} runs one read at a time
 *   and folds the requests that arrive meanwhile into one trailing read.
 *
 * Pure TypeScript with no framework imports, like the other view models.
 */

import { ApiClientError } from '@agent-harbor/rest-client';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/** Why the shown list may be out of date. */
export type StaleReason =
  | 'rate_limited' // 429
  | 'unauthorized' // 401: the sign-in lapsed
  | 'forbidden' // 403 without a step-up challenge
  | 'step_up' // 403 carrying `errors.stepUpMethods`: "Confirm it is you"
  | 'network' // the request never got a response
  | 'server' // 5xx
  | 'unknown';

export type ListStatus =
  | { kind: 'fresh' }
  | { kind: 'refreshing' }
  | {
      kind: 'stale';
      reason: StaleReason;
      /** The failure itself, for callers that react to its details (a sign-in or step-up prompt). */ error?: unknown;
    };

export interface SessionListState<T> {
  /** The last list a successful read returned. Never cleared by a failure. */
  items: T[];
  status: ListStatus;
  /** Whether any read has succeeded yet; tells "empty" from "not loaded". */
  hasLoaded: boolean;
}

export function initialListState<T>(): SessionListState<T> {
  return { items: [], status: { kind: 'fresh' }, hasLoaded: false };
}

/** Marks a read as under way; the items stay. */
export function startRefresh<T>(state: SessionListState<T>): SessionListState<T> {
  return { ...state, status: { kind: 'refreshing' } };
}

/** A successful read replaces the items, empty or not. */
export function applySuccess<T>(state: SessionListState<T>, items: T[]): SessionListState<T> {
  return { ...state, items, status: { kind: 'fresh' }, hasLoaded: true };
}

/** A failed read keeps the items and records why they may be stale. */
export function applyFailure<T>(state: SessionListState<T>, error: unknown): SessionListState<T> {
  return { ...state, status: { kind: 'stale', reason: classifyListFailure(error), error } };
}

/** Whether a problem document carries the daemon's step-up challenge. */
function hasStepUpChallenge(error: ApiClientError): boolean {
  // A refusal the caller already parsed carries the requirement itself.
  if ((error as { stepUp?: unknown }).stepUp != null) return true;
  const errors = (error.apiError as { errors?: { stepUpMethods?: unknown } } | undefined)?.errors;
  return Array.isArray(errors?.stepUpMethods) && errors.stepUpMethods.length > 0;
}

/**
 * The reason a list read failed. A step-up challenge is a 403 whose problem
 * document names the confirmation methods (the shape `stepUpRequirement`
 * reads in `lib/data-access.ts`).
 */
export function classifyListFailure(error: unknown): StaleReason {
  if (error instanceof ApiClientError) {
    if (error.status === 429) return 'rate_limited';
    if (error.status === 401) return 'unauthorized';
    if (error.status === 403) return hasStepUpChallenge(error) ? 'step_up' : 'forbidden';
    if (error.status >= 500) return 'server';
    return 'unknown';
  }
  // `fetch` rejects with a TypeError when no response arrives.
  if (error instanceof TypeError) return 'network';
  return 'unknown';
}

/** The longest server-supplied reason the sidebar repeats. */
const MAX_SERVER_DETAIL = 500;

/**
 * The `detail` of a 5xx problem document (RFC 9457), made safe to show: control
 * characters become spaces, whitespace collapses, and an overlong text is cut.
 * `undefined` when the error carries no usable detail.
 */
function serverDetail(error: unknown): string | undefined {
  if (!(error instanceof ApiClientError) || error.status < 500) return undefined;
  const detail = (error.apiError as { detail?: unknown } | undefined)?.detail;
  if (typeof detail !== 'string') return undefined;
  const text = detail
    // eslint-disable-next-line no-control-regex
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim();
  if (text === '') return undefined;
  return text.length > MAX_SERVER_DETAIL ? `${text.slice(0, MAX_SERVER_DETAIL)}…` : text;
}

/**
 * The sentence the sidebar shows for a stale list. A server that answered with
 * a reason (a 503 saying the Keychain must be approved, say) is quoted rather
 * than reported as not answering: the reason is the operator's next step.
 */
export function staleMessage(reason: StaleReason, error?: unknown): string {
  switch (reason) {
    case 'rate_limited':
      return format(t`Too many requests. Showing the last list.`);
    case 'unauthorized':
      return format(t`Signed out. Showing the last list.`);
    case 'step_up':
      return format(t`Confirm it is you to refresh this list. Showing the last list.`);
    case 'forbidden':
      return format(t`Not allowed to refresh this list. Showing the last list.`);
    case 'network':
      return format(t`Offline. Showing the last list.`);
    case 'server': {
      const detail = serverDetail(error);
      return detail
        ? format(
            t({
              comment:
                "The placeholder is the server's own reason, verbatim, ending in its own punctuation.",
            })`The server says: ${detail} Showing the last list.`,
          )
        : format(t`The server did not answer. Showing the last list.`);
    }
    default:
      return format(t`Could not refresh. Showing the last list.`);
  }
}

export interface PinnedList<T> {
  items: T[];
  /** The id that was added because the list lacked it, or `null`. */
  pinnedId: string | null;
}

/**
 * `items` with the focused session guaranteed present. A focused session the
 * list does not (yet) contain is added at the end, built by `make`, so the
 * sidebar is never empty while a session is open and the highlight has a row.
 */
export function pinFocused<T extends { id: string }>(
  items: T[],
  focusedId: string | undefined,
  make: (id: string) => T,
): PinnedList<T> {
  if (!focusedId || items.some(item => item.id === focusedId)) {
    return { items, pinnedId: null };
  }
  return { items: [...items, make(focusedId)], pinnedId: focusedId };
}

/**
 * Runs `task` one at a time. A request that arrives while one is running does
 * not start another; all such requests share one trailing run that starts when
 * the current one ends. So any number of rapid requests cost at most two
 * runs, and the last request is always served by a run that started after it.
 */
export class SingleFlight {
  private running: Promise<void> | null = null;
  private trailing: Promise<void> | null = null;

  constructor(private readonly task: () => Promise<void>) {}

  /** Resolves when a run that started after this call has ended. */
  request(): Promise<void> {
    if (!this.running) {
      this.running = this.run();
      return this.running;
    }
    if (!this.trailing) {
      this.trailing = this.running
        .catch(() => undefined)
        .then(() => {
          this.trailing = null;
          this.running = this.run();
          return this.running;
        });
    }
    return this.trailing;
  }

  /** Resolves when nothing is running or queued. */
  async idle(): Promise<void> {
    while (this.running || this.trailing) {
      await (this.trailing ?? this.running)?.catch(() => undefined);
    }
  }

  private async run(): Promise<void> {
    try {
      await this.task();
    } finally {
      this.running = null;
    }
  }
}
