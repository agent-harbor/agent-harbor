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
 * Overview: the vital signs (active sessions, burn rate against the target,
 * waiting on you) with the last hour's plot of the burn; the balance (the
 * headline, one bar per factor on a common scale with the throughput rule,
 * other pools in deficit, perishable surplus); the fleet rows (machines,
 * accounts, work); the offered remedies.
 *
 * A factor's bar is a button: it opens that factor's drill-down in place
 * (a back button returns), with its time range (1 h, 24 h, 7 d) above the
 * plots it scopes. A plot whose data the server does not serve shows the
 * designed unavailable state naming what is missing.
 */

import { For, Match, Show, Switch, createMemo, type JSX } from 'solid-js';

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
import { formatRate } from '@agent-harbor/webui-shared/lib/fleet-summary/burn-grade';
import {
  CPU_TARGET,
  type ExecutorCpu,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import {
  FACTORS,
  GAP_NEEDS,
  binds,
  fmtSessions,
  lossSeries,
  sessionHours,
  type BalancePool,
  type BalanceSnapshot,
  type Factor,
  type Feed,
  type FleetGap,
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import { ResponseIcon, burnGlyph } from './FleetPulseStrip';
import type { FleetPulseVM } from './fleet-pulse-vm';

const FACTOR_NAME: Record<Factor, string> = {
  inference: 'Inference',
  compute: 'Compute',
  backlog: 'Backlog',
};

const FACTOR_BLURB: Record<Factor, string> = {
  inference: 'LLM quota on your accounts, in sessions it can sustain for the next 5 hours.',
  compute: 'Room on your executors for more sessions, by CPU, memory and slots.',
  backlog: 'Ready work: running sessions plus milestones and issues ready to start.',
};

const LABEL = 'text-[11px] font-semibold uppercase tracking-wide text-secondary';

const clockTime = (t: number) =>
  new Date(t).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });
const dayTime = (t: number) =>
  new Date(t).toLocaleString(undefined, { weekday: 'short', hour: '2-digit', minute: '2-digit' });
const timeFormat = (range: SummaryRange) => (range === '7d' ? dayTime : clockTime);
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

/** One factor's bar on the common scale, with the throughput rule; a button that drills in. */
function FactorBar(props: {
  factor: Factor;
  pool: BalancePool | undefined;
  max: number;
  onSelect: () => void;
}): JSX.Element {
  const supply = () => props.pool?.[props.factor] ?? null;
  const binding = () => (props.pool ? binds(props.pool.state, props.factor) : false);
  const pct = (v: number) => `${Math.min(100, (v / (props.max || 1)) * 100)}%`;
  return (
    <button
      type="button"
      class="group grid w-full grid-cols-[5.5rem_1fr_3rem_1rem] items-center gap-2 rounded-md px-2 py-1.5 text-left hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active"
      onClick={() => props.onSelect()}
      aria-label={`${FACTOR_NAME[props.factor]}: ${supply() === null ? 'not reported' : `${fmtSessions(supply()!)} sessions`}${binding() ? ', limiting' : ''}. Show the ${FACTOR_NAME[props.factor].toLowerCase()} details`}
      data-testid={`fleet-factor-${props.factor}`}
      data-binding={binding() ? '' : undefined}
    >
      <span class={`text-xs ${binding() ? 'font-semibold text-heading' : 'text-primary'}`}>
        {FACTOR_NAME[props.factor]}
      </span>
      <span class="relative h-2.5 rounded-full bg-surface-inset" aria-hidden="true">
        <Show
          when={props.pool && supply() !== null}
          fallback={
            <span class="absolute inset-0 rounded-full border border-dashed border-bdr-interactive" />
          }
        >
          {/* Up to the throughput: solid. Past it: the slack, light. */}
          <span
            class={`absolute inset-y-0 left-0 rounded-full ${binding() ? 'bg-brand-primary' : 'bg-status-neutral'} opacity-35`}
            style={{ width: pct(supply()!) }}
          />
          <span
            class={`absolute inset-y-0 left-0 rounded-full ${binding() ? 'bg-brand-primary' : 'bg-status-neutral'}`}
            style={{ width: pct(Math.min(supply()!, props.pool!.throughput)) }}
          />
          <span
            class="absolute -inset-y-1 w-0.5 rounded-full bg-heading"
            style={{ left: `calc(${pct(props.pool!.throughput)} - 1px)` }}
            data-rule=""
          />
        </Show>
      </span>
      <span class="text-right text-xs tabular-nums text-heading">
        {supply() === null ? '–' : fmtSessions(supply()!)}
      </span>
      <span class="text-secondary group-hover:text-heading" aria-hidden="true">
        ›
      </span>
    </button>
  );
}

