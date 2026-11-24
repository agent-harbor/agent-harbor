/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TEMPORARY (the operator's choice of a chart style for the strip, 2026-11-24;
 * delete this file once a style is chosen, no alternative stays in the
 * product). The fleet pulse strip's three indicators (sessions, tok/s, CPU)
 * drawn in each candidate style, every style × state, at the default 288 px
 * sidebar, over the production ViewModel and the stand-in data:
 *
 * - A  Lines: the current strip (two session lines, the burn line over the
 *      target line, the CPU line over the ideal).
 * - B  Filled areas: each plot an area to the baseline under its line, the
 *      target or ideal on top; sessions as two overlaid areas; CPU excess
 *      above the ideal tinted warning → error.
 * - C  Stacked sessions: working and waiting stacked (waiting on top, in the
 *      waiting colour), the total the height; tok/s and CPU as B.
 * - C2 Share: sessions as a 100 % share (waiting's share on top); tok/s and
 *      CPU as B.
 * - D  Fade: smooth monotone curves, each area a vertical gradient that
 *      fades to transparent at the baseline; sessions stacked.
 * - E  Steps: crisp step lines on half-pixel rows over a light fill; the CPU
 *      line as the tops of the old bars, joined.
 *
 * Rendering: SVG in CSS pixels (the viewBox is the measured box, nothing is
 * stretched), `shape-rendering="geometricPrecision"`, strokes with
 * `vector-effect="non-scaling-stroke"`, horizontal rules on half pixels, and
 * curves by monotone cubic interpolation (Fritsch–Carlson), which never
 * overshoots the data. The browser rasterizes at the device pixel ratio, so
 * the same SVG is sharp at 1x and 2x.
 */

import { For, Show, createMemo, createSignal, onCleanup, onMount, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import {
  CPU_TARGET,
  MAX_LENGTH,
  profileLine,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import type { SeriesPoint } from '@agent-harbor/webui-shared/lib/charts/series-geometry';

import { StorybookProviders } from '../../stories/MockProviders';
import {
  createStandInFleetPulseServices,
  type StandInCpu,
  type StandInScenario,
} from '../../stand-ins/fleet-pulse';
import { createSimFleetPulseServices, type SimScenario } from '../../stand-ins/fleet-sim';
import { NewConversationButton, burnGlyph } from './FleetPulseStrip';
import { createFleetPulseVM, type FleetPulseVM } from './fleet-pulse-vm';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';

const meta = {
  title: 'Experiments/FleetPulseStyles',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;

export default meta;
type Story = StoryObj<typeof meta>;

type Style = 'A' | 'B' | 'C' | 'C2' | 'D' | 'E';
const STYLES: Array<[Style, string]> = [
  ['A', 'A · lines'],
  ['B', 'B · filled areas'],
  ['C', 'C · stacked sessions'],
  ['C2', 'C2 · sessions share'],
  ['D', 'D · smooth fade'],
  ['E', 'E · steps'],
];
const STATES: Array<[string, StandInScenario, StandInCpu]> = [
  ['on target', 'onTarget', 'healthy'],
  ['above', 'above', 'healthy'],
  ['below', 'below', 'under'],
  ['overloaded', 'above', 'overloaded'],
  ['3 executors', 'onTarget', 'few'],
  ['500 executors', 'onTarget', 'many'],
];

type XY = { x: number; y: number };

/** Monotone cubic (Fritsch–Carlson) through `p`: smooth, never overshooting. */
function monotone(p: readonly XY[]): string {
  const n = p.length;
  if (n === 0) return '';
  if (n === 1) return `M${p[0]!.x},${p[0]!.y}`;
  const d: number[] = [];
  const m: number[] = [];
  for (let i = 0; i < n - 1; i++) d.push((p[i + 1]!.y - p[i]!.y) / (p[i + 1]!.x - p[i]!.x || 1));
  m.push(d[0]!);
  for (let i = 1; i < n - 1; i++) m.push(d[i - 1]! * d[i]! <= 0 ? 0 : (d[i - 1]! + d[i]!) / 2);
  m.push(d[n - 2]!);
  for (let i = 0; i < n - 1; i++) {
    if (d[i] === 0) {
      m[i] = 0;
      m[i + 1] = 0;
      continue;
    }
    const a = m[i]! / d[i]!;
    const b = m[i + 1]! / d[i]!;
    const s = a * a + b * b;
    if (s > 9) {
      const t = 3 / Math.sqrt(s);
      m[i] = t * a * d[i]!;
      m[i + 1] = t * b * d[i]!;
    }
  }
  let out = `M${p[0]!.x.toFixed(2)},${p[0]!.y.toFixed(2)}`;
  for (let i = 0; i < n - 1; i++) {
    const h = (p[i + 1]!.x - p[i]!.x) / 3;
    out += `C${(p[i]!.x + h).toFixed(2)},${(p[i]!.y + m[i]! * h).toFixed(2)} ${(p[i + 1]!.x - h).toFixed(2)},${(p[i + 1]!.y - m[i + 1]! * h).toFixed(2)} ${p[i + 1]!.x.toFixed(2)},${p[i + 1]!.y.toFixed(2)}`;
  }
  return out;
}

const linear = (p: readonly XY[]) =>
  p.map((q, i) => `${i ? 'L' : 'M'}${q.x.toFixed(2)},${q.y.toFixed(2)}`).join('');
/** Steps on half pixels: crisp horizontals. */
const steps = (p: readonly XY[]) =>
  p
    .map((q, i) => {
      const y = Math.round(q.y) + 0.5;
      return i === 0 ? `M${q.x.toFixed(2)},${y}` : `H${q.x.toFixed(2)}V${y}`;
    })
    .join('');

type Curve = 'linear' | 'monotone' | 'step';
const draw = (curve: Curve, p: readonly XY[]) =>
  curve === 'monotone' ? monotone(p) : curve === 'step' ? steps(p) : linear(p);
/** A closed area under `top` (or between `top` and `bottom`). */
function areaPath(curve: Curve, top: readonly XY[], bottom: readonly XY[] | number): string {
  if (top.length === 0) return '';
  const upper = draw(curve, top);
  if (typeof bottom === 'number') {
    return `${upper}L${top[top.length - 1]!.x.toFixed(2)},${bottom}L${top[0]!.x.toFixed(2)},${bottom}Z`;
  }
  const lower = draw(curve, [...bottom].reverse()).replace(/^M/, 'L');
  return `${upper}${lower}Z`;
}

/** A measured box: the SVG is drawn in its own CSS pixels, never stretched. */
function Box(props: {
  class?: string;
  children: (w: number, h: number) => JSX.Element;
}): JSX.Element {
  let el: HTMLDivElement | undefined;
  const [size, setSize] = createSignal({ w: 60, h: 10 });
  onMount(() => {
    const m = () => el && el.clientWidth > 0 && setSize({ w: el.clientWidth, h: el.clientHeight });
    m();
    const o = new ResizeObserver(() => m());
    if (el) o.observe(el);
    onCleanup(() => o.disconnect());
  });
  return (
    <div ref={el} class={`absolute inset-0 ${props.class ?? ''}`}>
      <svg
        width={size().w}
        height={size().h}
        viewBox={`0 0 ${size().w} ${size().h}`}
        shape-rendering="geometricPrecision"
        class="block overflow-visible"
      >
        {props.children(size().w, size().h)}
      </svg>
    </div>
  );
}

const STROKE = {
  'stroke-width': '1.5',
  'stroke-linejoin': 'round',
  'stroke-linecap': 'round',
  'vector-effect': 'non-scaling-stroke',
  fill: 'none',
} as const;
let uid = 0;

/** Points of a series over the strip's hour in a w×h box (1 px of inset top and bottom). */
function toXY(
  points: readonly SeriesPoint[],
  span: { from: number; to: number },
  w: number,
  h: number,
  max: number,
): XY[] {
  const d = span.to - span.from || 1;
  return points
    .filter((p): p is { t: number; v: number } => p.v !== null)
    .map(p => ({
      x: ((p.t - span.from) / d) * w,
      y: 1 + (h - 2) * (1 - Math.min(p.v, max) / (max || 1)),
    }));
}

function SessionsGraphic(props: { vm: FleetPulseVM; style: Style }): JSX.Element {
  const vm = props.vm;
  return (
    <Box>
      {(w, h) => {
        const working = vm.sessionsSeries();
        const waiting = vm.waitingSeries();
        const span = vm.span();
        const total = working.map((p, i) => ({
          t: p.t,
          v: p.v === null ? null : p.v + (waiting[i]?.v ?? 0),
        }));
        const max = Math.max(1, ...total.map(p => p.v ?? 0)) * 1.08;
        const curve: Curve =
          props.style === 'D' ? 'monotone' : props.style === 'E' ? 'step' : 'linear';
        const wk = toXY(working, span, w, h, max);
        const wt = toXY(waiting, span, w, h, max);
        const tot = toXY(total, span, w, h, max);
        const base = h - 1;
        const id = `fade-${++uid}`;
        switch (props.style) {
          case 'A':
            return (
              <>
                <path d={draw('linear', wk)} {...STROKE} class="stroke-brand-primary" />
                <path
                  d={draw('linear', wt)}
                  {...STROKE}
                  stroke-dasharray="3 2"
                  class="stroke-status-waiting"
                />
              </>
            );
          case 'B':
            return (
              <>
                <path
                  d={areaPath('linear', wk, base)}
                  class="fill-brand-primary"
                  fill-opacity="0.35"
                />
                <path
                  d={areaPath('linear', wt, base)}
                  class="fill-status-waiting"
                  fill-opacity="0.45"
                />
                <path d={draw('linear', wk)} {...STROKE} class="stroke-brand-primary" />
              </>
            );
          case 'C':
          case 'D':
          case 'E':
            return (
              <>
                <defs>
                  <linearGradient id={id} x1="0" x2="0" y1="0" y2="1">
                    <stop offset="0" stop-color="var(--brand-primary)" stop-opacity="0.55" />
                    <stop offset="1" stop-color="var(--brand-primary)" stop-opacity="0.05" />
                  </linearGradient>
                </defs>
                <path
                  d={areaPath(curve, wk, base)}
                  {...(props.style === 'D'
                    ? { fill: `url(#${id})` }
                    : {
                        class: 'fill-brand-primary',
                        'fill-opacity': props.style === 'E' ? '0.2' : '0.4',
                      })}
                />
                <path
                  d={areaPath(curve, tot, wk)}
                  class="fill-status-waiting"
                  fill-opacity={props.style === 'E' ? '0.3' : '0.55'}
                />
                <path
                  d={draw(curve, tot)}
                  {...STROKE}
                  stroke-width="1"
                  class="stroke-status-waiting"
                />
                <path d={draw(curve, wk)} {...STROKE} class="stroke-brand-primary" />
              </>
            );
          case 'C2': {
            // The share: working's share of the total at each sample, waiting's on top.
            const share = working.map((p, i) => {
              const t = total[i]?.v ?? 0;
              return { t: p.t, v: p.v === null || t === 0 ? null : (p.v / t) * 1 };
            });
            const sh = toXY(share, span, w, h, 1);
            return (
              <>
                <rect
                  x={sh[0]?.x ?? 0}
                  y="1"
                  width={Math.max(0, (sh[sh.length - 1]?.x ?? 0) - (sh[0]?.x ?? 0))}
                  height={h - 2}
                  class="fill-status-waiting"
                  fill-opacity="0.55"
                />
                <path
                  d={areaPath('linear', sh, base)}
                  class="fill-brand-primary"
                  fill-opacity="0.75"
                />
              </>
            );
          }
        }
      }}
    </Box>
  );
}

function BurnGraphic(props: { vm: FleetPulseVM; style: Style }): JSX.Element {
  const vm = props.vm;
  return (
    <Box>
      {(w, h) => {
        const target = vm.burn()?.target ?? 0;
        const pts = vm.burnSeries();
        const max = Math.max(target * 1.5, ...pts.map(p => (p.v ?? 0) * 1.1), 1);
        const xy = toXY(pts, vm.span(), w, h, max);
        const ty = Math.round(1 + (h - 2) * (1 - target / max)) + 0.5;
        const base = h - 1;
        const curve: Curve =
          props.style === 'D' ? 'monotone' : props.style === 'E' ? 'step' : 'linear';
        const id = `burnfade-${++uid}`;
        return (
          <>
            <defs>
              <linearGradient id={id} x1="0" x2="0" y1="0" y2="1">
                <stop offset="0" stop-color="var(--brand-primary)" stop-opacity="0.55" />
                <stop offset="1" stop-color="var(--brand-primary)" stop-opacity="0.05" />
              </linearGradient>
            </defs>
            <Show when={props.style !== 'A'}>
              <path
                d={areaPath(curve, xy, base)}
                {...(props.style === 'D'
                  ? { fill: `url(#${id})` }
                  : {
                      class: 'fill-brand-primary',
                      'fill-opacity': props.style === 'E' ? '0.2' : '0.35',
                    })}
              />
            </Show>
            <path d={draw(curve, xy)} {...STROKE} class="stroke-brand-primary" />
            <Show when={target > 0}>
              <line
                x1="0"
                x2={w}
                y1={ty}
                y2={ty}
                stroke="var(--text-secondary)"
                stroke-opacity="0.8"
                stroke-width="1"
              />
            </Show>
          </>
        );
      }}
    </Box>
  );
}

function CpuGraphic(props: { vm: FleetPulseVM; style: Style }): JSX.Element {
  const vm = props.vm;
  return (
    <Box>
      {(w, h) => {
        const feed = vm.executorCpu();
        if (feed.state !== 'ready') return <></>;
        const l = profileLine(feed.value, w, CPU_TARGET);
        const yOf = (v: number) => 1 + (h - 2) * (1 - Math.min(v, MAX_LENGTH) / MAX_LENGTH);
        const ideal = Math.round(yOf(1)) + 0.5;
        const base = h - 1;
        const pts: XY[] = l.points.length
          ? [
              { x: l.x0, y: yOf(l.points[0]!.length) },
              ...l.points.map(p => ({ x: p.x, y: yOf(p.length) })),
              { x: l.x1, y: yOf(l.points[l.points.length - 1]!.length) },
            ]
          : [];
        const curve: Curve =
          props.style === 'D' ? 'monotone' : props.style === 'E' ? 'step' : 'linear';
        // E: the tops of the old bars, joined: each executor a flat run across its slot.
        const stepPts: XY[] =
          props.style === 'E' && l.points.length
            ? l.points
                .flatMap((p, i) => {
                  const left = i === 0 ? l.x0 : (l.points[i - 1]!.x + p.x) / 2;
                  return [{ x: left, y: yOf(p.length) }];
                })
                .concat([{ x: l.x1, y: yOf(l.points[l.points.length - 1]!.length) }])
            : pts;
        const shape = props.style === 'E' ? stepPts : pts;
        const id = `cpu-${++uid}`;
        return (
          <>
            <defs>
              <linearGradient
                id={`${id}-x`}
                gradientUnits="userSpaceOnUse"
                x1="0"
                x2="0"
                y1={ideal}
                y2="1"
              >
                <stop offset="0" stop-color="var(--status-warning)" />
                <stop offset="1" stop-color="var(--status-error)" />
              </linearGradient>
              <linearGradient id={`${id}-f`} x1="0" x2="0" y1="0" y2="1">
                <stop offset="0" stop-color="var(--brand-primary)" stop-opacity="0.55" />
                <stop offset="1" stop-color="var(--brand-primary)" stop-opacity="0.05" />
              </linearGradient>
              <clipPath id={`${id}-c`}>
                <rect x="0" y="0" width={w} height={ideal} />
              </clipPath>
            </defs>
            <Show when={shape.length > 0}>
              <path
                d={areaPath(curve, shape, base)}
                {...(props.style === 'A'
                  ? { class: 'fill-brand-primary', 'fill-opacity': '0.12' }
                  : props.style === 'D'
                    ? { fill: `url(#${id}-f)` }
                    : {
                        class: 'fill-brand-primary',
                        'fill-opacity': props.style === 'E' ? '0.2' : '0.35',
                      })}
              />
              <path
                d={areaPath(curve, shape, base)}
                fill={`url(#${id}-x)`}
                clip-path={`url(#${id}-c)`}
              />
              <path d={draw(curve, shape)} {...STROKE} class="stroke-brand-primary" />
            </Show>
            <line
              x1={l.x0}
              x2={l.x1}
              y1={ideal}
              y2={ideal}
              stroke="var(--text-secondary)"
              stroke-opacity="0.8"
              stroke-width="1"
            />
            <For each={l.offline}>
              {o => (
                <line
                  x1={o.x0 + 1}
                  x2={o.x1 - 1}
                  y1={base + 0.5}
                  y2={base + 0.5}
                  stroke="var(--text-secondary)"
                  stroke-width="1.5"
                  stroke-dasharray="1 2"
                  stroke-linecap="round"
                />
              )}
            </For>
            <For each={l.points.filter(p => p.overloaded && p.executors.length > 1)}>
              {p => <circle cx={p.x} cy={yOf(p.length)} r="1.5" class="fill-status-error" />}
            </For>
          </>
        );
      }}
    </Box>
  );
}

const CELL = 'flex min-w-0 flex-1 basis-0 flex-col justify-center gap-[3px] px-0.5';
const SEP = 'my-0.5 w-px flex-none bg-bdr-subtle';
const SLOT = 'relative block h-[10px]';

/** The strip as the product draws it, its three graphics in `style`. */
function StyledStrip(props: { vm: FleetPulseVM; style: Style }): JSX.Element {
  const vm = props.vm;
  return (
    <div class="@container/pulse flex items-stretch gap-pulse" style={{ width: `${288 - 16}px` }}>
      <div class="flex h-[34px] min-w-0 flex-1 items-stretch overflow-hidden rounded-lg bg-surface-inset p-pulse">
        <Show when={vm.latest()}>
          <span class={CELL}>
            <span class="flex items-baseline gap-0.5 whitespace-nowrap leading-[13px]">
              <span class="text-xs font-semibold tabular-nums text-heading">
                {vm.latest()!.activeAgents}
              </span>
              <span class="ml-auto text-[10px] tabular-nums text-secondary">
                {vm.responseStat()?.text}
              </span>
            </span>
            <span class={SLOT}>
              <SessionsGraphic vm={vm} style={props.style} />
            </span>
          </span>
          <span class={SEP} />
          <span class={CELL}>
            <span class="flex items-baseline gap-0.5 whitespace-nowrap leading-[13px]">
              <span class={`text-[9px] ${STATUS_TEXT_CLASS[vm.burn()?.tone ?? 'neutral']}`}>
                {burnGlyph(vm.burn()?.position ?? 'untargeted')}
              </span>
              <span class="text-xs font-semibold tabular-nums text-heading">
                {vm.burn()?.rateText}
              </span>
              <span class="text-[10px] text-secondary">/s</span>
            </span>
            <span class={SLOT}>
              <BurnGraphic vm={vm} style={props.style} />
            </span>
          </span>
          <span class={SEP} />
          <span class={CELL}>
            <span class="flex items-baseline gap-0.5 whitespace-nowrap leading-[13px]">
              <span class="text-[10px] tabular-nums text-secondary">
                {vm.executorCounts()
                  ? `${vm.executorCounts()!.online}/${vm.executorCounts()!.total}`
                  : ''}
              </span>
              <Show when={(vm.cpu()?.overloaded ?? 0) > 0}>
                <span class="ml-auto text-[10px] font-semibold text-status-error-text">▲</span>
              </Show>
            </span>
            <span class={SLOT}>
              <CpuGraphic vm={vm} style={props.style} />
            </span>
          </span>
        </Show>
      </div>
      <NewConversationButton onClick={() => {}} selected={false} />
    </div>
  );
}

/** Every style × state, at the default 288 px sidebar. */
export const Compare: Story = {
  render: () => {
    const vms = createMemo(() =>
      STATES.map(([label, scenario, cpu]) => ({
        label,
        vm: createFleetPulseVM(createStandInFleetPulseServices({ scenario, cpu })),
      })),
    );
    return (
      <StorybookProviders>
        <div class="bg-surface-section p-4" data-testid="strip-styles">
          <div
            class="grid gap-x-4 gap-y-3"
            style={{ 'grid-template-columns': `7rem repeat(${STATES.length}, 272px)` }}
          >
            <span />
            <For each={vms()}>{s => <span class="text-[11px] text-secondary">{s.label}</span>}</For>
            <For each={STYLES}>
              {([style, name]) => (
                <>
                  <span class="self-center text-[11px] font-medium text-primary">{name}</span>
                  <For each={vms()}>{s => <StyledStrip vm={s.vm} style={style} />}</For>
                </>
              )}
            </For>
          </div>
        </div>
      </StorybookProviders>
    );
  },
};

/**
 * Every style side by side, animating from one simulated fleet (the same
 * stream for all): how each behaves as samples arrive. Controls: the
 * scenario and the speed.
 */
export const CompareLive: StoryObj<{ scenario: SimScenario; speed: 1 | 10 }> = {
  args: { scenario: 'busy', speed: 10 },
  argTypes: {
    scenario: { control: 'select', options: ['calm', 'busy', 'overloaded', 'away'] },
    speed: { control: 'inline-radio', options: [1, 10] },
  },
  render: args => {
    const services = createSimFleetPulseServices({
      scenario: args.scenario,
      speed: args.speed,
      seed: 7,
    });
    return (
      <StorybookProviders>
        <div class="space-y-3 bg-surface-section p-4" data-testid="strip-styles-live">
          <For each={STYLES}>
            {([style, name]) => (
              <div class="flex items-center gap-4">
                <span class="w-36 text-[11px] font-medium text-primary">{name}</span>
                <StyledStrip vm={createFleetPulseVM(services)} style={style} />
              </div>
            )}
          </For>
        </div>
      </StorybookProviders>
    );
  },
};
