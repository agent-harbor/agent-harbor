/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Team Management Page (M5)
 *
 * Two-tab layout: Members and Invitations. Admins can change roles,
 * remove members, send invitations, and revoke pending invitations.
 */

import { createSignal, For, Show } from 'solid-js';
import { Title } from '@solidjs/meta';
import { PlatformOnly } from '~/components/platform/PlatformOnly';
import {
  getRoleLabel,
  getRoleBadgeColor,
  canChangeRole,
  canRemoveMember,
  canInvite,
  formatMemberCount,
  isAtSeatLimit,
  validateInviteEmail,
  type TeamTab,
  type MemberRole,
} from '@agent-harbor/platform/src/viewmodel/team-vm';
import { apiClient } from '~/lib/api';
import type { OrgMember, Invitation } from '~/lib/api';

// =============================================================================
// Mock data — will be replaced with real API calls once org context is wired
// =============================================================================

const MOCK_CURRENT_USER_ID = 'user-1';
const MOCK_CURRENT_USER_ROLE: MemberRole = 'admin';
const MOCK_ORG_ID = 'org-1';
const MOCK_SEAT_LIMIT: number | null = 10;

const INITIAL_MEMBERS: OrgMember[] = [
  {
    userId: 'user-1',
    email: 'admin@example.com',
    name: 'Alice Admin',
    role: 'admin',
    joinedAt: '2025-01-15T10:00:00Z',
  },
  {
    userId: 'user-2',
    email: 'operator@example.com',
    name: 'Bob Operator',
    role: 'operator',
    joinedAt: '2025-02-20T14:30:00Z',
  },
  {
    userId: 'user-3',
    email: 'viewer@example.com',
    name: 'Carol Viewer',
    role: 'viewer',
    joinedAt: '2025-03-10T09:15:00Z',
  },
];

const INITIAL_INVITATIONS: Invitation[] = [
  {
    id: 'inv-1',
    email: 'newuser@example.com',
    role: 'operator',
    invitedBy: 'Alice Admin',
    expiresAt: '2025-05-01T00:00:00Z',
    createdAt: '2025-04-01T12:00:00Z',
  },
];

// =============================================================================
// Helpers
// =============================================================================

function formatDate(iso: string): string {
  try {
    return new Date(iso).toLocaleDateString('en-US', {
      year: 'numeric',
      month: 'short',
      day: 'numeric',
    });
  } catch {
    return iso;
  }
}

function badgeClasses(color: string): string {
  switch (color) {
    case 'cyan':
      return 'bg-cyan-900/40 text-cyan-400 border-cyan-700';
    case 'yellow':
      return 'bg-yellow-900/40 text-yellow-400 border-yellow-700';
    default:
      return 'bg-surface-hover text-secondary border-default';
  }
}

// =============================================================================
// Component
// =============================================================================

