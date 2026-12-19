/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The simulated fleet that drives the fleet pulse in Storybook: seeded and
 * repeatable, plausible in each scenario, and streamed through the service
 * interface the live SSE feeds.
 */

import { createRoot } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createFleetPulseVM } from '../../components/fleet-pulse/fleet-pulse-vm';
import {
  createFleetSim,
  createSimFleetPulseServices,
  simFleetShape,
  type SimScenario,
} from '../fleet-sim';
import { simBalance, simRemedies } from '../fleet-sim-balance';

afterEach(() => vi.useRealTimers());

describe('the simulated fleet', () => {
  it('repeats for a seed', () => {
    const a = createFleetSim({ scenario: 'busy', seed: 3 });
    const b = createFleetSim({ scenario: 'busy', seed: 3 });
    a.advance(120_000);
    b.advance(120_000);
    expect(a.frame()).toEqual(b.frame());
    expect(a.executors()).toEqual(b.executors());
  });

  it('opens with an hour of history at 15 s buckets', () => {
    expect(createFleetSim({ scenario: 'calm' }).history()).toHaveLength(240);
  });

  it('keeps sessions waiting while the operator is away, and answers them otherwise', () => {
    const away = createFleetSim({ scenario: 'away', seed: 5 });
    const busy = createFleetSim({ scenario: 'busy', seed: 5 });
    away.advance(30 * 60_000);
    busy.advance(30 * 60_000);
    expect(away.waiting().sessions).toBeGreaterThan(busy.waiting().sessions);
    expect(away.responseTimes().count).toBe(0);
    expect(busy.responseTimes().median_seconds).not.toBeNull();
  });

  it('loads the machines past their ideal when overloaded', () => {
    const sim = createFleetSim({ scenario: 'overloaded', seed: 9 });
    const pressured = sim.executors().filter(e => e.online && (e.psi_cpu_some ?? 0) > 0);
    expect(pressured.length).toBeGreaterThan(0);
  });

  it('streams frames to every subscriber through the services the ViewModel reads', async () => {
    vi.useFakeTimers();
    const services = createSimFleetPulseServices({ scenario: 'busy', seed: 7, speed: 10 });
    const vms = createRoot(() => [createFleetPulseVM(services), createFleetPulseVM(services)]);
    await vi.advanceTimersByTimeAsync(10);
    const before = vms[0]!.latest();
    await vi.advanceTimersByTimeAsync(2000);
    expect(vms[0]!.latest()).not.toBe(before);
    expect(vms[0]!.latest()).toEqual(vms[1]!.latest());
    expect(vms[0]!.sessionsSeries().length).toBeGreaterThan(200);
  });
});

describe('the simulated balance', () => {
  it('names the scarce capacity of each scenario and never runs more than it allows', async () => {
    const expected: Record<string, string> = {
      calm: 'backlog',
      overloaded: 'compute',
      away: 'operator',
    };
    for (const [scenario, factor] of Object.entries(expected)) {
      const services = createSimFleetPulseServices({ scenario: scenario as never, seed: 11 });
      const b = await services.balance();
      if (b.state !== 'ready') throw new Error('balance not ready');
      const pool = b.value.pools[0]!;
      expect(pool.state.split('+')).toContain(factor);
      expect(pool.throughput).toBe(
        Math.min(pool.compute, pool.inference, pool.backlog ?? Infinity, pool.operator ?? Infinity),
      );
    }
  });

  it('serves the gaps of a server of today', async () => {
    const services = createSimFleetPulseServices({ today: true });
    expect((await services.balance()).state).toBe('unavailable');
    expect((await services.remedies()).state).toBe('unavailable');
    expect((await services.executorCpu()).state).toBe('unavailable');
    expect((await services.accounts()).state).toBe('ready');
    expect((await services.executorCount()).state).toBe('ready');
  });

  it('serves the CPU recorded over the warm-up, a sample a minute', async () => {
    const services = createSimFleetPulseServices({ scenario: 'busy', seed: 3 });
    const now = services.now!();
    const h = await services.executorCpuHistory(now - 30 * 60_000, now);
    if (h.state !== 'ready') throw new Error('history not ready');
    expect(h.value.length).toBeGreaterThanOrEqual(29);
    expect(h.value.every(s => s.online > 0 && s.mean !== null)).toBe(true);
  });
});

describe('the simulated day', () => {
  it('serves a typical day before the simulation ran, at most a week back', async () => {
    const services = createSimFleetPulseServices({ scenario: 'busy', seed: 3 });
    const now = services.now!();
    const day = await services.activityHistory(now - 86_400_000, now);
    if (day.state !== 'ready') throw new Error('history not ready');
    expect(day.value.length).toBeGreaterThan(1400);
    const ever = await services.executorCpuHistory(0, now);
    if (ever.state !== 'ready') throw new Error('history not ready');
    expect(ever.value.length).toBeLessThanOrEqual(7 * 1440 + 60);
  });
});

