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

import {
  assertMockupDisclaimerShown,
  readDerivedMarker,
  type MockupDisclaimer,
} from '@agent-harbor/webui-shared/viewmodel/mockup-disclaimer-vm';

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

export const AH_DOT_RADIUS_RATIO = 23.5 / 130.5; // ~0.180 of the half-width

export interface AhDot {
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
export const AH_LOGO_DOTS: readonly AhDot[] = [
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

// ============================================================================
// Feedback announcements (specs/Communication-Channels.md § "Tray Channel")
// ============================================================================
//
// The tray is a channel in Agent Harbor's channel model: a task can arrive on
// it, and a feedback request from such a task is delivered back to it. Its
// capabilities are what a native menu line has — a short label and a link.
// It cannot show media, host HTML, let the user draw or take an answer, so
// every request delivered to it is an *announcement*: the question, what it
// needs that the tray cannot show, and a link to the Agent Harbor app, which
// serves the request in full. The tray never renders a reduced request as if
// it were the request.
//
// The deliveries come from the daemon's tray feed,
// `GET /api/v1/feedback-deliveries?channel=tray`, whose wire shape is
// `FeedbackDeliveryFeed` (crates/ah-rest-api-contract/src/channels.rs).

// A request about a mockup derived from the user's own product carries the
// mockup's disclaimer on the feed (`derived`). The tray cannot show the
// mockup, but it is where the user glances first, so it shows the disclaimer
// with the request -- in the menu and in the notification -- and refuses a
// feed whose marker arrived without it. The marker is read, and what the tray
// rendered is checked, by the same shared viewmodel every other surface uses
// (webui/shared/src/viewmodel/mockup-disclaimer-vm.ts).

/** The tray's channel identifier. */
export const TRAY_CHANNEL = 'tray';

/**
 * The launcher's channel identifier (the keyboard-shortcut prompt box,
 * specs/Slint-Tier1-Launcher-PRD.md). A request from a task the launcher
 * submitted is served in full by this app, which reads the launcher's feed
 * with the same parser (specs/Communication-Channels.md § "Launcher Channel").
 */
export const LAUNCHER_CHANNEL = 'launcher';

/** Delivery lifecycle state of one request on the tray. */
export type TrayFeedbackDeliveryState = 'delivered' | 'retracted' | 'failed';

/** One delivery, as the daemon reports it (`FeedbackChannelDelivery`). */
export interface TrayFeedbackDelivery {
  channel: string;
  mode: 'request' | 'announcement';
  needs: string[];
  unmet: string[];
  link: string;
  state: TrayFeedbackDeliveryState;
  deliveredAt: string;
  retractedAt?: string;
  retraction?: string;
  error?: string;
}

/** One item of the tray feed (`FeedbackDeliveryFeedItem`). */
export interface TrayFeedbackItem {
  feedbackId: string;
  taskId: string;
  type: string;
  question: string;
  status: string;
  delivery: TrayFeedbackDelivery;
  /** The disclaimer of the derived mockup the request shows, if any. */
  disclaimer?: MockupDisclaimer;
}

/** What the tray shows for one request. */
export interface TrayFeedbackEntry {
  feedbackId: string;
  question: string;
  /** The surface that serves the request in full. */
  link: string;
  /** Plain-language names of what the request needs that the tray lacks. */
  missing: string[];
  /** `announced` while the request is live; `retracted` once withdrawn. */
  state: 'announced' | 'retracted';
  /**
   * The disclaimer of a mockup derived from the user's own product, when the
   * request shows one; every rendering of the entry shows it.
   */
  disclaimer?: MockupDisclaimer;
}

/** The OS notification announcing one request. */
export interface FeedbackNotification {
  title: string;
  body: string;
}

/** The changes between two tray feeds, for notifications and menu updates. */
export interface TrayFeedbackChange {
  announced: TrayFeedbackEntry[];
  retracted: TrayFeedbackEntry[];
}

/** One row of the tray menu's feedback section. */
export interface FeedbackMenuRow {
  label: string;
  enabled: boolean;
  /** Opened when the row is selected; absent for the heading. */
  link?: string;
}

/** Plain-language names for the capabilities a request can need. */
const CAPABILITY_PHRASES: Record<string, string> = {
  rich_content: 'formatted content',
  attachments: 'attached images or pages',
  annotation: 'drawing on the design',
  interactive_html: 'an interactive page',
  variant_comparison: 'comparing variants side by side',
  inline_reply: 'answering in place',
};

/** Longest question text shown in a menu row before it is ellipsized. */
export const FEEDBACK_MENU_QUESTION_CHARS = 60;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function requireString(record: Record<string, unknown>, key: string, where: string): string {
  const value = record[key];
  if (typeof value !== 'string' || value.length === 0) {
    throw new Error(`tray feed: ${where}.${key} must be a non-empty string`);
  }
  return value;
}

function requireStringArray(record: Record<string, unknown>, key: string, where: string): string[] {
  const value = record[key];
  if (!Array.isArray(value) || !value.every(entry => typeof entry === 'string')) {
    throw new Error(`tray feed: ${where}.${key} must be an array of strings`);
  }
  return value as string[];
}

function optionalString(record: Record<string, unknown>, key: string): string | undefined {
  const value = record[key];
  return typeof value === 'string' ? value : undefined;
}

/**
 * Parse the daemon's feedback feed for one of this app's channels (the tray
 * by default, or the launcher).
 *
 * Strict on everything the app acts on: a feed for another channel, a
 * delivery without an http(s) link, or an unknown mode or state is an error
 * rather than something rendered. An announcement the tray cannot link from
 * would be exactly the silent degradation the channel model forbids.
 */
export function parseTrayFeedbackFeed(
  payload: unknown,
  channel: string = TRAY_CHANNEL,
): TrayFeedbackItem[] {
  if (!isRecord(payload)) throw new Error('tray feed: payload must be an object');
  if (payload['channel'] !== channel) {
    throw new Error(
      `tray feed: expected channel "${channel}", got ${JSON.stringify(payload['channel'])}`,
    );
  }
  if (!Array.isArray(payload['items'])) throw new Error('tray feed: items must be an array');
  return payload['items'].map((raw, index) => {
    const where = `items[${index}]`;
    if (!isRecord(raw)) throw new Error(`tray feed: ${where} must be an object`);
    const rawDelivery = raw['delivery'];
    if (!isRecord(rawDelivery)) throw new Error(`tray feed: ${where}.delivery must be an object`);
    const dwhere = `${where}.delivery`;
    const mode = requireString(rawDelivery, 'mode', dwhere);
    if (mode !== 'request' && mode !== 'announcement') {
      throw new Error(`tray feed: ${dwhere}.mode ${JSON.stringify(mode)} is unknown`);
    }
    const state = requireString(rawDelivery, 'state', dwhere);
    if (state !== 'delivered' && state !== 'retracted' && state !== 'failed') {
      throw new Error(`tray feed: ${dwhere}.state ${JSON.stringify(state)} is unknown`);
    }
    const link = requireString(rawDelivery, 'link', dwhere);
    let parsedLink: URL;
    try {
      parsedLink = new URL(link);
    } catch {
      throw new Error(`tray feed: ${dwhere}.link ${JSON.stringify(link)} is not a URL`);
    }
    if (parsedLink.protocol !== 'http:' && parsedLink.protocol !== 'https:') {
      throw new Error(`tray feed: ${dwhere}.link must be http(s), got ${parsedLink.protocol}`);
    }
    const delivery: TrayFeedbackDelivery = {
      channel: requireString(rawDelivery, 'channel', dwhere),
      mode,
      needs: requireStringArray(rawDelivery, 'needs', dwhere),
      unmet: requireStringArray(rawDelivery, 'unmet', dwhere),
      link,
      state,
      deliveredAt: requireString(rawDelivery, 'deliveredAt', dwhere),
    };
    const retractedAt = optionalString(rawDelivery, 'retractedAt');
    if (retractedAt !== undefined) delivery.retractedAt = retractedAt;
    const retraction = optionalString(rawDelivery, 'retraction');
    if (retraction !== undefined) delivery.retraction = retraction;
    const error = optionalString(rawDelivery, 'error');
    if (error !== undefined) delivery.error = error;
    if (delivery.channel !== channel) {
      throw new Error(`tray feed: ${dwhere}.channel is ${JSON.stringify(delivery.channel)}`);
    }
    // A malformed derived marker refuses the feed like any other malformed
    // field the tray acts on: listing the request without its disclaimer is
    // exactly what the marker exists to prevent.
    let disclaimer: MockupDisclaimer | undefined;
    try {
      disclaimer = readDerivedMarker(raw['derived'], `tray feed: ${where}`);
    } catch (error) {
      throw new Error(error instanceof Error ? error.message : String(error));
    }
    const item: TrayFeedbackItem = {
      feedbackId: requireString(raw, 'feedbackId', where),
      taskId: requireString(raw, 'taskId', where),
      type: requireString(raw, 'type', where),
      question: requireString(raw, 'question', where),
      status: requireString(raw, 'status', where),
      delivery,
    };
    if (disclaimer) item.disclaimer = disclaimer;
    return item;
  });
}

/**
 * What the tray shows for each feed item.
 *
 * Every live delivery is an announcement on the tray, whatever mode the
 * daemon recorded: the tray cannot take an answer in place, so a request it
 * showed as a bare question would be a request the user cannot answer where
 * it appears. `missing` therefore always includes answering in place, plus
 * whatever else the request needs.
 */
export function trayFeedbackEntries(items: TrayFeedbackItem[]): TrayFeedbackEntry[] {
  return items.map(item => {
    const unmet = new Set(item.delivery.unmet);
    unmet.add('inline_reply');
    const missing = item.delivery.needs
      .filter(need => unmet.has(need))
      .concat([...unmet].filter(need => !item.delivery.needs.includes(need)))
      .map(need => CAPABILITY_PHRASES[need] ?? need);
    return withDisclaimer(
      {
        feedbackId: item.feedbackId,
        question: item.question,
        link: item.delivery.link,
        missing,
        state: item.delivery.state === 'retracted' ? 'retracted' : 'announced',
      },
      item.disclaimer,
    );
  });
}

function withDisclaimer(
  entry: TrayFeedbackEntry,
  disclaimer: MockupDisclaimer | undefined,
): TrayFeedbackEntry {
  return disclaimer ? { ...entry, disclaimer } : entry;
}

/**
 * What the app shows for each item of the launcher's feed.
 *
 * The launcher's requests are served in full by this app (the WebUI task
 * page it hosts), so unlike the tray nothing is added to what the daemon
 * recorded: `missing` lists only what the delivery itself reports unmet,
 * which is empty for a request the launcher channel serves.
 */
export function appFeedbackEntries(items: TrayFeedbackItem[]): TrayFeedbackEntry[] {
  return items.map(item =>
    withDisclaimer(
      {
        feedbackId: item.feedbackId,
        question: item.question,
        link: item.delivery.link,
        missing: item.delivery.unmet.map(need => CAPABILITY_PHRASES[need] ?? need),
        state: item.delivery.state === 'retracted' ? 'retracted' : 'announced',
      },
      item.disclaimer,
    ),
  );
}

/**
 * The announcements that appeared and the ones that were retracted between
 * two successive tray feeds. A request that vanishes from the feed without a
 * retraction (answered elsewhere, expired) also leaves the menu, and counts
 * as retracted for the tray's purposes.
 */
export function diffTrayFeedback(
  previous: TrayFeedbackEntry[],
  next: TrayFeedbackEntry[],
): TrayFeedbackChange {
  const before = new Map(previous.map(entry => [entry.feedbackId, entry]));
  const after = new Map(next.map(entry => [entry.feedbackId, entry]));
  const announced = next.filter(
    entry => entry.state === 'announced' && before.get(entry.feedbackId)?.state !== 'announced',
  );
  const retracted: TrayFeedbackEntry[] = [];
  for (const entry of previous) {
    if (entry.state !== 'announced') continue;
    const now = after.get(entry.feedbackId);
    if (!now) retracted.push({ ...entry, state: 'retracted' });
    else if (now.state === 'retracted') retracted.push(now);
  }
  return { announced, retracted };
}

function ellipsize(text: string, max: number): string {
  const flat = text.replace(/\s+/g, ' ').trim();
  return flat.length <= max ? flat : `${flat.slice(0, max - 1)}…`;
}

/**
 * The feedback section of the tray menu: a heading and one row per live
 * announcement, each naming what the request needs and opening the Agent
 * Harbor app at the request. Retracted announcements are not shown — a row
 * for a withdrawn request would send the user to a request that no longer
 * exists.
 */
export function feedbackMenuSection(entries: TrayFeedbackEntry[]): FeedbackMenuRow[] {
  const live = entries.filter(entry => entry.state === 'announced');
  if (live.length === 0) return [];
  const rows: FeedbackMenuRow[] = [
    {
      label: `Needs your input — ${live.length === 1 ? '1 request' : `${live.length} requests`}`,
      enabled: false,
    },
  ];
  for (const entry of live) {
    const question = ellipsize(entry.question, FEEDBACK_MENU_QUESTION_CHARS);
    const needs = entry.missing.length > 0 ? ` (needs ${entry.missing.join(', ')})` : '';
    const entryRows: FeedbackMenuRow[] = [
      {
        label: `${entry.disclaimer ? `${MOCKUP_ROW_PREFIX} ` : ''}${question}${needs} — Open in Agent Harbor`,
        enabled: true,
        link: entry.link,
      },
    ];
    if (entry.disclaimer) {
      // Never ellipsized: both halves, in full, directly under the request.
      entryRows.push(
        { label: `${DISCLAIMER_ROW_INDENT}${entry.disclaimer.mockup}`, enabled: false },
        { label: `${DISCLAIMER_ROW_INDENT}${entry.disclaimer.differences}`, enabled: false },
      );
    }
    assertMockupDisclaimerShown(
      entry.disclaimer,
      entryRows.map(row => row.label).join('\n'),
      'the tray menu',
    );
    rows.push(...entryRows);
  }
  return rows;
}

/** Marks the menu row of a request about a derived mockup. */
export const MOCKUP_ROW_PREFIX = '[Mockup]';

/** Indents the disclaimer rows under the request they belong to. */
const DISCLAIMER_ROW_INDENT = '    ';

/**
 * The OS notification that announces a request: its question, the
 * disclaimer of the derived mockup it shows (in full, right after the
 * question), and -- on the tray, which cannot serve it -- what it needs and
 * where to open it. `where` is the closing instruction for the user.
 */
export function feedbackNotification(
  entry: TrayFeedbackEntry,
  where?: string,
): FeedbackNotification {
  const needs = entry.missing.length > 0 ? ` It needs ${entry.missing.join(', ')}.` : '';
  const parts = [entry.question];
  if (entry.disclaimer) parts.push(entry.disclaimer.text);
  const notification = {
    title: 'Agent Harbor needs your input',
    body: `${parts.join('\n')}${needs}${where ? ` ${where}` : ''}`,
  };
  assertMockupDisclaimerShown(entry.disclaimer, notification.body, 'the feedback notification');
  return notification;
}
