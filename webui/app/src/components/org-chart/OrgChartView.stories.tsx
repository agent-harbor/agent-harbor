/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Org-Chart & Heartbeat view (Workspace-Templates M6).
 *
 * Each story builds a real `OrgChartVM` over in-memory implementations of its
 * two collaborators (the REST client's catalog/org-chart reads and the
 * scheduler), so the view runs exactly as in the app without a server. The
 * fixtures are typed with the REST contract.
 *
 * States covered:
 * - DepartmentOwnerLive: scheduler, sessions and spend ledger were read
 * - ZeroHumanUnobserved: configuration only; breaker `unobserved`, no live data
 * - TrippedBreaker: a ceiling is reached
 * - EscalationHighlighted: a category chain highlighted and a role inspected
 * - NoWorkspaces / LoadError
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { CatalogWorkspace, WorkspaceOrgChartResponse } from '@agent-harbor/rest-client';

import { departmentOwnerChart, zeroHumanOfflineChart } from '~/test/fixtures/org-chart';
import { OrgChartVM } from '~/viewmodel/org-chart-vm';
import { OrgChartView } from './OrgChartView';

const workspace = (id: string, name: string): CatalogWorkspace =>
  ({
    id,
    name,
    createdAt: '2026-11-01T00:00:00Z',
    enrollment: { state: 'unenrolled' },
  }) as CatalogWorkspace;

function makeVM(
  chart: WorkspaceOrgChartResponse | Error | undefined,
  workspaces: CatalogWorkspace[] = [workspace('ws_1', 'Acme')],
  scheduledTasks: Array<{ id: string; name: string }> = [],
) {
  return new OrgChartVM({
    api: {
      listWorkspaces: async () => workspaces,
      getWorkspaceOrgChart: async () => {
        if (chart instanceof Error) throw chart;
        if (!chart) throw new Error('no chart');
        return chart;
      },
    },
    scheduler: {
      listScheduledTasks: async () => ({
        items: scheduledTasks.map(task => ({ ...task, status: 'Enabled' })) as never,
      }),
      triggerScheduledTask: async () => ({}),
    },
  });
}

export default {
  title: 'Views/OrgChartView',
  component: OrgChartView,
  decorators: [
    (Story: () => any) => (
      <div class="h-screen bg-surface-page">
        <Story />
      </div>
    ),
  ],
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof OrgChartView>;

type Story = StoryObj<typeof OrgChartView>;

// Each story builds its VM once, before the JSX: `vm={makeVM(...)}` inline is
// a getter that builds a new VM on every read, so the view subscribed to one
// VM and refreshed another and every state showed the initial empty page.

/** Scheduler, persistent sessions and the spend ledger were all read. */
export const DepartmentOwnerLive: Story = {
  render: () => {
    const vm = makeVM(departmentOwnerChart(), undefined, [
      { id: 't1', name: 'daily-cross-department-briefing' },
      { id: 't2', name: 'weekly-marketing-ops-cycle' },
    ]);
    return <OrgChartView vm={vm} now={() => new Date('2026-11-05T08:00:00Z')} />;
  },
};

/** A freshly initialized workspace: nothing live was read, and the view says so. */
export const ZeroHumanUnobserved: Story = {
  render: () => {
    const vm = makeVM(zeroHumanOfflineChart());
    return <OrgChartView vm={vm} />;
  },
};

/** A spend ceiling is reached: autonomous spend is blocked until a human acts. */
export const TrippedBreaker: Story = {
  render: () => {
    const chart = departmentOwnerChart();
    chart.circuitBreaker = {
      ...chart.circuitBreaker,
      state: 'tripped',
      trippedWindows: ['monthly'],
      monthly: {
        ceilingUsd: 2500,
        spentUsd: 2620,
        remainingUsd: 0,
        usedPercent: 104.8,
        exhausted: true,
      },
    };
    const vm = makeVM(chart);
    return <OrgChartView vm={vm} />;
  },
};

/** A request category's escalation chain highlighted and a role under inspection. */
export const EscalationHighlighted: Story = {
  render: () => {
    const vm = makeVM(departmentOwnerChart());
    void vm.refresh().then(() => {
      vm.toggleCategory('publication.approve');
      vm.select({ kind: 'role', id: 'marketing_lead' });
    });
    return <OrgChartView vm={vm} />;
  },
};

/** The team has no workspace yet. */
export const NoWorkspaces: Story = {
  render: () => {
    const vm = makeVM(undefined, []);
    return <OrgChartView vm={vm} />;
  },
};

/** The projection was refused (a configuration the organization resolver rejects). */
export const LoadError: Story = {
  render: () => {
    const vm = makeVM(new Error('422: role "ghost" is not declared in [org.roles]'));
    return <OrgChartView vm={vm} />;
  },
};
