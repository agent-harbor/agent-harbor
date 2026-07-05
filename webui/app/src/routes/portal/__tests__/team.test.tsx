/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5: Team Management Page (route shell) tests.
 *
 * Exercises the thin route shell + the real `TeamPage` rendered through the
 * `@agent-harbor/platform-contract/team` seam (aliased to the platform submodule
 * in vitest.config.ts). The shell resolves the org context from the platform
 * context and injects the `apiClient`; here both are mocked so the test drives
 * the genuine load → render → tab-switch flow without a backend.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';
import type { OrgMember, Invitation } from '@agent-harbor/rest-client';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// PlatformOnly always shows children (the `teams` capability is assumed on here).
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

// The shell reads the org context from usePlatform().user(). Use an owner so
// the route-shell invitations case exercises the invite-capable UI path; the
// platform team viewmodel separately covers legacy admin denial.
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    user: () => ({ id: 'u-1', email: 'admin@example.com', orgId: 'org-1', orgRole: 'owner' }),
  }),
}));

const listMembers = vi.fn();
const listInvitations = vi.fn();
const changeMemberRole = vi.fn();
const removeMember = vi.fn();
const sendInvitation = vi.fn();
const revokeInvitation = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    listMembers: (...a: unknown[]) => listMembers(...a),
    listInvitations: (...a: unknown[]) => listInvitations(...a),
    changeMemberRole: (...a: unknown[]) => changeMemberRole(...a),
    removeMember: (...a: unknown[]) => removeMember(...a),
    sendInvitation: (...a: unknown[]) => sendInvitation(...a),
    revokeInvitation: (...a: unknown[]) => revokeInvitation(...a),
  },
}));

import TeamRoute from '../team';

const MEMBERS: OrgMember[] = [
  { userId: 'u-1', email: 'admin@example.com', name: 'Alice Admin', role: 'admin', joinedAt: 'x' },
  {
    userId: 'u-2',
    email: 'bob@example.com',
    name: 'Bob Operator',
    role: 'operator',
    joinedAt: 'y',
  },
];
const INVITATIONS: Invitation[] = [
  { id: 'inv-1', email: 'newuser@example.com', role: 'viewer', expiresAt: 'x', createdAt: 'y' },
];

describe('M5: Team Management route shell', () => {
  beforeEach(() => {
    listMembers.mockResolvedValue(MEMBERS);
    listInvitations.mockResolvedValue(INVITATIONS);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('loads members for the resolved org and renders the roster', async () => {
    render(() => <TeamRoute />);

    await waitFor(() => expect(screen.getByText('Alice Admin')).toBeTruthy());
    expect(listMembers).toHaveBeenCalledWith('org-1');
    expect(listInvitations).toHaveBeenCalledWith('org-1');
    expect(screen.getByText('Bob Operator')).toBeTruthy();
    // Header reflects seat usage; no seat limit injected here → unlimited.
    expect(screen.getByTestId('seat-label').textContent).toContain('seats');
  });

  it('switches to the invitations tab and shows the pending invitation + invite button', async () => {
    render(() => <TeamRoute />);
    await waitFor(() => expect(screen.getByText('Alice Admin')).toBeTruthy());

    await fireEvent.click(screen.getByText('Invitations'));

    expect(screen.getByText('Sent Date')).toBeTruthy();
    expect(screen.getByText('newuser@example.com')).toBeTruthy();
    expect(screen.getByTestId('invite-button')).toBeTruthy();
  });
});
