/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse's Views over the stand-in: the strip in each state, the
 * sidebar's top row, the dialog's overview, a factor's drill-down and the
 * unavailable panels naming their gap.
 */

import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { Show, createSignal } from 'solid-js';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { Modal } from '@agent-harbor/webui-shared/components/common/Modal';

import { createStandInWorkspaceSidebarServices } from '../../../stand-ins/sidebar';
import { WorkspaceSidebar } from '../../sidebar/WorkspaceSidebar';
import { createWorkspaceSidebarVM } from '../../sidebar/workspace-sidebar-vm';
import { FleetDialog } from '../FleetDialog';
import { FleetPulseStrip } from '../FleetPulseStrip';
import { createFleetPulseVM, type FleetPulseVM } from '../fleet-pulse-vm';
import { createSimFleetPulseServices, type SimScenario } from '../../../stand-ins/fleet-sim';
import {
  createStandInFleetPulseServices,
  type StandInScenario,
} from '../../../stand-ins/fleet-pulse';

afterEach(() => {
  cleanup();
  localStorage.clear();
});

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
  it('opens on the overview: the indicators, the bottleneck, what would help, the capacities, the waste, what changed', async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    const dialog = await screen.findByTestId('fleet-dialog');
    // The three indicators first, none in focus from the overview.
    const indicators = within(dialog).getByTestId('fleet-indicators');
    for (const id of ['sessions', 'burn', 'cpu'])
      expect(
        within(indicators).getByTestId(`fleet-indicator-${id}`).hasAttribute('data-focused'),
      ).toBe(false);
    expect(within(dialog).getByTestId('fleet-tile-chart-sessions')).toBeTruthy();
    expect(within(dialog).getByTestId('fleet-tile-chart-burn')).toBeTruthy();
    await within(dialog).findByTestId('fleet-tile-chart-cpu');
    // The verdict, then the remedies as outcomes.
    expect(within(dialog).getByTestId('fleet-headline').textContent).toBe(
      'The current bottleneck is ready work: 6 sessions can run; 14 could without it.',
    );
    const remedies = within(dialog).getAllByTestId('fleet-remedy');
    expect(remedies).toHaveLength(3);
    expect(remedies[0]!.textContent).toMatch(/^Keep the fleet busy by /);
    // The operator's summary on the first screen; the rest behind the groups, closed.
    expect(within(dialog).getByTestId('fleet-operator-summary')).toBeTruthy();
    expect(within(dialog).queryByTestId('fleet-factor-backlog')).toBeNull();
    fireEvent.click(within(dialog).getByTestId('fleet-node-capacity'));
    expect(within(dialog).getByTestId('fleet-factor-backlog').hasAttribute('data-binding')).toBe(
      true,
    );
    expect(within(dialog).getByTestId('fleet-factor-backlog').textContent).toContain('Ready work');
    expect(within(dialog).getAllByTestId('fleet-waste-line')[0]!.textContent).toContain(
      "team-pool-b's quota resets in 21h, 32 session-hours unused",
    );
    fireEvent.click(within(dialog).getByTestId('fleet-node-changes'));
    await within(dialog).findByTestId('fleet-changes');
    expect(within(dialog).getByTestId('fleet-dialog-header').textContent).toMatch(
      // One source with the CPU tile: 5 of its 6 machines are online.
      /working on 5 of 6 machines/,
    );
  });

  it('switches the CPU between over time and each machine now, reading a bar by keyboard', async () => {
    const { strip } = mount('above');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    await screen.findByTestId('fleet-tile-chart-cpu');
    fireEvent.click(screen.getByTestId('fleet-cpu-view-machines'));
    expect(screen.getByTestId('fleet-cpu-view-machines').getAttribute('aria-checked')).toBe('true');
    const bars = await screen.findByTestId('fleet-tile-cpu-machines');
    const svg = bars.querySelector('svg')!;
    expect(Number(svg.dataset['bars'])).toBe(6);
    fireEvent.keyDown(svg, { key: 'Home' });
    // The most loaded machine first: its name, load, pressure and cores.
    expect(screen.getByTestId('fleet-tile-cpu-machines-readout').textContent).toMatch(
      /^mac-01: load 172%, busy 97%, pressure \d+%, 10 cores, overloaded$/,
    );
    expect(svg.getAttribute('aria-description')).toMatch(/^mac-01: load 172%/);
    expect(localStorage.getItem('ah.ui.fleet.cpuView')).toBe('machines');
    fireEvent.click(screen.getByTestId('fleet-cpu-view-series'));
    await screen.findByTestId('fleet-tile-chart-cpu');
  });

  it('summarizes you over the last 7 days, and opens your activity on demand', async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    const summary = await screen.findByTestId('fleet-operator-summary');
    expect(summary.textContent).toContain('the last 7 days');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-summary-without-you').textContent).toMatch(
        /Resolved without you[\d.]+k?\d+% of answers/,
      ),
    );
    expect(screen.queryByTestId('fleet-operator-activity')).toBeNull();
    fireEvent.click(screen.getByTestId('fleet-node-answers'));
    await screen.findByTestId('fleet-activity-active');
    expect(screen.getByTestId('fleet-activity-span-7d').getAttribute('aria-checked')).toBe('true');
    expect(screen.getByTestId('fleet-number-policies').dataset['state']).toBe('ready');
    fireEvent.click(screen.getByTestId('fleet-activity-span-24h'));
    expect(screen.getByTestId('fleet-activity-span-24h').getAttribute('aria-checked')).toBe('true');
  });

  it('opens a tile in place of your numbers, and its nodes below their rows', async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip().querySelector<HTMLElement>('[data-cell="burn"]')!);
    // The tile is highlighted, its details closed so the verdict stays above the fold.
    expect((await screen.findByTestId('fleet-indicator-burn')).hasAttribute('data-focused')).toBe(
      true,
    );
    expect(screen.queryByTestId('fleet-area-burn')).toBeNull();
    fireEvent.click(screen.getByTestId('fleet-node-burn'));
    // The burn's details open below the indicators, above your numbers and the verdict.
    const area = await screen.findByTestId('fleet-area-burn');
    expect(screen.getByTestId('fleet-operator-summary')).toBeTruthy();
    expect(within(area).getByTestId('fleet-chart-burn')).toBeTruthy();
    await within(area).findByTestId('fleet-burn-models');
    expect(within(area).getAllByRole('row').length).toBeGreaterThan(2);
    expect(within(area).getByTestId('fleet-burn-equivalent').textContent).toMatch(/at API rates/);
    expect(within(area).getByTestId('fleet-burn-savings').textContent).toMatch(
      /^Your subscriptions saved \$[\d.]+k? vs API rates over the last 7 days\.$/,
    );
    expect(screen.getByTestId('fleet-trail').textContent).toContain('Token burn');
    // A number opens below its row, a repository below that.
    fireEvent.click(screen.getByTestId('fleet-area-close-burn'));
    fireEvent.click(await screen.findByTestId('fleet-node-commits'));
    const repo = await screen.findByTestId('fleet-node-repo:agent-harbor');
    fireEvent.click(repo);
    await screen.findByTestId('fleet-repo-agent-harbor-languages');
    expect(screen.getByTestId('fleet-dialog').dataset['path']).toBe('commits/repo:agent-harbor');
    expect(screen.getByTestId('fleet-lines-languages')).toBeTruthy();
    // Escape closes the deepest node, not the dialog.
    fireEvent.keyDown(screen.getByTestId('fleet-repo-agent-harbor-languages'), { key: 'Escape' });
    expect(screen.getByTestId('fleet-dialog').dataset['path']).toBe('commits');
    // Opening a sibling closes the other: one open node per level.
    fireEvent.click(screen.getByTestId('fleet-node-active'));
    expect(screen.queryByTestId('fleet-area-commits')).toBeNull();
    await screen.findByTestId('fleet-area-active');
    expect(screen.getByTestId('fleet-dialog')).toBeTruthy();
    fireEvent.click(screen.getByTestId('fleet-node-capacity'));
    fireEvent.click(screen.getByTestId('fleet-collapse-all'));
    expect(screen.getByTestId('fleet-dialog').dataset['path']).toBe('');
  });

  it('switches the indicators to the day', async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    fireEvent.click(await screen.findByTestId('fleet-node-cpu'));
    const day = await screen.findByTestId('fleet-indicator-range-24h');
    fireEvent.click(day);
    expect(day.getAttribute('aria-checked')).toBe('true');
    await waitFor(() =>
      expect(Number(screen.getByTestId('fleet-chart-cpu').dataset['points'])).toBeGreaterThan(200),
    );
  });

  it('drills into a factor and back', async () => {
    const { strip } = mount('above');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    fireEvent.click(await screen.findByTestId('fleet-node-capacity'));
    fireEvent.click(await screen.findByTestId('fleet-factor-compute'));
    await screen.findByTestId('fleet-chart-compute-supply');
    // The machines of the CPU read, every one of them (rent-01 included).
    expect(screen.getByTestId('fleet-cpu-multiples').querySelectorAll('li')).toHaveLength(6);
    expect(screen.getByTestId('fleet-plot-compute-loss-figure').textContent).toMatch(
      /session-hours unused$/,
    );
    fireEvent.click(screen.getByTestId('fleet-range-7d'));
    expect(screen.getByTestId('fleet-range-7d').getAttribute('aria-checked')).toBe('true');
    fireEvent.click(screen.getByTestId('fleet-area-close-factor:compute'));
    expect(screen.getByTestId('fleet-balance')).toBeTruthy();
  });

  it('names each gap on a server of today, and draws the account windows it serves', async () => {
    const { strip } = mount('today');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    const dialog = await screen.findByTestId('fleet-dialog');
    expect(within(dialog).getByTestId('fleet-balance-unavailable').textContent).toMatch(
      /^The current bottleneck is not measured: the server does not measure the four capacities yet\.$/,
    );
    // The capacities show what each reports today.
    fireEvent.click(within(dialog).getByTestId('fleet-node-capacity'));
    expect(within(dialog).getByTestId('fleet-factor-compute').textContent).toContain(
      '4 of 5 machines up',
    );
    // The factors stay clickable: their drill-downs show what exists.
    fireEvent.click(within(dialog).getByTestId('fleet-factor-inference'));
    await screen.findByTestId('fleet-account-multiples');
    const gaps = screen.getAllByTestId('fleet-unavailable').map(e => e.dataset['gap']);
    expect(gaps).toContain('balance-history');
    fireEvent.click(screen.getByTestId('fleet-area-close-factor:inference'));

    fireEvent.click(screen.getByTestId('fleet-factor-compute'));
    await waitFor(() =>
      expect(screen.getAllByTestId('fleet-unavailable').map(e => e.dataset['gap'])).toContain(
        'executor-history',
      ),
    );
    expect(screen.getByTestId('fleet-machine-multiples')).toBeTruthy();
  });

  it('handles Escape at the dialog level: the deepest node first, the dialog when nothing is open', async () => {
    const { vm, strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    await screen.findByTestId('fleet-dialog');
    // A deep link: the focus is not inside any area.
    vm.openPath(['commits', 'repo:agent-harbor']);
    await screen.findByTestId('fleet-repo-agent-harbor-languages');
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(screen.getByTestId('fleet-dialog').dataset['path']).toBe('commits');
    // The area's × closes it and gives the focus to its button; Escape then closes the dialog.
    fireEvent.click(screen.getByTestId('fleet-area-close-commits'));
    expect(screen.getByTestId('fleet-dialog').dataset['path']).toBe('');
    await waitFor(() =>
      expect(document.activeElement).toBe(screen.getByTestId('fleet-node-commits')),
    );
    fireEvent.keyDown(document.body, { key: 'Escape' });
    expect(screen.queryByTestId('fleet-dialog')).toBeNull();
  });

  it('leaves Escape to a modal opened on top of the dialog, the focus on the body too', async () => {
    const [above, setAbove] = createSignal(false);
    let vm!: FleetPulseVM;
    render(() => {
      vm = createFleetPulseVM(createStandInFleetPulseServices({ scenario: 'onTarget' }));
      return (
        <div>
          <FleetPulseStrip vm={vm} />
          <Show when={vm.isOpen()}>
            <FleetDialog vm={vm} />
          </Show>
          <Show when={above()}>
            <Modal title="Above" onClose={() => setAbove(false)} testId="modal-above">
              <button type="button">Inside</button>
            </Modal>
          </Show>
        </div>
      );
    });
    const strip = () => screen.getByTestId('fleet-pulse-strip');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    await screen.findByTestId('fleet-dialog');
    fireEvent.click(screen.getByTestId('fleet-node-capacity'));
    setAbove(true);
    await screen.findByTestId('modal-above');
    // The focus left on the body (WebKit after a click on plain text).
    fireEvent.keyDown(document.body, { key: 'Escape' });
    // The key was the modal's: it closed, and the fleet dialog's open node stays open.
    await waitFor(() => expect(screen.queryByTestId('modal-above')).toBeNull());
    expect(screen.getByTestId('fleet-node-capacity').getAttribute('aria-expanded')).toBe('true');
    // The fleet dialog on top again: Escape closes its deepest node.
    fireEvent.keyDown(document.body, { key: 'Escape' });
    await waitFor(() =>
      expect(screen.getByTestId('fleet-node-capacity').getAttribute('aria-expanded')).toBe('false'),
    );
  });

  it('shows open nodes as open, and the root rows as one surface with a live summary', async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    await screen.findByTestId('fleet-dialog');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-root-summary-capacity').textContent).toMatch(
        // What is going to waste, never the verdict again.
        /^team-pool-b's quota resets in 21h, 32 session-hours unused$/,
      ),
    );
    expect(screen.getByTestId('fleet-root-summary-changes').textContent).not.toBe('');
    // Every node shows a chevron that turns when it opens.
    const commits = screen.getByTestId('fleet-node-commits');
    expect(commits.querySelector('[data-chevron]')?.getAttribute('data-chevron')).toBe('closed');
    fireEvent.click(screen.getByTestId('fleet-node-capacity'));
    const row = screen.getByTestId('fleet-node-capacity');
    expect(row.getAttribute('aria-expanded')).toBe('true');
    expect(row.querySelector('[data-chevron]')?.getAttribute('data-chevron')).toBe('open');
    // The row is the area's header: no second title, no second ×.
    expect(screen.queryByTestId('fleet-area-close-capacity')).toBeNull();
    fireEvent.click(screen.getByTestId('fleet-factor-compute'));
    const factor = screen.getByTestId('fleet-factor-compute');
    expect(factor.getAttribute('aria-expanded')).toBe('true');
    expect(factor.className).toContain('bg-surface-hover');
    // A remedy goes somewhere: an arrow, not a node's chevron.
    expect(screen.getAllByTestId('fleet-remedy')[0]!.querySelector('[data-chevron]')).toBeNull();
  });

  it('opens with the clicked tile in focus: its indicator in detail', async () => {
    const { strip } = mount('onTarget');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    const tile = (cell: string) => strip().querySelector<HTMLElement>(`[data-cell="${cell}"]`)!;
    expect(tile('sessions').tagName).toBe('BUTTON');
    expect(tile('sessions').getAttribute('aria-label')).toMatch(/Show the sessions in detail$/);
    fireEvent.click(tile('cpu'));
    const cpu = await screen.findByTestId('fleet-indicator-cpu');
    expect(cpu.hasAttribute('data-focused')).toBe(true);
    expect(cpu.dataset['state']).toBe('came-from');
    expect(screen.getByTestId('fleet-indicator-sessions').hasAttribute('data-focused')).toBe(false);
    // Its Details takes the focus, so Enter opens it.
    await waitFor(() => expect(document.activeElement).toBe(screen.getByTestId('fleet-node-cpu')));
    // A capacity row still opens its drill-down; "came from" clears when another node opens.
    fireEvent.click(screen.getByTestId('fleet-node-capacity'));
    expect(cpu.hasAttribute('data-focused')).toBe(false);
    fireEvent.click(screen.getByTestId('fleet-factor-compute'));
    await screen.findByTestId('fleet-chart-compute-supply');
    fireEvent.click(screen.getByTestId('fleet-area-close-factor:compute'));
    expect(screen.getByTestId('fleet-balance')).toBeTruthy();
  });

  it('runs a remedy: its page, the dialog closed', async () => {
    const { strip, navigate } = mount('below');
    await waitFor(() => expect(strip().dataset['state']).toBe('live'));
    fireEvent.click(strip());
    const [first] = await screen.findAllByTestId('fleet-remedy');
    fireEvent.click(first!);
    await waitFor(() => expect(navigate).toHaveBeenCalledWith('/portal/account-limits'));
    expect(screen.queryByTestId('fleet-dialog')).toBeNull();
  });
});

