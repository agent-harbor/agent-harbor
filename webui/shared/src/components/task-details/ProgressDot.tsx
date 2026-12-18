/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A status dot that doubles as a progress indicator (operator, 2026-11-18:
 * "circular progress bar that also double as activity indicators … A subtle
 * difference in the main color can be used to render a pie chart indicator").
 *
 * The colour is the state, the shared status tone's (common/status-tone): blue
 * running, violet starting, amber waiting, slate paused, orange stuck, red
 * failed, grey planned or done. It is a ring with an
 * empty centre (operator, 2026-11-18: "they might look better if we make them
 * colored outlines with an empty center"): with a `fraction`, the part done
 * is an arc in the full colour, clockwise from twelve o'clock, over a faint
 * track of the same hue; without one it is a plain ring. Used by the home tree (initiatives, campaigns, sessions) and
 * the task page's session list, in place of progress bars and row fills.
 *
 * A pure view.
 */

import { Show, type JSX } from 'solid-js';

import { format, t } from '../../l10n';
import { STATUS_ICON_CLASS, statusTone, type StatusTone } from '../common/status-tone.js';

/** The state a dot shows, which picks its colour. */
export type ProgressDotTone =
  | 'running'
  | 'waiting'
  | 'paused'
  | 'stuck'
  | 'failed'
  | 'idle'
  | 'done'
  | 'cancelled'
  | 'starting';

/**
 * The status tone each dot tone draws in; the SVG draws in `currentColor`. A
 * done dot is grey like a planned one (the operator, 2026-11-18), not green:
 * the shape tells them apart (a filled disc, not a ring), as it does a
 * cancelled one (a struck ring) and a paused one (a ring with a pause mark).
 */
const STATUS_OF_TONE: Record<ProgressDotTone, StatusTone> = {
  running: 'active',
  waiting: 'waiting',
  paused: 'paused',
  stuck: 'warning',
  failed: 'error',
  idle: 'neutral',
  done: 'neutral',
  cancelled: 'skipped',
  starting: 'queued',
};

/** The dot tone of each status tone. */
const TONE_OF_STATUS: Record<StatusTone, ProgressDotTone> = {
  active: 'running',
  queued: 'starting',
  waiting: 'waiting',
  paused: 'paused',
  warning: 'stuck',
  error: 'failed',
  success: 'done',
  skipped: 'cancelled',
  neutral: 'idle',
};

/** The state a dot tone names, in the current locale (its tooltip and accessible name). */
export function toneLabel(tone: ProgressDotTone): string {
  switch (tone) {
    case 'running':
      return format(t({ ctx: 'session state' })`Running`);
    case 'waiting':
      return format(t({ ctx: 'session state' })`Waiting`);
    case 'paused':
      return format(t({ ctx: 'session state' })`Paused`);
    case 'stuck':
      return format(t({ ctx: 'session state' })`Stuck`);
    case 'failed':
      return format(t({ ctx: 'session state' })`Failed`);
    case 'idle':
      return format(t({ ctx: 'session state' })`Planned`);
    case 'done':
      return format(t({ ctx: 'session state' })`Done`);
    case 'cancelled':
      return format(t({ ctx: 'session state' })`Cancelled`);
    case 'starting':
      return format(t({ ctx: 'session state' })`Starting`);
  }
}

export interface ProgressDotProps {
  tone: ProgressDotTone;
  /** The part done, 0 to 1; absent: a plain ring. */
  fraction?: number | undefined;
  /** The diameter in pixels; 10 by default (operator, 2026-11-19: a bit smaller). */
  size?: number;
  /** Pulses softly (a running or starting session). */
  pulse?: boolean;
  /** The tooltip and accessible name; defaults to the state and the percentage. */
  title?: string;
  class?: string;
  testId?: string;
}

/** The tone of a session or campaign status (the task page's crumb, the tree's rows). */
export function progressDotTone(status: string | null | undefined): ProgressDotTone {
  return TONE_OF_STATUS[statusTone(status)];
}

/**
 * A dot's default tooltip with progress: the state's label and the
 * percentage done (`Running · 40% done`); the task list's rows share it.
 */
export function stateWithPercentDone(state: string, done: number): string {
  return format(
    t({
      comment: 'state: a session state such as Running; done: the percentage done, a whole number',
    })`${state} · ${done}% done`,
  );
}

const clamp = (value: number) => Math.min(1, Math.max(0, value));

/**
 * The colour of a pie's track: the interactive boundary a step towards the
 * text colour, >= 3:1 on the sidebar, its cards and its row fills in both
 * themes (LSB-44); also the hollow ring of a row with no progress to show.
 */
export const PROGRESS_DOT_TRACK =
  'color-mix(in oklab, var(--border-interactive) 85%, var(--text-primary))';

/**
 * The one pace of every ring's animation (the operator, 2026-11-19: "Let's try
 * slightly slower pie indicators everywhere"): a change of the part done or of
 * the colour eases over 700 ms (at Normal motion speed).
 */
const RING_DURATION = 'calc(var(--motion-duration-cycle) * 0.7)';

/**
 * A pulse's cycle: four ring paces (4 × 700 ms = 2.8 s at Normal speed;
 * Tailwind's is 2 s). Both are the motion tokens (Design-System.md "Motion"),
 * so they follow the motion setting and speed.
 */
const PULSE_DURATION = 'calc(var(--motion-duration-cycle) * 2.8)';

const RING_TRANSITION = `color ${RING_DURATION} var(--motion-ease-standard)`;
const ARC_TRANSITION = `stroke-dasharray ${RING_DURATION} var(--motion-ease-standard), ${RING_TRANSITION}`;

/** The ring's stroke width for a ring `size` px across: 2 px at 12, never under 1.5. */
export function ringStroke(size: number): number {
  return Math.max(1.5, Math.round((size / 6) * 2) / 2);
}

/**
 * The `stroke-dasharray` of the arc for `fraction` of a ring of radius `r`:
 * the arc's length, then the rest of the circumference.
 */
export function ringDashArray(fraction: number, r: number): string {
  const circumference = 2 * Math.PI * r;
  const arc = clamp(fraction) * circumference;
  return `${arc.toFixed(3)} ${circumference.toFixed(3)}`;
}

export function ProgressDot(props: ProgressDotProps): JSX.Element {
  const size = () => props.size ?? 10;
  const stroke = () => ringStroke(size());
  const c = () => size() / 2;
  // The stroke is centred on the circle: inset by half of it so it fits.
  const r = () => (size() - stroke()) / 2;
  const fraction = () => (props.fraction === undefined ? undefined : clamp(props.fraction));
  // Done (without part of it still to do): a filled disc.
  const disc = () => props.tone === 'done' && (fraction() ?? 1) >= 1;
  const percent = () => {
    const f = fraction();
    return f === undefined ? undefined : Math.round(f * 100);
  };
  const title = () => {
    if (props.title !== undefined) return props.title;
    const state = toneLabel(props.tone);
    const done = percent();
    return done === undefined ? state : stateWithPercentDone(state, done);
  };
  return (
    <span
      class={`inline-flex flex-none ${STATUS_ICON_CLASS[STATUS_OF_TONE[props.tone]]} ${props.class ?? ''}`}
      style={{
        width: `${size()}px`,
        height: `${size()}px`,
        transition: RING_TRANSITION,
      }}
      title={title()}
      role="img"
      aria-label={title()}
      data-testid={props.testId ?? 'progress-dot'}
      data-tone={props.tone}
      data-fraction={fraction() === undefined ? undefined : String(fraction())}
    >
      <svg
        width={size()}
        height={size()}
        viewBox={`0 0 ${size()} ${size()}`}
        aria-hidden="true"
        class="block"
      >
        <Show
          when={fraction() !== undefined && !disc()}
          fallback={
            <>
              <circle
                cx={c()}
                cy={c()}
                r={disc() ? size() / 2 : r()}
                fill={disc() ? 'currentColor' : 'none'}
                stroke={disc() ? 'none' : 'currentColor'}
                stroke-width={stroke()}
                data-testid={disc() ? 'progress-dot-disc' : 'progress-dot-ring'}
              />
              {/* Cancelled: the ring struck through, corner to corner. */}
              <Show when={props.tone === 'cancelled'}>
                <line
                  x1={c() - r() * 0.7}
                  y1={c() + r() * 0.7}
                  x2={c() + r() * 0.7}
                  y2={c() - r() * 0.7}
                  stroke="currentColor"
                  stroke-width={stroke()}
                  stroke-linecap="round"
                  data-testid="progress-dot-slash"
                />
              </Show>
              {/* Paused: a pause mark inside the ring. */}
              <Show when={props.tone === 'paused'}>
                <path
                  d={`M ${c() - r() * 0.35} ${c() - r() * 0.45} V ${c() + r() * 0.45} M ${c() + r() * 0.35} ${c() - r() * 0.45} V ${c() + r() * 0.45}`}
                  stroke="currentColor"
                  stroke-width={Math.max(1, stroke() * 0.6)}
                  data-testid="progress-dot-pause"
                />
              </Show>
            </>
          }
        >
          {/* The track: the whole ring, the interactive boundary colour a
              step towards the text, so a pie with little or nothing done
              still reads on any card or row fill (>= 3:1, LSB-44). */}
          <circle
            cx={c()}
            cy={c()}
            r={r()}
            fill="none"
            stroke={PROGRESS_DOT_TRACK}
            stroke-width={stroke()}
            data-testid="progress-dot-track"
          />
          <Show when={fraction()! > 0}>
            {/* The part done, clockwise from twelve o'clock. */}
            <circle
              cx={c()}
              cy={c()}
              r={r()}
              fill="none"
              stroke="currentColor"
              stroke-width={stroke()}
              stroke-dasharray={ringDashArray(fraction()!, r())}
              stroke-linecap={fraction()! >= 1 ? 'butt' : 'round'}
              transform={`rotate(-90 ${c()} ${c()})`}
              style={{ transition: ARC_TRANSITION }}
              data-testid="progress-dot-wedge"
            />
          </Show>
        </Show>
        {/* A running ring pulses its centre, never the ring itself: the ring
            keeps its full colour (>= 3:1, WUI-HF-5) at every moment. */}
        <Show when={props.pulse}>
          <circle
            cx={c()}
            cy={c()}
            r={Math.max(1, r() - stroke() * 1.5)}
            fill="currentColor"
            class="animate-pulse"
            style={{
              'animation-duration': PULSE_DURATION,
            }}
            data-testid="progress-dot-pulse"
          />
        </Show>
      </svg>
    </span>
  );
}

export default ProgressDot;
