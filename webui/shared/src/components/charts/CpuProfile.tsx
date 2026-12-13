/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CpuProfile -- the fleet CPU profile as a line
 * (specs/Fleet-Balance/Fleet-Summary.md § Fleet CPU profile), drawn like the
 * strip's other two plots (the operator, 2026-11-24): the executors along x,
 * sorted by load, the most loaded at the left descending to the right, each
 * one's CPU demand over the ideal as y; one uninterrupted line
 * through them, a faint area under it, and the ideal as a thin horizontal
 * reference line at two thirds of the height (the tok/s target's style), or
 * against the caller's `top`, uncapped (the dialog). A
 * healthy fleet is a straight line on the ideal; one executor is a flat line
 * at its load. The part of the area above the ideal is shaded from the
 * warning to the error colour. Offline executors are the right end of the
 * box, where the line breaks and a dotted baseline marks them, in proportion to
 * their number. With more executors than pixels, a point is a pixel column's
 * mean, with an error dot when any machine in it is overloaded.
 *
 * With `executors === null` (the server does not report CPU) it draws the
 * reference line alone over the online share and, given the executor counts,
 * the offline end: the designed unavailable state.
 *
 * Interactive (the dialog): hover or the left and right arrows show a point's
 * machines and numbers; a visually hidden table lists every executor.
 */

import {
  For,
  Show,
  createMemo,
  createSignal,
  createUniqueId,
  onCleanup,
  onMount,
  type JSX,
} from 'solid-js';

import {
  CPU_TARGET,
  MAX_LENGTH,
  cpuDemand,
  profileLine,
  type CpuDemand,
  type ExecutorCpu,
  type ProfileLine,
} from '../../lib/fleet-summary/cpu-profile.js';
import { format, t, tn } from '../../l10n';

export interface CpuProfileProps {
  executors: readonly ExecutorCpu[] | null;
  /**
   * Without CPU samples (`executors === null`): the online and total
   * executor counts from the executor summary, so the offline end still shows.
   */
  counts?: { online: number; total: number } | null;
  target?: number;
  /**
   * The scale's top load (1 = all cores busy); default 1.5 ideals, higher
   * points capped. The dialog passes its highest machine's load rounded up
   * (the Fleet CPU area's scale), so 111 % and 172 % never draw alike.
   */
  top?: number;
  /** The accessible name: what it shows and the fleet's numbers. */
  label: string;
  /** Size classes (height and width), or `absolute inset-0` to fill a slot. */
  class?: string;
  /** Hover and keyboard readout, and the hidden table (the dialog). */
  interactive?: boolean;
  testId?: string;
}

type CpuDemandSource = CpuDemand['source'];

const pct = (v: number) => `${Math.round(v * 100)}%`;
const TABLE_ROWS = 50;
const fmt = (n: number) => (Number.isInteger(n) ? String(n) : n.toFixed(1));

/** A machine's state "overloaded", in a CPU chart's readout and table (CpuProfile, CpuBars). */
export const overloadedLabel = () => format(t({ ctx: 'machine state' })`overloaded`);
/** The "State" column of a CPU chart's hidden table (CpuProfile, CpuBars). */
export const stateHeaderLabel = () => format(t({ ctx: 'column header' })`State`);

/**
 * The pressure part of a readout row: `+12% waiting` for PSI, else the
 * pressure's source (`load`, `steal`), which the English shows as its key.
 */
function pressureLabel(pressure: string, source: CpuDemandSource): string {
  switch (source) {
    case 'psi':
      return format(
        t({
          comment: 'pressure: a percentage of CPU demand the cores could not serve (PSI)',
        })`+${pressure} waiting`,
      );
    case 'load':
      return format(
        t({
          comment: 'pressure: a percentage of CPU demand above the cores, from the load average',
        })`+${pressure} load`,
      );
    case 'steal':
      return format(
        t({
          comment: 'pressure: a percentage of CPU time the hypervisor stole',
        })`+${pressure} steal`,
      );
    case 'none':
      return format(
        t({
          comment: 'pressure: a percentage of CPU demand with no known source',
        })`+${pressure} none`,
      );
  }
}

export function CpuProfile(props: CpuProfileProps): JSX.Element {
  let host: HTMLDivElement | undefined;
  const gradientId = `cpu-excess-${createUniqueId()}`;
  const clipId = `cpu-above-${createUniqueId()}`;
  const [box, setBox] = createSignal({ w: 64, h: 10 });
  const [cursor, setCursor] = createSignal<number | null>(null);
  onMount(() => {
    if (!host) return;
    const measure = () => {
      if (host && host.clientWidth > 0 && host.clientHeight > 0)
        setBox({ w: host.clientWidth, h: host.clientHeight });
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    onCleanup(() => observer.disconnect());
  });
  const target = () => props.target ?? CPU_TARGET;
  const line = createMemo<ProfileLine>(() => {
    if (props.executors) return profileLine(props.executors, box().w, target());
    // No samples: placeholder machines from the counts, for the offline end alone.
    const c = props.counts;
    const placeholders = Array.from({ length: c && c.total > 0 ? c.total : 0 }, (_, i) => ({
      executor: `#${i}`,
      cores: 1,
      cpu_util: 0,
      load1: null,
      psi_cpu_some: null,
      steal: null,
      online: i < (c?.online ?? 0),
    }));
    return { ...profileLine(placeholders, box().w, target()), points: [] };
  });
  // 1.5 px of inset top and bottom so the stroke is not clipped.
  const inner = () => Math.max(1, box().h - 3);
  // The top in ideal lengths (a point's `length` is its load over the ideal).
  const topLength = () => (props.top !== undefined ? props.top / target() : MAX_LENGTH);
  const yOf = (v: number) =>
    1.5 + inner() - (Math.min(Math.max(v, 0), topLength()) / topLength()) * inner();
  const idealY = () => yOf(1);
  /** The line: flat from the online share's left edge to the first point, through every point, flat to its right edge. */
  const path = createMemo(() => {
    const l = line();
    const pts = l.points;
    if (pts.length === 0) return '';
    const seq: Array<[number, number]> = [
      [l.x0, yOf(pts[0]!.length)],
      ...pts.map(p => [p.x, yOf(p.length)] as [number, number]),
      [l.x1, yOf(pts[pts.length - 1]!.length)],
    ];
    return seq.map(([x, y], i) => `${i === 0 ? 'M' : 'L'}${x.toFixed(1)},${y.toFixed(1)}`).join('');
  });
  const area = () => {
    const l = line();
    const d = path();
    if (!d) return '';
    const base = (1.5 + inner()).toFixed(1);
    return `${d}L${l.x1.toFixed(1)},${base}L${l.x0.toFixed(1)},${base}Z`;
  };
  const demands = createMemo(() =>
    (props.executors ?? [])
      .filter(e => e.online)
      .map(e => ({ e, d: cpuDemand(e, target()) }))
      .sort((a, b) => b.d.length - a.d.length),
  );

  const onPointer = (event: PointerEvent) => {
    const rect = (event.currentTarget as SVGElement).getBoundingClientRect();
    const x = event.clientX - rect.left;
    const pts = line().points;
    if (pts.length === 0) return setCursor(null);
    let best = 0;
    pts.forEach((p, i) => {
      if (Math.abs(p.x - x) < Math.abs(pts[best]!.x - x)) best = i;
    });
    setCursor(best);
  };
  const onKey = (event: KeyboardEvent) => {
    const n = line().points.length;
    if (n === 0) return;
    const at = cursor();
    let next: number | null = at;
    if (event.key === 'ArrowLeft') next = Math.max(0, (at ?? n) - 1);
    else if (event.key === 'ArrowRight') next = Math.min(n - 1, (at ?? -1) + 1);
    else if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = n - 1;
    else if (event.key === 'Escape' && at !== null) next = null;
    else return;
    event.preventDefault();
    event.stopPropagation();
    setCursor(next);
  };
  const readout = () => {
    const i = cursor();
    if (i === null) return null;
    const point = line().points[i];
    if (!point) return null;
    const detail = point.executors
      .map(name => demands().find(r => r.e.executor === name))
      .filter((r): r is NonNullable<typeof r> => r !== undefined);
    return { point, detail };
  };

  return (
    <div
      ref={host}
      // Positioned by the caller when it passes `absolute`, else the readout's anchor.
      class={`${/\babsolute\b/.test(props.class ?? '') ? '' : 'relative '}${props.class ?? ''}`}
      data-testid={props.testId}
      data-state={props.executors === null ? 'unavailable' : 'ready'}
      data-points={line().points.length}
    >
      <svg
        role="img"
        aria-label={props.label}
        width={box().w}
        height={box().h}
        viewBox={`0 0 ${box().w} ${box().h}`}
        class="block overflow-visible focus-ring"
        {...(props.interactive
          ? {
              tabindex: '0',
              onPointerMove: onPointer,
              onPointerLeave: () => setCursor(null),
              onKeyDown: onKey,
              onBlur: () => setCursor(null),
            }
          : {})}
      >
        <title>{props.label}</title>
        <defs>
          <linearGradient
            id={gradientId}
            gradientUnits="userSpaceOnUse"
            x1="0"
            x2="0"
            y1={idealY()}
            y2="1.5"
          >
            <stop offset="0" stop-color="var(--status-warning)" />
            <stop offset="1" stop-color="var(--status-error)" />
          </linearGradient>
          <clipPath id={clipId}>
            <rect x="0" y="0" width={box().w} height={idealY()} />
          </clipPath>
        </defs>
        {/* The area under the line, and its part above the ideal: the excess. */}
        <Show when={area()}>
          <path d={area()} class="fill-brand-primary" fill-opacity="0.14" />
          <path
            d={area()}
            fill={`url(#${gradientId})`}
            clip-path={`url(#${clipId})`}
            data-excess=""
          />
        </Show>
        {/* The ideal: the tok/s target's thin solid line, across the online share. */}
        <line
          x1={line().x0}
          x2={line().x1}
          y1={idealY()}
          y2={idealY()}
          stroke="var(--text-secondary)"
          stroke-opacity="0.75"
          stroke-width="1"
          data-ideal=""
        />
        <Show when={path()}>
          <path
            d={path()}
            fill="none"
            stroke="var(--brand-primary)"
            stroke-width="1.5"
            stroke-linejoin="round"
            stroke-linecap="round"
            data-line=""
          />
        </Show>
        {/* Offline executors: the line breaks; a dotted baseline marks them. */}
        <For each={line().offline}>
          {o => (
            <line
              x1={o.x0 + 1}
              x2={o.x1 - 1}
              y1={1.5 + inner()}
              y2={1.5 + inner()}
              stroke="var(--text-secondary)"
              stroke-width="1.5"
              stroke-dasharray="1 2"
              stroke-linecap="round"
              data-offline={o.count}
            />
          )}
        </For>
        {/* A point that stands for several machines and holds an overloaded one. */}
        <For each={line().points.filter(p => p.overloaded && p.executors.length > 1)}>
          {p => (
            <circle
              cx={p.x}
              cy={yOf(p.length)}
              r="1.75"
              class="fill-status-error"
              data-overload-dot=""
            />
          )}
        </For>
        <Show when={cursor() !== null && line().points[cursor()!]}>
          {p => (
            <circle
              cx={p().x}
              cy={yOf(p().length)}
              r="3"
              fill="var(--brand-primary)"
              stroke="var(--surface-popup)"
              stroke-width="1.5"
            />
          )}
        </Show>
      </svg>
      <Show when={props.interactive && readout()}>
        {r => (
          <div
            role="status"
            class="pointer-events-none absolute bottom-full z-10 mb-1 min-w-36 rounded-md border border-bdr-popup bg-surface-popup px-2 py-1 text-[11px] shadow-md"
            style={
              r().point.x > box().w / 2
                ? { right: `${box().w - r().point.x}px` }
                : { left: `${r().point.x}px` }
            }
            data-testid={props.testId ? `${props.testId}-readout` : undefined}
          >
            <Show when={r().detail.length > 1}>
              <div class="text-secondary">
                {(() => {
                  const count = r().detail.length;
                  const mean = fmt(Math.round(r().point.length * target() * 100));
                  return format(
                    tn(
                      '{$count} machine, mean {$mean}% of capacity',
                      '{$count} machines, mean {$mean}% of capacity',
                      { count, mean },
                      {
                        comment:
                          'count: machines under the pointer; mean: their mean load, a number',
                      },
                    ),
                  );
                })()}
              </div>
            </Show>
            <For each={r().detail.slice(0, 3)}>
              {row => (
                <div class="flex items-baseline justify-between gap-3">
                  <span class="font-semibold tabular-nums text-heading">
                    {pct(row.d.util)}
                    <Show when={row.d.pressure > 0}>
                      <span class="font-normal text-secondary">
                        {' '}
                        {pressureLabel(pct(row.d.pressure), row.d.source)}
                      </span>
                    </Show>
                  </span>
                  <span class="font-mono text-secondary">
                    <span dir="ltr">{row.e.executor}</span>
                    {row.d.overloaded ? ` · ${overloadedLabel()}` : ''}
                  </span>
                </div>
              )}
            </For>
            <Show when={r().detail.length > 3}>
              <div class="text-muted">
                {(() => {
                  const more = String(r().detail.length - 3);
                  return format(
                    t({
                      comment: 'more: how many further machines the readout does not list',
                    })`and ${more} more`,
                  );
                })()}
              </div>
            </Show>
          </div>
        )}
      </Show>
      <Show when={props.interactive}>
        <table class="sr-only">
          <caption>{props.label}</caption>
          <thead>
            <tr>
              <th scope="col">{format(t`Executor`)}</th>
              <th scope="col">{format(t`CPU used`)}</th>
              <th scope="col">{format(t`Waiting for CPU`)}</th>
              <th scope="col">{stateHeaderLabel()}</th>
            </tr>
          </thead>
          <tbody>
            <For each={demands().slice(0, TABLE_ROWS)}>
              {row => (
                <tr>
                  <th scope="row" dir="ltr">
                    {row.e.executor}
                  </th>
                  <td>{pct(row.d.util)}</td>
                  <td>{pct(row.d.pressure)}</td>
                  <td>
                    {row.d.overloaded
                      ? overloadedLabel()
                      : row.d.underused
                        ? format(t({ ctx: 'machine state' })`under-used`)
                        : format(t({ ctx: 'machine state' })`healthy`)}
                  </td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </Show>
    </div>
  );
}
