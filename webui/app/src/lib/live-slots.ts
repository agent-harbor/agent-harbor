/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Live-event slots for the dashboard's session cards (`specs/WebUI-PRD.md`,
 * "Sessions beside tasks").
 *
 * Each active session card follows its session's event stream, one
 * `EventSource` each. A browser keeps at most six connections per origin
 * over HTTP/1.1, which is how a hub on the home LAN is reached, so a
 * dashboard of fifty running fleet sessions held every connection and the
 * page's own requests (the session list, the task-details page, its
 * terminal) queued behind the streams. Only a few cards follow their stream
 * at once; the others wait in order, and a card that goes away passes its
 * slot on. A card without a slot still shows its status and whether it
 * awaits input, from the session list the dashboard refreshes.
 */

/** How many dashboard cards follow their session's events at once. */
export const DASHBOARD_LIVE_SLOTS = 4;

export interface LiveSlots {
  /**
   * Ask for a slot: `onGranted` runs now, or once a slot frees. The returned
   * function gives the slot (or the place in the queue) back.
   */
  request(onGranted: () => void): () => void;
  /** Slots currently held. */
  held(): number;
}

export function createLiveSlots(limit: number): LiveSlots {
  let held = 0;
  const waiting: Array<{ grant: () => void }> = [];

  const grantNext = () => {
    while (held < limit && waiting.length > 0) {
      const next = waiting.shift()!;
      held += 1;
      next.grant();
    }
  };

  return {
    request(onGranted) {
      let state: 'waiting' | 'held' | 'done' = 'waiting';
      const entry = {
        grant: () => {
          state = 'held';
          onGranted();
        },
      };
      waiting.push(entry);
      grantNext();
      return () => {
        if (state === 'held') {
          held -= 1;
          state = 'done';
          grantNext();
        } else if (state === 'waiting') {
          const index = waiting.indexOf(entry);
          if (index >= 0) waiting.splice(index, 1);
          state = 'done';
        }
      };
    },
    held: () => held,
  };
}

/** The slots the dashboard's session cards share. */
export const dashboardLiveSlots = createLiveSlots(DASHBOARD_LIVE_SLOTS);
