/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A panel whose data the hub relays from the machine running the session: the
 * changed files, the snapshot list (PLB-AREQ7). Such a read can take as long as
 * that machine takes to answer, or never answer at all.
 *
 * It is a plain signal, not a `createResource`. A resource registers with the
 * nearest Suspense boundary, and the route's boundary holds the whole page
 * while any registered resource is pending, so one slow panel blanked the header,
 * the terminal and the activity. This loader only reports its own state: the
 * page renders around it, and the panel shows "machine not answering" until the
 * answer comes.
 */

import { createEffect, createSignal, on, type Accessor } from 'solid-js';
import { format, t } from '@agent-harbor/webui-shared/l10n';

/** What a relayed panel shows. Reading any of it never suspends. */
export interface RelayedPanel<T> {
  /** The last answer for the current key, or `null` before one, after an error, or with no key. */
  readonly latest: T | null;
  /** Whether a read for the current key is in flight. */
  readonly loading: boolean;
  /** What the panel says when the last read failed, or `null`. */
  readonly error: string | null;
  /** Read the current key again. */
  readonly refetch: () => void;
}

/**
 * A relayed panel for the key `key` reads, with `fetch` and `describeError`.
 *
 * An answer for a key the panel no longer shows is dropped, so a slow answer
 * cannot overwrite the panel after the viewer has moved on. A `undefined` key
 * clears the panel and reads nothing.
 */
export function createRelayedPanel<K, T>(
  key: Accessor<K | undefined>,
  fetch: (key: K) => Promise<T>,
  describeError: (error: unknown) => string,
): RelayedPanel<T> {
  const [latest, setLatest] = createSignal<T | null>(null);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [generation, setGeneration] = createSignal(0);
  // Not reactive: it only numbers the reads, so an older answer is recognised as stale.
  let newestRead = 0;

  const read = (current: K): void => {
    const ticket = ++newestRead;
    setLoading(true);
    setError(null);
    // A synchronous throw from `fetch` becomes a failed read like any other.
    Promise.resolve()
      .then(() => fetch(current))
      .then(
        answer => {
          if (ticket !== newestRead) return;
          setLatest(() => answer);
        },
        failure => {
          if (ticket !== newestRead) return;
          setLatest(null);
          setError(describeError(failure));
        },
      )
      .finally(() => {
        if (ticket === newestRead) setLoading(false);
      });
  };

  createEffect(
    on([key, generation], ([current]) => {
      if (current === undefined) {
        // Nothing to read: drop any read still in flight, and clear the panel.
        newestRead++;
        setLatest(null);
        setError(null);
        setLoading(false);
        return;
      }
      read(current);
    }),
  );

  return {
    get latest() {
      return latest();
    },
    get loading() {
      return loading();
    },
    get error() {
      return error();
    },
    refetch: () => setGeneration(value => value + 1),
  };
}

/**
 * The text a relayed panel shows for a failed read. A `503` is the hub saying the
 * machine running the session did not answer (`origin_no_answer`, or
 * `origin_unreachable` while it is not connected): the read is worth repeating,
 * so the panel says to retry rather than repeat the server's own detail.
 */
export function relayedPanelErrorText(status: number | undefined, fallback: string): string {
  if (status === 503) return format(t`The machine running this session is not answering. Retry.`);
  return fallback;
}
