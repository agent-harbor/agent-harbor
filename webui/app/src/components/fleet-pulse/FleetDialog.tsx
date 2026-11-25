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
 * The overview (the operator, 2026-11-25), top to bottom:
 * - **Indicators**: the strip's three tiles in detail, over 1 h or 24 h:
 *   sessions working and waiting with the response time, the burn against
 *   its target, the fleet CPU's average, highest and lowest load with the
 *   executors' status. The tile that opened the dialog is in focus.
 * - **The bottleneck**: "The current bottleneck is …" with its numbers, and
 *   the remedies phrased as outcomes ("Make Agent Harbor more autonomous
 *   by …").
 * - **Capacity now**: you, accounts, machines and ready work on one scale
 *   with the throughput rule and each one's trend; a row opens its
 *   drill-down.
 * - **Going to waste** and **What changed** (the bottleneck's last changes).
 *
 * A drill-down replaces the body in place (a back button returns), with its
 * time range (1 h, 24 h, 7 d) above the plots it scopes. Anything whose data
 * the server does not serve shows the designed unavailable state naming
 * what is missing.
 */

import { For, Match, Show, Switch, createMemo, onMount, type JSX } from 'solid-js';

import { CpuBars } from '@agent-harbor/webui-shared/components/charts/CpuBars';
import { CpuLoadChart } from '@agent-harbor/webui-shared/components/charts/CpuLoadChart';
import { CpuProfile } from '@agent-harbor/webui-shared/components/charts/CpuProfile';
import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { TimeSeriesChart } from '@agent-harbor/webui-shared/components/charts/TimeSeriesChart';
import { Modal } from '@agent-harbor/webui-shared/components/common/Modal';
import { STATUS_TEXT_CLASS } from '@agent-harbor/webui-shared/components/common/status-tone';
import {
  spansWhere,
  type SeriesPoint,
} from '@agent-harbor/webui-shared/lib/charts/series-geometry';
import { intersectSpans, spanHours } from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import { sampleSeries } from '@agent-harbor/webui-shared/lib/fleet-summary/activity-buffer';
import { formatRate } from '@agent-harbor/webui-shared/lib/fleet-summary/burn-grade';
import { fmtLoad } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import {
  INDICATOR_BUCKET_MS,
  bucketActivity,
  type IndicatorRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/indicators';
import {
  fmtCount,
  sumAttention,
  sumResponses,
  surfaceHours,
} from '@agent-harbor/webui-shared/lib/fleet-summary/operator-numbers';
import type { FleetCpuView } from '@agent-harbor/webui-shared/lib/ui-settings';
import { scrollIntoView } from '@agent-harbor/webui-shared/lib/motion';
import {
  CPU_TARGET,
  cpuDemand,
  type ExecutorCpu,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import {
  BOTTLENECK_PHRASE,
  CAPACITY_NAME,
  GAP_NEEDS,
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
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import { ResponseIcon, burnGlyph } from './FleetPulseStrip';
import type { ActivitySpan, FleetPulseVM, Indicator } from './fleet-pulse-vm';

const FACTOR_NAME: Record<Factor, string> = {
  operator: 'Operator',
  inference: 'Inference',
  compute: 'Compute',
  backlog: 'Backlog',
};

const FACTOR_BLURB: Record<Factor, string> = {
  operator:
    'Your attention: the sessions you can keep answered over the next 5 hours, from how fast you answer and how much attention each session needs.',
  inference: 'LLM quota on your accounts, in sessions it can sustain for the next 5 hours.',
  compute: 'Room on your executors for more sessions, by CPU, memory and slots.',
  backlog: 'Ready work: running sessions plus milestones and issues ready to start.',
};

const LABEL = 'text-[11px] font-semibold uppercase tracking-wide text-secondary';

const clockTime = (t: number) =>
  new Date(t).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
const dayTime = (t: number) =>
  new Date(t).toLocaleString(undefined, { weekday: 'short', hour: '2-digit', minute: '2-digit' });
const timeFormat = (range: SummaryRange) =>
  range === '7d' || range === '30d' ? dayTime : clockTime;
const sessionsFmt = (v: number) => fmtSessions(v);
const pctFmt = (v: number) => `${Math.round(v)}%`;
const shareFmt = (v: number) => `${Math.round(v * 100)}%`;
const hoursFmt = (h: number) => (h < 10 ? h.toFixed(1).replace(/\.0$/, '') : String(Math.round(h)));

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
            {props.what}: not reported yet
          </span>
          <span class="text-[11px] text-muted">{GAP_NEEDS[gap()!]}</span>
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
 * The perishable surplus in words: quota resetting unused within 24 h, and
 * rented compute idle over an hour (Balance-Model.md § Perishable surplus).
 */
export function perishableLines(snapshot: BalanceSnapshot | null, now: number): string[] {
  const out: string[] = [];
  for (const p of snapshot?.perishable ?? []) {
    if (p.kind === 'quota_resetting_unused') {
      const hours = (Date.parse(p.resets_at) - now) / 3_600_000;
      if (hours >= 0 && hours <= 24)
        out.push(
          `${hoursFmt(p.session_hours)} session-hours of ${p.account} quota reset unused in ${Math.max(1, Math.round(hours))} h`,
        );
    } else if (p.idle_hours > 1) {
      out.push(`${p.executor} has idled ${hoursFmt(p.idle_hours)} h (rented)`);
    }
  }
  return out;
}

/** The popup's one perishable line (the tray has room for one). */
export function firstPerishable(snapshot: BalanceSnapshot | null, now: number): string | null {
  return perishableLines(snapshot, now)[0] ?? null;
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

function RangeSwitch(props: { vm: FleetPulseVM }): JSX.Element {
  const ranges: SummaryRange[] = ['1h', '24h', '7d'];
  return (
    <div
      role="radiogroup"
      aria-label="Time range"
      class="inline-flex rounded-md border border-bdr-subtle p-0.5"
    >
      <For each={ranges}>
        {r => (
          <button
            type="button"
            role="radio"
            aria-checked={props.vm.range() === r}
            class={`rounded px-2 py-0.5 text-[11px] tabular-nums focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
              props.vm.range() === r
                ? 'bg-surface-hover font-semibold text-heading'
                : 'text-secondary hover:text-heading'
            }`}
            onClick={() => props.vm.setRange(r)}
            data-testid={`fleet-range-${r}`}
          >
            {r}
          </button>
        )}
      </For>
    </div>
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
          <span class="text-xs tabular-nums text-primary" data-testid={`${props.testId}-figure`}>
            {props.figure}
          </span>
        </Show>
      </div>
      <p class="text-[11px] text-secondary">{props.blurb}</p>
      {props.children}
    </section>
  );
}

function SupplyPlot(props: { vm: FleetPulseVM; factor: Factor }): JSX.Element {
  const vm = props.vm;
  const name = () => FACTOR_NAME[props.factor];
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
      title={`${name()} supply and throughput`}
      blurb={`In sustainable sessions. Shaded: the hours ${name().toLowerCase()} was the limit.`}
      testId={`fleet-plot-${props.factor}-supply`}
    >
      <Show when={data()} fallback={<Unavailable feed={vm.history()} what="Balance history" />}>
        <TimeSeriesChart
          title={`${name()} supply and throughput in sustainable sessions`}
          series={[
            { id: 'supply', label: `${name()} supply`, points: data()!.supply, area: true },
            { id: 'throughput', label: 'Throughput', points: data()!.throughput },
          ]}
          span={vm.rangeSpan()}
          format={sessionsFmt}
          formatTime={timeFormat(vm.range())}
          bands={{ label: `${name()} limiting`, spans: data()!.bound }}
          testId={`fleet-chart-${props.factor}-supply`}
        />
      </Show>
    </Plot>
  );
}

const LOSS_TEXT: Record<Factor, { title: string; blurb: string; figure: (h: string) => string }> = {
  compute: {
    title: 'CPU-induced inference loss',
    blurb:
      'Sessions your quota and ready work could have run while the executors had no room: min(inference, backlog, operator) − compute, in the hours compute bound.',
    figure: h => `${h} session-hours lost`,
  },
  inference: {
    title: 'Compute idle for want of accounts',
    blurb:
      'Sessions the executors had room for and ready work to fill while no account could serve them: min(compute, backlog, operator) − inference, in the hours inference bound.',
    figure: h => `${h} session-hours idle`,
  },
  backlog: {
    title: 'Capacity starved of ready work',
    blurb:
      'Sessions quota and executors could have run with nothing ready: min(compute, inference, operator) − backlog, in the hours the backlog bound.',
    figure: h => `${h} session-hours starved`,
  },
  operator: {
    title: 'Capacity waiting on you',
    blurb:
      'Sessions quota, executors and ready work could have run while sessions waited on you: min(inference, compute, backlog) − operator, in the hours you were the limit.',
    figure: h => `${h} session-hours waiting`,
  },
};

function LossPlot(props: {
  vm: FleetPulseVM;
  factor: Factor;
  bands?: { label: string; spans: Array<{ from: number; to: number }> } | null;
}): JSX.Element {
  const vm = props.vm;
  const text = LOSS_TEXT[props.factor];
  const data = createMemo(() => {
    const h = vm.history();
    if (h.state !== 'ready') return null;
    const points = lossSeries(h.value.samples, props.factor);
    return { points, hours: sessionHours(points, h.value.step_seconds) };
  });
  return (
    <Plot
      title={text.title}
      blurb={text.blurb}
      figure={data() ? text.figure(hoursFmt(data()!.hours)) : null}
      testId={`fleet-plot-${props.factor}-loss`}
    >
      <Show when={data()} fallback={<Unavailable feed={vm.history()} what={text.title} />}>
        <TimeSeriesChart
          title={`${text.title}, sessions per sample`}
          series={[
            { id: 'loss', label: 'Sessions lost', points: data()!.points, area: true, step: true },
          ]}
          span={vm.rangeSpan()}
          format={sessionsFmt}
          formatTime={timeFormat(vm.range())}
          bands={props.bands ?? null}
          height={88}
          testId={`fleet-chart-${props.factor}-loss`}
        />
      </Show>
    </Plot>
  );
}

/** Small multiples: one row per entity, a sparkline on a shared scale and its latest value. */
function Multiples(props: {
  rows: Array<{ name: string; points: SeriesPoint[]; latest: string; note?: string }>;
  span: { from: number; to: number };
  reference?: number;
  label: (name: string, latest: string) => string;
  testId: string;
}): JSX.Element {
  return (
    <ul class="space-y-1" data-testid={props.testId}>
      <For each={props.rows}>
        {row => (
          <li class="grid grid-cols-[6.5rem_1fr_3.5rem] items-center gap-2">
            <span class="min-w-0 truncate font-mono text-[11px] text-primary" title={row.name}>
              {row.name}
              <Show when={row.note}>
                <span class="ml-1 font-sans text-muted">{row.note}</span>
              </Show>
            </span>
            <Sparkline
              class="block h-5 w-full text-brand-primary"
              points={row.points}
              span={props.span}
              {...(props.reference !== undefined ? { reference: props.reference } : {})}
              area
              label={props.label(row.name, row.latest)}
            />
            <span class="text-right text-[11px] tabular-nums text-heading">{row.latest}</span>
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

function ComputeView(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const cpu = createMemo(() => {
    const e = vm.executorHistory();
    if (e.state !== 'ready') return null;
    return e.value.map(x => {
      const last = lastValue(x.points);
      return {
        name: x.executor,
        points: x.points.map(p => ({ t: p.t, v: p.v === null ? null : p.v * 100 })),
        latest: last === null ? 'offline' : shareFmt(last),
        note: `${x.cores}c${x.ownership === 'owned' ? '' : ` · ${x.ownership}`}`,
      };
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
  const machines = createMemo(() =>
    vm.machineSeries().map(m => {
      const last = lastValue(m.points);
      return { name: m.device, points: m.points, latest: last === null ? 'offline' : String(last) };
    }),
  );
  return (
    <>
      <Plot
        title="Fleet CPU now"
        blurb={`Each executor's CPU demand along the line, the most loaded at the left. The thin line is the ideal (${Math.round(CPU_TARGET * 100)}% of each machine's cores): a healthy fleet is a straight line on it; idle machines dip below it; CPU demand the cores cannot serve (PSI CPU pressure, else load beyond the cores, or steal) rises above it, shaded toward red; offline machines are the dotted right end, in proportion to their number.`}
        figure={cpuDetail(vm)}
        testId="fleet-plot-compute-profile"
      >
        <Show
          when={cpuRows(vm)}
          fallback={<Unavailable feed={vm.executorCpu()} what="Fleet CPU" height={96} />}
        >
          <CpuProfile
            class="h-24 w-full"
            executors={cpuRows(vm)}
            label={cpuLabel(vm)}
            interactive
            testId="fleet-cpu-profile"
          />
        </Show>
      </Plot>
      <SupplyPlot vm={vm} factor="compute" />
      <Plot
        title="Executor CPU utilization"
        blurb={`Busy cores as a share of each executor's cores over the range. The thin line is the ideal, ${Math.round(CPU_TARGET * 100)}%.`}
        testId="fleet-plot-compute-cpu"
      >
        <Show
          when={cpu()}
          fallback={<Unavailable feed={vm.executorHistory()} what="Executor CPU utilization" />}
        >
          <Multiples
            rows={cpu()!}
            span={vm.rangeSpan()}
            reference={CPU_TARGET * 100}
            label={(n, l) => `${n} CPU utilization, now ${l}`}
            testId="fleet-cpu-multiples"
          />
        </Show>
      </Plot>
      <LossPlot vm={vm} factor="compute" />
      <Plot
        title="Sessions per machine"
        blurb="Active sessions on each machine, from the live activity stream."
        testId="fleet-plot-compute-machines"
      >
        <Show
          when={machines().length > 0}
          fallback={
            <p class="text-[11px] text-muted">
              No per-machine breakdown: this server reports this machine only.
            </p>
          }
        >
          <Multiples
            rows={machines()}
            span={vm.span()}
            label={(n, l) => `${n} active sessions, now ${l}`}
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
            ? { label: 'No usable account', spans: noUsable()!.spans }
            : null
        }
      />
      <Plot
        title="Account windows"
        blurb="Each account's limit window nearest its cap, in percent used. Every account at its limit at once is a span with no usable account."
        figure={noUsable() ? `${hoursFmt(noUsable()!.hours)} h with no usable account` : null}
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
        title="Response latency"
        blurb="How long sessions waited for your answer: the median and the 90th percentile per hour; dashed, the median counted only while you were present. The thin line is your response target."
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
            title="Operator response latency, median and present median, in minutes"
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
                points: op()!.present_p50.map(p => ({ t: p.t, v: p.v === null ? null : p.v / 60 })),
              },
            ]}
            span={vm.rangeSpan()}
            format={v => durationFmt(v * 60)}
            formatTime={timeFormat(vm.range())}
            reference={
              target() ? { value: target()! / 60, label: `Target ${durationFmt(target()!)}` } : null
            }
            testId="fleet-chart-operator-latency"
          />
        </Show>
      </Plot>
      <Plot
        title="Waiting for input"
        blurb="Sessions waiting on you, over the last hour, from the inbox as this page recorded it."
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
        blurb="Requests answered by you, by the fleet manager and automatically, over the range. Every request the manager or a rule answers is attention you keep."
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
        blurb="Your active minutes per hour by surface, your input volume and the reading estimate, from your own daemon. Only you see it."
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
        blurb="Work ready to start (milestones whose dependencies are done, ready issues) against the sessions running it."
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
              { id: 'ready', label: 'Ready', points: work()!.ready, area: true, step: true },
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
        blurb="Specs, plans, initiatives, inbox items and provisional issues that wait on your decision. They are not ready work until you act."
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
    <div
      role="radiogroup"
      aria-label="Indicator window"
      class="inline-flex rounded-md border border-bdr-subtle p-0.5"
    >
      <For each={INDICATOR_RANGES}>
        {r => (
          <button
            type="button"
            role="radio"
            aria-checked={props.vm.indicatorRange() === r}
            class={`rounded px-2 py-0.5 text-[11px] tabular-nums focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
              props.vm.indicatorRange() === r
                ? 'bg-surface-hover font-semibold text-heading'
                : 'text-secondary hover:text-heading'
            }`}
            onClick={() => props.vm.setIndicatorRange(r)}
            data-testid={`fleet-indicator-range-${r}`}
          >
            {r}
          </button>
        )}
      </For>
    </div>
  );
}

/**
 * One indicator in detail: its heading and numbers over a plot with axes.
 * The one whose tile was clicked is in focus: outlined, and scrolled into
 * view (with the `ui.motion` setting's scroll behaviour).
 */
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
        <span class="text-xs tabular-nums text-primary">{props.figure}</span>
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
  footer?: JSX.Element;
}): JSX.Element {
  const open = () => props.vm.path()[0] === props.id;
  // Highlighted when its tile opened the dialog, or when its details are open.
  const lit = () => open() || props.vm.focus() === props.id;
  return (
    <section
      class={`flex min-w-0 flex-col gap-1 rounded-lg px-2.5 py-2 @max-[380px]/indicators:py-1.5 @max-[380px]/indicators:grid @max-[380px]/indicators:grid-cols-2 @max-[380px]/indicators:items-center ${
        lit() ? 'bg-surface-inset ring-1 ring-brand-primary' : 'bg-surface-inset/60'
      }`}
      data-testid={`fleet-indicator-${props.id}`}
      data-focused={lit() ? '' : undefined}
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
        <div class="text-lg font-semibold leading-tight tabular-nums text-heading">
          {props.value}
        </div>
        <div class="truncate text-[11px] text-secondary">{props.detail}</div>
      </div>
      <div class="min-w-0">
        <div class="relative h-8">{props.chart}</div>
        <div
          class="mt-0.5 flex justify-between text-[9px] tabular-nums text-muted @max-[380px]/indicators:hidden"
          aria-hidden="true"
        >
          <span>−1h</span>
          <span>now</span>
        </div>
        {props.footer}
      </div>
    </section>
  );
}

/** The three indicators side by side, a third of the dialog each; stacked as rows below 380 px. */
function IndicatorRow(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const counts = () => vm.executorCounts();
  const mean = () => vm.cpuNow()?.mean ?? null;
  return (
    <section class="@container/indicators" data-testid="fleet-indicators">
      <div class="grid grid-cols-3 gap-2 @max-[380px]/indicators:grid-cols-1">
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
              points={vm.sessionsSeries()}
              extra={[{ points: vm.waitingSeries(), class: 'text-status-waiting', dashed: true }]}
              span={vm.span()}
              step
              fit
              label="Working sessions and those waiting on you, the last hour"
              testId="fleet-tile-chart-sessions"
            />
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
            <Show when={vm.burn()} fallback="–">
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
              smooth
              label="Tokens per second against the target, the last hour"
              testId="fleet-tile-chart-burn"
            />
          }
        />
        <IndicatorTile
          vm={vm}
          id="cpu"
          title="Fleet CPU"
          value={
            <>
              {mean() === null ? '–' : fmtLoad(mean()!)}
              <span class="text-xs font-normal text-secondary"> average</span>
            </>
          }
          detail={
            <Show when={counts()} fallback="executors not reported">
              {n => (
                <span
                  class={
                    n().online === n().total ? 'text-status-success-text' : 'text-status-error-text'
                  }
                >
                  {n().online === n().total
                    ? `${n().total} executors online`
                    : `${n().total - n().online} of ${n().total} offline`}
                </span>
              )}
            </Show>
          }
          chart={
            <Show
              when={vm.cpuView() === 'machines' && cpuRows(vm)}
              fallback={
                <CpuLoadChart
                  class="absolute inset-0 h-full w-full text-brand-primary"
                  stats={vm.cpuStats()}
                  span={vm.span()}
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
          footer={<CpuViewPager vm={vm} />}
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
            points: sampleSeries(data().samples, 'activeAgents', bucket()),
            step: true,
          },
          {
            id: 'waiting',
            label: 'Waiting on you',
            points: sampleSeries(data().samples, 'waiting', bucket()),
            step: true,
            dashed: true,
            class: 'text-status-waiting',
          },
        ]}
        span={vm.indicatorSpan()}
        format={sessionsFmt}
        formatTime={clockTime}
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
          target() > 0 ? { value: target(), label: `Target ${formatRate(target())} tok/s` } : null
        }
        span={vm.indicatorSpan()}
        format={v => formatRate(v)}
        formatTime={clockTime}
        height={96}
        testId="fleet-chart-burn"
      />
    </IndicatorPanel>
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
    const highest = Math.max(0, ...rows.filter(r => r.online).map(r => cpuDemand(r).demand));
    return Math.max(CPU_TARGET * 1.5, Math.ceil((highest * 1.05) / 0.25) * 0.25);
  });
  // The scale grows to the window's highest load (to the next 25 %), never below 1.5 ideals.
  const top = createMemo(() => {
    const highest = Math.max(0, ...data().samples.map(s => s.max ?? 0));
    return Math.max(CPU_TARGET * 1.5, Math.ceil((highest * 1.05) / 0.25) * 0.25);
  });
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
            {fmtLoad(now()!.mean!)} average · highest {fmtLoad(now()!.max!)} · lowest{' '}
            {fmtLoad(now()!.min!)}
          </Show>
          <Show when={counts()}>
            {n => (
              <>
                {' · '}
                <span
                  class={
                    n().online === n().total ? 'text-status-success-text' : 'text-status-error-text'
                  }
                  data-testid="fleet-cpu-executors"
                >
                  {n().online === n().total
                    ? `${n().total} executors, all online`
                    : `${n().total - n().online} of ${n().total} executors offline`}
                </span>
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
              <div
                class="relative h-[96px] text-right text-[10px] tabular-nums text-secondary"
                aria-hidden="true"
              >
                <span class="absolute right-0 top-0 -translate-y-1/3">
                  {fmtLoad(machinesTop())}
                </span>
                <span
                  class="absolute right-0 -translate-y-1/2"
                  style={{ top: `${(1 - CPU_TARGET / machinesTop()) * 100}%` }}
                >
                  {fmtLoad(CPU_TARGET)}
                </span>
                <span class="absolute bottom-0 right-0 translate-y-1/3">0%</span>
              </div>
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
        <div class="grid grid-cols-[2.25rem_1fr] gap-x-1.5" aria-hidden="true">
          <div class="relative h-[96px] text-right text-[10px] tabular-nums text-secondary">
            <span class="absolute right-0 top-0 -translate-y-1/3">{fmtLoad(top())}</span>
            <span
              class="absolute right-0 -translate-y-1/2"
              style={{ top: `${(1 - CPU_TARGET / top()) * 100}%` }}
            >
              {fmtLoad(CPU_TARGET)}
            </span>
            <span class="absolute bottom-0 right-0 translate-y-1/3">0%</span>
          </div>
          <div class="relative h-[96px] rounded-sm">
            <CpuLoadChart
              class="absolute inset-0 h-full w-full text-brand-primary"
              stats={data().samples}
              span={span()}
              top={top()}
              maxGapMs={
                vm.indicatorRange() === '24h' ? 3 * INDICATOR_BUCKET_MS['24h'] : vm.cpuMaxGapMs
              }
              label={`Fleet CPU load: ${vm.cpuWords()}`}
              testId="fleet-chart-cpu"
            />
          </div>
          <span />
          <div class="mt-0.5 flex justify-between text-[10px] tabular-nums text-secondary">
            <span>{clockTime(span().from)}</span>
            <span>{clockTime((span().from + span().to) / 2)}</span>
            <span>{clockTime(span().to)}</span>
          </div>
        </div>
        <p class="text-[11px] text-secondary">
          The average load (thick), the highest and the lowest machine (thin) against the ideal,{' '}
          {fmtLoad(CPU_TARGET)} of the cores (grey); above it, amber to red.
        </p>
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
    if (state() !== 'remedies-left') return r.value.slice(0, 3);
    // A `release.*` remedy (waste) still follows those left.
    const left = vm.practicalLimit().left;
    const release = r.value.filter(x => x.kind === 'release');
    return [...left, ...release].slice(0, 3);
  };
  const reassurance = () => {
    const l = vm.practicalLimit();
    return `The fleet is running close to what's practically possible: the manager already resolves ${Math.round((l.share ?? 0) * 100)}% of blocked sessions on its own, and you've been active ${Math.round(l.activeHours)} h over ${SPAN_WORDS[vm.activitySpan()]}.`;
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
              The current bottleneck is not measured yet.{' '}
              {vm.balance().state === 'unavailable'
                ? GAP_NEEDS.balance
                : 'The balance could not be read.'}
            </p>
          </Show>
        }
      >
        <Show
          when={near()}
          fallback={
            <p
              class="text-[15px] font-semibold leading-snug text-heading"
              data-testid="fleet-headline"
            >
              {vm.headline()}
            </p>
          }
        >
          <p
            class="text-[15px] font-semibold leading-snug text-heading"
            data-testid="fleet-headline"
          >
            {reassurance()}
          </p>
          <p class="text-xs text-secondary" data-testid="fleet-headline-bottleneck">
            {vm.headline()} That is expected at this level of autonomy.
          </p>
        </Show>
      </Show>
      <div data-testid="fleet-remedies">
        <Switch>
          <Match when={vm.remedies().state === 'ready' && items().length === 0}>
            <p class="text-xs text-secondary" data-testid="fleet-remedies-none">
              {near()
                ? 'Nothing to do: this is a healthy load.'
                : 'Nothing to improve: no remedy is offered.'}
            </p>
          </Match>
          <Match when={vm.remedies().state === 'ready'}>
            <Show when={state() === 'remedies-left'}>
              <p class="mb-1 text-[11px] text-secondary" data-testid="fleet-remedies-left">
                What's left before the practical limit
              </p>
            </Show>
            <ul class="space-y-1">
              <For each={items()}>
                {(r, i) => (
                  <li>
                    <button
                      type="button"
                      class={`flex w-full items-center gap-2 rounded-md px-2.5 py-1.5 text-left text-xs focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active disabled:cursor-default ${
                        i() === 0
                          ? 'bg-brand-primary/15 font-medium text-heading hover:bg-brand-primary/25'
                          : 'text-primary hover:bg-surface-hover'
                      }`}
                      disabled={!r.href}
                      onClick={() => vm.runRemedy(r)}
                      data-testid="fleet-remedy"
                      data-kind={r.kind}
                    >
                      <span class="min-w-0 flex-1">{r.summary}</span>
                      <Show when={r.href}>
                        <span class="text-secondary" aria-hidden="true">
                          ›
                        </span>
                      </Show>
                    </button>
                  </li>
                )}
              </For>
            </ul>
          </Match>
          <Match when={true}>
            <Unavailable feed={vm.remedies()} what="Remedies" height={40} />
          </Match>
        </Switch>
      </div>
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
      <div class="mb-1.5 flex items-baseline justify-between">
        <h3 class={LABEL}>Capacity now</h3>
        <span class="text-[10px] text-muted">sustainable sessions · trend over {vm.range()}</span>
      </div>
      <div role="list" aria-label="You, accounts, machines and ready work in sustainable sessions">
        <For each={CAPACITY_ROWS}>
          {f => {
            const v = () => supply(f);
            const limiting = () => (vm.pool() ? binds(vm.pool()!.state, f) : false);
            return (
              <div role="listitem">
                <button
                  type="button"
                  class="grid w-full grid-cols-[5rem_1fr_2.25rem_4.5rem_0.75rem] items-center gap-2 rounded-md px-1.5 py-1 text-left hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
                  onClick={() => vm.toggleNode(1, `factor:${f}`)}
                  aria-expanded={vm.path()[1] === `factor:${f}`}
                  data-node={`factor:${f}`}
                  title={`${FACTOR_NAME[f]} capacity`}
                  aria-label={`${CAPACITY_NAME[f]}: ${v() === null ? proxy(vm, f) : `${fmtSessions(v()!)} sessions`}${limiting() ? ', the bottleneck' : ''}. Show the ${FACTOR_NAME[f].toLowerCase()} details`}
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
                  <span class="text-xs text-muted" aria-hidden="true">
                    ›
                  </span>
                </button>
                <Show when={vm.path()[1] === `factor:${f}`}>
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
      <Show when={vm.pool()}>
        {p => (
          <p class="mt-1 px-1.5 text-[11px] text-secondary">
            The rule is what runs ({fmtSessions(p().throughput)}); a bar past it is spare.
          </p>
        )}
      </Show>
    </section>
  );
}

/** What goes unused: the perishable surplus first, then other pools in deficit. */
function Waste(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const snapshot = () => {
    const b = vm.balance();
    return b.state === 'ready' ? b.value : null;
  };
  const lines = () => perishableLines(snapshot(), vm.now());
  const otherPools = createMemo(() =>
    (snapshot()?.pools ?? [])
      .filter(
        p =>
          p.pool !== 'any' &&
          p.state !== 'balanced' &&
          p.state !== 'unknown' &&
          (p.deficit_sessions ?? 0) > 0,
      )
      .sort((a, b) => (b.deficit_sessions ?? 0) - (a.deficit_sessions ?? 0))
      .slice(0, 2),
  );
  return (
    <section data-testid="fleet-waste">
      <h3 class={`${LABEL} mb-1`}>Going to waste</h3>
      <Show
        when={snapshot()}
        fallback={<p class="text-xs text-muted">Not measured yet. {GAP_NEEDS.balance}</p>}
      >
        <Show
          when={lines().length > 0}
          fallback={<p class="text-xs text-secondary">Nothing perishable is going unused.</p>}
        >
          <For each={lines()}>
            {line => (
              <p
                class="flex items-center gap-1.5 text-xs text-status-waiting-text"
                data-testid="fleet-perishable"
              >
                <span aria-hidden="true">⚠</span>
                {line}
              </p>
            )}
          </For>
        </Show>
        <For each={otherPools()}>
          {p => (
            <p class="text-xs text-primary" data-testid="fleet-other-pool">
              {p.label}: its bottleneck is{' '}
              {p.state
                .split('+')
                .map(f => BOTTLENECK_PHRASE[f as Factor] ?? f)
                .join(' and ')}{' '}
              ({fmtSessions(p.throughput)} of{' '}
              {fmtSessions(p.throughput + (p.deficit_sessions ?? 0))})
            </p>
          )}
        </For>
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
      : `the bottleneck became ${state
          .split('+')
          .map(f => BOTTLENECK_PHRASE[f as Factor] ?? f)
          .join(' and ')}`;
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
 * The CPU indicator's two views as a dot pager under it (the operator,
 * 2026-11-25: "simple dot-like pickers"): the fleet over time, or each
 * machine now. The choice is the user's `ui.fleet.cpuView`.
 */
function CpuViewPager(props: { vm: FleetPulseVM }): JSX.Element {
  const views: Array<[FleetCpuView, string]> = [
    ['series', 'Over time'],
    ['machines', 'Each machine now'],
  ];
  return (
    <div class="flex items-center justify-center gap-2 pt-0.5">
      <div role="radiogroup" aria-label="Fleet CPU view" class="flex items-center gap-1.5">
        <For each={views}>
          {([id, label]) => (
            <button
              type="button"
              role="radio"
              aria-checked={props.vm.cpuView() === id}
              aria-label={label}
              title={label}
              class="flex h-5 w-5 items-center justify-center rounded-full focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
              onClick={() => props.vm.setCpuView(id)}
              data-testid={`fleet-cpu-view-${id}`}
            >
              <span
                class={`block h-2 w-2 rounded-full ${
                  props.vm.cpuView() === id ? 'bg-brand-primary' : 'border border-text-secondary'
                }`}
              />
            </button>
          )}
        </For>
      </div>
      <span class="text-[10px] text-secondary">
        {props.vm.cpuView() === 'series' ? 'Over time' : 'Each machine now'}
      </span>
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

/** "5h12" from seconds. */
const hoursMinutes = (seconds: number) => {
  const h = Math.floor(seconds / 3600);
  const m = Math.round((seconds % 3600) / 60);
  return h ? `${h}h${String(m).padStart(2, '0')}` : `${m}m`;
};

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
  };
}

/** "Resolved without you": the answers the manager or an automatic answer gave, and their share. */
function withoutYou(r: { answers: number; forYou: number } | null): string | null {
  if (!r) return null;
  const all = r.answers + r.forYou;
  return all ? `${r.forYou} (${Math.round((r.forYou / all) * 100)}%)` : '0';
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
        <div
          role="radiogroup"
          aria-label="Activity span"
          class="inline-flex rounded-md border border-bdr-subtle p-0.5"
        >
          <For each={ACTIVITY_SPANS}>
            {span => (
              <button
                type="button"
                role="radio"
                aria-checked={vm.activitySpan() === span}
                class={`rounded px-2 py-0.5 text-[11px] tabular-nums focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
                  vm.activitySpan() === span
                    ? 'bg-surface-hover font-semibold text-heading'
                    : 'text-secondary hover:text-heading'
                }`}
                onClick={() => vm.setActivitySpan(span)}
                data-testid={`fleet-activity-span-${span}`}
              >
                {span}
              </button>
            )}
          </For>
        </div>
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
            total={hoursMinutes(spanTotals()?.activeSeconds ?? 0)}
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
              total={hoursMinutes(s.total)}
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
        today: aT && hoursMinutes(aT.activeSeconds),
        span: aS && hoursMinutes(aS.activeSeconds),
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
        today: rT && String(rT.answers),
        span: rS && String(rS.answers),
        feed: vm.spanResponses(),
      },
      {
        id: 'without-you',
        label: 'Resolved without you',
        today: withoutYou(rT),
        span: withoutYou(rS),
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
      class="grid grid-cols-4 gap-1.5"
      role="list"
      aria-label="Your numbers, today and over the span"
      data-testid="fleet-operator-numbers"
    >
      <For each={cells()}>
        {c => (
          <div
            role="listitem"
            class="rounded-md bg-surface-inset px-2 py-1.5"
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
        `flex-none rounded px-1.5 py-0.5 text-[11px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
          open()
            ? 'bg-surface-hover font-semibold text-heading'
            : 'text-secondary hover:text-heading'
        }`
      }
      aria-expanded={open()}
      aria-label={props.label}
      onClick={() => props.vm.toggleNode(props.level, props.id)}
      data-node={props.id}
      data-testid={`fleet-node-${props.id}`}
    >
      {props.children}
      <span class={`ml-1 inline-block ${open() ? 'rotate-90' : ''}`} aria-hidden="true">
        ›
      </span>
    </button>
  );
}

/**
 * An open node's area: full width below its row, pushing what follows down.
 * Opened by the user, it takes the focus and scrolls into view (following
 * `ui.motion`); opened by a deep link, it just shows.
 */
function NodeArea(props: {
  vm: FleetPulseVM;
  level: number;
  id: string;
  title: string;
  children: JSX.Element;
}): JSX.Element {
  let heading: HTMLHeadingElement | undefined;
  onMount(() => {
    const opener = document.querySelector(`[data-node="${CSS.escape(props.id)}"]`);
    if (opener && opener === document.activeElement) {
      heading?.focus();
      scrollIntoView(heading, { block: 'nearest' });
    }
  });
  return (
    <section
      class={`rounded-lg border border-bdr-subtle ${props.level > 0 ? 'mt-1 bg-surface-inset/40' : 'bg-surface-inset/30'} px-3 py-2.5`}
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
          onClick={() => props.vm.closeNode(props.level)}
          data-testid={`fleet-area-close-${props.id}`}
        >
          ×
        </button>
      </div>
      <div class="space-y-3">{props.children}</div>
    </section>
  );
}

/** The open path as breadcrumbs, each closing what is open below it, and Collapse all. */
function TreeTrail(props: { vm: FleetPulseVM }): JSX.Element {
  return (
    <Show when={props.vm.path().length > 0}>
      <nav
        class="sticky top-0 z-10 -mx-5 -mt-4 flex items-center gap-1 border-b border-bdr-subtle bg-surface-popup px-5 py-1.5 text-[11px]"
        aria-label="Open details"
        data-testid="fleet-trail"
      >
        <button
          type="button"
          class="text-secondary hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
          onClick={() => props.vm.collapseAll()}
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
                onClick={() => props.vm.closeNode(i() + 1)}
              >
                {nodeLabel(id)}
              </button>
            </>
          )}
        </For>
        <button
          type="button"
          class="ml-auto text-secondary hover:text-heading focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
          onClick={() => props.vm.collapseAll()}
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
              : `Now ${fmtSessions(supplyOf(vm.pool(), f())!)} sessions${binds(vm.pool()!.state, f()) ? ', the limit.' : '.'}`}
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
              Their tokens were worth {usd(subscriptionUsd())} at API rates; the subscriptions cost{' '}
              {usd(cost()!)} over the same days (their prices, prorated).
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
  const rows = createMemo(() =>
    (cpuRows(vm) ?? [])
      .map(e => ({ e, d: cpuDemand(e) }))
      .sort((a, b) => Number(b.e.online) - Number(a.e.online) || b.d.demand - a.d.demand),
  );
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
          <span class="text-right">Pressure</span>
          <span class="text-right">Cores</span>
          <span class="text-right">Sessions</span>
          <span />
        </div>
        <For each={rows()}>
          {r => {
            const id = `host:${r.e.executor}`;
            return (
              <div role="listitem">
                <button
                  type="button"
                  class="grid w-full grid-cols-[1fr_4rem_4rem_3rem_4rem_1.25rem] items-center gap-2 rounded-md px-1.5 py-1 text-left text-xs hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
                  aria-expanded={vm.path()[1] === id}
                  onClick={() => vm.toggleNode(1, id)}
                  data-node={id}
                  data-testid={`fleet-node-${id}`}
                >
                  <span class={r.e.online ? 'text-primary' : 'text-muted'}>
                    {r.e.executor}
                    {r.e.online ? '' : ' (offline)'}
                  </span>
                  <span
                    class={`text-right tabular-nums ${r.d.overloaded ? 'text-status-error-text' : 'text-primary'}`}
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
                  <span class="text-xs text-muted" aria-hidden="true">
                    ›
                  </span>
                </button>
                <Show when={vm.path()[1] === id}>
                  <NodeArea vm={vm} level={1} id={id} title={`${r.e.executor} over ${vm.range()}`}>
                    <HostDetail vm={vm} executor={r.e.executor} />
                  </NodeArea>
                </Show>
              </div>
            );
          }}
        </For>
      </div>
    </Show>
  );
}

/** One machine's busy share and sessions over the drill-down's range (G4's per-executor history). */
function HostDetail(props: { vm: FleetPulseVM; executor: string }): JSX.Element {
  const series = () => {
    const h = props.vm.executorHistory();
    return h.state === 'ready' ? (h.value.find(x => x.executor === props.executor) ?? null) : null;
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
          title={`${props.executor}: busy share of its cores`}
          series={[
            { id: 'busy', label: 'Busy share', points: s().points, smooth: true, area: true },
          ]}
          reference={{ value: CPU_TARGET, label: `Ideal ${Math.round(CPU_TARGET * 100)}%` }}
          span={props.vm.rangeSpan()}
          domainFloor={1}
          format={shareFmt}
          formatTime={timeFormat(props.vm.range())}
          height={80}
          testId={`fleet-host-${props.executor}`}
        />
      )}
    </Show>
  );
}

/** Lines changed per language, as one bar each of added, edited and removed. */
function LanguageRows(props: {
  rows: Array<{ language: string; added: number; edited: number; removed: number }>;
  testId: string;
}): JSX.Element {
  const max = () => Math.max(1, ...props.rows.map(r => r.added + r.edited + r.removed));
  return (
    <div class="space-y-1" data-testid={props.testId}>
      <For each={props.rows}>
        {r => (
          <div
            class="grid grid-cols-[6rem_1fr_9rem] items-center gap-2 text-xs"
            data-language={r.language}
          >
            <span class="text-primary">{r.language}</span>
            <span class="flex h-2 overflow-hidden rounded-sm bg-surface-hover" aria-hidden="true">
              <span
                class="h-full bg-status-success"
                style={{ width: `${(r.added / max()) * 100}%` }}
              />
              <span
                class="h-full bg-brand-primary"
                style={{ width: `${(r.edited / max()) * 100}%` }}
              />
              <span
                class="h-full bg-status-error"
                style={{ width: `${(r.removed / max()) * 100}%` }}
              />
            </span>
            <span class="text-right tabular-nums text-secondary">
              +{fmtCount(r.added)} ~{fmtCount(r.edited)} −{fmtCount(r.removed)}
            </span>
          </div>
        )}
      </For>
      <p class="text-[10px] text-muted">Added (+, green) · edited (~) · removed (−, red)</p>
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
              return (
                <div role="listitem">
                  <button
                    type="button"
                    class="grid w-full grid-cols-[8rem_1fr_3rem_1.25rem] items-center gap-2 rounded-md px-1.5 py-1 text-left text-xs hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
                    aria-expanded={vm.path()[1] === id}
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
                    <span class="text-right tabular-nums text-heading">{r.commits}</span>
                    <span class="text-muted" aria-hidden="true">
                      ›
                    </span>
                  </button>
                  <Show when={vm.path()[1] === id}>
                    <NodeArea
                      vm={vm}
                      level={1}
                      id={id}
                      title={`${r.repository}: lines per language`}
                    >
                      <LanguageRows
                        rows={r.by_language}
                        testId={`fleet-repo-${r.repository}-languages`}
                      />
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

/** Lines changed in detail: per language over every repository. */
function LinesDetail(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const rows = createMemo(() => {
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
  });
  return (
    <Show
      when={rows()}
      fallback={<Unavailable feed={vm.gitActivity()} what="Lines changed" height={40} />}
    >
      {r => <LanguageRows rows={r()} testId="fleet-lines-languages" />}
    </Show>
  );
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
        sub: null,
        feed: vm.spanResponses(),
      },
      {
        id: 'answers',
        label: 'Your answers',
        value: r ? String(r.answers) : null,
        sub: t.median() ? `median ${t.median()}` : null,
        feed: vm.spanResponses(),
      },
      {
        id: 'active',
        label: 'Active time',
        value: a ? hoursMinutes(a.activeSeconds) : null,
        sub: null,
        feed: vm.spanAttention(),
      },
      {
        id: 'commits',
        label: 'Commits',
        value: g ? String(g.repositories.reduce((n, x) => n + x.commits, 0)) : null,
        sub: lines ? `+${fmtCount(lines.added)} / −${fmtCount(lines.removed)} lines` : null,
        feed: vm.gitActivity(),
      },
    ];
  });
  const open = () => (SUMMARY_NODES.includes(vm.path()[0] ?? '') ? vm.path()[0]! : null);
  return (
    <section class="@container/you" data-testid="fleet-operator-summary">
      <div class="mb-1 flex items-baseline justify-between">
        <h3 class={LABEL}>You</h3>
        <span class="text-[10px] text-muted">{SPAN_WORDS[vm.activitySpan()]}</span>
      </div>
      <div
        class="grid grid-cols-4 gap-1.5 @max-[420px]/you:grid-cols-2"
        role="list"
        aria-label={`Your numbers, ${SPAN_WORDS[vm.activitySpan()]}`}
      >
        <For each={cells()}>
          {c => {
            const body = (
              <>
                <div class="truncate text-[10px] text-secondary">{c.label}</div>
                <div class="text-sm font-semibold tabular-nums text-heading">{c.value ?? '–'}</div>
                <Show when={c.value !== null && c.sub}>
                  <div class="truncate text-[10px] tabular-nums text-muted">{c.sub}</div>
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
                <Show when={true}>
                  <button
                    type="button"
                    class={`w-full rounded-md px-2 py-1.5 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active ${
                      open() === c.id
                        ? 'bg-surface-hover ring-1 ring-brand-primary'
                        : 'bg-surface-inset hover:bg-surface-hover'
                    }`}
                    aria-expanded={open() === c.id}
                    onClick={() => vm.toggleNode(0, c.id)}
                    data-node={c.id}
                    data-testid={`fleet-node-${c.id}`}
                  >
                    {body}
                  </button>
                </Show>
              </div>
            );
          }}
        </For>
      </div>
      <Show when={open()}>
        {id => (
          <div class="mt-2">
            <NodeArea vm={vm} level={0} id={id()} title={nodeLabel(id())}>
              <Switch>
                <Match when={id() === 'commits'}>
                  <CommitsDetail vm={vm} />
                  <div class="text-[11px] text-secondary">
                    Lines changed per language, every repository
                  </div>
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

/** A root row that opens a group below it (Capacity and waste, What changed). */
function RootNode(props: {
  vm: FleetPulseVM;
  id: string;
  hint: string;
  children: JSX.Element;
}): JSX.Element {
  const open = () => props.vm.path()[0] === props.id;
  return (
    <section data-testid={`fleet-root-${props.id}`}>
      <button
        type="button"
        class="flex w-full items-center gap-2 rounded-lg border border-bdr-subtle px-3 py-2 text-left hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
        aria-expanded={open()}
        onClick={() => props.vm.toggleNode(0, props.id)}
        data-node={props.id}
        data-testid={`fleet-node-${props.id}`}
      >
        <span class={`text-xs text-muted ${open() ? 'rotate-90' : ''}`} aria-hidden="true">
          ›
        </span>
        <span class="text-[13px] font-semibold text-heading">{nodeLabel(props.id)}</span>
        <span class="ml-auto truncate text-[11px] text-secondary">{props.hint}</span>
      </button>
      <Show when={open()}>
        <div class="mt-1">
          <NodeArea vm={props.vm} level={0} id={props.id} title={nodeLabel(props.id)}>
            {props.children}
          </NodeArea>
        </div>
      </Show>
    </section>
  );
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
          <NodeArea vm={vm} level={0} id={id()} title={`${nodeLabel(id())} in detail`}>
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
      <div class="space-y-2" data-testid="fleet-explore">
        <RootNode
          vm={vm}
          id="capacity"
          hint={
            vm.pool()
              ? 'the four capacities, their trends and what goes unused'
              : 'what each capacity reports today'
          }
        >
          <Capacities vm={vm} />
          <Waste vm={vm} />
        </RootNode>
        <RootNode vm={vm} id="changes" hint="the bottleneck over time">
          <Changes vm={vm} />
        </RootNode>
      </div>
    </>
  );
}

export function FleetDialog(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  // Escape closes the deepest open node first, its opener taking the focus
  // back; with nothing open it closes the dialog (the Modal's own rule).
  const onKey = (e: KeyboardEvent) => {
    const p = vm.path();
    if (e.key !== 'Escape' || p.length === 0) return;
    e.preventDefault();
    const id = p[p.length - 1]!;
    vm.closeNode(p.length - 1);
    queueMicrotask(() =>
      (document.querySelector(`[data-node="${CSS.escape(id)}"]`) as HTMLElement | null)?.focus(),
    );
  };
  return (
    <Modal
      title="Fleet"
      subtitle={<span data-testid="fleet-dialog-header">{vm.header()}</span>}
      onClose={() => vm.close()}
      size="md"
      testId="fleet-dialog"
      bodyClass="px-5 py-4"
      panelAttrs={{ 'data-view': vm.view(), 'data-path': vm.path().join('/') }}
    >
      <div class="space-y-4" onKeyDown={onKey}>
        <Overview vm={vm} />
      </div>
    </Modal>
  );
}