export default function TeamRoute() {
  const [activeTab, setActiveTab] = createSignal<TeamTab>('members');
  const [members, setMembers] = createSignal<OrgMember[]>(INITIAL_MEMBERS);
  const [invitations, setInvitations] = createSignal<Invitation[]>(INITIAL_INVITATIONS);

  // Invite modal state
  const [showInviteModal, setShowInviteModal] = createSignal(false);
  const [inviteEmail, setInviteEmail] = createSignal('');
  const [inviteRole, setInviteRole] = createSignal<MemberRole>('viewer');
  const [inviteError, setInviteError] = createSignal('');
  const [inviteSubmitting, setInviteSubmitting] = createSignal(false);

  // Action feedback
  const [actionError, setActionError] = createSignal('');

  const currentUserId = () => MOCK_CURRENT_USER_ID;
  const currentUserRole = () => MOCK_CURRENT_USER_ROLE;
  const seatLimit = () => MOCK_SEAT_LIMIT;

  const atLimit = () => isAtSeatLimit(members().length, invitations().length, seatLimit());

  // ---------------------------------------------------------------------------
  // Handlers
  // ---------------------------------------------------------------------------

  async function handleChangeRole(userId: string, newRole: MemberRole) {
    setActionError('');
    try {
      await apiClient.changeMemberRole(MOCK_ORG_ID, userId, { role: newRole });
      setMembers(prev => prev.map(m => (m.userId === userId ? { ...m, role: newRole } : m)));
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to change role');
    }
  }

  async function handleRemoveMember(userId: string) {
    setActionError('');
    try {
      await apiClient.removeMember(MOCK_ORG_ID, userId);
      setMembers(prev => prev.filter(m => m.userId !== userId));
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to remove member');
    }
  }

  async function handleRevokeInvitation(invitationId: string) {
    setActionError('');
    try {
      await apiClient.revokeInvitation(MOCK_ORG_ID, invitationId);
      setInvitations(prev => prev.filter(i => i.id !== invitationId));
    } catch (err: unknown) {
      setActionError(err instanceof Error ? err.message : 'Failed to revoke invitation');
    }
  }

  async function handleSendInvitation(e: Event) {
    e.preventDefault();
    setInviteError('');

    const emailErr = validateInviteEmail(inviteEmail());
    if (emailErr) {
      setInviteError(emailErr);
      return;
    }

    setInviteSubmitting(true);
    try {
      const invitation = await apiClient.sendInvitation(MOCK_ORG_ID, {
        email: inviteEmail(),
        role: inviteRole(),
      });
      setInvitations(prev => [...prev, invitation]);
      setShowInviteModal(false);
      setInviteEmail('');
      setInviteRole('viewer');
    } catch (err: unknown) {
      setInviteError(err instanceof Error ? err.message : 'Failed to send invitation');
    } finally {
      setInviteSubmitting(false);
    }
  }

  // ---------------------------------------------------------------------------
  // Render
  // ---------------------------------------------------------------------------

  return (
    <>
      <Title>Team Management - Agent Harbor</Title>
      <PlatformOnly feature="teams" featureLabel="Team Management">
        <div class="mx-auto max-w-5xl px-4 py-8">
          {/* Header */}
          <div class="mb-6 flex items-center justify-between">
            <div>
              <h1 class="font-mono text-2xl font-bold text-primary">Team Management</h1>
              <p class="mt-1 font-mono text-sm text-secondary">
                {formatMemberCount(members().length, seatLimit())}
              </p>
            </div>
          </div>

          {/* Action error */}
          <Show when={actionError()}>
            <div class="mb-4 rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
              {actionError()}
            </div>
          </Show>

          {/* Tabs */}
          <div class="mb-6 flex gap-1 border-b border-default">
            <button
              type="button"
              class={`px-4 py-2 font-mono text-sm transition-colors ${
                activeTab() === 'members'
                  ? 'border-b-2 border-brand-primary text-brand-primary'
                  : 'text-secondary hover:text-primary'
              }`}
              onClick={() => setActiveTab('members')}
            >
              Members
            </button>
            <button
              type="button"
              class={`px-4 py-2 font-mono text-sm transition-colors ${
                activeTab() === 'invitations'
                  ? 'border-b-2 border-brand-primary text-brand-primary'
                  : 'text-secondary hover:text-primary'
              }`}
              onClick={() => setActiveTab('invitations')}
            >
              Invitations
            </button>
          </div>

          {/* Members Tab */}
          <Show when={activeTab() === 'members'}>
            <div class="rounded-lg border border-default bg-surface-card">
              <table class="w-full">
                <thead>
                  <tr class="border-b border-default">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Name
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Email
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Role
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Joined
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Actions
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={members()}>
                    {member => (
                      <tr class="border-b border-subtle last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-primary">{member.name}</td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">{member.email}</td>
                        <td class="px-4 py-3">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${badgeClasses(getRoleBadgeColor(member.role))}`}
                          >
                            {getRoleLabel(member.role)}
                          </span>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {formatDate(member.joinedAt)}
                        </td>
                        <td class="px-4 py-3">
                          <div class="flex items-center gap-2">
                            <Show
                              when={
                                canChangeRole(currentUserRole()) &&
                                member.userId !== currentUserId()
                              }
                            >
                              <div class="relative">
                                <select
                                  value={member.role}
                                  onChange={e =>
                                    handleChangeRole(
                                      member.userId,
                                      e.currentTarget.value as MemberRole,
                                    )
                                  }
                                  class="appearance-none cursor-pointer rounded border border-default bg-surface-overlay px-2 py-1 pr-6 font-mono text-xs text-primary focus:border-brand-primary focus:outline-none"
                                >
                                  <option value="admin">Admin</option>
                                  <option value="operator">Operator</option>
                                  <option value="viewer">Viewer</option>
                                </select>
                                <svg
                                  class="pointer-events-none absolute right-1 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                                  fill="none"
                                  stroke="currentColor"
                                  viewBox="0 0 24 24"
                                  aria-hidden="true"
                                >
                                  <path
                                    stroke-linecap="round"
                                    stroke-linejoin="round"
                                    stroke-width="2"
                                    d="M19 9l-7 7-7-7"
                                  />
                                </svg>
                              </div>
                            </Show>
                            <Show
                              when={canRemoveMember(
                                currentUserRole(),
                                member.userId,
                                currentUserId(),
                              )}
                            >
                              <button
                                type="button"
                                onClick={() => handleRemoveMember(member.userId)}
                                class="rounded px-2 py-1 font-mono text-xs text-status-error transition-colors hover:bg-red-900/30"
                              >
                                Remove
                              </button>
                            </Show>
                          </div>
                        </td>
                      </tr>
                    )}
                  </For>
                </tbody>
              </table>
            </div>
          </Show>

          {/* Invitations Tab */}
          <Show when={activeTab() === 'invitations'}>
            <div class="mb-4 flex items-center justify-between">
              <Show when={atLimit()}>
                <p class="font-mono text-sm text-status-warning">
                  Seat limit reached. Remove a member or revoke an invitation to invite more.
                </p>
              </Show>
              <div class="ml-auto">
                <Show when={canInvite(currentUserRole())}>
                  <button
                    type="button"
                    disabled={atLimit()}
                    onClick={() => setShowInviteModal(true)}
                    class="rounded-md bg-brand-primary px-4 py-2 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover disabled:opacity-50"
                  >
                    Invite Member
                  </button>
                </Show>
              </div>
            </div>

            <div class="rounded-lg border border-default bg-surface-card">
              <table class="w-full">
                <thead>
                  <tr class="border-b border-default">
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Email
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Role
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Sent Date
                    </th>
                    <th class="px-4 py-3 text-left font-mono text-xs font-semibold uppercase text-secondary">
                      Actions
                    </th>
                  </tr>
                </thead>
                <tbody>
                  <For each={invitations()}>
                    {invitation => (
                      <tr class="border-b border-subtle last:border-0">
                        <td class="px-4 py-3 font-mono text-sm text-primary">{invitation.email}</td>
                        <td class="px-4 py-3">
                          <span
                            class={`inline-block rounded border px-2 py-0.5 font-mono text-xs ${badgeClasses(getRoleBadgeColor(invitation.role as MemberRole))}`}
                          >
                            {getRoleLabel(invitation.role as MemberRole)}
                          </span>
                        </td>
                        <td class="px-4 py-3 font-mono text-sm text-secondary">
                          {formatDate(invitation.createdAt)}
                        </td>
                        <td class="px-4 py-3">
                          <Show when={canInvite(currentUserRole())}>
                            <button
                              type="button"
                              onClick={() => handleRevokeInvitation(invitation.id)}
                              class="rounded px-2 py-1 font-mono text-xs text-status-error transition-colors hover:bg-red-900/30"
                            >
                              Revoke
                            </button>
                          </Show>
                        </td>
                      </tr>
                    )}
                  </For>
                  <Show when={invitations().length === 0}>
                    <tr>
                      <td colspan="4" class="px-4 py-8 text-center font-mono text-sm text-muted">
                        No pending invitations
                      </td>
                    </tr>
                  </Show>
                </tbody>
              </table>
            </div>
          </Show>

          {/* Invite Modal */}
          <Show when={showInviteModal()}>
            <div class="fixed inset-0 z-50 flex items-center justify-center bg-black/60">
              <div class="w-full max-w-md rounded-lg border border-default bg-surface-card p-6">
                <h2 class="mb-4 font-mono text-lg font-bold text-primary">Invite Member</h2>

                <form onSubmit={handleSendInvitation} class="space-y-4">
                  <Show when={inviteError()}>
                    <div class="rounded-md border border-red-800 bg-red-900/20 px-4 py-3 text-sm text-status-error">
                      {inviteError()}
                    </div>
                  </Show>

                  <div>
                    <label for="invite-email" class="mb-1.5 block font-mono text-sm text-primary">
                      Email
                    </label>
                    <input
                      id="invite-email"
                      type="email"
                      value={inviteEmail()}
                      onInput={e => setInviteEmail(e.currentTarget.value)}
                      placeholder="colleague@example.com"
                      class="w-full rounded-md border border-default bg-surface-overlay px-3 py-2 font-mono text-sm text-primary placeholder-muted focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                    />
                  </div>

                  <div>
                    <label for="invite-role" class="mb-1.5 block font-mono text-sm text-primary">
                      Role
                    </label>
                    <div class="relative">
                      <select
                        id="invite-role"
                        value={inviteRole()}
                        onChange={e => setInviteRole(e.currentTarget.value as MemberRole)}
                        class="appearance-none cursor-pointer w-full rounded-md border border-default bg-surface-overlay px-3 py-2 pr-8 font-mono text-sm text-primary focus:border-brand-primary focus:outline-none focus:ring-1 focus:ring-brand-primary"
                      >
                        <option value="admin">Admin</option>
                        <option value="operator">Operator</option>
                        <option value="viewer">Viewer</option>
                      </select>
                      <svg
                        class="pointer-events-none absolute right-2.5 top-1/2 -translate-y-1/2 h-3.5 w-3.5 text-muted"
                        fill="none"
                        stroke="currentColor"
                        viewBox="0 0 24 24"
                        aria-hidden="true"
                      >
                        <path
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          stroke-width="2"
                          d="M19 9l-7 7-7-7"
                        />
                      </svg>
                    </div>
                  </div>

                  <div class="flex justify-end gap-3">
                    <button
                      type="button"
                      onClick={() => {
                        setShowInviteModal(false);
                        setInviteError('');
                      }}
                      class="rounded-md border border-default px-4 py-2 font-mono text-sm text-secondary transition-colors hover:text-primary"
                    >
                      Cancel
                    </button>
                    <button
                      type="submit"
                      disabled={inviteSubmitting()}
                      class="rounded-md bg-brand-primary px-4 py-2 font-mono text-sm font-semibold text-inverse transition-colors hover:bg-brand-hover disabled:opacity-50"
                    >
                      {inviteSubmitting() ? 'Sending...' : 'Send Invitation'}
                    </button>
                  </div>
                </form>
              </div>
            </div>
          </Show>
        </div>
      </PlatformOnly>
    </>
  );
}
