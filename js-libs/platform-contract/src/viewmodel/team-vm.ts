/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Team ViewModel (M5)
 *
 * Pure, framework-free logic for the Team Management page: role labels and
 * permission checks, seat counting + seat-limit display, invite-email
 * validation, and the immutable state machines that back the member list, the
 * invite modal, the role-change confirmation, and the remove-member
 * confirmation. The SolidJS components (`platform/src/team/*`) thread these pure
 * functions through signals; the VM unit tests drive the same functions without
 * a DOM.
 *
 * The rest-client surface is declared structurally as {@link TeamApi} so the VM
 * stays decoupled from the concrete `ApiClient` and is trivially mockable. The
 * async action helpers (`loadTeam`, `applyRoleChange`, `applyRemoveMember`,
 * `submitInvitation`, `revokeInvitation`) are pure with respect to the injected
 * `api`: they take a state snapshot and return the next snapshot, so the view
 * only stores the result in a signal.
 */

// =============================================================================
// Types
// =============================================================================

/** Active tab in the team management page. */
export type TeamTab = 'members' | 'invitations';

/**
 * Organization roles the UI can assign. The backend additionally recognises
 * `owner` and `billing_admin` (see `ChangeRoleRequest` validation in
 * `team_handlers.rs`); those members render fine but the assignment dropdown
 * offers only these three primary roles, mirroring `ASSIGNABLE_ROLES`.
 */
export type MemberRole = 'admin' | 'operator' | 'viewer';

/** The roles offered in the role-selection dropdowns, in display order. */
export const ASSIGNABLE_ROLES: readonly MemberRole[] = ['admin', 'operator', 'viewer'] as const;

/**
 * A member row as rendered by the UI. Mirrors the rest-client `OrgMember`
 * (re-declared structurally so the VM does not import the rest-client and stays
 * decoupled). `name` is nullable because a user may not have set a display name.
 */
export interface TeamMember {
  userId: string;
  email: string;
  name: string | null;
  /** Server role; may be any backend role, not only the assignable subset. */
  role: string;
  joinedAt: string;
}

/** A pending invitation row as rendered by the UI. */
export interface TeamInvitation {
  id: string;
  email: string;
  role: string;
  expiresAt: string;
  createdAt: string;
  /** Raw accept token, only present on a freshly-created invitation. */
  token?: string;
}

// =============================================================================
// Role helpers
// =============================================================================

/** Returns a human-readable label for any backend role. */
export function getRoleLabel(role: string): string {
  switch (role) {
    case 'owner':
      return 'Owner';
    case 'admin':
      return 'Admin';
    case 'billing_admin':
      return 'Billing Admin';
    case 'operator':
      return 'Operator';
    case 'viewer':
      return 'Viewer';
    default:
      return role;
  }
}

/**
 * Returns a Tailwind color-family name for role badges. Owner/admin are the
 * privileged "cyan" family, billing_admin "purple", operator "yellow", and
 * viewer (and any unknown role) the neutral "gray".
 */
export function getRoleBadgeColor(role: string): string {
  switch (role) {
    case 'owner':
    case 'admin':
      return 'cyan';
    case 'billing_admin':
      return 'purple';
    case 'operator':
      return 'yellow';
    default:
      return 'gray';
  }
}

// =============================================================================
// Permission checks
// =============================================================================

/** Whether the current user can change other members' roles. Admins/owners. */
export function canChangeRole(currentUserRole: string): boolean {
  return currentUserRole === 'admin' || currentUserRole === 'owner';
}

/**
 * Whether the current user can remove a target member. Admins/owners only, and
 * never themselves (the backend rejects self-removal with `400`).
 */
export function canRemoveMember(
  currentUserRole: string,
  targetUserId: string,
  currentUserId: string,
): boolean {
  return (
    (currentUserRole === 'admin' || currentUserRole === 'owner') && targetUserId !== currentUserId
  );
}

/** Whether the current user can send invitations. Admins/owners only. */
export function canInvite(currentUserRole: string): boolean {
  return currentUserRole === 'admin' || currentUserRole === 'owner';
}

