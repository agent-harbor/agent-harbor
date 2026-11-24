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
 * - CPU per machine: a base load plus a share per session (the scenario's
 *   cost) with slow noise; past saturation the excess is CPU pressure (PSI).
 *   Every so often a machine drops offline for a few minutes and comes back.
 */

import { createSignal } from 'solid-js';

import type { ExecutorCpu } from '@agent-harbor/webui-shared/lib/fleet-summary/cpu-profile';
import type {
  ActivityFrame,
  ActivitySample,
  Feed,
  ResponseTimes,
} from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type {
  ActivitySink,
  FleetPulseServices,
} from '../components/fleet-pulse/fleet-pulse-services';
import { standInBalance } from './fleet-pulse';

export type SimScenario = 'calm' | 'busy' | 'overloaded' | 'away';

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
}

const MACHINES = [
  { name: 'build-01', cores: 16 },
  { name: 'build-02', cores: 16 },
  { name: 'build-03', cores: 16 },
  { name: 'mac-01', cores: 10 },
  { name: 'gpu-01', cores: 32 },
  { name: 'rent-01', cores: 8 },
];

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
  },
  busy: {
    arrivalsPerMin: 1.2,
    cap: 22,
    workMinutes: 6,
    finishMinutes: 25,
    answerMedianMin: 5,
    answerSigma: 0.8,
    sessionCost: 0.17,
    machines: MACHINES,
    away: false,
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
}

export function createFleetSim(
  options: { scenario?: SimScenario; seed?: number; start?: number } = {},
): FleetSim {
  const p = PARAMS[options.scenario ?? 'busy'];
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

  const online = (i: number) => offlineUntil[i]! <= t;
  const load = (i: number) => sessions.filter(s => s.machine === i).length;

  function step() {
    t += 1000;
    // Arrivals.
    if (sessions.length < p.cap && rnd() < p.arrivalsPerMin / 60) {
      const candidates = p.machines.map((_, i) => i).filter(online);
      if (candidates.length > 0) {
        const machine = candidates.sort(
          (a, b) => load(a) / p.machines[a]!.cores - load(b) / p.machines[b]!.cores,
        )[0]!;
        sessions.push({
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
      for (const s of sessions) if (s.machine === i) s.machine = (i + 1) % p.machines.length;
    }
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
        const n = load(i);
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
  };
  // Warm up an hour so the plots open full and the history is the stream's own past.
  sim.advance(60 * 60_000);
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
export function createSimFleetPulseServices(
  options: {
    scenario?: SimScenario;
    seed?: number;
    speed?: number;
    navigate?: (path: string) => void;
  } = {},
): FleetPulseServices {
  const sim = createFleetSim({
    ...(options.scenario ? { scenario: options.scenario } : {}),
    ...(options.seed !== undefined ? { seed: options.seed } : {}),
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
    activityHistory: () => ready(sim.history()),
    balance: () => ready(standInBalance('onTarget', sim.now())),
    remedies: () => Promise.resolve({ state: 'unavailable', gap: 'remedies' }),
    balanceHistory: () => Promise.resolve({ state: 'unavailable', gap: 'balance-history' }),
    executorHistory: () => Promise.resolve({ state: 'unavailable', gap: 'executor-history' }),
    operatorHistory: () => Promise.resolve({ state: 'unavailable', gap: 'operator-history' }),
    accounts: () => Promise.resolve({ state: 'unavailable', gap: 'accounts' }),
    accountHistory: () => Promise.resolve({ state: 'unavailable', gap: 'account-history' }),
    waiting,
    responseTimes: () => ready(sim.responseTimes()),
    executorCount: () => {
      const rows = sim.executors();
      return ready({ available: rows.filter(r => r.online).length, total: rows.length });
    },
    executorCpu: () => ready(sim.executors()),
    navigate: options.navigate ?? (() => {}),
    now: () => sim.now(),
    // The CPU samples and answer times are re-read every 10 s of wall time.
    pollMs: 10_000,
  };
}
