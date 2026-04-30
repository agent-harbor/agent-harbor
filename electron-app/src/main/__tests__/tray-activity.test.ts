/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests for tray-activity.ts (animated tray icon rendering logic).
 *
 * The module under test is pure (no Electron imports) so we exercise it
 * directly rather than going through a harness like tray.test.ts does.
 */

import { test, expect } from '@playwright/test';
import {
  ACTIVITY_COLORS,
  ACTIVITY_PERIOD_MS,
  ACTIVITY_PULSE_DEPTH,
  IDLE_CALM_MS,
  IDLE_FRESH_MS,
  buildActivitySvg,
  classifyActivity,
  computeAlpha,
  formatBadge,
  formatRate,
  formatTooltip,
  STALLED_RATE_THRESHOLD,
  type ActivityState,
  type TrayActivity,
} from '../tray-activity';

const ALL_STATES: ActivityState[] = [
  'idleFresh',
  'idleSettling',
  'idleCalm',
  'stalled',
  'low',
  'belowTarget',
  'nearTarget',
  'aboveTarget',
];

// Fixed wall-clock used to grade idle thresholds deterministically in tests.
const NOW = 1_700_000_000_000;

// ---------------------------------------------------------------------------
// classifyActivity
// ---------------------------------------------------------------------------

test.describe('classifyActivity (active states)', () => {
  test('returns stalled when agents are active but rate is below threshold', () => {
    expect(
      classifyActivity({ activeAgents: 2, tokensPerSec: 0, targetTokensPerSec: 100 }, NOW),
    ).toBe('stalled');
    expect(
      classifyActivity(
        {
          activeAgents: 1,
          tokensPerSec: STALLED_RATE_THRESHOLD - 0.01,
          targetTokensPerSec: 100,
        },
        NOW,
      ),
    ).toBe('stalled');
  });

  test('returns low for >0% but <25% of target', () => {
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 24, targetTokensPerSec: 100 }, NOW),
    ).toBe('low');
  });

  test('returns belowTarget for 25%–75% of target', () => {
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 25, targetTokensPerSec: 100 }, NOW),
    ).toBe('belowTarget');
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 74, targetTokensPerSec: 100 }, NOW),
    ).toBe('belowTarget');
  });

  test('returns nearTarget for the calm 75%–125% zone', () => {
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 75, targetTokensPerSec: 100 }, NOW),
    ).toBe('nearTarget');
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 100, targetTokensPerSec: 100 }, NOW),
    ).toBe('nearTarget');
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 125, targetTokensPerSec: 100 }, NOW),
    ).toBe('nearTarget');
  });

  test('returns aboveTarget for >125% of target', () => {
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 126, targetTokensPerSec: 100 }, NOW),
    ).toBe('aboveTarget');
  });

  test('treats target<=0 as "no grading" — never punishes the user', () => {
    expect(classifyActivity({ activeAgents: 1, tokensPerSec: 5, targetTokensPerSec: 0 }, NOW)).toBe(
      'nearTarget',
    );
    expect(
      classifyActivity({ activeAgents: 1, tokensPerSec: 5000, targetTokensPerSec: -1 }, NOW),
    ).toBe('nearTarget');
  });
});

