/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * CpuProfile -- the fleet CPU profile (specs/Fleet-Balance/Fleet-Summary.md
 * § Fleet CPU profile), horizontal (the operator, 2026-11-24): one row per
 * executor stacked top to bottom with no gaps, the most loaded at the top;
 * its length the demand over the ideal, against a dashed vertical ideal line.
 * A healthy fleet fills the box up to the ideal as a rectangle; under-used
 * machines leave short rows at the bottom; demand past the ideal runs on as a
 * tip shaded from the warning to the error colour. Offline executors are the
 * bottom rows, left empty (no track), in proportion to their number. A row
 * that averages several machines and holds an overloaded one carries an
 * error tick at its end, so averaging never hides an overload.
 *
 * With `executors === null` (the server does not report CPU) it draws the
 * dashed ideal over empty tracks, and, given the executor counts, the offline
 * share as empty rows: the designed unavailable state.
 *
 * Interactive (the dialog): hover or the arrow keys show a row's machines
 * and numbers; a visually hidden table lists every executor.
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
  profileRows,
  type ExecutorCpu,
  type ProfileRow,
} from '../../lib/fleet-summary/cpu-profile.js';

export interface CpuProfileProps {
  executors: readonly ExecutorCpu[] | null;
  /**
   * Without CPU samples (`executors === null`): the online and total
   * executor counts from the executor summary, so the offline share still
   * shows beside the ideal.
   */
  counts?: { online: number; total: number } | null;
  target?: number;
  /** The accessible name: what it shows and the fleet's numbers. */
  label: string;
  /** Size classes (height and width), or `absolute inset-0` to fill a slot. */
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
  const rows = createMemo<ProfileRow[]>(() => {
    if (props.executors) return profileRows(props.executors, box().h, target());
    // No samples: placeholder machines from the counts, for the offline share alone.
    const c = props.counts;
    if (!c || c.total <= 0) return [];
    const placeholders = Array.from({ length: c.total }, (_, i) => ({
      executor: `#${i}`,
      cores: 1,
      cpu_util: 0,
      load1: null,
      psi_cpu_some: null,
      steal: null,
      online: i < c.online,
    }));
    return profileRows(placeholders, box().h, target())
      .filter(r => r.offline)
      .map(r => ({ ...r }));
  });
  /** Pixels per ideal length: the box holds MAX_LENGTH ideals. */
  const unit = () => box().w / MAX_LENGTH;
  const idealX = () => unit();
  const onlineBottom = () => {
    const first = rows().find(r => r.offline);
    return first ? first.y : box().h;
  };
  const demands = createMemo(() =>
    (props.executors ?? [])
      .filter(e => e.online)
      .map(e => ({ e, d: cpuDemand(e, target()) }))
      .sort((a, b) => b.d.length - a.d.length),
  );

  const visible = () => rows().filter(r => !r.offline);
  const onPointer = (event: PointerEvent) => {
    const rect = (event.currentTarget as SVGElement).getBoundingClientRect();
    const y = event.clientY - rect.top;
    const i = visible().findIndex(r => y >= r.y && y < r.y + Math.max(r.h, 1));
    setCursor(i < 0 ? null : i);
  };
  const onKey = (event: KeyboardEvent) => {
    const n = visible().length;
    if (n === 0) return;
    const at = cursor();
    let next: number | null = at;
    if (event.key === 'ArrowUp') next = Math.max(0, (at ?? n) - 1);
    else if (event.key === 'ArrowDown') next = Math.min(n - 1, (at ?? -1) + 1);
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
    const row = visible()[i];
    if (!row) return null;
    const detail = row.executors
      .map(name => demands().find(r => r.e.executor === name))
      .filter((r): r is NonNullable<typeof r> => r !== undefined);
    return { row, detail };
  };

  return (
    <div
      ref={host}
      // Positioned by the caller when it passes `absolute`, else the readout's anchor.
      class={`${/\babsolute\b/.test(props.class ?? '') ? '' : 'relative '}${props.class ?? ''}`}
      data-testid={props.testId}
      data-state={props.executors === null ? 'unavailable' : 'ready'}
      data-rows={visible().length}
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
            x1={idealX()}
            x2={box().w}
            y1="0"
            y2="0"
          >
            <stop offset="0" stop-color="var(--status-warning)" />
            <stop offset="1" stop-color="var(--status-error)" />
          </linearGradient>
        </defs>
        {/* The online share's track: what a row could fill. Offline rows have
            none: they are the cell's own background, "empty". */}
        <rect
          x="0"
          y="0"
          width={box().w}
          height={onlineBottom()}
          class="fill-surface-hover"
          data-track=""
        />
        <For each={rows()}>
          {row => (
            <Show when={!row.offline}>
              {(() => {
                const i = () => visible().indexOf(row);
                const base = () => Math.min(row.length, 1) * unit();
                const excess = () => Math.max(0, Math.min(row.length, MAX_LENGTH) - 1) * unit();
                return (
                  <g
                    data-row=""
                    data-overloaded={row.overloaded ? '' : undefined}
                    opacity={cursor() !== null && cursor() !== i() ? 0.55 : 1}
                  >
                    <rect
                      x="0"
                      y={row.y}
                      width={base()}
                      height={row.h}
                      class="fill-brand-primary"
                    />
                    <Show when={excess() > 0}>
                      <rect
                        x={idealX()}
                        y={row.y}
                        width={excess()}
                        height={row.h}
                        fill={`url(#${gradientId})`}
                        data-excess=""
                      />
                    </Show>
                    <Show when={row.overloaded && excess() < unit() * 0.25}>
                      <rect
                        x={Math.max(0, base() + excess() - 1.5)}
                        y={row.y}
                        width="1.5"
                        height={row.h}
                        class="fill-status-error"
                        data-overload-tick=""
                      />
                    </Show>
                  </g>
                );
              })()}
            </Show>
          )}
        </For>
        <Show when={rows().some(r => r.offline)}>
          <g
            data-offline={rows()
              .filter(r => r.offline)
              .reduce((n, r) => n + r.executors.length, 0)}
          >
            <For each={rows().filter(r => r.offline)}>
              {row => (
                <rect
                  x="0"
                  y={row.y}
                  width={box().w}
                  height={row.h}
                  fill="transparent"
                  data-offline-row=""
                />
              )}
            </For>
          </g>
        </Show>
        {/* The ideal: a dashed vertical line across the online rows. */}
        <line
          x1={idealX() + 0.5}
          x2={idealX() + 0.5}
          y1="0"
          y2={onlineBottom()}
          stroke="var(--text-secondary)"
          stroke-width="1"
          stroke-dasharray="2 1.5"
          data-ideal=""
        />
      </svg>
      <Show when={props.interactive && readout()}>
        {r => (
          <div
            role="status"
            class="pointer-events-none absolute left-full z-10 ml-2 min-w-36 rounded-md border border-bdr-popup bg-surface-popup px-2 py-1 text-[11px] shadow-md"
            style={{ top: `${r().row.y}px` }}
            data-testid={props.testId ? `${props.testId}-readout` : undefined}
          >
            <Show when={r().detail.length > 1}>
              <div class="text-secondary">
                {r().detail.length} machines, mean {pct(r().row.length * target())} of capacity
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
            <For each={demands().slice(0, TABLE_ROWS)}>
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
