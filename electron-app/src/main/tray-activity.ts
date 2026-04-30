/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tray activity rendering — pure functions, no Electron imports.
 *
 * Produces the SVG used by the animated tray icon to convey:
 *   - the number of running (non-idling) agents (numeric badge)
 *   - the current LLM token-consumption rate vs a user-configured target
 *     (color-coded + a gentle pulse whose presence/period reflects how far
 *     we are from target)
 *
 * Animation philosophy: calm at target. The on-target zone is static; pulses
 * are slow (≥1.3s) and shallow (alpha never drops below 0.6) so the indicator
 * gently nudges rather than stresses the user. The most pronounced pulse is
 * reserved for the "stalled" state (active agents producing no tokens) where
 * attention is genuinely warranted.
 *
 * Data source: see specs/Public/Agent-Harbor-GUI.md ("Animated Tray Icon")
 * and specs/Public/REST-Service/API.md. The visual layer here is decoupled
 * from any specific transport; consumers feed it `TrayActivity` snapshots
 * derived from REST polling and/or SSE events.
 */

export interface TrayActivity {
  /** Number of running agents that are not idling (i.e. actively driving an agent). */
  activeAgents: number;
  /** Current aggregate LLM token consumption rate across all active agents. */
  tokensPerSec: number;
  /** User-configured target rate. <= 0 disables target-based grading. */
  targetTokensPerSec: number;
  /**
   * Timestamp (Date.now()) when the active-agent count last fell to 0. Used to
   * grade the urgency of `idle` — fresh idle is treated as a warning (you may
   * have just stopped interacting unintentionally), settling is amber, and
   * after a long quiet period the icon goes calm gray (you walked away). When
   * unset and the user is idle, we assume "long idle" and stay calm.
   */
  idleSinceMs?: number | null;
  /**
   * Recent token-rate samples (oldest first). Optional — when present at the
   * `nearTarget` state, the icon decorates the body with a small sparkline.
   * When absent, the body renders as a plain colored disk.
   */
  rateHistory?: number[];
}

export type ActivityState =
  | 'idleFresh' // 0 active agents, idle for less than IDLE_FRESH_MS — urgent
  | 'idleSettling' // idle for IDLE_FRESH_MS..IDLE_CALM_MS — relaxing
  | 'idleCalm' // idle for IDLE_CALM_MS+ — quiet, no attention asked
  | 'stalled' // active agents but ~0 tokens/sec (agents stuck)
  | 'low' // < 25% of target
  | 'belowTarget' // 25–75% of target
  | 'nearTarget' // 75–125% of target — the calm "good" zone
  | 'aboveTarget'; // > 125% of target — celebratory

/** A token rate below this counts as "stalled" when agents are active. */
export const STALLED_RATE_THRESHOLD = 1; // tokens/sec

/** Idle decay thresholds (ms). Tunable; exported for tests + spec parity. */
export const IDLE_FRESH_MS = 2 * 60 * 1000; // <2 min: urgent
export const IDLE_CALM_MS = 10 * 60 * 1000; // >=10 min: calm

/**
 * Classify the current activity. `nowMs` is the wall clock used to grade idle
 * duration — passed in (rather than read from `Date.now()` internally) so the
 * function stays pure and tests can drive time deterministically.
 */
export function classifyActivity(
  activity: TrayActivity,
  nowMs: number = Date.now(),
): ActivityState {
  const { activeAgents, tokensPerSec, targetTokensPerSec, idleSinceMs } = activity;
  if (activeAgents <= 0) {
    if (idleSinceMs == null) return 'idleCalm'; // unknown duration → assume calm
    const elapsed = nowMs - idleSinceMs;
    if (elapsed < IDLE_FRESH_MS) return 'idleFresh';
    if (elapsed < IDLE_CALM_MS) return 'idleSettling';
    return 'idleCalm';
  }
  if (tokensPerSec < STALLED_RATE_THRESHOLD) return 'stalled';
  if (targetTokensPerSec <= 0) return 'nearTarget';
  const ratio = tokensPerSec / targetTokensPerSec;
  if (ratio < 0.25) return 'low';
  if (ratio < 0.75) return 'belowTarget';
  if (ratio <= 1.25) return 'nearTarget';
  return 'aboveTarget';
}