// Idle is graded by how long the user has been idle. Fresh idle is treated as
// urgent (you may have just stopped without realizing); over time it relaxes
// to calm. We pass `nowMs` explicitly so tests don't depend on Date.now().
test.describe('classifyActivity (idle decay)', () => {
  test('fresh idle (<2 min) → idleFresh (urgent)', () => {
    expect(
      classifyActivity(
        { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 100, idleSinceMs: NOW - 1000 },
        NOW,
      ),
    ).toBe('idleFresh');
    expect(
      classifyActivity(
        {
          activeAgents: 0,
          tokensPerSec: 0,
          targetTokensPerSec: 100,
          idleSinceMs: NOW - (IDLE_FRESH_MS - 1),
        },
        NOW,
      ),
    ).toBe('idleFresh');
  });

  test('moderate idle (2–10 min) → idleSettling', () => {
    expect(
      classifyActivity(
        {
          activeAgents: 0,
          tokensPerSec: 0,
          targetTokensPerSec: 100,
          idleSinceMs: NOW - IDLE_FRESH_MS,
        },
        NOW,
      ),
    ).toBe('idleSettling');
    expect(
      classifyActivity(
        {
          activeAgents: 0,
          tokensPerSec: 0,
          targetTokensPerSec: 100,
          idleSinceMs: NOW - (IDLE_CALM_MS - 1),
        },
        NOW,
      ),
    ).toBe('idleSettling');
  });

  test('long idle (>=10 min) → idleCalm', () => {
    expect(
      classifyActivity(
        {
          activeAgents: 0,
          tokensPerSec: 0,
          targetTokensPerSec: 100,
          idleSinceMs: NOW - IDLE_CALM_MS,
        },
        NOW,
      ),
    ).toBe('idleCalm');
    expect(
      classifyActivity(
        {
          activeAgents: 0,
          tokensPerSec: 0,
          targetTokensPerSec: 100,
          idleSinceMs: NOW - 24 * 60 * 60 * 1000,
        },
        NOW,
      ),
    ).toBe('idleCalm');
  });

  test('missing idleSinceMs assumes long idle (no surprise red flash)', () => {
    // Important UX guard: if the data feed forgets to include idleSinceMs,
    // we MUST default to the calm state. Otherwise an idle user with a
    // missing field would see a permanent red urgency icon.
    expect(
      classifyActivity({ activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 100 }, NOW),
    ).toBe('idleCalm');
    expect(
      classifyActivity(
        { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 100, idleSinceMs: null },
        NOW,
      ),
    ).toBe('idleCalm');
  });

  test('treats negative active counts as idle (defensive)', () => {
    expect(
      classifyActivity({ activeAgents: -1, tokensPerSec: 50, targetTokensPerSec: 100 }, NOW),
    ).toBe('idleCalm');
  });

  test('thresholds are at IDLE_FRESH_MS and IDLE_CALM_MS exactly', () => {
    // Boundary-condition test: the fresh→settling transition happens at
    // elapsed = IDLE_FRESH_MS (inclusive of settling), and settling→calm at
    // elapsed = IDLE_CALM_MS (inclusive of calm).
    expect(IDLE_FRESH_MS).toBeLessThan(IDLE_CALM_MS);
    expect(IDLE_FRESH_MS).toBeGreaterThanOrEqual(60_000); // not stupidly short
  });
});

// ---------------------------------------------------------------------------
// Animation tables — invariants the renderer + timer logic depend on
// ---------------------------------------------------------------------------

