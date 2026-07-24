/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Org-Team OT7: first-class Team-Management PAGE component test.
 *
 * Drives the commercial `TeamManagementPage` (imported through the
 * `@agent-harbor/platform-contract/team` seam, aliased to the platform submodule
 * in vitest.config.ts) against a fake `TeamManagementApi`, exercising the four
 * expanded-team flows the OT7 surface adds on top of team CRUD + the member
 * roster:
 *   1. add an EXISTING org member via the searchable picker,
 *   2. INVITE a brand-new person by email (org + team in one step),
 *   3. MOVE a workspace into the team,
 *   4. ENROLL then REVOKE an executor for the team.
 * Each asserts the right api call AND that the dependent roster/list refreshes.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, waitFor, fireEvent } from '@solidjs/testing-library';
import { TeamManagementPage } from '@agent-harbor/platform-contract/team';
import type { TeamManagementApi } from '@agent-harbor/platform-contract/team';

const ORG = 'org-1';
const TEAM = {
  id: 't-1',
  name: 'Platform Team',
  slug: 'platform-team',
  status: 'active',
  memberCount: 1,
};

/**
 * Builds a fake `TeamManagementApi` backed by mutable fixtures + `vi.fn()` spies.
 * `listTeamMembers` / `listWorkspaces` read live arrays so a mutation performed
 * by an action is observable on the next (refreshing) read.
 */
function makeApi() {
  const teamMembers = [
    { userId: 'u-owner', email: 'owner@example.com', name: 'Owner', role: 'team_admin' },
  ];
  const orgMembers = [
    { userId: 'u-owner', email: 'owner@example.com', name: 'Owner', role: 'owner' },
    { userId: 'u-alice', email: 'alice@example.com', name: 'Alice', role: 'operator' },
    { userId: 'u-bob', email: 'bob@example.com', name: 'Bob', role: 'operator' },
  ];

  const listTeamMembers = vi.fn(async () => [...teamMembers]);
  const listMembers = vi.fn(async () => [...orgMembers]);
  const listWorkspaces = vi.fn(async () => [{ id: 'w-1', name: 'Backend', slug: 'backend' }]);
  const listExecutors = vi.fn(async () => [
    { id: 'e-1', name: null, machineClass: 'std-4', region: 'us-east-1', status: 'running' },
  ]);
  const addTeamMember = vi.fn(
    async (_o: string, _t: string, data: { userId: string; role?: string }) => {
      const src = orgMembers.find(m => m.userId === data.userId)!;
      teamMembers.push({
        userId: src.userId,
        email: src.email,
        name: src.name,
        role: data.role ?? 'member',
      });
      return teamMembers[teamMembers.length - 1];
    },
  );
  const inviteToTeam = vi.fn(async () => ({ id: 'inv-1' }));
  const moveWorkspace = vi.fn(async () => undefined);
  const enrollTeamExecutor = vi.fn(async () => undefined);
  const revokeTeamExecutor = vi.fn(async () => undefined);

  const api: TeamManagementApi = {
    listTeams: vi.fn(async () => [{ ...TEAM }]),
    createTeam: vi.fn(),
    renameTeam: vi.fn(),
    deleteTeam: vi.fn(),
    listTeamMembers,
    addTeamMember,
    changeTeamMemberRole: vi.fn(),
    removeTeamMember: vi.fn(),
    listMembers,
    inviteToTeam,
    listExecutors,
    enrollTeamExecutor,
    revokeTeamExecutor,
    listWorkspaces,
    moveWorkspace,
  } as unknown as TeamManagementApi;

  return {
    api,
    spies: {
      listTeamMembers,
      listMembers,
      listWorkspaces,
      listExecutors,
      addTeamMember,
      inviteToTeam,
      moveWorkspace,
      enrollTeamExecutor,
      revokeTeamExecutor,
    },
  };
}

