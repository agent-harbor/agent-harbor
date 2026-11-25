/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse's Views over the stand-in: the strip in each state, the
 * sidebar's top row, the dialog's overview, a factor's drill-down and the
 * unavailable panels naming their gap.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { Show } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { WorkspaceSidebar } from '../../sidebar/WorkspaceSidebar';
import { createWorkspaceSidebarVM } from '../../sidebar/workspace-sidebar-vm';
import { FleetDialog } from '../FleetDialog';
import { FleetPulseStrip } from '../FleetPulseStrip';
import { createFleetPulseVM, type FleetPulseVM } from '../fleet-pulse-vm';
import {
  createStandInFleetPulseServices,
  type StandInScenario,
} from '../../../stand-ins/fleet-pulse';

afterEach(() => cleanup());

function mount(scenario: StandInScenario, navigate = vi.fn()) {
  let vm!: FleetPulseVM;
  render(() => {
    vm = createFleetPulseVM(createStandInFleetPulseServices({ scenario, navigate }));
    return (
      <div>
        <FleetPulseStrip vm={vm} />
        <Show when={vm.isOpen()}>
          <FleetDialog vm={vm} />
        </Show>
      </div>
    );
  });
  return { vm, navigate, strip: () => screen.getByTestId('fleet-pulse-strip') };
}

describe('the strip', () => {
  it('shows working and waiting sessions, the burn against its target, and the CPU over time', async () => {
    const { strip } = mount('above');
    await waitFor(() => expect(strip().getAttribute('aria-label')).toContain('4 overloaded'));
    const sessions = strip().querySelector('[data-cell="sessions"]')!;
    // The working count and the answer time; the waiting count is the inbox bell's.
    expect(sessions.textContent).toMatch(/^\d+4m/);
    expect(screen.queryByTestId('fleet-pulse-waiting')).toBeNull();
    expect(screen.getByTestId('fleet-pulse-waiting-line')).toBeTruthy();
    expect(screen.getByTestId('fleet-pulse-response').dataset['kind']).toBe('median');
    expect(strip().querySelector('[data-cell="burn"]')?.getAttribute('data-position')).toBe(
      'above',
    );
    expect(screen.getByTestId('fleet-pulse-burn-glyph').textContent).toBe('▲');
    // The target is a solid line, not dashed.
    const target = screen.getByTestId('fleet-pulse-burn-spark-reference');
    expect(target.getAttribute('stroke-dasharray')).toBeNull();
    // No balance cell; the CPU tile: the average load, every executor online
    // (a green count), the last hour's three loads.
    expect(strip().querySelector('[data-cell="balance"]')).toBeNull();
    expect(screen.getByTestId('fleet-pulse-cpu-mean').textContent).toMatch(/^\d+%$/);
    const executors = screen.getByTestId('fleet-pulse-executors');
    expect(executors.textContent).toBe('6');
    expect(executors.dataset['status']).toBe('all-online');
    const chart = screen.getByTestId('fleet-pulse-cpu-chart');
    expect(Number(chart.dataset['points'])).toBeGreaterThan(30);
    expect(chart.dataset['spread']).toBe('lines');
    expect(screen.getByTestId('fleet-pulse-cpu-chart-ideal')).toBeTruthy();
    const label = strip().getAttribute('aria-label')!;
    expect(label).toMatch(
      /^Fleet: \d+ working sessions; \d+ waiting for your input; you answer in 4m \(median of 37 in 24 h\); burning /,
    );
    expect(label).toContain('above target');
    expect(label).toMatch(
      /fleet CPU load \d+% on average, highest \d+%, lowest \d+%, against the ideal 75%, 4 overloaded\. Open the fleet overview$/,
    );
  });

  it('shows the longest wait until the server records answers', async () => {
    let vm!: FleetPulseVM;
    render(() => {
      vm = createFleetPulseVM(
        createStandInFleetPulseServices({ scenario: 'onTarget', noResponseTimes: true }),
      );
      return <FleetPulseStrip vm={vm} />;
    });
    await waitFor(() =>
      expect(screen.getByTestId('fleet-pulse-response').dataset['kind']).toBe('oldest'),
    );
    expect(screen.getByTestId('fleet-pulse-response').textContent).toBe('12m');
  });

  it('shows skeletons while loading and a designed state without a stream', async () => {
    mount('loading');
    expect(screen.getByTestId('fleet-pulse-strip').dataset['state']).toBe('loading');
    cleanup();
    mount('unavailable');
    await waitFor(() =>
      // The full wording, and the short one a narrow row shows instead.
      expect(screen.getByTestId('fleet-pulse-unavailable').textContent).toBe(
        'Fleet activity unavailableUnavailable',
      ),
    );
  });

  it('says the CPU is not reported on a server of today', async () => {
    const { strip } = mount('today');
    await waitFor(() =>
      expect(strip().getAttribute('aria-label')).toContain('fleet CPU not reported'),
    );
    // The executor summary is served today: the offline count stays, the loads are "–".
    expect(screen.getByTestId('fleet-pulse-cpu-none').textContent).toBe('CPU –');
    const executors = screen.getByTestId('fleet-pulse-executors');
    expect(executors.textContent).toBe('1');
    expect(executors.dataset['status']).toBe('offline');
    expect(executors.getAttribute('title')).toBe('4 of 5 executors online, 1 offline');
    expect(screen.getByTestId('fleet-pulse-cpu-chart').dataset['points']).toBe('0');
  });
});

