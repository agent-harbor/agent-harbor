/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — verify_webui_marketplace_install_over_unified_model.
 *
 * The in-product Marketplace-install flow installs an Extra (its agent pieces AND
 * its `[[ui_plugins]]`) via the unified REST client over the ONE install path
 * (`POST /api/v1/extras` then `PUT /api/v1/extras/defaults`) and reflects it in the
 * effective default set (`GET /api/v1/extras`); the catalog reflects a general
 * admin-gated config reload's `marketplace` subsystem (EX15).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import type {
  MarketplaceBrowseResponse,
  ExtrasListResponse,
  ConfigReloadResponse,
} from '@agent-harbor/rest-client';

const browseMarketplace = vi.hoisted(() => vi.fn());
const listExtras = vi.hoisted(() => vi.fn());
const addExtra = vi.hoisted(() => vi.fn());
const setExtraDefaults = vi.hoisted(() => vi.fn());
const reloadConfig = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  apiClient: {
    browseMarketplace,
    listExtras,
    addExtra,
    setExtraDefaults,
    reloadConfig,
  },
}));

import Marketplace from '../marketplace';

const CATALOG: MarketplaceBrowseResponse = {
  registry: '/srv/market',
  extras: [
    {
      name: 'figma-wireframing',
      title: 'Figma Wireframing',
      latestVersion: '1.2.0',
      publisherId: 'metacraft',
      description: 'Figma design bridge',
      privileged: true,
      contentAddress: 'blake3:abcd',
      skills: ['skills/figma.md'],
      mcpServers: [{ name: 'figma', transport: 'http', url: 'https://mcp.figma.com' }],
      plugins: ['figma-plugin'],
      // The bundled workspace UI surface — landed under the SAME install path.
      uiPlugins: ['figma-panel'],
    },
  ],
};

const RELOADED: ConfigReloadResponse = {
  subsystems: {
    marketplace: {
      catalog: [
        { name: 'figma-wireframing', version: '1.2.0', title: 'Figma Wireframing' },
        { name: 'repo-stats', version: '1.1.0', title: 'Repository Stats' },
      ],
      diff: {
        added: [{ name: 'repo-stats', version: '1.1.0' }],
        removed: [],
      },
      disabled: [],
    },
  },
};

function renderMarketplace() {
  return render(() => (
    <MetaProvider>
      <Marketplace />
    </MetaProvider>
  ));
}

describe('verify_webui_marketplace_install_over_unified_model', () => {
  beforeEach(() => {
    browseMarketplace.mockResolvedValue(CATALOG);
    // Effective set is empty before install, then carries the installed Extra.
    listExtras.mockResolvedValueOnce({
      default: [],
      installed: [],
      clamped: [],
    } satisfies ExtrasListResponse);
    listExtras.mockResolvedValue({
      default: ['figma-wireframing'],
      installed: ['figma-wireframing'],
      clamped: [],
    } satisfies ExtrasListResponse);
    addExtra.mockResolvedValue({
      scope: 'user',
      reference: 'figma-wireframing',
      default: ['figma-wireframing'],
    });
    setExtraDefaults.mockResolvedValue({
      scope: 'org',
      enabled: [{ name: 'figma-wireframing', state: 'enabled' }],
    });
    reloadConfig.mockResolvedValue(RELOADED);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('browses the catalog surfacing both agent pieces and the [[ui_plugins]]', async () => {
    renderMarketplace();
    await waitFor(() => expect(screen.getByText('Figma Wireframing')).toBeTruthy());

    // The agent pieces (skills / MCP servers / plugins) are surfaced.
    const pieces = screen.getByTestId('pieces-figma-wireframing');
    expect(pieces.textContent).toContain('skill');
    expect(pieces.textContent).toContain('MCP server');
    expect(pieces.textContent).toContain('plugin');
    // The bundled workspace UI surface is surfaced under the same install path.
    expect(screen.getByTestId('ui-plugin-figma-wireframing').textContent).toContain('figma-panel');
  });

  it('installs an Extra over the unified model and reflects it in the effective set', async () => {
    renderMarketplace();
    await waitFor(() => expect(screen.getByLabelText('Install figma-wireframing')).toBeTruthy());

    fireEvent.click(screen.getByLabelText('Install figma-wireframing'));

    // ONE install path: POST /api/v1/extras lands agent pieces + [[ui_plugins]] …
    await waitFor(() => expect(addExtra).toHaveBeenCalledWith({ name: 'figma-wireframing' }));
    // … then PUT /api/v1/extras/defaults records enablement at the chosen scope.
    expect(setExtraDefaults).toHaveBeenCalledWith({
      scope: 'org',
      add: [{ name: 'figma-wireframing' }],
    });

    // The install reflects in the effective default set (GET /api/v1/extras).
    await waitFor(() =>
      expect(screen.getByTestId('effective-set').textContent).toContain('figma-wireframing'),
    );
  });

  it('reflects a config reload marketplace subsystem in the browse catalog', async () => {
    renderMarketplace();
    await waitFor(() => expect(screen.getByText('Figma Wireframing')).toBeTruthy());
    // repo-stats is not offered until the reload re-scans the catalog.
    expect(screen.queryByText('Repository Stats')).toBeNull();

    fireEvent.click(screen.getByText('Reload catalog'));

    // The admin-gated general config reload targets the marketplace subsystem.
    await waitFor(() =>
      expect(reloadConfig).toHaveBeenCalledWith({ subsystems: ['marketplace'] }),
    );
    // Browse now reflects the reloaded offered catalog (EX15).
    await waitFor(() => expect(screen.getByText('Repository Stats')).toBeTruthy());
  });
});
