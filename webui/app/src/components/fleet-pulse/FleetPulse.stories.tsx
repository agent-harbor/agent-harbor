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

import { onMount } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import { StorybookProviders } from '../../stories/MockProviders';
import { createStandInWorkspaceSidebarServices } from '../../stand-ins/sidebar';
import { WorkspaceSidebar } from '../sidebar/WorkspaceSidebar';
import { createWorkspaceSidebarVM } from '../sidebar/workspace-sidebar-vm';
import type { DialogView } from './fleet-pulse-vm';
import { FleetPulseStrip } from './FleetPulseStrip';
import type { StandInCpu, StandInScenario } from '../../stand-ins/fleet-pulse';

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
  } = {},
) {
  const vm = createWorkspaceSidebarVM(
    createStandInWorkspaceSidebarServices({
      fleet: {
        scenario,
        ...(options.live ? { live: true, now: () => Date.now() } : {}),
        ...(options.cpu ? { cpu: options.cpu } : {}),
        ...(options.noResponseTimes ? { noResponseTimes: true } : {}),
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

// ---- The fleet CPU profile (the strip's third cell) ------------------------

/** A healthy fleet: every bar near the ideal, a full rectangle; one machine offline (a hatched slot). */
export const CpuHealthy: Story = {
  render: () => sidebar('onTarget', { cpu: 'healthy', width: 360 }),
};

/** Under-used: half the machines idle, an incomplete rectangle. */
export const CpuUnderUsed: Story = {
  render: () => sidebar('onTarget', { cpu: 'under', width: 360 }),
};

/** Overloaded: CPU pressure past the ideal rises above it, shaded toward red. */
export const CpuOverloaded: Story = {
  render: () => sidebar('above', { cpu: 'overloaded', width: 360 }),
};

/** 500 machines: each pixel column averages several, an overload tick where one is hot; a tenth offline, their share hatched. */
export const CpuManyMachines: Story = {
  render: () => sidebar('onTarget', { cpu: 'many', width: 360 }),
};

/** 3 machines, none offline: wide bars. */
export const CpuFewMachines: Story = {
  render: () => sidebar('onTarget', { cpu: 'few', width: 360 }),
};

/** Every machine offline: the whole box is hatched empty slots, "0/6 executors". */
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