describe('the bottleneck', () => {
  it('names your answers, with the remedies that make Agent Harbor more autonomous', async () => {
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
    await waitFor(() =>
      expect(screen.getByTestId('fleet-headline').textContent).toBe(
        'The current bottleneck is your answers: 4 sessions can run; 12 could without it.',
      ),
    );
    fireEvent.click(screen.getByTestId('fleet-node-capacity'));
    expect(screen.getByTestId('fleet-factor-operator').hasAttribute('data-binding')).toBe(true);
    expect(screen.getAllByTestId('fleet-remedy')[1]!.textContent).toMatch(
      /^Make Agent Harbor more autonomous by /,
    );
    expect(screen.getByTestId('fleet-factor-operator').getAttribute('aria-label')).toMatch(
      /^You: 4 sessions, the bottleneck\./,
    );
    // A row opens the operator's drill-down.
    fireEvent.click(screen.getByTestId('fleet-factor-operator'));
    await screen.findByTestId('fleet-plot-operator-latency');
    expect(screen.getByTestId('fleet-operator-answered').textContent).toContain('Fleet manager');
  });

  it('says nothing can run when no capacity allows a session', async () => {
    render(() => {
      const vm = createFleetPulseVM(
        createStandInFleetPulseServices({ scenario: 'onTarget', balance: 'zero' }),
      );
      vm.open();
      return <FleetDialog vm={vm} />;
    });
    await waitFor(() =>
      expect(screen.getByTestId('fleet-headline').textContent).toBe(
        'The current bottleneck is ready work: nothing can run.',
      ),
    );
  });
});

