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

import { For, onCleanup, onMount, type JSX } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, waitFor, within } from 'storybook/test';

import { setMotionSetting, type MotionSetting } from '@agent-harbor/webui-shared/lib/motion';
import { readMotionSetting } from '@agent-harbor/webui-shared/lib/ui-settings';

import { StorybookProviders } from '../../stories/MockProviders';
import { createStandInWorkspaceSidebarServices } from '../../stand-ins/sidebar';
import { WorkspaceSidebar } from '../sidebar/WorkspaceSidebar';
import { createWorkspaceSidebarVM } from '../sidebar/workspace-sidebar-vm';
import type { DialogView, Indicator } from './fleet-pulse-vm';
import { createFleetPulseVM } from './fleet-pulse-vm';
import { FleetPulseStrip, NewConversationButton, TOP_ROW_HEIGHT } from './FleetPulseStrip';
import { stripOverflows } from './strip-fit';
import { createSimFleetPulseServices, type SimScenario } from '../../stand-ins/fleet-sim';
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
    /** The indicator in focus when the dialog opens (the tile that was clicked). */
    focus?: Indicator;
    /** A path of the tree of details to open (a deep link). */
    path?: string[];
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
  if (options.open)
    onMount(() => {
      vm.fleet?.open(options.open, options.focus ?? null);
      if (options.path) vm.fleet?.openPath(options.path);
    });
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
function simSidebar(
  scenario: SimScenario,
  speed: number,
  width = 288,
  dialog?: { focus?: Indicator | null; today?: boolean; idleRented?: boolean },
) {
  const vm = createWorkspaceSidebarVM(
    createStandInWorkspaceSidebarServices({
      fleetServices: createSimFleetPulseServices({
        scenario,
        speed,
        seed: 7,
        ...(dialog?.today ? { today: true } : {}),
        ...(dialog?.idleRented ? { idleRented: true } : {}),
      }),
    }),
    { selection: () => ({ kind: 'conversation', id: 'conv-areq-ledger' }) },
  );
  if (dialog) onMount(() => vm.fleet?.open('overview', dialog.focus ?? null));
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
/** The dialog's entry: the tray (no tile, `none`) or a strip tile (its "came from" highlight). */
type SimDialogArgs = SimArgs & { focus: 'none' | Indicator };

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
    scenario: {
      control: 'select',
      options: ['calm', 'busy', 'overloaded', 'away', 'remedies-left', 'limit', 'capped'],
    },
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

/** Under-used: half the machines idle, the line dipping below the ideal towards the right. */
export const CpuUnderUsed: Story = {
  render: () => sidebar('onTarget', { cpu: 'under', width: 360 }),
};

/** Overloaded: the line above the ideal at the left, its excess shaded toward red. */
export const CpuOverloaded: Story = {
  render: () => sidebar('above', { cpu: 'overloaded', width: 360 }),
};

/** 500 machines: each pixel column averages several, an overload dot where one is hot; a tenth offline, their share the dotted right end. */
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
/**
 * The dialog's root. Its play function checks the fold: the verdict's
 * bottom edge is inside the dialog's visible body without scrolling
 * (scripts/check-fleet-dialog-fold.mjs runs the same check at a 600 px tall
 * viewport, the minimum supported).
 */
export const DialogOnTarget: Story = {
  render: () => sidebar('onTarget', { open: 'overview' }),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const doc = canvasElement.ownerDocument;
    const verdict = await waitFor(() => {
      const el = doc.querySelector<HTMLElement>('[data-testid=fleet-headline]');
      if (!el) throw new Error('no verdict yet');
      return el;
    });
    let body: HTMLElement | null = verdict.parentElement;
    while (body && !['auto', 'scroll'].includes(getComputedStyle(body).overflowY))
      body = body.parentElement;
    const visible = Math.min(
      (body ?? doc.documentElement).getBoundingClientRect().bottom,
      doc.defaultView!.innerHeight,
    );
    await expect(verdict.getBoundingClientRect().bottom).toBeLessThanOrEqual(visible);
  },
};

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

// ---- The dialog resizes smoothly ------------------------------------------

/** Shows `motion` while the story is mounted (not saved), then the saved choice again. */
function WithMotion(props: { motion: MotionSetting; children: JSX.Element }): JSX.Element {
  setMotionSetting(props.motion, { fromAccount: true });
  onCleanup(() => setMotionSetting(readMotionSetting(), { fromAccount: true }));
  return <>{props.children}</>;
}

const nextFrame = () => new Promise<void>(resolve => requestAnimationFrame(() => resolve()));

/** The dialog's size animations (`animateHeightChanges`), its own height only. */
function sizeAnimations(panel: HTMLElement): Animation[] {
  return panel
    .getAnimations()
    .filter(a => (a.effect as KeyframeEffect | null)?.getKeyframes().some(k => 'height' in k));
}

