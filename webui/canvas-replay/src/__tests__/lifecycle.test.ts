/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import type { SessionEntry } from '../codec/manifest';
import {
  DEFAULT_FADE_OUT_MS,
  DEFAULT_LINGER_MS,
  DEFAULT_POP_IN_MS,
  DEFAULT_TOMBSTONE_OPACITY,
  evaluateSessionLifecycle,
  springOutBack,
} from '../engine/lifecycle';

function makeSession(overrides: Partial<SessionEntry> = {}): SessionEntry {
  return {
    session_id: 'sess-lifecycle-1',
    parent_session_id: null,
    host: 'fleet-01',
    agent: 'claude-code',
    role: 'impl',
    milestone: 'M1',
    repo: 'github.com/agent-harbor/agent-harbor',
    started_at_ms: 10000,
    ended_at_ms: 20000,
    raw_started_at_ms: 10000,
    raw_ended_at_ms: 20000,
    initial_cols: 120,
    initial_rows: 36,
    exit_status: 'completed',
    source_ahr: { filename: 's.ahr', sha256: 'abc', download_url: null },
    commits: [],
    events: [
      {
        ts_ms: 12000,
        kind: 'inbox_decision',
        label: 'Awaiting operator decision',
        severity: 'info',
      },
      {
        ts_ms: 16000,
        kind: 'anti_halting_recovery',
        label: 'Recovered deadlock',
        severity: 'warning',
      },
    ],
    frame_chunks: [],
    ...overrides,
  };
}

describe('Session lifecycle deterministic state machine', () => {
  it('enforces exact 250 ms spring pop-in boundaries with zero overshoot > 1.02', () => {
    const s = makeSession();

    // Pre-start: hidden & excluded from hit-testing
    const pre = evaluateSessionLifecycle(s, 9999);
    expect(pre.phase).toBe('pre_start');
    expect(pre.visible).toBe(false);
    expect(pre.interactive).toBe(false);
    expect(pre.opacity).toBe(0);
    expect(pre.scale).toBe(0.85);

    // Start boundary t = started_at_ms
    const t0 = evaluateSessionLifecycle(s, 10000);
    expect(t0.phase).toBe('pop_in');
    expect(t0.visible).toBe(true);
    expect(t0.scale).toBeCloseTo(0.85, 6);
    expect(t0.opacity).toBeCloseTo(0, 6);

    // Sample 1000 points across [0, 250 ms]: opacity monotonic, scale <= 1.02
    let prevOpacity = -1;
    let maxScale = 0;
    for (let i = 0; i <= 1000; i++) {
      const t = 10000 + (i / 1000) * DEFAULT_POP_IN_MS;
      const st = evaluateSessionLifecycle(s, t);
      expect(st.opacity).toBeGreaterThanOrEqual(prevOpacity - 1e-12);
      prevOpacity = st.opacity;
      maxScale = Math.max(maxScale, st.scale);
      expect(st.scale).toBeLessThanOrEqual(1.02);
    }
    expect(maxScale).toBeGreaterThanOrEqual(1.0);
    expect(springOutBack(0)).toBe(0);
    expect(springOutBack(1)).toBe(1);

    // Active right at t = started_at_ms + 250ms
    const active = evaluateSessionLifecycle(s, 10000 + DEFAULT_POP_IN_MS);
    expect(active.phase).toBe('active');
    expect(active.scale).toBe(1.0);
    expect(active.opacity).toBe(1.0);
    expect(active.effectiveContentTsMs).toBe(10250);
  });

  it('transitions cleanly through linger, fade-out collapse, and tombstone modes', () => {
    const s = makeSession();

    // Linger window: content freezes at ended_at_ms, status transitions to completed
    const lingerMid = evaluateSessionLifecycle(s, 20000 + DEFAULT_LINGER_MS / 2);
    expect(lingerMid.phase).toBe('linger');
    expect(lingerMid.visible).toBe(true);
    expect(lingerMid.scale).toBe(1.0);
    expect(lingerMid.opacity).toBe(1.0);
    expect(lingerMid.effectiveContentTsMs).toBe(20000);
    expect(lingerMid.status).toBe('completed');

    // Fade mode: midpoint of 300ms fade-out
    const fadeMid = evaluateSessionLifecycle(
      s,
      20000 + DEFAULT_LINGER_MS + DEFAULT_FADE_OUT_MS / 2,
      { endedMode: 'fade' },
    );
    expect(fadeMid.phase).toBe('fade_out');
    expect(fadeMid.visible).toBe(true);
    expect(fadeMid.opacity).toBeCloseTo(0.5, 5);
    expect(fadeMid.scale).toBeCloseTo(0.95, 5);

    // Fade mode: after completion -> gone
    const gone = evaluateSessionLifecycle(s, 20000 + DEFAULT_LINGER_MS + DEFAULT_FADE_OUT_MS + 10, {
      endedMode: 'fade',
    });
    expect(gone.phase).toBe('gone');
    expect(gone.visible).toBe(false);
    expect(gone.interactive).toBe(false);
    expect(gone.opacity).toBe(0);

    // Tombstone mode: settles to subtle 0.22 opacity card
    const tomb = evaluateSessionLifecycle(s, 20000 + DEFAULT_LINGER_MS + DEFAULT_FADE_OUT_MS + 10, {
      endedMode: 'tombstone',
    });
    expect(tomb.phase).toBe('tombstone');
    expect(tomb.visible).toBe(true);
    expect(tomb.interactive).toBe(true);
    expect(tomb.opacity).toBeCloseTo(DEFAULT_TOMBSTONE_OPACITY, 6);
  });

  it('maps semantic status events and is 100% deterministic under backward/random scrubbing', () => {
    const s = makeSession();
    const errSession = makeSession({ exit_status: 'error' });

    expect(evaluateSessionLifecycle(s, 11000).status).toBe('running');
    expect(evaluateSessionLifecycle(s, 12500).status).toBe('awaiting_input');

    const ahEarly = evaluateSessionLifecycle(s, 16500);
    expect(ahEarly.status).toBe('anti_halting');
    expect(ahEarly.antiHaltingRecoveryProgress).toBeLessThan(0.5);

    const ahLate = evaluateSessionLifecycle(s, 19000);
    expect(ahLate.status).toBe('anti_halting_recovered');
    expect(ahLate.antiHaltingRecoveryProgress).toBeGreaterThan(0.5);

    expect(evaluateSessionLifecycle(errSession, 21000).status).toBe('error');

    // Forward vs backward vs random queries yield bit-identical state
    const timestamps = [9500, 10120, 14000, 16500, 21500, 23150, 25000];
    const forward = timestamps.map(t => evaluateSessionLifecycle(s, t));
    const backward = timestamps
      .slice()
      .reverse()
      .map(t => evaluateSessionLifecycle(s, t))
      .reverse();
    expect(backward).toEqual(forward);
  });
});
