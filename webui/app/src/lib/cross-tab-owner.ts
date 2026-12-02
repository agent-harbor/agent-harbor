/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * One owner among a browser's tabs (OBS-M16): the tabs of one origin that ask
 * for the same `name` agree that exactly one of them holds it, and when that
 * tab closes (or gives it up) the next one that asked takes it over.
 *
 * The election is a Web Lock (`navigator.locks.request`, exclusive): the
 * browser grants it to one tab at a time, in the order asked, and releases it
 * when the holder's document goes away, so a crashed or closed owner needs no
 * timeout. What the owner shares with the others travels on a
 * `BroadcastChannel` of the same name, which the caller opens.
 *
 * References: Web Locks API <https://developer.mozilla.org/docs/Web/API/Web_Locks_API>,
 * Broadcast Channel API <https://developer.mozilla.org/docs/Web/API/Broadcast_Channel_API>.
 *
 * The session-lifecycle stream of the left sidebar is the first user; the call
 * ring's tone owner (WCALL-AREQ2) elects "the tab focused last" instead, which
 * a caller can build on this by giving the lock up when another tab is focused.
 */

/** The part of `navigator.locks` the election uses. */
export interface CrossTabLocks {
  request(
    name: string,
    options: { mode: 'exclusive'; signal?: AbortSignal },
    callback: () => Promise<void>,
  ): Promise<unknown>;
}

/** The part of a `BroadcastChannel` the owner and the others talk over. */
export interface CrossTabChannel {
  postMessage(message: unknown): void;
  onmessage: ((event: MessageEvent) => void) | null;
  close(): void;
}

/** The browser's lock manager and channels, when it has both; else `undefined`. */
export function browserCrossTab():
  | { locks: CrossTabLocks; channel: (name: string) => CrossTabChannel }
  | undefined {
  if (typeof navigator === 'undefined' || typeof BroadcastChannel === 'undefined') return undefined;
  const locks = (navigator as Navigator & { locks?: CrossTabLocks }).locks;
  if (!locks || typeof locks.request !== 'function') return undefined;
  return { locks, channel: name => new BroadcastChannel(name) };
}

export interface CrossTabOwnerOptions {
  /** The lock's name: tabs asking for the same name elect one owner. */
  name: string;
  locks: CrossTabLocks;
  /**
   * This tab became the owner. Returns what to do when it stops owning
   * (`stop()`), if anything.
   */
  onOwner: () => (() => void) | undefined;
}

export interface CrossTabOwner {
  /** This tab holds the lock now. */
  isOwner(): boolean;
  /** Give the lock up (or stop waiting for it); the next tab that asked takes it. */
  stop(): void;
}

/** Ask for `name`'s lock; `onOwner` runs when this tab gets it. */
export function electCrossTabOwner(options: CrossTabOwnerOptions): CrossTabOwner {
  const abort = typeof AbortController === 'undefined' ? undefined : new AbortController();
  let stopped = false;
  let owner = false;
  let release: (() => void) | undefined;
  let onRelease: (() => void) | undefined;

  options.locks
    .request(
      options.name,
      { mode: 'exclusive', ...(abort ? { signal: abort.signal } : {}) },
      () =>
        new Promise<void>(resolve => {
          if (stopped) {
            resolve();
            return;
          }
          owner = true;
          release = resolve;
          onRelease = options.onOwner();
        }),
    )
    // Aborted while waiting (`stop()` before it was granted): nothing to do.
    .catch(() => undefined);

  return {
    isOwner: () => owner,
    stop() {
      if (stopped) return;
      stopped = true;
      if (owner) {
        owner = false;
        onRelease?.();
        release?.();
      } else {
        abort?.abort();
      }
    },
  };
}
