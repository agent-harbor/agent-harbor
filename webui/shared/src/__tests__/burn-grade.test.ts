/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The burn grade is the tray's activity state (Fleet-Summary.md § Vital
 * signs): parity with the tray's own classifier, which the summary makes the
 * one grading for every surface.
 */

import { describe, expect, it } from 'vitest';

import {
  IDLE_CALM_MS as TRAY_IDLE_CALM_MS,
  IDLE_FRESH_MS as TRAY_IDLE_FRESH_MS,
  STALLED_RATE_THRESHOLD as TRAY_STALLED,
  classifyActivity,
  formatRate as trayFormatRate,
} from '../../../../electron-app/src/main/tray-activity.js';
import {
  IDLE_CALM_MS,
  IDLE_FRESH_MS,
  STALLED_RATE_THRESHOLD,
  burnGrade,
  burnPosition,
  formatRate,
} from '../lib/fleet-summary/burn-grade';

const NOW = 1_800_000_000_000;

describe('the burn grade', () => {
  it('uses the tray thresholds', () => {
    expect([IDLE_FRESH_MS, IDLE_CALM_MS, STALLED_RATE_THRESHOLD]).toEqual([
      TRAY_IDLE_FRESH_MS,
      TRAY_IDLE_CALM_MS,
      TRAY_STALLED,
    ]);
  });

  it('grades every frame as the tray does', () => {
    const frames = [
      { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 1000, idleSinceMs: NOW - 30_000 },
      { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 1000, idleSinceMs: NOW - 5 * 60_000 },
      {
        activeAgents: 0,
        tokensPerSec: 0,
        targetTokensPerSec: 1000,
        idleSinceMs: NOW - 60 * 60_000,
      },
      { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 1000 },
      { activeAgents: 3, tokensPerSec: 0.5, targetTokensPerSec: 1000 },
      { activeAgents: 3, tokensPerSec: 100, targetTokensPerSec: 1000 },
      { activeAgents: 3, tokensPerSec: 500, targetTokensPerSec: 1000 },
      { activeAgents: 3, tokensPerSec: 750, targetTokensPerSec: 1000 },
      { activeAgents: 3, tokensPerSec: 1250, targetTokensPerSec: 1000 },
      { activeAgents: 3, tokensPerSec: 1300, targetTokensPerSec: 1000 },
      { activeAgents: 3, tokensPerSec: 1300, targetTokensPerSec: 0 },
    ];
    for (const f of frames) expect(burnGrade(f, NOW)).toBe(classifyActivity(f, NOW));
  });

  it('names the position without colour', () => {
    expect(burnPosition('aboveTarget', true)).toBe('above');
    expect(burnPosition('belowTarget', true)).toBe('below');
    expect(burnPosition('low', true)).toBe('below');
    expect(burnPosition('nearTarget', true)).toBe('on');
    expect(burnPosition('nearTarget', false)).toBe('untargeted');
    expect(burnPosition('idleCalm', true)).toBe('idle');
  });

  it('formats the rate as the tray tooltip does', () => {
    for (const r of [0, 0.4, 12, 999, 1000, 1234, 3400, 12_345])
      expect(formatRate(r)).toBe(trayFormatRate(r));
  });
});
