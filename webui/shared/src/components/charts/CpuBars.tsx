/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CpuBars -- the fleet's CPU now, one bar per machine
 * (specs/Fleet-Balance/Fleet-Summary.md § The dialog → Indicators, the CPU
 * indicator's second view; the operator, 2026-11-25: "It could be the sorted
 * bars which on mouse over show the executor hostname"). The machines are
 * sorted by load, the most loaded at the left (the profile's order, § Fleet
 * CPU profile); each bar is the machine's load (busy share plus the demand
 * its cores could not serve), the ideal a 1 px rule across them, and what
 * rises above the ideal is drawn amber to red. Offline machines take the
 * right end as a dotted baseline, in proportion to their number. With more
 * machines than pixels a bar stands for a pixel column's machines, at their
 * mean, red when any of them is overloaded.
 *
 * Hover, or focus and the left and right arrows (Home, End), pick a bar; a
 * readout names its machine(s), load, pressure and cores, and the same words
 * are the chart's accessible description. A visually hidden table lists the
 * machines.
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

import { crispPosition } from '../../lib/charts/series-geometry.js';
import {
  CPU_TARGET,
  cpuDemand,
  profileLine,
  type ExecutorCpu,
} from '../../lib/fleet-summary/cpu-profile.js';
import { format, t, tn } from '../../l10n';
import { overloadedLabel, stateHeaderLabel } from './CpuProfile.jsx';

export interface CpuBarsProps {
  executors: readonly ExecutorCpu[];
  /** The ideal load (`fleet.pulse.cpu-target`). */
  target?: number;
  /** The scale's top load (default 1.5 ideals; loads above it are capped). */
  top?: number;
  /** The plot's height in px. */
  height?: number;
  label: string;
  testId?: string;
}

const pct = (v: number) => `${Math.round(v * 100)}%`;
const TABLE_ROWS = 50;

/**
 * The readout of a bar's machines: one by name, several as a range with their
 * mean. Each shape is one whole message, so a translation can reorder it.
 */
function describe(rows: readonly ExecutorCpu[], target: number): string {
  if (rows.length === 0) return '';
  const demands = rows.map(r => cpuDemand(r, target));
  const mean = (f: (d: (typeof demands)[number]) => number) =>
    demands.reduce((a, d) => a + f(d), 0) / demands.length;
  const overloaded = demands.filter(d => d.overloaded).length;
  const over = String(overloaded);
  const load = pct(mean(d => d.demand));
  const busy = pct(mean(d => d.util));
  const pressure = pct(mean(d => d.pressure));
  if (rows.length === 1) {
    const machine = rows[0]!.executor;
    const count = rows[0]!.cores;
    return overloaded
      ? format(
          tn(
            '{$machine}: load {$load}, busy {$busy}, pressure {$pressure}, {$count} cores, overloaded',
            '{$machine}: load {$load}, busy {$busy}, pressure {$pressure}, {$count} cores, overloaded',
            { count, machine, load, busy, pressure },
            {
              comment:
                'machine: a host name; load, busy, pressure: percentages; count: its CPU cores',
            },
          ),
        )
      : format(
          tn(
            '{$machine}: load {$load}, busy {$busy}, pressure {$pressure}, {$count} cores',
            '{$machine}: load {$load}, busy {$busy}, pressure {$pressure}, {$count} cores',
            { count, machine, load, busy, pressure },
            {
              comment:
                'machine: a host name; load, busy, pressure: percentages; count: its CPU cores',
            },
          ),
        );
  }
  const first = rows[0]!.executor;
  const last = rows[rows.length - 1]!.executor;
  const count = rows.length;
  // Strings, not numbers: MessageFormat 2 would group a number's digits.
  const cores = String(rows.reduce((a, r) => a + r.cores, 0));
  return overloaded
    ? format(
        tn(
          '{$first} to {$last} ({$count} machines): load {$load}, busy {$busy}, pressure {$pressure}, {$cores} cores in all, {$over} overloaded',
          '{$first} to {$last} ({$count} machines): load {$load}, busy {$busy}, pressure {$pressure}, {$cores} cores in all, {$over} overloaded',
          { count, first, last, load, busy, pressure, cores, over },
          {
            comment:
              'first, last: host names bounding a range of machines; count: the machines in it; load, busy, pressure: their mean percentages; cores: their CPU cores in all; over: how many are overloaded',
          },
        ),
      )
    : format(
        tn(
          '{$first} to {$last} ({$count} machines): load {$load}, busy {$busy}, pressure {$pressure}, {$cores} cores in all',
          '{$first} to {$last} ({$count} machines): load {$load}, busy {$busy}, pressure {$pressure}, {$cores} cores in all',
          { count, first, last, load, busy, pressure, cores },
          {
            comment:
              'first, last: host names bounding a range of machines; count: the machines in it; load, busy, pressure: their mean percentages; cores: their CPU cores in all',
          },
        ),
      );
}

