/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The browser's side of the ring alert (ring-alert.ts, specs/WebUI-PRD.md
 * WCALL-AREQ2): this tab's place among the browser's tabs over a
 * BroadcastChannel, a ring tone made with Web Audio, and system
 * notifications. Each part degrades on its own:
 *
 * - no BroadcastChannel: the tab counts as alone, so it leads;
 * - no AudioContext, or audio the browser's autoplay policy has not allowed
 *   yet (https://developer.mozilla.org/docs/Web/Media/Autoplay_guide): no
 *   tone, and the toast still rings;
 * - no Notification, or no permission: no system notification. The
 *   permission is asked only from Settings → Calls (WCALL-AREQ3), never here.
 *   A notification is raised only while the page is hidden; a seen page
 *   shows the ring's toast instead.
 *
 * Only the live shell uses this module (components/calls/live-services.ts);
 * tests and stories pass no alert, so an automated run plays no audio.
 */

import { createSignal, onCleanup, type Accessor } from 'solid-js';

import { createRingAlert, type RingNotifier, type RingTone } from './ring-alert';
import {
  createRingTabLeader,
  RING_TAB_CHANNEL,
  RING_TAB_HEARTBEAT_MS,
  type RingTabChannel,
  type RingTabLeader,
} from './ring-tab-leader';
import type { Ring } from './rings';

function newTabId(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  }
}

/** This tab's place among the browser's tabs: focus, heartbeat and closing wired in. */
export function createBrowserRingTabLeader(): Pick<RingTabLeader, 'leads'> {
  if (typeof BroadcastChannel === 'undefined' || typeof window === 'undefined') {
    return { leads: () => true };
  }
  // The browser's channel, behind the small interface the agreement uses.
  const broadcast = new BroadcastChannel(RING_TAB_CHANNEL);
  const channel: RingTabChannel = {
    onmessage: null,
    postMessage: message => broadcast.postMessage(message),
    close: () => broadcast.close(),
  };
  broadcast.onmessage = event => channel.onmessage?.({ data: event.data });
  const leader = createRingTabLeader({
    tabId: newTabId(),
    channel,
    focused: document.hasFocus(),
  });
  const onFocus = () => leader.focus();
  const onHide = () => leader.close();
  window.addEventListener('focus', onFocus);
  window.addEventListener('pagehide', onHide);
  const beat = window.setInterval(() => leader.heartbeat(), RING_TAB_HEARTBEAT_MS);
  // The leader closes its channel on the owner's cleanup; the listeners and the beat go with it.
  onCleanup(() => {
    window.removeEventListener('focus', onFocus);
    window.removeEventListener('pagehide', onHide);
    window.clearInterval(beat);
  });
  return leader;
}

/**
 * A telephone-like ring made with Web Audio: two short tones every three
 * seconds, quiet enough not to startle, until stopped.
 */
export function createBrowserRingTone(): RingTone | undefined {
  const Context =
    typeof window === 'undefined'
      ? undefined
      : (window.AudioContext ??
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext);
  if (!Context) return undefined;
  let context: AudioContext | undefined;
  let timer: number | undefined;
  const burst = () => {
    if (!context || context.state !== 'running') return;
    const start = context.currentTime;
    for (const offset of [0, 0.5]) {
      const gain = context.createGain();
      gain.gain.setValueAtTime(0, start + offset);
      gain.gain.linearRampToValueAtTime(0.12, start + offset + 0.02);
      gain.gain.setValueAtTime(0.12, start + offset + 0.36);
      gain.gain.linearRampToValueAtTime(0, start + offset + 0.4);
      gain.connect(context.destination);
      for (const frequency of [440, 480]) {
        const oscillator = context.createOscillator();
        oscillator.frequency.value = frequency;
        oscillator.connect(gain);
        oscillator.start(start + offset);
        oscillator.stop(start + offset + 0.4);
      }
    }
  };
  return {
    start() {
      try {
        context ??= new Context();
        void context.resume().then(burst, () => {});
      } catch {
        return;
      }
      timer = window.setInterval(burst, 3000);
    },
    stop() {
      if (timer !== undefined) window.clearInterval(timer);
      timer = undefined;
      void context?.suspend().catch(() => {});
    },
  };
}

/**
 * System notifications, shown only when the permission is already granted.
 * Clicking one focuses this tab and calls `onOpen` with the ring's id, which
 * the shell opens as `/calls/{id}` marked to answer (WCALL-AREQ3): the click is the
 * user's action, so that page answers.
 */
export function createBrowserRingNotifier(
  onOpen?: (ringId: string) => void,
): RingNotifier | undefined {
  if (typeof Notification === 'undefined') return undefined;
  const open = new Map<string, Notification>();
  return {
    show(ring) {
      if (Notification.permission !== 'granted') return;
      try {
        const notification = new Notification(ring.title, {
          body: ring.situation,
          tag: `ah-ring-${ring.ringId}`,
          requireInteraction: true,
        });
        notification.onclick = () => {
          window.focus();
          notification.close();
          onOpen?.(ring.ringId);
        };
        open.set(ring.ringId, notification);
      } catch {
        // A browser that allows notifications only from a service worker.
      }
    },
    close(ringId) {
      open.get(ringId)?.close();
      open.delete(ringId);
    },
  };
}

/** Whether the page is hidden, followed through `visibilitychange`. */
export function createBrowserPageHidden(): Accessor<boolean> {
  if (typeof document === 'undefined') return () => true;
  const [hidden, setHidden] = createSignal(document.hidden);
  const onChange = () => setHidden(document.hidden);
  document.addEventListener('visibilitychange', onChange);
  onCleanup(() => document.removeEventListener('visibilitychange', onChange));
  return hidden;
}

/**
 * The live ring alert: this tab's lead, the tone, and the notifications while
 * the page is hidden (WCALL-AREQ3).
 */
export type RingAlertStart = (rings: Accessor<Ring[]>, open?: (ringId: string) => void) => void;

export const startBrowserRingAlert: RingAlertStart = (rings, open) => {
  const leader = createBrowserRingTabLeader();
  createRingAlert({
    rings,
    leads: leader.leads,
    hidden: createBrowserPageHidden(),
    tone: createBrowserRingTone(),
    notifier: createBrowserRingNotifier(open),
  });
};