/**
 * Color per state — used on Windows/Linux directly and on macOS when a
 * non-template colored variant is enabled (template images can't carry color).
 */
export const ACTIVITY_COLORS: Record<ActivityState, string> = {
  // Fresh idle is urgent — the user may have just stopped giving instructions
  // and isn't aware nothing is happening. We pick a red-orange (rather than
  // pure red) so that even at static frames, idleFresh is distinguishable
  // from `stalled` — animation alone is too easy to miss in a still glance.
  // The absence of a numeric badge further separates the two states.
  idleFresh: '#f15a3a', // red-orange
  idleSettling: '#f59e0b', // amber — relaxing
  idleCalm: '#9ca3af', // gray-400 — quiet, no attention asked
  stalled: '#ef4444', // red — needs attention
  low: '#f97316', // orange-500
  belowTarget: '#eab308', // yellow-500 — clearly distinct from `low` orange at 22px
  nearTarget: '#22c55e', // green — calm zone
  aboveTarget: '#3b82f6', // blue — celebratory
};

/**
 * Animation period in ms. `null` means no animation (static icon).
 * The on-target zone is intentionally static — calm, not stressful.
 */
export const ACTIVITY_PERIOD_MS: Record<ActivityState, number | null> = {
  idleFresh: 1500, // urgent but not panicked — slightly slower than `stalled`
  idleSettling: 2500, // relaxing toward calm
  idleCalm: null, // quiet — no animation
  stalled: 1300, // most pronounced (still gentle)
  low: 1700,
  belowTarget: 2200,
  nearTarget: null, // calm — no pulse when on-target
  aboveTarget: 3500, // slow gentle celebration
};

/**
 * Brightness floor reached at the dim phase of the cosine pulse (0..1).
 * Higher = subtler animation. We never drop below 0.6 so even the stalled
 * state pulses softly rather than blinking.
 */
export const ACTIVITY_PULSE_DEPTH: Record<ActivityState, number> = {
  idleFresh: 0.65, // slightly less aggressive than `stalled`
  idleSettling: 0.85, // gentle
  idleCalm: 1,
  stalled: 0.6,
  low: 0.7,
  belowTarget: 0.78,
  nearTarget: 1,
  aboveTarget: 0.85,
};

/**
 * Cosine-curve alpha multiplier for a given animation phase (0..1).
 * Phase 0 and 1 are full brightness; 0.5 hits the dim trough. Cosine is
 * used (rather than triangle/square) so the pulse feels organic.
 */
export function computeAlpha(state: ActivityState, phase: number): number {
  if (ACTIVITY_PERIOD_MS[state] === null) return 1;
  const depth = ACTIVITY_PULSE_DEPTH[state];
  const t = (1 - Math.cos(phase * 2 * Math.PI)) / 2; // 0 at edges, 1 at middle
  return 1 - (1 - depth) * t;
}

/** Badge text for the agent count: 0 → null (no badge), 1–9 → digit, 10+ → "9+". */
export function formatBadge(count: number): string | null {
  if (count <= 0) return null;
  if (count > 9) return '9+';
  return String(count);
}

/** Compact tokens/sec for tooltip text (e.g. 1234 → "1.2k"). */
export function formatRate(tokensPerSec: number): string {
  if (tokensPerSec < 1) return '0';
  if (tokensPerSec < 1000) return String(Math.round(tokensPerSec));
  return (tokensPerSec / 1000).toFixed(1).replace(/\.0$/, '') + 'k';
}

export function formatTooltip(activity: TrayActivity, state: ActivityState): string {
  const { activeAgents, tokensPerSec, targetTokensPerSec } = activity;
  if (state === 'idleFresh') {
    return 'Agent Harbor — Idle (no agents running — start something?)';
  }
  if (state === 'idleSettling') {
    return 'Agent Harbor — Idle (winding down)';
  }
  if (state === 'idleCalm') {
    return 'Agent Harbor — Idle (no active agents)';
  }
  if (state === 'stalled') {
    return `Agent Harbor — ${activeAgents} active · stalled (no token activity)`;
  }
  const ratePart = `${formatRate(tokensPerSec)} tok/s`;
  const targetPart =
    targetTokensPerSec > 0
      ? ` · ${Math.round((tokensPerSec / targetTokensPerSec) * 100)}% of target`
      : '';
  return `Agent Harbor — ${activeAgents} active · ${ratePart}${targetPart}`;
}

