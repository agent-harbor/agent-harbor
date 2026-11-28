/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ9 (specs/WebUI-Testing-Architecture.md), slice 1: what the dashboard's
 * live services read, and with what scope. The routes did this inline; the
 * services do it now, and the three routes differ only here. The org and project
 * in the URL (the scope an isolated test tenant or a scoped page carries) go
 * into every read that is partitioned by them, and the team selects what the
 * team-aware variants fetch.
 *
 * Mocks, and why: the router's data layer (`createAsync` captures each read's
 * function so the test runs it, `useSearchParams` supplies the URL), the platform
 * context (the viewer, their teams and capabilities), the REST client (no server
 * here; every call is recorded) and the repository catalog (it would list
 * repositories on construction).
 */

import { createRoot } from 'solid-js';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const state = vi.hoisted(() => ({
  params: {} as Record<string, string | string[] | undefined>,
  reads: [] as Array<() => Promise<unknown>>,
  setSearchParams: vi.fn(),
  activeTeam: undefined as string | undefined,
  selectTeam: vi.fn(),
  user: null as unknown,
  capabilities: {} as Record<string, unknown>,
  catalogScopes: [] as Array<() => unknown>,
  listTasks: vi.fn(),
  listSessions: vi.fn(),
  listDrafts: vi.fn(),
  listAgents: vi.fn(),
}));

vi.mock('@solidjs/router', () => ({
  createAsync: (read: () => Promise<unknown>) => {
    state.reads.push(read);
    return () => undefined;
  },
  cache: (fn: unknown) => fn,
  useSearchParams: () => [state.params, state.setSearchParams],
}));
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    user: () => state.user,
    capabilities: () => state.capabilities,
    activeTeam: () => state.activeTeam,
    selectTeam: state.selectTeam,
  }),
}));
vi.mock('~/lib/api.js', () => ({
  apiClient: {
    listTasks: state.listTasks,
    listSessions: state.listSessions,
    listDrafts: state.listDrafts,
    listAgents: state.listAgents,
  },
}));
vi.mock('@agent-harbor/webui-shared/state/repository-catalog', () => ({
  createRepositoryCatalog: (options: { scope: () => unknown }) => {
    state.catalogScopes.push(options.scope);
    return { dispose: () => undefined };
  },
}));

import {
  createCsrDashboardServices,
  createDefaultDashboardServices,
} from '../dashboard/live-services';

beforeEach(() => {
  state.params = {};
  state.reads = [];
  state.catalogScopes = [];
  state.activeTeam = undefined;
  state.user = null;
  state.capabilities = {};
  state.listTasks.mockReset().mockResolvedValue({ tasks: [], total: 0 });
  state.listSessions.mockReset().mockResolvedValue({ items: [], total: 0 });
  state.listDrafts.mockReset().mockResolvedValue({ items: [] });
  state.listAgents.mockReset().mockResolvedValue({ items: [] });
  state.setSearchParams.mockReset();
  state.selectTeam.mockReset().mockReturnValue(false);
});

afterEach(() => vi.restoreAllMocks());

/** Builds services in a root and runs every read they registered, as the router would. */
async function readAll(build: () => unknown) {
  createRoot(dispose => {
    build();
    return dispose;
  });
  await Promise.all(state.reads.map(read => read()));
}

describe('dashboard live services', () => {
  it('wta_areq9_dashboard_scope_comes_from_the_url_for_every_read', async () => {
    state.params = { org_id: 'org-7', project_id: 'proj-9' };
    await readAll(createDefaultDashboardServices);
    expect(state.listSessions).toHaveBeenCalledWith({
      perPage: 50,
      tenantId: 'org-7',
      projectId: 'proj-9',
    });
    expect(state.listDrafts).toHaveBeenCalledWith({ tenantId: 'org-7', projectId: 'proj-9' });
    expect(state.catalogScopes[0]?.()).toEqual({ tenantId: 'org-7', projectId: 'proj-9' });
  });

  it('wta_areq9_dashboard_an_isolated_test_tenant_skips_the_tasks_read', async () => {
    state.params = { org_id: 'org-7' };
    await readAll(createDefaultDashboardServices);
    expect(state.listTasks).not.toHaveBeenCalled();
  });

  it('wta_areq9_dashboard_without_a_scope_reads_unscoped_and_lists_tasks', async () => {
    await readAll(createDefaultDashboardServices);
    expect(state.listTasks).toHaveBeenCalledWith({ limit: 50 });
    expect(state.listSessions).toHaveBeenCalledWith({ perPage: 50 });
    expect(state.listDrafts).toHaveBeenCalledWith({});
    expect(state.catalogScopes[0]?.()).toEqual({});
  });

  it('wta_areq9_dashboard_plugin_inbox_follows_the_capabilities_and_the_viewers_tenant', () => {
    let services: ReturnType<typeof createDefaultDashboardServices> | undefined;
    state.capabilities = {
      experimentalPlugins: true,
      pluginInboxUrl: '/custom/inbox',
    };
    state.user = { tenantId: 'tenant-1', orgId: 'org-1' };
    createRoot(dispose => {
      services = createDefaultDashboardServices();
      dispose();
    });
    const plugin = services!.pluginInbox!;
    expect(plugin.enabled()).toBe(true);
    expect(plugin.inboxUrl()).toBe('/custom/inbox');
    expect(plugin.eventsUrl()).toBe('/api/v1/plugin/events');
    expect(plugin.tenant()).toBe('tenant-1');
    state.capabilities = {};
    expect(plugin.enabled()).toBe(false);
  });

  it('wta_areq9_dashboard_the_team_aware_variant_scopes_tasks_and_sessions_by_the_active_team', async () => {
    state.activeTeam = 'team-research';
    await readAll(createCsrDashboardServices);
    expect(state.listTasks).toHaveBeenCalledWith({ limit: 50, activeTeam: 'team-research' });
    expect(state.listSessions).toHaveBeenCalledWith({ perPage: 50, activeTeam: 'team-research' });
    // Drafts are scoped by org and project, not by team.
    expect(state.listDrafts).toHaveBeenCalledWith({});
  });

  it('wta_areq9_dashboard_selecting_a_team_updates_the_url_only_for_a_live_membership', () => {
    let services: ReturnType<typeof createCsrDashboardServices> | undefined;
    createRoot(dispose => {
      services = createCsrDashboardServices();
      dispose();
    });
    state.selectTeam.mockReturnValue(false);
    services!.teams!.select('team-unknown');
    expect(state.setSearchParams).not.toHaveBeenCalled();
    state.selectTeam.mockReturnValue(true);
    services!.teams!.select('team-research');
    expect(state.setSearchParams).toHaveBeenCalledWith({ team: 'team-research' });
  });
});
