/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TEMPORARY (the fleet dialog's redesign, 2026-11-25; delete this file once
 * the operator picks a concept, and wire the winner into FleetDialog.tsx and
 * the tray popup). The operator: "You can drop the specific requirements I
 * had for how to visualize it and then try to rethink what it tries to
 * achieve and the build a design that faciliates this by thinking from first
 * principles."
 *
 * Every concept answers the six questions of Fleet-Summary.md § What the
 * summary is for (is the fleet working, is anything waiting on me, what
 * limits throughput, what goes to waste, what to do, better or worse) in a
 * 520 × 600 px glance surface, on the simulated fleet's live data, and in a
 * server of today's designed unavailable state:
 *
 * - **A · Verdict first**: one sentence that answers "what limits the
 *   fleet", the remedy as its button, then the four capacities as bars on one
 *   scale with the throughput rule and a day's trend each, the waste, and
 *   the day in four lanes.
 * - **B · The pipe**: the fleet as the path work takes (ready work → you →
 *   accounts → machines → running); each stage as wide as its capacity, the
 *   flow as wide as the narrowest; the unused width of the others is the
 *   slack, the perishable part marked. The constraint is a shape.
 * - **C · The day**: the last 24 h first: what ran against what could run,
 *   and four lanes that show which capacity limited it when, with the
 *   events that explain the changes; "now" is the right edge.
 *
 * Also the strip's CPU tile variants (the operator, 2026-11-25): the
 * highest and lowest loads as lines or as a band, and some executors
 * offline as a red count or as "M/N", at the 288 and 266 px sidebars.
 */

