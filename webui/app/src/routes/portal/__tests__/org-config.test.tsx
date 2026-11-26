/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/portal/org-config` (Configuration-System Reform CFG5) route shell tests.
 *
 * Exercises the thin route shell + the real `OrgConfigEditorPage` rendered
 * through the `@agent-harbor/platform-contract/settings` seam (aliased to the
 * platform submodule in vitest.config.ts), like `settings.test.tsx`. The shell
 * resolves the org id from the platform context and the live portal services
 * call the `apiClient`; here both are mocked, so the test pins the wiring (the
 * org id and the optimistic-concurrency version reach the REST calls) and
 * drives the genuine load → edit → save flow without a backend.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// PlatformOnly always shows children (the `orgAccess` capability is assumed on here).
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

// The shell reads the org context from usePlatform().user().
const platformUser = vi.hoisted(() => ({
  current: { id: 'u-1', email: 'owner@example.com', orgId: 'org-1', orgRole: 'owner' } as {
    id: string;
    email: string;
    orgId?: string;
    orgRole: string;
  },
}));
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({ user: () => platformUser.current }),
}));

const getOrgConfigFragment = vi.fn();
const putOrgConfigFragment = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    getOrgConfigFragment: (...a: unknown[]) => getOrgConfigFragment(...a),
    putOrgConfigFragment: (...a: unknown[]) => putOrgConfigFragment(...a),
  },
}));

import OrgConfigRoute from '../org-config';

const FRAGMENT = {
  org: {
    name: 'Acme Corp',
    roles: [{ id: 'lead', grants: ['task.create', 'task.steer'] }],
    people: [{ id: 'ada', name: 'Ada', roles: ['lead'], 'ah-user-ids': ['u-1'] }],
    // An opaque section the editor does not own: it must survive a save.
    escalation: { after: '1h' },
  },
  version: 7,
  enforced: [],
};

describe('CFG5: /portal/org-config route shell', () => {
  beforeEach(() => {
    platformUser.current = {
      id: 'u-1',
      email: 'owner@example.com',
      orgId: 'org-1',
      orgRole: 'owner',
    };
    getOrgConfigFragment.mockResolvedValue(FRAGMENT);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('loads the fragment of the signed-in user’s organization and shows its roster', async () => {
    render(() => <OrgConfigRoute />);
    expect(await screen.findByDisplayValue('Acme Corp')).toBeTruthy();
    expect(getOrgConfigFragment).toHaveBeenCalledWith('org-1');
    expect((screen.getByTestId('role-id-input') as HTMLInputElement).value).toBe('lead');
    expect((screen.getByTestId('person-roles-input') as HTMLInputElement).value).toBe('lead');
    expect(screen.getByDisplayValue('task.create, task.steer')).toBeTruthy();
    expect(screen.getByDisplayValue('Ada')).toBeTruthy();
  });

  it('saves with the loaded version and keeps the sections it does not edit', async () => {
    putOrgConfigFragment.mockResolvedValue({
      ...FRAGMENT,
      org: { ...FRAGMENT.org, name: 'Acme Renamed' },
      version: 8,
    });
    render(() => <OrgConfigRoute />);
    const name = (await screen.findByDisplayValue('Acme Corp')) as HTMLInputElement;
    fireEvent.input(name, { target: { value: 'Acme Renamed' } });
    fireEvent.click(screen.getByTestId('save-org-config-button'));
    await waitFor(() => expect(putOrgConfigFragment).toHaveBeenCalledTimes(1));
    const [orgId, body] = putOrgConfigFragment.mock.calls[0] as [
      string,
      { org: Record<string, unknown>; expectedVersion: number },
    ];
    expect(orgId).toBe('org-1');
    expect(body.expectedVersion).toBe(7);
    expect(body.org['name']).toBe('Acme Renamed');
    expect(body.org['escalation']).toEqual({ after: '1h' });
    expect(await screen.findByTestId('org-config-save-success')).toBeTruthy();
  });

  it('shows the load error with a retry when the fragment cannot be read', async () => {
    getOrgConfigFragment.mockRejectedValueOnce(new Error('boom: hub unreachable'));
    render(() => <OrgConfigRoute />);
    const error = await screen.findByTestId('org-config-load-error');
    expect(error.textContent).toContain('boom: hub unreachable');
    fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByDisplayValue('Acme Corp')).toBeTruthy();
    expect(getOrgConfigFragment).toHaveBeenCalledTimes(2);
  });

  it('shows the "no organization" notice, and calls nothing, for a user outside any organization', async () => {
    platformUser.current = { id: 'u-2', email: 'solo@example.com', orgRole: 'member' };
    render(() => <OrgConfigRoute />);
    expect(await screen.findByTestId('portal-no-organization')).toBeTruthy();
    expect(getOrgConfigFragment).not.toHaveBeenCalled();
  });
});
