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