/**
 * Whether the role-change dropdown should be shown for a given member row.
 * Admins/owners can change everyone EXCEPT themselves (the backend rejects a
 * self role-change with `400 Cannot change your own role`).
 */
export function canChangeRoleFor(
  currentUserRole: string,
  targetUserId: string,
  currentUserId: string,
): boolean {
  return canChangeRole(currentUserRole) && targetUserId !== currentUserId;
}

// =============================================================================
// Seat counting / seat-limit display
// =============================================================================

/**
 * Formats the seat usage for display.
 * @example "3 / 10 seats" or "3 seats (unlimited)"
 */
export function formatMemberCount(count: number, limit: number | null): string {
  if (limit === null) {
    return `${count} seats (unlimited)`;
  }
  return `${count} / ${limit} seats`;
}

/**
 * Whether the organization is at or over its seat limit. Pending invitations
 * count against the limit (a sent invite reserves a seat), matching the
 * backend's send-time guard (`member_count + pending_count >= limit`). Always
 * false when the limit is null (unlimited).
 */
export function isAtSeatLimit(
  memberCount: number,
  pendingCount: number,
  limit: number | null,
): boolean {
  if (limit === null) {
    return false;
  }
  return memberCount + pendingCount >= limit;
}

/** Seats still available, or null when unlimited. Never negative. */
export function remainingSeats(
  memberCount: number,
  pendingCount: number,
  limit: number | null,
): number | null {
  if (limit === null) {
    return null;
  }
  return Math.max(0, limit - memberCount - pendingCount);
}

/** Immutable view-model of the seat-limit display strip. */
export interface SeatLimitDisplay {
  /** Used seats = members + pending invitations. */
  used: number;
  /** The plan seat entitlement, or null when unlimited. */
  limit: number | null;
  /** Seats still available, or null when unlimited. */
  remaining: number | null;
  /** Whether the org is at/over its limit (invites should be blocked). */
  atLimit: boolean;
  /** The pre-formatted "N / M seats" label for the header. */
  label: string;
}

/** Derive the full seat-limit display from the member + pending counts. */
export function seatLimitDisplay(
  memberCount: number,
  pendingCount: number,
  limit: number | null,
): SeatLimitDisplay {
  return {
    used: memberCount + pendingCount,
    limit,
    remaining: remainingSeats(memberCount, pendingCount, limit),
    atLimit: isAtSeatLimit(memberCount, pendingCount, limit),
    label: formatMemberCount(memberCount, limit),
  };
}

// =============================================================================
// Invite validation
// =============================================================================

/**
 * Validates an email address for invitation.
 * @returns Error message string, or null when valid.
 */
export function validateInviteEmail(email: string): string | null {
  if (!email.trim()) {
    return 'Email is required';
  }
  const emailRegex = /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
  if (!emailRegex.test(email)) {
    return 'Please enter a valid email address';
  }
  return null;
}

// =============================================================================
// Rest-client surface (structural)
// =============================================================================

/**
 * Minimal slice of the rest-client the Team Management page needs — declared
 * structurally so the VM and component stay decoupled and trivially mockable.
 * Every method goes over the browser cookie-session + CSRF transport in the
 * real client (`requestWithCookies`).
 */
export interface TeamApi {
  listMembers(orgId: string): Promise<TeamMember[]>;
  changeMemberRole(orgId: string, userId: string, data: { role: string }): Promise<TeamMember>;
  removeMember(orgId: string, userId: string): Promise<void>;
  listInvitations(orgId: string): Promise<TeamInvitation[]>;
  sendInvitation(orgId: string, data: { email: string; role: string }): Promise<TeamInvitation>;
  revokeInvitation(orgId: string, invitationId: string): Promise<void>;
}

/** Extract a user-facing message from an unknown thrown error. */
export function teamErrorMessage(err: unknown, fallback: string): string {
  if (err instanceof Error && err.message) return err.message;
  if (typeof err === 'string' && err.length > 0) return err;
  return fallback;
}

// =============================================================================
// Member-list load state
// =============================================================================

/** Lifecycle of the initial members + invitations load. */
export type TeamLoadStatus = 'loading' | 'loaded' | 'error';

