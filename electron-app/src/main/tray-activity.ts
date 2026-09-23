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
 * Data source: see specs/Agent-Harbor-GUI.md ("Animated Tray Icon")
 * and specs/REST-Service/API.md. The visual layer here is decoupled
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
   * `nearTarget` state, the icon encodes the recent average rate as an
   * implicit fill level rising through the constellation (per-row dot
   * brightness). When absent, every dot renders at full brightness.
   */
  rateHistory?: number[];

  // Fleet-Connect M7/M8. All optional, so a snapshot from a pre-M7 server
  // renders exactly as it does today.
  /**
   * Whether these numbers describe this machine or the whole fleet.
   *
   * An absent value means `local`, which is what every pre-M7 server sends.
   */
  scope?: 'local' | 'fleet';
  /**
   * Set when a fleet feed has fallen back to local data.
   *
   * Disclosed in the tooltip and NOWHERE ELSE. It must never reach activity
   * classification: a reporting fallback is not a change in what the agents
   * are doing, and an icon that changed colour because the upstream feed
   * hiccuped would be telling the user something false.
   */
  degraded?: boolean;
  /** Per-executor breakdown, when a fleet frame carries one. */
  executors?: ExecutorActivity[];
}

/** One machine's contribution to a fleet snapshot. */
export interface ExecutorActivity {
  deviceName: string;
  activeAgents: number;
  tokensPerSec: number;
  online: boolean;
}

/**
 * Whether a snapshot describes the fleet.
 *
 * An unknown or absent scope is local: the tray must render a frame from an
 * older server exactly as it does today rather than guessing.
 */
export function isFleetScope(activity: TrayActivity): boolean {
  return activity.scope === 'fleet';
}

/**
 * How many machines a fleet snapshot spans.
 *
 * Counts every executor the roll-up listed, online or not: an asleep machine
 * with a running agent is still part of what the number covers, and omitting
 * it would make the breadth disagree with the menu below it.
 */
export function fleetMachineCount(activity: TrayActivity): number {
  return activity.executors?.length ?? 0;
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
    return 'Agent Harbor — Idle (no agents running — start something?)' + fleetSuffix(activity);
  }
  if (state === 'idleSettling') {
    return 'Agent Harbor — Idle (winding down)' + fleetSuffix(activity);
  }
  if (state === 'idleCalm') {
    return 'Agent Harbor — Idle (no active agents)' + fleetSuffix(activity);
  }
  if (state === 'stalled') {
    return `Agent Harbor — ${activeAgents} active · stalled (no token activity)${fleetSuffix(activity)}`;
  }
  const ratePart = `${formatRate(tokensPerSec)} tok/s`;
  const targetPart =
    targetTokensPerSec > 0
      ? ` · ${Math.round((tokensPerSec / targetTokensPerSec) * 100)}% of target`
      : '';
  return `Agent Harbor — ${activeAgents} active · ${ratePart}${targetPart}${fleetSuffix(activity)}`;
}

/**
 * What the tooltip adds for a fleet snapshot.
 *
 * Names the breadth, so "3 active" cannot be misread as three agents on this
 * laptop, and discloses a fallback when one is in effect — the tooltip is the
 * only place `degraded` is allowed to show up, because it is a statement about
 * the reporting rather than about the agents.
 */
export function fleetSuffix(activity: TrayActivity): string {
  const parts: string[] = [];
  if (isFleetScope(activity)) {
    const machines = fleetMachineCount(activity);
    parts.push(machines === 1 ? ' · across 1 machine' : ` · across ${machines} machines`);
  }
  if (activity.degraded) {
    parts.push(' · showing this machine only (fleet reporting unavailable)');
  }
  return parts.join('');
}

