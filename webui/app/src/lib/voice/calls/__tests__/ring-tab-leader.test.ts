/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The tab that rings aloud (specs/WebUI-PRD.md WCALL-AREQ2: "Within one
 * browser, the tabs agree over a BroadcastChannel that exactly one of them,
 * the one focused last, plays the ring tone and shows the system
 * notification").
 *
 * Mocks, and why: the BroadcastChannel is an in-memory bus that delivers to
 * every other member, as the browser's does (a sender does not receive its
 * own messages), so several tabs live in one test; the clock is a counter
 * the test advances, so the stale-tab timeout is exact. Neither stands in for
 * the unit under test, which is the agreement.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it } from 'vitest';

import {
  createRingTabLeader,
  RING_TAB_STALE_MS,
  type RingTabChannel,
  type RingTabLeader,
} from '../ring-tab-leader';

function bus() {
  const members = new Set<RingTabChannel>();
  return {
    open(): RingTabChannel {
      const channel: RingTabChannel = {
        onmessage: null,
        postMessage(message: unknown) {
          for (const other of members) {
            if (other !== channel) other.onmessage?.({ data: structuredClone(message) });
          }
        },
        close() {
          members.delete(channel);
        },
      };
      members.add(channel);
      return channel;
    },
  };
}

function world() {
  const channels = bus();
  let clock = 1_000;
  const tabs: RingTabLeader[] = [];
  const opened = new Map<string, RingTabChannel>();
  const disposers: (() => void)[] = [];
  return {
    now: () => clock,
    advance(ms: number) {
      clock += ms;
    },
    tab(id: string, focused = false) {
      const channel = channels.open();
      opened.set(id, channel);
      const leader = createRoot(dispose => {
        disposers.push(dispose);
        return createRingTabLeader({
          tabId: id,
          channel,
          focused,
          now: () => clock,
        });
      });
      tabs.push(leader);
      return leader;
    },
    /** The tab's process dies: its channel goes, and it says no goodbye. */
    crash(id: string) {
      opened.get(id)?.close();
    },
    leaders: () => tabs.filter(t => t.leads()).map(t => t.tabId),
    disposeAll: () => disposers.forEach(d => d()),
  };
}

describe('the tab that rings aloud (WCALL-AREQ2)', () => {
  it('a tab alone leads, focused or not', () => {
    const w = world();
    w.tab('a');
    expect(w.leaders()).toEqual(['a']);
    w.disposeAll();
  });

  it('wcall_areq2_exactly_one_tab_leads_the_one_focused_last', () => {
    const w = world();
    const a = w.tab('a', true);
    const b = w.tab('b');
    const c = w.tab('c');
    expect(w.leaders()).toEqual(['a']);
    w.advance(10);
    b.focus();
    expect(w.leaders()).toEqual(['b']);
    w.advance(10);
    c.focus();
    expect(w.leaders()).toEqual(['c']);
    w.advance(10);
    a.focus();
    expect(w.leaders()).toEqual(['a']);
    w.disposeAll();
  });

  it('a tab opened in the background does not take the lead from a focused one', () => {
    const w = world();
    w.tab('a', true);
    w.advance(10);
    w.tab('b');
    expect(w.leaders()).toEqual(['a']);
    w.disposeAll();
  });

  it('when no tab was ever focused, exactly one still leads', () => {
    const w = world();
    w.tab('b');
    w.tab('a');
    w.tab('c');
    expect(w.leaders()).toHaveLength(1);
    w.disposeAll();
  });

  it('a closed leader hands the lead to the tab focused before it', () => {
    const w = world();
    const a = w.tab('a', true);
    w.advance(10);
    const b = w.tab('b', true);
    w.advance(10);
    w.tab('c');
    expect(w.leaders()).toEqual(['b']);
    b.close();
    expect(w.leaders()).toEqual(['a']);
    a.close();
    expect(w.leaders()).toEqual(['c']);
    w.disposeAll();
  });

  it('a tab that stops announcing itself (crashed, frozen) drops out after the stale time', () => {
    const w = world();
    const a = w.tab('a', true);
    w.advance(10);
    w.tab('b', true);
    expect(w.leaders()).toEqual(['b']);
    // b goes silent; a keeps announcing itself.
    w.crash('b');
    w.advance(RING_TAB_STALE_MS + 1);
    a.heartbeat();
    expect(a.leads()).toBe(true);
    w.disposeAll();
  });
});