/** Immutable snapshot of the loaded team data. */
export interface TeamData {
  status: TeamLoadStatus;
  members: TeamMember[];
  invitations: TeamInvitation[];
  /** Banner-level load/transport error (empty when none). */
  error: string;
}

/** The initial (loading) team data state. */
export function initialTeamData(): TeamData {
  return { status: 'loading', members: [], invitations: [], error: '' };
}

/**
 * Load the members and pending invitations for an org in parallel. Returns the
 * next {@link TeamData}; on failure the status is `error` and the message is
 * surfaced for a banner. Pure with respect to the injected `api`.
 */
export async function loadTeam(api: TeamApi, orgId: string): Promise<TeamData> {
  try {
    const [members, invitations] = await Promise.all([
      api.listMembers(orgId),
      api.listInvitations(orgId),
    ]);
    return { status: 'loaded', members, invitations, error: '' };
  } catch (err) {
    return {
      status: 'error',
      members: [],
      invitations: [],
      error: teamErrorMessage(err, 'Failed to load the team. Please try again.'),
    };
  }
}

// =============================================================================
// Role-change confirmation state
// =============================================================================

/**
 * Immutable snapshot of an in-flight role change. The view opens the confirm
 * dialog by setting `pending`, then commits via {@link applyRoleChange}.
 */
export interface RoleChangeState {
  /** The member + target role awaiting confirmation, or null when idle. */
  pending: { userId: string; email: string; currentRole: string; nextRole: MemberRole } | null;
  /** Whether the confirmed change is being sent. */
  submitting: boolean;
  /** Banner-level error from the last attempt (empty when none). */
  error: string;
}

/** The initial (idle) role-change state. */
export function initialRoleChangeState(): RoleChangeState {
  return { pending: null, submitting: false, error: '' };
}

/** Result of a committed role change. */
export interface RoleChangeResult {
  /** Updated members list (the changed member reflects its new role). */
  members: TeamMember[];
  /** The next role-change state (idle on success, error carried on failure). */
  state: RoleChangeState;
  /** Whether the change committed successfully. */
  ok: boolean;
}

/**
 * Commit the pending role change against the backend. On success returns the
 * members list with the target member's role updated to the server's echoed
 * value and clears the dialog; on failure keeps the dialog open with the error.
 */
export async function applyRoleChange(
  api: TeamApi,
  orgId: string,
  members: TeamMember[],
  state: RoleChangeState,
): Promise<RoleChangeResult> {
  if (!state.pending) {
    return { members, state, ok: false };
  }
  const { userId, nextRole } = state.pending;
  try {
    const updated = await api.changeMemberRole(orgId, userId, { role: nextRole });
    const nextMembers = members.map(m => (m.userId === userId ? { ...m, role: updated.role } : m));
    return { members: nextMembers, state: initialRoleChangeState(), ok: true };
  } catch (err) {
    return {
      members,
      state: { ...state, submitting: false, error: teamErrorMessage(err, 'Failed to change role') },
      ok: false,
    };
  }
}

// =============================================================================
// Remove-member confirmation state
// =============================================================================

/** Immutable snapshot of an in-flight member removal. */
export interface RemoveMemberState {
  /** The member awaiting removal confirmation, or null when idle. */
  pending: { userId: string; email: string } | null;
  /** Whether the confirmed removal is being sent. */
  submitting: boolean;
  /** Banner-level error from the last attempt (empty when none). */
  error: string;
}

/** The initial (idle) remove-member state. */
export function initialRemoveMemberState(): RemoveMemberState {
  return { pending: null, submitting: false, error: '' };
}

/** Result of a committed member removal. */
export interface RemoveMemberResult {
  members: TeamMember[];
  state: RemoveMemberState;
  ok: boolean;
}

/**
 * Commit the pending member removal. On success drops the member from the list
 * and closes the dialog; on failure keeps the dialog open with the error.
 */
