/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `/portal/marketplace` (PM2 / EX17 re-gate) route shell tests.
 *
 * Exercises the thin route shell over the real page: the OSS
 * `MarketplaceFramework` (always rendered) and the commercial `MarketplacePage`
 * behind `<PlatformOnly feature="billing">`, rendered through the
 * `@agent-harbor/platform-contract/marketplace` seam (aliased to the platform
 * submodule in vitest.config.ts), like `settings.test.tsx`. The org id comes
 * from the platform context and both parts' live services are the `apiClient`;
 * here both are mocked, so the test pins the wiring (the framework's Extensions
 * calls, the org id reaching the entitlement reads, the billing gate) without a
 * backend.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, fireEvent, waitFor } from '@solidjs/testing-library';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// PlatformOnly records the feature it gates on and shows its children only
// while that capability is on (the upgrade card stands in otherwise).
const gate = vi.hoisted(() => ({ billing: true, features: [] as string[] }));
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: (props: any) => {
    gate.features.push(props.feature);
    return gate.billing ? <>{props.children}</> : <div data-testid="upgrade-cta" />;
  },
}));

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

const api = vi.hoisted(() => ({
  browseMarketplace: vi.fn(),
  listExtensions: vi.fn(),
  planExtensionInstall: vi.fn(),
  installExtension: vi.fn(),
  setExtensionDefaults: vi.fn(),
  reloadConfig: vi.fn(),
  listExtensionCatalog: vi.fn(),
  getEntitlement: vi.fn(),
  createExtensionCheckout: vi.fn(),
}));
vi.mock('~/lib/api', () => ({ apiClient: api }));

import { MARKETPLACE_CATALOG, planOf } from '~/stand-ins/marketplace';
import MarketplaceRoute from '../marketplace';

const PAID_SKU = {
  id: 'extra-figma-pro',
  name: 'Figma Pro',
  description: 'Team libraries in task context.',
  unit: 'org/month',
  priceCents: 1500,
  selfServe: true,
};

describe('PM2: /portal/marketplace route shell', () => {
  beforeEach(() => {
    gate.billing = true;
    gate.features = [];
    platformUser.current = {
      id: 'u-1',
      email: 'owner@example.com',
      orgId: 'org-1',
      orgRole: 'owner',
    };
    api.browseMarketplace.mockResolvedValue(MARKETPLACE_CATALOG);
    api.listExtensions.mockResolvedValue({ default: [], installed: [], clamped: [] });
    api.planExtensionInstall.mockImplementation(async ({ name }: { name: string }) => planOf(name));
    api.installExtension.mockResolvedValue({
      extension: 'repo-stats',
      version: '1.1.0',
      revision: 'blake3:repo-stats',
      publisher: 'metacraft',
      parts: [],
      stagedPlugins: ['repo-stats-panel'],
      default: [],
    });
    api.setExtensionDefaults.mockResolvedValue({ scope: 'user', enabled: [] });
    api.reloadConfig.mockResolvedValue({});
    api.listExtensionCatalog.mockResolvedValue([PAID_SKU]);
    api.getEntitlement.mockResolvedValue({
      sku: PAID_SKU.id,
      entitled: true,
      state: 'active',
    });
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('renders the OSS framework’s catalog from the live Extensions calls', async () => {
    render(() => <MarketplaceRoute />);
    expect(await screen.findByTestId('marketplace-framework')).toBeTruthy();
    expect(await screen.findByText('Figma Wireframing')).toBeTruthy();
    expect(api.browseMarketplace).toHaveBeenCalled();
    expect(api.listExtensions).toHaveBeenCalled();
  });

  it('installs an Extension through the framework and its approval screen', async () => {
    render(() => <MarketplaceRoute />);
    fireEvent.click(await screen.findByRole('button', { name: 'Install repo-stats' }));
    fireEvent.click(
      await screen.findByRole('button', { name: 'Install repo-stats with these approvals' }),
    );
    await waitFor(() =>
      expect(api.installExtension).toHaveBeenCalledWith(
        expect.objectContaining({ name: 'repo-stats@1.1.0', marketplace: '/srv/market' }),
      ),
    );
  });

  it('gates the paid part on billing and reads the entitlements of the user’s organization', async () => {
    render(() => <MarketplaceRoute />);
    expect(await screen.findByTestId('paid-extensions-section')).toBeTruthy();
    expect(gate.features).toContain('billing');
    expect(api.getEntitlement).toHaveBeenCalledWith('org-1', PAID_SKU.id);
    expect(await screen.findByTestId('cta-entitled')).toBeTruthy();
  });

  it('keeps the framework and shows the upgrade card when billing is off', async () => {
    gate.billing = false;
    render(() => <MarketplaceRoute />);
    expect(await screen.findByTestId('marketplace-framework')).toBeTruthy();
    expect(screen.getByTestId('upgrade-cta')).toBeTruthy();
    expect(api.listExtensionCatalog).not.toHaveBeenCalled();
  });

  it('shows the "no organization" notice in place of the paid part for a user outside any organization', async () => {
    platformUser.current = { id: 'u-2', email: 'solo@example.com', orgRole: 'member' };
    render(() => <MarketplaceRoute />);
    expect(await screen.findByTestId('portal-no-organization')).toBeTruthy();
    expect(await screen.findByTestId('marketplace-framework')).toBeTruthy();
    expect(api.listExtensionCatalog).not.toHaveBeenCalled();
  });
});
