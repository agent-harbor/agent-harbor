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
  | 'starting';

/**
 * The status tone each dot tone draws in; the SVG draws in `currentColor`. A
 * done ring is grey like a planned one (the operator, 2026-11-18), not green.
 */
const STATUS_OF_TONE: Record<ProgressDotTone, StatusTone> = {
  running: 'active',
  waiting: 'waiting',
  paused: 'paused',
  stuck: 'warning',
  failed: 'error',
  idle: 'neutral',
  done: 'neutral',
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
  skipped: 'idle',
  neutral: 'idle',
};

const TONE_LABEL: Record<ProgressDotTone, string> = {
  running: 'Running',
  waiting: 'Waiting',
  paused: 'Paused',
  stuck: 'Stuck',
  failed: 'Failed',
  idle: 'Planned',
  done: 'Done',
  starting: 'Starting',
};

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
 * the colour eases over this many milliseconds, and a pulse's cycle lasts
 * {@link PROGRESS_DOT_PULSE_CYCLES} of them.
 */
export const PROGRESS_DOT_ANIMATION_MS = 700;

/** How many {@link PROGRESS_DOT_ANIMATION_MS} a pulse's cycle lasts (4 × 700 = 2.8 s; Tailwind's is 2 s). */
export const PROGRESS_DOT_PULSE_CYCLES = 4;

const ARC_TRANSITION = `stroke-dasharray ${PROGRESS_DOT_ANIMATION_MS}ms ease-in-out, color ${PROGRESS_DOT_ANIMATION_MS}ms ease-in-out`;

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
  const percent = () => {
    const f = fraction();
    return f === undefined ? undefined : Math.round(f * 100);
  };
  const title = () =>
    props.title ??
    (percent() === undefined
      ? TONE_LABEL[props.tone]
      : `${TONE_LABEL[props.tone]} · ${percent()}% done`);
  return (
    <span
      class={`inline-flex flex-none ${STATUS_ICON_CLASS[STATUS_OF_TONE[props.tone]]} ${props.class ?? ''}`}
      style={{
        width: `${size()}px`,
        height: `${size()}px`,
        transition: `color ${PROGRESS_DOT_ANIMATION_MS}ms ease-in-out`,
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
          when={fraction() !== undefined}
          fallback={
            <circle
              cx={c()}
              cy={c()}
              r={r()}
              fill="none"
              stroke="currentColor"
              stroke-width={stroke()}
              data-testid="progress-dot-ring"
            />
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
              'animation-duration': `${PROGRESS_DOT_ANIMATION_MS * PROGRESS_DOT_PULSE_CYCLES}ms`,
            }}
            data-testid="progress-dot-pulse"
          />
        </Show>
      </svg>
    </span>
  );
}

export default ProgressDot;