export interface RenderOptions {
  /** Output square size in px. Default 22 (macOS menu-bar friendly). */
  size?: number;
  /** Animation phase, 0..1. Default 0 (full brightness). */
  phase?: number;
}

/**
 * Build the SVG markup for the activity icon at a given animation phase.
 * The result is a self-contained SVG suitable for conversion to a NativeImage
 * via `nativeImage.createFromDataURL`.
 *
 * Visual structure:
 *   - A filled circle whose color encodes the activity state, with alpha
 *     modulated by the pulse phase.
 *   - A small bottom-right badge with the agent count (or none if 0).
 *     The badge has an outline so it remains legible on dark and light
 *     menu-bar/taskbar backgrounds.
 */
export function buildActivitySvg(
  activity: TrayActivity,
  state: ActivityState,
  options: RenderOptions = {},
): string {
  const size = options.size ?? 22;
  const phase = options.phase ?? 0;
  const color = ACTIVITY_COLORS[state];
  const alpha = computeAlpha(state, phase);

  const padding = 1;
  const radius = (size - padding * 2) / 2;
  const cx = size / 2;
  const cy = size / 2;

  const badge = formatBadge(activity.activeAgents);
  const badgeSize = Math.round(size * 0.6);
  const badgeR = badgeSize / 2;
  const badgeCx = size - badgeR - 0.5;
  const badgeCy = size - badgeR - 0.5;
  const badgeFontSize = Math.round(badgeSize * 0.72);
  // Letter-spacing tightens "9+" so the glyphs don't look cramped at native size.
  const badgeLetterSpacing = badge && badge.length > 1 ? -0.5 : 0;

  // Two-circle ring: the outer white circle gives a crisp 1-px halo against
  // any saturated body color (red/blue/green) without relying on stroke
  // sub-pixel rendering. The inner dark circle holds the white digit.
  const badgeRingR = badgeR;
  const badgeBodyR = badgeR - 1;
  const badgeMarkup = badge
    ? `<circle cx="${badgeCx}" cy="${badgeCy}" r="${badgeRingR}" fill="#ffffff"/>` +
      `<circle cx="${badgeCx}" cy="${badgeCy}" r="${badgeBodyR}" fill="#0f172a"/>` +
      `<text x="${badgeCx}" y="${badgeCy + 0.5}" font-family="-apple-system, system-ui, Segoe UI, sans-serif" ` +
      `font-size="${badgeFontSize}" font-weight="700" letter-spacing="${badgeLetterSpacing}" ` +
      `fill="#ffffff" text-anchor="middle" dominant-baseline="central">${badge}</text>`
    : '';

  // Sparkline overlay — rewards the calm "good" state with an at-a-glance
  // snapshot of the recent rate trajectory. Drawn only at `nearTarget` (the
  // intentionally-static state) so it doesn't compete with a pulse, and only
  // when history is supplied. Uses the upper portion of the disk so it
  // doesn't fight the bottom-right badge.
  const sparkline =
    state === 'nearTarget' && activity.rateHistory && activity.rateHistory.length >= 2
      ? buildSparkline(activity.rateHistory, activity.targetTokensPerSec, size)
      : '';

  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">` +
    `<circle cx="${cx}" cy="${cy}" r="${radius}" fill="${color}" fill-opacity="${alpha.toFixed(3)}"/>` +
    sparkline +
    badgeMarkup +
    `</svg>`
  );
}