/** Renders the page and expands the (only) team so its panel is mounted. */
async function renderExpanded() {
  const { api, spies } = makeApi();
  render(() => <TeamManagementPage api={api} orgId={ORG} />);
  await waitFor(() => expect(screen.getByTestId('team-row')).toBeTruthy());
  fireEvent.click(screen.getByTestId('team-row'));
  // The panel loads members, then the org roster, workspaces, executors.
  await waitFor(() => expect(screen.getByTestId('add-member')).toBeTruthy());
  await waitFor(() => expect(spies.listMembers).toHaveBeenCalledWith(ORG));
  await waitFor(() => expect(spies.listWorkspaces).toHaveBeenCalled());
  await waitFor(() => expect(spies.listExecutors).toHaveBeenCalledWith(ORG));
  return spies;
}

describe('verify_team_management_page_expanded_flows', () => {
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('adds an existing org member through the searchable picker and refreshes the roster', async () => {
    const spies = await renderExpanded();
    // Owner is already on the team → only Alice/Bob are candidates. Narrow to Alice.
    fireEvent.input(screen.getByTestId('member-search-input'), { target: { value: 'alice' } });
    await waitFor(() => {
      const buttons = screen.getAllByTestId('picker-add-button');
      expect(buttons.length).toBe(1);
    });
    const roLen = spies.listTeamMembers.mock.calls.length;
    fireEvent.click(screen.getByTestId('picker-add-button'));

    await waitFor(() =>
      expect(spies.addTeamMember).toHaveBeenCalledWith(ORG, TEAM.id, {
        userId: 'u-alice',
        role: 'member',
      }),
    );
    // Roster refreshed (listTeamMembers re-fetched after the add).
    await waitFor(() => expect(spies.listTeamMembers.mock.calls.length).toBeGreaterThan(roLen));
  });

  it('invites a brand-new person by email into the org and the team', async () => {
    const spies = await renderExpanded();
    fireEvent.input(screen.getByTestId('member-search-input'), {
      target: { value: 'newhire@example.com' },
    });
    await waitFor(() => expect(screen.getByTestId('invite-by-email-button')).toBeTruthy());
    fireEvent.click(screen.getByTestId('invite-by-email-button'));

    await waitFor(() =>
      expect(spies.inviteToTeam).toHaveBeenCalledWith(ORG, TEAM.id, {
        email: 'newhire@example.com',
        role: 'operator',
        teamRole: 'member',
      }),
    );
    await waitFor(() => expect(screen.getByTestId('invite-notice')).toBeTruthy());
  });

  it('moves a workspace into the team and refreshes the workspace list', async () => {
    const spies = await renderExpanded();
    const wsCallsBefore = spies.listWorkspaces.mock.calls.length;
    fireEvent.click(screen.getByTestId('move-workspace-here-button'));

    await waitFor(() =>
      expect(spies.moveWorkspace).toHaveBeenCalledWith(ORG, 'w-1', { teamId: TEAM.id }),
    );
    // Workspace list refreshed after the move.
    await waitFor(() =>
      expect(spies.listWorkspaces.mock.calls.length).toBeGreaterThan(wsCallsBefore),
    );
    // The optimistic "in this team" badge appears.
    await waitFor(() => expect(screen.getByTestId('workspace-in-team-badge')).toBeTruthy());
  });

  it('enrolls then revokes an executor for the team', async () => {
    const spies = await renderExpanded();
    fireEvent.click(screen.getByTestId('enroll-executor-button'));
    await waitFor(() => expect(spies.enrollTeamExecutor).toHaveBeenCalledWith(ORG, TEAM.id, 'e-1'));
    await waitFor(() => expect(screen.getByTestId('executor-enrolled-badge')).toBeTruthy());

    fireEvent.click(screen.getByTestId('revoke-executor-button'));
    await waitFor(() => expect(spies.revokeTeamExecutor).toHaveBeenCalledWith(ORG, TEAM.id, 'e-1'));
  });
});
