/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The ring's tone and system notifications, from the tab that leads
 * (specs/WebUI-PRD.md WCALL-AREQ2): one tone while anything rings, one
 * notification per ring while the page is hidden (WCALL-AREQ3: "a ring while
 * every tab of the browser is hidden also raises one system notification"),
 * both gone when the ring ends or the lead moves to another tab.
 *
 * Mocks, and why: the tone and the notifier are recorders. An automated run
 * must never play audio, and the browser's Notification is the wiring's, not
 * this unit's; the unit is when they start and stop.
 */

import { createRoot, createSignal } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { STORY_URGENT_RING } from '~/stand-ins/calls';
import { createRingAlert, type RingNotifier, type RingTone } from '../ring-alert';
import type { Ring } from '../rings';

const ring = (ringId: string): Ring => ({ ...STORY_URGENT_RING, ringId, title: `Ring ${ringId}` });

function mount(initial: { rings?: Ring[]; leads?: boolean; hidden?: boolean } = {}) {
  const log: string[] = [];
  const tone: RingTone = { start: () => log.push('tone on'), stop: () => log.push('tone off') };
  const notifier: RingNotifier = {
    show: r => log.push(`show ${r.ringId}`),
    close: id => log.push(`close ${id}`),
  };
  const [rings, setRings] = createSignal<Ring[]>(initial.rings ?? []);
  const [leads, setLeads] = createSignal(initial.leads ?? true);
  const [hidden, setHidden] = createSignal(initial.hidden ?? true);
  let dispose!: () => void;
  createRoot(d => {
    dispose = d;
    createRingAlert({ rings, leads, hidden, tone, notifier });
  });
  return { log, setRings, setLeads, setHidden, dispose };
}

describe('the ring alert (WCALL-AREQ2)', () => {
  it('the leading tab plays one tone and shows one notification per ring', () => {
    const m = mount();
    m.setRings([ring('r1')]);
    expect(m.log).toEqual(['tone on', 'show r1']);
    m.setRings([ring('r1'), ring('r2')]);
    expect(m.log).toEqual(['tone on', 'show r1', 'show r2']);
    m.dispose();
  });

  it('an ended ring closes its notification; the tone stops when nothing rings', () => {
    const m = mount({ rings: [ring('r1'), ring('r2')] });
    m.log.length = 0;
    m.setRings([ring('r2')]);
    expect(m.log).toEqual(['close r1']);
    m.setRings([]);
    expect(m.log).toEqual(['close r1', 'close r2', 'tone off']);
    m.dispose();
  });

  it('wcall_areq2_a_tab_that_does_not_lead_rings_silently', () => {
    const m = mount({ leads: false });
    m.setRings([ring('r1')]);
    expect(m.log).toEqual([]);
    m.dispose();
  });

  it('the lead moving away stops the tone and closes the notifications; coming back restores them', () => {
    const m = mount({ rings: [ring('r1')] });
    m.log.length = 0;
    m.setLeads(false);
    expect(m.log).toEqual(['close r1', 'tone off']);
    m.setLeads(true);
    expect(m.log).toEqual(['close r1', 'tone off', 'tone on', 'show r1']);
    m.dispose();
  });

  it('leaving the page stops everything', () => {
    const m = mount({ rings: [ring('r1')] });
    m.log.length = 0;
    m.dispose();
    expect(m.log).toEqual(['close r1', 'tone off']);
  });

  it('works without a tone or a notifier (a browser that offers neither)', () => {
    const [rings, setRings] = createSignal<Ring[]>([]);
    createRoot(dispose => {
      createRingAlert({ rings, leads: () => true, hidden: () => true });
      setRings([ring('r1')]);
      dispose();
    });
  });

  it('wcall_areq3_no_system_notification_while_the_page_is_seen_the_toast_rings_there', () => {
    const m = mount({ hidden: false });
    m.setRings([ring('r1')]);
    expect(m.log).toEqual(['tone on']);
    // The page goes to the background mid-ring: the notification follows.
    m.setHidden(true);
    expect(m.log).toEqual(['tone on', 'show r1']);
    // Back in front: the toast is there, so the notification goes.
    m.setHidden(false);
    expect(m.log).toEqual(['tone on', 'show r1', 'close r1']);
    m.dispose();
  });
});
