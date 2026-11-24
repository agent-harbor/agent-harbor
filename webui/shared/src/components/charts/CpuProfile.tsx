/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CpuProfile -- the fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md
 * § Fleet CPU profile): one bar per executor, sorted by demand (most loaded
 * at the left), on a scale where the ideal utilization is a dashed outline.
 * A healthy fleet fills the outline as a rectangle; under-used machines leave
 * it incomplete at the right; demand past the ideal rises above the outline
 * as excess shaded with a gradient from the warning to the error colour. A
 * column that averages several machines and holds an overloaded one carries
 * an error tick on top, so averaging never hides an overload.
 *
 * With `executors === null` (the server does not report CPU) it draws the
 * dashed outline alone: the designed unavailable state.
 *
 * Interactive (the dialog): hover or the arrow keys show the column's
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
  MAX_HEIGHT,
  cpuDemand,
  profileLayout,
  type ExecutorCpu,
} from '../../lib/fleet-summary/cpu-profile.js';

export interface CpuProfileProps {
  executors: readonly ExecutorCpu[] | null;
  /**
   * Without CPU samples (`executors === null`): the online and total
   * executor counts from the executor summary, so the offline share still
   * shows beside the dashed ideal.
   */
  counts?: { online: number; total: number } | null;
  target?: number;
  /** The accessible name: what it shows and the fleet's numbers. */
  label: string;
  /** Size classes (height and width). */
  class?: string;
  /** Hover and keyboard readout, and the hidden table (the dialog). */
  interactive?: boolean;
  testId?: string;
}

const pct = (v: number) => `${Math.round(v * 100)}%`;
const TABLE_ROWS = 50;