export interface RenderOptions {
  /** Output square size in px. Default 22 (macOS menu-bar friendly). */
  size?: number;
  /** Animation phase, 0..1. Default 0 (full brightness). */
  phase?: number;
  /**
   * When set, all constellation dots render in this color regardless of the
   * activity state — used on macOS where the menu-bar convention is grayscale.
   * The renderer in `tray.ts` passes `#000000` (or `#ffffff` in dark mode)
   * here so the icon mirrors first-party Apple menu bar items.
   *
   * The state is still communicated via the fill level (closeness to target)
   * and the pulse cadence (urgency); only the hue dimension is dropped.
   */
  monochromeColor?: string;
}

// ---------------------------------------------------------------------------
// Agent Harbor constellation geometry
// ---------------------------------------------------------------------------
//
// The icon shape mirrors the 13-dot constellation used in the Agent Harbor
// website logo (apps/agent-harbor.com/public/logo.png). Coordinates are
// normalized to [-1, 1] from the original 261×261 logo viewBox, so the
// constellation can be rasterized at any size by uniform scaling. Every dot
// is rendered uniformly — no per-dot brand accent — to match the website
// logo as users encounter it.

const AH_DOT_RADIUS_RATIO = 23.5 / 130.5; // ~0.180 of the half-width

interface AhDot {
  /** Normalized x in [-1, 1]; 0 is center. */
  x: number;
  /** Normalized y in [-1, 1]; 0 is center, +y is down. */
  y: number;
  /** Vertical row index (0..4 from top to bottom) — used for the fill plot. */
  row: number;
}

// Coordinates derived from the website logo. Each entry maps a dot center
// from the 261×261 logo space to the [-1, 1] normalized space:
//   normalized = (logo_coord - 130.5) / 130.5.
const AH_LOGO_DOTS: readonly AhDot[] = [
  // Row 0 — top
  { x: 0, y: -0.82, row: 0 },
  // Row 1
  { x: -0.406, y: -0.406, row: 1 },
  { x: 0, y: -0.406, row: 1 },
  { x: 0.406, y: -0.406, row: 1 },
  // Row 2 — middle
  { x: -0.82, y: 0, row: 2 },
  { x: -0.406, y: 0, row: 2 },
  { x: 0, y: 0, row: 2 },
  { x: 0.406, y: 0, row: 2 },
  { x: 0.82, y: 0, row: 2 },
  // Row 3
  { x: -0.406, y: 0.406, row: 3 },
  { x: 0, y: 0.406, row: 3 },
  { x: 0.406, y: 0.406, row: 3 },
  // Row 4 — bottom
  { x: 0, y: 0.82, row: 4 },
];

const AH_ROW_COUNT = 5;

/**
 * Implicit "plot" — when `nearTarget` is showing live history, brighten dots
 * up to and including the row whose vertical position matches the recent rate,
 * and dim rows above. The boundary between bright and dim rows IS the plot;
 * no explicit chart line is drawn.
 *
 * Returns an opacity multiplier in [0, 1] for the given row given a "fill
 * level" in [0, 1] (0 = only the very bottom row lit, 1 = all rows lit).
 *
 * Rows at or below the fill line render at full brightness; rows above the
 * fill line dim toward `dimFloor`. A one-row-wide taper above the boundary
 * keeps the transition organic rather than blocky.
 */
function rowOpacityForFillLevel(row: number, fillLevel: number, dimFloor: number): number {
  // Convert row index → vertical position from bottom (0..1).
  const rowFromBottom = (AH_ROW_COUNT - 1 - row) / (AH_ROW_COUNT - 1);
  // Distance ABOVE the fill line. Negative = below or at, render fully lit.
  const distance = rowFromBottom - fillLevel;
  if (distance <= 0) return 1;
  const taperWidth = 1 / (AH_ROW_COUNT - 1); // one row's worth
  if (distance >= taperWidth) return dimFloor;
  const t = distance / taperWidth;
  return 1 - (1 - dimFloor) * t;
}