describe('offline executors', () => {
  it('show as a red count beside the average load', async () => {
    render(() => (
      <FleetPulseStrip
        vm={createFleetPulseVM(
          createStandInFleetPulseServices({ scenario: 'onTarget', cpu: 'many' }),
        )}
      />
    ));
    await waitFor(() =>
      expect(screen.getByTestId('fleet-pulse-executors').dataset['status']).toBe('offline'),
    );
    const executors = screen.getByTestId('fleet-pulse-executors');
    expect(executors.textContent).toBe(
      String(500 - Number(executors.getAttribute('title')!.match(/^(\d+) of/)![1])),
    );
    expect(executors.querySelector('.text-status-error-text')).toBeTruthy();
  });

  it('draw an all-offline fleet without a line', async () => {
    render(() => (
      <FleetPulseStrip
        vm={createFleetPulseVM(
          createStandInFleetPulseServices({ scenario: 'onTarget', cpu: 'allOffline' }),
        )}
      />
    ));
    await waitFor(() => expect(screen.getByTestId('fleet-pulse-executors').textContent).toBe('6'));
    expect(screen.getByTestId('fleet-pulse-executors').dataset['status']).toBe('offline');
    expect(screen.getByTestId('fleet-pulse-cpu-none')).toBeTruthy();
    expect(screen.getByTestId('fleet-pulse-cpu-chart-mean').getAttribute('d')).toBe('');
  });
});

describe('the dialog', () => {
  it('opens on the overview: vital signs, balance, remedies, fleet rows', async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    const dialog = await screen.findByTestId('fleet-dialog');
    expect(within(dialog).getByTestId('fleet-headline').textContent).toBe(
      'Limited by backlog: 6 of 14 sessions',
    );
    expect(within(dialog).getByTestId('fleet-factor-backlog').hasAttribute('data-binding')).toBe(
      true,
    );
    expect(within(dialog).getAllByTestId('fleet-remedy')).toHaveLength(3);
    expect(within(dialog).getByTestId('fleet-perishable').textContent).toContain(
      '32 session-hours of quota reset unused in 21 h',
    );
    await waitFor(() =>
      expect(within(dialog).getByTestId('fleet-row-accounts').textContent).toContain('4 usable'),
    );
    expect(within(dialog).getByTestId('fleet-dialog-header').textContent).toMatch(
      /active on 5 machines/,
    );
  });

  it('drills into a factor and back', async () => {
    const { strip } = mount('above');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    fireEvent.click(await screen.findByTestId('fleet-factor-compute'));
    await screen.findByTestId('fleet-chart-compute-supply');
    expect(screen.getByTestId('fleet-cpu-multiples').querySelectorAll('li')).toHaveLength(5);
    expect(screen.getByTestId('fleet-plot-compute-loss-figure').textContent).toMatch(
      /session-hours lost$/,
    );
    fireEvent.click(screen.getByTestId('fleet-range-7d'));
    expect(screen.getByTestId('fleet-range-7d').getAttribute('aria-checked')).toBe('true');
    fireEvent.click(screen.getByTestId('fleet-back'));
    expect(screen.getByTestId('fleet-balance')).toBeTruthy();
  });

  it('names each gap on a server of today, and draws the account windows it serves', async () => {
    const { strip } = mount('today');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    const dialog = await screen.findByTestId('fleet-dialog');
    expect(within(dialog).getByTestId('fleet-balance-unavailable').textContent).toContain(
      'GET /api/v1/fleet/balance',
    );
    // The factors stay clickable: their drill-downs show what exists.
    fireEvent.click(within(dialog).getByTestId('fleet-factor-inference'));
    await screen.findByTestId('fleet-account-multiples');
    const gaps = screen.getAllByTestId('fleet-unavailable').map(e => e.dataset['gap']);
    expect(gaps).toContain('balance-history');
    fireEvent.click(screen.getByTestId('fleet-back'));
    fireEvent.click(screen.getByTestId('fleet-factor-compute'));
    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-unavailable').map(e => e.dataset['gap'])).toContain(
        'executor-history',
      ),
    );
    expect(screen.getByTestId('fleet-machine-multiples')).toBeTruthy();
  });

  it("opens on a tile's factor: sessions on the operator, tok/s on inference, cpu on compute", async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    const tile = (cell: string) => strip().querySelector<HTMLElement>(`[data-cell="${cell}"]`)!;
    expect(tile('sessions').tagName).toBe('BUTTON');
    expect(tile('sessions').getAttribute('aria-label')).toMatch(/Show the operator details$/);
    fireEvent.click(tile('cpu'));
    await screen.findByTestId('fleet-chart-compute-supply');
    fireEvent.click(screen.getByTestId('fleet-back'));
    expect(screen.getByTestId('fleet-balance')).toBeTruthy();
  });

  it('runs a remedy: its page, the dialog closed', async () => {
    const { strip, navigate } = mount('below');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    const [first] = await screen.findAllByTestId('fleet-remedy');
    fireEvent.click(first!);
    expect(navigate).toHaveBeenCalledWith('/portal/account-limits');
    expect(screen.queryByTestId('fleet-dialog')).toBeNull();
  });
});

