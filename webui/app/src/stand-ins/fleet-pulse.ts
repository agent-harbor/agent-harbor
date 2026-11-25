/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse's stand-in services (WTA-AREQ10/11) for Storybook and the
 * tests: deterministic synthetic series shaped like the real feeds, in one
 * of a few scenarios. Every name is synthetic (machines `build-01`…,
 * accounts `team-pool-a`…). Storybook alone may show these numbers; the
 * live services never do.
 *
 * - `onTarget`: burning near the target, limited by backlog (the approved
 *   popup's example).
 * - `above`: burning over the target, limited by compute (CPU-bound
 *   executors, CPU-induced inference losses).
 * - `below`: burning under the target, limited by inference (accounts at
 *   their limits while executors idle).
 * - `today`: what a server serves today: live activity and the account
 *   limits, every other read a gap.
 * - `unavailable`: a server with no activity stream either.
 * - `loading`: nothing has answered yet.
 */

import type { ExecutorSummaryService } from '../services/executor-summary';
import type { AccountsSummary } from '@agent-harbor/webui-shared/lib/fleet-summary/accounts';
import {
  RANGE_MS,
  type AccountUsageSeries,
  type ActivityFrame,
  type ActivitySample,
  type OperatorAttention,
  type BalanceHistory,
  type BalanceSample,
  type BalanceSnapshot,
  type ExecutorCpuSeries,
  type Feed,
  type FleetGap,
  type RemedySummary,
  type SummaryRange,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type { SeriesPoint } from '@agent-harbor/webui-shared/lib/charts/series-geometry';
import {
  cpuDemand,
  type ExecutorCpu,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import { cpuStat, type CpuStat } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';

import {
  gitActivity,
  modelUsage,
  responseHistogram,
  sessionsBreakdown,
  subscriptionCost,
} from './fleet-detail-data';

import type {
  ActivitySink,
  FleetPulseServices,
} from '../components/fleet-pulse/fleet-pulse-services';

export type StandInScenario = 'onTarget' | 'above' | 'below' | 'today' | 'unavailable' | 'loading';

export interface StandInFleetOptions {
  scenario?: StandInScenario;
  /** The clock (default: a fixed instant, so captures are stable). */
  now?: () => number;
  /** Emit a frame every 2 s like the real stream (default: one frame on subscribe). */
  live?: boolean;
  navigate?: (path: string) => void;
  /** The sessions waiting for input now (the inbox's distinct sessions). */
  waitingOnYou?: number | null;
  /**
   * The executors' CPU: `healthy` (near the ideal everywhere), `under`
   * (half the fleet idle), `overloaded` (CPU pressure past the ideal),
   * `many` (500 machines, a pixel per several, a tenth offline), `few` (3
   * machines, none offline), `allOffline` (every machine offline), or
   * `unavailable` (the server does not report it). Default: by scenario.
   */
  cpu?: StandInCpu;
  /** The median answer time is not recorded (only the oldest wait shows). */
  noResponseTimes?: boolean;
  /** The balance square's shape (balanced, operator-bound, …), overriding the scenario's. */
  balance?: StandInBalanceShape;
  /**
   * The shell's executor-summary service (`stand-ins/executors.ts`): when
   * given, the executor count reads it, as the live fleet pulse reads the
   * shell's. Default: the count of the CPU scenario's machines.
   */
  executors?: ExecutorSummaryService;
}

export type StandInCpu =
  | 'healthy'
  | 'under'
  | 'overloaded'
  | 'many'
  | 'few'
  | 'allOffline'
  | 'unavailable';

/** A deterministic pseudo-random number in [0, 1) for index `i`. */
function hash01(i: number, seed: number): number {
  const x = Math.sin(i * 12.9898 + seed * 78.233) * 43758.5453;
  return x - Math.floor(x);
}

/** The stand-in executors' latest CPU samples for a CPU scenario. */
export function standInExecutorCpu(kind: Exclude<StandInCpu, 'unavailable'>): ExecutorCpu[] {
  const linux = (
    executor: string,
    cores: number,
    util: number,
    psi: number,
    extra: Partial<ExecutorCpu> = {},
  ): ExecutorCpu => ({
    executor,
    cores,
    cpu_util: util,
    load1: Math.round(cores * (util + psi) * 10) / 10,
    psi_cpu_some: psi,
    steal: null,
    online: true,
    ...extra,
  });
  switch (kind) {
    case 'healthy':
      return [
        linux('build-01', 16, 0.78, 0.04),
        linux('build-02', 16, 0.74, 0.02),
        linux('build-03', 16, 0.72, 0.01),
        // macOS: no PSI; load per core is the pressure.
        {
          executor: 'mac-01',
          cores: 10,
          cpu_util: 0.7,
          load1: 7.4,
          psi_cpu_some: null,
          steal: null,
          online: true,
        },
        linux('gpu-01', 32, 0.69, 0, { steal: 0.01 }),
        linux('build-04', 16, 0.0, 0, { online: false }),
      ];
    case 'under':
      return [
        linux('build-01', 16, 0.71, 0.02),
        linux('build-02', 16, 0.52, 0),
        linux('build-03', 16, 0.21, 0),
        {
          executor: 'mac-01',
          cores: 10,
          cpu_util: 0.12,
          load1: 1.3,
          psi_cpu_some: null,
          steal: null,
          online: true,
        },
        linux('gpu-01', 32, 0.04, 0),
        linux('rent-01', 8, 0.02, 0, { steal: 0 }),
      ];
    case 'overloaded':
      return [
        linux('build-01', 16, 0.99, 0.46),
        linux('build-02', 16, 0.98, 0.31),
        // A VM whose host takes its cores: steal.
        linux('rent-01', 8, 0.93, 0.05, { steal: 0.18 }),
        {
          executor: 'mac-01',
          cores: 10,
          cpu_util: 0.97,
          load1: 17.5,
          psi_cpu_some: null,
          steal: null,
          online: true,
        },
        linux('build-03', 16, 0.81, 0.06),
        linux('gpu-01', 32, 0.64, 0),
      ];
    case 'allOffline':
      return standInExecutorCpu('healthy').map(e => ({ ...e, online: false }));
    case 'few':
      return [
        linux('build-01', 16, 0.83, 0.07),
        linux('build-02', 16, 0.71, 0.01),
        linux('mac-mini', 8, 0.38, 0),
      ];
    case 'many':
      return Array.from({ length: 500 }, (_, i) => {
        const r = hash01(i, 3);
        // Most near the ideal, a loaded tail, an idle tail.
        const util =
          r < 0.08 ? 0.97 : r < 0.8 ? 0.6 + 0.2 * hash01(i, 5) : 0.05 + 0.4 * hash01(i, 7);
        const psi = r < 0.08 ? 0.2 + 0.3 * hash01(i, 9) : r < 0.15 ? 0.05 : 0;
        return linux(`node-${String(i + 1).padStart(3, '0')}`, i % 5 === 0 ? 32 : 16, util, psi, {
          // About one in ten offline: their share of the width is empty slots.
          online: hash01(i, 11) > 0.1,
        });
      });
  }
}

/**
 * The fleet's CPU over `from`..`to`, one sample a minute up to `to`: each
 * executor of the CPU scenario wobbling slowly around its latest sample, so
 * the average, highest and lowest loads move as a live fleet's would and end
 * on the scenario's numbers. Offline machines stay offline.
 */
export function standInCpuHistory(
  kind: Exclude<StandInCpu, 'unavailable'>,
  from: number,
  to: number,
): CpuStat[] {
  const rows = standInExecutorCpu(kind);
  const out: CpuStat[] = [];
  const first = to - Math.floor((to - from) / 60_000) * 60_000;
  for (let t = first; t <= to; t += 60_000) {
    const age = (to - t) / 3_600_000;
    const at = rows.map((e, i) => {
      // The wobble fades to 0 at `to`, so the last sample is the scenario's own.
      const w = Math.min(1, age * 4) * 0.22 * drift(t, i * 1.7 + 0.3);
      const util = Math.min(1, Math.max(0.01, e.cpu_util * (1 + w)));
      return {
        ...e,
        cpu_util: util,
        psi_cpu_some: e.psi_cpu_some === null ? null : Math.max(0, e.psi_cpu_some * (1 + 1.5 * w)),
        load1: e.load1 === null ? null : Math.max(0, e.load1 * (1 + w)),
      };
    });
    out.push(cpuStat(at, t));
  }
  return out;
}

/** A scenario's CPU when the story does not choose one. */
function defaultCpu(scenario: StandInScenario): StandInCpu {
  return scenario === 'above'
    ? 'overloaded'
    : scenario === 'below'
      ? 'under'
      : scenario === 'onTarget'
        ? 'healthy'
        : 'unavailable';
}

/**
 * 2026-11-24 11:00 UTC: the stand-in's fixed "now", the simulated fleet's
 * own after its two-hour warm-up (fleet-sim.ts starts at 09:00), so every
 * story reads one clock ("since 08:00 (5h ago)" means the same hour in each).
 */
export const STAND_IN_NOW = Date.UTC(2026, 10, 24, 11, 0, 0);

const MACHINES = ['build-01', 'build-02', 'build-03', 'mac-01', 'gpu-01'];

/**
 * The machines of a CPU scenario, the one list every read of the stand-in
 * uses (the activity frame's executors, their history, the balance's
 * machines and the CPU read), so the dialog's counts and lists agree.
 * Without CPU samples, the five machines with the last one offline.
 */
function machineRows(kind: StandInCpu): Array<{
  executor: string;
  cores: number;
  online: boolean;
  util: number;
  /** The demand the cores could not serve (the load is `util + pressure`). */
  pressure: number;
  overloaded: boolean;
}> {
  if (kind === 'unavailable')
    return MACHINES.map((executor, i) => ({
      executor,
      cores: i === 3 ? 10 : 16,
      online: i !== MACHINES.length - 1,
      util: 0.55,
      pressure: 0,
      overloaded: false,
    }));
  return standInExecutorCpu(kind).map(e => ({
    executor: e.executor,
    cores: e.cores,
    online: e.online,
    util: e.cpu_util,
    pressure: cpuDemand(e).pressure,
    overloaded: e.online && (e.psi_cpu_some ?? 0) > 0.2,
  }));
}
const ACCOUNTS = ['team-pool-a', 'team-pool-b', 'ci-pool', 'review-pool', 'night-pool'];

/** A smooth deterministic wobble in [-1, 1]. */
function wobble(t: number, seed: number): number {
  const m = t / 60_000;
  return (
    0.55 * Math.sin(m / 7 + seed) +
    0.3 * Math.sin(m / 2.3 + seed * 2.1) +
    0.15 * Math.sin(m / 0.9 + seed * 3.7)
  );
}

/** A slow deterministic wobble in [-1, 1] for the drill-down histories (periods of hours, a little of minutes). */
function drift(t: number, seed: number): number {
  const h = t / 3_600_000;
  return (
    0.5 * Math.sin(h / 2.6 + seed) +
    0.32 * Math.sin(h / 0.85 + seed * 2.3) +
    0.18 * Math.sin(t / 240_000 + seed * 4.1)
  );
}

interface Shape {
  sessions: number;
  rate: number;
  target: number;
  state: string;
  supply: { compute: number; inference: number; backlog: number; operator: number | null };
}

/**
 * The balance square's stories (Fleet-Summary.md § The balance square): the
 * four supplies and the state, overriding the scenario's.
 */
export type StandInBalanceShape =
  | 'balanced'
  | 'operatorBound'
  | 'twoBinding'
  | 'unknownOperator'
  | 'zero'
  | 'overEdge';

const BALANCE_SHAPES: Record<
  StandInBalanceShape,
  { state: string; supply: Shape['supply']; capped?: boolean }
> = {
  // Every supply within the 25 % tolerance of 9: the dashed square itself.
  balanced: {
    state: 'balanced',
    supply: { compute: 9, inference: 9.5, backlog: 9, operator: 10.5 },
  },
  // The operator binds, the rest reach out: a kite pinned at the top left.
  operatorBound: {
    state: 'operator',
    supply: { compute: 14, inference: 20, backlog: 12, operator: 4 },
  },
  // Backlog and compute bind together: the bottom side pinned.
  twoBinding: {
    state: 'backlog+compute',
    supply: { compute: 6, inference: 18, backlog: 6.2, operator: 15 },
  },
  // The operator is not measured: a hollow "?" corner, its sides dashed.
  unknownOperator: {
    state: 'unknown',
    supply: { compute: 14, inference: 22, backlog: 6, operator: null },
  },
  // No ready work: T = 0, nothing can run.
  zero: { state: 'backlog', supply: { compute: 14, inference: 22, backlog: 0, operator: 16 } },
  // Inference and a capped operator past the 2.5 T edge.
  overEdge: {
    state: 'backlog',
    supply: { compute: 14, inference: 40, backlog: 6, operator: 1000 },
    capped: true,
  },
};

const SHAPES: Record<'onTarget' | 'above' | 'below', Shape> = {
  onTarget: {
    sessions: 12,
    rate: 3400,
    target: 3900,
    state: 'backlog',
    supply: { compute: 14, inference: 22, backlog: 6, operator: 16 },
  },
  // About 18 working at a 118% average load: at the ideal 75%, about 11 run.
  above: {
    sessions: 16,
    rate: 6100,
    target: 3900,
    state: 'compute',
    supply: { compute: 11, inference: 24, backlog: 19, operator: 20 },
  },
  below: {
    sessions: 5,
    rate: 1150,
    target: 3900,
    state: 'inference',
    supply: { compute: 18, inference: 5, backlog: 15, operator: 11 },
  },
};

function shapeOf(scenario: StandInScenario): Shape {
  return scenario === 'above' || scenario === 'below' ? SHAPES[scenario] : SHAPES.onTarget;
}

function frameAt(shape: Shape, t: number, cpu: StandInCpu): ActivityFrame {
  const sessions = Math.max(0, Math.round(shape.sessions + 2.4 * wobble(t, 1)));
  const rate = Math.max(0, shape.rate * (1 + 0.22 * wobble(t, 4)));
  const perMachine = machineRows(cpu).map(m => ({
    deviceName: m.executor,
    online: m.online,
    activeAgents: 0,
    tokensPerSec: 0,
  }));
  const online = perMachine.filter(m => m.online);
  for (let s = 0; s < sessions && online.length > 0; s++) {
    const m = online[s % online.length]!;
    m.activeAgents++;
    m.tokensPerSec += rate / Math.max(1, sessions);
  }
  return {
    activeAgents: sessions,
    tokensPerSec: Math.round(rate),
    targetTokensPerSec: shape.target,
    idleSinceMs: sessions > 0 ? null : t - 60_000,
    scope: 'fleet',
    executors: perMachine,
  };
}

/** Sessions waiting for input at `t`: a few, rising when the fleet is starved of answers. */
function waitingAt(scenario: StandInScenario, t: number): number {
  const base = scenario === 'below' ? 5 : scenario === 'above' ? 2 : 3;
  return Math.max(0, Math.round(base + 1.8 * wobble(t, 6)));
}

/** The stand-in's synthetic balance snapshot for a scenario. */
export function standInBalance(
  scenario: StandInScenario,
  now = STAND_IN_NOW,
  balance?: StandInBalanceShape,
  cpu: StandInCpu = defaultCpu(scenario),
): BalanceSnapshot {
  const rows = machineRows(cpu);
  const status = (m: (typeof rows)[number]) =>
    !m.online ? 'offline' : m.overloaded || m.util > 0.9 ? 'full' : m.util < 0.5 ? 'room' : 'ok';
  const count = (k: string) => rows.filter(m => status(m) === k).length;
  const base = shapeOf(scenario);
  const override = balance ? BALANCE_SHAPES[balance] : undefined;
  const shape = override ? { ...base, state: override.state, supply: override.supply } : base;
  const { compute, inference, backlog, operator } = shape.supply;
  const known = [compute, inference, backlog, ...(operator === null ? [] : [operator])];
  const throughput = Math.min(...known);
  const sorted = [...known].sort((a, b) => a - b);
  const bindingCount =
    shape.state === 'balanced' || shape.state === 'unknown' ? 0 : shape.state.split('+').length;
  const waiting = { specs: 1, plans: 2, initiatives: 0, inbox: 3, issues: 0 };
  return {
    at: new Date(now).toISOString(),
    horizon_hours: 5,
    sample_interval_seconds: 300,
    pools: [
      {
        pool: 'any',
        label: 'Any',
        compute,
        inference,
        backlog,
        operator,
        throughput,
        state: shape.state,
        deficit_sessions:
          bindingCount === 0 ? null : (sorted[bindingCount] ?? throughput) - throughput,
        waiting_on_operator: waiting,
        unknown: {
          executors: 1,
          accounts: scenario === 'below' ? 0 : 1,
          operator: operator === null ? 1 : 0,
        },
      },
      {
        pool: 'macos-arm64',
        label: 'macOS',
        compute: 2,
        inference: 18,
        backlog: 5,
        operator: 7.5,
        throughput: 2,
        state: 'compute',
        deficit_sessions: 3,
        waiting_on_operator: { specs: 0, plans: 0, initiatives: 0, inbox: 0, issues: 0 },
        unknown: { executors: 0, accounts: 1 },
      },
    ],
    total: {
      compute: compute + 2,
      inference,
      backlog: backlog + 5,
      operator: operator === null ? null : operator + 7.5,
      throughput: throughput + 2,
      waiting_on_operator: waiting,
      unknown: { executors: 1, accounts: 1 },
    },
    perishable:
      scenario === 'below'
        ? []
        : [
            {
              kind: 'quota_resetting_unused',
              account: 'team-pool-b',
              window: 'weekly',
              session_hours: 31.5,
              resets_at: new Date(now + 21 * 3_600_000).toISOString(),
            },
          ],
    operator: {
      verdict:
        operator === null ? 'unknown' : shape.state.includes('operator') ? 'overwhelmed' : 'ok',
      basis: operator === null ? 'priors' : 'measured',
      attention_per_session_minutes: operator === null ? null : 1.2,
      attention_available_minutes_per_hour: operator === null ? null : 28.2,
      present_latency_p50_seconds: shape.state.includes('operator') ? 1_480 : 410,
      target_response_seconds: 900,
      oldest_wait_seconds: 1_260,
      capped: override?.capped === true,
    },
    fleet: {
      machines: {
        room: count('room'),
        ok: count('ok'),
        full: count('full'),
        unknown: 0,
        offline: count('offline'),
        executors: rows.map(m => ({ name: m.executor, status: status(m) })),
      },
      accounts: {
        in_rotation: 5,
        exhausted: scenario === 'below' ? 3 : 1,
        soonest_reset_at: new Date(now + 4 * 3_600_000).toISOString(),
        needs_login: scenario === 'below' ? 1 : 0,
      },
      work: {
        running: shape.sessions,
        ready: Math.max(0, backlog - shape.sessions),
        waiting_on_operator: 6,
      },
    },
  };
}

/** What a fleet bound by the operator is offered (Operator-Remedies.md § Catalogue). */
const OPERATOR_REMEDIES: RemedySummary[] = [
  {
    id: 'rem_unblock',
    kind: 'backlog',
    action: 'backlog.unblock',
    pool: 'any',
    summary: 'Get 3 sessions moving again by answering them',
    runs_inline: true,
    href: '/',
  },
  {
    id: 'rem_delegate',
    kind: 'operator',
    action: 'operator.delegate',
    pool: 'any',
    summary:
      'Make Agent Harbor more autonomous by letting the manager answer routine permission prompts',
    runs_inline: false,
    href: '/settings',
  },
  {
    id: 'rem_interview',
    kind: 'operator',
    action: 'operator.interview',
    pool: 'any',
    summary:
      'Make Agent Harbor more autonomous by taking the operator interview: 9 questions from last week',
    runs_inline: false,
    href: '/',
  },
];

const REMEDIES: Record<'onTarget' | 'above' | 'below', RemedySummary[]> = {
  onTarget: [
    {
      id: 'rem_unblock',
      kind: 'backlog',
      action: 'backlog.unblock',
      pool: 'any',
      summary: 'Keep the fleet busy by reviewing the 2 plans waiting on you',
      runs_inline: true,
      href: '/',
    },
    {
      id: 'rem_hunt',
      kind: 'backlog',
      action: 'backlog.hunt',
      pool: 'any',
      summary: 'Keep the fleet busy by starting a spec-review hunt in agent-harbor',
      runs_inline: false,
      href: '/',
    },
    {
      id: 'rem_intake',
      kind: 'backlog',
      action: 'backlog.intake',
      pool: 'any',
      summary: 'Keep the fleet busy by importing 14 untriaged issues from the tracker',
      runs_inline: false,
      href: '/',
    },
  ],
  // The machines' CPU binds: the remedy that adds cores first; reclaiming
  // disk adds none (Remedies.md § Ranking, throughput gained).
  above: [
    {
      id: 'rem_rent',
      kind: 'compute',
      action: 'compute.rent_managed',
      pool: 'any',
      summary:
        'Get more throughput by renting a managed 16-core machine for 4h (about 4 more sessions)',
      runs_inline: false,
      href: '/',
    },
    {
      id: 'rem_reclaim',
      kind: 'compute',
      action: 'compute.reclaim_disk',
      pool: 'any',
      summary: 'Get more throughput by reclaiming 180 GiB of build caches on build-02',
      runs_inline: true,
      href: '/',
    },
  ],
  below: [
    {
      id: 'rem_relogin',
      kind: 'inference',
      action: 'inference.relogin',
      pool: 'any',
      summary: 'Get more quota by signing in to review-pool again',
      runs_inline: false,
      href: '/portal/account-limits',
    },
    {
      id: 'rem_upgrade',
      kind: 'inference',
      action: 'inference.upgrade_plan',
      pool: 'any',
      summary: 'Get more quota by upgrading team-pool-a to the next plan (about 6 more sessions)',
      runs_inline: false,
      href: '/',
    },
  ],
};

/** The scenario's balance history over `range` ending at `now`. */
export function standInHistory(
  scenario: StandInScenario,
  range: SummaryRange,
  now = STAND_IN_NOW,
  balance?: StandInBalanceShape,
): BalanceHistory {
  const base = shapeOf(scenario);
  const shape = balance ? { ...base, supply: BALANCE_SHAPES[balance].supply } : base;
  const step = range === '1h' ? 60 : range === '24h' ? 300 : 3600;
  const from = now - RANGE_MS[range];
  const samples: BalanceSample[] = [];
  const dayAt = (t: number) => Math.sin((((t / 3_600_000) % 24) / 24) * 2 * Math.PI - 1.2);
  for (let t = from; t <= now; t += step * 1000) {
    // The swings fade out over the last 15 minutes, so the history ends on
    // the snapshot's own supplies (the area's "Now" equals its row).
    const k = Math.min(1, (now - t) / 900_000);
    const day = k * (dayAt(t) - dayAt(now));
    const c = Math.max(1, shape.supply.compute * (1 + k * 0.25 * drift(t, 2)));
    const i = Math.max(0, shape.supply.inference * (1 + k * 0.35 * drift(t, 5) + 0.15 * day));
    const b = Math.max(0, shape.supply.backlog * (1 + k * 0.3 * drift(t, 8)));
    // The operator follows the day: lower overnight, when they are away.
    const o = Math.max(
      0.5,
      (shape.supply.operator ?? 12) * (1 + 0.5 * day + k * 0.15 * drift(t, 11)),
    );
    const T = Math.min(c, i, b, o);
    const binding = T === c ? 'compute' : T === i ? 'inference' : T === b ? 'backlog' : 'operator';
    const others = [c, i, b, o].filter(v => v !== T);
    const state = Math.max(...others) <= T * 1.25 ? 'balanced' : binding;
    samples.push({
      t,
      compute: round1(c),
      inference: round1(i),
      backlog: round1(b),
      operator: round1(o),
      throughput: round1(T),
      state,
      running: Math.round(T),
      ready: Math.max(0, Math.round(b - T)),
      waiting_on_operator: Math.max(0, Math.round(4 + 3 * drift(t, 9))),
      spare_compute: round1(Math.max(0, c - T)),
    });
  }
  return {
    from,
    to: now,
    step_seconds: step,
    pool: 'any',
    samples,
    waste: [
      { kind: 'quota_expired', at: now - 9 * 3_600_000, amount: 6.5, subject: 'team-pool-b' },
      { kind: 'executor_idle', at: now - 3 * 3_600_000, amount: 1.5, subject: 'gpu-01' },
    ],
  };
}

function standInExecutors(
  cpu: StandInCpu,
  range: SummaryRange,
  now = STAND_IN_NOW,
): ExecutorCpuSeries[] {
  const step = range === '1h' ? 60_000 : range === '24h' ? 300_000 : 3_600_000;
  const from = now - RANGE_MS[range];
  // The CPU read's machines, each ending on its own load now; an offline
  // machine went offline a third of the range ago.
  return machineRows(cpu).map((m, k): ExecutorCpuSeries => {
    const points = [];
    const load = [];
    const sessions = [];
    for (let t = from; t <= now; t += step) {
      const offline = !m.online && t > now - RANGE_MS[range] / 3;
      const fade = Math.min(1, (now - t) / 900_000);
      const w = fade * 0.22 * drift(t, k * 1.7);
      const u = Math.min(1, Math.max(0.02, m.util * (1 + w)));
      points.push({ t, v: offline ? null : round2(u) });
      // The load ends on the CPU read's (busy share plus pressure), as the Fleet CPU table shows it.
      load.push({ t, v: offline ? null : round2(u + Math.max(0, m.pressure * (1 + 1.5 * w))) });
      sessions.push({ t, v: offline ? null : Math.max(0, Math.round(u * 5)) });
    }
    return {
      executor: m.executor,
      ownership: m.executor.startsWith('rent-') ? 'managed' : 'owned',
      cores: m.cores,
      points,
      load,
      sessions,
    };
  });
}

function standInAccountHistory(
  scenario: StandInScenario,
  range: SummaryRange,
  now = STAND_IN_NOW,
): AccountUsageSeries[] {
  const from = now - RANGE_MS[range];
  const step = Math.max(60_000, (now - from) / 120);
  return ACCOUNTS.map((account, k): AccountUsageSeries => {
    const points = [];
    const limited: Array<{ from: number; to: number }> = [];
    let spanStart: number | null = null;
    const pressure = scenario === 'below' ? 0.25 : scenario === 'above' ? -0.15 : 0;
    for (let t = from; t <= now; t += step) {
      // A 5-hour window: climbs, then resets.
      // Below target the accounts run in step, so they hit their limits together.
      const offset = scenario === 'below' ? k * 0.25 : k * 1.3;
      const phase = (((t - from) / 3_600_000 + offset) % 5) / 5;
      const used = Math.min(
        100,
        Math.max(0, (phase * (0.9 + pressure) + 0.08 * drift(t, k)) * 110),
      );
      points.push({ t, v: Math.round(used) });
      if (used >= 100 && spanStart === null) spanStart = t;
      if (used < 100 && spanStart !== null) {
        limited.push({ from: spanStart, to: t });
        spanStart = null;
      }
    }
    if (spanStart !== null) limited.push({ from: spanStart, to: now });
    return { account, windowKind: 'rolling_5h', points, limited };
  });
}

function standInAccounts(scenario: StandInScenario, now = STAND_IN_NOW): AccountsSummary {
  return scenario === 'below'
    ? {
        total: 5,
        usable: 1,
        atLimit: 3,
        soonestAvailableAt: now + 38 * 60_000,
        needsSignIn: 1,
        unknown: 0,
      }
    : {
        total: 5,
        usable: 4,
        atLimit: 1,
        soonestAvailableAt: now + 4 * 3_600_000,
        needsSignIn: 0,
        unknown: 0,
      };
}

function round1(n: number) {
  return Math.round(n * 10) / 10;
}
function round2(n: number) {
  return Math.round(n * 100) / 100;
}

export function createStandInFleetPulseServices(
  options: StandInFleetOptions = {},
): FleetPulseServices {
  const scenario = options.scenario ?? 'onTarget';
  const now = options.now ?? (() => STAND_IN_NOW);
  const shape = shapeOf(scenario);
  const pending = <T>(): Promise<Feed<T>> => new Promise<Feed<T>>(() => {});
  const gap = <T>(g: FleetGap): Promise<Feed<T>> =>
    Promise.resolve({ state: 'unavailable', gap: g });
  const ready = <T>(value: T): Promise<Feed<T>> =>
    Promise.resolve({ state: 'ready', value, asOf: now() });
  const synthetic = scenario === 'onTarget' || scenario === 'above' || scenario === 'below';
  const cpuKind = (): StandInCpu => options.cpu ?? defaultCpu(scenario);

  return {
    subscribeActivity(sink: ActivitySink) {
      if (scenario === 'loading') return () => {};
      if (scenario === 'unavailable') {
        queueMicrotask(() => sink.unavailable());
        return () => {};
      }
      queueMicrotask(() => sink.frame(frameAt(shape, now(), cpuKind())));
      if (!options.live) return () => {};
      const timer = setInterval(() => sink.frame(frameAt(shape, now(), cpuKind())), 2_000);
      return () => clearInterval(timer);
    },
    activityHistory(from, to) {
      if (scenario === 'loading') return pending();
      if (!synthetic) return gap('activity-history');
      const samples: ActivitySample[] = [];
      // Up to the minute before now: the live frame fills the last bucket.
      for (let t = from; t < to - 15_000; t += 15_000) {
        const f = frameAt(shape, t, cpuKind());
        samples.push({
          t,
          activeAgents: f.activeAgents,
          tokensPerSec: f.tokensPerSec,
          targetTokensPerSec: f.targetTokensPerSec,
          waiting: waitingAt(scenario, t),
        });
      }
      return ready(samples);
    },
    balance: () =>
      scenario === 'loading'
        ? pending()
        : synthetic
          ? ready(standInBalance(scenario, now(), options.balance, cpuKind()))
          : gap('balance'),
    remedies: () =>
      scenario === 'loading'
        ? pending()
        : synthetic
          ? ready(
              standInBalance(scenario, now(), options.balance, cpuKind()).pools[0]!.state.includes(
                'operator',
              )
                ? OPERATOR_REMEDIES
                : REMEDIES[scenario as 'onTarget' | 'above' | 'below'],
            )
          : gap('remedies'),
    balanceHistory: range =>
      scenario === 'loading'
        ? pending()
        : synthetic
          ? ready(standInHistory(scenario, range, now(), options.balance))
          : gap('balance-history'),
    executorHistory: range =>
      scenario === 'loading'
        ? pending()
        : synthetic
          ? ready(standInExecutors(cpuKind(), range, now()))
          : gap('executor-history'),
    accounts: () =>
      scenario === 'loading'
        ? pending()
        : scenario === 'unavailable'
          ? gap('accounts')
          : ready(standInAccounts(scenario, now())),
    operatorHistory: range => {
      if (scenario === 'loading') return pending();
      if (!synthetic) return gap('operator-history');
      const to = now();
      const from = to - RANGE_MS[range];
      const step = range === '1h' ? 300_000 : range === '24h' ? 3_600_000 : 6 * 3_600_000;
      const slow = scenario === 'below' || options.balance === 'operatorBound';
      const count: SeriesPoint[] = [];
      const p50: SeriesPoint[] = [];
      const p90: SeriesPoint[] = [];
      const present: SeriesPoint[] = [];
      const byResponder: Array<{
        t: number;
        operator: number;
        manager: number;
        auto_answer: number;
      }> = [];
      // Answers per hour times the step's hours, carried as whole counts, so a
      // day holds less than its week and a 5-minute step is not a full hour's.
      const hours = step / 3_600_000;
      const carry = { operator: 0, manager: 0, auto: 0 };
      const take = (k: keyof typeof carry, perHour: number) => {
        carry[k] += perHour * hours;
        const n = Math.floor(carry[k]);
        carry[k] -= n;
        return n;
      };
      for (let t = from; t <= to; t += step) {
        const hour = new Date(t).getUTCHours();
        // Away overnight: answers wait for the morning; present latency stays short.
        const away = hour < 6 || hour >= 22;
        const base = (slow ? 900 : 260) * (1 + 0.3 * drift(t, 13));
        const answered = take('operator', away ? 1 : slow ? 6 : 4);
        count.push({ t, v: answered });
        p50.push({ t, v: Math.round(away ? base * 6 : base) });
        p90.push({ t, v: Math.round(away ? base * 14 : base * 3.2) });
        present.push({ t, v: away ? null : Math.round(base * 0.85) });
        byResponder.push({
          t,
          operator: answered,
          manager: take('manager', away ? 2 : slow ? 1 : 3),
          auto_answer: take('auto', 1),
        });
      }
      return ready({
        count,
        p50,
        p90,
        present_p50: present,
        by_responder: byResponder,
        target_seconds: null,
      });
    },
    accountHistory: range =>
      scenario === 'loading'
        ? pending()
        : scenario === 'unavailable'
          ? gap('account-history')
          : ready(
              standInAccountHistory(scenario === 'today' ? 'onTarget' : scenario, range, now()),
            ),
    waiting: () => {
      const n =
        options.waitingOnYou !== undefined
          ? options.waitingOnYou
          : scenario === 'loading'
            ? null
            : waitingAt(scenario, now());
      return n === null
        ? null
        : { sessions: n, oldestEnteredAt: n > 0 ? now() - 12 * 60_000 : null };
    },
    responseTimes: () =>
      scenario === 'loading'
        ? pending()
        : !synthetic || options.noResponseTimes
          ? gap('response-times')
          : ready({
              window_seconds: 86_400,
              count: 37,
              median_seconds: scenario === 'below' ? 1_140 : 250,
              p90_seconds: scenario === 'below' ? 5_400 : 1_320,
            }),
    executorCount: () => {
      if (scenario === 'loading') return pending();
      if (scenario === 'unavailable') return gap('executor-cpu');
      if (options.executors) {
        return options.executors(undefined).then(summary => ({
          state: 'ready' as const,
          value: { available: summary.available, total: summary.total },
          asOf: now(),
        }));
      }
      const kind = cpuKind();
      // The summary is served today even where CPU is not: 4 of 5 then.
      if (kind === 'unavailable') return ready({ available: 4, total: 5 });
      const rows = standInExecutorCpu(kind);
      return ready({ available: rows.filter(r => r.online).length, total: rows.length });
    },
    executorCpu: () => {
      if (scenario === 'loading') return pending();
      const kind = cpuKind();
      return kind === 'unavailable' ? gap('executor-cpu') : ready(standInExecutorCpu(kind));
    },
    operatorAttention: (from, to) => {
      if (scenario === 'loading') return pending();
      if (!synthetic) return gap('attention');
      // Working hours: the inbox, the sessions and reviews, more in the morning.
      const steps: OperatorAttention['steps'] = [];
      for (let t = Math.ceil(from / 3_600_000) * 3_600_000; t < to; t += 3_600_000) {
        const hour = new Date(t).getUTCHours();
        const n = hour < 7 || hour >= 22 ? 0 : 6 + (hour % 4) * 2;
        const surface = (name: string, per: number) => ({
          surface: name,
          front_end: 'webui',
          active_seconds: Math.min(3600, n * per),
          input_characters: { typed: n * (name === 'inbox' ? 140 : 20), dictated: 0, pasted: 0 },
          words_spoken: 0,
          input_events: { answer: name === 'inbox' ? n : 0 },
          read_words_estimated: { viewport: n * (name === 'review' ? 220 : 90), gaze: null },
        });
        steps.push({
          t,
          surfaces: n ? [surface('inbox', 70), surface('session', 45), surface('review', 60)] : [],
        });
      }
      return ready({ step_seconds: 3600, steps });
    },
    acceptRemedy: remedy => ready({ href: remedy.href }),
    tokensByModel: (from, to) => {
      if (scenario === 'loading') return pending();
      if (!synthetic) return gap('by-model');
      const f = frameAt(shape, now(), cpuKind());
      return ready({
        models: modelUsage(f.tokensPerSec * 0.8, f.tokensPerSec, (to - from) / 1000),
        subscription_cost_usd: subscriptionCost((to - from) / 1000),
      });
    },
    sessionsBreakdown: () => {
      if (scenario === 'loading') return pending();
      if (!synthetic) return gap('sessions-breakdown');
      return ready(
        sessionsBreakdown(
          frameAt(shape, now(), cpuKind()).activeAgents,
          waitingAt(scenario, now()),
        ),
      );
    },
    responseHistogram: range => {
      if (scenario === 'loading') return pending();
      if (!synthetic) return gap('response-histogram');
      const seconds = RANGE_MS[range] / 1000;
      return ready(
        responseHistogram(
          Math.round((seconds / 86_400) * 37),
          scenario === 'below' ? 1_140 : 250,
          seconds,
        ),
      );
    },
    gitActivity: (from, to) => {
      if (scenario === 'loading') return pending();
      if (!synthetic) return gap('git-activity');
      return ready(gitActivity(scenario === 'below' ? 9 : 14, (to - from) / 86_400_000));
    },
    policiesCodified: (from, to) =>
      scenario === 'loading'
        ? pending()
        : synthetic
          ? ready({
              count: Math.round(((to - from) / 86_400_000) * 1.2),
              by_destination: {
                behavior_file: Math.round(((to - from) / 86_400_000) * 0.7),
                spec: Math.round(((to - from) / 86_400_000) * 0.3),
                knowledge_base: Math.round(((to - from) / 86_400_000) * 0.2),
              },
            })
          : gap('policies'),
    executorCpuHistory: (from, to) => {
      if (scenario === 'loading') return pending();
      const kind = cpuKind();
      // The latest sample is the CPU read's own (at `now`): the history ends a minute before it.
      return kind === 'unavailable' || !synthetic
        ? gap('executor-cpu-history')
        : ready(standInCpuHistory(kind, from, to - 60_000));
    },
    navigate: options.navigate ?? (() => {}),
    now,
    pollMs: 0,
  };
}
