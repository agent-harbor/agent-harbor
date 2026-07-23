/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * First-class TEAM MANAGEMENT ViewModel (Org-Team OT7).
 *
 * Pure, framework-free logic for the commercial team-management page: team-name
 * validation, the client-side slug preview (mirroring the server's `slugify`),
 * team-role labels, and the structural rest-client surface the page injects.
 * The SolidJS component (`platform/src/team/TeamManagementPage.tsx`) threads
 * these pure functions through signals; the VM is trivially unit-testable
 * without a DOM.
 *
 * This is the twin of `org-config-vm` for the first-class `teams` entity — NOT
 * the M5 `team-vm` (which manages the `org_members` roster). The API surface is
 * declared structurally as {@link TeamManagementApi} so the VM stays decoupled
 * from the concrete rest-client `ApiClient` and is easily mocked.
 */

// =============================================================================
// Types (structural mirrors of the rest-client OT7 shapes)
// =============================================================================

/** A first-class team within an org (with its live member count). */
export interface Team {
  id: string;
  name: string;
  slug: string;
  status: string;
  memberCount: number;
}

/** A member of a first-class team (with its team role). */
export interface TeamMemberRecord {
  userId: string;
  email: string;
  name: string | null;
  role: string;
}

/** The assignable team roles, in display order (mirrors `TeamRole`). */
export const TEAM_ROLES = ['team_admin', 'member', 'viewer'] as const;
export type TeamRole = (typeof TEAM_ROLES)[number];

/** A human-readable label for a team role (falls back to the raw string). */
export function teamRoleLabel(role: string): string {
  switch (role) {
    case 'team_admin':
      return 'Team Admin';
    case 'member':
      return 'Member';
    case 'viewer':
      return 'Viewer';
    default:
      return role;
  }
}

/** Whether `role` is one of the assignable team roles. */
export function isAssignableTeamRole(role: string): role is TeamRole {
  return (TEAM_ROLES as readonly string[]).includes(role);
}

/**
 * The rest-client surface the team-management page needs — declared structurally
 * so any object with these methods (the real `ApiClient`, or a test mock) works.
 */
export interface TeamManagementApi {
  listTeams(orgId: string): Promise<Team[]>;
  createTeam(orgId: string, data: { name: string; slug?: string }): Promise<Team>;
  renameTeam(orgId: string, teamId: string, data: { name: string }): Promise<Team>;
  deleteTeam(orgId: string, teamId: string): Promise<void>;
  listTeamMembers(orgId: string, teamId: string): Promise<TeamMemberRecord[]>;
  addTeamMember(
    orgId: string,
    teamId: string,
    data: { userId: string; role?: string },
  ): Promise<TeamMemberRecord>;
  changeTeamMemberRole(
    orgId: string,
    teamId: string,
    userId: string,
    data: { role: string },
  ): Promise<TeamMemberRecord>;
  removeTeamMember(orgId: string, teamId: string, userId: string): Promise<void>;
  moveWorkspace(
    orgId: string,
    workspaceId: string,
    data: { teamId?: string | null },
  ): Promise<void>;
}

// =============================================================================
// Pure helpers
// =============================================================================

/**
 * A conservative URL-safe slug preview — an exact mirror of the server-side
 * `team_management_handlers::slugify` (lowercase, non-alphanumeric runs → single
 * hyphens, trimmed). Rendered next to the name input so the author sees the slug
 * the server will derive before submitting.
 */
export function slugifyPreview(input: string): string {
  let out = '';
  let prevHyphen = false;
  for (const ch of input.trim()) {
    if (/[a-z0-9]/i.test(ch)) {
      out += ch.toLowerCase();
      prevHyphen = false;
    } else if (!prevHyphen && out.length > 0) {
      out += '-';
      prevHyphen = true;
    }
  }
  return out.replace(/-+$/, '');
}

/**
 * Validate a proposed team name. Returns an error string, or `null` when valid.
 * Mirrors the server guard (non-empty after trim, and a derivable slug).
 */
export function validateTeamName(name: string): string | null {
  const trimmed = name.trim();
  if (trimmed.length === 0) {
    return 'Team name must not be empty.';
  }
  if (slugifyPreview(trimmed).length === 0) {
    return 'Team name must contain at least one letter or number.';
  }
  return null;
}