describe('the balance square', () => {
  it('replaces the bars: the square and four factor rows, the operator among them', async () => {
    render(() => {
      const vm = createFleetPulseVM(
        createStandInFleetPulseServices({ scenario: 'onTarget', balance: 'operatorBound' }),
      );
      vm.open();
      return (
        <Show when={vm.isOpen()}>
          <FleetDialog vm={vm} />
        </Show>
      );
    });
    const square = await screen.findByTestId('fleet-balance-square');
    await waitFor(() => expect(square.dataset['state']).toBe('operator'));
    expect(square.querySelectorAll('[data-corner]')).toHaveLength(4);
    expect(square.querySelector('[data-corner="operator"]')?.hasAttribute('data-binding')).toBe(
      true,
    );
    expect(screen.getByTestId('fleet-headline').textContent).toBe(
      'Limited by operator: 4 of 12 sessions',
    );
    expect(screen.getByTestId('fleet-factor-operator').textContent).toContain('limiting');
    // A corner is a control: it opens the operator's drill-down.
    fireEvent.click(square.querySelector('[data-corner="operator"]')!);
    await screen.findByTestId('fleet-plot-operator-latency');
    expect(screen.getByTestId('fleet-chart-operator-latency')).toBeTruthy();
    expect(screen.getByTestId('fleet-operator-answered').textContent).toContain('Fleet manager');
    expect(screen.getAllByTestId('fleet-unavailable').map(e => e.dataset['gap'])).toContain(
      'attention',
    );
  });

  it('says nothing can run when T = 0, and draws the outline alone without a balance', async () => {
    render(() => {
      const vm = createFleetPulseVM(
        createStandInFleetPulseServices({ scenario: 'onTarget', balance: 'zero' }),
      );
      vm.open();
      return <FleetDialog vm={vm} />;
    });
    await waitFor(() =>
      expect(screen.getByTestId('fleet-headline').textContent).toBe(
        'Nothing can run: limited by backlog',
      ),
    );
    cleanup();
    render(() => {
      const vm = createFleetPulseVM(createStandInFleetPulseServices({ scenario: 'today' }));
      vm.open();
      return <FleetDialog vm={vm} />;
    });
    await waitFor(() =>
      expect(screen.getByTestId('fleet-balance-square').dataset['state']).toBe('unavailable'),
    );
    expect(screen.getByTestId('fleet-factor-operator')).toBeTruthy();
  });
});

describe('the sidebar top row', () => {
  it('is the strip and + New, whose name is New Conversation', async () => {
    const navigate = vi.fn();
    render(() => (
      <WorkspaceSidebar
        vm={createWorkspaceSidebarVM(createStandInWorkspaceSidebarServices({ navigate }), {
          selection: () => null,
        })}
      />
    ));
    const row = screen.getByTestId('sidebar-top-row');
    expect(within(row).getByTestId('fleet-pulse-strip')).toBeTruthy();
    const button = within(row).getByRole('button', { name: 'New Conversation' });
    expect(button.textContent?.trim()).toBe('New');
    fireEvent.click(button);
    expect(navigate).toHaveBeenCalledWith('/');
  });

  it('holds + New alone, full width, without fleet services', () => {
    render(() => (
      <WorkspaceSidebar
        vm={createWorkspaceSidebarVM(createStandInWorkspaceSidebarServices({ fleet: false }), {
          selection: () => null,
        })}
      />
    ));
    expect(screen.queryByTestId('fleet-pulse-strip')).toBeNull();
    expect(screen.getByTestId('sidebar-new-conversation').className).toContain('flex-1');
  });
});