export async function applyRemoveMember(
  api: TeamApi,
  orgId: string,
  members: TeamMember[],
  state: RemoveMemberState,
): Promise<RemoveMemberResult> {
  if (!state.pending) {
    return { members, state, ok: false };
  }
  const { userId } = state.pending;
  try {
    await api.removeMember(orgId, userId);
    const nextMembers = members.filter(m => m.userId !== userId);
    return { members: nextMembers, state: initialRemoveMemberState(), ok: true };
  } catch (err) {
    return {
      members,
      state: {
        ...state,
        submitting: false,
        error: teamErrorMessage(err, 'Failed to remove member'),
      },
      ok: false,
    };
  }
}

// =============================================================================
// Invite-modal state
// =============================================================================

/** Lifecycle of the invite-modal submission. */
export type InviteSubmitStatus = 'idle' | 'submitting';

/** Immutable snapshot of the invite modal. */
export interface InviteModalState {
  open: boolean;
  email: string;
  role: MemberRole;
  status: InviteSubmitStatus;
  /** Field-level email validation error (empty when none). */
  fieldError: string;
  /** Banner-level server/transport error (empty when none). */
  serverError: string;
}

/** The initial (closed) invite-modal state. Default role is the safe `viewer`. */
export function initialInviteModalState(): InviteModalState {
  return {
    open: false,
    email: '',
    role: 'viewer',
    status: 'idle',
    fieldError: '',
    serverError: '',
  };
}

/** Open the invite modal with a fresh, empty form. */
export function openInviteModal(): InviteModalState {
  return { ...initialInviteModalState(), open: true };
}

/** Result of an invite submission. */
export interface InviteSubmitResult {
  invitations: TeamInvitation[];
  state: InviteModalState;
  ok: boolean;
}

/**
 * Validate + send an invitation. Re-validates the email (defence in depth — the
 * UI also disables submit on an empty field) and enforces the seat limit
 * client-side before the call (the backend enforces it authoritatively too). On
 * success appends the created invitation and closes the modal; on failure keeps
 * the modal open with the field- or banner-level error.
 *
 * @param atLimit - whether the org is already at its seat limit (precomputed by
 *   the caller from {@link isAtSeatLimit}); a true value blocks the send.
 */
export async function submitInvitation(
  api: TeamApi,
  orgId: string,
  invitations: TeamInvitation[],
  state: InviteModalState,
  atLimit: boolean,
): Promise<InviteSubmitResult> {
  // Both early-out branches force `status: 'idle'` so the Send button never
  // sticks on "Sending..." when the caller optimistically set it submitting
  // before invoking this function.
  const emailErr = validateInviteEmail(state.email);
  if (emailErr) {
    return {
      invitations,
      state: { ...state, status: 'idle', fieldError: emailErr, serverError: '' },
      ok: false,
    };
  }
  if (atLimit) {
    return {
      invitations,
      state: {
        ...state,
        status: 'idle',
        fieldError: '',
        serverError: 'Seat limit reached. Remove a member or revoke an invitation to invite more.',
      },
      ok: false,
    };
  }
  const sending: InviteModalState = {
    ...state,
    status: 'submitting',
    fieldError: '',
    serverError: '',
  };
  try {
    const invitation = await api.sendInvitation(orgId, { email: state.email, role: state.role });
    return {
      invitations: [...invitations, invitation],
      state: initialInviteModalState(),
      ok: true,
    };
  } catch (err) {
    return {
      invitations,
      state: {
        ...sending,
        status: 'idle',
        serverError: teamErrorMessage(err, 'Failed to send invitation'),
      },
      ok: false,
    };
  }
}

/** Result of a revoke action. */
export interface RevokeResult {
  invitations: TeamInvitation[];
  /** Banner-level error (empty on success). */
  error: string;
  ok: boolean;
}

/**
 * Revoke a pending invitation. On success drops it from the list; on failure
 * returns the unchanged list and an error message.
 */
export async function revokeInvitation(
  api: TeamApi,
  orgId: string,
  invitations: TeamInvitation[],
  invitationId: string,
): Promise<RevokeResult> {
  try {
    await api.revokeInvitation(orgId, invitationId);
    return { invitations: invitations.filter(i => i.id !== invitationId), error: '', ok: true };
  } catch (err) {
    return { invitations, error: teamErrorMessage(err, 'Failed to revoke invitation'), ok: false };
  }
}