function BalanceSection(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const snapshot = () => {
    const b = vm.balance();
    return b.state === 'ready' ? b.value : null;
  };
  const max = () => {
    const p = vm.pool();
    return p ? Math.max(p.compute, p.inference, p.backlog) * 1.05 : 1;
  };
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
  const perishable = () => firstPerishable(snapshot(), vm.now());
  return (
    <section class="space-y-1.5" data-testid="fleet-balance">
      <h3 class={LABEL}>Balance</h3>
      <Show
        when={vm.headline()}
        fallback={
          <Show
            when={vm.balance().state !== 'loading'}
            fallback={<p class="text-sm text-muted">Reading the balance…</p>}
          >
            <p class="text-xs text-secondary" data-testid="fleet-balance-unavailable">
              {vm.balance().state === 'unavailable'
                ? GAP_NEEDS.balance
                : 'The balance could not be read.'}{' '}
              The factors below still show what the server records.
            </p>
          </Show>
        }
      >
        <p class="text-sm font-semibold text-heading" data-testid="fleet-headline">
          {vm.headline()}
        </p>
      </Show>
      <div
        class="-mx-2"
        role="list"
        aria-label="Inference, compute and backlog in sustainable sessions"
      >
        <For each={FACTORS}>
          {f => (
            <div role="listitem">
              <FactorBar factor={f} pool={vm.pool()} max={max()} onSelect={() => vm.select(f)} />
            </div>
          )}
        </For>
      </div>
      <Show when={vm.pool()}>
        <p class="pl-[6.5rem] text-[11px] text-secondary">
          The rule marks the throughput, {fmtSessions(vm.pool()!.throughput)} sessions; past it is
          slack.
        </p>
      </Show>
      <For each={otherPools()}>
        {p => (
          <p class="text-xs text-primary" data-testid="fleet-other-pool">
            {p.label}: limited by {p.state.split('+').join(' and ')} ({fmtSessions(p.throughput)} of{' '}
            {fmtSessions(p.throughput + (p.deficit_sessions ?? 0))})
          </p>
        )}
      </For>
      <Show when={perishable()}>
        <p
          class="flex items-center gap-1.5 text-xs text-status-waiting-text"
          data-testid="fleet-perishable"
        >
          <span aria-hidden="true">⚠</span>
          {perishable()}
        </p>
      </Show>
    </section>
  );
}

/** The popup's perishable line: quota resetting within 24 h, or rented compute idle over an hour. */
export function firstPerishable(snapshot: BalanceSnapshot | null, now: number): string | null {
  for (const p of snapshot?.perishable ?? []) {
    if (p.kind === 'quota_resetting_unused') {
      const hours = (Date.parse(p.resets_at) - now) / 3_600_000;
      if (hours >= 0 && hours <= 24) {
        return `${hoursFmt(p.session_hours)} session-hours of quota reset unused in ${Math.max(1, Math.round(hours))} h`;
      }
    } else if (p.idle_hours > 1) {
      return `${p.executor} has idled ${hoursFmt(p.idle_hours)} h (rented)`;
    }
  }
  return null;
}

