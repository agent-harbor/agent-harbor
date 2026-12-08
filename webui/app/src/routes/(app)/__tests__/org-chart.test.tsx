/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Workspace-Templates M6: the Org-Chart & Heartbeat view (`/org-chart`) and the
 * New Workspace Workspace-Template Picker.
 *
 * # What is real and what is replaced (and why)
 *
 * Real: the route, the view-model, every component, the real
 * `ScheduledTasksClient` (so the URLs and verbs of "Run Now" are the real
 * ones), the `WorkspaceSwitcher` and the picker with its view-model.
 *
 * Replaced, at the process boundary only:
 *
 * - `~/lib/api` (the WebUI's REST client): the browser would call
 *   `GET /api/v1/workspaces`, `GET /api/v1/workspaces/{id}/org-chart` and
 *   `GET /api/v1/extensions?category=workspace-template`, which need a running
 *   Agent Harbor server and database. Those endpoints are tested against a real
 *   server in `crates/ah-rest-server/tests/workspace_org_chart.rs` and
 *   `workspace_template_catalog.rs`; here the fixtures are typed with the REST
 *   client's contract types (`~/test/fixtures/org-chart`), so a contract change
 *   breaks this file at compile time.
 * - `globalThis.fetch`, for the scheduler endpoints `GET /api/v1/scheduled-tasks`
 *   and `POST /api/v1/scheduled-tasks/{id}/trigger`, which are the transport of
 *   the real `ScheduledTasksClient`.
 * - `@solidjs/router`: `A` and `useSearchParams` need a Router context that the
 *   routes tests do not mount (the same replacement `Navbar.test.tsx` makes).
 * - The picker's `loadTemplates` / `onSubmit` props are the host's seams
 *   (`(app).tsx` wires them to the REST client); the test supplies spies so it
 *   can assert exactly what the dialog submits. Two M7 tests plug the real
 *   `createWorkspaceAndApplyTemplate` in as `onSubmit` over a fake REST client
 *   (`createWorkspace` / `applyWorkspaceTemplate`), because the server side of
 *   that call is tested over a real server in
 *   `crates/ah-rest-server/tests/workspace_template_apply.rs`.
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import type { CatalogWorkspace } from '@agent-harbor/rest-client';

import {
  departmentOwnerChart,
  templateCatalog,
  zeroHumanOfflineChart,
} from '~/test/fixtures/org-chart';

const listWorkspaces = vi.hoisted(() => vi.fn());
const getWorkspaceOrgChart = vi.hoisted(() => vi.fn());
const searchParams = vi.hoisted(() => ({ current: {} as Record<string, string> }));

vi.mock('~/lib/api', () => ({
  apiClient: { listWorkspaces, getWorkspaceOrgChart },
}));

vi.mock('@solidjs/router', () => ({
  A: (props: { href: string; children?: unknown; class?: string; 'data-testid'?: string }) => (
    <a href={props.href} class={props.class} data-testid={props['data-testid']}>
      {props.children as never}
    </a>
  ),
  useSearchParams: () => [searchParams.current],
}));

import OrgChartPage from '../org-chart';
import { WorkspaceSwitcher } from '~/components/layout/WorkspaceSwitcher';
import { createWorkspaceAndApplyTemplate } from '~/viewmodel/workspace-template-submit';

// -----------------------------------------------------------------------------
// Helpers
// -----------------------------------------------------------------------------

function catalogWorkspace(id: string, name: string): CatalogWorkspace {
  return {
    id,
    name,
    createdAt: '2026-11-01T00:00:00Z',
    enrollment: { state: 'unenrolled' },
  } as CatalogWorkspace;
}

function scheduledTask(id: string, name: string, status = 'Enabled') {
  return { id, name, status, tenant_id: 't', schedule: {}, target: {} };
}

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { 'Content-Type': 'application/json' },
  });
}