/**
 * Build the sparkline overlay drawn inside the icon disk for `nearTarget`.
 *
 * Layout: a thin strip across the top of the disk, sized to clear the
 * bottom-right agent-count badge entirely (badge top sits at ~y=8.5 on a
 * 22px canvas; we keep the sparkline within y<=8).
 *   x: [3, 19]   (16px wide — leaves 3px gutters)
 *   y: [2.5, 8]  (5.5px tall — top strip, well above the badge)
 *
 * Y-axis maps the rate ratio (rate / target). The window is intentionally
 * tight — `[0.7, 1.3]` — because the sparkline only renders at `nearTarget`
 * (75–125% of target). A tight window means realistic deviations within the
 * calm zone produce *visible* line movement instead of huddling near the
 * target reference. Values outside the window clamp to the edges, but at
 * `nearTarget` that effectively never happens.
 *   ratio 0.7 → bottom of box
 *   ratio 1.0 → middle of box (target line)
 *   ratio 1.3 → top of box
 *
 * Renders three layers, top-to-bottom:
 *   1. A faint horizontal target reference line at ratio = 1.
 *   2. A filled area below the polyline (white at ~25% opacity) for graph feel.
 *   3. The sparkline polyline itself in solid white.
 */
const SPARKLINE_RATIO_MIN = 0.7;
const SPARKLINE_RATIO_MAX = 1.3;

function buildSparkline(history: number[], target: number, size: number): string {
  // Layout assumes 22px canvas; for other sizes we scale linearly so the
  // gallery's 4× zoom and any future sizes both look right.
  const scale = size / 22;
  const x0 = 3 * scale;
  const x1 = 19 * scale;
  const y0 = 2.5 * scale; // top
  const y1 = 8 * scale; // bottom — clears the badge top edge (badge top ≈ 8.5)
  const targetY = (y0 + y1) / 2;

  // Limit to the most recent N samples so the line doesn't get crammed at
  // sub-pixel widths. 16 samples across 16px native = 1px per sample.
  const maxPoints = 16;
  const samples = history.slice(-maxPoints);
  if (samples.length < 2) return '';

  const denom = target > 0 ? target : Math.max(...samples, 1);
  const span = x1 - x0;
  const ratioRange = SPARKLINE_RATIO_MAX - SPARKLINE_RATIO_MIN;
  const points = samples.map((v, i) => {
    const x = x0 + (i / (samples.length - 1)) * span;
    const ratio = Math.max(SPARKLINE_RATIO_MIN, Math.min(SPARKLINE_RATIO_MAX, v / denom));
    const normalized = (ratio - SPARKLINE_RATIO_MIN) / ratioRange; // 0..1
    const y = y1 - normalized * (y1 - y0);
    return `${x.toFixed(2)},${y.toFixed(2)}`;
  });
  const linePath = points.join(' ');
  // Closed polygon for the under-fill: line points + bottom-right corner +
  // bottom-left corner.
  const fillPath = `${linePath} ${x1.toFixed(2)},${y1.toFixed(2)} ${x0.toFixed(2)},${y1.toFixed(2)}`;

  const strokeWidth = Math.max(1, 1.5 * scale);

  return (
    // Target reference line — very faint white dash across the box.
    `<line x1="${x0}" y1="${targetY}" x2="${x1}" y2="${targetY}" ` +
    `stroke="#ffffff" stroke-opacity="0.35" stroke-width="0.5" stroke-dasharray="1.5 1.5"/>` +
    // Filled area under the line.
    `<polygon points="${fillPath}" fill="#ffffff" fill-opacity="0.25"/>` +
    // The line itself.
    `<polyline points="${linePath}" fill="none" stroke="#ffffff" ` +
    `stroke-width="${strokeWidth.toFixed(2)}" stroke-linecap="round" stroke-linejoin="round"/>`
  );
}

/**
 * Encode an SVG string as a `data:image/svg+xml;base64,...` URL.
 * Lives here (rather than in tray.ts) so the gallery preview script can
 * render frames in a regular browser without pulling in Electron.
 */
export function svgToDataUrl(svg: string): string {
  // Use globalThis.btoa where available (browser preview), Buffer in Node/Electron.
  if (
    typeof globalThis !== 'undefined' &&
    typeof (globalThis as { btoa?: unknown }).btoa === 'function'
  ) {
    return `data:image/svg+xml;base64,${(globalThis as { btoa: (s: string) => string }).btoa(svg)}`;
  }
  // Node.js path
  return `data:image/svg+xml;base64,${Buffer.from(svg).toString('base64')}`;
}