function FleetRows(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const machines = () => {
    const b = vm.balance();
    if (b.state === 'ready') {
      const m = b.value.fleet.machines;
      const parts = [`${m.room} room`, `${m.ok} ok`, `${m.full} full`].filter(
        p => !p.startsWith('0 '),
      );
      if (m.offline > 0) parts.push(`${m.offline} offline`);
      return parts.join(' · ');
    }
    const live = vm.machines();
    if (!live) return null;
    return `${live.online} online${live.offline > 0 ? ` · ${live.offline} offline` : ''}`;
  };
  const accounts = () => {
    const a = vm.accounts();
    if (a.state !== 'ready') return null;
    const s = a.value;
    const parts = [`${s.usable} usable`];
    if (s.atLimit > 0)
      parts.push(
        `${s.atLimit} at a limit${s.soonestAvailableAt ? ` (back ${clockTime(s.soonestAvailableAt)})` : ''}`,
      );
    if (s.needsSignIn > 0)
      parts.push(`${s.needsSignIn} need${s.needsSignIn === 1 ? 's' : ''} sign-in`);
    if (s.unknown > 0) parts.push(`${s.unknown} unknown`);
    return parts.join(' · ');
  };
  const work = () => {
    const f = vm.latest();
    const parts: string[] = [];
    if (f) parts.push(`${f.activeAgents} running`);
    const b = vm.balance();
    if (b.state === 'ready') parts.push(`${b.value.fleet.work.ready} ready`);
    const w = vm.waitingOnYou();
    if (w !== null) parts.push(`${w} on you`);
    return parts.length > 0 ? parts.join(' · ') : null;
  };
  const Row = (p: { name: string; value: string | null; href?: string; testId: string }) => (
    <div class="grid grid-cols-[5.5rem_1fr_auto] items-baseline gap-2 py-1" data-testid={p.testId}>
      <span class="text-xs text-secondary">{p.name}</span>
      <span class="min-w-0 truncate text-xs text-primary">
        {p.value ?? <span class="text-muted">not reported</span>}
      </span>
      <Show when={p.href}>
        <button
          type="button"
          class="btn btn-ghost btn-sm text-xs"
          onClick={() => vm.navigate(p.href!)}
        >
          Open ›
        </button>
      </Show>
    </div>
  );
  return (
    <section data-testid="fleet-rows">
      <h3 class={`${LABEL} mb-1`}>Fleet</h3>
      <Row name="Machines" value={machines()} testId="fleet-row-machines" />
      <Row
        name="Accounts"
        value={accounts()}
        href="/portal/account-limits"
        testId="fleet-row-accounts"
      />
      <Row name="Work" value={work()} testId="fleet-row-work" />
    </section>
  );
}

