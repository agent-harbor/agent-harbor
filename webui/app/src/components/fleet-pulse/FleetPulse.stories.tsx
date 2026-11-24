/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse (specs/Fleet-Balance/Fleet-Summary.md § WebUI
 * presentation): the production sidebar with its top row (the strip and
 * + New) and the production fleet dialog, driven by the production ViewModel
 * over the stand-in services (`stand-ins/fleet-pulse.ts`, WTA-AREQ10). A story is a
 * scenario, a sidebar width, or the dialog open on a view.
 *
 * Scenarios: on target and limited by backlog (the approved popup's example);
 * above the target and limited by compute; below the target and limited by
 * inference; "today" (what a server serves now: the activity stream and the
 * account limits, every other read a gap); no activity stream; loading. The
 * numbers are synthetic and appear only here: the live services never invent
 * one.
 */

import { For, onMount } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { StorybookProviders } from '../../stories/MockProviders';
import { createStandInWorkspaceSidebarServices } from '../../stand-ins/sidebar';
import { WorkspaceSidebar } from '../sidebar/WorkspaceSidebar';
import { createWorkspaceSidebarVM } from '../sidebar/workspace-sidebar-vm';
import type { DialogView } from './fleet-pulse-vm';
import { createFleetPulseVM } from './fleet-pulse-vm';
import { FleetPulseStrip, NewConversationButton } from './FleetPulseStrip';
import { stripOverflows } from './strip-fit';
import { BalanceSquare } from '@agent-harbor/webui-shared/components/charts/BalanceSquare';
import { balanceHeadline } from '@agent-harbor/webui-shared/lib/fleet-summary/model';
import { standInBalance, standInExecutorCpu } from '../../stand-ins/fleet-pulse';
import { createSimFleetPulseServices, type SimScenario } from '../../stand-ins/fleet-sim';
import { CpuProfile } from '@agent-harbor/webui-shared/components/charts/CpuProfile';
import {
  createStandInFleetPulseServices,
  type StandInBalanceShape,
  type StandInCpu,
  type StandInFleetOptions,
  type StandInScenario,
} from '../../stand-ins/fleet-pulse';

const meta = {
  title: 'Components/FleetPulse',
  component: FleetPulseStrip,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof FleetPulseStrip>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The sidebar at `width` px over the fleet stand-in's `scenario`, its dialog open on `open`. */
function sidebar(
  scenario: StandInScenario,
  options: {
    width?: number;
    open?: DialogView;
    live?: boolean;
    cpu?: StandInCpu;
    noResponseTimes?: boolean;
    balance?: StandInBalanceShape;
  } = {},
) {
  const vm = createWorkspaceSidebarVM(
    createStandInWorkspaceSidebarServices({
      fleet: {
        scenario,
        ...(options.live ? { live: true, now: () => Date.now() } : {}),
        ...(options.cpu ? { cpu: options.cpu } : {}),
        ...(options.noResponseTimes ? { noResponseTimes: true } : {}),
        ...(options.balance ? { balance: options.balance } : {}),
      },
    }),
    { selection: () => ({ kind: 'conversation', id: 'conv-areq-ledger' }) },
  );
  if (options.open) onMount(() => vm.fleet?.open(options.open));
  return (
    <StorybookProviders>
      <div
        class="flex h-screen flex-col border-r border-bdr-subtle bg-surface-section"
        style={{ width: `${options.width ?? 288}px` }}
      >
        <WorkspaceSidebar vm={vm} />
      </div>
    </StorybookProviders>
  );
}

// ---- The sidebar's top row, in every state --------------------------------

/** Burning near the target (87 %), limited by backlog: the normal glance. */
export const SidebarOnTarget: Story = { render: () => sidebar('onTarget') };

/** Burning over the target (▲, blue), limited by compute. */
export const SidebarAboveTarget: Story = { render: () => sidebar('above') };

/** Burning under the target (▼, amber), limited by inference. */
export const SidebarBelowTarget: Story = { render: () => sidebar('below') };

/** Nothing has answered yet: skeleton cells (no motion under reduced motion). */
export const SidebarLoading: Story = { render: () => sidebar('loading') };

/**
 * What a server serves today: live activity (its series starts when the page
 * opened, as there is no server history yet) and no balance ("Balance –"
 * over dashed tracks).
 */
export const SidebarToday: Story = { render: () => sidebar('today') };

/** A server with no activity stream (`501`): the designed unavailable strip. */
export const SidebarUnavailable: Story = { render: () => sidebar('unavailable') };

/** The 220 px minimum: the strip keeps active sessions and the burn. */
export const SidebarNarrow: Story = { render: () => sidebar('above', { width: 220 }) };

/** A widened sidebar: the strip adds "on you" (waiting on you). */
export const SidebarWide: Story = { render: () => sidebar('onTarget', { width: 640 }) };

/** The stand-in streaming a frame every 2 s against the real clock. */
export const SidebarLive: Story = { render: () => sidebar('onTarget', { live: true }) };

/** The sidebar over a simulated fleet streaming in real time (`stand-ins/fleet-sim.ts`). */
function simSidebar(scenario: SimScenario, speed: number, width = 288) {
  const vm = createWorkspaceSidebarVM(
    createStandInWorkspaceSidebarServices({
      fleetServices: createSimFleetPulseServices({ scenario, speed, seed: 7 }),
    }),
    { selection: () => ({ kind: 'conversation', id: 'conv-areq-ledger' }) },
  );
  return (
    <StorybookProviders>
      <div
        class="flex h-screen flex-col border-r border-bdr-subtle bg-surface-section"
        style={{ width: `${width}px` }}
      >
        <WorkspaceSidebar vm={vm} />
      </div>
    </StorybookProviders>
  );
}

type SimArgs = { scenario: SimScenario; speed: 1 | 10 };

/**
 * A simulated fleet driving the strip in real time through the same service
 * interface the live SSE feeds: sessions start, wait and finish, the operator
 * answers (or is away), the burn follows the sessions with bursts, machines'
 * CPU varies and one drops offline now and then. Controls: the scenario and
 * the speed (1× is real time).
 */
export const SidebarSimulated: StoryObj<SimArgs> = {
  args: { scenario: 'busy', speed: 1 },
  argTypes: {
    scenario: { control: 'select', options: ['calm', 'busy', 'overloaded', 'away'] },
    speed: { control: 'inline-radio', options: [1, 10] },
  },
  render: args => simSidebar(args.scenario, args.speed),
};

/** For the CPU measurement (scripts/measure-fleet-pulse-cpu.mjs): the strip live at 1×. */
export const PerfLive: Story = { render: () => simSidebar('busy', 1) };

/** The measurement's baseline: the same sidebar, its strip drawn once and still. */
export const PerfStill: Story = { render: () => sidebar('onTarget') };

// ---- The fleet CPU profile (the strip's third cell) ------------------------

/** A healthy fleet: a straight line on the ideal; one machine offline (the dotted right end). */
export const CpuHealthy: Story = {
  render: () => sidebar('onTarget', { cpu: 'healthy', width: 360 }),
};

/** Under-used: half the machines idle, the line dipping below the ideal towards both ends. */
export const CpuUnderUsed: Story = {
  render: () => sidebar('onTarget', { cpu: 'under', width: 360 }),
};

/** Overloaded: a hump above the ideal in the centre, its excess shaded toward red. */
export const CpuOverloaded: Story = {
  render: () => sidebar('above', { cpu: 'overloaded', width: 360 }),
};

/** 500 machines: each pixel column averages several, an overload dot where one is hot; a tenth offline, their share the dotted ends. */
export const CpuManyMachines: Story = {
  render: () => sidebar('onTarget', { cpu: 'many', width: 360 }),
};

/** 3 machines, none offline: three points. */
export const CpuFewMachines: Story = {
  render: () => sidebar('onTarget', { cpu: 'few', width: 360 }),
};

/** Every machine offline: no line, the box a dotted baseline, "0/6". */
export const CpuAllOffline: Story = {
  render: () => sidebar('onTarget', { cpu: 'allOffline', width: 360 }),
};

/** The server reports no CPU: the dashed ideal alone, "CPU –". */
export const CpuUnavailable: Story = {
  render: () => sidebar('onTarget', { cpu: 'unavailable', width: 360 }),
};

/** No answer times recorded yet: the strip shows the longest wait now (⧗). */
export const SidebarOldestWait: Story = {
  render: () => sidebar('onTarget', { noResponseTimes: true, width: 360 }),
};

// ---- The dialog -----------------------------------------------------------

/** The overview: vital signs, balance, remedies, fleet rows. */
export const DialogOnTarget: Story = { render: () => sidebar('onTarget', { open: 'overview' }) };

/** Above target, compute-bound: rent and reclaim remedies. */
export const DialogAboveTarget: Story = { render: () => sidebar('above', { open: 'overview' }) };

/** Below target, inference-bound: sign-in and upgrade remedies. */
export const DialogBelowTarget: Story = { render: () => sidebar('below', { open: 'overview' }) };

/**
 * What a server serves today: the vital signs and the accounts row are real;
 * the balance and remedies say what the server must add, and the factors stay
 * clickable.
 */
export const DialogToday: Story = { render: () => sidebar('today', { open: 'overview' }) };

/** No activity stream either. */
export const DialogUnavailable: Story = {
  render: () => sidebar('unavailable', { open: 'overview' }),
};

/** Every read still in flight. */
export const DialogLoading: Story = { render: () => sidebar('loading', { open: 'overview' }) };

// ---- The drill-downs ------------------------------------------------------

/** Compute on a 500-machine fleet: the profile averages several machines a pixel. */
export const DrillComputeMany: Story = {
  render: () => sidebar('onTarget', { open: 'compute', cpu: 'many' }),
};

/** Compute on a healthy 6-machine fleet. */
export const DrillComputeHealthy: Story = {
  render: () => sidebar('onTarget', { open: 'compute', cpu: 'healthy' }),
};

/** Compute: the CPU profile, supply and throughput, executor CPU, CPU-induced inference loss, sessions per machine. */
export const DrillCompute: Story = { render: () => sidebar('above', { open: 'compute' }) };

/** Inference: supply, compute idle for want of accounts, the account windows. */
export const DrillInference: Story = { render: () => sidebar('below', { open: 'inference' }) };

/** Backlog: supply, ready and running work, starved capacity, waiting on you. */
export const DrillBacklog: Story = { render: () => sidebar('onTarget', { open: 'backlog' }) };

/** Compute on a server of today: CPU history is a gap; sessions per machine are live. */
export const DrillComputeToday: Story = { render: () => sidebar('today', { open: 'compute' }) };

/** Inference on a server of today: the account windows are served, the balance history is not. */
export const DrillInferenceToday: Story = { render: () => sidebar('today', { open: 'inference' }) };

/** Backlog on a server of today. */
export const DrillBacklogToday: Story = { render: () => sidebar('today', { open: 'backlog' }) };

/** The strip opens the dialog; a factor opens its drill-down; back returns. */
export const OpenAndDrill: Story = {
  render: () => sidebar('above'),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const body = within(canvasElement.ownerDocument.body);
    await userEvent.click(await canvas.findByTestId('fleet-pulse-strip'));
    await userEvent.click(await body.findByTestId('fleet-factor-compute'));
    await expect(await body.findByTestId('fleet-chart-compute-supply')).toBeVisible();
    await userEvent.click(body.getByTestId('fleet-back'));
    await expect(await body.findByTestId('fleet-balance')).toBeVisible();
  },
};

// ---- Nothing truncates --------------------------------------------------------

/** Every strip state, for the fit check. */
const FIT_STATES: Array<[string, StandInFleetOptions]> = [
  ['on target', { scenario: 'onTarget' }],
  ['above target', { scenario: 'above' }],
  ['below target', { scenario: 'below' }],
  ['today', { scenario: 'today' }],
  ['no stream', { scenario: 'unavailable' }],
  ['loading', { scenario: 'loading' }],
  ['longest wait', { scenario: 'onTarget', noResponseTimes: true }],
  ['12 waiting', { scenario: 'below', waitingOnYou: 12 }],
  ['cpu healthy', { scenario: 'onTarget', cpu: 'healthy' }],
  ['cpu under-used', { scenario: 'onTarget', cpu: 'under' }],
  ['cpu overloaded', { scenario: 'above', cpu: 'overloaded' }],
  ['cpu 500', { scenario: 'onTarget', cpu: 'many' }],
  ['cpu 3', { scenario: 'onTarget', cpu: 'few' }],
  ['cpu all offline', { scenario: 'onTarget', cpu: 'allOffline' }],
  ['cpu unavailable', { scenario: 'onTarget', cpu: 'unavailable' }],
];

/**
 * The sidebar's top row (its header's 8 px insets taken off) at the default
 * 288 px sidebar and the 220 px minimum.
 */
const FIT_ROWS: Array<[string, number]> = [
  ['288', 288 - 16],
  // The narrowest row that shows three cells: the tightest third.
  ['266', 266 - 16],
  ['220', 220 - 16],
];

/**
 * Every strip state at the default and the minimum sidebar width. Its play
 * function fails when any text overflows its box or any cell runs past the
 * strip (Fleet-Summary.md § The top row → Widths).
 */
export const StripFits: Story = {
  render: () => (
    <StorybookProviders>
      <div class="flex gap-6 bg-surface-section p-4" data-testid="strip-fits">
        <For each={FIT_ROWS}>
          {([label, width]) => (
            <div class="space-y-2">
              <div class="text-[11px] text-secondary">{label} px sidebar</div>
              <For each={FIT_STATES}>
                {([state, options]) => {
                  const vm = createFleetPulseVM(createStandInFleetPulseServices(options));
                  return (
                    <div>
                      <div class="text-[10px] text-muted">{state}</div>
                      <div
                        class="@container/pulse flex items-stretch gap-pulse"
                        style={{ width: `${width}px` }}
                        data-fit-row={`${label}/${state}`}
                      >
                        <FleetPulseStrip vm={vm} />
                        <NewConversationButton onClick={() => {}} selected={false} />
                      </div>
                    </div>
                  );
                }}
              </For>
            </div>
          )}
        </For>
      </div>
    </StorybookProviders>
  ),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    await canvas.findByTestId('strip-fits');
    // Let the stand-ins answer and the container queries settle.
    await new Promise(resolve => setTimeout(resolve, 300));
    await expect(stripOverflows(canvasElement)).toEqual([]);
  },
};