/** The dialog panel, once its top edge is pinned (the frame after it opened). */
async function openedPanel(canvasElement: HTMLElement) {
  const body = within(canvasElement.ownerDocument.body);
  const panel = await body.findByTestId('fleet-dialog');
  await nextFrame();
  await nextFrame();
  return { body, panel };
}

/**
 * Opening and closing a node resizes the dialog smoothly (Fleet-Summary.md
 * § The dialog → Size changes; Design-System.md "Motion" → Size changes):
 * the top edge stays put, the height animates over the base token, and a
 * second click mid-way reverses from the height on screen.
 */
export const DialogResizes: Story = {
  render: () => <WithMotion motion="on">{sidebar('above', { open: 'overview' })}</WithMotion>,
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const { body, panel } = await openedPanel(canvasElement);
    const top = () => panel.getBoundingClientRect().top;
    const height = () => panel.getBoundingClientRect().height;
    const top0 = top();
    const h0 = height();
    const node = await body.findByTestId('fleet-node-changes');
    // A viewport too short for the dialog to grow (it is at its 85 % cap):
    // nothing animates, the body scrolls.
    if (h0 >= canvasElement.ownerDocument.defaultView!.innerHeight * 0.85 - 1) {
      node.click();
      await nextFrame();
      await nextFrame();
      await expect(sizeAnimations(panel)).toHaveLength(0);
      await expect(Math.abs(height() - h0)).toBeLessThan(1);
      return;
    }
    await userEvent.click(node);
    await waitFor(() => expect(sizeAnimations(panel)).toHaveLength(1));
    await waitFor(() => expect(sizeAnimations(panel)).toHaveLength(0));
    const h1 = height();
    await expect(h1).toBeGreaterThan(h0);
    // Grows downward: the top moves only if the bottom margin stops it.
    await expect(top()).toBeLessThanOrEqual(top0 + 0.5);
    const top1 = top();
    // Close, and open again mid-way: the second animation starts between
    // the two sizes, where the first one was, never at either end.
    node.click();
    await waitFor(() => expect(sizeAnimations(panel)).toHaveLength(1));
    await nextFrame();
    node.click();
    await nextFrame();
    const [reversal] = sizeAnimations(panel);
    await expect(reversal).toBeDefined();
    const first = (reversal!.effect as KeyframeEffect).getKeyframes()[0]!;
    const from = parseFloat(String(first['height']));
    await expect(from).toBeGreaterThan(h0 + 0.5);
    await expect(from).toBeLessThan(h1 - 0.5);
    await waitFor(() => expect(sizeAnimations(panel)).toHaveLength(0));
    await expect(Math.abs(height() - h1)).toBeLessThan(1);
    // Closing keeps the top where it is on screen.
    node.click();
    await waitFor(() => expect(Math.abs(height() - h0)).toBeLessThan(1));
    await expect(Math.abs(top() - top1)).toBeLessThan(1);
  },
};

/** With motion off (`ui.motion` Off, or System and the OS's reduced motion) the size changes at once. */
export const DialogResizesReducedMotion: Story = {
  render: () => <WithMotion motion="off">{sidebar('above', { open: 'overview' })}</WithMotion>,
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const { body, panel } = await openedPanel(canvasElement);
    const top0 = panel.getBoundingClientRect().top;
    const h0 = panel.getBoundingClientRect().height;
    const node = await body.findByTestId('fleet-node-changes');
    node.click();
    await nextFrame();
    await expect(sizeAnimations(panel)).toHaveLength(0);
    // At once to its new height (unless the dialog is already at its 85 % cap).
    const capped = h0 >= canvasElement.ownerDocument.defaultView!.innerHeight * 0.85 - 1;
    if (!capped) await expect(panel.getBoundingClientRect().height).toBeGreaterThan(h0);
    await expect(panel.getBoundingClientRect().top).toBeLessThanOrEqual(top0 + 0.5);
    node.click();
    await nextFrame();
    await expect(sizeAnimations(panel)).toHaveLength(0);
    await expect(Math.abs(panel.getBoundingClientRect().height - h0)).toBeLessThan(1);
  },
};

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

/** The strip opens the dialog; Capacity and waste opens, a capacity opens its drill-down; Escape closes it. */
export const OpenAndDrill: Story = {
  render: () => sidebar('above'),
  play: async ({ canvasElement }: { canvasElement: HTMLElement }) => {
    const canvas = within(canvasElement);
    const body = within(canvasElement.ownerDocument.body);
    await userEvent.click(await canvas.findByTestId('fleet-pulse-strip'));
    await userEvent.click(await body.findByTestId('fleet-node-capacity'));
    await userEvent.click(await body.findByTestId('fleet-factor-compute'));
    await expect(await body.findByTestId('fleet-chart-compute-supply')).toBeVisible();
    await userEvent.keyboard('{Escape}');
    await waitFor(() => expect(body.queryByTestId('fleet-area-factor:compute')).toBeNull());
    await expect(body.getByTestId('fleet-balance')).toBeVisible();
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
                        class={`@container/pulse flex ${TOP_ROW_HEIGHT} items-stretch gap-pulse`}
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

// ---- The bottleneck in the dialog ---------------------------------------------

/** Balanced: "There is no bottleneck", every capacity bar on the rule. */
export const BottleneckBalanced: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'balanced' }),
};

