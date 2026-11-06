/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal panel's viewer reports (`specs/WebUI-Terminal-Size.md`,
 * TSIZE-AREQ1 to TSIZE-AREQ3): the grid measured at a fixed font, sent on
 * connect and on change only; a hidden page or an idle panel reports itself
 * inactive; a burst of size changes is reported once.
 */

import { describe, expect, it } from 'vitest';

import { createViewerReporter, type ViewerFrame } from './terminal-viewer';

/** A clock and timers the test drives. */
function fakeTime() {
  let now = 0;
  let next = 0;
  const timers = new Map<number, { at: number; cb: () => void }>();
  return {
    now: () => now,
    setTimer: (cb: () => void, ms: number) => {
      const id = next++;
      timers.set(id, { at: now + ms, cb });
      return id;
    },
    clearTimer: (id: unknown) => timers.delete(id as number),
    advance(ms: number) {
      const until = now + ms;
      for (;;) {
        const due = [...timers.entries()]
          .filter(([, t]) => t.at <= until)
          .sort((a, b) => a[1].at - b[1].at)[0];
        if (!due) break;
        timers.delete(due[0]);
        now = due[1].at;
        due[1].cb();
      }
      now = until;
    },
  };
}

function setup(grid = { cols: 120, rows: 40 }) {
  const time = fakeTime();
  const sent: ViewerFrame[] = [];
  const state = { grid, visible: true, focused: false, measured: 0 };
  const reporter = createViewerReporter({
    measure: () => {
      state.measured += 1;
      return state.grid;
    },
    send: frame => sent.push(frame),
    visible: () => state.visible,
    focused: () => state.focused,
    idleMs: 60_000,
    settleMs: 150,
    now: time.now,
    setTimer: time.setTimer,
    clearTimer: time.clearTimer,
  });
  return { time, sent, state, reporter };
}

describe('terminal viewer reports', () => {
  it('reports its measured grid on connect, active, and nothing more until it changes', () => {
    const { sent, reporter } = setup();
    reporter.connected();
    reporter.activity();
    reporter.visibilityChanged();
    expect(sent).toEqual([{ type: 'viewer', cols: 120, rows: 40, active: true }]);
  });

  it('a hidden page is inactive, and visible again is active', () => {
    const { sent, state, reporter } = setup();
    reporter.connected();
    state.visible = false;
    reporter.visibilityChanged();
    state.visible = true;
    reporter.visibilityChanged();
    expect(sent.map(frame => frame.active)).toEqual([true, false, true]);
  });

  it('goes inactive when idle for the window, and active on the next input', () => {
    const { time, sent, reporter } = setup();
    reporter.connected();
    time.advance(59_999);
    expect(sent).toHaveLength(1);
    time.advance(1);
    expect(sent.at(-1)).toMatchObject({ active: false });
    reporter.activity();
    expect(sent.at(-1)).toMatchObject({ active: true });
  });

  it('a focused panel stays active past the idle window', () => {
    const { time, sent, state, reporter } = setup();
    state.focused = true;
    reporter.connected();
    time.advance(120_000);
    expect(sent.map(frame => frame.active)).toEqual([true]);
  });

  it('typing into an active panel does not measure it again', () => {
    const { sent, state, reporter } = setup();
    reporter.connected();
    const measured = state.measured;
    for (let i = 0; i < 10; i += 1) reporter.activity();
    expect(state.measured).toBe(measured);
    expect(sent).toHaveLength(1);
  });

  it('sends nothing while disconnected, and reports afresh on reconnect', () => {
    const { time, sent, state, reporter } = setup();
    reporter.connected();
    reporter.disconnected();
    state.grid = { cols: 90, rows: 30 };
    reporter.resized();
    time.advance(150);
    expect(sent).toHaveLength(1);
    reporter.connected();
    expect(sent.at(-1)).toEqual({ type: 'viewer', cols: 90, rows: 30, active: true });
  });

  it('reports a burst of size changes once, after it settles', () => {
    const { time, sent, state, reporter } = setup();
    reporter.connected();
    for (const cols of [130, 140, 150]) {
      state.grid = { cols, rows: 40 };
      reporter.resized();
      time.advance(50);
    }
    expect(sent).toHaveLength(1);
    time.advance(150);
    expect(sent).toEqual([
      { type: 'viewer', cols: 120, rows: 40, active: true },
      { type: 'viewer', cols: 150, rows: 40, active: true },
    ]);
  });

  it('reports nothing before it is connected', () => {
    const { sent, reporter } = setup();
    reporter.activity();
    reporter.resized();
    expect(sent).toEqual([]);
  });

  it('a panel that can no longer be measured (hidden behind another view) stops counting', () => {
    const { time, sent, state, reporter } = setup();
    reporter.connected();
    state.grid = { cols: 0, rows: 0 };
    reporter.resized();
    time.advance(150);
    expect(sent.at(-1)).toEqual({ type: 'viewer', cols: 120, rows: 40, active: false });
    state.grid = { cols: 120, rows: 40 };
    reporter.resized();
    time.advance(150);
    expect(sent.at(-1)).toEqual({ type: 'viewer', cols: 120, rows: 40, active: true });
  });

  it('sends nothing while the panel cannot be measured', () => {
    const { sent, state, reporter } = setup();
    state.grid = { cols: 0, rows: 0 };
    reporter.connected();
    expect(sent).toEqual([]);
  });
});