export function CpuBars(props: CpuBarsProps): JSX.Element {
  const uid = createUniqueId();
  let host: HTMLDivElement | undefined;
  const [box, setBox] = createSignal({ w: 480, top: 0 });
  const [cursor, setCursor] = createSignal<number | null>(null);
  onMount(() => {
    if (!host) return;
    const measure = () => {
      const r = host?.getBoundingClientRect();
      if (r && r.width > 0) setBox({ w: Math.floor(r.width), top: r.top - Math.floor(r.top) });
    };
    measure();
    if (typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(measure);
    observer.observe(host);
    onCleanup(() => observer.disconnect());
  });
  const target = () => props.target ?? CPU_TARGET;
  const h = () => props.height ?? 96;
  const top = () => props.top ?? target() * 1.5;
  const line = createMemo(() => profileLine(props.executors, box().w, target()));
  const byName = createMemo(() => new Map(props.executors.map(e => [e.executor, e])));
  /** Each bar: its left and right edge, its machines and their mean load. */
  const bars = createMemo(() => {
    const l = line();
    const pts = l.points;
    return pts.map((p, i) => {
      const left = i === 0 ? l.x0 : (pts[i - 1]!.x + p.x) / 2;
      const right = i === pts.length - 1 ? l.x1 : (p.x + pts[i + 1]!.x) / 2;
      const gap = right - left >= 4 ? 1 : 0;
      return {
        x: left + gap / 2,
        w: Math.max(0.6, right - left - gap),
        load: p.length * target(),
        overloaded: p.overloaded,
        rows: p.executors.map(n => byName().get(n)!).filter(Boolean),
      };
    });
  });
  const y = (load: number) => h() - (Math.min(load, top()) / top()) * h();
  const idealY = () => crispPosition(box().top + y(target())) - box().top;
  const readout = createMemo(() => {
    const i = cursor();
    const b = i === null ? null : bars()[i];
    return b ? describe(b.rows, target()) : null;
  });
  const onPointer = (e: PointerEvent) => {
    const rect = (e.currentTarget as Element).getBoundingClientRect();
    const x = e.clientX - rect.left;
    const i = bars().findIndex(b => x >= b.x - 0.5 && x < b.x + b.w + 1);
    setCursor(i >= 0 ? i : null);
  };
  const onKey = (e: KeyboardEvent) => {
    const n = bars().length;
    if (n === 0) return;
    const c = cursor();
    const next =
      e.key === 'ArrowRight'
        ? c === null
          ? 0
          : Math.min(n - 1, c + 1)
        : e.key === 'ArrowLeft'
          ? c === null
            ? n - 1
            : Math.max(0, c - 1)
          : e.key === 'Home'
            ? 0
            : e.key === 'End'
              ? n - 1
              : e.key === 'Escape'
                ? null
                : undefined;
    if (next === undefined) return;
    e.preventDefault();
    setCursor(next);
  };
  const clipAbove = `cpu-bars-above-${uid}`;
  const hot = `cpu-bars-hot-${uid}`;
  const sortedRows = createMemo(() =>
    [...props.executors]
      .map(e => ({ e, d: cpuDemand(e, target()) }))
      .sort((a, b) => Number(b.e.online) - Number(a.e.online) || b.d.demand - a.d.demand)
      .slice(0, TABLE_ROWS),
  );
  return (
    <div ref={host} class="relative" data-testid={props.testId}>
      <svg
        role="img"
        tabindex="0"
        aria-label={props.label}
        aria-description={
          readout() ?? format(t`Use the left and right arrow keys to read each machine.`)
        }
        width={box().w}
        height={h()}
        viewBox={`0 0 ${box().w} ${h()}`}
        class="block rounded-sm focus-ring"
        onPointerMove={onPointer}
        onPointerLeave={() => setCursor(null)}
        onKeyDown={onKey}
        onBlur={() => setCursor(null)}
        data-bars={bars().length}
      >
        <defs>
          <clipPath id={clipAbove} clipPathUnits="userSpaceOnUse">
            <rect x="0" y="0" width={box().w} height={y(target())} />
          </clipPath>
          <linearGradient
            id={hot}
            gradientUnits="userSpaceOnUse"
            x1="0"
            x2="0"
            y1={y(target())}
            y2="0"
          >
            <stop offset="0" stop-color="var(--status-warning)" />
            <stop offset="1" stop-color="var(--status-error)" />
          </linearGradient>
        </defs>
        <For each={bars()}>
          {(b, i) => (
            <g
              data-bar={b.rows.map(r => r.executor).join(' ')}
              data-overloaded={b.overloaded ? '' : undefined}
            >
              <rect
                x={b.x}
                y={y(b.load)}
                width={b.w}
                height={h() - y(b.load)}
                class={cursor() === i() ? 'fill-brand-primary' : 'fill-brand-primary/70'}
              />
              <rect
                x={b.x}
                y={y(b.load)}
                width={b.w}
                height={h() - y(b.load)}
                fill={`url(#${hot})`}
                clip-path={`url(#${clipAbove})`}
              />
            </g>
          )}
        </For>
        <For each={line().offline}>
          {o => (
            <line
              x1={o.x0}
              x2={o.x1}
              y1={h() - 1.5}
              y2={h() - 1.5}
              stroke="var(--text-secondary)"
              stroke-width="1.5"
              stroke-dasharray="1.5 2"
              data-offline={o.count}
            />
          )}
        </For>
        <line
          x1="0"
          x2={box().w}
          y1={idealY()}
          y2={idealY()}
          stroke="var(--text-secondary)"
          stroke-opacity="0.8"
          stroke-width="1"
          data-ideal=""
        />
      </svg>
      <Show when={readout()}>
        {text => (
          <div
            class="pointer-events-none absolute bottom-full start-0 z-10 mb-1 max-w-full rounded-md border border-bdr-popup bg-surface-popup px-2 py-1 text-[11px] text-primary shadow-md"
            data-testid={props.testId ? `${props.testId}-readout` : undefined}
          >
            {text()}
          </div>
        )}
      </Show>
      <table class="sr-only">
        <caption>{format(t`Each machine's CPU now, the most loaded first`)}</caption>
        <thead>
          <tr>
            <th>{format(t({ ctx: 'column header' })`Machine`)}</th>
            <th>{format(t({ ctx: 'column header' })`Load`)}</th>
            <th>{format(t({ ctx: 'column header' })`Pressure`)}</th>
            <th>{format(t({ ctx: 'column header' })`Cores`)}</th>
            <th>{stateHeaderLabel()}</th>
          </tr>
        </thead>
        <tbody>
          <For each={sortedRows()}>
            {r => (
              <tr>
                <td dir="ltr">{r.e.executor}</td>
                <td>{pct(r.d.demand)}</td>
                <td>{pct(r.d.pressure)}</td>
                <td>{r.e.cores}</td>
                <td>
                  {!r.e.online
                    ? format(t({ ctx: 'machine state' })`offline`)
                    : r.d.overloaded
                      ? overloadedLabel()
                      : format(t({ ctx: 'machine state' })`online`)}
                </td>
              </tr>
            )}
          </For>
        </tbody>
      </table>
    </div>
  );
}
