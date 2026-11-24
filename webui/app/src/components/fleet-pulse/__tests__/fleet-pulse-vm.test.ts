/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse's ViewModel (specs/Fleet-Balance/Fleet-Summary.md § WebUI
 * presentation) over the stand-in services: the strip's series and burn view,
 * each scenario's balance, the gaps, and the dialog's reads.
 */

import { createRoot } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Feed, BalanceSnapshot } from '@agent-harbor/webui-shared/lib/fleet-summary/model';

import type { ActivitySink, FleetPulseServices } from '../fleet-pulse-services';
import { createFleetPulseVM, type FleetPulseVM } from '../fleet-pulse-vm';
import {
  STAND_IN_NOW,
  createStandInFleetPulseServices,
  type StandInScenario,
} from '../../../stand-ins/fleet-pulse';

let dispose: (() => void) | undefined;
afterEach(() => dispose?.());

const settle = () => new Promise(resolve => setTimeout(resolve, 0));

function vmFor(services: FleetPulseServices): FleetPulseVM {
  return createRoot(d => {
    dispose = d;
    return createFleetPulseVM(services);
  });
}

async function scenario(name: StandInScenario) {
  const vm = vmFor(createStandInFleetPulseServices({ scenario: name }));
  await settle();
  return vm;
}

describe('the strip', () => {
  it('draws the last hour of active sessions and burn, the first frame now', async () => {
    const vm = await scenario('onTarget');
    expect(vm.activityState()).toBe('live');
    expect(vm.sessionsSeries().length).toBeGreaterThan(200);
    expect(vm.span()).toEqual({ from: STAND_IN_NOW - 3_600_000, to: STAND_IN_NOW });
    expect(vm.burn()?.position).toBe('on');
    expect(vm.burn()?.detail).toMatch(/^on target: \d+% of 3\.9k$/);
  });

  it('grades a fleet over its target and under it', async () => {
    expect((await scenario('above')).burn()?.position).toBe('above');
    dispose?.();
    expect((await scenario('below')).burn()?.position).toBe('below');
  });

  it('names the binding resource from the balance', async () => {
    const vm = await scenario('above');
    expect(vm.balanceWord()).toBe('Compute');
    expect(vm.headline()).toBe('Limited by compute: 9 of 19 sessions');
    expect(vm.stripLabel()).toContain('Limited by compute');
  });

  it('says a gap is a gap: today a server serves the activity, not the balance', async () => {
    const vm = await scenario('today');
    expect(vm.activityState()).toBe('live');
    expect(vm.balance()).toEqual({ state: 'unavailable', gap: 'balance' });
    expect(vm.headline()).toBeNull();
    // No activity history: the series is the one frame recorded since the page opened.
    expect(vm.sessionsSeries()).toHaveLength(1);
    expect(vm.coveredFrom()).toBe(STAND_IN_NOW);
    expect(vm.stripLabel()).toContain('balance not reported');
  });

  it('reports a server without the activity stream', async () => {
    const vm = await scenario('unavailable');
    expect(vm.activityState()).toBe('unavailable');
    expect(vm.latest()).toBeNull();
    expect(vm.header()).toBe('Fleet activity unavailable');
  });

  it('stays loading until something answers', async () => {
    const vm = await scenario('loading');
    expect(vm.activityState()).toBe('connecting');
    expect(vm.balance().state).toBe('loading');
  });

  it('records frames as they arrive and keeps them when the stream drops', async () => {
    let sink!: ActivitySink;
    let now = STAND_IN_NOW;
    const base = createStandInFleetPulseServices({ scenario: 'today', now: () => now });
    const vm = vmFor({
      ...base,
      subscribeActivity: s => {
        sink = s;
        return () => {};
      },
    });
    sink.frame({ activeAgents: 2, tokensPerSec: 100, targetTokensPerSec: 0 });
    now += 15_000;
    sink.frame({ activeAgents: 3, tokensPerSec: 150, targetTokensPerSec: 0 });
    expect(vm.sessionsSeries().map(p => p.v)).toEqual([2, 3]);
    expect(vm.burn()?.detail).toBe('no target set');
    sink.disconnected('dropped');
    expect(vm.activityState()).toBe('disconnected');
    expect(vm.sessionsSeries()).toHaveLength(2);
  });

  it('keeps the last good balance when a re-read fails', async () => {
    const good = createStandInFleetPulseServices({ scenario: 'onTarget' });
    let fail = false;
    const vm = vmFor({
      ...good,
      balance: () =>
        fail
          ? Promise.resolve<Feed<BalanceSnapshot>>({ state: 'error', message: 'boom' })
          : good.balance(),
    });
    await settle();
    expect(vm.balance().state).toBe('ready');
    fail = true;
    await vm.refresh();
    expect(vm.balance().state).toBe('ready');
  });
});

describe('the dialog', () => {
  it('opens on the overview and reads the accounts and the drill-down', async () => {
    const vm = await scenario('onTarget');
    expect(vm.accounts().state).toBe('loading');
    vm.open();
    await settle();
    expect(vm.isOpen()).toBe(true);
    expect(vm.view()).toBe('overview');
    expect(vm.accounts().state).toBe('ready');
    expect(vm.history().state).toBe('ready');
    vm.select('compute');
    expect(vm.view()).toBe('compute');
  });

  it('re-reads the drill-down for a new range', async () => {
    const base = createStandInFleetPulseServices({ scenario: 'onTarget' });
    const balanceHistory = vi.fn(base.balanceHistory);
    const vm = vmFor({ ...base, balanceHistory });
    vm.open('inference');
    await settle();
    expect(balanceHistory).toHaveBeenLastCalledWith('24h');
    vm.setRange('7d');
    await settle();
    expect(balanceHistory).toHaveBeenLastCalledWith('7d');
    expect(vm.rangeSpan()).toEqual({ from: STAND_IN_NOW - 7 * 86_400_000, to: STAND_IN_NOW });
    const h = vm.history();
    expect(h.state === 'ready' && h.value.step_seconds).toBe(3600);
  });

  it('reports every drill-down gap of a server of today, and the accounts it does serve', async () => {
    const vm = await scenario('today');
    vm.open('compute');
    await settle();
    expect(vm.history()).toEqual({ state: 'unavailable', gap: 'balance-history' });
    expect(vm.executorHistory()).toEqual({ state: 'unavailable', gap: 'executor-history' });
    expect(vm.remedies()).toEqual({ state: 'unavailable', gap: 'remedies' });
    expect(vm.accountHistory().state).toBe('ready');
  });

  it('runs a remedy by closing and navigating to its page', async () => {
    const navigate = vi.fn();
    const vm = vmFor(createStandInFleetPulseServices({ scenario: 'below', navigate }));
    await settle();
    vm.open();
    const r = vm.remedies();
    expect(r.state).toBe('ready');
    if (r.state === 'ready') vm.runRemedy(r.value[0]!);
    expect(navigate).toHaveBeenCalledWith('/portal/account-limits');
    expect(vm.isOpen()).toBe(false);
  });
});