import { For, Show, createMemo, onMount, type Accessor, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { Sparkline } from '@agent-harbor/webui-shared/components/charts/Sparkline';
import { fmtLoad } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import {
  GAP_NEEDS,
  fmtDuration,
  fmtSessions,
  type BalanceSample,
  type Factor,
  type PerishableEntry,
  type RemedySummary,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';
import type { SeriesPoint } from '@agent-harbor/webui-shared/lib/charts/series-geometry';

import { StorybookProviders } from '../../stories/MockProviders';
import { createStandInFleetPulseServices } from '../../stand-ins/fleet-pulse';
import { createSimFleetPulseServices, type SimScenario } from '../../stand-ins/fleet-sim';
import {
  CpuTileBody,
  NewConversationButton,
  TOP_ROW_HEIGHT,
  FleetPulseStrip,
} from './FleetPulseStrip';
import { createFleetPulseVM, type FleetPulseVM } from './fleet-pulse-vm';

const meta = {
  title: 'Experiments/FleetDialogConcepts',
  parameters: { layout: 'fullscreen' },
} satisfies Meta;
export default meta;

// ---------------------------------------------------------------------------
// What every concept reads: the six answers, from the ViewModel.

/** The capacities in the operator's words (the technical name in the tooltip). */
const NAME: Record<Factor, string> = {
  operator: 'You',
  inference: 'Accounts',
  compute: 'Machines',
  backlog: 'Ready work',
};
const LIMIT_PHRASE: Record<Factor, string> = {
  operator: 'your answers',
  inference: 'accounts',
  compute: 'machines',
  backlog: 'ready work',
};
/** The rows' order: the operator first (the one capacity they act on in seconds). */
const ROWS: Factor[] = ['operator', 'inference', 'compute', 'backlog'];
/** The path work takes. */
const PIPE: Factor[] = ['backlog', 'operator', 'inference', 'compute'];

interface Answers {
  /** The balance is served (G2). */
  measured: boolean;
  supply: Record<Factor, number | null>;
  binding: Factor[];
  throughput: number | null;
  /** What the fleet could run without the limit. */
  next: number | null;
  working: number | null;
  waiting: number | null;
  oldest: number | null;
  answerText: string | null;
  /** One line per capacity from reads that exist today. */
  proxy: Record<Factor, string>;
  perishable: PerishableEntry[];
  remedies: RemedySummary[] | null;
  history: BalanceSample[] | null;
  burnText: string | null;
}

function useAnswers(vm: FleetPulseVM): Accessor<Answers> {
  return createMemo(() => {
    const b = vm.balance();
    const pool = vm.pool();
    const measured = b.state === 'ready' && !!pool;
    const supply = {
      operator: pool?.operator ?? null,
      inference: pool?.inference ?? null,
      compute: pool?.compute ?? null,
      backlog: pool?.backlog ?? null,
    } as Record<Factor, number | null>;
    const binding =
      pool && pool.state !== 'balanced' && pool.state !== 'unknown'
        ? (pool.state.split('+') as Factor[])
        : [];
    const w = vm.waitingOnYou();
    const oldest = vm.oldestWaitSeconds();
    const stat = vm.responseStat();
    const acc = vm.accounts();
    const counts = vm.executorCounts();
    const cpu = vm.cpuNow();
    const ready = b.state === 'ready' ? b.value.fleet.work.ready : null;
    const r = vm.remedies();
    const h = vm.history();
    const f = vm.latest();
    return {
      measured,
      supply,
      binding,
      throughput: pool?.throughput ?? null,
      next: pool ? pool.throughput + (pool.deficit_sessions ?? 0) : null,
      working: f?.activeAgents ?? null,
      waiting: w,
      oldest,
      answerText: stat?.kind === 'median' ? stat.text : null,
      proxy: {
        operator:
          w === null
            ? 'inbox not read'
            : w === 0
              ? 'nothing waiting on you'
              : `${w} waiting · longest ${fmtDuration(oldest ?? 0)}${stat?.kind === 'median' ? ` · you answer in ${stat.text}` : ''}`,
        inference:
          acc.state === 'ready'
            ? `${acc.value.usable} of ${acc.value.total} usable${acc.value.atLimit ? ` · ${acc.value.atLimit} at a limit` : ''}${acc.value.needsSignIn ? ` · ${acc.value.needsSignIn} signed out` : ''}`
            : 'accounts not read',
        compute: counts
          ? `${counts.online} of ${counts.total} up${cpu?.mean != null ? ` · CPU ${fmtLoad(cpu.mean)}` : ''}${cpu && cpu.overloaded ? ` · ${cpu.overloaded} overloaded` : ''}`
          : 'machines not reported',
        backlog: ready !== null ? `${ready} ready to start` : 'ready work not reported',
      },
      perishable: b.state === 'ready' ? b.value.perishable : [],
      remedies: r.state === 'ready' ? r.value : null,
      history: h.state === 'ready' ? h.value.samples : null,
      burnText: vm.burn() ? `${vm.burn()!.rateText} tok/s` : null,
    };
  });
}

const hhmm = (t: number) =>
  new Date(t).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', timeZone: 'UTC' });

function wasteLine(p: PerishableEntry, now: number): string {
  if (p.kind === 'quota_resetting_unused')
    return `${fmtSessions(p.session_hours)} session-hours of ${p.account} quota reset unused in ${fmtDuration((Date.parse(p.resets_at) - now) / 1000)}`;
  return `${p.executor} (rented) idle ${fmtSessions(p.idle_hours)} h${p.auto_stop_at ? `, stops at ${hhmm(Date.parse(p.auto_stop_at))}` : ''}`;
}

const SECTION = 'text-[11px] font-semibold uppercase tracking-[0.04em] text-muted';

/** The dialog's frame at the glance size the brief gives (about 500 × 600). */
function Frame(props: { vm: FleetPulseVM; children: JSX.Element; label: string }): JSX.Element {
  return (
    <div
      class="flex h-[600px] w-[520px] flex-none flex-col overflow-hidden rounded-xl border border-bdr-popup bg-surface-popup shadow-lg"
      data-testid={`concept-${props.label}`}
    >
      <div class="flex items-start gap-2 border-b border-bdr-subtle px-4 pb-2.5 pt-3">
        <div class="min-w-0 flex-1">
          <div class="text-[15px] font-semibold text-heading">Fleet</div>
          <div class="truncate text-xs text-secondary">{props.vm.header()}</div>
        </div>
        <span class="text-lg leading-none text-muted" aria-hidden="true">
          ×
        </span>
      </div>
      <div class="min-h-0 flex-1 overflow-y-auto px-4 py-3">{props.children}</div>
    </div>
  );
}

function RemedyList(props: { a: Answers; max: number; tone?: 'buttons' | 'rows' }): JSX.Element {
  return (
    <Show
      when={props.a.remedies}
      fallback={<p class="text-xs text-muted">No remedies offered yet: {GAP_NEEDS.remedies}</p>}
    >
      {list => (
        <Show when={list().length > 0} fallback={<p class="text-xs text-muted">Nothing to do.</p>}>
          <div
            class={
              props.tone === 'buttons' ? 'flex flex-wrap gap-1.5' : 'divide-y divide-bdr-subtle'
            }
          >
            <For each={list().slice(0, props.max)}>
              {(r, i) =>
                props.tone === 'buttons' ? (
                  <span
                    class={`rounded-md px-2.5 py-1 text-xs font-medium ${
                      i() === 0
                        ? 'bg-brand-primary text-on-brand'
                        : 'border border-bdr-interactive text-primary'
                    }`}
                  >
                    {r.summary} ›
                  </span>
                ) : (
                  <div class="flex items-center gap-2 py-1.5 text-xs text-primary">
                    <span class="min-w-0 flex-1">{r.summary}</span>
                    <span class="text-muted">›</span>
                  </div>
                )
              }
            </For>
          </div>
        </Show>
      )}
    </Show>
  );
}

function WasteList(props: { a: Answers; vm: FleetPulseVM }): JSX.Element {
  return (
    <Show
      when={props.a.measured}
      fallback={<p class="text-xs text-muted">Not measured yet: {GAP_NEEDS.balance}</p>}
    >
      <Show
        when={props.a.perishable.length > 0}
        fallback={<p class="text-xs text-secondary">Nothing perishable is going unused.</p>}
      >
        <For each={props.a.perishable}>
          {p => (
            <p class="text-xs text-status-warning-text">
              <span aria-hidden="true">⚠ </span>
              {wasteLine(p, props.vm.now())}
            </p>
          )}
        </For>
      </Show>
    </Show>
  );
}

/** The day in four lanes: a lane per capacity, filled where it limited the fleet. */
function Lanes(props: {
  samples: readonly BalanceSample[];
  span: { from: number; to: number };
  height?: number;
  labels?: boolean;
}): JSX.Element {
  const h = () => props.height ?? 8;
  const runs = (f: Factor) => {
    const out: Array<{ x0: number; x1: number }> = [];
    const d = props.span.to - props.span.from;
    let start: number | null = null;
    let prev = props.span.from;
    for (const s of props.samples) {
      const on = s.state.split('+').includes(f);
      if (on && start === null) start = s.t;
      if (!on && start !== null) {
        out.push({ x0: (start - props.span.from) / d, x1: (s.t - props.span.from) / d });
        start = null;
      }
      prev = s.t;
    }
    if (start !== null)
      out.push({ x0: (start - props.span.from) / d, x1: (prev - props.span.from) / d + 0.004 });
    return out;
  };
  return (
    <div class="space-y-[3px]">
      <For each={ROWS}>
        {f => (
          <div class="flex items-center gap-2">
            <Show when={props.labels !== false}>
              <span class="w-16 flex-none text-[10px] text-secondary">{NAME[f]}</span>
            </Show>
            <div
              class="relative flex-1 rounded-sm bg-surface-inset"
              style={{ height: `${h()}px` }}
              aria-label={`${NAME[f]} limited the fleet`}
            >
              <For each={runs(f)}>
                {r => (
                  <span
                    class="absolute inset-y-0 rounded-sm bg-brand-primary"
                    style={{
                      left: `${r.x0 * 100}%`,
                      width: `${Math.max(0.4, (r.x1 - r.x0) * 100)}%`,
                    }}
                  />
                )}
              </For>
            </div>
          </div>
        )}
      </For>
    </div>
  );
}

/** "Limited by your answers 9 h, accounts 6 h, ready work 1 h" over the samples. */
function limitHours(samples: readonly BalanceSample[]): string {
  const hours = new Map<Factor, number>();
  for (let i = 1; i < samples.length; i++) {
    const dt = (samples[i]!.t - samples[i - 1]!.t) / 3_600_000;
    for (const f of samples[i - 1]!.state.split('+') as Factor[])
      if (f in LIMIT_PHRASE) hours.set(f, (hours.get(f) ?? 0) + dt);
  }
  const parts = [...hours]
    .filter(([, v]) => v >= 0.5)
    .sort((x, y) => y[1] - x[1])
    .map(([f, v]) => `${LIMIT_PHRASE[f]} ${Math.round(v)} h`);
  return parts.length ? `Limited by ${parts.join(', ')}.` : 'Balanced all day.';
}

const series = (samples: readonly BalanceSample[], key: keyof BalanceSample): SeriesPoint[] =>
  samples.map(s => ({ t: s.t, v: typeof s[key] === 'number' ? (s[key] as number) : null }));

// ---------------------------------------------------------------------------
// Concept A: verdict first.

function ConceptA(props: { vm: FleetPulseVM }): JSX.Element {
  const a = useAnswers(props.vm);
  const scale = createMemo(
    () => Math.max(1, ...ROWS.map(f => a().supply[f] ?? 0), a().working ?? 0) * 1.08,
  );
  const span = () => props.vm.rangeSpan();
  return (
    <Frame vm={props.vm} label="a">
      <div class="space-y-4">
        {/* 1–3: the verdict and the one thing to do. */}
        <div class="rounded-lg bg-surface-inset px-3 py-2.5">
          <Show
            when={a().measured}
            fallback={
              <>
                <div class="text-[15px] font-semibold text-heading">
                  {a().working ?? '–'} working
                  <Show when={a().waiting}>
                    {w => <span class="text-status-waiting-text"> · {w()} waiting on you</span>}
                  </Show>
                </div>
                <p class="mt-0.5 text-xs text-secondary">
                  What limits the fleet is not measured yet. {GAP_NEEDS.balance}
                </p>
              </>
            }
          >
            <div class="text-[15px] font-semibold text-heading">
              {a().binding.length
                ? `Limited by ${a()
                    .binding.map(f => LIMIT_PHRASE[f])
                    .join(' and ')}`
                : 'Balanced'}
            </div>
            <p class="mt-0.5 text-xs text-secondary">
              {fmtSessions(a().throughput!)} sessions can run
              <Show when={a().binding.length}>
                ; {fmtSessions(a().next!)} could without this limit
              </Show>
              . {a().working} working
              <Show when={a().waiting}>
                {w => (
                  <>
                    , <span class="text-status-waiting-text">{w()} waiting on you</span> (longest{' '}
                    {fmtDuration(a().oldest ?? 0)})
                  </>
                )}
              </Show>
              .
            </p>
          </Show>
          <div class="mt-2">
            <RemedyList a={a()} max={2} tone="buttons" />
          </div>
        </div>

        {/* 3: the four capacities on one scale. */}
        <section>
          <div class="mb-1.5 flex items-baseline justify-between">
            <h3 class={SECTION}>Capacity now</h3>
            <span class="text-[10px] text-muted">sessions · last 24 h</span>
          </div>
          <div class="space-y-1">
            <For each={ROWS}>
              {f => {
                const v = () => a().supply[f];
                const limiting = () => a().binding.includes(f);
                return (
                  <div class="grid grid-cols-[4.5rem_1fr_2rem_4.5rem_0.75rem] items-center gap-2">
                    <span
                      class={`text-xs ${limiting() ? 'font-semibold text-heading' : 'text-primary'}`}
                    >
                      {NAME[f]}
                    </span>
                    <div class="relative h-3.5">
                      <Show
                        when={v() !== null}
                        fallback={
                          <div class="flex h-full items-center rounded-sm border border-dashed border-bdr-subtle px-1.5 text-[10px] text-muted">
                            {a().proxy[f]}
                          </div>
                        }
                      >
                        <span
                          class={`absolute inset-y-0 left-0 rounded-sm ${limiting() ? 'bg-brand-primary' : 'bg-brand-primary/35'}`}
                          style={{ width: `${(v()! / scale()) * 100}%` }}
                        />
                        <span
                          class="absolute -inset-y-0.5 w-px bg-text-heading"
                          style={{ left: `${((a().throughput ?? 0) / scale()) * 100}%` }}
                        />
                      </Show>
                    </div>
                    <span class="text-right text-xs font-semibold tabular-nums text-heading">
                      {v() === null ? '' : fmtSessions(v()!)}
                    </span>
                    <span class="relative block h-3.5">
                      <Show when={a().history}>
                        {h => (
                          <Sparkline
                            class={`absolute inset-0 h-full w-full ${limiting() ? 'text-brand-primary' : 'text-secondary'}`}
                            points={series(h(), f)}
                            span={span()}
                            label={`${NAME[f]} over the last day`}
                          />
                        )}
                      </Show>
                    </span>
                    <span class="text-xs text-muted">›</span>
                  </div>
                );
              }}
            </For>
          </div>
          <Show when={a().measured}>
            <p class="mt-1 text-[10px] text-muted">
              The rule is what runs ({fmtSessions(a().throughput!)}); a bar past it is spare.{' '}
              {ROWS.filter(f => !a().binding.includes(f))
                .map(
                  f => `${NAME[f]} +${fmtSessions((a().supply[f] ?? 0) - (a().throughput ?? 0))}`,
                )
                .join(' · ')}
            </p>
          </Show>
        </section>

        {/* 4: what goes to waste. */}
        <section>
          <h3 class={`${SECTION} mb-1`}>Going to waste</h3>
          <WasteList a={a()} vm={props.vm} />
        </section>

        {/* 6: better or worse. */}
        <section>
          <div class="mb-1.5 flex items-baseline justify-between">
            <h3 class={SECTION}>Last 24 h: what limited the fleet</h3>
          </div>
          <Show
            when={a().history}
            fallback={
              <p class="text-xs text-muted">
                {props.vm.history().state === 'unavailable'
                  ? GAP_NEEDS['balance-history']
                  : 'Loading…'}
              </p>
            }
          >
            {h => <Lanes samples={h()} span={span()} />}
          </Show>
        </section>
      </div>
    </Frame>
  );
}

// ---------------------------------------------------------------------------
// Concept B: the pipe.

function Pipe(props: { a: Answers; vm: FleetPulseVM }): JSX.Element {
  const W = 488;
  const H = 116;
  const stage = 74;
  const gapW = (W - 5 * stage) / 4;
  const mid = 42;
  const scale = createMemo(() => {
    const vals = PIPE.map(f => props.a.supply[f] ?? 0);
    return (H - 42) / Math.max(1, ...vals, props.a.working ?? 0);
  });
  const hOf = (v: number | null) => (v === null ? 0 : Math.max(3, v * scale()));
  const flow = () => (props.a.throughput !== null ? hOf(props.a.throughput) : 0);
  const x = (i: number) => i * (stage + gapW);
  const quota = () => props.a.perishable.some(p => p.kind === 'quota_resetting_unused');
  const rentIdle = () => props.a.perishable.some(p => p.kind === 'rented_compute_idling');
  return (
    <svg
      viewBox={`0 0 ${W} ${H}`}
      class="block w-full"
      role="img"
      aria-label={`The fleet as a pipe: ${PIPE.map(f => `${NAME[f]} ${props.a.supply[f] ?? 'not measured'}`).join(', ')}; running ${props.a.working ?? 'unknown'}`}
    >
      <defs>
        <pattern
          id="pipe-slack"
          width="4"
          height="4"
          patternUnits="userSpaceOnUse"
          patternTransform="rotate(45)"
        >
          <line
            x1="0"
            y1="0"
            x2="0"
            y2="4"
            stroke="var(--text-muted)"
            stroke-width="1"
            stroke-opacity="0.5"
          />
        </pattern>
      </defs>
      {/* The flow through every stage: as wide as the narrowest. */}
      <Show when={props.a.measured}>
        <rect
          x={x(0)}
          y={mid - flow() / 2}
          width={x(4) + stage}
          height={flow()}
          class="fill-brand-primary"
          fill-opacity="0.85"
          rx="3"
        />
      </Show>
      <For each={PIPE}>
        {(f, i) => {
          const v = () => props.a.supply[f];
          const limiting = () => props.a.binding.includes(f);
          const hv = () => hOf(v());
          return (
            <g>
              <Show
                when={props.a.measured}
                fallback={
                  <rect
                    x={x(i())}
                    y={mid - 22}
                    width={stage}
                    height={44}
                    rx="6"
                    fill="none"
                    stroke="var(--border-subtle)"
                    stroke-dasharray="3 3"
                  />
                }
              >
                {/* The stage's capacity: its slack above and below the flow. */}
                <rect
                  x={x(i())}
                  y={mid - hv() / 2}
                  width={stage}
                  height={hv()}
                  rx="6"
                  fill={limiting() ? 'none' : 'url(#pipe-slack)'}
                  stroke={limiting() ? 'var(--brand-primary)' : 'var(--text-muted)'}
                  stroke-width={limiting() ? 2 : 1}
                  stroke-opacity={limiting() ? 1 : 0.6}
                />
                <rect
                  x={x(i()) + 1}
                  y={mid - flow() / 2}
                  width={stage - 2}
                  height={flow()}
                  class="fill-brand-primary"
                />
                <Show when={(f === 'inference' && quota()) || (f === 'compute' && rentIdle())}>
                  <text
                    x={x(i()) + stage - 4}
                    y={mid - hv() / 2 + 11}
                    text-anchor="end"
                    class="fill-status-warning-text text-[10px]"
                  >
                    ⚠
                  </text>
                </Show>
              </Show>
              <text
                x={x(i()) + stage / 2}
                y={H - 16}
                text-anchor="middle"
                class={`text-[11px] ${limiting() ? 'fill-text-heading font-semibold' : 'fill-text-secondary'}`}
              >
                {NAME[f]}
              </text>
              <text
                x={x(i()) + stage / 2}
                y={H - 3}
                text-anchor="middle"
                class="fill-text-heading text-[11px] font-semibold tabular-nums"
              >
                {v() === null ? '–' : fmtSessions(v()!)}
              </text>
            </g>
          );
        }}
      </For>
      {/* The last stage: what runs. */}
      <g>
        <rect
          x={x(4)}
          y={mid - hOf(props.a.working) / 2}
          width={stage}
          height={hOf(props.a.working)}
          rx="6"
          class="fill-brand-primary"
          fill-opacity="0.35"
        />
        <text
          x={x(4) + stage / 2}
          y={H - 16}
          text-anchor="middle"
          class="fill-text-secondary text-[11px]"
        >
          Running
        </text>
        <text
          x={x(4) + stage / 2}
          y={H - 3}
          text-anchor="middle"
          class="fill-text-heading text-[11px] font-semibold tabular-nums"
        >
          {props.a.working ?? '–'}
        </text>
      </g>
      {/* Arrows between stages. */}
      <For each={[0, 1, 2, 3]}>
        {i => (
          <text
            x={x(i) + stage + gapW / 2}
            y={mid + 4}
            text-anchor="middle"
            class="fill-text-muted text-[11px]"
          >
            →
          </text>
        )}
      </For>
    </svg>
  );
}

function ConceptB(props: { vm: FleetPulseVM }): JSX.Element {
  const a = useAnswers(props.vm);
  const limit = () => a().binding[0] ?? null;
  return (
    <Frame vm={props.vm} label="b">
      <div class="space-y-4">
        <section>
          <div class="mb-1 flex items-baseline justify-between">
            <h3 class={SECTION}>Where the work is held up</h3>
            <span class="text-[10px] text-muted">width = sessions each can sustain</span>
          </div>
          <Pipe a={a()} vm={props.vm} />
          <div class="mt-1 grid grid-cols-5 gap-1 text-center text-[10px] leading-tight text-muted">
            <For each={PIPE}>{f => <span>{a().proxy[f]}</span>}</For>
            <span>{a().burnText ?? ''}</span>
          </div>
        </section>

        <section class="rounded-lg bg-surface-inset px-3 py-2.5">
          <Show
            when={a().measured}
            fallback={
              <p class="text-xs text-secondary">
                The stages' capacities are not measured yet, so the pipe shows what each stage
                reports today. {GAP_NEEDS.balance}
              </p>
            }
          >
            <div class="text-sm font-semibold text-heading">
              <Show when={limit()} fallback="Balanced: no stage holds the work up">
                {f => `The narrowest stage: ${NAME[f()].toLowerCase()}`}
              </Show>
            </div>
            <p class="mt-0.5 text-xs text-secondary">
              <Show when={limit()}>
                {f => (
                  <>
                    {fmtSessions(a().throughput!)} sessions get through; {fmtSessions(a().next!)}{' '}
                    would if {LIMIT_PHRASE[f()]} kept up. {a().proxy[f()]}.
                  </>
                )}
              </Show>
            </p>
          </Show>
        </section>

        <section>
          <h3 class={`${SECTION} mb-1`}>Do next</h3>
          <RemedyList a={a()} max={2} />
        </section>

        <section>
          <h3 class={`${SECTION} mb-1`}>Going to waste</h3>
          <WasteList a={a()} vm={props.vm} />
        </section>

        <section>
          <h3 class={`${SECTION} mb-1`}>Last 24 h</h3>
          <Show
            when={a().history}
            fallback={<p class="text-xs text-muted">{GAP_NEEDS['balance-history']}</p>}
          >
            {h => (
              <div class="space-y-1">
                <div class="relative h-5">
                  <Sparkline
                    class="absolute inset-0 h-full w-full text-brand-primary"
                    points={series(h(), 'throughput')}
                    extra={[
                      { points: series(h(), 'running'), class: 'text-secondary', dashed: true },
                    ]}
                    span={props.vm.rangeSpan()}
                    label="Sessions that could run (solid) and ran (dashed) over the last day"
                  />
                </div>
                <p class="text-xs text-secondary">{limitHours(h())}</p>
              </div>
            )}
          </Show>
        </section>
      </div>
    </Frame>
  );
}

// ---------------------------------------------------------------------------
// Concept C: the day.

function DayChart(props: { samples: readonly BalanceSample[]; vm: FleetPulseVM }): JSX.Element {
  const span = () => props.vm.rangeSpan();
  return (
    <div class="relative h-[72px]">
      <Sparkline
        class="absolute inset-0 h-full w-full text-brand-primary"
        points={series(props.samples, 'throughput')}
        extra={[
          { points: series(props.samples, 'running'), class: 'text-secondary', dashed: true },
          {
            points: series(props.samples, 'waiting_on_operator'),
            class: 'text-status-waiting',
            dashed: true,
          },
        ]}
        span={span()}
        area
        label="The last day: sessions that could run (solid), running (dashed), waiting on you (dashed, waiting colour)"
      />
    </div>
  );
}

function ConceptC(props: { vm: FleetPulseVM }): JSX.Element {
  const a = useAnswers(props.vm);
  const span = () => props.vm.rangeSpan();
  const ticks = () => {
    const s = span();
    return [s.from, (s.from + s.to) / 2, s.to].map(hhmm);
  };
  /** The changes of the limit over the day, latest first. */
  const changes = createMemo(() => {
    const h = a().history ?? [];
    const out: Array<{ t: number; text: string }> = [];
    let prev: string | null = null;
    // A change counts when the new limit holds for 15 minutes (three samples),
    // so a fleet hovering between two limits does not fill the list.
    for (let i = 0; i < h.length; i++) {
      const s = h[i]!;
      const holds = h.slice(i, i + 3).every(n => n.state === s.state);
      if (!holds) continue;
      if (s.state !== prev && prev !== null)
        out.push({
          t: s.t,
          text:
            s.state === 'balanced'
              ? 'balanced'
              : `limited by ${s.state
                  .split('+')
                  .map(f => LIMIT_PHRASE[f as Factor])
                  .join(' and ')}`,
        });
      prev = s.state;
    }
    return out.reverse().slice(0, 3);
  });
  return (
    <Frame vm={props.vm} label="c">
      <div class="space-y-3">
        <div class="flex items-baseline justify-between">
          <div class="text-sm font-semibold text-heading">
            <Show
              when={a().measured}
              fallback={`${a().working ?? '–'} working${a().waiting ? ` · ${a().waiting} waiting on you` : ''}`}
            >
              {a().binding.length
                ? `Now: limited by ${a()
                    .binding.map(f => LIMIT_PHRASE[f])
                    .join(' and ')} · ${fmtSessions(a().throughput!)} of ${fmtSessions(a().next!)}`
                : `Now: balanced · ${fmtSessions(a().throughput!)} sessions`}
            </Show>
          </div>
          <span class="rounded-md border border-bdr-subtle px-1.5 text-[10px] text-secondary">
            24h
          </span>
        </div>

        <section>
          <Show
            when={a().history}
            fallback={
              <div class="space-y-1">
                <div class="relative h-[96px]">
                  <Sparkline
                    class="absolute inset-0 h-full w-full text-brand-primary"
                    points={props.vm.sessionsSeries()}
                    extra={[
                      {
                        points: props.vm.waitingSeries(),
                        class: 'text-status-waiting',
                        dashed: true,
                      },
                    ]}
                    span={props.vm.span()}
                    step
                    label="Working sessions and those waiting on you since this page opened"
                  />
                </div>
                <p class="text-[10px] text-muted">
                  Since this page opened: working (solid) and waiting on you (dashed). The day's
                  balance needs the history: {GAP_NEEDS['balance-history']}
                </p>
              </div>
            }
          >
            {h => (
              <>
                <DayChart samples={h()} vm={props.vm} />
                <div class="mt-0.5 flex justify-between text-[10px] text-muted">
                  <For each={ticks()}>{t => <span>{t}</span>}</For>
                </div>
                <p class="mt-0.5 text-[10px] text-muted">
                  Could run (solid) · running (dashed) · waiting on you (dashed, amber)
                </p>
                <div class="mt-2">
                  <Lanes samples={h()} span={span()} height={7} />
                </div>
              </>
            )}
          </Show>
        </section>

        <section>
          <h3 class={`${SECTION} mb-1`}>What changed</h3>
          <Show
            when={changes().length > 0}
            fallback={
              <p class="text-xs text-muted">
                {a().history ? 'The same limit all day.' : 'Not recorded yet.'}
              </p>
            }
          >
            <ul class="space-y-0.5">
              <For each={changes()}>
                {c => (
                  <li class="flex gap-2 text-xs">
                    <span class="w-10 flex-none tabular-nums text-muted">{hhmm(c.t)}</span>
                    <span class="text-primary">{c.text}</span>
                  </li>
                )}
              </For>
            </ul>
          </Show>
        </section>

        <section class="grid grid-cols-4 gap-1.5">
          <For each={ROWS}>
            {f => (
              <div
                class={`rounded-md px-2 py-1.5 ${a().binding.includes(f) ? 'bg-brand-primary/15 ring-1 ring-brand-primary' : 'bg-surface-inset'}`}
              >
                <div class="text-[10px] text-secondary">{NAME[f]}</div>
                <div class="text-sm font-semibold tabular-nums text-heading">
                  {a().supply[f] === null ? '–' : fmtSessions(a().supply[f]!)}
                </div>
                <div class="truncate text-[10px] text-muted" title={a().proxy[f]}>
                  {a().proxy[f]}
                </div>
              </div>
            )}
          </For>
        </section>

        <section>
          <h3 class={`${SECTION} mb-1`}>Do next</h3>
          <RemedyList a={a()} max={2} />
        </section>
        <section>
          <h3 class={`${SECTION} mb-1`}>Going to waste</h3>
          <WasteList a={a()} vm={props.vm} />
        </section>
      </div>
    </Frame>
  );
}

// ---------------------------------------------------------------------------
// Stories.

const CONCEPTS = [
  ['a', 'A · Verdict first', ConceptA],
  ['b', 'B · The pipe', ConceptB],
  ['c', 'C · The day', ConceptC],
] as const;

function useSimVM(scenario: SimScenario, today: boolean, speed: number): FleetPulseVM {
  const vm = createFleetPulseVM(createSimFleetPulseServices({ scenario, speed, today, seed: 11 }));
  onMount(() => vm.open('overview'));
  return vm;
}

type ConceptArgs = { scenario: SimScenario; today: boolean; speed: number };

/** One concept, live. */
function single(which: 'a' | 'b' | 'c'): StoryObj<ConceptArgs> {
  const C = CONCEPTS.find(c => c[0] === which)![2];
  return {
    args: { scenario: 'busy', today: false, speed: 10 },
    argTypes: {
      scenario: { control: 'select', options: ['calm', 'busy', 'overloaded', 'away'] },
      speed: { control: 'select', options: [1, 10] },
    },
    render: args => (
      <StorybookProviders>
        <div class="bg-surface-page p-6">
          {(() => {
            const vm = useSimVM(args.scenario, args.today, Number(args.speed));
            return <C vm={vm} />;
          })()}
        </div>
      </StorybookProviders>
    ),
  };
}

export const ConceptAVerdict = single('a');
export const ConceptBPipe = single('b');
export const ConceptCDay = single('c');

/** The three side by side for each scenario, and on a server of today. */
export const Compare: StoryObj<{ speed: number }> = {
  args: { speed: 1 },
  render: args => (
    <StorybookProviders>
      <div class="space-y-6 bg-surface-page p-6" data-testid="concepts-compare">
        <For each={['busy', 'away', 'overloaded', 'calm', 'today'] as const}>
          {row => (
            <div>
              <div class="mb-2 text-xs font-semibold text-secondary">
                {row === 'today'
                  ? "Today's server (balance, history, remedies and CPU are gaps)"
                  : `Scenario: ${row}`}
              </div>
              <div class="flex gap-6">
                <For each={CONCEPTS}>
                  {([, , C]) => {
                    // Created once: an inline `vm={…}` is a getter that builds a fleet per read.
                    const vm = useSimVM(
                      row === 'today' ? 'busy' : row,
                      row === 'today',
                      Number(args.speed),
                    );
                    return <C vm={vm} />;
                  }}
                </For>
              </div>
            </div>
          )}
        </For>
      </div>
    </StorybookProviders>
  ),
};

// ---------------------------------------------------------------------------
// The strip's CPU tile variants.

const VARIANTS = [
  ['band', 'offline'],
  ['lines', 'offline'],
  ['band', 'ratio'],
  ['lines', 'ratio'],
] as const;

/** Each variant in a real row (the strip with + New) at the default and the narrowest three-tile sidebar. */
export const CpuTileVariants: StoryObj = {
  render: () => (
    <StorybookProviders>
      <div class="space-y-5 bg-surface-page p-6" data-testid="cpu-tile-variants">
        <For each={['healthy', 'overloaded', 'many', 'under'] as const}>
          {scenario => {
            const vm = createFleetPulseVM(
              createStandInFleetPulseServices({ scenario: 'onTarget', cpu: scenario }),
            );
            return (
              <div>
                <div class="mb-1.5 text-xs font-semibold text-secondary">CPU: {scenario}</div>
                <div class="grid grid-cols-[repeat(4,auto)] gap-x-6 gap-y-3">
                  <For each={VARIANTS}>
                    {([spread, status]) => (
                      <div class="space-y-1">
                        <div class="text-[10px] text-muted">
                          {spread} · {status === 'offline' ? 'red offline count' : 'M/N'}
                        </div>
                        <For each={[288, 266]}>
                          {width => (
                            <div
                              class={`@container/pulse flex ${TOP_ROW_HEIGHT} items-stretch gap-pulse`}
                              style={{ width: `${width - 16}px` }}
                              data-fit-row={`${scenario}/${spread}/${status}/${width}`}
                            >
                              <div class="flex min-w-0 flex-1 items-stretch gap-pulse">
                                <span class="flex-1 rounded-lg bg-surface-inset" />
                                <span class="flex-1 rounded-lg bg-surface-inset" />
                                <span
                                  class="flex min-w-0 flex-1 basis-0 flex-col justify-center gap-[3px] rounded-lg bg-surface-inset px-[3px]"
                                  data-cell="cpu"
                                >
                                  <CpuTileBody vm={vm} spread={spread} status={status} />
                                </span>
                              </div>
                              <NewConversationButton onClick={() => {}} selected={false} />
                            </div>
                          )}
                        </For>
                      </div>
                    )}
                  </For>
                </div>
              </div>
            );
          }}
        </For>
        <div>
          <div class="mb-1.5 text-xs font-semibold text-secondary">
            The whole strip, live (busy, 10×)
          </div>
          <div
            class={`@container/pulse flex ${TOP_ROW_HEIGHT} items-stretch gap-pulse`}
            style={{ width: '272px' }}
          >
            {(() => {
              const vm = useSimVM('busy', false, 10);
              return <FleetPulseStrip vm={vm} />;
            })()}
            <NewConversationButton onClick={() => {}} selected={false} />
          </div>
        </div>
      </div>
    </StorybookProviders>
  ),
};
