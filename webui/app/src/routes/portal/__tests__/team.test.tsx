/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M5: Team Management Page Tests
 *
 * Tests that the team route component renders the expected tabs, tables,
 * and invite controls.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

// Mock @solidjs/meta
vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// Mock api client
vi.mock('~/lib/api', () => ({
  apiClient: {
    listMembers: vi.fn(),
    changeMemberRole: vi.fn(),
    removeMember: vi.fn(),
    listInvitations: vi.fn(),
    sendInvitation: vi.fn(),
    revokeInvitation: vi.fn(),
  },
}));

// Mock PlatformOnly to always show children
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

import TeamRoute from '../team';

describe('M5: Team Management Page', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Members tab (default)
  // ===========================================================================
  describe('Members tab', () => {
    it('renders by default with table headers', () => {
      render(() => <TeamRoute />);

      // Tab should be active
      const membersTab = screen.getByText('Members');
      expect(membersTab).toBeTruthy();

      // Table headers
      expect(screen.getByText('Name')).toBeTruthy();
      expect(screen.getByText('Email')).toBeTruthy();
      expect(screen.getByText('Role')).toBeTruthy();
      expect(screen.getByText('Joined')).toBeTruthy();
      expect(screen.getByText('Actions')).toBeTruthy();
    });

    it('renders member data', () => {
      render(() => <TeamRoute />);

      expect(screen.getByText('Alice Admin')).toBeTruthy();
      expect(screen.getByText('admin@example.com')).toBeTruthy();
      expect(screen.getByText('Bob Operator')).toBeTruthy();
    });

    it('shows seat count summary', () => {
      render(() => <TeamRoute />);

      expect(screen.getByText('3 / 10 seats')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Invitations tab
  // ===========================================================================
  describe('Invitations tab', () => {
    it('shows invitations table when clicked', async () => {
      render(() => <TeamRoute />);

      const invitationsTab = screen.getByText('Invitations');
      await fireEvent.click(invitationsTab);

      // Invitation table headers
      expect(screen.getByText('Sent Date')).toBeTruthy();
      // Invitation data
      expect(screen.getByText('newuser@example.com')).toBeTruthy();
    });

    it('shows invite button for admin', async () => {
      render(() => <TeamRoute />);

      const invitationsTab = screen.getByText('Invitations');
      await fireEvent.click(invitationsTab);

      const inviteBtn = screen.getByText('Invite Member');
      expect(inviteBtn).toBeTruthy();
    });
  });
});
