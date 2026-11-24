/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Solid wrapper for the Electron tray icon's pure SVG renderer.
 *
 * The renderer (`@agent-harbor/tray-activity`) has no Electron dependencies —
 * it just builds SVG markup — so we can mount it in a browser context for
 * Storybook, design review, or any other dev surface.
 *
 * The component supports two modes:
 *   - Static: caller controls `phase` (0..1).
 *   - Animated: when `animated` is true, an internal rAF loop drives `phase`
 *     using `ACTIVITY_PERIOD_MS` for the currently classified state. This is
 *     what users see in production (the Electron animation timer is a coarser
 *     12fps version of the same loop).
 */

import { Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import {
  ACTIVITY_PERIOD_MS,
  buildActivitySvg,
  classifyActivity,
  formatTooltip,
  type ActivityState,
  type TrayActivity,
} from '@agent-harbor/tray-activity';

// `T | undefined` (rather than bare `T`) on optional props so consumers that
// enable `exactOptionalPropertyTypes` can still pass an explicit `undefined`
// (e.g., `<TrayIcon nowMs={maybeNum} />` where maybeNum is sometimes undefined).
export interface TrayIconProps {
  /** Activity snapshot — same shape consumed by the Electron tray. */
  activity: TrayActivity;
  /**
   * Wall-clock used to grade idle. Defaults to `Date.now()` (live). Set this
   * to a fixed number for deterministic gallery-style stories, or to a signal
   * for the fast-forward idle-decay simulation.
   */
  nowMs?: number | undefined;
  /** Output square size in CSS pixels. Default 22 (native menu-bar size). */
  size?: number | undefined;
  /**
   * When true, drive `phase` continuously via requestAnimationFrame. Period
   * comes from ACTIVITY_PERIOD_MS for the currently classified state; static
   * states (idleCalm, nearTarget) hold at phase 0.
   */
  animated?: boolean | undefined;
  /** Fixed phase (0..1). Ignored when `animated` is true. */
  phase?: number | undefined;
  /**
   * When set, all constellation dots render in this color, mirroring the
   * macOS menu-bar grayscale convention. `#000000` for light appearance,
   * `#ffffff` for dark. State is then conveyed via fill level + pulse
   * cadence + the colored badge alone.
   */
  monochromeColor?: string | undefined;
  /** Optional inline styles forwarded to the wrapper element. */
  style?: JSX.CSSProperties | undefined;
}

/**
 * Render the tray icon for a given snapshot. The state is auto-classified
 * (so changing `activeAgents`/`tokensPerSec`/`targetTokensPerSec`/`idleSinceMs`
 * propagates to the icon exactly the way it does in production).
 */
export function TrayIcon(props: TrayIconProps): JSX.Element {
  const size = () => props.size ?? 22;
  const now = () => props.nowMs ?? Date.now();

  const state = createMemo<ActivityState>(() => classifyActivity(props.activity, now()));

  const [animPhase, setAnimPhase] = createSignal(0);

  let rafId: number | null = null;
  let startMs = 0;

  const tick = () => {
    const period = ACTIVITY_PERIOD_MS[state()];
    if (period === null) {
      setAnimPhase(0);
    } else {
      const elapsed = performance.now() - startMs;
      setAnimPhase((((elapsed % period) + period) % period) / period);
    }
    rafId = requestAnimationFrame(tick);
  };

  onMount(() => {
    if (props.animated) {
      startMs = performance.now();
      rafId = requestAnimationFrame(tick);
    }
  });

  onCleanup(() => {
    if (rafId !== null) cancelAnimationFrame(rafId);
  });

  const phase = () => (props.animated ? animPhase() : (props.phase ?? 0));

  const svg = createMemo(() => {
    const opts: { size: number; phase: number; monochromeColor?: string } = {
      size: size(),
      phase: phase(),
    };
    if (props.monochromeColor !== undefined) opts.monochromeColor = props.monochromeColor;
    return buildActivitySvg(props.activity, state(), opts);
  });

  const tooltip = createMemo(() => formatTooltip(props.activity, state()));

  return (
    <span
      title={tooltip()}
      style={{
        display: 'inline-block',
        width: `${size()}px`,
        height: `${size()}px`,
        'line-height': 0,
        ...props.style,
      }}
      // Solid renders the SVG markup directly. The renderer outputs a self-
      // contained <svg> element so this is safe.
      innerHTML={svg()}
    />
  );
}

/**
 * Convenience pairing: native (22px) + 4× zoom (88px), side by side. Matches
 * the gallery layout used in the design-review screenshots.
 */
export function TrayIconPair(props: Omit<TrayIconProps, 'size'>): JSX.Element {
  return (
    <span style={{ display: 'inline-flex', 'align-items': 'center', gap: '24px' }}>
      <TrayIcon {...props} size={22} />
      <TrayIcon {...props} size={88} />
    </span>
  );
}

/**
 * Read-only label that classifies the current snapshot and shows the state
 * name + tooltip. Useful in stories that mutate the activity over time.
 */
export function TrayIconStateLabel(props: {
  activity: TrayActivity;
  nowMs?: number | undefined;
}): JSX.Element {
  const now = () => props.nowMs ?? Date.now();
  const state = createMemo(() => classifyActivity(props.activity, now()));
  const tooltip = createMemo(() => formatTooltip(props.activity, state()));
  return (
    <span
      style={{
        'font-family': 'system-ui, sans-serif',
        'font-size': '12px',
        color: 'var(--text-secondary)',
      }}
    >
      <strong style={{ color: 'var(--text-primary)' }}>{state()}</strong>
      <Show when={tooltip()}>
        {' '}
        — <span>{tooltip()}</span>
      </Show>
    </span>
  );
}
