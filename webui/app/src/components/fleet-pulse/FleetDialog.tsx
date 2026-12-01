/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet dialog: the WebUI's full presentation of the fleet summary
 * (specs/Fleet-Balance/Fleet-Summary.md § WebUI presentation → The dialog),
 * opened from the fleet pulse strip, in the shared Modal frame (POP-19 to
 * POP-24). The tray popup presents the same content in its own window
 * (Fleet-Popup.md).
 *
 * A tree of expanding details (Fleet-Summary.md § The tree of details).
 * The root (the operator, 2026-11-25), top to bottom:
 * - **Indicators**: the strip's three tiles side by side, each a node whose
 *   details open below the row (the large plot over 1 h or 24 h, then its
 *   kind's detail). The tile the dialog was opened from has its Details
 *   focused and a transient "came from here" fill until another node opens.
 * - **You**: four of the operator's numbers, each a node.
 * - **The bottleneck**: "The current bottleneck is …" with its numbers, and
 *   the remedies phrased as outcomes ("Make Agent Harbor more autonomous
 *   by …").
 * - **Capacity and waste** and **What changed**: rows with a live one-line
 *   summary; opened, the row is the header of its area (the four
 *   capacities with their drill-downs and what goes to waste; the
 *   bottleneck's last changes).
 *
 * Escape closes the deepest open node (its button takes the focus back),
 * the dialog only when nothing is open. An opened area scrolls into view
 * below the sticky trail. Anything whose data the server does not serve
 * shows the designed unavailable state naming what is missing.
 */

import { For, Match, Show, Switch, createMemo, onCleanup, onMount, type JSX } from 'solid-js';

import { CpuBars } from '@agent-harbor/webui-shared/components/charts/CpuBars';
import { CpuLoadChart } from '@agent-harbor/webui-shared/components/charts/CpuLoadChart';
import { CpuProfile } from '@agent-harbor/webui-shared/components/charts/CpuProfile';
import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { TimeSeriesChart } from '@agent-harbor/webui-shared/components/charts/TimeSeriesChart';
import { Modal, isTopModal } from '@agent-harbor/webui-shared/components/common/Modal';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';
import {
  spansWhere,
  type SeriesPoint,
} from '@agent-harbor/webui-shared/lib/charts/series-geometry';
import { intersectSpans, spanHours } from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import { aboutSessionHours } from '@agent-harbor/webui-shared/lib/fleet-summary/away-capacity';
import { sampleSeries } from '@agent-harbor/webui-shared/lib/fleet-summary/activity-buffer';
import { formatRate } from '@agent-harbor/webui-shared/lib/fleet-summary/burn-grade';
import { fmtLoad } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import {
  INDICATOR_BUCKET_MS,
  bucketActivity,
  stepSeries,
  type IndicatorRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/indicators';
import {
  fmtCount,
  sumAttention,
  sumResponses,
  surfaceHours,
} from '@agent-harbor/webui-shared/lib/fleet-summary/operator-numbers';
import type { FleetCpuView } from '@agent-harbor/webui-shared/lib/ui-settings';
import { afterSizeSettles, scrollIntoView } from '@agent-harbor/webui-shared/lib/motion';
import {
  CPU_TARGET,
  MAX_LENGTH,
  cpuDemand,
  type ExecutorCpu,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import {
  BOTTLENECK_PHRASE,
  CAPACITY_NAME,
  GAP_NEEDS,
  GAP_SOURCE,
  RANGE_MS,
  binds,
  fmtDuration,
  fmtSessions,
  lossSeries,
  operatorSupply,
  sessionHours,
  type BalancePool,
  type BalanceSample,
  type BalanceSnapshot,
  type Factor,
  type Feed,
  type FleetGap,
  type ModelUsage,
  type RemedySummary,
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import { ResponseIcon, burnGlyph } from './FleetPulseStrip';
import type { ActivitySpan, FleetPulseVM, Indicator } from './fleet-pulse-vm';

/** What each capacity measures, in one line (the user-facing names: You, Inference, Machines, Ready work). */
const FACTOR_BLURB: Record<Factor, string> = {
  operator: 'The sessions you can keep answered over the next 5 hours.',
  inference: "The sessions your accounts' quota can sustain over the next 5 hours.",
  compute: 'Room on your machines for more sessions (CPU, memory, slots).',
  backlog: 'Sessions running plus milestones and issues ready to start.',
};

const LABEL = 'text-[11px] font-semibold uppercase tracking-wide text-secondary';

/** A sentence continued after a colon: "…: the server does not measure …". */
const lowerFirst = (text: string) => text.charAt(0).toLowerCase() + text.slice(1);

/**
 * A node's disclosure chevron: points right while closed and turns down
 * while open. A remedy, which goes somewhere, ends in an arrow instead.
 */
function Chevron(props: { open: boolean; class?: string }): JSX.Element {
  return (
    <svg
      class={`inline-block h-3 w-3 flex-none transition-transform duration-fast ${props.open ? 'rotate-90' : ''} ${props.class ?? 'text-secondary'}`}
      viewBox="0 0 12 12"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
      data-chevron={props.open ? 'open' : 'closed'}
    >
      <path d="M4.5 2.5 8 6l-3.5 3.5" />
    </svg>
  );
}

/** A node's row: the hover fill closed; open, the selected fill with heading text. */
function nodeRowClass(open: boolean): string {
  return `rounded-md focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
    open ? 'bg-surface-hover text-heading' : 'hover:bg-surface-hover'
  }`;
}

/** The tone of a CPU load, the charts' threshold: above the ideal amber, overloaded (above the cores) red. */
function loadTone(load: number, overloaded = load > 1): string {
  if (overloaded) return 'text-status-error-text';
  return load > CPU_TARGET ? 'text-status-warning-text' : '';
}

/** One clock in the dialog, 24-hour ("13:40"), like its durations ("20h", "1h24m"). */
const clockTime = (t: number) =>
  new Date(t).toLocaleTimeString(undefined, {
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  });
const dayTime = (t: number) =>
  new Date(t).toLocaleString(undefined, {
    weekday: 'short',
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
  });
/** An axis's times: the clock within an hour, the weekday too over a day or more (a day's ends share a clock time). */
const timeFormat = (range: SummaryRange | IndicatorRange) => (range === '1h' ? clockTime : dayTime);
/** The sessions' step lines bucket a minute over the hour (no jitter per 15 s sample), 5 minutes over the day. */
const SESSIONS_STEP_MS: Record<IndicatorRange, number> = { '1h': 60_000, '24h': 300_000 };
const sessionsFmt = (v: number) => fmtSessions(v);
const pctFmt = (v: number) => `${Math.round(v)}%`;
const shareFmt = (v: number) => `${Math.round(v * 100)}%`;
const hoursFmt = (h: number) =>
  h < 10 ? h.toFixed(1).replace(/\.0$/, '') : fmtCount(Math.round(h));

/** The designed state of a read the server does not serve (or that failed). */
export function Unavailable(props: {
  feed: Feed<unknown>;
  height?: number;
  what: string;
}): JSX.Element {
  const gap = () => (props.feed.state === 'unavailable' ? (props.feed.gap as FleetGap) : null);
  return (
    <div
      class="flex flex-col items-start justify-center gap-1 rounded-lg border border-dashed border-bdr-subtle px-3 py-2"
      style={{ 'min-height': `${props.height ?? 72}px` }}
      data-testid="fleet-unavailable"
      data-gap={gap() ?? props.feed.state}
    >
      <Switch>
        <Match when={props.feed.state === 'loading'}>
          <span
            class="h-2.5 w-24 rounded-sm bg-surface-skeleton motion-safe:animate-pulse"
            aria-hidden="true"
          />
          <span class="sr-only">Loading {props.what}</span>
        </Match>
        <Match when={gap()}>
          <span class="flex items-center gap-1.5 text-xs font-medium text-secondary">
            <svg
              class="h-3.5 w-3.5 text-muted"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              aria-hidden="true"
            >
              <circle cx="8" cy="8" r="6.25" stroke-dasharray="2.5 2" />
              <path d="M8 5v3.5M8 11h.01" stroke-linecap="round" />
            </svg>
            {props.what}: not reported
          </span>
          <span class="text-[11px] text-muted" title={GAP_SOURCE[gap()!]}>
            {GAP_NEEDS[gap()!]}
          </span>
        </Match>
        <Match when={props.feed.state === 'error'}>
          <span class="text-xs font-medium text-status-error-text">
            {props.what}: could not be read
          </span>
          <span class="text-[11px] text-muted">
            {props.feed.state === 'error' ? props.feed.message : ''}
          </span>
        </Match>
      </Switch>
    </div>
  );
}

/** A factor's supply in a pool, `null` when unknown or not reported. */
function supplyOf(pool: BalancePool | undefined, factor: Factor): number | null {
  if (!pool) return null;
  if (factor === 'operator') return operatorSupply(pool);
  return pool[factor];
}

/**
 * What goes to waste, in words, in this order: quota resetting unused
 * within 24 h and rented compute idle over an hour (Balance-Model.md §
 * Perishable surplus), each with the rented machine it names; then the
 * machine capacity and the inference quota that went unused while the
 * operator was away, per night (Away-Hours.md § Going to waste: what raised
 * the away-hours remedy is what was wasted). One list feeds Capacity and
 * waste's row summary, its "Going to waste" section and the tray's one line.
 */
export function wasteLines(
  snapshot: BalanceSnapshot | null,
  now: number,
): Array<{ text: string; executor: string | null }> {
  const out: Array<{ text: string; executor: string | null }> = [];
  for (const p of snapshot?.perishable ?? []) {
    if (p.kind === 'quota_resetting_unused') {
      const hours = (Date.parse(p.resets_at) - now) / 3_600_000;
      if (hours >= 0 && hours <= 24)
        out.push({
          text: `${p.account}'s quota resets in ${fmtDuration(Math.max(1, Math.round(hours)) * 3600)}, ${hoursFmt(p.session_hours)} session-hours unused`,
          executor: null,
        });
    } else if (p.idle_hours > 1) {
      out.push({
        text: `${p.executor} (rented) idle ${fmtDuration(p.idle_hours * 3600)}`,
        executor: p.executor,
      });
    }
  }
  const away = snapshot?.away_waste;
  const night = (n: number) => `${aboutSessionHours(n)} session-hours a night`;
  if (away?.compute != null)
    out.push({
      text: `Machine capacity unused while you're away, ${night(away.compute)}`,
      executor: null,
    });
  if (away?.inference != null)
    out.push({
      text: `Inference quota unused while you're away, ${night(away.inference)}`,
      executor: null,
    });
  return out;
}

/** The popup's one waste line (the tray has room for one): the list's first. */
export function firstWaste(snapshot: BalanceSnapshot | null, now: number): string | null {
  return wasteLines(snapshot, now)[0]?.text ?? null;
}

function cpuRows(vm: FleetPulseVM): ExecutorCpu[] | null {
  const f = vm.executorCpu();
  return f.state === 'ready' ? f.value : null;
}

function cpuLabel(vm: FleetPulseVM): string {
  const c = vm.cpu();
  return c
    ? `Fleet CPU profile: ${c.online} machines sorted by load against the ideal ${Math.round(CPU_TARGET * 100)}%; ${c.overloaded} overloaded, ${c.underused} under-used`
    : 'Fleet CPU not reported';
}

function cpuDetail(vm: FleetPulseVM): string {
  const c = vm.cpu();
  if (!c) return vm.executorCpu().state === 'loading' ? 'Reading…' : 'Not reported yet';
  const parts: string[] = [];
  if (c.overloaded > 0) parts.push(`▲ ${c.overloaded} overloaded`);
  if (c.underused > 0) parts.push(`${c.underused} under-used`);
  if (c.offline > 0) parts.push(`${c.offline} offline (dotted, at the right)`);
  return parts.length > 0 ? parts.join(' · ') : 'At the ideal';
}

/** A window switch, the one segmented control (`.segmented`) as a radio group. */
function Segmented<T extends string>(props: {
  label: string;
  options: readonly T[];
  value: T;
  onChange: (value: T) => void;
  testId: (value: T) => string;
}): JSX.Element {
  return (
    <div role="radiogroup" aria-label={props.label} class="segmented">
      <For each={props.options}>
        {r => (
          <button
            type="button"
            role="radio"
            aria-checked={props.value === r}
            class="segmented-item tabular-nums"
            onClick={() => props.onChange(r)}
            data-testid={props.testId(r)}
          >
            {r}
          </button>
        )}
      </For>
    </div>
  );
}

const DRILL_RANGES: readonly SummaryRange[] = ['1h', '24h', '7d'];

function RangeSwitch(props: { vm: FleetPulseVM }): JSX.Element {
  return (
    <Segmented
      label="Time range"
      options={DRILL_RANGES}
      value={props.vm.range()}
      onChange={r => props.vm.setRange(r)}
      testId={r => `fleet-range-${r}`}
    />
  );
}

/** A plot with its heading, one line on what it measures, and a headline figure. */
function Plot(props: {
  title: string;
  blurb: string;
  figure?: string | null;
  children: JSX.Element;
  testId: string;
}): JSX.Element {
  return (
    <section class="space-y-1" data-testid={props.testId}>
      <div class="flex items-baseline justify-between gap-3">
        <h4 class="text-[13px] font-semibold text-heading">{props.title}</h4>
        <Show when={props.figure}>
          <span class="text-xs text-primary" data-testid={`${props.testId}-figure`}>
            {props.figure}
          </span>
        </Show>
      </div>
      <Show when={props.blurb}>
        <p class="text-[11px] text-secondary">{props.blurb}</p>
      </Show>
      {props.children}
    </section>
  );
}

function SupplyPlot(props: { vm: FleetPulseVM; factor: Factor }): JSX.Element {
  const vm = props.vm;
  const name = () => CAPACITY_NAME[props.factor];
  const phrase = () => BOTTLENECK_PHRASE[props.factor];
  const data = createMemo(() => {
    const h = vm.history();
    if (h.state !== 'ready') return null;
    const samples = h.value.samples;
    return {
      supply: samples.map(s => ({ t: s.t, v: s[props.factor] ?? null })),
      throughput: samples.map(s => ({ t: s.t, v: s.throughput })),
      bound: spansWhere(
        samples.map(s => ({ t: s.t, v: binds(s.state, props.factor) ? 1 : 0 })),
        v => v > 0,
      ),
    };
  });
  return (
    <Plot
      title={`${name()}: capacity and throughput`}
      blurb={`In sessions. Shaded: the hours the bottleneck was ${phrase()}.`}
      testId={`fleet-plot-${props.factor}-supply`}
    >
      <Show when={data()} fallback={<Unavailable feed={vm.history()} what="Balance history" />}>
        <TimeSeriesChart
          title={`${name()}: capacity and throughput in sessions`}
          series={[
            { id: 'supply', label: `${name()} capacity`, points: data()!.supply, area: true },
            { id: 'throughput', label: 'Throughput', points: data()!.throughput },
          ]}
          span={vm.rangeSpan()}
          format={sessionsFmt}
          formatTime={timeFormat(vm.range())}
          bands={{ label: `The bottleneck: ${phrase()}`, spans: data()!.bound }}
          testId={`fleet-chart-${props.factor}-supply`}
        />
      </Show>
    </Plot>
  );
}

/**
 * The sessions a capacity left unused while it was the bottleneck: one word
 * for the quantity ("unused") and one title for every capacity.
 */
function lossText(factor: Factor): { title: string; blurb: string } {
  const phrase = BOTTLENECK_PHRASE[factor];
  return {
    title: `Unused while ${phrase} ${factor === 'backlog' || factor === 'inference' ? 'was' : 'were'} the bottleneck`,
    blurb: `Sessions that could have run if ${phrase} hadn't been the bottleneck.`,
  };
}

const RANGE_WORDS: Record<SummaryRange, string> = {
  '1h': 'the last hour',
  '24h': 'the last 24 h',
  '7d': 'the last 7 days',
  '30d': 'the last 30 days',
};

function LossPlot(props: {
  vm: FleetPulseVM;
  factor: Factor;
  bands?: { label: string; spans: Array<{ from: number; to: number }>; tone?: 'error' } | null;
}): JSX.Element {
  const vm = props.vm;
  const text = () => lossText(props.factor);
  const data = createMemo(() => {
    const h = vm.history();
    if (h.state !== 'ready') return null;
    const points = lossSeries(h.value.samples, props.factor);
    return { points, hours: sessionHours(points, h.value.step_seconds) };
  });
  // Nothing unused: one line says so instead of a flat plot.
  const none = () => data() !== null && data()!.hours < 0.05 && !props.bands;
  return (
    <Plot
      title={text().title}
      blurb={none() ? '' : text().blurb}
      figure={data() ? `${hoursFmt(data()!.hours)} session-hours unused` : null}
      testId={`fleet-plot-${props.factor}-loss`}
    >
      <Show when={data()} fallback={<Unavailable feed={vm.history()} what={text().title} />}>
        <Show
          when={!none()}
          fallback={
            <p class="text-xs text-secondary" data-testid={`fleet-plot-${props.factor}-loss-none`}>
              No sessions went unused because of {BOTTLENECK_PHRASE[props.factor]} over{' '}
              {RANGE_WORDS[vm.range()]}.
            </p>
          }
        >
          <TimeSeriesChart
            title={`${text().title}, sessions per sample`}
            series={[
              {
                id: 'loss',
                label: 'Sessions unused',
                points: data()!.points,
                area: true,
                step: true,
              },
            ]}
            span={vm.rangeSpan()}
            format={sessionsFmt}
            formatTime={timeFormat(vm.range())}
            bands={props.bands ?? null}
            height={88}
            testId={`fleet-chart-${props.factor}-loss`}
          />
        </Show>
      </Show>
    </Plot>
  );
}

/**
 * Small multiples: one row per entity, a sparkline on a shared scale and its
 * latest value (in its status tone where it has one). A reference rule (the
 * ideal, a limit) is drawn faint under the series, so a row running near it
 * stays readable. Names are in the
 * body face, metadata ("16c") muted. With history shorter than a tenth of
 * the span the sparklines would be ticks, so the rows show the values only,
 * still at the right edge.
 */
function Multiples(props: {
  rows: Array<{
    name: string;
    points: SeriesPoint[];
    latest: string;
    latestClass?: string;
    note?: string;
  }>;
  span: { from: number; to: number };
  reference?: number;
  /** One scale's top for every row. */
  top?: number;
  label: (name: string, latest: string) => string;
  testId: string;
}): JSX.Element {
  const covered = createMemo(() => {
    const ts = props.rows.flatMap(r => r.points.filter(p => p.v !== null).map(p => p.t));
    return ts.length ? Math.max(...ts) - Math.min(...ts) : 0;
  });
  const lines = () => covered() >= (props.span.to - props.span.from) / 10;
  return (
    <ul class="space-y-1" data-testid={props.testId} data-lines={lines() ? '' : undefined}>
      <For each={props.rows}>
        {row => (
          <li class="grid grid-cols-[8.5rem_1fr_3.5rem] items-center gap-2">
            <span class="min-w-0 truncate text-[11px] text-primary" title={row.name}>
              {row.name}
              <Show when={row.note}>
                <span class="ml-1 text-muted">{row.note}</span>
              </Show>
            </span>
            {/* Without lines the middle cell stays empty: values keep the right edge. */}
            <Show when={lines()} fallback={<span />}>
              <Sparkline
                class="block h-5 w-full text-brand-primary"
                points={row.points}
                span={props.span}
                {...(props.reference !== undefined
                  ? { reference: props.reference, referenceFaint: true }
                  : {})}
                {...(props.top !== undefined ? { top: props.top } : {})}
                area
                label={props.label(row.name, row.latest)}
              />
            </Show>
            <span
              class={`text-right text-[11px] tabular-nums ${row.latestClass || 'text-heading'}`}
            >
              {row.latest}
            </span>
          </li>
        )}
      </For>
    </ul>
  );
}

function lastValue(points: readonly SeriesPoint[]): number | null {
  for (let i = points.length - 1; i >= 0; i--) if (points[i]!.v !== null) return points[i]!.v;
  return null;
}

/** The CPU read's machines as the Fleet CPU table lists them: online by load, the most loaded first, offline last. */
function machinesByLoad(vm: FleetPulseVM) {
  return (cpuRows(vm) ?? [])
    .map(e => ({ e, d: cpuDemand(e) }))
    .sort((a, b) => Number(b.e.online) - Number(a.e.online) || b.d.demand - a.d.demand);
}

function ComputeView(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const machines = createMemo(() => machinesByLoad(vm));
  // One scale for the profile, its axis and the small multiples: the Fleet
  // CPU area's (the highest load now, rounded up), never capped.
  const top = createMemo(() =>
    cpuTop(
      Math.max(
        0,
        ...machines()
          .filter(m => m.e.online)
          .map(m => m.d.demand),
      ),
    ),
  );
  // Each machine's load over the range (busy share plus pressure, the
  // table's figure), in the table's order and tone, ending on its load now.
  const cpu = createMemo(() => {
    const e = vm.executorHistory();
    if (e.state !== 'ready') return null;
    const rows = machines().length > 0 ? machines() : null;
    const order = rows ? rows.map(r => r.e.executor) : e.value.map(x => x.executor);
    return order.flatMap(name => {
      const x = e.value.find(s => s.executor === name);
      const now = rows?.find(r => r.e.executor === name);
      if (!x) return [];
      const last = lastValue(x.load);
      const online = now ? now.e.online : last !== null;
      const load = now ? now.d.demand : last;
      return [
        {
          name,
          points: x.load.map(p => ({ t: p.t, v: p.v === null ? null : p.v * 100 })),
          latest: !online || load === null ? 'offline' : fmtLoad(load),
          latestClass: !online || load === null ? 'text-muted' : loadTone(load, now?.d.overloaded),
          note: `${x.cores}c${x.ownership === 'owned' ? '' : ' · rented'}`,
        },
      ];
    });
  });
  // Per-machine samples exist only from the frames this page received (the
  // server keeps no activity history yet, gap G1): say where they start.
  const recordingNote = () => {
    const from = vm.recordedFrom();
    return from !== null && from > vm.span().from + 5 * 60_000
      ? `Recorded since ${clockTime(from)}, when this page opened. ${GAP_NEEDS['activity-history']}`
      : null;
  };
  // In the same order as the CPU lists above (the CPU read's), the rest after them.
  const perMachine = createMemo(() => {
    const order = machines().map(m => m.e.executor);
    const rank = (name: string) => (order.includes(name) ? order.indexOf(name) : order.length);
    return vm
      .machineSeries()
      .map(m => {
        const last = lastValue(m.points);
        return {
          name: m.device,
          points: m.points,
          latest: last === null ? 'offline' : String(last),
          latestClass: last === null ? 'text-muted' : '',
        };
      })
      .sort((a, b) => rank(a.name) - rank(b.name));
  });
  return (
    <>
      <Plot
        title="CPU per machine now"
        blurb="Most loaded at the left, offline dotted at the right; hover a point for its machine."
        figure={cpuDetail(vm)}
        testId="fleet-plot-compute-profile"
      >
        <Show
          when={cpuRows(vm)}
          fallback={<Unavailable feed={vm.executorCpu()} what="CPU per machine" height={96} />}
        >
          <div class="grid grid-cols-[2.25rem_1fr] gap-x-1.5">
            <LoadAxis top={top()} />
            <CpuProfile
              class="h-24 w-full"
              executors={cpuRows(vm)}
              top={top()}
              label={cpuLabel(vm)}
              interactive
              testId="fleet-cpu-profile"
            />
          </div>
        </Show>
      </Plot>
      <SupplyPlot vm={vm} factor="compute" />
      <Plot
        title="CPU per machine over time"
        blurb={`Load on each machine's cores (busy share plus pressure), the most loaded first; the thin line is the ideal (${fmtLoad(CPU_TARGET)}).`}
        testId="fleet-plot-compute-cpu"
      >
        <Show
          when={cpu()}
          fallback={<Unavailable feed={vm.executorHistory()} what="CPU per machine over time" />}
        >
          <Multiples
            rows={cpu()!}
            span={vm.rangeSpan()}
            reference={CPU_TARGET * 100}
            top={top() * 100}
            label={(n, l) => `${n} CPU load, now ${l}`}
            testId="fleet-cpu-multiples"
          />
        </Show>
      </Plot>
      <LossPlot vm={vm} factor="compute" />
      <Plot
        title="Sessions per machine"
        blurb="Working sessions on each machine, from the live activity stream."
        testId="fleet-plot-compute-machines"
      >
        <Show
          when={perMachine().length > 0}
          fallback={
            <p class="text-[11px] text-muted">
              No per-machine breakdown: this server reports one machine only.
            </p>
          }
        >
          <Multiples
            rows={perMachine()}
            span={vm.span()}
            label={(n, l) => `${n} working sessions, now ${l}`}
            testId="fleet-machine-multiples"
          />
        </Show>
        <Show when={recordingNote()}>
          <p class="text-[11px] text-muted" data-testid="fleet-recording-note">
            {recordingNote()}
          </p>
        </Show>
      </Plot>
    </>
  );
}

function InferenceView(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const accounts = createMemo(() => {
    const a = vm.accountHistory();
    return a.state === 'ready' ? a.value : null;
  });
  const noUsable = createMemo(() => {
    const a = accounts();
    if (!a || a.length === 0) return null;
    const spans = intersectSpans(a.map(x => x.limited));
    const s = vm.rangeSpan();
    return { spans, hours: spanHours(spans, s.from, s.to) };
  });
  return (
    <>
      <SupplyPlot vm={vm} factor="inference" />
      <LossPlot
        vm={vm}
        factor="inference"
        bands={
          noUsable() && noUsable()!.spans.length > 0
            ? { label: 'No usable account', spans: noUsable()!.spans, tone: 'error' as const }
            : null
        }
      />
      <Plot
        title="Account windows"
        blurb="Each account's limit window nearest its cap, in percent used."
        figure={
          noUsable() ? `${fmtDuration(noUsable()!.hours * 3600)} with no usable account` : null
        }
        testId="fleet-plot-inference-accounts"
      >
        <Show
          when={accounts()}
          fallback={<Unavailable feed={vm.accountHistory()} what="Account windows" />}
        >
          <Multiples
            rows={accounts()!.map(a => {
              const last = lastValue(a.points);
              return {
                name: a.account,
                points: a.points,
                latest: last === null ? '–' : pctFmt(last),
                note: a.windowKind === 'rolling_5h' ? '5h' : a.windowKind,
              };
            })}
            span={vm.rangeSpan()}
            reference={100}
            label={(n, l) => `${n} window used, now ${l}`}
            testId="fleet-account-multiples"
          />
        </Show>
      </Plot>
    </>
  );
}

const durationFmt = (seconds: number) => fmtDuration(seconds);
/** Your answer time's axis in even steps of a duration (0, 30m, 1h, 1h30m…), in minutes. */
const ANSWER_TICK_MINUTES: readonly number[] = [5, 10, 15, 30, 60, 120, 240, 480];

function OperatorView(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const op = createMemo(() => {
    const h = vm.operatorHistory();
    return h.state === 'ready' ? h.value : null;
  });
  const answeredTotal = () =>
    (op()?.by_responder ?? []).reduce(
      (acc, d) => ({
        operator: acc.operator + d.operator,
        manager: acc.manager + d.manager,
        auto_answer: acc.auto_answer + d.auto_answer,
      }),
      { operator: 0, manager: 0, auto_answer: 0 },
    );
  // The history's target when it carries one, else the snapshot's operator block.
  const target = () => {
    const b = vm.balance();
    return (
      op()?.target_seconds ??
      (b.state === 'ready' ? (b.value.operator?.target_response_seconds ?? null) : null)
    );
  };
  return (
    <>
      <SupplyPlot vm={vm} factor="operator" />
      <Plot
        title="Your answer time"
        blurb="How long sessions waited for your answer, per hour; dashed, only while you were present."
        figure={(() => {
          const s = vm.responseStat();
          return s ? `${s.kind === 'median' ? 'median' : 'longest wait now'} ${s.text}` : null;
        })()}
        testId="fleet-plot-operator-latency"
      >
        <Show
          when={op()}
          fallback={<Unavailable feed={vm.operatorHistory()} what="Response latency" />}
        >
          <TimeSeriesChart
            title="Your answer time, the median and the median while present, in minutes"
            series={[
              {
                id: 'p50',
                label: 'Median',
                points: op()!.p50.map(p => ({ t: p.t, v: p.v === null ? null : p.v / 60 })),
                area: true,
              },
              {
                id: 'present',
                label: 'Median while present',
                // The brand colour dashed: told apart from the grey dashed target.
                class: 'text-brand-primary',
                dashed: true,
                points: op()!.present_p50.map(p => ({ t: p.t, v: p.v === null ? null : p.v / 60 })),
              },
            ]}
            span={vm.rangeSpan()}
            format={v => durationFmt(v * 60)}
            formatTime={timeFormat(vm.range())}
            tickSteps={ANSWER_TICK_MINUTES}
            reference={
              target()
                ? { value: target()! / 60, label: `Target ${durationFmt(target()!)}`, dashed: true }
                : null
            }
            testId="fleet-chart-operator-latency"
          />
        </Show>
      </Plot>
      <Plot
        title="Waiting for input"
        blurb="Over the last hour, from the inbox as this page recorded it."
        figure={vm.waitingOnYou() !== null ? `${vm.waitingOnYou()} waiting now` : null}
        testId="fleet-plot-operator-waiting"
      >
        <TimeSeriesChart
          title="Sessions waiting for your input"
          series={[
            { id: 'waiting', label: 'Waiting', points: vm.waitingSeries(), step: true, area: true },
          ]}
          span={vm.span()}
          format={sessionsFmt}
          formatTime={clockTime}
          height={80}
          testId="fleet-chart-operator-waiting"
        />
      </Plot>
      <LossPlot vm={vm} factor="operator" />
      <Plot
        title="Who answered"
        blurb={`Requests answered by you, by the fleet manager and automatically, over ${RANGE_WORDS[vm.range()]}.`}
        testId="fleet-plot-operator-answered"
      >
        <Show
          when={op()}
          fallback={<Unavailable feed={vm.operatorHistory()} what="Who answered" height={48} />}
        >
          <dl class="grid grid-cols-3 gap-2 text-xs" data-testid="fleet-operator-answered">
            <div class="rounded-md bg-surface-inset px-2 py-1.5">
              <dt class="text-[11px] text-secondary">You</dt>
              <dd class="tabular-nums text-heading">{answeredTotal().operator}</dd>
            </div>
            <div class="rounded-md bg-surface-inset px-2 py-1.5">
              <dt class="text-[11px] text-secondary">Fleet manager</dt>
              <dd class="tabular-nums text-heading">{answeredTotal().manager}</dd>
            </div>
            <div class="rounded-md bg-surface-inset px-2 py-1.5">
              <dt class="text-[11px] text-secondary">Automatic</dt>
              <dd class="tabular-nums text-heading">{answeredTotal().auto_answer}</dd>
            </div>
          </dl>
        </Show>
      </Plot>
      <Plot
        title="Attention"
        blurb="Your active minutes per hour by surface, from your own daemon. Only you see it."
        testId="fleet-plot-operator-attention"
      >
        <Unavailable
          feed={{ state: 'unavailable', gap: 'attention' }}
          what="Attention"
          height={48}
        />
      </Plot>
    </>
  );
}

function BacklogView(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const work = createMemo(() => {
    const h = vm.history();
    if (h.state !== 'ready') return null;
    if (h.value.samples.some(s => !Number.isFinite(s.ready) || !Number.isFinite(s.running)))
      return null;
    return {
      ready: h.value.samples.map(s => ({ t: s.t, v: s.ready })),
      running: h.value.samples.map(s => ({ t: s.t, v: s.running })),
      waiting: h.value.samples.map(s => ({ t: s.t, v: s.waiting_on_operator })),
    };
  });
  return (
    <>
      <SupplyPlot vm={vm} factor="backlog" />
      <Plot
        title="Ready and running work"
        blurb="Milestones and issues ready to start, against the sessions running."
        testId="fleet-plot-backlog-work"
      >
        <Show
          when={work()}
          fallback={
            <Unavailable
              feed={
                vm.history().state === 'ready'
                  ? { state: 'unavailable', gap: 'balance-history' }
                  : vm.history()
              }
              what="Ready and running work"
            />
          }
        >
          <TimeSeriesChart
            title="Ready and running work in sessions"
            series={[
              {
                id: 'ready',
                label: work()!.ready.every(p => p.v === 0)
                  ? 'Ready: nothing over the range'
                  : 'Ready',
                points: work()!.ready,
                area: true,
                step: true,
              },
              { id: 'running', label: 'Running', points: work()!.running, step: true },
            ]}
            span={vm.rangeSpan()}
            format={sessionsFmt}
            formatTime={timeFormat(vm.range())}
            testId="fleet-chart-backlog-work"
          />
        </Show>
      </Plot>
      <LossPlot vm={vm} factor="backlog" />
      <Plot
        title="Waiting on you"
        blurb="Specs, plans, inbox items and issues waiting on your decision."
        figure={vm.waitingOnYou() !== null ? `${vm.waitingOnYou()} in the inbox now` : null}
        testId="fleet-plot-backlog-waiting"
      >
        <Show
          when={work()}
          fallback={<Unavailable feed={vm.history()} what="Waiting-on-you history" height={48} />}
        >
          <TimeSeriesChart
            title="Work waiting on you"
            series={[
              { id: 'waiting', label: 'Waiting on you', points: work()!.waiting, step: true },
            ]}
            span={vm.rangeSpan()}
            format={sessionsFmt}
            formatTime={timeFormat(vm.range())}
            height={72}
            testId="fleet-chart-backlog-waiting"
          />
        </Show>
      </Plot>
    </>
  );
}

const INDICATOR_RANGES: IndicatorRange[] = ['1h', '24h'];

/** The indicators' window: the strip's hour, or the day. */
function IndicatorRangeSwitch(props: { vm: FleetPulseVM }): JSX.Element {
  return (
    <Segmented
      label="Indicator window"
      options={INDICATOR_RANGES}
      value={props.vm.indicatorRange()}
      onChange={r => props.vm.setIndicatorRange(r)}
      testId={r => `fleet-indicator-range-${r}`}
    />
  );
}

/** One indicator in detail: its numbers and the window switch over a plot with axes. */
function IndicatorPanel(props: {
  vm: FleetPulseVM;
  id: Indicator;
  title: string;
  figure: JSX.Element;
  note?: string | null;
  children: JSX.Element;
}): JSX.Element {
  return (
    <section
      class="space-y-1"
      data-testid={`fleet-indicator-${props.id}-detail`}
      aria-label={props.title}
    >
      <div class="flex items-baseline gap-3">
        <span class="text-xs text-primary">{props.figure}</span>
        <span class="ml-auto">
          <IndicatorRangeSwitch vm={props.vm} />
        </span>
      </div>
      {props.children}
      <Show when={props.note}>
        <p class="text-[11px] text-muted" data-testid={`fleet-indicator-${props.id}-note`}>
          {props.note}
        </p>
      </Show>
    </section>
  );
}

/**
 * One indicator on the root, compact (the operator, 2026-11-25: "I was
 * imaging the 3 of them sitting side by side"): its name, its number and one
 * line of words over a 32 px chart of the last hour. The tile is a node of
 * the tree: Details opens its area below the row, with the large plot.
 */
function IndicatorTile(props: {
  vm: FleetPulseVM;
  id: Indicator;
  title: string;
  value: JSX.Element;
  detail: JSX.Element;
  chart: JSX.Element;
  /** Why the chart is empty ("collecting since this page opened"), `null` when it has a line. */
  empty?: string | null;
  /**
   * The footer row every tile has: a swatch and a name for each line and
   * rule the chart draws, so the three tiles keep one height.
   */
  legend: JSX.Element;
  /** A control centred in the axis row, between "−1h" and "now" (the CPU's dot pager). */
  pager?: JSX.Element;
}): JSX.Element {
  const open = () => props.vm.path()[0] === props.id;
  // "Came from this tile" (the dialog opened from it): a fill, weaker than
  // open (the brand outline), until another node opens.
  const cameFrom = () => !open() && props.vm.cameFrom() === props.id;
  return (
    <section
      class={`flex min-w-0 flex-col gap-1 rounded-lg px-inset-card py-2 @max-[380px]/indicators:py-1.5 @max-[380px]/indicators:grid @max-[380px]/indicators:grid-cols-2 @max-[380px]/indicators:items-center ${
        open()
          ? 'bg-surface-inset ring-1 ring-brand-primary'
          : cameFrom()
            ? 'bg-surface-hover'
            : 'bg-surface-inset/60'
      }`}
      data-testid={`fleet-indicator-${props.id}`}
      data-focused={open() || cameFrom() ? '' : undefined}
      data-state={open() ? 'open' : cameFrom() ? 'came-from' : undefined}
      aria-label={props.title}
    >
      <div class="min-w-0">
        <div class="flex items-center gap-1">
          <h4 class="truncate text-[11px] font-semibold uppercase tracking-wide text-secondary">
            {props.title}
          </h4>
          <span class="ml-auto">
            <NodeToggle vm={props.vm} level={0} id={props.id} label={`${props.title} details`}>
              Details
            </NodeToggle>
          </span>
        </div>
        <div class="text-lg font-semibold leading-tight text-heading">{props.value}</div>
        <div class="truncate text-[11px] text-secondary">{props.detail}</div>
      </div>
      <div class="min-w-0">
        <div class="relative h-8">
          {props.chart}
          <Show when={props.empty}>
            <span
              class="absolute inset-0 flex items-end justify-center text-center text-[10px] leading-tight text-muted"
              data-testid={`fleet-tile-empty-${props.id}`}
            >
              {props.empty}
            </span>
          </Show>
        </div>
        <div
          class={`mt-0.5 flex h-3 items-center justify-between gap-1 text-[10px] leading-none text-muted ${props.pager ? '' : '@max-[380px]/indicators:hidden'}`}
        >
          <span class="@max-[380px]/indicators:invisible" aria-hidden="true">
            −1h
          </span>
          {props.pager}
          <span class="@max-[380px]/indicators:invisible" aria-hidden="true">
            now
          </span>
        </div>
        {/* An empty chart has no lines to name: the row stays, for the tiles' one height, but empty. */}
        <div
          class={`mt-1 flex flex-wrap items-center gap-x-1.5 gap-y-0.5 text-[10px] leading-tight text-secondary @max-[380px]/indicators:hidden ${props.empty ? 'invisible' : ''}`}
          aria-hidden={props.empty ? 'true' : undefined}
          data-testid={`fleet-tile-legend-${props.id}`}
        >
          {props.legend}
        </div>
      </div>
    </section>
  );
}

/** A chart rule's swatch in a legend or an axis row: dashed for a target, solid for an ideal. */
function RuleSwatch(props: { dashed?: boolean }): JSX.Element {
  return (
    <svg class="mr-0.5 inline-block h-1.5 w-3 align-middle" viewBox="0 0 12 6" aria-hidden="true">
      <line
        x1="0"
        x2="12"
        y1="3"
        y2="3"
        stroke="var(--text-secondary)"
        stroke-width="1.5"
        stroke-dasharray={props.dashed ? '3 2' : undefined}
      />
    </svg>
  );
}

/**
 * Why a tile's chart has no line to read yet: the feed is not reported, or
 * its samples cover less than two minutes (the page only just started
 * recording); `null` once there is a line.
 */
function emptyChart(
  points: ReadonlyArray<{ t: number; v: number | null }>,
  unavailable: boolean,
): string | null {
  if (unavailable) return 'not reported';
  const ts = points.filter(p => p.v !== null).map(p => p.t);
  const covered = ts.length ? Math.max(...ts) - Math.min(...ts) : 0;
  return covered >= 120_000 ? null : 'collecting since this page opened';
}

/**
 * The machines' status under the CPU number, one rule in the dialog: the
 * count in the secondary text colour while every machine is online ("6
 * machines online"), the offline count in the error colour while any is
 * offline ("1 of 6 machines offline"). Status belongs to what needs action;
 * the CPU's own state is in its average's tone above.
 */
function MachinesStatus(props: { online: number; total: number; long?: boolean }): JSX.Element {
  const all = () => props.online === props.total;
  return (
    <span
      class={all() ? 'text-secondary' : 'text-status-error-text'}
      data-testid={props.long ? 'fleet-cpu-executors' : 'fleet-tile-cpu-machines-status'}
    >
      {all()
        ? `${props.total} machine${props.total === 1 ? '' : 's'}${props.long ? ', all online' : ' online'}`
        : `${props.total - props.online} of ${props.total} machines offline`}
    </span>
  );
}

/** One entry of a tile's legend: its swatch and a short name, the full name on hover. */
function LegendItem(props: { swatch: JSX.Element; name: string; title?: string }): JSX.Element {
  return (
    <span class="inline-flex items-center gap-0.5 whitespace-nowrap" title={props.title}>
      {props.swatch}
      {props.name}
    </span>
  );
}

/**
 * The sessions' tile steps 5 minutes (12 steps over the hour): a minute is
 * 3 px at the tile's width, too short to read, and the two lines crossed at
 * every flicker; 5 minutes are the day's own step in the area's plot.
 */
const SESSIONS_TILE_STEP_MS = 300_000;

/** The three indicators side by side, a third of the dialog each; stacked as rows below 380 px. */
function IndicatorRow(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const counts = () => vm.executorCounts();
  const mean = () => vm.cpuNow()?.mean ?? null;
  const sessions = createMemo(() => stepSeries(vm.sessionsSeries(), SESSIONS_TILE_STEP_MS));
  const waiting = createMemo(() => stepSeries(vm.waitingSeries(), SESSIONS_TILE_STEP_MS));
  const streamDown = () => vm.activityState() === 'unavailable';
  // The CPU tile's scale keeps the average and the ideal readable: the
  // hour's highest average (or the ideal) with a quarter's headroom, never
  // below 1.5 ideals; a highest load above it leaves the plot, marked by
  // upright ticks along the top (`clipAbove`), its legend entry's tooltip
  // saying so. The area's plot keeps the full scale.
  const cpuScale = createMemo(() => {
    const avg = Math.max(CPU_TARGET, ...vm.cpuStats().map(c => c.mean ?? 0));
    return Math.max(CPU_TARGET * MAX_LENGTH, Math.ceil((avg * 1.25) / 0.25) * 0.25);
  });
  return (
    <section class="@container/indicators" data-testid="fleet-indicators">
      <div class="grid grid-cols-3 gap-gutter-grid @max-[380px]/indicators:grid-cols-1">
        <IndicatorTile
          vm={vm}
          id="sessions"
          title="Sessions"
          value={
            <>
              {vm.latest()?.activeAgents ?? '–'}
              <span class="text-xs font-normal text-secondary"> working</span>
            </>
          }
          detail={
            <>
              <span class="text-status-waiting-text">{vm.waitingOnYou() ?? '–'} waiting</span>
              <Show when={vm.responseStat()}>
                {st => (
                  <>
                    {' · '}
                    {st().kind === 'median' ? 'answer' : 'oldest'} {st().text}
                  </>
                )}
              </Show>
            </>
          }
          chart={
            <Sparkline
              class="absolute inset-0 h-full w-full text-brand-primary"
              points={sessions()}
              extra={[{ points: waiting(), class: 'text-status-waiting', dashed: true }]}
              span={vm.span()}
              step
              area
              label="Working sessions and those waiting on you, the last hour, 5 minutes a step"
              testId="fleet-tile-chart-sessions"
            />
          }
          empty={emptyChart(vm.sessionsSeries(), streamDown())}
          legend={
            <>
              <LegendItem swatch={<LineSwatch />} name="working" title="Working sessions" />
              <LegendItem
                swatch={<LineSwatch dash="3 2" class="text-status-waiting" />}
                name="waiting"
                title="Sessions waiting on you"
              />
            </>
          }
        />
        <IndicatorTile
          vm={vm}
          id="burn"
          title="Token burn"
          value={
            <>
              {vm.burn()?.rateText ?? '–'}
              <span class="text-xs font-normal text-secondary"> tok/s</span>
            </>
          }
          detail={
            <Show when={vm.burn()} fallback="rate and target not reported">
              {b => (
                <>
                  <Show when={burnGlyph(b().position)}>
                    <span class={STATUS_TEXT_CLASS[b().tone]} aria-hidden="true">
                      {burnGlyph(b().position)}{' '}
                    </span>
                  </Show>
                  {b().percent !== null ? `${b().percent}% of target` : b().detail}
                </>
              )}
            </Show>
          }
          chart={
            <Sparkline
              class="absolute inset-0 h-full w-full text-brand-primary"
              points={vm.burnSeries()}
              span={vm.span()}
              reference={vm.burn()?.target ?? null}
              referenceDashed
              smooth
              label="Tokens per second against the target, the last hour"
              testId="fleet-tile-chart-burn"
            />
          }
          empty={emptyChart(vm.burnSeries(), streamDown())}
          legend={
            <>
              <LegendItem swatch={<LineSwatch />} name="tok/s" title="Tokens per second" />
              <Show when={(vm.burn()?.target ?? 0) > 0}>
                <LegendItem
                  swatch={<RuleSwatch dashed />}
                  name="target"
                  title={`Target ${formatRate(vm.burn()!.target)} tok/s`}
                />
              </Show>
            </>
          }
        />
        <IndicatorTile
          vm={vm}
          id="cpu"
          title="Fleet CPU"
          value={
            <>
              <span
                class={mean() === null ? '' : loadTone(mean()!)}
                data-testid="fleet-tile-cpu-mean"
              >
                {mean() === null ? '–' : fmtLoad(mean()!)}
              </span>
              <span class="text-xs font-normal text-secondary"> average</span>
            </>
          }
          detail={
            <Show when={counts()} fallback="machines not reported">
              {n => <MachinesStatus online={n().online} total={n().total} />}
            </Show>
          }
          empty={
            vm.cpuView() === 'series'
              ? emptyChart(
                  vm.cpuStats().map(c => ({ t: c.t, v: c.mean })),
                  vm.executorCpu().state === 'unavailable',
                )
              : null
          }
          pager={<CpuViewPager vm={vm} />}
          legend={
            <>
              <Show
                when={vm.cpuView() === 'machines'}
                fallback={
                  <For each={CPU_LINES}>
                    {l => (
                      <LegendItem
                        swatch={<LineSwatch width={l.width} opacity={l.opacity} dash={l.dash} />}
                        name={l.short}
                        title={`${l.name} load of the online machines${l.id === 'highest' ? '; upright ticks along the top where it is above this scale' : ''}`}
                      />
                    )}
                  </For>
                }
              >
                <LegendItem
                  swatch={<span class="inline-block h-2 w-1.5 rounded-[1px] bg-brand-primary" />}
                  name="machines"
                  title="Each machine's load now, the most loaded at the left"
                />
              </Show>
              <LegendItem
                swatch={<RuleSwatch />}
                name={`ideal ${fmtLoad(CPU_TARGET)}`}
                title="The ideal load"
              />
            </>
          }
          chart={
            <Show
              when={vm.cpuView() === 'machines' && cpuRows(vm)}
              fallback={
                <CpuLoadChart
                  class="absolute inset-0 h-full w-full text-brand-primary"
                  stats={vm.cpuStats()}
                  span={vm.span()}
                  top={cpuScale()}
                  statusColours={false}
                  clipAbove
                  maxGapMs={vm.cpuMaxGapMs}
                  label={`Fleet CPU load, the last hour: ${vm.cpuWords()}`}
                  testId="fleet-tile-chart-cpu"
                />
              }
            >
              {rows => (
                <CpuBars
                  executors={rows()}
                  height={32}
                  label={`Each machine's CPU now: ${cpuDetail(vm)}`}
                  testId="fleet-tile-cpu-machines"
                />
              )}
            </Show>
          }
        />
      </div>
    </section>
  );
}

/** "Since this page opened": the window's history is a gap, so the plot starts with the page. */
function coverageNote(data: { coverage: string; gap: FleetGap | null }): string | null {
  return data.coverage === 'since-open'
    ? `Since this page opened.${data.gap ? ` ${GAP_NEEDS[data.gap]}` : ''}`
    : null;
}

function SessionsPanel(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const data = () => vm.indicatorActivity();
  const bucket = () => INDICATOR_BUCKET_MS[vm.indicatorRange()];
  const step = () => SESSIONS_STEP_MS[vm.indicatorRange()];
  return (
    <IndicatorPanel
      vm={vm}
      id="sessions"
      title="Sessions"
      note={coverageNote(data())}
      figure={
        <>
          {vm.latest()?.activeAgents ?? '–'} working
          <Show when={vm.waitingOnYou() !== null}>
            {' · '}
            <span class="text-status-waiting-text">{vm.waitingOnYou()} waiting on you</span>
          </Show>
          <Show when={vm.responseStat()}>
            {stat => (
              <>
                {' · '}
                <ResponseIcon kind={stat().kind} />
                {stat().detail}
              </>
            )}
          </Show>
        </>
      }
    >
      <TimeSeriesChart
        title="Working sessions and sessions waiting on you"
        series={[
          {
            id: 'working',
            label: 'Working',
            points: stepSeries(sampleSeries(data().samples, 'activeAgents', bucket()), step()),
            step: true,
            area: true,
          },
          {
            id: 'waiting',
            label: 'Waiting on you',
            points: stepSeries(sampleSeries(data().samples, 'waiting', bucket()), step()),
            step: true,
            dashed: true,
            class: 'text-status-waiting',
          },
        ]}
        span={vm.indicatorSpan()}
        format={sessionsFmt}
        formatTime={timeFormat(vm.indicatorRange())}
        height={96}
        testId="fleet-chart-sessions"
      />
    </IndicatorPanel>
  );
}

function BurnPanel(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const data = () => vm.indicatorActivity();
  const target = () => vm.burn()?.target ?? 0;
  return (
    <IndicatorPanel
      vm={vm}
      id="burn"
      title="Token burn"
      note={coverageNote(data())}
      figure={
        <Show when={vm.burn()} fallback="–">
          {b => (
            <>
              <Show when={burnGlyph(b().position)}>
                <span class={STATUS_TEXT_CLASS[b().tone]} aria-hidden="true">
                  {burnGlyph(b().position)}{' '}
                </span>
              </Show>
              {b().rateText} tok/s · {b().detail}
            </>
          )}
        </Show>
      }
    >
      <TimeSeriesChart
        title="Tokens per second against the target"
        series={[
          {
            id: 'burn',
            label: 'Tokens per second',
            points: sampleSeries(
              data().samples,
              'tokensPerSec',
              INDICATOR_BUCKET_MS[vm.indicatorRange()],
            ),
            smooth: true,
            area: true,
          },
        ]}
        reference={
          target() > 0
            ? { value: target(), label: `Target ${formatRate(target())} tok/s`, dashed: true }
            : null
        }
        span={vm.indicatorSpan()}
        format={v => formatRate(v)}
        formatTime={timeFormat(vm.indicatorRange())}
        height={96}
        testId="fleet-chart-burn"
      />
    </IndicatorPanel>
  );
}

/** A load axis beside a 96 px CPU plot: the scale's top, the ideal and 0 %. */
function LoadAxis(props: { top: number }): JSX.Element {
  return (
    <div
      class="relative h-[96px] text-right text-[10px] tabular-nums text-secondary"
      aria-hidden="true"
    >
      <span class="absolute right-0 top-0 -translate-y-1/3">{fmtLoad(props.top)}</span>
      <span
        class="absolute right-0 -translate-y-1/2"
        style={{ top: `${(1 - CPU_TARGET / props.top) * 100}%` }}
      >
        {fmtLoad(CPU_TARGET)}
      </span>
      <span class="absolute bottom-0 right-0 translate-y-1/3">0%</span>
    </div>
  );
}

/**
 * A CPU chart's scale: the window's highest load rounded up to 25 %, never
 * below 1.5 ideals, so an overloaded fleet is drawn, not pinned to the top.
 */
function cpuTop(highest: number): number {
  return Math.max(CPU_TARGET * MAX_LENGTH, Math.ceil((highest * 1.05) / 0.25) * 0.25);
}

/**
 * The CPU chart's three lines as `CpuLoadChart` draws them in the dialog
 * (`statusColours={false}`): each its own weight, opacity and dash, the same
 * in the plot and in both legends. Status is in the value text, never in a
 * line's colour.
 */
const CPU_LINES = [
  { id: 'average', name: 'Average', short: 'avg', width: 1.5, opacity: 1, dash: undefined },
  { id: 'highest', name: 'Highest', short: 'high', width: 1, opacity: 0.55, dash: undefined },
  { id: 'lowest', name: 'Lowest', short: 'low', width: 1, opacity: 0.55, dash: '2 2' },
] as const;

/** A line's swatch in a legend: its colour class, weight, opacity and dash. */
function LineSwatch(props: {
  width?: number;
  opacity?: number;
  dash?: string | undefined;
  class?: string;
}): JSX.Element {
  return (
    <svg
      class={`inline-block h-2 w-3 flex-none ${props.class ?? 'text-brand-primary'}`}
      viewBox="0 0 12 8"
      aria-hidden="true"
    >
      <line
        x1="0"
        x2="12"
        y1="4"
        y2="4"
        stroke="currentColor"
        stroke-opacity={props.opacity ?? 1}
        stroke-width={props.width ?? 1.5}
        stroke-dasharray={props.dash}
      />
    </svg>
  );
}

/** The Fleet CPU area's legend, above its plot: the three lines and the ideal. */
function CpuLegend(): JSX.Element {
  return (
    <p
      class="flex flex-wrap items-center gap-x-3 gap-y-1 text-[11px] text-secondary"
      data-testid="fleet-cpu-legend"
    >
      <For each={CPU_LINES}>
        {l => (
          <span class="inline-flex items-center gap-1" data-line={l.id}>
            <LineSwatch width={l.width} opacity={l.opacity} dash={l.dash} />
            {l.name}
          </span>
        )}
      </For>
      <span class="inline-flex items-center gap-1">
        <RuleSwatch />
        Ideal {fmtLoad(CPU_TARGET)}
      </span>
    </p>
  );
}

/** The fleet CPU in detail: the tile's three loads over the window, with a load axis and times. */
function CpuPanel(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const data = () => vm.indicatorCpu();
  const now = () => vm.cpuNow();
  const counts = () => vm.executorCounts();
  const span = () => vm.indicatorSpan();
  // The machines' scale: the highest machine's load now, rounded up, never below 1.5 ideals.
  const machinesTop = createMemo(() => {
    const rows = cpuRows(vm) ?? [];
    return cpuTop(Math.max(0, ...rows.filter(r => r.online).map(r => cpuDemand(r).demand)));
  });
  // The scale grows to the window's highest load (to the next 25 %), never below 1.5 ideals.
  const top = createMemo(() => cpuTop(Math.max(0, ...data().samples.map(s => s.max ?? 0))));
  const recent = () =>
    data()
      .samples.filter(s => s.mean !== null)
      .slice(-12);
  return (
    <IndicatorPanel
      vm={vm}
      id="cpu"
      title="Fleet CPU"
      note={data().samples.length > 0 ? coverageNote(data()) : null}
      figure={
        <>
          <Show when={now()?.mean != null} fallback="CPU –">
            <span class={loadTone(now()!.mean!)}>{fmtLoad(now()!.mean!)} average</span> · highest{' '}
            <span class={loadTone(now()!.max!)}>{fmtLoad(now()!.max!)}</span> · lowest{' '}
            {fmtLoad(now()!.min!)}
          </Show>
          <Show when={counts()}>
            {n => (
              <>
                {' · '}
                <MachinesStatus online={n().online} total={n().total} long />
              </>
            )}
          </Show>
        </>
      }
    >
      <Show when={vm.cpuView() === 'machines'}>
        <Show
          when={cpuRows(vm)}
          fallback={<Unavailable feed={vm.executorCpu()} what="Each machine's CPU" height={96} />}
        >
          {rows => (
            <div class="grid grid-cols-[2.25rem_1fr] gap-x-1.5">
              <LoadAxis top={machinesTop()} />
              <CpuBars
                executors={rows()}
                top={machinesTop()}
                label={`Each machine's CPU now, the most loaded at the left: ${cpuDetail(vm)}`}
                testId="fleet-chart-cpu-machines"
              />
              <span />
              <div
                class="mt-0.5 flex justify-between text-[10px] text-secondary"
                aria-hidden="true"
              >
                <span>most loaded</span>
                <span>least loaded, then offline</span>
              </div>
            </div>
          )}
        </Show>
      </Show>
      <Show
        when={vm.cpuView() === 'series' && data().samples.some(s => s.mean !== null)}
        fallback={
          <Show when={vm.cpuView() === 'series'}>
            <Unavailable feed={vm.executorCpu()} what="Fleet CPU" height={96} />
          </Show>
        }
      >
        <CpuLegend />
        <div class="grid grid-cols-[2.25rem_1fr] gap-x-1.5" aria-hidden="true">
          <LoadAxis top={top()} />
          <div class="relative h-[96px] rounded-sm">
            <CpuLoadChart
              class="absolute inset-0 h-full w-full text-brand-primary"
              stats={data().samples}
              span={span()}
              top={top()}
              statusColours={false}
              maxGapMs={
                vm.indicatorRange() === '24h' ? 3 * INDICATOR_BUCKET_MS['24h'] : vm.cpuMaxGapMs
              }
              label={`Fleet CPU load: ${vm.cpuWords()}`}
              testId="fleet-chart-cpu"
            />
          </div>
          <span />
          <div class="mt-0.5 flex justify-between text-[10px] tabular-nums text-secondary">
            <span>{timeFormat(vm.indicatorRange())(span().from)}</span>
            <span>{timeFormat(vm.indicatorRange())((span().from + span().to) / 2)}</span>
            <span>{timeFormat(vm.indicatorRange())(span().to)}</span>
          </div>
        </div>
        <table class="sr-only">
          <caption>Fleet CPU load, the latest samples</caption>
          <thead>
            <tr>
              <th>Time</th>
              <th>Average</th>
              <th>Highest</th>
              <th>Lowest</th>
            </tr>
          </thead>
          <tbody>
            <For each={recent()}>
              {r => (
                <tr>
                  <td>{clockTime(r.t)}</td>
                  <td>{fmtLoad(r.mean!)}</td>
                  <td>{r.max === null ? '–' : fmtLoad(r.max)}</td>
                  <td>{r.min === null ? '–' : fmtLoad(r.min)}</td>
                </tr>
              )}
            </For>
          </tbody>
        </table>
      </Show>
    </IndicatorPanel>
  );
}

/** A remedy: its summary line, a button to its `href`, the first of a list highlighted. */
function RemedyRow(props: {
  vm: FleetPulseVM;
  remedy: RemedySummary;
  first: boolean;
}): JSX.Element {
  const r = () => props.remedy;
  return (
    <li>
      <button
        type="button"
        class={`flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active disabled:cursor-default ${
          props.first
            ? 'bg-brand-primary/15 font-medium text-heading hover:bg-brand-primary/25'
            : 'text-primary hover:bg-surface-hover'
        }`}
        disabled={!r().href}
        onClick={() => props.vm.runRemedy(r())}
        data-testid="fleet-remedy"
        data-kind={r().kind}
      >
        <span class="min-w-0 flex-1 text-pretty">{r().summary}</span>
        {/* A remedy goes somewhere: an arrow, never a node's disclosure chevron. */}
        <Show when={r().href}>
          <span class="flex-none text-secondary" aria-hidden="true">
            →
          </span>
        </Show>
      </button>
    </li>
  );
}

/** The verdict and what would help: "The current bottleneck is …", then the remedies as outcomes. */
function Bottleneck(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  // Three states (Remedies.md § Near the practical limit): at `normal` the
  // offered remedies; at `remedies-left` those still between the fleet and
  // the limit, the away-hours one first and no `backlog.unblock` (the
  // operator already gives a full load); at `near-practical-limit` none.
  const state = () => vm.practicalLimit().state;
  const near = () => state() === 'near-practical-limit';
  const items = () => {
    const r = vm.remedies();
    if (r.state !== 'ready' || near()) return [];
    if (state() !== 'remedies-left') return r.value.filter(x => x.kind !== 'release').slice(0, 3);
    return vm.practicalLimit().left.slice(0, 3);
  };
  // A `release.*` remedy stops paying for what goes unused: it does not
  // raise throughput, so it has its own "Going to waste" line, in every
  // state (the operator, 2026-11-25: "Own 'Going to waste' line").
  const release = () => {
    const r = vm.remedies();
    return r.state === 'ready' ? r.value.filter(x => x.kind === 'release').slice(0, 1) : [];
  };
  const reassurance = () => {
    const l = vm.practicalLimit();
    return `The fleet is running close to what's practically possible: the manager already resolves ${Math.round((l.share ?? 0) * 100)}% of blocked sessions on its own, and you've been active ${fmtDuration(l.activeHours * 3600)} over ${SPAN_WORDS[vm.activitySpan()]}.`;
  };
  return (
    <section class="space-y-2" data-testid="fleet-balance" data-state={vm.practicalLimit().state}>
      <Show
        when={vm.headline()}
        fallback={
          <Show
            when={vm.balance().state !== 'loading'}
            fallback={<p class="text-sm text-muted">Reading the balance…</p>}
          >
            <p class="text-sm text-secondary" data-testid="fleet-balance-unavailable">
              {vm.balance().state === 'unavailable'
                ? `The current bottleneck is not measured: ${lowerFirst(GAP_NEEDS.balance)}`
                : 'The current bottleneck is not measured: the balance could not be read.'}
            </p>
          </Show>
        }
      >
        <Show
          when={near()}
          fallback={
            <p
              class="text-[15px] font-semibold leading-snug text-heading text-pretty"
              data-testid="fleet-headline"
            >
              {vm.headline()}
            </p>
          }
        >
          <p
            class="text-[15px] font-semibold leading-snug text-heading text-pretty"
            data-testid="fleet-headline"
          >
            {reassurance()}
          </p>
          <p class="text-xs text-secondary text-pretty" data-testid="fleet-headline-bottleneck">
            {vm.headline()} That is expected at this level of autonomy.
          </p>
        </Show>
      </Show>
      <div data-testid="fleet-remedies">
        <Switch>
          <Match when={vm.remedies().state === 'ready' && items().length === 0}>
            <p
              class={`flex items-center gap-1.5 text-xs ${near() ? 'text-status-success-text' : 'text-secondary'}`}
              data-testid="fleet-remedies-none"
            >
              <Show when={near()}>
                {/* A quiet positive cue: the success check (never colour alone: the words say it). */}
                <svg
                  class="h-3.5 w-3.5 flex-none"
                  viewBox="0 0 16 16"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="1.75"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  aria-hidden="true"
                  data-testid="fleet-remedies-none-check"
                >
                  <path d="m3.5 8.5 3 3 6-7" />
                </svg>
              </Show>
              {near()
                ? 'Nothing to do: this is a healthy load.'
                : 'No remedy would raise throughput now.'}
            </p>
          </Match>
          <Match when={vm.remedies().state === 'ready'}>
            <Show when={state() === 'remedies-left'}>
              <h3 class={`${LABEL} mb-1`} data-testid="fleet-remedies-left">
                What's left before the practical limit
              </h3>
            </Show>
            <ul class="space-y-1">
              <For each={items()}>
                {(r, i) => <RemedyRow vm={vm} remedy={r} first={i() === 0} />}
              </For>
            </ul>
          </Match>
          <Match when={true}>
            <Unavailable feed={vm.remedies()} what="Remedies" height={40} />
          </Match>
        </Switch>
      </div>
      <Show when={release().length > 0}>
        {/* Its own block, a section's gap below the remedies or "Nothing to do". */}
        <div class="pt-2" data-testid="fleet-remedies-waste">
          <h3 class={`${LABEL} mb-1`}>Going to waste</h3>
          <ul class="space-y-1">
            <For each={release()}>{r => <RemedyRow vm={vm} remedy={r} first={false} />}</For>
          </ul>
        </div>
      </Show>
    </section>
  );
}

/** What each capacity reports today, shown where its supply is not measured. */
function proxy(vm: FleetPulseVM, f: Factor): string {
  switch (f) {
    case 'operator': {
      const w = vm.waitingOnYou();
      if (w === null) return 'the inbox is not read';
      return w === 0
        ? 'nothing waiting on you'
        : `${w} waiting, the longest ${fmtDuration(vm.oldestWaitSeconds() ?? 0)}`;
    }
    case 'inference': {
      const a = vm.accounts();
      return a.state === 'ready'
        ? `${a.value.usable} of ${a.value.total} accounts usable${a.value.atLimit ? `, ${a.value.atLimit} at a limit` : ''}${a.value.needsSignIn ? `, ${a.value.needsSignIn} signed out` : ''}`
        : 'accounts not read';
    }
    case 'compute': {
      const n = vm.executorCounts();
      return n ? `${n.online} of ${n.total} machines up` : 'machines not reported';
    }
    case 'backlog': {
      const b = vm.balance();
      return b.state === 'ready'
        ? `${b.value.fleet.work.ready} ready to start`
        : 'ready work not reported';
    }
  }
}

/** The four capacities on one scale, the throughput as a rule, each with its trend; a row drills in. */
function Capacities(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const supply = (f: Factor) => supplyOf(vm.pool(), f);
  const scale = createMemo(() => Math.max(1, ...CAPACITY_ROWS.map(f => supply(f) ?? 0)) * 1.08);
  const history = () => {
    const h = vm.history();
    return h.state === 'ready' ? h.value.samples : null;
  };
  return (
    <section data-testid="fleet-capacities">
      <div class="flex items-baseline justify-between">
        <h3 class={LABEL}>Capacity now</h3>
        <span class="text-[10px] text-muted">sustainable sessions · trend over {vm.range()}</span>
      </div>
      {/* The bars' key next to them, above the rows: an open drill-down never pushes it away. */}
      <Show when={vm.pool()}>
        {p => (
          <p class="mb-1 px-1.5 text-[11px] text-secondary" data-testid="fleet-capacity-key">
            The rule is what runs ({fmtSessions(p().throughput)}); a bar past it is spare.
          </p>
        )}
      </Show>
      <div
        class={vm.pool() ? '' : 'mt-1.5'}
        role="list"
        aria-label="You, inference, machines and ready work in sustainable sessions"
      >
        <For each={CAPACITY_ROWS}>
          {f => {
            const v = () => supply(f);
            const limiting = () => (vm.pool() ? binds(vm.pool()!.state, f) : false);
            const open = () => vm.path()[1] === `factor:${f}`;
            return (
              <div role="listitem">
                <button
                  type="button"
                  class={`grid w-full grid-cols-[5rem_1fr_2.25rem_4.5rem_0.75rem] items-center gap-2 px-1.5 py-1 text-left ${nodeRowClass(open())}`}
                  onClick={() => vm.toggleNode(1, `factor:${f}`)}
                  aria-expanded={open()}
                  data-node={`factor:${f}`}
                  aria-label={`${CAPACITY_NAME[f]}: ${v() === null ? proxy(vm, f) : `${fmtSessions(v()!)} sessions`}${limiting() ? ', the bottleneck' : ''}. Show the details of ${CAPACITY_NAME[f]}`}
                  data-testid={`fleet-factor-${f}`}
                  data-binding={limiting() ? '' : undefined}
                >
                  <span
                    class={`text-xs ${limiting() ? 'font-semibold text-heading' : 'text-primary'}`}
                  >
                    {CAPACITY_NAME[f]}
                  </span>
                  <span class="relative h-3.5">
                    <Show
                      when={v() !== null}
                      fallback={
                        <span class="flex h-full items-center truncate rounded-sm border border-dashed border-bdr-subtle px-1.5 text-[10px] text-muted">
                          {proxy(vm, f)}
                        </span>
                      }
                    >
                      <span
                        class={`absolute inset-y-0 left-0 rounded-sm ${limiting() ? 'bg-brand-primary' : 'bg-brand-primary/35'}`}
                        style={{ width: `${(v()! / scale()) * 100}%` }}
                      />
                      <span
                        class="absolute -inset-y-0.5 w-px bg-text-heading"
                        style={{ left: `${((vm.pool()?.throughput ?? 0) / scale()) * 100}%` }}
                        aria-hidden="true"
                      />
                    </Show>
                  </span>
                  <span class="text-right text-xs font-semibold tabular-nums text-heading">
                    {v() === null ? '' : fmtSessions(v()!)}
                  </span>
                  <span class="relative block h-3.5">
                    <Show when={history()}>
                      {h => (
                        <Sparkline
                          class={`absolute inset-0 h-full w-full ${limiting() ? 'text-brand-primary' : 'text-secondary'}`}
                          points={h().map(s => ({
                            t: s.t,
                            v: (s[f] as number | undefined) ?? null,
                          }))}
                          span={vm.rangeSpan()}
                          label={`${CAPACITY_NAME[f]} over the last ${vm.range()}`}
                        />
                      )}
                    </Show>
                  </span>
                  <Chevron open={open()} />
                </button>
                <Show when={open()}>
                  <NodeArea
                    vm={vm}
                    level={1}
                    id={`factor:${f}`}
                    title={`${CAPACITY_NAME[f]} in detail`}
                  >
                    <FactorDrill vm={vm} factor={f} />
                  </NodeArea>
                </Show>
              </div>
            );
          }}
        </For>
      </div>
      <OtherPools vm={vm} />
    </section>
  );
}

/**
 * Pools of their own in deficit (sessions that need macOS), in the
 * verdict's grammar: a bottleneck, so with the capacities, not the waste.
 */
function OtherPools(props: { vm: FleetPulseVM }): JSX.Element {
  const pools = createMemo(() => {
    const b = props.vm.balance();
    return (b.state === 'ready' ? b.value.pools : [])
      .filter(
        p =>
          p.pool !== 'any' &&
          p.state !== 'balanced' &&
          p.state !== 'unknown' &&
          (p.deficit_sessions ?? 0) > 0,
      )
      .sort((a, b) => (b.deficit_sessions ?? 0) - (a.deficit_sessions ?? 0))
      .slice(0, 2);
  });
  return (
    <For each={pools()}>
      {p => (
        <p class="mt-1.5 px-1.5 text-xs text-primary text-pretty" data-testid="fleet-other-pool">
          Sessions that need {p.label}: the bottleneck is {bottleneckNames(p.state)};{' '}
          {fmtSessions(p.throughput)} can run,{' '}
          {fmtSessions(p.throughput + (p.deficit_sessions ?? 0))} could without{' '}
          {p.state.includes('+') ? 'them' : 'it'}.
        </p>
      )}
    </For>
  );
}

/** What goes to waste: the perishable surplus and the away hours' unused capacity, the list the row's summary is made of. */
function Waste(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const snapshot = () => {
    const b = vm.balance();
    return b.state === 'ready' ? b.value : null;
  };
  const lines = () => wasteLines(snapshot(), vm.now());
  return (
    <section data-testid="fleet-waste">
      <h3 class={`${LABEL} mb-1`}>Going to waste</h3>
      <Show
        when={snapshot()}
        fallback={<p class="text-xs text-muted">Not measured: {lowerFirst(GAP_NEEDS.balance)}</p>}
      >
        <Show
          when={lines().length > 0}
          fallback={<p class="text-xs text-secondary">Nothing is going to waste.</p>}
        >
          <For each={lines()}>
            {line => (
              <p
                class="flex items-center gap-1.5 text-xs text-status-waiting-text"
                data-testid="fleet-waste-line"
              >
                <span aria-hidden="true">⚠</span>
                {line.text}
              </p>
            )}
          </For>
        </Show>
      </Show>
    </section>
  );
}

/** The bottleneck's changes over the range, latest first: a change counts when it held 15 minutes. */
export function bottleneckChanges(
  samples: readonly BalanceSample[],
  limit = 3,
): Array<{ t: number; state: string }> {
  const out: Array<{ t: number; state: string }> = [];
  let prev: string | null = null;
  const step = (samples[1]?.t ?? 0) - (samples[0]?.t ?? 0);
  const hold = step > 0 ? Math.max(1, Math.round(900_000 / step)) : 1;
  for (let i = 0; i < samples.length; i++) {
    const s = samples[i]!;
    if (!samples.slice(i, i + hold).every(n => n.state === s.state)) continue;
    if (prev !== null && s.state !== prev) out.push({ t: s.t, state: s.state });
    prev = s.state;
  }
  return out.reverse().slice(0, limit);
}

function Changes(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const samples = () => {
    const h = vm.history();
    return h.state === 'ready' ? h.value.samples : null;
  };
  const changes = createMemo(() => bottleneckChanges(samples() ?? []));
  const words = (state: string) =>
    state === 'balanced'
      ? 'no bottleneck: balanced'
      : `the bottleneck became ${bottleneckNames(state)}`;
  return (
    <section data-testid="fleet-changes">
      <p class="mb-1 text-[11px] text-secondary">Over the last {vm.range()}</p>
      <Show
        when={samples()}
        fallback={<Unavailable feed={vm.history()} what="The bottleneck over time" height={40} />}
      >
        <Show
          when={changes().length > 0}
          fallback={<p class="text-xs text-secondary">The same bottleneck throughout.</p>}
        >
          <ul class="space-y-0.5">
            <For each={changes()}>
              {c => (
                <li class="flex gap-2 text-xs" data-testid="fleet-change">
                  <span class="w-16 flex-none whitespace-nowrap tabular-nums text-muted">
                    {clockTime(c.t)}
                  </span>
                  <span class="text-primary">{words(c.state)}</span>
                </li>
              )}
            </For>
          </ul>
        </Show>
      </Show>
    </section>
  );
}

/**
 * The CPU indicator's two views as a dot pager (the operator, 2026-11-25:
 * "simple dot-like pickers"), centred in the tile's axis row so it adds no
 * height: the fleet over time, or each machine now, each view named in its
 * tooltip. Each dot's target reaches 24 px beyond its 8 px. The choice is
 * the user's `ui.fleet.cpuView`.
 */
function CpuViewPager(props: { vm: FleetPulseVM }): JSX.Element {
  const views: Array<[FleetCpuView, string]> = [
    ['series', 'Over time'],
    ['machines', 'Each machine now'],
  ];
  return (
    <div role="radiogroup" aria-label="Fleet CPU view" class="flex items-center gap-2">
      <For each={views}>
        {([id, label]) => (
          <button
            type="button"
            role="radio"
            aria-checked={props.vm.cpuView() === id}
            aria-label={label}
            title={label}
            class="relative flex h-3 w-3 items-center justify-center rounded-full before:absolute before:-inset-1.5 before:content-[''] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
            onClick={() => props.vm.setCpuView(id)}
            data-testid={`fleet-cpu-view-${id}`}
          >
            <span
              class={`block h-2 w-2 rounded-full ${
                props.vm.cpuView() === id
                  ? 'bg-brand-primary'
                  : 'border border-text-secondary hover:bg-surface-hover'
              }`}
            />
          </button>
        )}
      </For>
    </div>
  );
}

const SURFACE_NAME: Record<string, string> = {
  inbox: 'Inbox',
  session: 'Sessions',
  review: 'Review',
  spec: 'Specs',
  manager: 'Manager',
  fleet: 'Fleet',
  launcher: 'Launcher',
  settings: 'Settings',
  voice: 'Voice',
  other: 'Other',
};

/** One lane of the activity: a label, a cell per bucket of the span, and a total at the right. */
function ActivityLane(props: {
  label: string;
  cells: number[];
  value: (t: number) => number | null;
  max: number;
  total: string;
  tone?: string;
  testId: string;
}): JSX.Element {
  return (
    <div class="grid grid-cols-[5.5rem_1fr_3rem] items-center gap-2" data-testid={props.testId}>
      <span class="text-[11px] text-secondary">{props.label}</span>
      <div class={`flex h-3 ${props.cells.length > 40 ? '' : 'gap-px'}`} aria-hidden="true">
        <For each={props.cells}>
          {t => {
            const v = () => props.value(t);
            return (
              <span
                class={`h-full flex-1 ${props.cells.length > 40 ? '' : 'rounded-[2px]'} ${v() === null ? 'bg-transparent' : (props.tone ?? 'bg-brand-primary')}`}
                style={{
                  opacity:
                    v() === null
                      ? 1
                      : String(0.1 + 0.9 * Math.min(1, (v() ?? 0) / (props.max || 1))),
                }}
              />
            );
          }}
        </For>
      </div>
      <span class="text-right text-[11px] tabular-nums text-primary">{props.total}</span>
    </div>
  );
}

const SPAN_WORDS: Record<ActivitySpan, string> = {
  '24h': 'the last 24 h',
  '7d': 'the last 7 days',
  '30d': 'the last 30 days',
};
/** Each span's cells: an hour over a day, two hours over a week, a day over a month. */
const SPAN_CELL_MS: Record<ActivitySpan, number> = {
  '24h': 3_600_000,
  '7d': 2 * 3_600_000,
  '30d': 86_400_000,
};

/** The operator's reads over the span, summed: the same sums the `ah_operator_*` metrics export. */
function useOperatorTotals(vm: FleetPulseVM) {
  const to = () => vm.indicatorSpan().to + 1;
  const from = () => to() - RANGE_MS[vm.activitySpan()];
  const att = () => {
    const a = vm.spanAttention();
    return a.state === 'ready' ? a.value : null;
  };
  const responses = () => {
    const r = vm.spanResponses();
    return r.state === 'ready' ? r.value : null;
  };
  return {
    from,
    to,
    att,
    responses,
    attention: (start: number) => (att() ? sumAttention(att()!, start, to()) : null),
    answers: (start: number) => (responses() ? sumResponses(responses()!, start, to()) : null),
    median: () => {
      const t = vm.responseTimes();
      return t.state === 'ready' && t.value.median_seconds !== null
        ? fmtDuration(t.value.median_seconds)
        : null;
    },
    /** The median's line: "median 4m", or "no answers in the last 24h" when its window holds none. */
    medianLine: () => {
      const t = vm.responseTimes();
      if (t.state !== 'ready') return null;
      return t.value.median_seconds !== null
        ? `median ${fmtDuration(t.value.median_seconds)}`
        : `no answers in the last ${fmtDuration(t.value.window_seconds)}`;
    },
  };
}

/** "Resolved without you": the answers the manager or an automatic answer gave, compact. */
function withoutYou(r: { answers: number; forYou: number } | null): string | null {
  return r ? fmtCount(r.forYou) : null;
}

/** Their share of all answered items: "42% of answers". */
function withoutYouShare(r: { answers: number; forYou: number } | null): string | null {
  const all = r ? r.answers + r.forYou : 0;
  return r && all ? `${Math.round((r.forYou / all) * 100)}% of answers` : null;
}

const ACTIVITY_SPANS: ActivitySpan[] = ['24h', '7d', '30d'];

/**
 * The operator's activity over the span (the operator, 2026-11-25: "the
 * operator activity timeline below the 3 indicators", "the span for operator
 * activity should cover the last week by default"): lanes of when you were
 * active, the sessions waiting on you, your answers and where your time went
 * by surface; then every number, today and over the span. Each part shows
 * its unavailable state while its read (G1, G7, G8, G9) is a gap.
 */
function OperatorActivity(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const t = useOperatorTotals(vm);
  const cellMs = () => SPAN_CELL_MS[vm.activitySpan()];
  const cells = createMemo(() => {
    const end = Math.floor(t.to() / cellMs()) * cellMs();
    const n = Math.round(RANGE_MS[vm.activitySpan()] / cellMs());
    return Array.from({ length: n }, (_, i) => end - (n - 1 - i) * cellMs());
  });
  const inCell = (stepT: number, cell: number) => stepT >= cell && stepT < cell + cellMs();
  const active = (cell: number) => {
    const a = t.att();
    if (!a) return null;
    return a.steps
      .filter(s => inCell(s.t, cell))
      .reduce((n, s) => n + s.surfaces.reduce((m, x) => m + x.active_seconds, 0), 0);
  };
  const answersIn = (cell: number) => {
    const r = t.responses();
    if (!r) return null;
    return r.by_responder.filter(b => inCell(b.t, cell)).reduce((n, b) => n + b.operator, 0);
  };
  const maxAnswers = createMemo(() => Math.max(1, ...cells().map(c => answersIn(c) ?? 0)));
  const surfaces = createMemo(() =>
    t.att()
      ? surfaceHours(t.att()!, t.from(), t.to())
          .slice(0, 3)
          .map(s => {
            const byCell = new Map<number, number>();
            for (const [st, v] of s.byStep) {
              const c = Math.floor(st / cellMs()) * cellMs();
              byCell.set(c, (byCell.get(c) ?? 0) + v);
            }
            return { ...s, byCell };
          })
      : [],
  );
  const maxSurface = createMemo(() =>
    Math.max(1, ...surfaces().flatMap(s => [...s.byCell.values()])),
  );
  const spanTotals = createMemo(() => t.attention(t.from()));
  const waiting = createMemo(() => {
    const d = vm.spanActivity();
    const samples = d.state === 'ready' ? d.value : vm.indicatorActivity().samples;
    return sampleSeries(
      bucketActivity(samples, Math.min(cellMs(), 3_600_000)),
      'waiting',
      Math.min(cellMs(), 3_600_000),
    );
  });
  const ticks = () => [t.from(), (t.from() + t.to()) / 2, t.to()];
  const tickLabel = (x: number) => (vm.activitySpan() === '24h' ? clockTime(x) : dayTime(x));
  return (
    <div class="space-y-3" data-testid="fleet-operator-activity">
      <div class="flex items-center justify-between">
        <span class="text-[11px] text-secondary">{SPAN_WORDS[vm.activitySpan()]}</span>
        <Segmented
          label="Activity span"
          options={ACTIVITY_SPANS}
          value={vm.activitySpan()}
          onChange={span => vm.setActivitySpan(span)}
          testId={span => `fleet-activity-span-${span}`}
        />
      </div>
      <div class="space-y-1">
        <Show
          when={t.att()}
          fallback={<Unavailable feed={vm.spanAttention()} what="Your activity" height={32} />}
        >
          <ActivityLane
            label="Active"
            cells={cells()}
            value={active}
            max={cellMs() / 1000}
            total={fmtDuration(spanTotals()?.activeSeconds ?? 0)}
            testId="fleet-activity-active"
          />
        </Show>
        <div
          class="grid grid-cols-[5.5rem_1fr_3rem] items-center gap-2"
          data-testid="fleet-activity-waiting"
        >
          <span class="text-[11px] text-secondary">Waiting on you</span>
          <div class="relative h-5">
            <Sparkline
              class="absolute inset-0 h-full w-full text-status-waiting"
              points={waiting()}
              span={{ from: t.from(), to: t.to() }}
              step
              area
              label={`Sessions waiting on you over ${SPAN_WORDS[vm.activitySpan()]}`}
            />
          </div>
          <span class="text-right text-[11px] tabular-nums text-primary">
            {vm.waitingOnYou() ?? '–'} now
          </span>
        </div>
        <Show
          when={t.responses()}
          fallback={<Unavailable feed={vm.spanResponses()} what="Your answers" height={32} />}
        >
          <div
            class="grid grid-cols-[5.5rem_1fr_3rem] items-center gap-2"
            data-testid="fleet-activity-answers"
          >
            <span class="text-[11px] text-secondary">Your answers</span>
            <div class="flex h-4 items-end" aria-hidden="true">
              <For each={cells()}>
                {c => (
                  <span
                    class="flex-1 bg-brand-primary"
                    style={{ height: `${((answersIn(c) ?? 0) / maxAnswers()) * 100}%` }}
                  />
                )}
              </For>
            </div>
            <span class="text-right text-[11px] tabular-nums text-primary">
              {t.answers(t.from())?.answers ?? 0}
            </span>
          </div>
        </Show>
        <For each={surfaces()}>
          {s => (
            <ActivityLane
              label={SURFACE_NAME[s.surface] ?? s.surface}
              cells={cells()}
              value={c => s.byCell.get(c) ?? 0}
              max={maxSurface()}
              total={fmtDuration(s.total)}
              tone="bg-text-secondary"
              testId={`fleet-activity-surface-${s.surface}`}
            />
          )}
        </For>
        <div
          class="grid grid-cols-[5.5rem_1fr_3rem] gap-2 text-[10px] tabular-nums text-secondary"
          aria-hidden="true"
        >
          <span />
          <div class="flex justify-between">
            <For each={ticks()}>{x => <span>{tickLabel(x)}</span>}</For>
          </div>
          <span />
        </div>
      </div>
      <OperatorNumbers vm={vm} />
    </div>
  );
}

/**
 * Every operator number, today and over the span: what you put in and took
 * out of Agent Harbor, the same sums the `ah_operator_*` metrics export
 * (Fleet-Observability.md § 5.2; the operator, 2026-11-25: "vanity metrics
 * such as how much input the operator provider or how much words we've
 * estimated to have been read").
 */
function OperatorNumbers(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const t = useOperatorTotals(vm);
  const today = () => vm.todayStart();
  const cells = createMemo(() => {
    const aT = t.attention(today());
    const aS = t.attention(t.from());
    const rT = t.answers(today());
    const rS = t.answers(t.from());
    const p = vm.policies();
    return [
      {
        id: 'active',
        label: 'Active time',
        today: aT && fmtDuration(aT.activeSeconds),
        span: aS && fmtDuration(aS.activeSeconds),
        feed: vm.spanAttention(),
      },
      {
        id: 'input',
        label: 'Typed or dictated',
        today: aT && `${fmtCount(aT.characters)} chars`,
        span: aS && `${fmtCount(aS.characters)} chars`,
        feed: vm.spanAttention(),
      },
      {
        id: 'read',
        label: aS?.gaze ? 'Read (est., gaze)' : 'Read (est.)',
        today: aT && `${fmtCount(aT.wordsRead)} words`,
        span: aS && `${fmtCount(aS.wordsRead)} words`,
        feed: vm.spanAttention(),
      },
      {
        id: 'answers',
        label: 'Your answers',
        today: rT && fmtCount(rT.answers),
        span: rS && fmtCount(rS.answers),
        feed: vm.spanResponses(),
      },
      {
        id: 'without-you',
        label: 'Resolved without you',
        today: rT && [withoutYou(rT), withoutYouShare(rT)].filter(Boolean).join(' · '),
        span: rS && [withoutYou(rS), withoutYouShare(rS)].filter(Boolean).join(' · '),
        feed: vm.spanResponses(),
      },
      {
        id: 'median',
        label: 'Median answer, 24 h',
        today: t.median(),
        span: null,
        feed: vm.responseTimes(),
      },
      {
        id: 'policies',
        label: 'Policies codified',
        today: p.today.state === 'ready' ? String(p.today.value.count) : null,
        span: p.span.state === 'ready' ? String(p.span.value.count) : null,
        feed: p.span,
      },
    ];
  });
  return (
    <div
      class="grid grid-cols-4 gap-gutter-grid"
      role="list"
      aria-label="Your numbers, today and over the span"
      data-testid="fleet-operator-numbers"
    >
      <For each={cells()}>
        {c => (
          <div
            role="listitem"
            class="rounded-md bg-surface-inset px-inset-card py-1.5"
            data-testid={`fleet-number-${c.id}`}
            data-state={c.today === null && c.span === null ? 'unavailable' : 'ready'}
            title={
              c.today === null && c.span === null && c.feed.state === 'unavailable'
                ? GAP_NEEDS[c.feed.gap]
                : undefined
            }
          >
            <div class="truncate text-[10px] text-secondary">{c.label}</div>
            <div class="text-sm font-semibold tabular-nums text-heading">{c.today ?? '–'}</div>
            <div class="truncate text-[10px] tabular-nums text-muted">
              {c.id === 'median'
                ? 'from the inbox'
                : c.span === null
                  ? 'not reported yet'
                  : `${vm.activitySpan()}: ${c.span}`}
            </div>
          </div>
        )}
      </For>
    </div>
  );
}

const CAPACITY_ROWS: Factor[] = ['operator', 'inference', 'compute', 'backlog'];

/** The tree's node names, for the trail and the areas' headings. */
function nodeLabel(id: string): string {
  const fixed: Record<string, string> = {
    sessions: 'Sessions',
    burn: 'Token burn',
    cpu: 'Fleet CPU',
    answers: 'Your answers',
    'without-you': 'Resolved without you',
    active: 'Active time',
    commits: 'Commits and lines',
    capacity: 'Capacity and waste',
    changes: 'What changed',
  };
  if (fixed[id]) return fixed[id]!;
  const [kind, name] = id.split(':') as [string, string];
  if (kind === 'factor') return CAPACITY_NAME[name as Factor] ?? name;
  return name ?? id;
}

/**
 * A node of the tree of details (Fleet-Summary.md § The dialog → The tree of
 * details): a button that opens its area directly below its row, closing
 * the node open at its level, or closes it.
 */
function NodeToggle(props: {
  vm: FleetPulseVM;
  level: number;
  id: string;
  label: string;
  class?: string;
  children: JSX.Element;
}): JSX.Element {
  const open = () => props.vm.path()[props.level] === props.id;
  return (
    <button
      type="button"
      class={
        props.class ??
        `inline-flex flex-none items-center gap-0.5 rounded px-1.5 py-0.5 text-[11px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
          open()
            ? 'bg-surface-hover text-heading'
            : 'text-secondary hover:bg-surface-hover hover:text-heading'
        }`
      }
      aria-expanded={open()}
      aria-label={props.label}
      onClick={() => props.vm.toggleNode(props.level, props.id)}
      data-node={props.id}
      data-testid={`fleet-node-${props.id}`}
    >
      {props.children}
      <Chevron open={open()} class="text-current" />
    </button>
  );
}

/** The nearest scrolling ancestor of `el` (the dialog's body). */
function scrollParent(el: HTMLElement): HTMLElement | null {
  for (let p = el.parentElement; p; p = p.parentElement) {
    const overflow = getComputedStyle(p).overflowY;
    if (overflow === 'auto' || overflow === 'scroll') return p;
  }
  return null;
}

/**
 * Brings an opened area into view below the sticky trail, with the motion
 * helper's scroll (`ui.motion`): nothing moves when the opener row (the row
 * that owns the area, keeping its open fill in view) and the whole area
 * already show; else the opener row scrolls to just below the trail, so
 * the scroll edge is always a row's boundary, never a line cut in half. The
 * trail's height is measured, after layout, whichever element holds the
 * focus and in every browser, and once the dialog's height has settled
 * (its size animation, `animateSize`): the scroll reads the final geometry
 * and follows the growth instead of racing it.
 */
function revealBelowTrail(area: HTMLElement | undefined, row: HTMLElement | null): void {
  if (!area) return;
  const run = () => {
    const scroller = scrollParent(area);
    if (!scroller) return;
    const box = scroller.getBoundingClientRect();
    const trail =
      scroller.querySelector('[data-testid="fleet-trail"]')?.getBoundingClientRect().height ?? 0;
    const top = box.top + trail;
    const r = area.getBoundingClientRect();
    const target = row ?? area;
    if (target.getBoundingClientRect().top >= top && r.bottom <= box.bottom) return;
    target.style.scrollMarginTop = `${trail}px`;
    scrollIntoView(target, { block: 'start' });
  };
  afterSizeSettles(area, run);
}

/** Moves the focus to node `id`'s button (after its area closed). */
function focusNode(id: string | undefined): void {
  if (!id) return;
  queueMicrotask(() =>
    (document.querySelector(`[data-node="${CSS.escape(id)}"]`) as HTMLElement | null)?.focus(),
  );
}

/** Closes the node open at `level` and below, its button taking the focus back. */
function closeAt(vm: FleetPulseVM, level: number): void {
  const id = vm.path()[level];
  vm.closeNode(level);
  focusNode(id);
}

/**
 * An open node's area: full width below its row, pushing what follows down.
 * Opened by the user, its heading takes the focus; opened by the user or a
 * deep link, the deepest area scrolls fully into view below the trail.
 *
 * Level 0 is framed by the structural hairline; a level-1 area inside it is
 * a fill step with no frame of its own. A root row's area is `headless`:
 * the row above is its header (no second title, no second ×).
 */
function NodeArea(props: {
  vm: FleetPulseVM;
  level: number;
  id: string;
  title: string;
  headless?: boolean;
  /** The row that owns the area, scrolled to below the trail (default: the node's button). */
  opener?: () => HTMLElement | null | undefined;
  children: JSX.Element;
}): JSX.Element {
  let area: HTMLElement | undefined;
  let heading: HTMLHeadingElement | undefined;
  onMount(() => {
    const p = props.vm.path();
    // A deep link mounts its whole path at once: only the deepest scrolls.
    if (p[p.length - 1] !== props.id) return;
    if (props.vm.userOpened() === props.id) heading?.focus({ preventScroll: true });
    revealBelowTrail(
      area,
      props.opener?.() ??
        document.querySelector<HTMLElement>(`[data-node="${CSS.escape(props.id)}"]`),
    );
  });
  return (
    <Show
      when={!props.headless}
      fallback={
        <div
          ref={el => (area = el)}
          class="space-y-3 px-inset-card pb-3 pt-2"
          role="region"
          data-testid={`fleet-area-${props.id}`}
          data-level={props.level}
          aria-label={props.title}
        >
          {props.children}
        </div>
      }
    >
      <section
        ref={el => (area = el)}
        class={`${
          props.level > 0
            ? 'mt-1 rounded-md bg-surface-inset px-1.5 py-2'
            : 'rounded-lg border border-bdr bg-surface-inset/30 px-inset-card py-2.5'
        }`}
        data-testid={`fleet-area-${props.id}`}
        data-level={props.level}
        aria-label={props.title}
      >
        <div class="mb-2 flex items-center gap-2">
          <h4
            ref={heading}
            tabindex="-1"
            class="text-[13px] font-semibold text-heading focus:outline-none"
          >
            {props.title}
          </h4>
          <button
            type="button"
            class="ml-auto rounded px-1.5 text-sm leading-none text-muted hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
            aria-label={`Close ${props.title}`}
            onClick={() => closeAt(props.vm, props.level)}
            data-testid={`fleet-area-close-${props.id}`}
          >
            ×
          </button>
        </div>
        <div class="space-y-3">{props.children}</div>
      </section>
    </Show>
  );
}

/** The open path as breadcrumbs, each closing what is open below it, and Collapse all. */
function TreeTrail(props: { vm: FleetPulseVM }): JSX.Element {
  return (
    <Show when={props.vm.path().length > 0}>
      <nav
        class="sticky -top-4 z-10 -mx-5 -mt-4 flex items-center gap-1 bg-surface-popup px-5 py-2 text-[11px]"
        aria-label="Open details"
        data-testid="fleet-trail"
      >
        <button
          type="button"
          class="text-secondary hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
          onClick={() => closeAt(props.vm, 0)}
        >
          Fleet
        </button>
        <For each={props.vm.path()}>
          {(id, i) => (
            <>
              <span class="text-muted" aria-hidden="true">
                ›
              </span>
              <button
                type="button"
                class={`focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
                  i() === props.vm.path().length - 1
                    ? 'font-semibold text-heading'
                    : 'text-secondary hover:text-heading'
                }`}
                onClick={() => closeAt(props.vm, i() + 1)}
              >
                {nodeLabel(id)}
              </button>
            </>
          )}
        </For>
        <button
          type="button"
          class="ml-auto text-secondary hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
          onClick={() => closeAt(props.vm, 0)}
          data-testid="fleet-collapse-all"
        >
          Collapse all
        </button>
      </nav>
    </Show>
  );
}

/** A factor's drill-down, opened under its capacity row. */
function FactorDrill(props: { vm: FleetPulseVM; factor: Factor }): JSX.Element {
  const vm = props.vm;
  const f = () => props.factor;
  return (
    <>
      <div class="flex items-center justify-between gap-3">
        <p class="text-xs text-secondary">
          {FACTOR_BLURB[f()]}
          <Show when={vm.pool()}>
            {' '}
            {supplyOf(vm.pool(), f()) === null
              ? 'Not measured yet.'
              : `Now ${fmtSessions(supplyOf(vm.pool(), f())!)} sessions${binds(vm.pool()!.state, f()) ? ': the bottleneck.' : '.'}`}
          </Show>
        </p>
        <RangeSwitch vm={vm} />
      </div>
      <Switch>
        <Match when={f() === 'compute'}>
          <ComputeView vm={vm} />
        </Match>
        <Match when={f() === 'inference'}>
          <InferenceView vm={vm} />
        </Match>
        <Match when={f() === 'backlog'}>
          <BacklogView vm={vm} />
        </Match>
        <Match when={f() === 'operator'}>
          <OperatorView vm={vm} />
        </Match>
      </Switch>
    </>
  );
}

const usd = (v: number) =>
  `$${v >= 1000 ? `${(v / 1000).toFixed(1).replace(/\.0$/, '')}k` : v.toFixed(v >= 100 ? 0 : 2)}`;

/** Token burn in detail: each model's rate, share, cache hits, billing and API-rate equivalent. */
function BurnDetail(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const rows = () => {
    const f = vm.tokensByModel();
    return f.state === 'ready' ? f.value.models : null;
  };
  const cost = () => {
    const f = vm.tokensByModel();
    return f.state === 'ready' ? f.value.subscription_cost_usd : null;
  };
  const total = (m: ModelUsage) =>
    m.input_tokens + m.output_tokens + m.cache_read_tokens + m.cache_write_tokens;
  const all = createMemo(() => (rows() ?? []).reduce((a, m) => a + total(m), 0) || 1);
  const subscriptionUsd = createMemo(() =>
    (rows() ?? [])
      .filter(m => m.billing === 'subscription')
      .reduce((a, m) => a + (m.api_rate_equivalent_usd ?? 0), 0),
  );
  return (
    <Show
      when={rows()}
      fallback={<Unavailable feed={vm.tokensByModel()} what="Tokens per model" height={48} />}
    >
      {list => (
        <>
          {/* The operator, 2026-11-25: "many users do care just exactly how much
              their subscription is saving them". */}
          <Show
            when={cost() !== null}
            fallback={
              <p class="text-xs text-secondary" data-testid="fleet-burn-equivalent">
                Over {SPAN_WORDS[vm.activitySpan()]}, your subscriptions served tokens worth{' '}
                <span class="font-semibold text-heading">{usd(subscriptionUsd())}</span> at API
                rates. What they cost is not recorded, so the saving is unknown.
              </p>
            }
          >
            <p class="text-sm text-primary" data-testid="fleet-burn-savings">
              Your subscriptions saved{' '}
              <span class="font-semibold text-status-success-text">
                {usd(Math.max(0, subscriptionUsd() - cost()!))}
              </span>{' '}
              vs API rates over {SPAN_WORDS[vm.activitySpan()]}.
            </p>
            <p class="text-[11px] text-secondary" data-testid="fleet-burn-equivalent">
              Your subscription models' tokens were worth {usd(subscriptionUsd())} at API rates; the
              subscriptions cost {usd(cost()!)} over the same days (their prices, prorated).
            </p>
          </Show>
          <table class="w-full text-xs" data-testid="fleet-burn-models">
            <thead>
              <tr class="text-left text-[10px] text-secondary">
                <th class="py-1 font-normal">Model</th>
                <th class="py-1 font-normal">Share of tokens</th>
                <th class="py-1 text-right font-normal">tok/s now</th>
                <th class="py-1 text-right font-normal">Cache hits</th>
                <th class="py-1 pl-3 font-normal">Paid by</th>
                <th class="py-1 text-right font-normal">At API rates</th>
              </tr>
            </thead>
            <tbody>
              <For each={list()}>
                {m => {
                  const share = () => total(m) / all();
                  const inputs = m.input_tokens + m.cache_read_tokens + m.cache_write_tokens;
                  return (
                    <tr class="border-t border-bdr-subtle" data-model={m.model}>
                      <td class="py-1 text-primary">{m.model}</td>
                      <td class="py-1">
                        <span class="flex items-center gap-1.5">
                          <span class="h-1.5 w-16 rounded-sm bg-surface-hover">
                            <span
                              class="block h-full rounded-sm bg-brand-primary"
                              style={{ width: `${share() * 100}%` }}
                            />
                          </span>
                          <span class="tabular-nums text-secondary">
                            {Math.round(share() * 100)}%
                          </span>
                        </span>
                      </td>
                      <td class="py-1 text-right tabular-nums text-primary">
                        {formatRate(m.tokens_per_sec_now)}
                      </td>
                      <td class="py-1 text-right tabular-nums text-secondary">
                        {inputs ? `${Math.round((m.cache_read_tokens / inputs) * 100)}%` : '–'}
                      </td>
                      <td class="py-1 pl-3 text-secondary">
                        {m.billing === 'api' ? 'API' : 'subscription'}
                      </td>
                      <td class="py-1 text-right tabular-nums text-primary">
                        {m.api_rate_equivalent_usd === null ? '–' : usd(m.api_rate_equivalent_usd)}
                      </td>
                    </tr>
                  );
                }}
              </For>
            </tbody>
          </table>
        </>
      )}
    </Show>
  );
}

/** Sessions in detail: working and waiting per project and agent, and how long your answers take. */
function SessionsDetail(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const groups = () => {
    const f = vm.sessionsBreakdown();
    return f.state === 'ready' ? f.value.groups : null;
  };
  const hist = () => {
    const f = vm.responseHistogram();
    return f.state === 'ready' ? f.value : null;
  };
  const maxCount = createMemo(() => Math.max(1, ...(hist()?.buckets.map(b => b.count) ?? [])));
  const bucketLabel = (le: number | null, prev: number | null) =>
    le === null ? `> ${fmtDuration(prev ?? 0)}` : `≤ ${fmtDuration(le)}`;
  return (
    <>
      <Show
        when={groups()}
        fallback={
          <Unavailable feed={vm.sessionsBreakdown()} what="Sessions per project" height={40} />
        }
      >
        {list => (
          <table class="w-full text-xs" data-testid="fleet-sessions-breakdown">
            <thead>
              <tr class="text-left text-[10px] text-secondary">
                <th class="py-1 font-normal">Project</th>
                <th class="py-1 font-normal">Agent</th>
                <th class="py-1 text-right font-normal">Working</th>
                <th class="py-1 text-right font-normal">Waiting on you</th>
              </tr>
            </thead>
            <tbody>
              <For each={list()}>
                {g => (
                  <tr class="border-t border-bdr-subtle">
                    <td class="py-1 text-primary">{g.project}</td>
                    <td class="py-1 text-secondary">{g.agent}</td>
                    <td class="py-1 text-right tabular-nums text-primary">{g.working}</td>
                    <td class="py-1 text-right tabular-nums text-status-waiting-text">
                      {g.waiting}
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        )}
      </Show>
      <div>
        <div class="mb-1 text-[11px] text-secondary">
          How long your answers took, {SPAN_WORDS[vm.activitySpan()]}
        </div>
        <Show
          when={hist()}
          fallback={<Unavailable feed={vm.responseHistogram()} what="Answer times" height={40} />}
        >
          {h => (
            <div class="flex h-16 items-end gap-0.5" data-testid="fleet-response-histogram">
              <For each={h().buckets}>
                {(b, i) => (
                  <div
                    class="flex flex-1 flex-col items-center justify-end gap-0.5"
                    title={`${bucketLabel(b.le, h().buckets[i() - 1]?.le ?? null)}: ${b.count}`}
                  >
                    <span
                      class="w-full rounded-t-sm bg-brand-primary"
                      style={{ height: `${(b.count / maxCount()) * 44}px` }}
                    />
                    <span class="text-[9px] tabular-nums text-muted">
                      {b.le === null ? '>' : fmtDuration(b.le)}
                    </span>
                  </div>
                )}
              </For>
            </div>
          )}
        </Show>
      </div>
    </>
  );
}

/** The fleet CPU in detail: every machine with its load, pressure, cores and sessions; a machine opens its own hour. */
function CpuDetail(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const rows = createMemo(() => machinesByLoad(vm));
  const sessionsOn = (name: string) =>
    vm.latest()?.executors?.find(x => x.deviceName === name)?.activeAgents ?? null;
  return (
    <Show
      when={rows().length > 0}
      fallback={<Unavailable feed={vm.executorCpu()} what="Each machine's CPU" height={40} />}
    >
      <div
        role="list"
        aria-label="Each machine, the most loaded first"
        data-testid="fleet-cpu-hosts"
      >
        <div class="grid grid-cols-[1fr_4rem_4rem_3rem_4rem_1.25rem] gap-2 px-1.5 text-[10px] text-secondary">
          <span>Machine</span>
          <span class="text-right">Load</span>
          <span
            class="text-right"
            title="Demand the machine's cores could not serve (CPU pressure)"
          >
            Pressure
          </span>
          <span class="text-right">Cores</span>
          <span class="text-right">Sessions</span>
          <span />
        </div>
        <For each={rows()}>
          {r => {
            const id = `host:${r.e.executor}`;
            const open = () => vm.path()[1] === id;
            return (
              <div role="listitem">
                <button
                  type="button"
                  class={`grid w-full grid-cols-[1fr_4rem_4rem_3rem_4rem_1.25rem] items-center gap-2 px-1.5 py-1 text-left text-xs ${nodeRowClass(open())}`}
                  aria-expanded={open()}
                  onClick={() => vm.toggleNode(1, id)}
                  data-node={id}
                  data-testid={`fleet-node-${id}`}
                >
                  <span class={r.e.online ? 'text-primary' : 'text-muted'}>
                    {r.e.executor}
                    {r.e.online ? '' : ' (offline)'}
                  </span>
                  <span
                    class={`text-right tabular-nums ${(r.e.online && loadTone(r.d.demand, r.d.overloaded)) || 'text-primary'}`}
                    data-testid={`fleet-host-load-${r.e.executor}`}
                  >
                    {r.e.online ? fmtLoad(r.d.demand) : '–'}
                  </span>
                  <span class="text-right tabular-nums text-secondary">
                    {r.e.online ? fmtLoad(r.d.pressure) : '–'}
                  </span>
                  <span class="text-right tabular-nums text-secondary">{r.e.cores}</span>
                  <span class="text-right tabular-nums text-secondary">
                    {sessionsOn(r.e.executor) ?? '–'}
                  </span>
                  <Chevron open={open()} />
                </button>
                <Show when={open()}>
                  <NodeArea
                    vm={vm}
                    level={1}
                    id={id}
                    title={`${r.e.executor} over ${vm.indicatorRange()}`}
                  >
                    <HostDetail vm={vm} executor={r.e.executor} />
                  </NodeArea>
                </Show>
              </div>
            );
          }}
        </For>
        <p class="mt-1 px-1.5 text-[10px] text-muted">
          Load: the busy share plus pressure (demand the cores could not serve); orange above the
          ideal ({fmtLoad(CPU_TARGET)}), red when overloaded.
        </p>
      </div>
    </Show>
  );
}

/**
 * One machine's load over the indicators' window, 1 h or 24 h (G4's
 * per-executor history): the busy share plus pressure, the CPU table's and
 * Machines' measure, uncapped on the same scale rule (`cpuTop`), with the
 * busy share dashed beside it.
 */
function HostDetail(props: { vm: FleetPulseVM; executor: string }): JSX.Element {
  // The window the Fleet CPU area's switch chose; the history read covers
  // the drill-down's range, so its points are cut to the window.
  const span = () => props.vm.indicatorSpan();
  const series = () => {
    const h = props.vm.executorHistory();
    const x = h.state === 'ready' ? h.value.find(e => e.executor === props.executor) : undefined;
    if (!x) return null;
    const inWindow = (ps: readonly SeriesPoint[]) => ps.filter(p => p.t >= span().from);
    const load = inWindow(x.load);
    return {
      load,
      busy: inWindow(x.points),
      top: cpuTop(Math.max(0, ...load.map(p => p.v ?? 0))),
    };
  };
  return (
    <Show
      when={series()}
      fallback={
        <Unavailable feed={props.vm.executorHistory()} what="This machine over time" height={40} />
      }
    >
      {s => (
        <TimeSeriesChart
          title={`${props.executor}: load (busy share plus pressure) and busy share`}
          series={[
            { id: 'load', label: 'Load', points: s().load, smooth: true, area: true },
            { id: 'busy', label: 'Busy share', points: s().busy, smooth: true, dashed: true },
          ]}
          reference={{ value: CPU_TARGET, label: `Ideal ${fmtLoad(CPU_TARGET)}` }}
          span={span()}
          domainFloor={s().top / 1.1}
          format={shareFmt}
          formatTime={timeFormat(props.vm.indicatorRange())}
          height={80}
          testId={`fleet-host-${props.executor}`}
        />
      )}
    </Show>
  );
}

/**
 * The commits area's one column grid: repositories and languages at every
 * depth share it, so names, bars and values start at the same x.
 */
const COMMITS_GRID = 'grid grid-cols-[8rem_1fr_9rem_0.75rem] items-center gap-2 px-1.5';

/** Lines changed per language, as one bar each of added, edited and removed. */
function LanguageRows(props: {
  rows: Array<{ language: string; added: number; edited: number; removed: number }>;
  /** The bars' scale: every block of the area shares the all-repository maximum. */
  max: number;
  testId: string;
}): JSX.Element {
  const max = () => Math.max(1, props.max);
  return (
    <div class="space-y-1" data-testid={props.testId}>
      <For each={props.rows}>
        {r => (
          <div class={`${COMMITS_GRID} py-0.5 text-xs`} data-language={r.language}>
            <span class="truncate text-primary">{r.language}</span>
            <span class="flex h-2 overflow-hidden rounded-sm bg-surface-hover" aria-hidden="true">
              <span
                class="h-full bg-status-success"
                style={{ width: `${(r.added / max()) * 100}%` }}
              />
              <span
                class="h-full bg-text-muted"
                style={{ width: `${(r.edited / max()) * 100}%` }}
              />
              <span
                class="h-full bg-status-error"
                style={{ width: `${(r.removed / max()) * 100}%` }}
              />
            </span>
            <span class="flex justify-end gap-1.5 tabular-nums">
              <span class="text-status-success-text">+{fmtCount(r.added)}</span>
              <span class="text-secondary">~{fmtCount(r.edited)}</span>
              <span class="text-status-error-text">−{fmtCount(r.removed)}</span>
            </span>
            <span />
          </div>
        )}
      </For>
      <p class="px-1.5 text-[10px] text-muted">
        Added (+, green) · edited (~, grey) · removed (−, red)
      </p>
    </div>
  );
}

/** Commits in detail: per repository; a repository opens its lines per language. */
function CommitsDetail(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const repos = () => {
    const f = vm.gitActivity();
    return f.state === 'ready'
      ? [...f.value.repositories].sort((a, b) => b.commits - a.commits)
      : null;
  };
  const max = () => Math.max(1, ...(repos() ?? []).map(r => r.commits));
  return (
    <Show
      when={repos()}
      fallback={<Unavailable feed={vm.gitActivity()} what="Commits" height={40} />}
    >
      {list => (
        <div role="list" aria-label="Commits per repository" data-testid="fleet-commits-repos">
          <For each={list()}>
            {r => {
              const id = `repo:${r.repository}`;
              const open = () => vm.path()[1] === id;
              return (
                <div role="listitem">
                  <button
                    type="button"
                    class={`${COMMITS_GRID} w-full py-1 text-left text-xs ${nodeRowClass(open())}`}
                    aria-expanded={open()}
                    onClick={() => vm.toggleNode(1, id)}
                    data-node={id}
                    data-testid={`fleet-node-${id}`}
                  >
                    <span class="truncate text-primary">{r.repository}</span>
                    <span class="h-2 rounded-sm bg-surface-hover" aria-hidden="true">
                      <span
                        class="block h-full rounded-sm bg-brand-primary"
                        style={{ width: `${(r.commits / max()) * 100}%` }}
                      />
                    </span>
                    <span class="text-right tabular-nums text-heading">
                      {fmtCount(r.commits)} commit{r.commits === 1 ? '' : 's'}
                    </span>
                    <Chevron open={open()} />
                  </button>
                  <Show when={open()}>
                    <NodeArea
                      vm={vm}
                      level={1}
                      id={id}
                      title={`${r.repository}: lines per language`}
                    >
                      <div class="-mx-1.5">
                        <LanguageRows
                          rows={r.by_language}
                          max={languageMax(vm)}
                          testId={`fleet-repo-${r.repository}-languages`}
                        />
                      </div>
                    </NodeArea>
                  </Show>
                </div>
              );
            }}
          </For>
        </div>
      )}
    </Show>
  );
}

/** Lines changed per language over every repository, the busiest first. */
function languageTotals(
  vm: FleetPulseVM,
): Array<{ language: string; added: number; edited: number; removed: number }> | null {
  const f = vm.gitActivity();
  if (f.state !== 'ready') return null;
  const by = new Map<
    string,
    { language: string; added: number; edited: number; removed: number }
  >();
  for (const r of f.value.repositories)
    for (const l of r.by_language) {
      const x = by.get(l.language) ?? { language: l.language, added: 0, edited: 0, removed: 0 };
      x.added += l.added;
      x.edited += l.edited;
      x.removed += l.removed;
      by.set(l.language, x);
    }
  return [...by.values()].sort(
    (a, b) => b.added + b.edited + b.removed - (a.added + a.edited + a.removed),
  );
}

/** The commits area's one bar scale: the busiest language over every repository. */
function languageMax(vm: FleetPulseVM): number {
  const rows = languageTotals(vm) ?? [];
  return Math.max(1, ...rows.map(r => r.added + r.edited + r.removed));
}

/** Lines changed in detail: per language over every repository. */
function LinesDetail(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const rows = createMemo(() => languageTotals(vm));
  return (
    <Show
      when={rows()}
      fallback={<Unavailable feed={vm.gitActivity()} what="Lines changed" height={40} />}
    >
      {r => <LanguageRows rows={r()} max={languageMax(vm)} testId="fleet-lines-languages" />}
    </Show>
  );
}

/** What each "You" number's read needs, in a sentence after "they need". */
const YOU_NEEDS: Partial<Record<FleetGap, string>> = {
  'operator-history': 'the server to record your answers',
  'response-times': 'the server to record your answers',
  attention: 'your own daemon to record your active time',
  'git-activity': 'the git activity collector to record your commits',
};

/** "a, b and c". */
function listWords(items: readonly string[]): string {
  return items.length <= 1
    ? (items[0] ?? '')
    : `${items.slice(0, -1).join(', ')} and ${items[items.length - 1]}`;
}

const INDICATOR_NODES: readonly string[] = ['sessions', 'burn', 'cpu'];
const SUMMARY_NODES: readonly string[] = ['answers', 'without-you', 'active', 'commits'];

/**
 * The root's operator numbers: your answers, resolved without you, the
 * median answer, active time, commits and lines changed over the activity
 * span. Each but the median is a node that opens its detail below the
 * row.
 */
function Summary(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const t = useOperatorTotals(vm);
  const git = () => {
    const f = vm.gitActivity();
    return f.state === 'ready' ? f.value : null;
  };
  const cells = createMemo(() => {
    const a = t.attention(t.from());
    const r = t.answers(t.from());
    const g = git();
    const lines = g
      ? g.repositories
          .flatMap(x => x.by_language)
          .reduce((acc, l) => ({ added: acc.added + l.added, removed: acc.removed + l.removed }), {
            added: 0,
            removed: 0,
          })
      : null;
    return [
      {
        id: 'without-you',
        label: 'Resolved without you',
        value: withoutYou(r),
        sub: withoutYouShare(r),
        feed: vm.spanResponses(),
      },
      {
        id: 'answers',
        label: 'Your answers',
        value: r ? fmtCount(r.answers) : null,
        sub: t.medianLine(),
        feed: vm.spanResponses(),
      },
      {
        id: 'active',
        label: 'Active time',
        value: a ? fmtDuration(a.activeSeconds) : null,
        sub: null,
        feed: vm.spanAttention(),
      },
      {
        id: 'commits',
        label: 'Commits',
        value: g ? fmtCount(g.repositories.reduce((n, x) => n + x.commits, 0)) : null,
        sub: lines ? `+${fmtCount(lines.added)} / −${fmtCount(lines.removed)} lines` : null,
        feed: vm.gitActivity(),
      },
    ];
  });
  const open = () => (SUMMARY_NODES.includes(vm.path()[0] ?? '') ? vm.path()[0]! : null);
  // None of the four reported (a server of today): one line says what they
  // need, instead of four cards that each say "not reported yet".
  const missing = createMemo(() => {
    const c = cells();
    if (c.some(x => x.value !== null || x.feed.state === 'loading')) return null;
    const needs = [
      ...new Set(
        c
          .map(x => (x.feed.state === 'unavailable' ? YOU_NEEDS[x.feed.gap] : null))
          .filter((n): n is string => !!n),
      ),
    ];
    return needs.length > 0
      ? `Your numbers aren't reported: they need ${listWords(needs)}.`
      : "Your numbers aren't reported.";
  });
  return (
    <section class="@container/you" data-testid="fleet-operator-summary">
      <div class="mb-1 flex items-baseline justify-between">
        <h3 class={LABEL}>You</h3>
        <span class="text-[10px] text-muted">{SPAN_WORDS[vm.activitySpan()]}</span>
      </div>
      <Show when={missing()}>
        {text => (
          <p
            class="rounded-md bg-surface-inset/60 px-inset-card py-2 text-xs text-secondary text-pretty"
            data-testid="fleet-summary-missing"
          >
            {text()}
          </p>
        )}
      </Show>
      <div
        class={`grid grid-cols-4 gap-gutter-grid @max-[420px]/you:grid-cols-2 ${missing() ? 'hidden' : ''}`}
        role="list"
        aria-label={`Your numbers, ${SPAN_WORDS[vm.activitySpan()]}`}
      >
        <For each={cells()}>
          {c => {
            const body = (
              <>
                <div class="flex items-center gap-1">
                  <span class="min-w-0 flex-1 truncate text-[10px] text-secondary">{c.label}</span>
                  <Chevron open={open() === c.id} />
                </div>
                {/* Proportional figures: a lone number, no column to align ("111", not "1 1 1"). */}
                <div class="text-sm font-semibold text-heading">{c.value ?? '–'}</div>
                <Show when={c.value !== null && c.sub}>
                  <div class="truncate text-[10px] text-muted">{c.sub}</div>
                </Show>
                <Show when={c.value === null}>
                  <div class="truncate text-[10px] text-muted">
                    {c.feed.state === 'loading' ? 'reading…' : 'not reported yet'}
                  </div>
                </Show>
              </>
            );
            return (
              <div
                role="listitem"
                data-testid={`fleet-summary-${c.id}`}
                title={
                  c.value === null && c.feed.state === 'unavailable'
                    ? GAP_NEEDS[c.feed.gap]
                    : undefined
                }
              >
                <button
                  type="button"
                  class={`w-full rounded-md px-inset-card py-1.5 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
                    open() === c.id
                      ? 'bg-surface-inset ring-1 ring-brand-primary'
                      : 'bg-surface-inset/60 hover:bg-surface-hover'
                  }`}
                  aria-expanded={open() === c.id}
                  aria-label={`${c.label}: ${c.value ?? 'not reported yet'}${c.sub && c.value !== null ? `, ${c.sub}` : ''}. Details`}
                  onClick={() => vm.toggleNode(0, c.id)}
                  data-node={c.id}
                  data-testid={`fleet-node-${c.id}`}
                >
                  {body}
                </button>
              </div>
            );
          }}
        </For>
      </div>
      <Show when={open()}>
        {id => (
          <div class="mt-gutter-grid">
            <NodeArea vm={vm} level={0} id={id()} title={nodeLabel(id())}>
              <Switch>
                <Match when={id() === 'commits'}>
                  <CommitsDetail vm={vm} />
                  <h5 class={`${LABEL} px-1.5`}>Lines changed per language, every repository</h5>
                  <LinesDetail vm={vm} />
                </Match>
                <Match when={true}>
                  <OperatorActivity vm={vm} />
                </Match>
              </Switch>
            </NodeArea>
          </div>
        )}
      </Show>
    </section>
  );
}

/**
 * A root row that opens a group below it (Capacity and waste, What changed),
 * its right side a live one-line summary. Open, the row is the header of
 * its area: one surface, one frame, one title, closed by the row itself.
 */
function RootNode(props: {
  vm: FleetPulseVM;
  id: string;
  summary: string;
  children: JSX.Element;
}): JSX.Element {
  const open = () => props.vm.path()[0] === props.id;
  let section: HTMLElement | undefined;
  return (
    <section
      ref={section}
      class="rounded-lg bg-surface-inset/60"
      data-testid={`fleet-root-${props.id}`}
    >
      {/* One boundary: the fill (the tiles' and the You numbers'), no hairline; the chevron at the right like every other node's. */}
      <button
        type="button"
        class={`flex w-full items-center gap-2 px-inset-card py-2 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
          open() ? 'rounded-t-lg bg-surface-hover' : 'rounded-lg hover:bg-surface-hover'
        }`}
        aria-expanded={open()}
        onClick={() => props.vm.toggleNode(0, props.id)}
        data-node={props.id}
        data-testid={`fleet-node-${props.id}`}
      >
        <span class="flex-none text-[13px] font-semibold text-heading">{nodeLabel(props.id)}</span>
        <span
          class="ml-auto min-w-0 text-right text-[11px] text-secondary text-pretty"
          data-testid={`fleet-root-summary-${props.id}`}
        >
          {props.summary}
        </span>
        <Chevron open={open()} />
      </button>
      <Show when={open()}>
        <NodeArea
          vm={props.vm}
          level={0}
          id={props.id}
          title={nodeLabel(props.id)}
          headless
          opener={() => section}
        >
          {props.children}
        </NodeArea>
      </Show>
    </section>
  );
}

/** A bottleneck state in the verdict's words: "inference", "ready work and machines". */
function bottleneckNames(state: string): string {
  return state
    .split('+')
    .map(f => BOTTLENECK_PHRASE[f as Factor] ?? f)
    .join(' and ');
}

/** "4h", "35m": how long ago, to the hour past the first. */
function agoWords(seconds: number): string {
  const s = Math.max(60, seconds);
  return s < 3600 ? fmtDuration(Math.round(s / 60) * 60) : `${Math.round(s / 3600)}h`;
}

/**
 * Capacity and waste's row summary: the "Going to waste" section's own list
 * (`wasteLines`), so the two never disagree, never the verdict again
 * ("rent-01 (rented) idle 1h24m · team-pool-b's quota resets in 21h, 32
 * session-hours unused", "Nothing is going to waste", the section's own
 * words). A rented machine whose
 * release remedy the root already shows on its "Going to waste" line, just
 * above the row, is not said twice: the row leads with the rest ("Nothing
 * else is going to waste" when that was all). While the balance is a gap, what
 * is missing.
 */
function capacitySummary(vm: FleetPulseVM): string {
  const b = vm.balance();
  if (b.state === 'loading') return 'reading…';
  if (b.state === 'unavailable') return 'Not measured: the server does not measure capacity';
  if (b.state === 'error') return 'The capacities could not be read';
  const r = vm.remedies();
  const released = new Set(
    (r.state === 'ready' ? r.value : [])
      .filter(x => x.kind === 'release')
      .slice(0, 1)
      .flatMap(x =>
        (b.value.perishable ?? []).flatMap(p =>
          p.kind === 'rented_compute_idling' && x.summary.includes(p.executor) ? [p.executor] : [],
        ),
      ),
  );
  const all = wasteLines(b.value, vm.now());
  const rest = all.filter(l => l.executor === null || !released.has(l.executor));
  if (rest.length === 0)
    return all.length > 0 ? 'Nothing else is going to waste' : 'Nothing is going to waste';
  return rest.map(l => l.text).join(' · ');
}

/**
 * The history's runs of one bottleneck state, oldest first: a run shorter
 * than `hold` samples does not end the run around it.
 */
function bottleneckRuns(
  samples: readonly BalanceSample[],
  hold: number,
): Array<{ state: string; from: number }> {
  const runs: Array<{ state: string; from: number; n: number }> = [];
  for (const s of samples) {
    const last = runs[runs.length - 1];
    if (last && last.state === s.state) {
      last.n++;
      continue;
    }
    runs.push({ state: s.state, from: s.t, n: 1 });
  }
  // Fold the blips into the run before them (two runs of one state then
  // join); the latest run stands however short: it is the change now.
  const out: Array<{ state: string; from: number }> = [];
  runs.forEach((r, i) => {
    const last = out[out.length - 1];
    if (last && (last.state === r.state || (r.n < hold && i < runs.length - 1))) return;
    out.push({ state: r.state, from: r.from });
  });
  return out;
}

/**
 * What changed's row summary: the current bottleneck and since when, in one
 * time form, the 24-hour clock with how long ago ("Bottleneck: inference
 * since 09:00 (2h ago), was your answers"). When a capacity joined the one
 * that still binds, the summary says so instead of "was", which would read
 * as if the first had stopped ("Bottleneck: inference since 09:12; your
 * answers joined at 13:40 (2m ago)"). The name is the verdict's, read from
 * the same snapshot, so the two never disagree; a run shorter than 15
 * minutes does not end a run.
 */
function changesSummary(vm: FleetPulseVM): string {
  const h = vm.history();
  if (h.state === 'loading') return 'reading…';
  if (h.state === 'unavailable') return 'Not recorded: the server keeps no capacity history';
  if (h.state === 'error') return 'The history could not be read';
  const p = vm.pool();
  if (!p || p.state === 'unknown') return 'Bottleneck not known';
  const step = h.value.step_seconds * 1000;
  const hold = Math.max(1, Math.round(900_000 / Math.max(1, step)));
  const runs = bottleneckRuns(h.value.samples, hold);
  const now = vm.rangeSpan().to;
  const at = (t: number) => `${clockTime(t)} (${agoWords((now - t) / 1000)} ago)`;
  const words = (state: string) => (state === 'balanced' ? 'balanced' : bottleneckNames(state));
  const name = (state: string) =>
    state === 'balanced' ? 'Balanced' : `Bottleneck: ${bottleneckNames(state)}`;
  const factors = (state: string) => (state === 'balanced' ? [] : state.split('+'));
  // The snapshot's state, from when its run began (now, if the history has not caught up yet).
  const last = runs[runs.length - 1];
  const current = last && last.state === p.state ? last : { state: p.state, from: now };
  const before = runs[current === last ? runs.length - 2 : runs.length - 1];
  const since = (r: { from: number }, i: number) =>
    i === 0 && r.from <= (h.value.samples[0]?.t ?? r.from)
      ? `throughout ${RANGE_WORDS[vm.range()]}`
      : `since ${at(r.from)}`;
  if (!before) return `${name(p.state)} ${since(current, 0)}`;
  // A capacity joined the one that still binds: the first's own run, then who joined when.
  const joined = factors(current.state).filter(f => !factors(before.state).includes(f));
  if (
    factors(before.state).length > 0 &&
    joined.length > 0 &&
    factors(before.state).every(f => factors(current.state).includes(f))
  ) {
    const i = runs.indexOf(before);
    return `${name(before.state)} ${since(before, i).replace(/ \(.*\)$/, '')}; ${bottleneckNames(joined.join('+'))} joined at ${at(current.from)}`;
  }
  return `${name(current.state)} since ${at(current.from)}, was ${words(before.state)}`;
}

/**
 * The dialog as a tree of details (the operator, 2026-11-25: "the whole UI
 * can be considered like a tree of expanding details where each opened node
 * creates a vertical area below for the expanded content"). The root: the
 * three indicators, the bottleneck and what would help, and your numbers.
 * An indicator's details take the place of your numbers; a number, a
 * capacity or a group opens below its row; nodes inside open further levels.
 */
function Overview(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const indicatorOpen = () =>
    INDICATOR_NODES.includes(vm.path()[0] ?? '') ? (vm.path()[0] as Indicator) : null;
  return (
    <>
      <TreeTrail vm={vm} />
      <IndicatorRow vm={vm} />
      <Show when={indicatorOpen()}>
        {id => (
          <NodeArea
            vm={vm}
            level={0}
            id={id()}
            title={`${nodeLabel(id())} in detail`}
            opener={() =>
              document.querySelector<HTMLElement>(`[data-testid="fleet-indicator-${id()}"]`)
            }
          >
            <Switch>
              <Match when={id() === 'sessions'}>
                <SessionsPanel vm={vm} />
                <SessionsDetail vm={vm} />
              </Match>
              <Match when={id() === 'burn'}>
                <BurnPanel vm={vm} />
                <BurnDetail vm={vm} />
              </Match>
              <Match when={id() === 'cpu'}>
                <CpuPanel vm={vm} />
                <CpuDetail vm={vm} />
              </Match>
            </Switch>
          </NodeArea>
        )}
      </Show>
      <Summary vm={vm} />
      <Bottleneck vm={vm} />
      <div class="space-y-gutter-grid" data-testid="fleet-explore">
        <RootNode vm={vm} id="capacity" summary={capacitySummary(vm)}>
          <Capacities vm={vm} />
          <Waste vm={vm} />
        </RootNode>
        <RootNode vm={vm} id="changes" summary={changesSummary(vm)}>
          <Changes vm={vm} />
        </RootNode>
      </div>
    </>
  );
}

export function FleetDialog(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  onMount(() => {
    // Escape, at the dialog's level wherever the focus is (the panel after a
    // deep link, the body after an area's × removed the focused button):
    // it closes the deepest open node, its button taking the focus back;
    // with nothing open, the dialog.
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return;
      // A modal opened on top of this one owns its Escape wherever the focus
      // is, the body included: act only while the fleet dialog is the
      // top-most modal.
      if (!isTopModal(document.querySelector('[data-testid="fleet-dialog"]'))) return;
      e.preventDefault();
      const p = vm.path();
      if (p.length === 0) vm.close();
      else closeAt(vm, p.length - 1);
    };
    document.addEventListener('keydown', onKey);
    onCleanup(() => document.removeEventListener('keydown', onKey));
    // Opened from a strip tile: that tile's Details takes the focus, so Enter
    // opens its details.
    const from = vm.cameFrom();
    if (from)
      queueMicrotask(() =>
        (document.querySelector(`[data-node="${CSS.escape(from)}"]`) as HTMLElement | null)?.focus({
          preventScroll: true,
        }),
      );
  });
  return (
    <Modal
      title="Fleet"
      subtitle={<span data-testid="fleet-dialog-header">{vm.header()}</span>}
      onClose={() => vm.close()}
      closeOnEscape={false}
      size="md"
      animateSize
      testId="fleet-dialog"
      bodyClass="px-5 py-4"
      panelAttrs={{ 'data-view': vm.view(), 'data-path': vm.path().join('/') }}
    >
      <div class="space-y-4">
        <Overview vm={vm} />
      </div>
    </Modal>
  );
}