/** The scheduler's two endpoints; `tasks` is what `GET /scheduled-tasks` lists. */
function stubScheduler(tasks: unknown[], opts: { triggerStatus?: number } = {}) {
  const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const method = init?.method ?? 'GET';
    if (method === 'GET' && url.endsWith('/api/v1/scheduled-tasks')) {
      return json({ items: tasks });
    }
    if (method === 'POST' && /\/api\/v1\/scheduled-tasks\/[^/]+\/trigger$/.test(url)) {
      return opts.triggerStatus && opts.triggerStatus >= 400
        ? json({ error: 'scheduler refused' }, opts.triggerStatus)
        : json({ run_id: 'run-1' });
    }
    return json({ error: `unexpected ${method} ${url}` }, 404);
  });
  vi.stubGlobal('fetch', fetchMock);
  return fetchMock;
}

function renderOrgChart() {
  return render(() => (
    <MetaProvider>
      <OrgChartPage />
    </MetaProvider>
  ));
}

describe('Org-Chart & Heartbeat view', () => {
  beforeEach(() => {
    searchParams.current = {};
    listWorkspaces.mockResolvedValue([catalogWorkspace('ws_1', 'Acme')]);
    getWorkspaceOrgChart.mockResolvedValue(departmentOwnerChart());
    // Only Date is faked: promises and timers stay real so `waitFor` works.
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-11-05T08:00:00Z'));
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    vi.clearAllMocks();
  });

  it('renders department role nodes, escalation chains, and schedule heartbeats', async () => {
    const fetchMock = stubScheduler([
      scheduledTask('task-daily', 'daily-cross-department-briefing'),
      scheduledTask('task-weekly', 'weekly-marketing-ops-cycle'),
    ]);
    renderOrgChart();

    // Department columns hold the role nodes with their authority badges.
    await screen.findByTestId('role-node-founder_owner');
    expect(getWorkspaceOrgChart).toHaveBeenCalledWith('ws_1');
    expect(
      within(screen.getByTestId('department-engineering')).getByText('Engineering Lead'),
    ).toBeTruthy();
    expect(
      within(screen.getByTestId('department-marketing')).getByText('Marketing Lead'),
    ).toBeTruthy();
    expect(screen.getByTestId('authority-badge-founder_owner').textContent).toBe('All categories');
    expect(screen.getByTestId('authority-badge-engineering_lead').textContent).toBe('3 categories');
    expect(screen.getByTestId('authority-badge-contractor').textContent).toBe('No grants');
    expect(screen.getByTestId('envelope-badge-engineering_lead').textContent).toBe('$2,500/mo');
    expect(screen.getByTestId('envelope-badge-founder_owner').textContent).toBe('Unlimited');
    expect(screen.getByTestId('envelope-badge-marketing_lead').textContent).toBe(
      'No spend authority',
    );
    // A role the template does not tag with a department is not hidden.
    expect(
      within(screen.getByTestId('department-Unassigned')).getAllByText('contractor').length,
    ).toBeGreaterThan(0);
    expect(screen.getByTestId('summary-template').textContent).toBe(
      'Solo Full-Company Operating System',
    );

    // Selecting a category highlights its chain, in order, on the role nodes.
    expect(screen.getByTestId('role-node-marketing_lead').dataset['highlighted']).toBe('false');
    fireEvent.click(screen.getByTestId('escalation-toggle-publication.approve'));
    expect(screen.getByTestId('role-node-marketing_lead').dataset['highlighted']).toBe('true');
    expect(screen.getByTestId('role-node-founder_owner').dataset['highlighted']).toBe('true');
    expect(screen.getByTestId('role-node-engineering_lead').dataset['highlighted']).toBe('false');
    expect(screen.getByTestId('chain-position-role-marketing_lead').textContent).toContain('#1');
    expect(screen.getByTestId('chain-position-role-founder_owner').textContent).toContain('#2');
    expect(screen.getByTestId('escalation-chain-roles').textContent).toBe(
      'marketing_lead → founder_owner',
    );
    expect(screen.getByTestId('escalation-chain-people').textContent).toBe('bob → alice');
    expect(screen.getByTestId('escalation-chain-source').textContent).toContain('its own chain');
    // A category on the default chain says so.
    fireEvent.click(screen.getByTestId('escalation-toggle-legal.approve'));
    expect(screen.getByTestId('escalation-chain-source').textContent).toContain('default chain');
    expect(screen.getByTestId('role-node-marketing_lead').dataset['highlighted']).toBe('false');
    // Selecting it again clears the highlight.
    fireEvent.click(screen.getByTestId('escalation-toggle-legal.approve'));
    expect(screen.queryByTestId('escalation-chain')).toBeNull();

    // The circuit-breaker gauge shows the observed spend as a share of each
    // ceiling (no spent dollar amount: WUI-AREQ1 and the pending currency rule).
    expect(screen.getByTestId('breaker-state').textContent).toBe('ARMED');
    expect(screen.getByTestId('gauge-text-monthly').textContent).toBe(
      '16.5% of the $2,500 ceiling used',
    );
    expect(screen.getByTestId('gauge-text-daily').textContent).toBe(
      '12.5% of the $100 ceiling used',
    );
    expect(screen.getByTestId('gauge-monthly').dataset['tone']).toBe('ok');

    // Recurring heartbeats: health, cadence, last/next run, transcript link.
    expect(screen.getByTestId('heartbeat-health-daily-cross-department-briefing').textContent).toBe(
      'Healthy',
    );
    expect(screen.getByTestId('heartbeat-health-weekly-marketing-ops-cycle').textContent).toBe(
      'Misfired',
    );
    const daily = screen.getByTestId('heartbeat-daily-cross-department-briefing');
    expect(daily.textContent).toContain('(0 8 * * *)');
    expect(daily.textContent).toContain('→ @coordinator');
    expect(
      screen.getByTestId('heartbeat-live-daily-cross-department-briefing').textContent,
    ).toContain('Last: 2h ago (succeeded)');
    expect(
      screen.getByTestId('heartbeat-live-daily-cross-department-briefing').textContent,
    ).toContain('Next: in 1d');
    expect(
      screen.getByTestId('session-link-daily-cross-department-briefing').getAttribute('href'),
    ).toBe('/tasks/sess-42');

    // "Run Now" fires the scheduled task of the same name.
    fireEvent.click(screen.getByTestId('run-now-daily-cross-department-briefing'));
    await screen.findByTestId('run-now-outcome');
    const trigger = fetchMock.mock.calls.find(([, init]) => init?.method === 'POST');
    expect(String(trigger?.[0])).toBe('/api/v1/scheduled-tasks/task-daily/trigger');
    expect(screen.getByTestId('run-now-outcome').textContent).toBe(
      'Triggered daily-cross-department-briefing',
    );
    // The chart is re-read after a trigger so the run state is fresh.
    await waitFor(() => expect(getWorkspaceOrgChart).toHaveBeenCalledTimes(2));
  });

  it('draws absent live state as not observed instead of fabricating it', async () => {
    getWorkspaceOrgChart.mockResolvedValue(zeroHumanOfflineChart());
    stubScheduler([]);
    renderOrgChart();
    await screen.findByTestId('breaker-state');

    // Ceiling configured, no reading: unobserved, a warning, never a zero fill.
    const state = screen.getByTestId('breaker-state');
    expect(state.textContent).toBe('UNOBSERVED');
    expect(state.dataset['state']).toBe('unobserved');
    expect(screen.getByTestId('breaker-explanation').textContent).toContain('not a safe state');
    expect(screen.getByTestId('breaker-explanation').getAttribute('role')).toBe('alert');
    expect(screen.getByTestId('gauge-text-monthly').textContent).toBe(
      'Spend unobserved — ceiling $2,500',
    );
    expect(screen.getByTestId('gauge-monthly').dataset['tone']).toBe('unobserved');
    expect(screen.getByTestId('gauge-monthly').textContent).not.toContain('$0');
    expect(screen.queryByRole('progressbar')).toBeNull();
    expect(screen.getByTestId('spend-ledger-note')).toBeTruthy();
    expect(screen.getByTestId('breaker-escalation').textContent).toContain(
      'Pages role human_trustee → ada on a trip',
    );
    expect(screen.getByTestId('breaker-escalation').textContent).toContain('3 independent');

    // A heartbeat with no scheduler state is "Not observed", never "Healthy".
    expect(
      screen.getByTestId('heartbeat-health-hourly-spend-and-policy-watchdog').textContent,
    ).toBe('Not observed');
    expect(screen.getByTestId('heartbeat-live-hourly-spend-and-policy-watchdog').textContent).toBe(
      'No run state reported',
    );
    expect(screen.getByTestId('scheduler-note')).toBeTruthy();
    // An oracle with no live block says its session state was not read.
    expect(screen.getByTestId('oracle-live-@spec-index').textContent).toBe(
      'Live session state not read',
    );
    expect(screen.getByText('consensus voter')).toBeTruthy();
  });

  it('shows live oracle status and keeps Run Now honest where it cannot run', async () => {
    stubScheduler([scheduledTask('task-daily', 'daily-cross-department-briefing')]);
    renderOrgChart();
    await screen.findByTestId('oracle-live-@coordinator');
    expect(screen.getByTestId('oracle-live-@coordinator').textContent).toBe(
      'idle • cursor c1482 • fork cache 75%',
    );
    // The manager has no live block although sessions were read.
    expect(screen.getByTestId('oracle-live-@fleet-manager').textContent).toBe('No live session');

    // No scheduled task of that name: nothing to trigger, and it says why.
    await waitFor(() =>
      expect(
        (screen.getByTestId('run-now-nightly-ledger-reconciliation') as HTMLButtonElement).disabled,
      ).toBe(true),
    );
    expect(screen.getByTestId('heartbeat-nightly-ledger-reconciliation').textContent).toContain(
      'No scheduled task named "nightly-ledger-reconciliation" exists on the server',
    );
    // An event trigger has no manual run API.
    const triggerRun = screen.getByTestId(
      'run-now-issue-and-pr-webhook-triage',
    ) as HTMLButtonElement;
    expect(triggerRun.disabled).toBe(true);
    expect(triggerRun.title).toBe('Event triggers have no manual run API yet');
    expect(screen.getByTestId('heartbeat-live-issue-and-pr-webhook-triage').textContent).toContain(
      'not available',
    );
    // A matching task enables the button.
    expect(
      (screen.getByTestId('run-now-daily-cross-department-briefing') as HTMLButtonElement).disabled,
    ).toBe(false);
  });

  it('reports a failed Run Now and a failed chart load', async () => {
    stubScheduler([scheduledTask('task-daily', 'daily-cross-department-briefing')], {
      triggerStatus: 500,
    });
    renderOrgChart();
    await screen.findByTestId('role-node-founder_owner');
    fireEvent.click(screen.getByTestId('run-now-daily-cross-department-briefing'));
    const outcome = await screen.findByTestId('run-now-outcome');
    expect(outcome.getAttribute('role')).toBe('alert');
    expect(outcome.textContent).toContain('scheduler refused');
    cleanup();

    getWorkspaceOrgChart.mockRejectedValue(new Error('422: dangling role'));
    renderOrgChart();
    expect((await screen.findByTestId('org-chart-error')).textContent).toContain('dangling role');
    expect(screen.queryByTestId('org-topology')).toBeNull();
  });

  it('inspects a role and a person, saying what the projection does not carry', async () => {
    stubScheduler([]);
    renderOrgChart();
    await screen.findByTestId('role-node-engineering_lead');
    expect(screen.queryByTestId('inspection-drawer')).toBeNull();

    fireEvent.click(
      within(screen.getByTestId('role-node-engineering_lead')).getByRole('button', {
        name: /Engineering Lead/,
      }),
    );
    const drawer = await screen.findByTestId('inspection-drawer');
    expect(within(drawer).getByTestId('drawer-grants').textContent).toContain(
      'requirements.change',
    );
    expect(within(drawer).getByTestId('drawer-holders').textContent).toBe('Alice');
    expect(within(drawer).getByTestId('drawer-channels').textContent).toBe('slack, telegram');
    expect(within(drawer).getByTestId('drawer-envelope').textContent).toContain('$2,500/mo');
    expect(within(drawer).getByTestId('drawer-proposals').textContent).toContain('Not available');

    // A person: roles, channels, envelope; no utilisation of their own.
    fireEvent.click(screen.getByTestId('person-node-bob'));
    expect(screen.getByTestId('drawer-person-roles').textContent).toBe('marketing_lead');
    expect(screen.getByTestId('drawer-channels').textContent).toBe('slack');
    expect(screen.getByTestId('drawer-envelope').textContent).toContain('No spend authority');
    expect(screen.getByTestId('drawer-utilisation').textContent).toContain(
      'records spend by role, not by person',
    );

    // A wildcard role lists every category.
    fireEvent.click(
      within(screen.getByTestId('role-node-founder_owner')).getByRole('button', {
        name: /Founder/,
      }),
    );
    expect(screen.getByTestId('drawer-grants').textContent).toContain('All categories (*)');
    expect(screen.getByTestId('drawer-grants').textContent).toContain('legal.approve');

    fireEvent.click(screen.getByTestId('drawer-close'));
    expect(screen.queryByTestId('inspection-drawer')).toBeNull();
  });

  /**
   * Spend Circuit-Breakers M8. Vacuity guard: the exact utilisation text and
   * meter of a role in the fully live fixture, and the "not read" reason for
   * a role of a projection without per-role spend. Negative control: that
   * role shows no number and no meter. Falsifying mutation: drawing a missing
   * reading as 0% fails the absent-not-zero assertions.
   */
  it('test_org_chart_view_shows_role_spend_utilization_when_the_projection_carries_it', async () => {
    stubScheduler([]);
    const view = renderOrgChart();
    await screen.findByTestId('role-node-engineering_lead');

    // The gauge: the measured windows, as shares of their ceilings.
    expect(screen.getByTestId('gauge-text-daily').textContent).toBe(
      '12.5% of the $100 ceiling used',
    );
    expect(screen.getByTestId('gauge-text-monthly').textContent).toBe(
      '16.5% of the $2,500 ceiling used',
    );
    expect(screen.getByTestId('spend-gauge').textContent).not.toContain('$412');
    expect(screen.queryByTestId('spend-ledger-note')).toBeNull();

    // A role with a finite envelope: its share used and left, and a meter.
    fireEvent.click(
      within(screen.getByTestId('role-node-engineering_lead')).getByRole('button', {
        name: /Engineering Lead/,
      }),
    );
    let drawer = await screen.findByTestId('inspection-drawer');
    expect(within(drawer).getByTestId('drawer-utilisation').textContent).toBe(
      '16.5% of the envelope used this month, 83.5% left',
    );
    const meter = within(drawer).getByTestId('drawer-utilisation-meter');
    expect(meter.getAttribute('role')).toBe('progressbar');
    expect(meter.getAttribute('aria-valuenow')).toBe('16');
    expect(drawer.textContent).not.toContain('$412');

    // A role that spent but has no envelope: no share, no meter.
    fireEvent.click(
      within(screen.getByTestId('role-node-marketing_lead')).getByRole('button', {
        name: /Marketing Lead/,
      }),
    );
    drawer = screen.getByTestId('inspection-drawer');
    expect(within(drawer).getByTestId('drawer-utilisation').textContent).toBe(
      'No monthly envelope, so there is no utilisation to show.',
    );
    expect(within(drawer).queryByTestId('drawer-utilisation-meter')).toBeNull();
    expect(drawer.textContent).not.toContain('$37.50');

    // An unlimited role.
    fireEvent.click(
      within(screen.getByTestId('role-node-founder_owner')).getByRole('button', {
        name: /Founder/,
      }),
    );
    expect(screen.getByTestId('drawer-utilisation').textContent).toBe(
      'Unlimited envelope: there is no share of it to use up.',
    );
    view.unmount();

    // A projection without per-role spend: the reason, never a number or meter.
    getWorkspaceOrgChart.mockResolvedValue(zeroHumanOfflineChart());
    renderOrgChart();
    await screen.findByTestId('role-node-autonomous_governor');
    fireEvent.click(
      within(screen.getByTestId('role-node-autonomous_governor')).getByRole('button', {
        name: /Autonomous Governor/,
      }),
    );
    drawer = await screen.findByTestId('inspection-drawer');
    const unread = within(drawer).getByTestId('drawer-utilisation').textContent ?? '';
    expect(unread).toBe(
      'Not available: the spend ledger was not read for this projection, so utilisation of this envelope is unknown.',
    );
    expect(unread).not.toMatch(/\d/);
    expect(within(drawer).queryByTestId('drawer-utilisation-meter')).toBeNull();
    expect(within(drawer).queryByRole('progressbar')).toBeNull();
  });

  it('opens the workspace named by ?workspace= and lets the operator switch', async () => {
    searchParams.current = { workspace: 'ws_2' };
    listWorkspaces.mockResolvedValue([
      catalogWorkspace('ws_1', 'Acme'),
      catalogWorkspace('ws_2', 'Autonomo'),
    ]);
    getWorkspaceOrgChart.mockImplementation(async (id: string) =>
      id === 'ws_2' ? zeroHumanOfflineChart() : departmentOwnerChart(),
    );
    stubScheduler([]);
    renderOrgChart();
    await screen.findByTestId('role-node-autonomous_governor');
    expect(getWorkspaceOrgChart).toHaveBeenCalledWith('ws_2');

    fireEvent.change(screen.getByTestId('workspace-select'), { target: { value: 'ws_1' } });
    await screen.findByTestId('role-node-founder_owner');
    expect(screen.queryByTestId('role-node-autonomous_governor')).toBeNull();
  });

  it('says so when the team has no workspace', async () => {
    listWorkspaces.mockResolvedValue([]);
    stubScheduler([]);
    renderOrgChart();
    expect(await screen.findByTestId('org-chart-no-workspaces')).toBeTruthy();
    expect(getWorkspaceOrgChart).not.toHaveBeenCalled();
  });
});

