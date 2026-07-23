/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org-Team OT7: first-class Team-Management route-shell gating test.
 *
 * Exercises the thin `portal/team-management` shell + its `PlatformOnly`
 * `feature="teams"` guard. With the `teams` capability ON the shell renders the
 * real `TeamManagementPage` (through the `@agent-harbor/platform-contract/team`
 * seam, aliased to the platform submodule in vitest.config.ts) and loads teams
 * for the resolved org; with the capability OFF the guard renders the OSS upgrade
 * stub instead and the page is never mounted (no API call).
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, waitFor } from '@solidjs/testing-library';
import type { PlatformCapabilities, PlatformUser } from '~/contexts/PlatformContext';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

const listTeams = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    listTeams: (...a: unknown[]) => listTeams(...a),
  },
}));

// The real PlatformOnly guard is exercised; only the context source is mocked so
// the test can flip the `teams` capability on/off per case.
let capabilities: PlatformCapabilities;
let user: PlatformUser | null;
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    capabilities: () => capabilities,
    user: () => user,
  }),
}));

import TeamManagementRoute from '../../portal/team-management';

function withTeams(on: boolean): PlatformCapabilities {
  return {
    mode: 'hosted',
    auth: true,
    billing: false,
    teams: on,
    managedExecutors: false,
  } as PlatformCapabilities;
}

describe('verify_team_management_route_gated_by_capability', () => {
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('renders the management page and loads teams when the `teams` capability is on', async () => {
    capabilities = withTeams(true);
    user = { id: 'u-1', email: 'admin@example.com', orgId: 'org-1', orgRole: 'owner' };
    listTeams.mockResolvedValue([
      { id: 't-1', name: 'Platform Team', slug: 'platform-team', status: 'active', memberCount: 2 },
    ]);

    render(() => <TeamManagementRoute />);

    await waitFor(() => expect(screen.getByTestId('team-management-page')).toBeTruthy());
    expect(listTeams).toHaveBeenCalledWith('org-1');
    expect(screen.getByText('Platform Team')).toBeTruthy();
  });

  it('renders the OSS upgrade stub and never mounts the page when the capability is off', async () => {
    capabilities = withTeams(false);
    user = { id: 'u-1', email: 'admin@example.com', orgId: 'org-1', orgRole: 'owner' };
    listTeams.mockResolvedValue([]);

    render(() => <TeamManagementRoute />);

    expect(screen.getByText('This feature requires Agent Harbor Platform')).toBeTruthy();
    // The gated page is never mounted, so its team-loading call is not made.
    expect(screen.queryByTestId('team-management-page')).toBeNull();
    expect(listTeams).not.toHaveBeenCalled();
  });
});