// ---- The balance square --------------------------------------------------------

/** Balanced: every supply within the tolerance of the throughput, the dashed square itself. */
export const SquareBalanced: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'balanced' }),
};

/** Operator-bound: the top-left corner pinned to the dashed square, a kite. */
export const SquareOperatorBound: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'operatorBound' }),
};

/** Two binding factors (backlog and compute): the bottom side pinned. */
export const SquareTwoBinding: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'twoBinding' }),
};

/** The operator not measured: a hollow "?" corner, the sides reaching it dashed. */
export const SquareUnknownOperator: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'unknownOperator' }),
};

/** T = 0: no ready work, nothing can run; the limit at the centre, the rest at the edge. */
export const SquareZero: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'zero' }),
};

/** Inference and a capped operator past 2.5 T: on the edge, with chevrons and their values. */
export const SquareOverEdge: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'overEdge' }),
};

/** The operator's drill-down: supply, response latency, waiting, capacity waiting on you, who answered. */
export const DrillOperator: Story = {
  render: () => sidebar('onTarget', { open: 'operator', balance: 'operatorBound' }),
};

/** Every square shape at the tray's 96 px and the dialog's 152 px, with the unavailable outline. */
export const SquareSizes: Story = {
  render: () => {
    const shapes: StandInBalanceShape[] = [
      'balanced',
      'operatorBound',
      'twoBinding',
      'unknownOperator',
      'zero',
      'overEdge',
    ];
    const input = (shape: StandInBalanceShape) => {
      const snap = standInBalance('onTarget', undefined, shape);
      const p = snap.pools[0]!;
      return {
        label: balanceHeadline(p),
        value: {
          supplies: {
            operator: p.operator ?? null,
            inference: p.inference,
            compute: p.compute,
            backlog: p.backlog,
          },
          state: p.state,
          capped: { operator: snap.operator?.capped === true },
        },
      };
    };
    return (
      <StorybookProviders>
        <div class="flex flex-wrap gap-6 bg-surface-popup p-6" data-testid="square-sizes">
          <For each={shapes}>
            {shape => (
              <div class="space-y-2">
                <div class="text-[11px] text-secondary">{input(shape).label}</div>
                <div class="flex items-end gap-4">
                  <BalanceSquare input={input(shape).value} size={96} />
                  <BalanceSquare input={input(shape).value} size={152} />
                </div>
              </div>
            )}
          </For>
          <div class="space-y-2">
            <div class="text-[11px] text-secondary">Not reported</div>
            <div class="flex items-end gap-4">
              <BalanceSquare input={null} size={96} />
              <BalanceSquare input={null} size={152} />
            </div>
          </div>
        </div>
      </StorybookProviders>
    );
  },
};

