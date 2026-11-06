/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A poll that backs off while nothing changes (PLB-AREQ10).
 *
 * The task page polled its approvals, suggestions and login requests every 2 s,
 * whether or not anything was waiting, and that made an idle page send about 120
 * requests in 30 s. This poll keeps the active cadence while the source has
 * something to report, doubles toward an idle ceiling while it is quiet, and
 * slows to a hidden-tab interval while the document is hidden. A visible tab that
 * comes back to the front polls at once.
 */

/**
 * What one poll tells the scheduler. `gone` means the endpoint does not exist for
 * this source (a hub session whose daemon does not relay it answers 404): the poll
 * parks, sending nothing, until `pollNow` (the key changed, the tab came back).
 */
export type PollOutcome = 'quiet' | 'busy' | 'gone';

/** Whether an error is the server saying the endpoint is not there (HTTP 404). */
export function isEndpointMissing(error: unknown): boolean {
  return (
    typeof error === 'object' && error !== null && (error as { status?: unknown }).status === 404
  );
}

export interface BackedOffPollOptions {
  /** One read. Resolves `'quiet'` when nothing was waiting, `'busy'` otherwise, `'gone'` on a 404. */
  poll: () => Promise<PollOutcome>;
  /** The delay while the source is busy, and the first delay after a change (ms). */
  activeMs: number;
  /** The longest delay while the source stays quiet (ms). */
  idleMs: number;
  /** The delay while the document is hidden (ms). */
  hiddenMs: number;
  /** Whether the document is hidden. Defaults to `document.visibilityState`. */
  isHidden?: () => boolean;
}

export interface BackedOffPoll {
  /** Stop polling and forget the pending timer. */
  stop(): void;
  /** Poll now and restart the cadence from the active delay. */
  pollNow(): void;
}

/** The browser's hidden-tab state; a non-browser run is never hidden. */
function documentIsHidden(): boolean {
  return typeof document !== 'undefined' && document.visibilityState === 'hidden';
}

/**
 * The next delay after a poll. A hidden document waits the hidden interval; a
 * busy source keeps the active one; a quiet source doubles its delay up to the idle
 * ceiling. Exported so the policy is testable without a clock.
 */
export function nextPollDelay(
  options: Pick<BackedOffPollOptions, 'activeMs' | 'idleMs' | 'hiddenMs'>,
  previousMs: number,
  outcome: Exclude<PollOutcome, 'gone'>,
  hidden: boolean,
): number {
  if (hidden) return options.hiddenMs;
  if (outcome === 'busy') return options.activeMs;
  return Math.min(Math.max(previousMs * 2, options.activeMs), options.idleMs);
}

/**
 * Start polling. The first poll runs at once; each later one waits the delay that
 * `nextPollDelay` gives. A poll that rejects counts as quiet, so a failing source
 * is not hammered; the next poll still runs.
 */
export function startBackedOffPoll(options: BackedOffPollOptions): BackedOffPoll {
  const isHidden = options.isHidden ?? documentIsHidden;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let delayMs = options.activeMs;
  let stopped = false;

  const schedule = (ms: number): void => {
    if (timer !== undefined) clearTimeout(timer);
    timer = setTimeout(() => {
      timer = undefined;
      void tick();
    }, ms);
  };

  // One read at a time: a `pollNow` while a read is in flight does not start a second
  // overlapping request; it asks the read that is running to reschedule at the active cadence.
  let inFlight = false;
  let restartRequested = false;

  const tick = async (): Promise<void> => {
    if (stopped || inFlight) return;
    inFlight = true;
    let outcome: PollOutcome;
    try {
      outcome = await options.poll();
    } catch {
      outcome = 'quiet';
    }
    inFlight = false;
    if (stopped) return;
    if (restartRequested) {
      restartRequested = false;
      delayMs = options.activeMs;
    } else if (outcome === 'gone') {
      // Parked: nothing is sent again until `pollNow`.
      return;
    } else {
      delayMs = nextPollDelay(options, delayMs, outcome, isHidden());
    }
    schedule(delayMs);
  };

  // Becoming visible polls at once, from the active cadence again.
  const onVisibilityChange = (): void => {
    if (stopped || isHidden()) return;
    pollNow();
  };
  const listening = typeof document !== 'undefined';
  if (listening) document.addEventListener('visibilitychange', onVisibilityChange);

  const pollNow = (): void => {
    if (stopped) return;
    if (inFlight) {
      restartRequested = true;
      return;
    }
    if (timer !== undefined) clearTimeout(timer);
    timer = undefined;
    delayMs = options.activeMs;
    void tick();
  };

  void tick();

  return {
    stop(): void {
      stopped = true;
      if (timer !== undefined) clearTimeout(timer);
      timer = undefined;
      if (listening) document.removeEventListener('visibilitychange', onVisibilityChange);
    },
    pollNow,
  };
}

/** The longest delay of a quiet source. Hooks share it so the page has one idle cadence. */
export const POLL_IDLE_MS = 15_000;

/** The delay while the document is hidden. */
export const POLL_HIDDEN_MS = 30_000;

/**
 * The longest delay of an approval list. A blocked agent waits on a person, so an
 * approval shows within this bound even while the list is quiet.
 */
export const APPROVAL_POLL_IDLE_MS = 5_000;