function RemediesSection(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const items = () => {
    const r = vm.remedies();
    return r.state === 'ready' ? r.value.slice(0, 3) : [];
  };
  return (
    <section data-testid="fleet-remedies">
      <h3 class={`${LABEL} mb-1`}>Remedies</h3>
      <Switch>
        <Match when={vm.remedies().state === 'ready' && items().length === 0}>
          <p class="text-xs text-secondary">Nothing to remedy: no remedy is offered.</p>
        </Match>
        <Match when={vm.remedies().state === 'ready'}>
          <ul class="-mx-2">
            <For each={items()}>
              {r => (
                <li>
                  <button
                    type="button"
                    class="flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-xs text-primary hover:bg-surface-hover focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-border-active disabled:cursor-default disabled:hover:bg-transparent"
                    disabled={!r.href}
                    onClick={() => vm.runRemedy(r)}
                    data-testid="fleet-remedy"
                    data-kind={r.kind}
                  >
                    <span class="w-16 flex-none text-[11px] text-secondary">
                      {r.kind === 'release' ? 'Release' : FACTOR_NAME[r.kind]}
                    </span>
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
    </section>
  );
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
  if (c.offline > 0) parts.push(`${c.offline} offline (hatched)`);
  return parts.length > 0 ? parts.join(' · ') : 'At the ideal';
}

function VitalSigns(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const tile = 'min-w-0 rounded-lg bg-surface-inset px-3 py-2';
  const covered = () => {
    const from = vm.coveredFrom();
    return from !== null && from > vm.span().from + 60_000
      ? `since ${clockTime(from)}`
      : 'last hour';
  };
  return (
    <section class="space-y-2" data-testid="fleet-vitals">
      <h3 class={LABEL}>Vital signs</h3>
      <Show
        when={vm.latest()}
        fallback={
          <Unavailable
            feed={
              vm.activityState() === 'unavailable'
                ? { state: 'unavailable', gap: 'activity' }
                : { state: 'loading' }
            }
            what="Fleet activity"
            height={56}
          />
        }
      >
        {frame => (
          <>
            <div class="grid grid-cols-3 gap-2">
              <div class={tile} data-testid="fleet-vital-sessions">
                <div class="text-[11px] text-secondary">Sessions</div>
                <div class="flex items-baseline gap-2">
                  <span class="text-lg font-semibold tabular-nums text-heading">
                    {frame().activeAgents}
                  </span>
                  <span class="text-[11px] text-secondary">working</span>
                  <Show when={vm.waitingOnYou() !== null}>
                    <span class="text-sm font-semibold tabular-nums text-status-waiting-text">
                      {vm.waitingOnYou()}
                    </span>
                    <span class="text-[11px] text-secondary">waiting</span>
                  </Show>
                </div>
                <Sparkline
                  class="mt-1 block h-4 w-full text-brand-primary"
                  points={vm.sessionsSeries()}
                  extra={[
                    { points: vm.waitingSeries(), class: 'text-status-waiting', dashed: true },
                  ]}
                  span={vm.span()}
                  step
                  fit
                  label={`Working sessions, and waiting for your input dashed, ${covered()}`}
                />
                <div class="mt-1 text-[11px] text-secondary" data-testid="fleet-response">
                  <Show
                    when={vm.responseStat()}
                    fallback={<span class="text-muted">No session waits for you.</span>}
                  >
                    {stat => (
                      <span
                        title={stat().kind === 'oldest' ? GAP_NEEDS['response-times'] : undefined}
                      >
                        <ResponseIcon kind={stat().kind} />
                        {stat().kind === 'median' ? 'You answer' : 'Waiting'}: {stat().detail}
                      </span>
                    )}
                  </Show>
                </div>
              </div>
              <div class={tile} data-testid="fleet-vital-burn">
                <div class="text-[11px] text-secondary">Burn rate</div>
                <div class="flex items-baseline gap-1">
                  <span class="text-lg font-semibold tabular-nums text-heading">
                    {vm.burn()?.rateText}
                  </span>
                  <span class="text-[11px] text-secondary">tok/s</span>
                </div>
                <div
                  class={`text-[11px] ${STATUS_TEXT_CLASS[vm.burn()?.tone ?? 'neutral']}`}
                  data-testid="fleet-burn-detail"
                >
                  <span aria-hidden="true">{burnGlyph(vm.burn()?.position ?? 'untargeted')} </span>
                  {vm.burn()?.detail}
                </div>
              </div>
              <div class={tile} data-testid="fleet-vital-cpu">
                <div class="text-[11px] text-secondary">Fleet CPU</div>
                <Show
                  when={vm.cpu()}
                  fallback={<div class="text-lg font-semibold text-muted">–</div>}
                >
                  {c => (
                    <div class="flex items-baseline gap-1">
                      <span class="text-lg font-semibold tabular-nums text-heading">
                        {Math.round(c().meanUtil * 100)}%
                      </span>
                      <span class="text-[11px] text-secondary">{vm.executorLabel()}</span>
                    </div>
                  )}
                </Show>
                <CpuProfile
                  class="mt-1 h-4 w-full"
                  executors={cpuRows(vm)}
                  counts={vm.executorCounts()}
                  label={cpuLabel(vm)}
                />
                <div class="mt-1 text-[11px] text-secondary" data-testid="fleet-cpu-detail">
                  {cpuDetail(vm)}
                </div>
              </div>
            </div>
            <TimeSeriesChart
              title={`Token burn, ${covered()}, in tokens per second`}
              series={[{ id: 'burn', label: 'Burn rate', points: vm.burnSeries(), area: true }]}
              span={vm.span()}
              format={v => formatRate(v)}
              formatTime={clockTime}
              reference={
                frame().targetTokensPerSec > 0
                  ? {
                      value: frame().targetTokensPerSec,
                      label: `Target ${formatRate(frame().targetTokensPerSec)}`,
                    }
                  : null
              }
              height={96}
              testId="fleet-burn-chart"
            />
            <Show when={covered() !== 'last hour'}>
              <p class="text-[11px] text-muted" data-testid="fleet-burn-coverage">
                Recorded {covered()}, when this page opened. {GAP_NEEDS['activity-history']}
              </p>
            </Show>
          </>
        )}
      </Show>
    </section>
  );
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
      supply: samples.map(s => ({ t: s.t, v: s[props.factor] })),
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
      'Sessions your quota and ready work could have run while the executors had no room: min(inference, backlog) − compute, in the hours compute bound.',
    figure: h => `${h} session-hours lost`,
  },
  inference: {
    title: 'Compute idle for want of accounts',
    blurb:
      'Sessions the executors had room for and ready work to fill while no account could serve them: min(compute, backlog) − inference, in the hours inference bound.',
    figure: h => `${h} session-hours idle`,
  },
  backlog: {
    title: 'Capacity starved of ready work',
    blurb:
      'Sessions quota and executors could have run with nothing ready: min(compute, inference) − backlog, in the hours the backlog bound.',
    figure: h => `${h} session-hours starved`,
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
        blurb={`One bar per executor, most loaded first. The dashed rectangle is the ideal (${Math.round(CPU_TARGET * 100)}% of each machine's cores): a healthy fleet fills it; idle machines leave it incomplete; CPU demand the cores cannot serve (PSI CPU pressure, else load beyond the cores, or steal) rises above it, shaded toward red; offline machines are the hatched slots at the right, in proportion to their number.`}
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

export function FleetDialog(props: { vm: FleetPulseVM }): JSX.Element {
  const vm = props.vm;
  const factor = () => (vm.view() === 'overview' ? null : (vm.view() as Factor));
  return (
    <Modal
      title={factor() ? `Fleet · ${FACTOR_NAME[factor()!]}` : 'Fleet'}
      subtitle={<span data-testid="fleet-dialog-header">{vm.header()}</span>}
      onClose={() => vm.close()}
      size="md"
      testId="fleet-dialog"
      bodyClass="px-5 py-4 space-y-5"
      panelAttrs={{ 'data-view': vm.view() }}
    >
      <Show
        when={factor()}
        fallback={
          <>
            <VitalSigns vm={vm} />
            <BalanceSection vm={vm} />
            <RemediesSection vm={vm} />
            <FleetRows vm={vm} />
          </>
        }
      >
        {f => (
          <>
            <div class="flex items-center justify-between gap-3">
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                onClick={() => vm.select('overview')}
                data-testid="fleet-back"
              >
                ‹ Overview
              </button>
              <RangeSwitch vm={vm} />
            </div>
            <p class="text-xs text-secondary">
              {FACTOR_BLURB[f()]}
              <Show when={vm.pool()}>
                {' '}
                Now {fmtSessions(vm.pool()![f()])} sessions
                {binds(vm.pool()!.state, f()) ? ', the limit.' : '.'}
              </Show>
            </p>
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
            </Switch>
          </>
        )}
      </Show>
    </Modal>
  );
}
