/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's viewing heartbeat (specs/Manager-Agent.md § The evaluation
 * scheduler, "What holds an item: viewer heartbeats"; specs/REST-Service/API.md
 * § Viewing heartbeat). While the app shows a waiting item and the tab is
 * visible, it tells the server so at once and every
 * {@link VIEWING_HEARTBEAT_INTERVAL_MS}; the server holds the item for 60 s
 * after the last heartbeat, so the Manager does not decide what the operator
 * is looking at. A hidden tab sends none, and a tab that comes back sends one
 * at once. Nothing says goodbye: a closed tab's hold lapses on its own.
 */

/** How often a visible item's heartbeat is sent (operator decision, 2026-11-11). */
export const VIEWING_HEARTBEAT_INTERVAL_MS = 20_000;

export interface ViewingHeartbeat {
  /** The session whose waiting item is on screen now, or `null` for none. */
  show(sessionId: string | null): void;
  /** Stop sending and stop watching the tab's visibility. */
  stop(): void;
}

/** The browser's hidden-tab state; a non-browser run is never hidden. */
function documentIsHidden(): boolean {
  return typeof document !== 'undefined' && document.visibilityState === 'hidden';
}

/**
 * Send `send(sessionId)` for the shown session while the tab is visible: at
 * once when it is shown (or the tab comes back), then every interval. A
 * heartbeat is advisory, so a failed one is dropped and the next one tries
 * again.
 */
export function createViewingHeartbeat(
  send: (sessionId: string) => Promise<void>,
  intervalMs: number = VIEWING_HEARTBEAT_INTERVAL_MS,
): ViewingHeartbeat {
  let shown: string | null = null;
  // The session heartbeats are being sent for: the shown one, unless hidden.
  let beating: string | null = null;
  let timer: ReturnType<typeof setInterval> | undefined;

  // Never thrown into the caller, synchronously or not: the inbox that shows
  // the item must not fail because a heartbeat did.
  const beat = (sessionId: string) => {
    void Promise.resolve()
      .then(() => send(sessionId))
      .catch(() => undefined);
  };

  const reconcile = () => {
    const target = documentIsHidden() ? null : shown;
    if (target === beating) return;
    if (timer !== undefined) clearInterval(timer);
    timer = undefined;
    beating = target;
    if (target !== null) {
      beat(target);
      timer = setInterval(() => beat(target), intervalMs);
    }
  };

  const hasDocument = typeof document !== 'undefined';
  if (hasDocument) document.addEventListener('visibilitychange', reconcile);

  return {
    show(sessionId) {
      shown = sessionId;
      reconcile();
    },
    stop() {
      if (hasDocument) document.removeEventListener('visibilitychange', reconcile);
      if (timer !== undefined) clearInterval(timer);
      timer = undefined;
      shown = null;
      beating = null;
    },
  };
}