describe('the end state', () => {
  function mountSim(scenario: SimScenario, idleRented?: boolean) {
    render(() => {
      const vm = createFleetPulseVM(
        createSimFleetPulseServices({
          scenario,
          seed: 11,
          ...(idleRented ? { idleRented } : {}),
        }),
      );
      vm.open();
      return <FleetDialog vm={vm} />;
    });
  }

  it('lists what is left before the practical limit, the away hours first, asking for no answers', async () => {
    mountSim('remedies-left');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-balance').getAttribute('data-state')).toBe('remedies-left'),
    );
    expect(screen.getByTestId('fleet-headline').textContent).toMatch(
      /^The current bottleneck is your answers: /,
    );
    expect(screen.getByTestId('fleet-remedies-left').textContent).toBe(
      "What's left before the practical limit",
    );
    const rows = screen.getAllByTestId('fleet-remedy');
    expect(rows[0]!.textContent).toMatch(/^Use the hours you're away by asking the manager/);
    expect(rows[0]!.className).toContain('bg-brand-primary/15');
    expect(rows.some(r => /by answering/.test(r.textContent ?? ''))).toBe(false);
    // The release remedy is never what's left: it has its own "Going to waste" line.
    const left = screen.getByTestId('fleet-remedies').querySelectorAll('[data-kind="release"]');
    expect(left).toHaveLength(0);
    expect(
      screen.getByTestId('fleet-remedies-waste').querySelector('[data-kind="release"]'),
    ).toBeTruthy();
  });

  it('reassures near the practical limit, with nothing to do', async () => {
    mountSim('limit');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-balance').getAttribute('data-state')).toBe(
        'near-practical-limit',
      ),
    );
    expect(screen.getByTestId('fleet-headline').textContent).toMatch(
      /^The fleet is running close to what's practically possible: /,
    );
    expect(screen.getByTestId('fleet-headline-bottleneck').textContent).toMatch(
      /That is expected at this level of autonomy\.$/,
    );
    expect(screen.getByTestId('fleet-remedies-none').textContent).toBe(
      'Nothing to do: this is a healthy load.',
    );
    expect(screen.queryAllByTestId('fleet-remedy')).toHaveLength(0);
    expect(screen.getByTestId('fleet-remedies-none-check')).toBeTruthy();
  });

  it('keeps the release remedy on its own "Going to waste" line near the practical limit', async () => {
    mountSim('limit', true);
    await waitFor(() =>
      expect(screen.getByTestId('fleet-balance').getAttribute('data-state')).toBe(
        'near-practical-limit',
      ),
    );
    expect(screen.getByTestId('fleet-remedies-none').textContent).toBe(
      'Nothing to do: this is a healthy load.',
    );
    const waste = await screen.findByTestId('fleet-remedies-waste');
    expect(waste.textContent).toMatch(/^Going to waste/);
    expect(waste.textContent).toMatch(/Stop paying for idle capacity by stopping rent-01/);
  });

  it('agrees with the verdict in the root rows, without repeating it', async () => {
    mountSim('capped');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-root-summary-changes').textContent).toMatch(
        /^Bottleneck: inference /,
      ),
    );
    expect(screen.getByTestId('fleet-root-summary-capacity').textContent).not.toMatch(
      /bind|bottleneck/i,
    );
  });

  it('lists what the away hours left unused as going to waste, under the away remedy', async () => {
    // Away-Hours.md § Going to waste: the resources whose unused share raised the
    // remedy are what was wasted, in their own terms, per night.
    mountSim('capped');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-root-summary-capacity').textContent).toMatch(
        /Machine capacity unused while you're away, about \d+ session-hours a night · Inference quota unused while you're away, about \d+ session-hours a night$/,
      ),
    );
    expect(screen.getByTestId('fleet-root-summary-capacity').textContent).not.toMatch(
      /Nothing is going to waste/,
    );
    fireEvent.click(screen.getByTestId('fleet-node-capacity'));
    const lines = (await screen.findAllByTestId('fleet-waste-line')).map(l => l.textContent ?? '');
    expect(lines.at(-2)).toMatch(/^⚠Machine capacity unused while you're away, about /);
    expect(lines.at(-1)).toMatch(/^⚠Inference quota unused while you're away, about /);
  });

  it("names a capped inference as the workspace's limit and offers no subscription", async () => {
    mountSim('capped');
    await waitFor(() =>
      expect(screen.getByTestId('fleet-headline').textContent).toMatch(
        /^The current bottleneck is inference: .* could without it\. Inference is at the workspace's limit\.$/,
      ),
    );
    const rows = screen.getAllByTestId('fleet-remedy').map(r => r.textContent ?? '');
    expect(rows.some(r => /upgrading|subscription/.test(r))).toBe(false);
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
