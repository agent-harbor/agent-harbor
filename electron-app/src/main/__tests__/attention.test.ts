/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The desktop app's OS attention state (main/attention.ts; UI-Broker
 * § Client Attention Reports, with the Agent-Harbor-GUI owner's N1–N3).
 *
 * The one substitute is powerMonitor: a unit test has no Electron runtime, and
 * a real OS cannot be locked on demand in CI. The stand-in implements the
 * three powerMonitor calls the module uses, with the platform differences
 * N1 and N2 describe; the module under test is the production code, and the
 * timer is driven by hand.
 */

import { test, expect } from '@playwright/test';
import { EventEmitter } from 'events';
import { type OsAttention, type PowerMonitorLike, startOsAttention } from '../attention';

class FakePowerMonitor extends EventEmitter implements PowerMonitorLike {
  idle = 0;
  idleState: 'active' | 'idle' | 'locked' | 'unknown' = 'unknown';
  getSystemIdleTime() {
    return this.idle;
  }
  getSystemIdleState() {
    return this.idleState;
  }
}

function harness(platform: NodeJS.Platform) {
  const pm = new FakePowerMonitor();
  const published: OsAttention[] = [];
  let tick: () => void = () => undefined;
  const monitor = startOsAttention(
    pm,
    platform,
    s => published.push({ ...s }),
    fn => {
      tick = fn;
      return { stop: () => undefined };
    },
  );
  return { pm, published, monitor, tick: () => tick() };
}

test('macOS and Windows report lock and unlock (N1)', () => {
  for (const platform of ['darwin', 'win32'] as const) {
    const h = harness(platform);
    expect(h.monitor.current().locked).toBe(false);
    h.pm.emit('lock-screen');
    expect(h.monitor.current().locked).toBe(true);
    h.pm.emit('unlock-screen');
    expect(h.monitor.current().locked).toBe(false);
  }
});

test('Linux never claims to know the lock state (N1)', () => {
  const h = harness('linux');
  h.pm.emit('lock-screen');
  expect(h.monitor.current().locked).toBeNull();
});

test('idle time is published in 10 s buckets', () => {
  const h = harness('darwin');
  h.pm.idle = 37;
  h.tick();
  expect(h.monitor.current().idleSecs).toBe(30);
  const count = h.published.length;
  h.pm.idle = 39;
  h.tick();
  expect(h.published.length).toBe(count);
});

test('a Linux idle time stuck at 0 becomes unknown (N2)', () => {
  const h = harness('linux');
  h.pm.idle = 0;
  h.pm.idleState = 'unknown';
  for (let i = 0; i < 4; i++) h.tick();
  expect(h.monitor.current().idleSecs).toBeNull();
  // Real input moves it again.
  h.pm.idle = 12;
  h.tick();
  expect(h.monitor.current().idleSecs).toBe(10);
});
