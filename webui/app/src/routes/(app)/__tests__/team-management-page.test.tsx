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
 * The reads (`listTeamMembers` / `listOrgWorkspaces` / `listTeamExecutors`) return
 * live state so an action's mutation is observable on the next (refreshing) read —
 * exercising the REAL assignment/enrollment surface, not optimistic tracking.
 *
 * Fixtures for the read-side state:
 *   - workspace `w-1` (Backend) is org-level; `w-2` (Infra) is ALREADY assigned to
 *     this team → its "in this team" badge must come from the fetched `teamId`.
 *   - executor `e-1` (std-4) is NOT enrolled; `e-2` (gpu-1) is org-enrolled
 *     (shared) → its "org-shared" badge must come from the fetched scope.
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
  // Live workspace assignment: w-2 starts in this team, w-1 at org-level.
  const workspaces: Array<{ id: string; name: string; teamId: string | null }> = [
    { id: 'w-1', name: 'Backend', teamId: null },
    { id: 'w-2', name: 'Infra', teamId: TEAM.id },
  ];
  // Live per-team executor enrollment scope (id → scope). e-2 is org-shared.
  let teamEnrollment: Record<string, 'org' | 'team'> = { 'e-2': 'org' };

  const listTeamMembers = vi.fn(async () => [...teamMembers]);
  const listMembers = vi.fn(async () => [...orgMembers]);
  const listOrgWorkspaces = vi.fn(async () => workspaces.map(w => ({ ...w })));
  const listExecutors = vi.fn(async () => [
    { id: 'e-1', name: null, machineClass: 'std-4', region: 'us-east-1', status: 'running' },
    { id: 'e-2', name: null, machineClass: 'gpu-1', region: 'us-east-1', status: 'running' },
  ]);
  const listTeamExecutors = vi.fn(async () =>
    Object.entries(teamEnrollment).map(([id, scope]) => ({ id, scope })),
  );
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
  const moveWorkspace = vi.fn(
    async (_o: string, workspaceId: string, data: { teamId?: string | null }) => {
      const ws = workspaces.find(w => w.id === workspaceId)!;
      ws.teamId = data.teamId ?? null;
    },
  );
  const enrollTeamExecutor = vi.fn(async (_o: string, _t: string, executorId: string) => {
    teamEnrollment[executorId] = 'team';
  });
  const revokeTeamExecutor = vi.fn(async (_o: string, _t: string, executorId: string) => {
    teamEnrollment = Object.fromEntries(
      Object.entries(teamEnrollment).filter(([id]) => id !== executorId),
    );
  });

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
    listTeamExecutors,
    enrollTeamExecutor,
    revokeTeamExecutor,
    listOrgWorkspaces,
    moveWorkspace,
  } as unknown as TeamManagementApi;

  return {
    api,
    spies: {
      listTeamMembers,
      listMembers,
      listOrgWorkspaces,
      listExecutors,
      listTeamExecutors,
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
  await waitFor(() => expect(spies.listOrgWorkspaces).toHaveBeenCalledWith(ORG));
  await waitFor(() => expect(spies.listExecutors).toHaveBeenCalledWith(ORG));
  await waitFor(() => expect(spies.listTeamExecutors).toHaveBeenCalledWith(ORG, TEAM.id));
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

  it('renders REAL assignment + enrollment state from the fetched reads', async () => {
    await renderExpanded();
    // w-2 is assigned to this team in the fixture → its "in this team" badge is
    // rendered from the fetched `teamId`, before any action (not optimistic).
    await waitFor(() => expect(screen.getAllByTestId('workspace-in-team-badge').length).toBe(1));
    // e-2 is org-enrolled → "org-shared"; e-1 is not enrolled → "not enrolled".
    await waitFor(() => expect(screen.getByTestId('executor-org-shared-badge')).toBeTruthy());
    expect(screen.getByTestId('executor-not-enrolled-badge')).toBeTruthy();
    // The org-shared executor's enroll/revoke are both disabled (managed at org level).
    expect((screen.getByLabelText('Enroll gpu-1') as HTMLButtonElement).disabled).toBe(true);
    expect((screen.getByLabelText('Revoke gpu-1') as HTMLButtonElement).disabled).toBe(true);
  });

  it('moves a workspace into the team and reflects the REAL new assignment', async () => {
    const spies = await renderExpanded();
    const wsCallsBefore = spies.listOrgWorkspaces.mock.calls.length;
    // Only w-2 is in this team initially.
    expect(screen.getAllByTestId('workspace-in-team-badge').length).toBe(1);
    // Move the org-level workspace (Backend / w-1) into the team.
    fireEvent.click(screen.getByLabelText('Move Backend to this team'));

    await waitFor(() =>
      expect(spies.moveWorkspace).toHaveBeenCalledWith(ORG, 'w-1', { teamId: TEAM.id }),
    );
    // Workspace list refreshed after the move.
    await waitFor(() =>
      expect(spies.listOrgWorkspaces.mock.calls.length).toBeGreaterThan(wsCallsBefore),
    );
    // Now BOTH workspaces show "in this team" — from the refreshed REAL teamId.
    await waitFor(() => expect(screen.getAllByTestId('workspace-in-team-badge').length).toBe(2));
  });

  it('enrolls then revokes an executor and reflects the REAL scope', async () => {
    const spies = await renderExpanded();
    // e-1 starts NOT enrolled.
    expect(screen.getByTestId('executor-not-enrolled-badge')).toBeTruthy();
    fireEvent.click(screen.getByLabelText('Enroll std-4'));
    await waitFor(() => expect(spies.enrollTeamExecutor).toHaveBeenCalledWith(ORG, TEAM.id, 'e-1'));
    // The enrolled badge appears from the refreshed `listTeamExecutors` scope.
    await waitFor(() => expect(screen.getByTestId('executor-enrolled-badge')).toBeTruthy());

    fireEvent.click(screen.getByLabelText('Revoke std-4'));
    await waitFor(() => expect(spies.revokeTeamExecutor).toHaveBeenCalledWith(ORG, TEAM.id, 'e-1'));
    // After revoke, e-1 is back to not-enrolled (real refreshed state); the only
    // remaining scoped executor is the org-shared e-2.
    await waitFor(() => expect(screen.queryByTestId('executor-enrolled-badge')).toBeNull());
  });
});