describe('near the practical limit', () => {
  async function stateOf(scenario: SimScenario) {
    let vm!: ReturnType<typeof createFleetPulseVM>;
    const dispose = createRoot(d => {
      vm = createFleetPulseVM(createSimFleetPulseServices({ scenario, seed: 11 }));
      vm.open();
      return d;
    });
    await vi.waitFor(() => expect(vm.practicalLimit().state).not.toBe('normal'), {
      timeout: 3000,
    });
    const limit = vm.practicalLimit();
    dispose();
    return limit;
  }

  it('is where the limit scenario runs: nothing reasonable is left', async () => {
    const limit = await stateOf('limit');
    expect(limit.state).toBe('near-practical-limit');
    expect(limit.share!).toBeGreaterThanOrEqual(0.8);
    expect(limit.activeHours).toBeGreaterThanOrEqual(25);
    // The snapshot carries the state, as the hub will.
    const b = await createSimFleetPulseServices({ scenario: 'limit', seed: 11 }).balance();
    expect(b.state === 'ready' && b.value.operator?.near_limit).toBe('near-practical-limit');
  });

  it('leaves remedies where the away hours go unused and the interview is open', async () => {
    const limit = await stateOf('remedies-left');
    expect(limit.state).toBe('remedies-left');
    expect(limit.left.map(r => r.action).slice(0, 2)).toEqual([
      'operator.away_work',
      'operator.delegate',
    ]);
    // Its rented machine idles: a release remedy is offered beside them.
    const r = await createSimFleetPulseServices({ scenario: 'remedies-left', seed: 11 }).remedies();
    expect(r.state === 'ready' && r.value.map(x => x.action)).toContain('release.stop_rented');
  });
});

describe('acquisition capped', () => {
  it('reports the cap and offers only the free inference remedies', async () => {
    const services = createSimFleetPulseServices({ scenario: 'capped', seed: 11 });
    const b = await services.balance();
    if (b.state !== 'ready') throw new Error('balance not ready');
    expect(b.value.inference).toEqual({ acquisition: 'capped', reason: 'policy' });
    expect(b.value.pools[0]!.state).toContain('inference');
    const r = await services.remedies();
    if (r.state !== 'ready') throw new Error('remedies not ready');
    expect(r.value.map(x => x.action)).not.toContain('inference.upgrade_plan');
    // The same fleet with acquisition open is offered the next plan.
    const sim = createFleetSim({ scenario: 'capped', seed: 11 });
    const snapshot = simBalance(sim.state());
    snapshot.inference = { acquisition: 'open', reason: null };
    expect(simRemedies(snapshot, sim.state()).map(x => x.action)).toContain(
      'inference.upgrade_plan',
    );
  });
});

describe('the away-hours remedy', () => {
  it('is offered where the operator binds and capacity idles while they are away, after the remedies that need none of their time', async () => {
    for (const scenario of ['away', 'remedies-left'] as const) {
      const services = createSimFleetPulseServices({ scenario, seed: 11 });
      const r = await services.remedies();
      if (r.state !== 'ready') throw new Error('remedies not ready');
      const actions = r.value.map(x => x.action);
      const at = actions.indexOf('operator.away_work');
      expect(at, scenario).toBeGreaterThan(-1);
      // Away-Hours.md § Ranking: after the remedies that need none of the
      // operator's time, before those that do.
      expect(actions.indexOf('operator.delegate'), scenario).toBeLessThan(at);
      for (const needs of ['backlog.unblock', 'operator.interview'])
        if (actions.includes(needs)) expect(actions.indexOf(needs), scenario).toBeGreaterThan(at);
      const away = r.value[at]!;
      // Per night, capped by the fleet's observed peak (the operator, 2026-11-25).
      expect(away.summary).toMatch(
        /^Use the hours you're away by asking the manager to plan for them \(about [\d.]+k? session-hours (of compute )?a night\)$/,
      );
      const perNight = Number(/about ([\d.]+)/.exec(away.summary)![1]);
      const shape = simFleetShape(scenario);
      // A night (at most 24 h) never holds more than the cap's sessions all night.
      expect(perNight, scenario).toBeLessThanOrEqual(shape.cap * 24);
      expect(away.runs_inline).toBe(true);
      // Accepting it opens a Manager conversation.
      const accepted = await services.acceptRemedy(away);
      expect(accepted.state === 'ready' && accepted.value.href).toBe('/c/conv-away-hours');
    }
  });
});
