/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A status dot that doubles as a progress indicator (operator, 2026-11-18:
 * "circular progress bar that also double as activity indicators … A subtle
 * difference in the main color can be used to render a pie chart indicator").
 *
 * The dot's colour is the state (green running, yellow waiting, red stalled or
 * failed, grey planned or done, brand while starting). With a `fraction`, the
 * part done is a pie wedge in the full colour, clockwise from twelve o'clock,
 * and the rest of the disc a fainter shade of the same colour; without one it
 * is a plain dot. Used by the home tree (initiatives, campaigns, sessions) and
 * the task page's session list, in place of progress bars and row fills.
 *
 * A pure view.
 */

import { Show, type JSX } from 'solid-js';

/** The state a dot shows, which picks its colour. */
export type ProgressDotTone = 'running' | 'waiting' | 'failed' | 'idle' | 'done' | 'starting';

/** The text colour of each tone; the SVG draws in `currentColor`. */
const TONE_CLASS: Record<ProgressDotTone, string> = {
  running: 'text-status-success',
  waiting: 'text-status-warning',
  failed: 'text-status-error',
  idle: 'text-status-neutral',
  done: 'text-status-neutral',
  starting: 'text-brand',
};

const TONE_LABEL: Record<ProgressDotTone, string> = {
  running: 'Running',
  waiting: 'Waiting',
  failed: 'Failed',
  idle: 'Planned',
  done: 'Done',
  starting: 'Starting',
};

export interface ProgressDotProps {
  tone: ProgressDotTone;
  /** The part done, 0 to 1; absent: a plain dot. */
  fraction?: number | undefined;
  /** The diameter in pixels; 10 by default. */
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
  switch (status) {
    case 'running':
    case 'resuming':
      return 'running';
    case 'provisioning':
    case 'starting':
      return 'starting';
    case 'paused':
    case 'pausing':
    case 'stopping':
    case 'waiting':
    case 'paused_by_budget':
      return 'waiting';
    case 'failed':
    case 'stalled':
      return 'failed';
    case 'completed':
    case 'finished':
      return 'done';
    default:
      return 'idle';
  }
}

const clamp = (value: number) => Math.min(1, Math.max(0, value));

/** The SVG path of a pie wedge of `fraction` of a circle of radius `r` centred on (r, r). */
export function pieWedgePath(fraction: number, r: number): string {
  const f = clamp(fraction);
  const angle = f * 2 * Math.PI;
  const x = r + r * Math.sin(angle);
  const y = r - r * Math.cos(angle);
  const largeArc = f > 0.5 ? 1 : 0;
  return `M ${r} ${r} L ${r} 0 A ${r} ${r} 0 ${largeArc} 1 ${x.toFixed(3)} ${y.toFixed(3)} Z`;
}

export function ProgressDot(props: ProgressDotProps): JSX.Element {
  const size = () => props.size ?? 10;
  const r = () => size() / 2;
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
      class={`inline-flex flex-none ${TONE_CLASS[props.tone]} ${props.pulse ? 'animate-pulse' : ''} ${props.class ?? ''}`}
      style={{ width: `${size()}px`, height: `${size()}px` }}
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
          fallback={<circle cx={r()} cy={r()} r={r()} fill="currentColor" />}
        >
          {/* The rest of the disc, a fainter shade of the state's colour. */}
          <circle cx={r()} cy={r()} r={r()} fill="currentColor" fill-opacity="0.5" />
          <Show
            when={fraction()! >= 1}
            fallback={
              <Show when={fraction()! > 0}>
                <path
                  d={pieWedgePath(fraction()!, r())}
                  fill="currentColor"
                  data-testid="progress-dot-wedge"
                />
              </Show>
            }
          >
            <circle
              cx={r()}
              cy={r()}
              r={r()}
              fill="currentColor"
              data-testid="progress-dot-wedge"
            />
          </Show>
        </Show>
      </svg>
    </span>
  );
}

export default ProgressDot;