export function CpuProfile(props: CpuProfileProps): JSX.Element {
  let host: HTMLDivElement | undefined;
  const gradientId = `cpu-excess-${createUniqueId()}`;
  const [box, setBox] = createSignal({ w: 64, h: 11 });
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
  const layout = createMemo(() => {
    if (props.executors) return profileLayout(props.executors, box().w, target());
    // No samples: placeholder machines from the counts, for the offline share alone.
    const c = props.counts;
    if (!c || c.total <= 0) return { bars: [], offline: null };
    const placeholders = Array.from({ length: c.total }, (_, i) => ({
      executor: `#${i}`,
      cores: 1,
      cpu_util: 0,
      load1: null,
      psi_cpu_some: null,
      steal: null,
      online: i < c.online,
    }));
    return { bars: [], offline: profileLayout(placeholders, box().w, target()).offline };
  });
  const bars = () => layout().bars;
  const offline = () => layout().offline;
  const hatchId = `cpu-offline-${createUniqueId()}`;
  /** Pixels per ideal height: the box holds MAX_HEIGHT ideals. */
  const unit = () => box().h / MAX_HEIGHT;
  const idealY = () => box().h - unit();
  const rows = createMemo(() =>
    (props.executors ?? [])
      .filter(e => e.online)
      .map(e => ({ e, d: cpuDemand(e, target()) }))
      .sort((a, b) => b.d.height - a.d.height),
  );
  /** The ideal spans the online share: the whole box less the offline slots. */
  const width = () => {
    const off = offline();
    if (off) return off.x;
    const b = bars();
    const last = b[b.length - 1];
    return last ? last.x + last.w : box().w;
  };

  const onPointer = (event: PointerEvent) => {
    const rect = (event.currentTarget as SVGElement).getBoundingClientRect();
    const x = event.clientX - rect.left;
    const i = bars().findIndex(b => x >= b.x && x < b.x + Math.max(b.w, 1) + 1);
    setCursor(i < 0 ? null : i);
  };
  const onKey = (event: KeyboardEvent) => {
    const n = bars().length;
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
    const bar = bars()[i];
    if (!bar) return null;
    const detail = bar.executors
      .map(name => rows().find(r => r.e.executor === name)!)
      .filter(Boolean);
    return { bar, detail };
  };

  return (
    <div
      ref={host}
      // Positioned by the caller when it passes `absolute`, else the readout's anchor.
      class={`${/\babsolute\b/.test(props.class ?? '') ? '' : 'relative '}${props.class ?? ''}`}
      data-testid={props.testId}
      data-state={props.executors === null ? 'unavailable' : 'ready'}
      data-bars={bars().length}
    >
      <svg
        role="img"
        aria-label={props.label}
        width={box().w}
        height={box().h}
        viewBox={`0 0 ${box().w} ${box().h}`}
        class="block overflow-visible focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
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
            y2={0}
          >
            <stop offset="0" stop-color="var(--status-warning)" />
            <stop offset="1" stop-color="var(--status-error)" />
          </linearGradient>
          <pattern
            id={hatchId}
            width="3"
            height="3"
            patternUnits="userSpaceOnUse"
            patternTransform="rotate(45)"
          >
            <line x1="0" y1="0" x2="0" y2="3" stroke="var(--text-muted)" stroke-width="1" />
          </pattern>
        </defs>
        {/* Offline machines: empty, hatched slots at the right, distinct from idle. */}
        <Show when={offline()}>
          {off => (
            <g data-offline={off().count}>
              <For
                each={
                  off().slot !== null
                    ? Array.from({ length: off().count }, (_, k) => ({
                        x: off().x + k * off().slot!,
                        w: off().slot! - (off().slot! >= 3 ? 1 : 0),
                      }))
                    : [{ x: off().x, w: off().w }]
                }
              >
                {slot => (
                  <rect
                    x={slot.x + 0.5}
                    y={idealY() + 0.5}
                    width={Math.max(1, slot.w - 1)}
                    height={Math.max(0, unit() - 1)}
                    fill={`url(#${hatchId})`}
                    fill-opacity="0.5"
                    stroke="var(--text-muted)"
                    stroke-width="1"
                    data-offline-slot=""
                  />
                )}
              </For>
            </g>
          )}
        </Show>
        {/* The ideal: a healthy fleet fills it as a rectangle. */}
        <rect
          x="0.5"
          y={idealY() + 0.5}
          width={Math.max(0, width() - 1)}
          height={Math.max(0, unit() - 1)}
          fill="none"
          stroke="var(--text-muted)"
          stroke-width="1"
          stroke-dasharray="2 2"
          data-ideal=""
        />
        <For each={bars()}>
          {(bar, i) => {
            const base = () => Math.min(bar.height, 1) * unit();
            const excess = () => Math.max(0, Math.min(bar.height, MAX_HEIGHT) - 1) * unit();
            return (
              <g
                data-bar=""
                data-overloaded={bar.overloaded ? '' : undefined}
                opacity={cursor() !== null && cursor() !== i() ? 0.55 : 1}
              >
                <rect
                  x={bar.x}
                  y={box().h - base()}
                  width={bar.w}
                  height={base()}
                  class="fill-brand-primary"
                />
                <Show when={excess() > 0}>
                  <rect
                    x={bar.x}
                    y={idealY() - excess()}
                    width={bar.w}
                    height={excess()}
                    fill={`url(#${gradientId})`}
                    data-excess=""
                  />
                </Show>
                <Show when={bar.overloaded && excess() < unit() * 0.25}>
                  <rect
                    x={bar.x}
                    y={idealY() - Math.max(1.5, excess())}
                    width={bar.w}
                    height="1.5"
                    class="fill-status-error"
                    data-overload-tick=""
                  />
                </Show>
              </g>
            );
          }}
        </For>
      </svg>
      <Show when={props.interactive && readout()}>
        {r => (
          <div
            role="status"
            class="pointer-events-none absolute bottom-full z-10 mb-1 min-w-36 rounded-md border border-bdr-popup bg-surface-popup px-2 py-1 text-[11px] shadow-md"
            style={
              r().bar.x > box().w / 2
                ? { right: `${box().w - r().bar.x}px` }
                : { left: `${r().bar.x}px` }
            }
            data-testid={props.testId ? `${props.testId}-readout` : undefined}
          >
            <Show when={r().detail.length > 1}>
              <div class="text-secondary">
                {r().detail.length} machines, mean {pct(r().bar.height * target())} of capacity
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
                        +{pct(row.d.pressure)} {row.d.source === 'psi' ? 'waiting' : row.d.source}
                      </span>
                    </Show>
                  </span>
                  <span class="font-mono text-secondary">
                    {row.e.executor}
                    {row.d.overloaded ? ' · overloaded' : ''}
                  </span>
                </div>
              )}
            </For>
            <Show when={r().detail.length > 3}>
              <div class="text-muted">and {r().detail.length - 3} more</div>
            </Show>
          </div>
        )}
      </Show>
      <Show when={props.interactive}>
        <table class="sr-only">
          <caption>{props.label}</caption>
          <thead>
            <tr>
              <th scope="col">Executor</th>
              <th scope="col">CPU used</th>
              <th scope="col">Waiting for CPU</th>
              <th scope="col">State</th>
            </tr>
          </thead>
          <tbody>
            <For each={rows().slice(0, TABLE_ROWS)}>
              {row => (
                <tr>
                  <th scope="row">{row.e.executor}</th>
                  <td>{pct(row.d.util)}</td>
                  <td>{pct(row.d.pressure)}</td>
                  <td>
                    {row.d.overloaded ? 'overloaded' : row.d.underused ? 'under-used' : 'healthy'}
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