/**
 * The two orders the operator asked to compare (2026-11-24): the hump (the
 * most loaded in the centre, the default) and descending (left to right), for
 * every CPU scenario, at the strip's size and the dialog's.
 */
export const CpuOrderCompare: Story = {
  render: () => {
    const kinds: StandInCpu[] = ['healthy', 'under', 'overloaded', 'many', 'few'];
    return (
      <StorybookProviders>
        <div class="space-y-4 bg-surface-popup p-6" data-testid="cpu-order-compare">
          <For each={kinds}>
            {kind => {
              const rows = standInExecutorCpu(
                kind as Exclude<StandInCpu, 'unavailable' | 'allOffline'>,
              );
              return (
                <div class="grid grid-cols-[6rem_6rem_6rem_14rem_14rem] items-center gap-4">
                  <div class="text-[11px] text-secondary">{kind}</div>
                  <CpuProfile
                    class="h-[10px] w-24"
                    executors={rows}
                    order="hump"
                    label={`${kind}, hump`}
                  />
                  <CpuProfile
                    class="h-[10px] w-24"
                    executors={rows}
                    order="descending"
                    label={`${kind}, descending`}
                  />
                  <CpuProfile
                    class="h-16 w-56"
                    executors={rows}
                    order="hump"
                    label={`${kind}, hump`}
                  />
                  <CpuProfile
                    class="h-16 w-56"
                    executors={rows}
                    order="descending"
                    label={`${kind}, descending`}
                  />
                </div>
              );
            }}
          </For>
          <div class="grid grid-cols-[6rem_6rem_6rem_14rem_14rem] gap-4 text-[11px] text-secondary">
            <span />
            <span>hump</span>
            <span>descending</span>
            <span>hump</span>
            <span>descending</span>
          </div>
        </div>
      </StorybookProviders>
    );
  },
};