/** Your answers are the bottleneck. */
export const BottleneckOperator: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'operatorBound' }),
};

/** Two bottlenecks at once (ready work and machines). */
export const BottleneckTwo: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'twoBinding' }),
};

/** The operator not measured: the bottleneck is not known. */
export const BottleneckUnknown: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'unknownOperator' }),
};

/** No ready work: nothing can run. */
export const BottleneckZero: Story = {
  render: () => sidebar('onTarget', { open: 'overview', balance: 'zero' }),
};

// ---- The dialog opened from a tile ---------------------------------------------

/** Clicking the sessions tile: the sessions indicator in focus at the top. */
export const DialogFromSessions: Story = {
  render: () => sidebar('onTarget', { open: 'overview', focus: 'sessions' }),
};

/** Clicking the tok/s tile. */
export const DialogFromBurn: Story = {
  render: () => sidebar('above', { open: 'overview', focus: 'burn' }),
};

/** Clicking the cpu tile, on an overloaded fleet: machines are the bottleneck, so the remedies add machines. */
export const DialogFromCpu: Story = {
  render: () => sidebar('above', { open: 'overview', focus: 'cpu', cpu: 'overloaded' }),
};

/**
 * The dialog over the simulated fleet, live; controls: the scenario, the
 * speed and the entry (`focus`: none, the tray's entry with no tile
 * highlighted, by default; or the strip tile it was opened from).
 */
export const DialogSimulated: StoryObj<SimDialogArgs> = {
  args: { scenario: 'busy', speed: 10, focus: 'none' },
  argTypes: {
    scenario: {
      control: 'select',
      options: ['calm', 'busy', 'overloaded', 'away', 'remedies-left', 'limit', 'capped'],
    },
    speed: { control: 'inline-radio', options: [1, 10] },
    focus: { control: 'inline-radio', options: ['none', 'sessions', 'burn', 'cpu'] },
  },
  render: args =>
    simSidebar(args.scenario, Number(args.speed), 288, {
      focus: args.focus === 'none' ? null : args.focus,
    }),
};

/**
 * Near the practical limit: your answers are the bottleneck, the manager
 * already resolves most blocked sessions, you have put in long hours, and
 * nothing reasonable is left (the manager runs away-hours work, the
 * interview is taken), so the dialog reassures: "Nothing to do: this is a
 * healthy load."
 */
export const DialogNearLimit: Story = {
  render: () => simSidebar('limit', 10, 288, {}),
};

/**
 * Near the practical limit with a rented machine idling: "Nothing to do:
 * this is a healthy load." stands, and the release remedy has its own
 * "Going to waste" line under it (the operator, 2026-11-25).
 */
export const DialogNearLimitIdleRented: Story = {
  render: () => simSidebar('limit', 10, 288, { idleRented: true }),
};

/**
 * Remedies left: the same load and autonomy, but the away hours go unused
 * and the interview is open, so the bottleneck stands and they follow
 * "What's left before the practical limit", the away-hours remedy first;
 * the rented machine idles, so its release remedy has its own "Going to waste" line.
 */
export const DialogRemediesLeft: Story = {
  render: () => simSidebar('remedies-left', 10, 288, {}),
};

/**
 * Inference capped by the workspace's policy: "The current bottleneck is
 * inference: … Inference is at the workspace's limit." and no subscription
 * is offered.
 */
export const DialogAcquisitionCapped: Story = {
  render: () => simSidebar('capped', 10, 288, {}),
};

/** The tree of details: Commits open, a repository open below it (`agent-harbor://fleet/commits/repo:agent-harbor`). */
export const DialogTreeCommits: Story = {
  render: () => sidebar('onTarget', { open: 'overview', path: ['commits', 'repo:agent-harbor'] }),
};

/** The tree: Token burn's details (per model, the API-rate equivalent) in place of your numbers (`agent-harbor://fleet/burn`). */
export const DialogTreeBurn: Story = {
  render: () => sidebar('onTarget', { open: 'overview', path: ['burn'] }),
};

/** The tree: Fleet CPU's machines, one machine open below its row. */
export const DialogTreeCpuHost: Story = {
  render: () => sidebar('above', { open: 'overview', path: ['cpu', 'host:build-01'] }),
};

/** The operator away all week: the away-hours remedy first, with its evidence. */
export const DialogAwayHours: Story = {
  render: () => simSidebar('away', 10, 288, {}),
};

/** The simulated busy fleet on a server of today: every gap's designed state, the indicators since the page opened. */
export const DialogSimulatedToday: Story = {
  render: () => simSidebar('busy', 10, 288, { today: true }),
};

/** The operator's drill-down: supply, response latency, waiting, capacity waiting on you, who answered. */
export const DrillOperator: Story = {
  render: () => sidebar('onTarget', { open: 'operator', balance: 'operatorBound' }),
};