/**
 * Map a TrayActivity to a fill-level in [0, 1] following the "full container"
 * metaphor: the icon is fully colorized when at or above target, fades
 * upward when below, and is fully empty when idle.
 *
 *   rate / target ≥ 1   → fill 1.0 (whole constellation lit)
 *   rate at target      → fill 1.0
 *   rate at half target → fill 0.5 (bottom half lit)
 *   rate 0 / idle       → fill 0.0 (only the very bottom row lit at edges)
 *
 * If the user has not configured a target (`targetTokensPerSec <= 0`) we
 * return `null`, which the renderer treats as "no plot — every dot lit"
 * (graceful degradation; we don't punish the user for no target).
 *
 * `rateHistory` is preferred when supplied (averaged over the last 8 samples
 * for stability), but the renderer falls back to `tokensPerSec` so the plot
 * works the moment the data feed connects, before any history accumulates.
 */
function computeFillLevel(activity: TrayActivity): number | null {
  const target = activity.targetTokensPerSec;
  if (!(target > 0)) return null;

  // Idle states (no active agents) are explicitly empty, regardless of any
  // residual tokensPerSec the data feed might still be reporting.
  if (activity.activeAgents <= 0) return 0;

  const samples =
    activity.rateHistory && activity.rateHistory.length >= 2
      ? activity.rateHistory.slice(-8)
      : null;
  const rate = samples
    ? samples.reduce((a, b) => a + b, 0) / samples.length
    : activity.tokensPerSec;
  return Math.max(0, Math.min(1, rate / target));
}

/**
 * Build the SVG markup for the activity icon at a given animation phase.
 * The result is a self-contained SVG suitable for conversion to a NativeImage
 * via `nativeImage.createFromDataURL`.
 *
 * Visual structure:
 *   - The Agent Harbor 13-dot constellation, all dots tinted with the same
 *     color: the activity state's color by default, or `monochromeColor`
 *     when supplied (used on macOS to follow the menu-bar grayscale
 *     convention). Pulse animation modulates all dots' alpha together.
 *   - The "full container" implicit plot: dot opacities vary by row to
 *     encode how close the current rate is to target. At target the whole
 *     constellation is fully lit; below target, top rows fade toward the
 *     dim floor; idle is fully empty (only the bottom row anchors). The
 *     constellation itself becomes the chart — no overlay.
 *   - A small bottom-right badge with the agent count (or none if 0). The
 *     badge keeps its colored design even on macOS (Bartender pattern: a
 *     small colored status pip on a monochrome glyph base).
 */