test.describe('animation tables', () => {
  test('every state has a color, period, and pulse depth defined', () => {
    for (const s of ALL_STATES) {
      expect(ACTIVITY_COLORS[s]).toMatch(/^#[0-9a-f]{6}$/i);
      expect(s in ACTIVITY_PERIOD_MS).toBe(true);
      expect(s in ACTIVITY_PULSE_DEPTH).toBe(true);
    }
  });

  test('the on-target ("nearTarget") zone is intentionally static', () => {
    // Calm-when-on-target is the central UX promise. Guard it in tests so it
    // can't drift back to a pulse without an explicit decision.
    expect(ACTIVITY_PERIOD_MS.nearTarget).toBeNull();
  });

  test('idleCalm is static (long-idle should not nag)', () => {
    expect(ACTIVITY_PERIOD_MS.idleCalm).toBeNull();
  });

  test('idleFresh and idleSettling pulse (escalation requires animation)', () => {
    // The whole point of the decay model is that fresh idle catches your eye.
    // Accidentally setting these to null would silently break the urgency cue.
    expect(ACTIVITY_PERIOD_MS.idleFresh).not.toBeNull();
    expect(ACTIVITY_PERIOD_MS.idleSettling).not.toBeNull();
  });

  test('idle decay periods get gentler as time passes', () => {
    // Fresh idle pulses faster (more attention), settling pulses slower
    // (relaxing toward calm). Calm has no pulse.
    expect(ACTIVITY_PERIOD_MS.idleFresh!).toBeLessThan(ACTIVITY_PERIOD_MS.idleSettling!);
  });

  test('all pulsing states use slow periods (>=1000ms)', () => {
    for (const s of ALL_STATES) {
      const period = ACTIVITY_PERIOD_MS[s];
      if (period !== null) {
        expect(period).toBeGreaterThanOrEqual(1000);
      }
    }
  });

  test('pulse depth never drops below 0.6 — pulses must stay soft', () => {
    for (const s of ALL_STATES) {
      expect(ACTIVITY_PULSE_DEPTH[s]).toBeGreaterThanOrEqual(0.6);
      expect(ACTIVITY_PULSE_DEPTH[s]).toBeLessThanOrEqual(1);
    }
  });

  test('stalled is the most pronounced pulse (correct attention hierarchy)', () => {
    for (const s of ALL_STATES) {
      if (s === 'stalled') continue;
      // Lower depth = more visible dip = more attention-grabbing.
      expect(ACTIVITY_PULSE_DEPTH.stalled).toBeLessThanOrEqual(ACTIVITY_PULSE_DEPTH[s]);
    }
  });
});

// ---------------------------------------------------------------------------
// computeAlpha
// ---------------------------------------------------------------------------

test.describe('computeAlpha', () => {
  test('static states stay at full brightness regardless of phase', () => {
    for (const phase of [0, 0.25, 0.5, 0.75, 1]) {
      expect(computeAlpha('idleCalm', phase)).toBe(1);
      expect(computeAlpha('nearTarget', phase)).toBe(1);
    }
  });

  test('pulsing states are full brightness at phase 0 and 1', () => {
    for (const s of ALL_STATES) {
      if (ACTIVITY_PERIOD_MS[s] === null) continue;
      expect(computeAlpha(s, 0)).toBeCloseTo(1, 5);
      expect(computeAlpha(s, 1)).toBeCloseTo(1, 5);
    }
  });

  test('pulsing states hit pulse-depth at phase 0.5 (cosine trough)', () => {
    for (const s of ALL_STATES) {
      if (ACTIVITY_PERIOD_MS[s] === null) continue;
      expect(computeAlpha(s, 0.5)).toBeCloseTo(ACTIVITY_PULSE_DEPTH[s], 5);
    }
  });

  test('cosine curve is symmetric around 0.5', () => {
    for (const phase of [0.1, 0.2, 0.3]) {
      expect(computeAlpha('stalled', phase)).toBeCloseTo(computeAlpha('stalled', 1 - phase), 5);
    }
  });
});

// ---------------------------------------------------------------------------
// formatBadge / formatRate / formatTooltip
// ---------------------------------------------------------------------------

test.describe('formatBadge', () => {
  test('returns null for zero or negative counts', () => {
    expect(formatBadge(0)).toBeNull();
    expect(formatBadge(-3)).toBeNull();
  });

  test('returns the digit for 1–9', () => {
    for (let n = 1; n <= 9; n++) {
      expect(formatBadge(n)).toBe(String(n));
    }
  });

  test('returns "9+" for any count >= 10', () => {
    expect(formatBadge(10)).toBe('9+');
    expect(formatBadge(42)).toBe('9+');
    expect(formatBadge(1000)).toBe('9+');
  });
});

test.describe('formatRate', () => {
  test('sub-1 rates render as "0"', () => {
    expect(formatRate(0)).toBe('0');
    expect(formatRate(0.4)).toBe('0');
  });

  test('integer-rounds rates under 1000', () => {
    expect(formatRate(42)).toBe('42');
    expect(formatRate(123.6)).toBe('124');
  });

  test('compacts to k-units above 1000', () => {
    expect(formatRate(1000)).toBe('1k');
    expect(formatRate(1234)).toBe('1.2k');
    expect(formatRate(9999)).toBe('10k');
  });
});

test.describe('formatTooltip', () => {
  test('idleFresh tooltip nudges the user to do something', () => {
    const a: TrayActivity = { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 100 };
    expect(formatTooltip(a, 'idleFresh')).toContain('Idle');
    expect(formatTooltip(a, 'idleFresh')).toMatch(/start|no agents/i);
  });

  test('idleSettling tooltip describes the wind-down', () => {
    const a: TrayActivity = { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 100 };
    expect(formatTooltip(a, 'idleSettling')).toContain('Idle');
  });

  test('idleCalm tooltip is neutral / unobtrusive', () => {
    const a: TrayActivity = { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: 100 };
    expect(formatTooltip(a, 'idleCalm')).toContain('Idle');
    expect(formatTooltip(a, 'idleCalm')).toContain('no active agents');
  });

  test('stalled tooltip flags the stall', () => {
    const a: TrayActivity = { activeAgents: 3, tokensPerSec: 0, targetTokensPerSec: 100 };
    expect(formatTooltip(a, 'stalled')).toContain('3 active');
    expect(formatTooltip(a, 'stalled')).toContain('stalled');
  });

  test('active tooltip includes count, rate, and % of target', () => {
    const a: TrayActivity = { activeAgents: 4, tokensPerSec: 75, targetTokensPerSec: 100 };
    const t = formatTooltip(a, 'belowTarget');
    expect(t).toContain('4 active');
    expect(t).toContain('75 tok/s');
    expect(t).toContain('75% of target');
  });

  test('omits "% of target" when no target is configured', () => {
    const a: TrayActivity = { activeAgents: 1, tokensPerSec: 50, targetTokensPerSec: 0 };
    const t = formatTooltip(a, 'nearTarget');
    expect(t).toContain('50 tok/s');
    expect(t).not.toContain('% of target');
  });
});

// ---------------------------------------------------------------------------
// buildActivitySvg — structural smoke tests (no full DOM parse)
// ---------------------------------------------------------------------------

test.describe('buildActivitySvg', () => {
  const baseActivity: TrayActivity = {
    activeAgents: 3,
    tokensPerSec: 100,
    targetTokensPerSec: 100,
  };

  test('produces a self-contained SVG with the requested size', () => {
    const svg = buildActivitySvg(baseActivity, 'nearTarget', { size: 22 });
    expect(svg.startsWith('<svg')).toBe(true);
    expect(svg.endsWith('</svg>')).toBe(true);
    expect(svg).toContain('width="22"');
    expect(svg).toContain('height="22"');
    expect(svg).toContain('viewBox="0 0 22 22"');
  });

  test('renders the AH constellation — 13 uniformly-tinted dots', () => {
    // NOTE: the activity used here has agents > 0 AND rate at target so the
    // fill plot lights every dot at full opacity. With no fill plot active,
    // every dot uses the same state color in the SVG.
    const svg = buildActivitySvg(baseActivity, 'stalled', { size: 22 });
    // Constellation has 13 state-colored dots + 2 badge circles (white ring
    // + dark body) for a non-zero agent count = 15 total.
    const circleCount = (svg.match(/<circle /g) ?? []).length;
    expect(circleCount).toBeGreaterThanOrEqual(13);
    // Every constellation dot uses the state color (no per-dot accent).
    const stateDotMatches = svg.match(new RegExp(`fill="${ACTIVITY_COLORS.stalled}"`, 'gi')) ?? [];
    expect(stateDotMatches.length).toBe(13);
  });

  test('monochromeColor option overrides the per-state hue (used on macOS)', () => {
    // On macOS we follow the menu-bar grayscale convention: dots render in
    // black on light appearance and white in dark. The state info is then
    // conveyed by fill level + pulse alone.
    const svg = buildActivitySvg(baseActivity, 'nearTarget', {
      size: 22,
      monochromeColor: '#000000',
    });
    // No state-colored dots when monochromeColor is set.
    expect(svg).not.toContain(`fill="${ACTIVITY_COLORS.nearTarget}"`);
    // Every constellation dot is the override color.
    const monoMatches = svg.match(/fill="#000000"/gi) ?? [];
    expect(monoMatches.length).toBe(13);
    // Badge keeps its colored design (dark body remains dark).
    expect(svg).toContain('fill="#0f172a"');
  });

  test('renders a badge for non-zero agent counts', () => {
    const svg = buildActivitySvg({ ...baseActivity, activeAgents: 3 }, 'nearTarget');
    // White outer ring + dark inner body + the digit text.
    expect(svg).toContain('fill="#ffffff"');
    expect(svg).toContain('fill="#0f172a"');
    expect(svg).toContain('>3</text>');
  });

  test('omits the badge entirely when no agents are active', () => {
    const svg = buildActivitySvg({ ...baseActivity, activeAgents: 0 }, 'idleCalm');
    // No inner dark badge body.
    expect(svg).not.toContain('fill="#0f172a"');
    // No digit text element.
    expect(svg).not.toMatch(/>\d<\/text>/);
  });

  test('badge text overflows to "9+" past 9 agents', () => {
    const svg = buildActivitySvg({ ...baseActivity, activeAgents: 25 }, 'nearTarget');
    expect(svg).toContain('>9+</text>');
  });

  test('all dots share the same alpha at phase 0 (full brightness)', () => {
    const svg = buildActivitySvg(baseActivity, 'stalled', { phase: 0 });
    // Every constellation dot's fill-opacity should be 1.000 at full brightness
    // (no plot active because no rateHistory was supplied).
    expect(svg).toContain('fill-opacity="1.000"');
    // No partial dots when there's no plot.
    expect(svg).not.toMatch(/fill-opacity="0\.[0-9]+"/);
  });

  test('alpha at phase 0.5 matches the configured pulse depth', () => {
    const svg = buildActivitySvg(baseActivity, 'stalled', { phase: 0.5 });
    const expected = ACTIVITY_PULSE_DEPTH.stalled.toFixed(3);
    expect(svg).toContain(`fill-opacity="${expected}"`);
  });

  test('static states render full alpha regardless of phase', () => {
    const a = buildActivitySvg(baseActivity, 'nearTarget', { phase: 0 });
    const b = buildActivitySvg(baseActivity, 'nearTarget', { phase: 0.5 });
    expect(a).toContain('fill-opacity="1.000"');
    expect(b).toContain('fill-opacity="1.000"');
  });
});

// ---------------------------------------------------------------------------
// Implicit fill-level plot (replaces the old sparkline)
// ---------------------------------------------------------------------------
//
// At `nearTarget` with `rateHistory`, dot opacity varies by row to encode the
// recent average rate as a "fill level" rising through the constellation.
// Bottom rows always lit, top rows dim until the rate climbs. The boundary
// between bright and dim rows IS the plot — no overlay is drawn.

test.describe('implicit fill-level plot', () => {
  const target = 100;
  const ALL_LIT = '1.000';
  const DIM_FLOOR = '0.300';

  // Pull every state-colored dot's fill-opacity from the SVG, in document
  // order (which corresponds to top-row → bottom-row in AH_LOGO_DOTS).
  function dotOpacities(svg: string, color: string): number[] {
    const re = new RegExp(`fill="${color}" fill-opacity="([0-9.]+)"`, 'gi');
    const out: number[] = [];
    let m: RegExpExecArray | null;
    while ((m = re.exec(svg)) !== null) out.push(parseFloat(m[1]!));
    return out;
  }

  test('uses tokensPerSec when rateHistory is missing (fill plot still active)', () => {
    // With agents=4 and rate=100/target=100, fill = 1.0 — every dot fully lit.
    const svg = buildActivitySvg(
      { activeAgents: 4, tokensPerSec: 100, targetTokensPerSec: target },
      'nearTarget',
    );
    const opacities = dotOpacities(svg, ACTIVITY_COLORS.nearTarget);
    expect(opacities.length).toBe(13);
    for (const a of opacities) expect(a).toBeCloseTo(1, 5);
  });

  test('high rate (well above target) lights up all rows', () => {
    const high = [130, 130, 130, 130, 130, 130, 130, 130]; // 1.3× target
    const svg = buildActivitySvg(
      { activeAgents: 4, tokensPerSec: 130, targetTokensPerSec: target, rateHistory: high },
      'nearTarget',
    );
    expect(svg).toContain(`fill-opacity="${ALL_LIT}"`);
    expect(svg).not.toContain(`fill-opacity="${DIM_FLOOR}"`);
  });

  test('low rate (well below target) dims the top rows', () => {
    const low = [60, 60, 60, 60, 60, 60, 60, 60]; // 0.6× target
    const svg = buildActivitySvg(
      { activeAgents: 4, tokensPerSec: 60, targetTokensPerSec: target, rateHistory: low },
      'nearTarget',
    );
    // Both extremes appear: top rows hit the dim floor, bottom rows full.
    expect(svg).toContain(`fill-opacity="${DIM_FLOOR}"`);
    expect(svg).toContain(`fill-opacity="${ALL_LIT}"`);
  });

  test('plot is monotonic — top dots are no brighter than bottom dots', () => {
    // For any same-target trajectory, the boundary should be a horizontal
    // band: dots in higher rows can only equal or be dimmer than dots below.
    const moderate = [85, 88, 90, 92, 95, 93, 91, 89]; // ~0.9× target
    const svg = buildActivitySvg(
      { activeAgents: 4, tokensPerSec: 89, targetTokensPerSec: target, rateHistory: moderate },
      'nearTarget',
    );
    // AH_LOGO_DOTS is laid out top-to-bottom in document order, so dot
    // opacities should be monotonically non-decreasing through the array.
    const opacities = dotOpacities(svg, ACTIVITY_COLORS.nearTarget);
    for (let i = 1; i < opacities.length; i++) {
      expect(opacities[i]).toBeGreaterThanOrEqual(opacities[i - 1]! - 1e-9);
    }
  });

  test('"full container" plot applies to every state with active agents', () => {
    // The fill metaphor is universal: idle = empty, near-target = full.
    // For all active-agent states the plot reads the rate vs target ratio.
    // Stalled is a special case: agents > 0 but rate ≈ 0 → empty container.
    const cases: Array<{
      state: ActivityState;
      agents: number;
      rate: number;
      expectFull: boolean;
    }> = [
      { state: 'stalled', agents: 2, rate: 0, expectFull: false },
      { state: 'low', agents: 1, rate: 15, expectFull: false },
      { state: 'belowTarget', agents: 3, rate: 50, expectFull: false },
      { state: 'nearTarget', agents: 4, rate: 100, expectFull: true },
      { state: 'aboveTarget', agents: 5, rate: 160, expectFull: true },
    ];
    for (const c of cases) {
      const svg = buildActivitySvg(
        { activeAgents: c.agents, tokensPerSec: c.rate, targetTokensPerSec: target },
        c.state,
      );
      const opacities = dotOpacities(svg, ACTIVITY_COLORS[c.state]);
      expect(opacities.length).toBe(13);
      if (c.expectFull) {
        // At/over target → every dot fully lit.
        for (const a of opacities) expect(a).toBeCloseTo(1, 5);
      } else {
        // Below target → at least one dim row exists (top of constellation).
        const hasDim = opacities.some(a => a < 0.99);
        const hasLit = opacities.some(a => a > 0.99);
        expect(hasDim).toBe(true);
        // Stalled (rate=0) leaves only the very bottom row near full; row 4
        // sits exactly at the fill boundary at fillLevel=0.
        if (c.state !== 'stalled') expect(hasLit).toBe(true);
      }
    }
  });

  test('idle states render as empty containers regardless of color', () => {
    // The "full container" promise: when no agents are running, the icon is
    // visibly empty — only the bottom row anchors. Active/at-target reads as
    // a clearly different shape, so the user can spot idle at a glance.
    const idleStates: ActivityState[] = ['idleFresh', 'idleSettling', 'idleCalm'];
    for (const s of idleStates) {
      const svg = buildActivitySvg(
        { activeAgents: 0, tokensPerSec: 0, targetTokensPerSec: target },
        s,
      );
      const opacities = dotOpacities(svg, ACTIVITY_COLORS[s]);
      // At fill=0, every row except the very bottom sits above the fill line.
      const dimCount = opacities.filter(a => a < 0.99).length;
      expect(dimCount).toBeGreaterThan(opacities.length / 2);
    }
  });

  test('falls back to fully lit when target is not configured', () => {
    // Without a target, the fill metaphor doesn't apply — we render every
    // dot at full brightness rather than guessing what the user wants.
    const svg = buildActivitySvg(
      { activeAgents: 4, tokensPerSec: 100, targetTokensPerSec: 0 },
      'nearTarget',
    );
    const opacities = dotOpacities(svg, ACTIVITY_COLORS.nearTarget);
    expect(opacities.length).toBe(13);
    for (const a of opacities) expect(a).toBeCloseTo(1, 5);
  });

  test('history-empty / single-sample fallbacks use tokensPerSec', () => {
    for (const history of [[], [100]]) {
      const svg = buildActivitySvg(
        { activeAgents: 4, tokensPerSec: 100, targetTokensPerSec: target, rateHistory: history },
        'nearTarget',
      );
      const opacities = dotOpacities(svg, ACTIVITY_COLORS.nearTarget);
      // tokensPerSec=100 / target=100 → fill 1.0 → all lit.
      expect(opacities.length).toBe(13);
      for (const a of opacities) expect(a).toBeCloseTo(1, 5);
    }
  });
});
