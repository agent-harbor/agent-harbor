/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ring's tone and system notifications (specs/WebUI-PRD.md WCALL-AREQ2:
 * exactly one tab of a browser "plays the ring tone and shows the system
 * notification"). Every tab shows the ring toast; this adds the sound and the
 * notification, only while this tab leads (ring-tab-leader.ts): one tone
 * while anything rings, and one notification per ring while the page is
 * hidden (WCALL-AREQ3: "a ring while every tab of the browser is hidden also
 * raises one system notification"; the leader is the tab focused last, so a
 * seen leader means the ring's toast is in front of the user). Both go when
 * the ring ends, the lead moves to another tab or the page goes, and the
 * notifications also when the page comes back in front.
 *
 * The tone and the notifier are injected: the browser's are in
 * ring-alert-browser.ts, and either may be absent (no audio, no notification
 * permission), in which case that part is skipped.
 */

import { createEffect, onCleanup, type Accessor } from 'solid-js';

import type { Ring } from './rings';

/** A ring tone that loops until stopped. */
export interface RingTone {
  start(): void;
  stop(): void;
}

/** System notifications, one per ring. */
export interface RingNotifier {
  show(ring: Ring): void;
  close(ringId: string): void;
}

export interface RingAlertOptions {
  /** The rings that still ring. */
  rings: Accessor<Ring[]>;
  /** Whether this tab leads (rings aloud). */
  leads: Accessor<boolean>;
  /** Whether the page is hidden (`document.hidden`). */
  hidden: Accessor<boolean>;
  tone?: RingTone | undefined;
  notifier?: RingNotifier | undefined;
}

export function createRingAlert(options: RingAlertOptions): void {
  let toneOn = false;
  const notified = new Set<string>();

  const apply = (active: Ring[], notify: boolean) => {
    const ids = new Set(notify ? active.map(r => r.ringId) : []);
    for (const id of [...notified]) {
      if (!ids.has(id)) {
        notified.delete(id);
        options.notifier?.close(id);
      }
    }
    const shouldRing = active.length > 0;
    if (shouldRing && !toneOn) {
      toneOn = true;
      options.tone?.start();
    }
    for (const r of notify ? active : []) {
      if (!notified.has(r.ringId)) {
        notified.add(r.ringId);
        options.notifier?.show(r);
      }
    }
    if (!shouldRing && toneOn) {
      toneOn = false;
      options.tone?.stop();
    }
  };

  createEffect(() => apply(options.leads() ? options.rings() : [], options.hidden()));
  onCleanup(() => apply([], false));
}
