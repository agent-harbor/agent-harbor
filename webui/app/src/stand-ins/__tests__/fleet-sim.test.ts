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
import { createFleetSim, createSimFleetPulseServices } from '../fleet-sim';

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
        Math.min(pool.compute, pool.inference, pool.backlog, pool.operator ?? Infinity),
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
  it('is where the limit scenario runs: the dialog reassures and asks for no answers', async () => {
    let vm!: ReturnType<typeof createFleetPulseVM>;
    const dispose = createRoot(d => {
      vm = createFleetPulseVM(createSimFleetPulseServices({ scenario: 'limit', seed: 11 }));
      vm.open();
      return d;
    });
    await vi.waitFor(() => expect(vm.practicalLimit().state).toBe('near-practical-limit'), {
      timeout: 3000,
    });
    expect(vm.practicalLimit().share!).toBeGreaterThanOrEqual(0.8);
    expect(vm.practicalLimit().activeHours).toBeGreaterThanOrEqual(25);
    dispose();
  });
});

describe('the away-hours remedy', () => {
  it('is offered first where the operator binds and capacity idles while they are away', async () => {
    for (const scenario of ['away', 'limit'] as const) {
      const services = createSimFleetPulseServices({ scenario, seed: 11 });
      const r = await services.remedies();
      if (r.state !== 'ready') throw new Error('remedies not ready');
      expect(r.value[0]?.action, scenario).toBe('operator.away_work');
      expect(r.value[0]!.summary).toMatch(
        /^Use the hours you're away by asking the manager to plan for them: \d+ session-hours (of compute )?unused last week$/,
      );
      expect(r.value[0]!.runs_inline).toBe(true);
      // Accepting it opens a Manager conversation.
      const accepted = await services.acceptRemedy(r.value[0]!);
      expect(accepted.state === 'ready' && accepted.value.href).toBe('/c/conv-away-hours');
    }
  });
});
