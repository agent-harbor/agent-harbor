/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sessions sidebar's list store (specs/WebUI-Task-Details-Page.md,
 * TDP-AREQ12 and TDP-AREQ14).
 *
 * One store holds the list for the whole app, so a navigation between two task
 * pages does not restart the sidebar from empty: the page asks the store to
 * `refresh`, and meanwhile the sidebar paints what the store already has. The
 * state rules (a failed read keeps the last good items, only a successful empty
 * read renders empty) are those of `viewmodel/session-list-state-vm`; this
 * module adds the signal and the scheduling:
 *
 * - at most one read runs at a time, and the requests that arrive during one
 *   share a single trailing read with the *latest* parameters, so rapid
 *   presses of Next cost two reads at most and the last query always wins;
 * - the read is injected, so the store has no knowledge of fetch or of the
 *   daemon's error shapes and can be driven by a test with real promises.
 */

import { createSignal, type Accessor } from 'solid-js';

import {
  applyFailure,
  applySuccess,
  initialListState,
  SingleFlight,
  startRefresh,
  type SessionListState,
} from '../viewmodel/session-list-state-vm';

/** What one read of the list produced. */
export type ListReadResult<T> =
  | { ok: true; items: T[] }
  | {
      ok: false;
      /** Classified by `classifyListFailure`: an `ApiClientError`, a `TypeError`, … */
      error: unknown;
    };

export interface SessionListStore<T> {
  state: Accessor<SessionListState<T>>;
  /**
   * Reads the list with `params`; resolves when a read started after this call ends.
   * With `maxAgeMs`, a list that was read successfully with the same `params` less than
   * that long ago is kept as it is and nothing is requested: Next and Prev re-show a page,
   * they are not a reason to spend the hub's hourly read budget again (a hub that counts
   * reads refused every further one, 2026-11-06). A failed read never counts as fresh.
   */
  refresh(params: Record<string, string>, options?: { maxAgeMs?: number }): Promise<void>;
}

/** Creates a store whose list is read by `read`. */
export function createSessionListStore<T>(
  read: (params: Record<string, string>) => Promise<ListReadResult<T>>,
  now: () => number = Date.now,
): SessionListStore<T> {
  const [state, setState] = createSignal<SessionListState<T>>(initialListState<T>());
  let latestParams: Record<string, string> = {};
  /** The query of the last successful read and when it finished. */
  let lastGood: { key: string; at: number } | null = null;
  const keyOf = (params: Record<string, string>) =>
    JSON.stringify(Object.entries(params).sort(([a], [b]) => a.localeCompare(b)));

  const flight = new SingleFlight(async () => {
    setState(current => startRefresh(current));
    let result: ListReadResult<T>;
    const readParams = latestParams;
    try {
      result = await read(readParams);
    } catch (error) {
      // A read that throws is a failed read, never an empty list.
      result = { ok: false, error };
    }
    lastGood = result.ok ? { key: keyOf(readParams), at: now() } : null;
    setState(current =>
      result.ok ? applySuccess(current, result.items) : applyFailure(current, result.error),
    );
  });

  return {
    state,
    refresh(params, options) {
      if (
        options?.maxAgeMs !== undefined &&
        lastGood !== null &&
        lastGood.key === keyOf(params) &&
        now() - lastGood.at < options.maxAgeMs
      ) {
        return Promise.resolve();
      }
      latestParams = params;
      return flight.request();
    },
  };
}
