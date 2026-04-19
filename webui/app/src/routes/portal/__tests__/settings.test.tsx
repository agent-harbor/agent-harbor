/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M13: Organization Settings Page Tests
 *
 * Tests that the settings route component renders the expected org info fields,
 * save button, and danger zone section.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup } from '@solidjs/testing-library';

// Mock @solidjs/meta
vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// Mock api client
vi.mock('~/lib/api', () => ({
  apiClient: {
    getOrgSettings: vi.fn(),
    updateOrgSettings: vi.fn(),
    deleteOrg: vi.fn(),
  },
}));

// Mock PlatformOnly to always show children
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

import SettingsRoute from '../settings';

describe('M13: Organization Settings Page', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Organization Info Section
  // ===========================================================================
  describe('Organization Info section', () => {
    it('renders org name input', () => {
      render(() => <SettingsRoute />);

      const nameInput = screen.getByDisplayValue('Acme Corp');
      expect(nameInput).toBeTruthy();
    });

    it('displays slug as read-only text', () => {
      render(() => <SettingsRoute />);

      expect(screen.getByText('acme-corp')).toBeTruthy();
    });

    it('displays plan badge', () => {
      render(() => <SettingsRoute />);

      expect(screen.getByText('team')).toBeTruthy();
    });

    it('displays created date', () => {
      render(() => <SettingsRoute />);

      expect(screen.getByText('Created on Jan 15, 2025')).toBeTruthy();
    });

    it('renders save button', () => {
      render(() => <SettingsRoute />);

      const saveBtn = screen.getByText('Save');
      expect(saveBtn).toBeTruthy();
    });
  });

  // ===========================================================================
  // Danger Zone
  // ===========================================================================
  describe('Danger Zone section', () => {
    it('renders danger zone heading', () => {
      render(() => <SettingsRoute />);

      expect(screen.getByText('Danger Zone')).toBeTruthy();
    });

    it('renders delete button', () => {
      render(() => <SettingsRoute />);

      const deleteBtn = screen.getByText('Delete Organization');
      expect(deleteBtn).toBeTruthy();
    });
  });
});
