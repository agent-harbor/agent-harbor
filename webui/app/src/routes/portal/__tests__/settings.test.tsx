/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M13: Organization Settings Page (route shell) tests.
 *
 * Exercises the thin route shell + the real `OrgSettingsPage` rendered through
 * the `@agent-harbor/platform-contract/settings` seam (aliased to the platform
 * submodule in vitest.config.ts). The shell resolves the org context from the
 * platform context and injects the `apiClient`; here both are mocked so the test
 * drives the genuine load → render flow (and the deletion-saga status panel)
 * without a backend.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import {
  render,
  screen,
  cleanup,
  fireEvent,
  waitFor,
} from '@solidjs/testing-library';
import type { OrgSettings, OrgDeletionJob } from '@agent-harbor/rest-client';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// PlatformOnly always shows children (the `teams` capability is assumed on here).
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

// The shell reads the org context from usePlatform().user().
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    user: () => ({ id: 'u-1', email: 'owner@example.com', orgId: 'org-1', orgRole: 'owner' }),
  }),
}));

const getOrgSettings = vi.fn();
const updateOrgSettings = vi.fn();
const deleteOrg = vi.fn();
const getOrgDeletionStatus = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    getOrgSettings: (...a: unknown[]) => getOrgSettings(...a),
    updateOrgSettings: (...a: unknown[]) => updateOrgSettings(...a),
    deleteOrg: (...a: unknown[]) => deleteOrg(...a),
    getOrgDeletionStatus: (...a: unknown[]) => getOrgDeletionStatus(...a),
  },
}));

import SettingsRoute from '../settings';

const SETTINGS: OrgSettings = {
  id: 'org-1',
  name: 'Acme Corp',
  slug: 'acme-corp',
  plan: 'team',
  createdAt: '2025-01-15T10:00:00Z',
  defaults: { defaultRegion: 'us-east-1', autoStopMinutes: 30 },
};

const COMPLETED_JOB: OrgDeletionJob = {
  id: 'job-1',
  orgId: 'org-1',
  orgSlug: 'acme-corp',
  state: 'completed',
  pastCutover: true,
  cutoverAt: '2026-04-19T10:05:00Z',
  retainedCategories: ['admin_audit_log', 'usage_ledger', 'invoices'],
  failures: [],
  completed: true,
  completedAt: '2026-04-19T10:06:00Z',
};

describe('M13: Organization Settings route shell', () => {
  beforeEach(() => {
    getOrgSettings.mockResolvedValue(SETTINGS);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  // ===========================================================================
  // Organization Info Section
  // ===========================================================================
  describe('Organization Info section', () => {
    it('loads and renders the org name input', async () => {
      render(() => <SettingsRoute />);
      expect(await screen.findByDisplayValue('Acme Corp')).toBeTruthy();
    });

    it('displays slug as read-only text', async () => {
      render(() => <SettingsRoute />);
      await screen.findByDisplayValue('Acme Corp');
      expect(screen.getByText('acme-corp')).toBeTruthy();
    });

    it('displays plan badge', async () => {
      render(() => <SettingsRoute />);
      await screen.findByDisplayValue('Acme Corp');
      expect(screen.getByText('team')).toBeTruthy();
    });

    it('displays created date', async () => {
      render(() => <SettingsRoute />);
      await screen.findByDisplayValue('Acme Corp');
      expect(screen.getByText('Created on Jan 15, 2025')).toBeTruthy();
    });

    it('hydrates the default-settings fields', async () => {
      render(() => <SettingsRoute />);
      await screen.findByDisplayValue('Acme Corp');
      expect(screen.getByDisplayValue('us-east-1')).toBeTruthy();
      expect(screen.getByDisplayValue('30')).toBeTruthy();
    });

    it('saves name + defaults via the api', async () => {
      updateOrgSettings.mockResolvedValue({ ...SETTINGS, name: 'Acme Renamed' });
      render(() => <SettingsRoute />);
      const nameInput = (await screen.findByDisplayValue('Acme Corp')) as HTMLInputElement;
      fireEvent.input(nameInput, { target: { value: 'Acme Renamed' } });
      fireEvent.click(screen.getByTestId('save-settings-button'));
      await waitFor(() => expect(updateOrgSettings).toHaveBeenCalledTimes(1));
      const [orgId, body] = updateOrgSettings.mock.calls[0] as [string, { name: string }];
      expect(orgId).toBe('org-1');
      expect(body.name).toBe('Acme Renamed');
    });
  });

  // ===========================================================================
  // Danger Zone + deletion saga
  // ===========================================================================
  describe('Danger Zone section', () => {
    it('renders the danger zone with a delete trigger', async () => {
      render(() => <SettingsRoute />);
      await screen.findByDisplayValue('Acme Corp');
      expect(screen.getByTestId('danger-zone')).toBeTruthy();
      expect(screen.getByTestId('delete-org-button')).toBeTruthy();
    });

    it('starts a deletion JOB and shows the saga status (not an instant delete)', async () => {
      deleteOrg.mockResolvedValue(COMPLETED_JOB);
      render(() => <SettingsRoute />);
      await screen.findByDisplayValue('Acme Corp');

      // Open the modal, type the slug to confirm, and start deletion.
      fireEvent.click(screen.getByTestId('delete-org-button'));
      const confirmInput = screen.getByTestId('delete-confirm-input') as HTMLInputElement;
      fireEvent.input(confirmInput, { target: { value: 'acme-corp' } });
      fireEvent.click(screen.getByTestId('delete-confirm-button'));

      await waitFor(() => expect(deleteOrg).toHaveBeenCalledTimes(1));
      const [orgId, conf] = deleteOrg.mock.calls[0] as [string, { confirmSlug: string }];
      expect(orgId).toBe('org-1');
      expect(conf.confirmSlug).toBe('acme-corp');

      // The saga status panel renders the cutover, retained categories, and
      // completion — never "rows disappeared".
      expect(await screen.findByTestId('deletion-status')).toBeTruthy();
      expect(screen.getByTestId('deletion-cutover').textContent).toMatch(/point of no return/i);
      expect(screen.getByTestId('deletion-retained').textContent).toMatch(/Audit log/);
      expect(screen.getByTestId('deletion-complete')).toBeTruthy();
    });
  });
});
