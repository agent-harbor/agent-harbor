/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A simulated fleet that drives the fleet pulse in real time for Storybook
 * (the operator, 2026-11-24: "design the stand-ins to drive the UI already
 * with some plausible data"). Deterministic for a seed, so captures repeat.
 *
 * The model, stepped one simulated second at a time:
 * - Sessions arrive as a Poisson process (the scenario's rate, up to its
 *   cap) on the least-loaded online machine; a working session asks for
 *   input with a constant hazard (a mean working stretch), finishes with
 *   another, and a waiting one is answered after a log-normal answer time
 *   (the scenario's median and spread); while the operator is away nothing
 *   is answered.
 * - Tokens: each working session burns about 280 tok/s with per-session
 *   noise; bursts of 1.6× come and go.
 * - CPU per machine: a base load plus a share per working session (the
 *   scenario's cost; a session waiting for input idles at a sixth of it)
 *   with slow noise; past saturation the excess is CPU pressure (PSI).
 *   Every so often a machine drops offline for a few minutes and comes back.
 */

import { createSignal } from 'solid-js';

import {
  cpuDemand,
  type ExecutorCpu,
} from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import { cpuStat, type CpuStat } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-series';
import type {
  ActivityFrame,
  ActivitySample,
  BalanceSample,
  Feed,
  FleetGap,
  ResponseTimes,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type {
  ActivitySink,
  FleetPulseServices,
} from '../components/fleet-pulse/fleet-pulse-services';
import {
  simAccounts,
  simHistory,
  simSample,
  syntheticActivity,
  syntheticCpu,
} from './fleet-sim-balance';
import { attentionSteps, policiesCodified, responseSteps, simOffer } from './fleet-sim-operator';
import {
  gitActivity,
  modelUsage,
  responseHistogram,
  sessionsBreakdown,
  subscriptionCost,
} from './fleet-detail-data';

/** Commits a day the simulated operator and their fleet make. */
const COMMITS_PER_DAY: Record<SimScenario, number> = {
  calm: 6,
  busy: 18,
  overloaded: 22,
  away: 8,
  limit: 16,
  'remedies-left': 16,
  capped: 18,
};

/**
 * The scenarios (Remedies.md § Near the practical limit, Inference-Remedies.md
 * § Acquisition open or capped):
 * - `remedies-left`: the operator is the bottleneck though the manager
 *   already resolves most blocked sessions and the operator has put in long
 *   hours, but reasonable remedies remain: the away hours go unused, the
 *   interview and the delegation are open; and the rented machine idles,
 *   so a `release.*` remedy is offered too.
 * - `limit`: the same fleet at its end state: the manager runs away-hours
 *   work, the interview is taken and the delegation on, so nothing
 *   reasonable is left (near the practical limit).
 * - `capped`: the busy fleet, whose inference binds while the workspace's
 *   policy caps acquisition: no subscription is offered.
 */
export type SimScenario =
  | 'calm'
  | 'busy'
  | 'overloaded'
  | 'away'
  | 'limit'
  | 'remedies-left'
  | 'capped';

interface Params {
  arrivalsPerMin: number;
  cap: number;
  workMinutes: number;
  finishMinutes: number;
  answerMedianMin: number;
  answerSigma: number;
  sessionCost: number;
  machines: Array<{ name: string; cores: number }>;
  away: boolean;
  /** Ready work the planner keeps on hand, on average. */
  readyBase: number;
  /** Accounts in rotation (each serves about six sessions). */
  accounts: number;
  /** The rented machine gets no sessions: it idles, billing (a `release.*` remedy). */
  idleRented?: boolean;
}

const MACHINES = [
  { name: 'build-01', cores: 16 },
  { name: 'build-02', cores: 16 },
  { name: 'build-03', cores: 16 },
  { name: 'mac-01', cores: 10 },
  { name: 'gpu-01', cores: 32 },
  { name: 'rent-01', cores: 8 },
];

/** The scenario's fleet as the balance sizes it: its concurrency cap, machines, session cost, ready work and accounts. */
export function simFleetShape(
  scenario: SimScenario,
): Pick<Params, 'cap' | 'machines' | 'sessionCost' | 'readyBase' | 'accounts'> {
  const p = PARAMS[scenario];
  return {
    cap: p.cap,
    machines: p.machines,
    sessionCost: p.sessionCost,
    readyBase: p.readyBase,
    accounts: p.accounts,
  };
}

const PARAMS: Record<SimScenario, Params> = {
  calm: {
    arrivalsPerMin: 0.35,
    cap: 10,
    workMinutes: 7,
    finishMinutes: 30,
    answerMedianMin: 3,
    answerSigma: 0.7,
    sessionCost: 0.12,
    machines: MACHINES,
    away: false,
    readyBase: 1.5,
    accounts: 5,
  },
  busy: {
    arrivalsPerMin: 1.2,
    cap: 22,
    workMinutes: 6,
    finishMinutes: 25,
    answerMedianMin: 5,
    answerSigma: 0.8,
    sessionCost: 0.13,
    machines: MACHINES,
    away: false,
    readyBase: 12,
    accounts: 4,
  },
  overloaded: {
    arrivalsPerMin: 1.6,
    cap: 28,
    workMinutes: 8,
    finishMinutes: 30,
    answerMedianMin: 4,
    answerSigma: 0.8,
    sessionCost: 0.28,
    machines: MACHINES.slice(0, 5),
    away: false,
    readyBase: 16,
    accounts: 6,
  },
  away: {
    arrivalsPerMin: 0.9,
    cap: 18,
    workMinutes: 5,
    finishMinutes: 25,
    answerMedianMin: 4,
    answerSigma: 0.8,
    sessionCost: 0.15,
    machines: MACHINES,
    away: true,
    readyBase: 9,
    accounts: 5,
  },
  limit: {
    arrivalsPerMin: 1.1,
    cap: 20,
    workMinutes: 6,
    finishMinutes: 25,
    answerMedianMin: 12,
    answerSigma: 0.7,
    sessionCost: 0.12,
    // At its end state the fleet rents nothing: the five owned machines
    // (`idleRented` adds rent-01, idling, so that story counts six).
    machines: MACHINES.slice(0, 5),
    away: false,
    readyBase: 14,
    accounts: 6,
  },
  'remedies-left': {
    arrivalsPerMin: 1.1,
    cap: 20,
    workMinutes: 6,
    finishMinutes: 25,
    answerMedianMin: 12,
    answerSigma: 0.7,
    sessionCost: 0.12,
    machines: MACHINES,
    away: false,
    readyBase: 14,
    accounts: 6,
    idleRented: true,
  },
  capped: {
    arrivalsPerMin: 1.2,
    cap: 22,
    workMinutes: 6,
    finishMinutes: 25,
    answerMedianMin: 1.5,
    answerSigma: 0.8,
    sessionCost: 0.13,
    machines: MACHINES,
    away: false,
    readyBase: 12,
    accounts: 2,
  },
};

/** mulberry32: a small seeded PRNG. */
function prng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

interface Session {
  /** A stable id (`sim-0001`), for the inbox and the fixtures. */
  id: string;
  machine: number;
  waiting: boolean;
  since: number;
  answerAt: number;
  rate: number;
}

export interface FleetSim {
  /** The simulated clock (ms). */
  now(): number;
  /** Advances the simulation by `ms` of simulated time. */
  advance(ms: number): void;
  frame(): ActivityFrame;
  waiting(): { sessions: number; oldestEnteredAt: number | null };
  executors(): ExecutorCpu[];
  responseTimes(): ResponseTimes;
  /** The samples recorded every 15 s while advancing (the last hour). */
  history(): ActivitySample[];
  /** The fleet's CPU recorded every minute while advancing (the last hour). */
  cpuHistory(): CpuStat[];
  /** What the balance reads: sessions, ready work, accounts, the operator's pace. */
  state(): SimState;
  /** The balance samples recorded every minute while advancing (the last hour). */
  balanceSamples(): BalanceSample[];
  /** The sessions now: waiting ones with the time they started waiting. */
  sessions(): Array<{ id: string; machine: string; waiting: boolean; since: number }>;
  /** Every answer: when, and how long the session had waited (s). */
  answers(): Array<{ at: number; seconds: number }>;
  /** Each executor's busy cores and sessions, recorded every minute (the last hour). */
  executorSamples(): Array<{
    t: number;
    rows: Array<{
      executor: string;
      busy_cores: number | null;
      pressure: number | null;
      sessions: number;
    }>;
  }>;
  /** The scenario's machines. */
  machines(): Array<{ name: string; cores: number }>;
}

/** The simulation's state as the balance reads it (fleet-sim-balance.ts). */
export interface SimState {
  t: number;
  scenario: SimScenario;
  working: number;
  waiting: number;
  oldestWaitSeconds: number | null;
  ready: number;
  /** Each account: usable now, or at a limit until a time, or signed out. */
  accounts: Array<{ name: string; limitedUntil: number; signedOut: boolean }>;
  /** The median answer time of the last day (s), `null` with none. */
  medianAnswerSeconds: number | null;
  away: boolean;
  /** CPU per session on a 16-core machine (share of its cores). */
  sessionCost: number;
  /** The most sessions the fleet runs at once (the scenario's concurrency cap). */
  cap: number;
  executors: ExecutorCpu[];
  /** Sessions per machine, by name. */
  perMachine: Record<string, number>;
}

export function createFleetSim(
  options: {
    scenario?: SimScenario;
    seed?: number;
    start?: number;
    /** The rented machine idles, billing (a `release.*` remedy), whatever the scenario. */
    idleRented?: boolean;
  } = {},
): FleetSim {
  const base = PARAMS[options.scenario ?? 'busy'];
  // An idling rented machine joins a fleet that has none, so the count says six.
  const rented = MACHINES.find(m => m.name.startsWith('rent-'))!;
  const p: Params =
    options.idleRented === undefined
      ? base
      : {
          ...base,
          idleRented: options.idleRented,
          machines:
            options.idleRented && !base.machines.includes(rented)
              ? [...base.machines, rented]
              : base.machines,
        };
  const rnd = prng(options.seed ?? 7);
  const gauss = () => {
    const u = Math.max(1e-9, rnd());
    return Math.sqrt(-2 * Math.log(u)) * Math.cos(2 * Math.PI * rnd());
  };
  let t = options.start ?? Date.UTC(2026, 10, 24, 9, 0, 0);
  const sessions: Session[] = [];
  const answers: Array<{ at: number; seconds: number }> = [];
  const offlineUntil = p.machines.map(() => 0);
  const noise = p.machines.map(() => 0);
  let burst = 1;
  let tokens = 0;
  const samples: ActivitySample[] = [];
  let lastSample = 0;
  const cpuSamples: CpuStat[] = [];
  let lastCpu = 0;
  const ACCOUNT_NAMES = [
    'team-pool-a',
    'team-pool-b',
    'ci-pool',
    'review-pool',
    'night-pool',
    'spare-pool',
  ];
  const accounts = ACCOUNT_NAMES.slice(0, p.accounts).map(name => ({
    name,
    limitedUntil: 0,
    signedOut: false,
  }));
  let ready = p.readyBase;
  const balanceRecord: BalanceSample[] = [];
  const executorRecord: ReturnType<FleetSim['executorSamples']> = [];
  let sessionCount = 0;

  const online = (i: number) => offlineUntil[i]! <= t;
  const load = (i: number) => sessions.filter(s => s.machine === i).length;
  /** The CPU a machine's sessions use, in working sessions: a waiting one idles at a sixth. */
  const cpuSessions = (i: number) =>
    sessions.reduce((n, s) => n + (s.machine !== i ? 0 : s.waiting ? 1 / 6 : 1), 0);

  function step() {
    t += 1000;
    // Arrivals.
    // A session starts only on a usable account (about six sessions each).
    const usable = accounts.filter(a => a.limitedUntil <= t && !a.signedOut).length;
    if (sessions.length < Math.min(p.cap, usable * 6) && rnd() < p.arrivalsPerMin / 60) {
      const candidates = p.machines
        .map((_, i) => i)
        .filter(i => online(i) && !(p.idleRented && p.machines[i]!.name.startsWith('rent-')));
      if (candidates.length > 0) {
        const machine = candidates.sort(
          (a, b) => load(a) / p.machines[a]!.cores - load(b) / p.machines[b]!.cores,
        )[0]!;
        sessions.push({
          id: `sim-${String(++sessionCount).padStart(4, '0')}`,
          machine,
          waiting: false,
          since: t,
          answerAt: 0,
          rate: 280 * (1 + 0.25 * gauss()),
        });
      }
    }
    // Transitions.
    for (let i = sessions.length - 1; i >= 0; i--) {
      const s = sessions[i]!;
      if (!s.waiting) {
        if (rnd() < 1 / (p.finishMinutes * 60)) {
          sessions.splice(i, 1);
          continue;
        }
        if (rnd() < 1 / (p.workMinutes * 60)) {
          s.waiting = true;
          s.since = t;
          const minutes = p.answerMedianMin * Math.exp(p.answerSigma * gauss());
          s.answerAt = t + minutes * 60_000;
        }
      } else if (!p.away && t >= s.answerAt) {
        answers.push({ at: t, seconds: (t - s.since) / 1000 });
        s.waiting = false;
        s.since = t;
      }
    }
    // A machine now and then drops offline for a few minutes; its sessions move.
    if (rnd() < 1 / (25 * 60)) {
      const i = Math.floor(rnd() * p.machines.length);
      offlineUntil[i] = t + (3 + rnd() * 5) * 60_000;
      let to = (i + 1) % p.machines.length;
      if (p.idleRented && p.machines[to]!.name.startsWith('rent-'))
        to = (to + 1) % p.machines.length;
      for (const s of sessions) if (s.machine === i) s.machine = to;
    }
    // An account reaches its window's limit now and then and is back an hour or three later;
    // more often the busier the fleet.
    if (rnd() < sessions.length / Math.max(1, p.cap) / (120 * 60)) {
      const a = accounts[Math.floor(rnd() * accounts.length)]!;
      if (a.limitedUntil <= t) a.limitedUntil = t + (40 + rnd() * 60) * 60_000;
    }
    if (rnd() < 1 / (6 * 3600)) accounts[accounts.length - 1]!.signedOut = true;
    // Ready work drifts around what the planner keeps on hand.
    ready = Math.max(0, ready + 0.002 * (p.readyBase - ready) + 0.05 * gauss());
    // Slow noise and bursts.
    for (let i = 0; i < noise.length; i++) noise[i] = noise[i]! * 0.98 + 0.02 * gauss() * 0.15;
    if (rnd() < 1 / 180) burst = burst > 1 ? 1 : 1.6;
    const working = sessions.filter(s => !s.waiting);
    const target = working.reduce((sum, s) => sum + s.rate, 0) * burst * (1 + 0.05 * gauss());
    tokens = tokens * 0.85 + Math.max(0, target) * 0.15;
    if (t - lastSample >= 15_000) {
      lastSample = t;
      samples.push({
        t,
        activeAgents: working.length,
        tokensPerSec: tokens,
        targetTokensPerSec: 3900,
        waiting: sessions.length - working.length,
      });
      while (samples.length > 240) samples.shift();
    }
    if (t - lastCpu >= 60_000) {
      lastCpu = t;
      cpuSamples.push(cpuStat(sim.executors(), t));
      while (cpuSamples.length > 60) cpuSamples.shift();
      balanceRecord.push(simSample(sim.state()));
      while (balanceRecord.length > 60) balanceRecord.shift();
      executorRecord.push({
        t,
        rows: sim.executors().map(e => ({
          executor: e.executor,
          busy_cores: e.online ? e.cpu_util * e.cores : null,
          pressure: e.online ? cpuDemand(e).pressure : null,
          sessions: load(p.machines.findIndex(m => m.name === e.executor)),
        })),
      });
      while (executorRecord.length > 60) executorRecord.shift();
    }
  }

  const sim: FleetSim = {
    now: () => t,
    advance(ms) {
      for (let k = 0; k < Math.round(ms / 1000); k++) step();
    },
    frame() {
      const working = sessions.filter(s => !s.waiting);
      return {
        activeAgents: working.length,
        tokensPerSec: Math.round(tokens),
        targetTokensPerSec: 3900,
        idleSinceMs: working.length > 0 ? null : t - 60_000,
        scope: 'fleet',
        executors: p.machines.map((m, i) => ({
          deviceName: m.name,
          activeAgents: working.filter(s => s.machine === i).length,
          tokensPerSec: 0,
          online: online(i),
        })),
      };
    },
    waiting() {
      const waiting = sessions.filter(s => s.waiting);
      return {
        sessions: waiting.length,
        oldestEnteredAt: waiting.length > 0 ? Math.min(...waiting.map(s => s.since)) : null,
      };
    },
    executors() {
      return p.machines.map((m, i) => {
        const n = cpuSessions(i);
        const demand = 0.08 + n * p.sessionCost * (16 / m.cores) + noise[i]!;
        const util = Math.min(1, Math.max(0.02, demand));
        const psi = Math.max(0, Math.min(1, demand - 0.97));
        return {
          executor: m.name,
          cores: m.cores,
          cpu_util: util,
          load1: Math.round(m.cores * (util + psi) * 10) / 10,
          psi_cpu_some: m.name === 'mac-01' ? null : psi,
          steal: null,
          online: online(i),
        };
      });
    },
    responseTimes() {
      const recent = answers
        .filter(a => a.at > t - 86_400_000)
        .map(a => a.seconds)
        .sort((a, b) => a - b);
      const q = (f: number) =>
        recent.length ? recent[Math.min(recent.length - 1, Math.floor(f * recent.length))]! : null;
      return {
        window_seconds: 86_400,
        count: recent.length,
        median_seconds: q(0.5),
        p90_seconds: q(0.9),
      };
    },
    history: () => samples.slice(),
    cpuHistory: () => cpuSamples.slice(),
    balanceSamples: () => balanceRecord.slice(),
    sessions: () =>
      sessions.map(s => ({
        id: s.id,
        machine: p.machines[s.machine]!.name,
        waiting: s.waiting,
        since: s.since,
      })),
    answers: () => answers.slice(),
    executorSamples: () => executorRecord.slice(),
    machines: () => p.machines.map(m => ({ ...m })),
    state() {
      const waitingNow = sessions.filter(s => s.waiting);
      const rt = sim.responseTimes();
      const perMachine: Record<string, number> = {};
      p.machines.forEach((m, i) => (perMachine[m.name] = load(i)));
      return {
        t,
        scenario: options.scenario ?? 'busy',
        working: sessions.length - waitingNow.length,
        waiting: waitingNow.length,
        oldestWaitSeconds:
          waitingNow.length > 0 ? (t - Math.min(...waitingNow.map(s => s.since))) / 1000 : null,
        ready: Math.round(ready),
        accounts: accounts.map(a => ({ ...a })),
        medianAnswerSeconds: rt.median_seconds,
        away: p.away,
        sessionCost: p.sessionCost,
        cap: p.cap,
        executors: sim.executors(),
        perMachine,
      };
    },
  };
  // Warm up two hours so the plots open full and steady and the history is the stream's own past.
  sim.advance(2 * 60 * 60_000);
  return sim;
}

/**
 * The fleet pulse's services over a simulated fleet, streaming through the
 * same interface the live SSE feeds (`subscribeActivity`), so the ViewModel's
 * real update path is what runs: a frame every 2 s of wall time, each
 * advancing the simulation by `2 s × speed`; the inbox's waiting sessions as
 * a signal; the CPU samples and answer times read when the ViewModel polls.
 * One simulation fans out to every subscriber, so side-by-side strips show
 * the same fleet.
 */
/** How far back the simulated history reaches before the simulation ran: a week. */
const PAST_MS = 7 * 86_400_000;

export function createSimFleetPulseServices(
  options: {
    scenario?: SimScenario;
    seed?: number;
    speed?: number;
    navigate?: (path: string) => void;
    /** The rented machine idles (a `release.*` remedy), whatever the scenario. */
    idleRented?: boolean;
    /**
     * A server of today: the activity stream, the inbox, the executor count
     * and the account limits are served; the balance, its history, the
     * remedies, the CPU samples and the answer times are gaps.
     */
    today?: boolean;
  } = {},
): FleetPulseServices {
  const sim = createFleetSim({
    ...(options.scenario ? { scenario: options.scenario } : {}),
    ...(options.seed !== undefined ? { seed: options.seed } : {}),
    ...(options.idleRented !== undefined ? { idleRented: options.idleRented } : {}),
  });
  const speed = options.speed ?? 1;
  const sinks = new Set<ActivitySink>();
  const [waiting, setWaiting] = createSignal(sim.waiting());
  let timer: ReturnType<typeof setInterval> | null = null;
  const tick = () => {
    sim.advance(2000 * speed);
    setWaiting(sim.waiting());
    const frame = sim.frame();
    for (const s of sinks) s.frame(frame);
  };
  const ready = <T>(value: T): Promise<Feed<T>> =>
    Promise.resolve({ state: 'ready', value, asOf: sim.now() });
  const gap = <T>(g: FleetGap): Promise<Feed<T>> =>
    Promise.resolve({ state: 'unavailable', gap: g });
  const today = options.today ?? false;
  const scenario = options.scenario ?? 'busy';
  return {
    subscribeActivity(sink) {
      sinks.add(sink);
      queueMicrotask(() => sink.frame(sim.frame()));
      if (timer === null) timer = setInterval(tick, 2000);
      return () => {
        sinks.delete(sink);
        if (sinks.size === 0 && timer !== null) {
          clearInterval(timer);
          timer = null;
        }
      };
    },
    // Before the simulation recorded, the scenario's typical day (a minute a sample).
    activityHistory: (from, to) => {
      if (today) return gap('activity-history');
      const recorded = sim.history();
      const first = recorded[0]?.t ?? to;
      const past: ActivitySample[] = [];
      for (
        let t = Math.ceil(Math.max(from, first - PAST_MS) / 60_000) * 60_000;
        t < first;
        t += 60_000
      )
        past.push(syntheticActivity(scenario, t));
      return ready([...past, ...recorded.filter(s => s.t >= from && s.t <= to)]);
    },
    balance: () => (today ? gap('balance') : ready(simOffer(sim, scenario).snapshot)),
    remedies: () => (today ? gap('remedies') : ready(simOffer(sim, scenario).remedies)),
    balanceHistory: range =>
      today
        ? gap('balance-history')
        : ready(simHistory(scenario, range, sim.now(), sim.balanceSamples())),
    operatorHistory: range => {
      if (today) return gap('operator-history');
      const steps = responseSteps(
        sim,
        scenario,
        range === '1h' ? 1 : range === '24h' ? 24 : range === '7d' ? 168 : 720,
      );
      const series = (k: 'count' | 'median_seconds' | 'p90_seconds' | 'present_median_seconds') =>
        steps.map(s => ({ t: s.t, v: s[k] }));
      return ready({
        count: series('count'),
        p50: series('median_seconds'),
        p90: series('p90_seconds'),
        present_p50: series('present_median_seconds'),
        by_responder: steps.map(s => ({ t: s.t, ...s.by_responder })),
        target_seconds: 900,
      });
    },
    operatorAttention: (from, to) => {
      if (today) return gap('attention');
      const hours = Math.max(1, Math.ceil((Math.min(to, sim.now()) - from) / 3_600_000));
      return ready({
        step_seconds: 3600,
        steps: attentionSteps(sim, scenario, Math.min(hours, 24 * 31)),
      });
    },
    // Accepting the away-hours or the hunting remedy opens a Manager
    // conversation (Away-Hours.md; Backlog-Remedies.md § Hunt).
    acceptRemedy: remedy =>
      ready({
        href:
          remedy.action === 'operator.away_work'
            ? '/c/conv-away-hours'
            : remedy.action === 'backlog.hunt'
              ? '/c/conv-issue-hunting'
              : remedy.href,
      }),
    tokensByModel: (from, to) => {
      if (today) return gap('by-model');
      const h = sim.history();
      const mean = h.length ? h.reduce((a, s) => a + s.tokensPerSec, 0) / h.length : 0;
      return ready({
        models: modelUsage(mean, sim.frame().tokensPerSec, (to - from) / 1000),
        subscription_cost_usd: subscriptionCost((to - from) / 1000),
      });
    },
    sessionsBreakdown: () => {
      if (today) return gap('sessions-breakdown');
      const st = sim.state();
      return ready(sessionsBreakdown(st.working, st.waiting));
    },
    responseHistogram: range => {
      if (today) return gap('response-histogram');
      const hours = range === '1h' ? 1 : range === '24h' ? 24 : range === '7d' ? 168 : 720;
      const steps = responseSteps(sim, scenario, hours);
      const count = steps.reduce((a, s) => a + s.count, 0);
      const median = sim.responseTimes().median_seconds ?? 300;
      return ready(responseHistogram(count, median, hours * 3600));
    },
    gitActivity: (from, to) =>
      today
        ? gap('git-activity')
        : ready(gitActivity(COMMITS_PER_DAY[scenario], (to - from) / 86_400_000)),
    executorHistory: () => {
      if (today) return gap('executor-history');
      const samples = sim.executorSamples();
      return ready(
        sim.machines().map(m => ({
          executor: m.name,
          ownership: m.name.startsWith('rent-') ? ('managed' as const) : ('owned' as const),
          cores: m.cores,
          points: samples.map(s => {
            const r = s.rows.find(x => x.executor === m.name)!;
            return { t: s.t, v: r.busy_cores === null ? null : r.busy_cores / m.cores };
          }),
          load: samples.map(s => {
            const r = s.rows.find(x => x.executor === m.name)!;
            return {
              t: s.t,
              v: r.busy_cores === null ? null : r.busy_cores / m.cores + (r.pressure ?? 0),
            };
          }),
          sessions: samples.map(s => ({
            t: s.t,
            v: s.rows.find(x => x.executor === m.name)!.sessions,
          })),
        })),
      );
    },
    policiesCodified: (from, to) =>
      today ? gap('policies') : ready(policiesCodified(scenario, from, to)),
    accounts: () => ready(simAccounts(sim.state())),
    accountHistory: () => gap('account-history'),
    waiting,
    responseTimes: () => (today ? gap('response-times') : ready(sim.responseTimes())),
    executorCount: () => {
      const rows = sim.executors();
      return ready({ available: rows.filter(r => r.online).length, total: rows.length });
    },
    executorCpu: () => (today ? gap('executor-cpu') : ready(sim.executors())),
    executorCpuHistory: (from, to) => {
      if (today) return gap('executor-cpu-history');
      const recorded = sim.cpuHistory();
      const first = recorded[0]?.t ?? to;
      const machines = sim.executors().length;
      const past: CpuStat[] = [];
      for (
        let t = Math.ceil(Math.max(from, first - PAST_MS) / 60_000) * 60_000;
        t < first;
        t += 60_000
      )
        past.push(syntheticCpu(scenario, t, machines));
      return ready([...past, ...recorded.filter(s => s.t >= from && s.t <= to)]);
    },
    navigate: options.navigate ?? (() => {}),
    now: () => sim.now(),
    // The CPU samples and answer times are re-read every 10 s of wall time.
    pollMs: 10_000,
  };
}
