/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Which of a browser's tabs rings aloud (specs/WebUI-PRD.md WCALL-AREQ2:
 * "Within one browser, the tabs agree over a BroadcastChannel that exactly
 * one of them, the one focused last, plays the ring tone and shows the
 * system notification"). Every tab still shows the ring; only the leader
 * makes a sound and a system notification, so three tabs do not ring three
 * times.
 *
 * The agreement needs no coordinator. Each tab knows when every other tab
 * was last focused, from their messages on the channel
 * (https://developer.mozilla.org/docs/Web/API/Broadcast_Channel_API; a
 * sender does not receive its own messages), and they all apply the same
 * rule: the tab focused last leads, and among tabs never focused the
 * smallest id does, so one tab leads even when none was focused. The
 * messages:
 *
 * - `hello` when a tab opens, answered by every other tab with `here`;
 * - `beat` when a tab is focused, and on its heartbeat;
 * - `bye` when it closes.
 *
 * A tab that dies without `bye` (a crash, a frozen background tab) stops
 * beating. The others drop it once they have heard nothing from it for
 * {@link RING_TAB_STALE_MS}, so the lead does not stay with a silent tab.
 * The product never shows how many tabs are open (WCALL-AREQ2).
 */

import { createSignal, onCleanup, type Accessor } from 'solid-js';

/** How long a tab may stay silent before the others drop it. */
export const RING_TAB_STALE_MS = 15_000;
/** How often the browser wiring calls {@link RingTabLeader.heartbeat}. */
export const RING_TAB_HEARTBEAT_MS = 5_000;
/** The channel's name, shared by the tabs of one origin. */
export const RING_TAB_CHANNEL = 'ah.calls.ring-tabs';

/** The part of a `BroadcastChannel` the agreement uses. */
export interface RingTabChannel {
  onmessage: ((event: { data: unknown }) => void) | null;
  postMessage(message: unknown): void;
  close(): void;
}

export interface RingTabLeaderOptions {
  /** This tab's id, unique among the browser's tabs. */
  tabId: string;
  channel: RingTabChannel;
  /** Whether the tab has the focus as it starts. */
  focused: boolean;
  /** Milliseconds; tests fix it. */
  now?: () => number;
}

export interface RingTabLeader {
  tabId: string;
  /** Whether this tab plays the tone and shows the system notification. */
  leads: Accessor<boolean>;
  /** The tab got the focus. */
  focus(): void;
  /** Announces this tab and drops the tabs that went silent. */
  heartbeat(): void;
  /** The tab closes: the others stop counting it. */
  close(): void;
}

type Message =
  | { t: 'hello' | 'here' | 'beat'; id: string; focusAt: number }
  | { t: 'bye'; id: string };

function isMessage(data: unknown): data is Message {
  if (typeof data !== 'object' || data === null) return false;
  const m = data as Record<string, unknown>;
  if (typeof m['id'] !== 'string') return false;
  if (m['t'] === 'bye') return true;
  return (
    (m['t'] === 'hello' || m['t'] === 'here' || m['t'] === 'beat') &&
    typeof m['focusAt'] === 'number'
  );
}

export function createRingTabLeader(options: RingTabLeaderOptions): RingTabLeader {
  const now = options.now ?? (() => Date.now());
  const self = options.tabId;
  const channel = options.channel;
  let focusAt = options.focused ? now() : 0;
  let closed = false;
  // Every other tab: when it was last focused (0: never), and last heard from.
  const peers = new Map<string, { focusAt: number; seenAt: number }>();
  const [version, setVersion] = createSignal(0);
  const changed = () => setVersion(v => v + 1);

  const post = (message: Message) => {
    if (closed) return;
    try {
      channel.postMessage(message);
    } catch {
      // A closed or broken channel: this tab rings alone.
    }
  };

  channel.onmessage = event => {
    const message = event.data;
    if (closed || !isMessage(message) || message.id === self) return;
    if (message.t === 'bye') {
      if (peers.delete(message.id)) changed();
      return;
    }
    peers.set(message.id, { focusAt: message.focusAt, seenAt: now() });
    changed();
    if (message.t === 'hello') post({ t: 'here', id: self, focusAt });
  };

  const leads = () => {
    version();
    if (closed) return false;
    for (const [id, peer] of peers) {
      if (peer.focusAt > focusAt) return false;
      if (peer.focusAt === focusAt && id < self) return false;
    }
    return true;
  };

  const close = () => {
    if (closed) return;
    post({ t: 'bye', id: self });
    closed = true;
    try {
      channel.close();
    } catch {
      // Already closed.
    }
    changed();
  };

  post({ t: 'hello', id: self, focusAt });
  onCleanup(close);

  return {
    tabId: self,
    leads,
    focus() {
      focusAt = now();
      changed();
      post({ t: 'beat', id: self, focusAt });
    },
    heartbeat() {
      const cutoff = now() - RING_TAB_STALE_MS;
      let dropped = false;
      for (const [id, peer] of peers) {
        if (peer.seenAt < cutoff) {
          peers.delete(id);
          dropped = true;
        }
      }
      if (dropped) changed();
      post({ t: 'beat', id: self, focusAt });
    },
    close,
  };
}