export function buildActivitySvg(
  activity: TrayActivity,
  state: ActivityState,
  options: RenderOptions = {},
): string {
  const size = options.size ?? 22;
  const phase = options.phase ?? 0;
  const stateColor = ACTIVITY_COLORS[state];
  const dotColor = options.monochromeColor ?? stateColor;
  const pulseAlpha = computeAlpha(state, phase);

  // Constellation geometry: dots fit a square of (size - 2*padding), centered.
  // Each dot's center maps from normalized [-1, 1] to [pad+r, size-pad-r].
  const padding = 1;
  const halfExtent = size / 2 - padding;
  const dotR = AH_DOT_RADIUS_RATIO * halfExtent;
  const cx = size / 2;
  const cy = size / 2;

  // The "full container" plot applies to *every* state: idle = empty
  // (everything dim), at-target = full (everything lit), in-between =
  // partial fill rising through the rows. When the user has not configured
  // a target the renderer skips the plot and lights all dots uniformly.
  const fillLevel = computeFillLevel(activity);
  // Dim floor: opacity of dots above the fill line. Kept at ≈0.30 so a dim
  // dot reads as visibly different from a lit dot at native 22px — going
  // lower makes the icon feel "broken" rather than "quiet"; going higher
  // erases the contrast altogether.
  const PLOT_DIM_FLOOR = 0.3;

  let dotsMarkup = '';
  for (const dot of AH_LOGO_DOTS) {
    const x = cx + dot.x * halfExtent;
    const y = cy + dot.y * halfExtent;
    const rowOpacity =
      fillLevel === null ? 1 : rowOpacityForFillLevel(dot.row, fillLevel, PLOT_DIM_FLOOR);
    const alpha = pulseAlpha * rowOpacity;
    dotsMarkup +=
      `<circle cx="${x.toFixed(2)}" cy="${y.toFixed(2)}" r="${dotR.toFixed(2)}" ` +
      `fill="${dotColor}" fill-opacity="${alpha.toFixed(3)}"/>`;
  }

  // Agent count badge — bottom-right corner, same construction as before.
  const badge = formatBadge(activity.activeAgents);
  const badgeSize = Math.round(size * 0.6);
  const badgeR = badgeSize / 2;
  const badgeCx = size - badgeR - 0.5;
  const badgeCy = size - badgeR - 0.5;
  const badgeFontSize = Math.round(badgeSize * 0.72);
  const badgeLetterSpacing = badge && badge.length > 1 ? -0.5 : 0;
  const badgeRingR = badgeR;
  const badgeBodyR = badgeR - 1;
  // Place the digit baseline so its cap-height midpoint lands on the badge
  // center. Using an explicit baseline (rather than `dominant-baseline=central`)
  // is necessary because librsvg — used by sharp for the gallery PNG and by
  // some Electron rendering paths — does not reliably honor that property,
  // leaving the digit visibly off-center at small sizes. The factor was
  // tuned by visual review against librsvg's font fallback; sans-serif
  // cap-heights vary across fonts so the value is empirical.
  const badgeBaselineY = badgeCy + badgeFontSize * 0.33;
  const badgeMarkup = badge
    ? `<circle cx="${badgeCx}" cy="${badgeCy}" r="${badgeRingR}" fill="#ffffff"/>` +
      `<circle cx="${badgeCx}" cy="${badgeCy}" r="${badgeBodyR}" fill="#0f172a"/>` +
      `<text x="${badgeCx}" y="${badgeBaselineY.toFixed(2)}" font-family="-apple-system, system-ui, Segoe UI, sans-serif" ` +
      `font-size="${badgeFontSize}" font-weight="700" letter-spacing="${badgeLetterSpacing}" ` +
      `fill="#ffffff" text-anchor="middle">${badge}</text>`
    : '';

  return (
    `<svg xmlns="http://www.w3.org/2000/svg" width="${size}" height="${size}" viewBox="0 0 ${size} ${size}">` +
    dotsMarkup +
    badgeMarkup +
    `</svg>`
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

/**
 * One row of the tray menu's fleet section.
 *
 * A plain shape rather than Electron's `MenuItemConstructorOptions`, so the
 * section can be built and asserted without an Electron runtime — the menu
 * builder maps these onto the real type. Read-only by construction: there is
 * no action here beyond opening the fleet view, because the tray is not where
 * a machine gets administered.
 */
export interface FleetMenuRow {
  label: string;
  /** False for an offline machine, which renders dimmed rather than hidden. */
  enabled: boolean;
  /** The executor this row stands for, or undefined for the heading. */
  deviceName?: string;
}

/**
 * The fleet section of the tray menu, or an empty list when there is none.
 *
 * Offline machines are listed and DIMMED rather than dropped: a machine that
 * went to sleep with an agent on it is exactly what a user opens this menu to
 * find, and hiding it would answer "where is my agent?" with silence.
 */
export function fleetMenuSection(activity: TrayActivity): FleetMenuRow[] {
  if (!isFleetScope(activity)) return [];
  const executors = activity.executors ?? [];
  if (executors.length === 0) return [];

  const rows: FleetMenuRow[] = [
    {
      label: `Fleet — ${executors.length === 1 ? '1 machine' : `${executors.length} machines`}`,
      enabled: false,
    },
  ];
  for (const executor of executors) {
    const agents = executor.activeAgents === 1 ? '1 agent' : `${executor.activeAgents} agents`;
    rows.push({
      label: executor.online
        ? `${executor.deviceName} — ${agents}`
        : `${executor.deviceName} — ${agents} (offline)`,
      enabled: executor.online,
      deviceName: executor.deviceName,
    });
  }
  return rows;
}
