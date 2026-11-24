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
  it('shows the active sessions and the burn over their sparklines', async () => {
    const { strip } = mount('above');
    await waitFor(() => expect(strip().getAttribute('aria-label')).toContain('Limited by compute'));
    expect(strip().querySelector('[data-cell="sessions"]')?.textContent).toMatch(/^\d+active/);
    expect(strip().querySelector('[data-cell="burn"]')?.getAttribute('data-position')).toBe(
      'above',
    );
    expect(screen.getByTestId('fleet-pulse-burn-glyph').textContent).toBe('▲');
    expect(screen.getByTestId('fleet-pulse-burn-spark').getAttribute('role')).toBe('img');
    expect(screen.getByTestId('fleet-pulse-burn-spark-reference')).toBeTruthy();
    expect(strip().getAttribute('aria-label')).toMatch(
      /^Fleet: \d+ active sessions; burning .* above target: \d+% of 3\.9k; Limited by compute: 9 of 19 sessions\. Open the fleet overview$/,
    );
    expect(strip().querySelector('[data-cell="balance"]')?.textContent).toContain('Compute');
  });

  it('shows skeletons while loading and a designed state without a stream', async () => {
    mount('loading');
    expect(screen.getByTestId('fleet-pulse-strip').dataset['state']).toBe('loading');
    cleanup();
    mount('unavailable');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-pulse-unavailable').textContent).toBe(
        'Fleet activity unavailable',
      ),
    );
  });

  it('says the balance is not reported on a server of today', async () => {
    const { strip } = mount('today');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    await waitFor(() =>
      expect(strip().getAttribute('aria-label')).toContain('balance not reported'),
    );
    expect(strip().querySelector('[data-cell="balance"]')?.textContent).toBe('Balance –');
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
    expect(navigate).toHaveBeenCalledWith('/home');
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
