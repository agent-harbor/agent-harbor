/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for the client attention reporter
 * (specs/UI-Introspection-and-Steering-Broker.md § Client Attention Reports).
 *
 * The one substitute is the transport: a recording stand-in for the two REST
 * calls, because this tests what the reporter decides to send and when, in
 * jsdom with fake timers. The server half (that a report makes a device "at
 * the screen") is crates/ah-rest-server/tests/notification_whereabouts.rs,
 * against the real server.
 */
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  ATTENTION_REPORT_INTERVAL_MS,
  INPUT_THROTTLE_MS,
  type AttentionReport,
  type AttentionTransport,
  startAttentionReporter,
} from './attention-reporter';

function recorder() {
  const puts: { clientId: string; report: AttentionReport }[] = [];
  const removes: string[] = [];
  const transport: AttentionTransport = {
    put: async (clientId, report) => {
      puts.push({ clientId, report });
    },
    remove: async clientId => {
      removes.push(clientId);
    },
  };
  return { puts, removes, transport };
}

async function flush() {
  // Let the reporter's promise chains run.
  await Promise.resolve();
  await Promise.resolve();
}

function setVisibility(state: 'visible' | 'hidden') {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => state });
  document.dispatchEvent(new Event('visibilitychange'));
}

describe('attention reporter', () => {
  let clock = 1_800_000_000_000;
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    sessionStorage.clear();
    setVisibility('visible');
    vi.spyOn(document, 'hasFocus').mockReturnValue(true);
  });
  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
  });

  it('reports at once, then every interval, with no document data', async () => {
    const r = recorder();
    const rep = startAttentionReporter(r.transport, { now: () => clock, surface: 'webui' });
    await flush();
    expect(r.puts).toHaveLength(1);
    const first = r.puts[0]?.report;
    expect(first).toMatchObject({
      surface: 'webui',
      front_end_id: 'ah-webui',
      visible: true,
      focused: true,
      locked: null,
    });
    expect(Object.keys(first ?? {}).sort()).toEqual([
      'device_id',
      'device_label',
      'focused',
      'front_end_id',
      'last_input_at',
      'locked',
      'push_subscription_id',
      'surface',
      'visible',
    ]);
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS);
    await flush();
    expect(r.puts).toHaveLength(2);
    rep.stop();
  });

  it('reports at once when the tab is hidden or loses focus', async () => {
    const r = recorder();
    const rep = startAttentionReporter(r.transport, { now: () => clock });
    await flush();
    setVisibility('hidden');
    await flush();
    expect(r.puts.at(-1)?.report.visible).toBe(false);
    vi.mocked(document.hasFocus).mockReturnValue(false);
    window.dispatchEvent(new Event('blur'));
    await flush();
    expect(r.puts.at(-1)?.report.focused).toBe(false);
    expect(r.puts).toHaveLength(3);
    rep.stop();
  });

  it('throttles input to one report per INPUT_THROTTLE_MS and moves last_input_at', async () => {
    const r = recorder();
    const rep = startAttentionReporter(r.transport, { now: () => clock });
    await flush();
    clock += 1_000;
    window.dispatchEvent(new KeyboardEvent('keydown'));
    await flush();
    expect(r.puts).toHaveLength(1);
    clock += INPUT_THROTTLE_MS;
    window.dispatchEvent(new KeyboardEvent('keydown'));
    await flush();
    expect(r.puts).toHaveLength(2);
    expect(r.puts[1]?.report.last_input_at).toBe(new Date(clock).toISOString());
    rep.stop();
  });

  it('keeps the device id across reporters and gives each tab its own client id', async () => {
    const a = recorder();
    const one = startAttentionReporter(a.transport, { now: () => clock });
    one.stop();
    sessionStorage.clear(); // a new tab
    const two = startAttentionReporter(a.transport, { now: () => clock });
    expect(two.deviceId).toBe(one.deviceId);
    expect(two.clientId).not.toBe(one.clientId);
    two.stop();
  });

  it('withdraws on pagehide and stops reporting', async () => {
    const r = recorder();
    const rep = startAttentionReporter(r.transport, { now: () => clock });
    await flush();
    window.dispatchEvent(new Event('pagehide'));
    await flush();
    expect(r.removes).toEqual([rep.clientId]);
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS * 3);
    setVisibility('hidden');
    await flush();
    expect(r.puts).toHaveLength(1);
  });

  it('survives a failing transport', async () => {
    const failing: AttentionTransport = {
      put: () => Promise.reject(new Error('offline')),
      remove: () => Promise.reject(new Error('offline')),
    };
    const rep = startAttentionReporter(failing, { now: () => clock });
    vi.advanceTimersByTime(ATTENTION_REPORT_INTERVAL_MS);
    await flush();
    rep.stop();
    await flush();
  });

  it('inside the desktop app reports as ah-gui with the OS lock state and idle time', async () => {
    const r = recorder();
    let push: (s: { locked: boolean | null; idleSecs: number | null }) => void = () => undefined;
    const bridge = {
      current: async () => ({ locked: false, idleSecs: 0 }),
      onChange: (listener: typeof push) => {
        push = listener;
        return () => undefined;
      },
    };
    const rep = startAttentionReporter(r.transport, { now: () => clock, osBridge: bridge });
    await flush();
    expect(r.puts[0]?.report).toMatchObject({ surface: 'gui', front_end_id: 'ah-gui' });
    // The screen locks: reported at once.
    push({ locked: true, idleSecs: 0 });
    await flush();
    expect(r.puts.at(-1)?.report.locked).toBe(true);
    // Input elsewhere on the machine moves the device's last input.
    clock += 60_000;
    push({ locked: false, idleSecs: 10 });
    await flush();
    const last = r.puts.at(-1)?.report;
    expect(last?.locked).toBe(false);
    expect(last?.last_input_at).toBe(new Date(clock - 10_000).toISOString());
    rep.stop();
  });
});