// =============================================================================
// Workspace Template Picker
// =============================================================================

describe('Workspace template picker', () => {
  const workspace = {
    id: 'ws-1',
    name: 'Agent Harbor',
    slug: 'agent-harbor',
    repoCount: 1,
    createdAt: '2026-01-01T00:00:00Z',
    isDefault: true,
  };
  const loadTemplates = vi.fn();
  const onSubmit = vi.fn();

  function renderSwitcher() {
    return render(() => (
      <WorkspaceSwitcher
        workspaces={[workspace]}
        currentWorkspace={workspace}
        templatePicker={{ loadTemplates, onSubmit }}
      />
    ));
  }

  async function openPicker() {
    fireEvent.click(screen.getByRole('button', { name: /Agent Harbor/ }));
    fireEvent.click(screen.getByRole('button', { name: /Create Workspace/ }));
    return screen.findByTestId('template-picker');
  }

  beforeEach(() => {
    loadTemplates.mockResolvedValue(templateCatalog());
    onSubmit.mockResolvedValue({ workspaceId: 'ws_new', notice: 'Created ws_new' });
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('workspace template picker groups department-owner and zero-human templates with dry-run preview', async () => {
    renderSwitcher();
    const dialog = await openPicker();
    expect(dialog.getAttribute('role')).toBe('dialog');
    expect(dialog.getAttribute('aria-modal')).toBe('true');

    // Cards are grouped by operating model.
    await screen.findByTestId('template-card-solo-full-company');
    const owners = screen.getByTestId('template-group-department-owner');
    const zero = screen.getByTestId('template-group-zero-human');
    expect(within(owners).getByText('Department-Owner (1 Human Per Department)')).toBeTruthy();
    expect(within(zero).getByText('Zero-Human Autonomous')).toBeTruthy();
    expect(within(owners).getByTestId('template-card-solo-full-company')).toBeTruthy();
    expect(within(owners).queryByTestId('template-card-zero-human-company')).toBeNull();
    expect(within(zero).getByTestId('template-card-zero-human-company')).toBeTruthy();

    // Selecting a card shows its directories, roles, schedules and connector chips.
    fireEvent.click(screen.getByTestId('template-card-solo-full-company'));
    expect(screen.getByTestId('detail-directories').textContent).toContain(
      'departments/marketing/',
    );
    expect(screen.getByTestId('detail-roles').textContent).toContain('Founder / Owner');
    expect(screen.getByTestId('detail-roles').textContent).toContain('finance');
    expect(screen.getByTestId('detail-schedules').textContent).toContain(
      'Daily cross-department briefing',
    );
    expect(screen.getByTestId('connector-chip-stripe-finance').textContent).toBe(
      '--with stripe-finance',
    );
    expect(screen.getByTestId('connector-chip-mercury-brex-treasury')).toBeTruthy();

    // Choose a connector and override two options.
    fireEvent.click(screen.getByTestId('connector-chip-stripe-finance'));
    expect(screen.getByTestId('connector-chip-stripe-finance').getAttribute('aria-pressed')).toBe(
      'true',
    );
    fireEvent.input(screen.getByTestId('option-monthly_spend_cap_usd'), {
      target: { value: '4000' },
    });
    fireEvent.input(screen.getByTestId('option-daily_briefing_cron'), {
      target: { value: '30 7 * * *' },
    });
    fireEvent.change(screen.getByTestId('option-promote_mode'), { target: { value: 'automatic' } });

    // The dry-run preview applies the overrides; nothing is submitted by looking.
    fireEvent.click(screen.getByRole('tab', { name: 'Dry-run preview' }));
    const preview = screen.getByTestId('dry-run-preview');
    expect(preview.textContent).toContain('nothing is written');
    expect(screen.getByTestId('preview-settings').textContent).toContain(
      'monthly_spend_cap_usd = 4000 (overridden)',
    );
    expect(screen.getByTestId('preview-settings').textContent).toContain(
      'promote_mode = automatic (overridden)',
    );
    expect(screen.getByTestId('preview-roles').textContent).toContain(
      'finance_lead: spend.approve • spend 4000 USD/mo',
    );
    expect(screen.getByTestId('preview-roles').textContent).toContain('spend unlimited');
    expect(screen.getByTestId('preview-schedules').textContent).toContain('30 7 * * *');
    expect(screen.getByTestId('preview-schedules').textContent).not.toContain('${options');
    expect(screen.getByTestId('preview-directories').textContent).toContain(
      'specs/ + README.md if absent',
    );
    expect(screen.getByTestId('preview-escalation').textContent).toContain(
      'spend.approve: finance_lead → founder_owner',
    );
    expect(screen.getByTestId('preview-connectors').textContent).toContain('stripe-finance');
    expect(screen.getByTestId('preview-connectors').textContent).not.toContain('mercury');
    expect(screen.queryByTestId('preview-problems')).toBeNull();
    expect(onSubmit).not.toHaveBeenCalled();

    // Submitting needs a name, then sends the template, overrides and connectors.
    expect((screen.getByTestId('template-submit') as HTMLButtonElement).disabled).toBe(true);
    expect(screen.getByTestId('template-submit-hint').textContent).toBe('Name the workspace');
    fireEvent.input(screen.getByTestId('workspace-name'), { target: { value: 'Acme Corp' } });
    const submit = screen.getByTestId('template-submit') as HTMLButtonElement;
    expect(submit.disabled).toBe(false);
    fireEvent.click(submit);

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(onSubmit).toHaveBeenCalledWith({
      name: 'Acme Corp',
      template: 'solo-full-company',
      overrides: {
        monthly_spend_cap_usd: '4000',
        daily_briefing_cron: '30 7 * * *',
        promote_mode: 'automatic',
      },
      connectors: ['stripe-finance'],
      command:
        "ah workspace init --template solo-full-company --name 'Acme Corp' --set monthly_spend_cap_usd=4000 --set 'daily_briefing_cron=30 7 * * *' --set promote_mode=automatic --with stripe-finance",
    });

    // The host's outcome and the CLI invocation to apply the template are shown.
    const result = await screen.findByTestId('template-picker-result');
    expect(result.textContent).toContain('Created ws_new');
    expect(result.textContent).toContain('ah workspace init --template solo-full-company');
  });

  it('applies the template through the server and drops the CLI fallback when it did', async () => {
    // The host's real submit function over a fake REST client (the transport
    // seam this file already replaces: no server runs here).
    const client = {
      createWorkspace: vi.fn().mockResolvedValue({ id: 'ws_new', name: 'Acme Corp' }),
      applyWorkspaceTemplate: vi.fn().mockResolvedValue({
        dryRun: false,
        plan: {
          root: '.',
          configuration: {
            path: '.agents/workspace.toml',
            exists: true,
            changes: [{ key: 'extensions.solo-full-company.enabled', change: 'add', new: true }],
          },
          hints: [],
        },
        applied: {
          marker_written: false,
          configuration_changed: true,
          directories_created: ['specs'],
          readmes_created: ['specs/README.md'],
        },
      }),
    };
    onSubmit.mockImplementation(request => createWorkspaceAndApplyTemplate(client, request));
    renderSwitcher();
    await openPicker();
    fireEvent.click(await screen.findByTestId('template-card-solo-full-company'));
    fireEvent.input(screen.getByTestId('workspace-name'), { target: { value: 'Acme Corp' } });
    fireEvent.click(screen.getByTestId('template-submit'));

    const result = await screen.findByTestId('template-picker-result');
    expect(client.applyWorkspaceTemplate).toHaveBeenCalledWith('ws_new', {
      template: 'solo-full-company',
      overrides: {},
      connectors: [],
    });
    expect(result.textContent).toContain('template was applied');
    expect(result.textContent).toContain('1 configuration key changed');
    expect(result.textContent).not.toContain('Apply the template in a checkout');
    expect(result.textContent).not.toContain('ah workspace init --template');
  });

  it('keeps the CLI command when the server refuses to apply (not hosted)', async () => {
    const client = {
      createWorkspace: vi.fn().mockResolvedValue({ id: 'ws_new', name: 'Acme Corp' }),
      applyWorkspaceTemplate: vi
        .fn()
        .mockRejectedValue(new Error('workspace ws_new is not hosted by this server')),
    };
    onSubmit.mockImplementation(request => createWorkspaceAndApplyTemplate(client, request));
    renderSwitcher();
    await openPicker();
    fireEvent.click(await screen.findByTestId('template-card-solo-full-company'));
    fireEvent.input(screen.getByTestId('workspace-name'), { target: { value: 'Acme Corp' } });
    fireEvent.click(screen.getByTestId('template-submit'));

    const result = await screen.findByTestId('template-picker-result');
    expect(result.textContent).toContain('was created, but the server did not apply');
    expect(result.textContent).toContain('is not hosted by this server');
    expect(result.textContent).toContain('ah workspace init --template solo-full-company');
  });

  it('refuses an override the template does not accept and keeps the dialog open', async () => {
    renderSwitcher();
    await openPicker();
    fireEvent.click(await screen.findByTestId('template-card-zero-human-company'));
    fireEvent.input(screen.getByTestId('workspace-name'), { target: { value: 'Autonomo' } });
    // A required int option is invalid.
    fireEvent.input(screen.getByTestId('option-min_review_vendors'), {
      target: { value: 'three' },
    });
    fireEvent.click(screen.getByRole('tab', { name: 'Dry-run preview' }));
    expect(screen.getByTestId('preview-problems').textContent).toContain(
      'min_review_vendors must be an integer',
    );
    const submit = screen.getByTestId('template-submit') as HTMLButtonElement;
    expect(submit.disabled).toBe(true);
    fireEvent.click(submit);
    expect(onSubmit).not.toHaveBeenCalled();
    expect(screen.getByTestId('template-picker')).toBeTruthy();
    // Zero-human triggers appear next to schedules.
    fireEvent.click(screen.getByRole('tab', { name: 'Overview' }));
    expect(screen.getByTestId('detail-schedules').textContent).toContain(
      'issue-and-pr-webhook-triage',
    );
  });

  it('reports a submit failure and a catalog failure instead of closing silently', async () => {
    onSubmit.mockRejectedValue(new Error('409: name already used'));
    renderSwitcher();
    await openPicker();
    fireEvent.click(await screen.findByTestId('template-card-zero-human-company'));
    fireEvent.input(screen.getByTestId('workspace-name'), { target: { value: 'Autonomo' } });
    fireEvent.click(screen.getByTestId('template-submit'));
    expect((await screen.findByTestId('template-submit-error')).textContent).toContain(
      'name already used',
    );
    expect(screen.queryByTestId('template-picker-result')).toBeNull();
    cleanup();

    loadTemplates.mockRejectedValue(new Error('403: forbidden'));
    renderSwitcher();
    await openPicker();
    expect((await screen.findByTestId('templates-error')).textContent).toContain('forbidden');
  });

  it('closes on Escape, and without a picker "Create Workspace" keeps calling onCreate', async () => {
    renderSwitcher();
    const dialog = await openPicker();
    fireEvent.keyDown(dialog, { key: 'Escape' });
    await waitFor(() => expect(screen.queryByTestId('template-picker')).toBeNull());
    cleanup();

    const onCreate = vi.fn();
    render(() => (
      <WorkspaceSwitcher
        workspaces={[workspace]}
        currentWorkspace={workspace}
        onCreate={onCreate}
      />
    ));
    fireEvent.click(screen.getByRole('button', { name: /Agent Harbor/ }));
    fireEvent.click(screen.getByRole('button', { name: /Create Workspace/ }));
    expect(onCreate).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('template-picker')).toBeNull();
  });
});
