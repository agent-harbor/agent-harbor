/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — verify_webui_marketplace_install_over_unified_model; M9d's approval screen.
 *
 * The in-product Marketplace-install flow installs an Extension (its agent pieces
 * AND its `[[ui_plugins]]`) over the ONE install path: Install reads what each
 * part requests (`POST /api/v1/extensions/install/plan`) and shows the approval
 * screen, intent forms included; the approved install
 * (`POST /api/v1/extensions/install`) carries the approvals, a narrowed request
 * left out; then `PUT /api/v1/extensions/defaults` records enablement and the
 * effective default set (`GET /api/v1/extensions`) reflects it. An installed
 * Extension's grants can be revoked one at a time. The catalog reflects a general
 * admin-gated config reload's `marketplace` subsystem (EX15).
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';
import type {
  MarketplaceBrowseResponse,
  ExtensionsListResponse,
  ConfigReloadResponse,
  ExtensionGrantsResponse,
  ExtensionInstallPlanResponse,
} from '@agent-harbor/rest-client';

const browseMarketplace = vi.hoisted(() => vi.fn());
const listExtensions = vi.hoisted(() => vi.fn());
const planExtensionInstall = vi.hoisted(() => vi.fn());
const installExtension = vi.hoisted(() => vi.fn());
const getExtensionGrants = vi.hoisted(() => vi.fn());
const setExtensionApprovals = vi.hoisted(() => vi.fn());
const revokeExtensionGrant = vi.hoisted(() => vi.fn());
const setExtensionDefaults = vi.hoisted(() => vi.fn());
const reloadConfig = vi.hoisted(() => vi.fn());

vi.mock('~/lib/api', () => ({
  apiClient: {
    browseMarketplace,
    listExtensions,
    planExtensionInstall,
    installExtension,
    getExtensionGrants,
    setExtensionApprovals,
    revokeExtensionGrant,
    setExtensionDefaults,
    reloadConfig,
  },
}));

import Marketplace from '../marketplace';

const CATALOG: MarketplaceBrowseResponse = {
  registry: '/srv/market',
  extensions: [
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

const RUN_CODE = { name: 'packaged-code.execute', scope: { kind: 'packaged-code' } };
const POPUP_VIEWED = {
  name: 'intent.session.open-popup',
  scope: { kind: 'intent-sessions', sessions: 'viewed' },
};
const SWITCH_ANY = {
  name: 'intent.account.switch',
  scope: { kind: 'intent-sessions', sessions: 'any' },
};

const PLAN: ExtensionInstallPlanResponse = {
  extension: 'figma-wireframing',
  version: '1.2.0',
  revision: 'blake3:abcd',
  publisher: 'metacraft',
  parts: [
    {
      partType: 'ui-plugin',
      partId: 'figma-panel',
      pluginId: 'figma-panel',
      requested: [RUN_CODE, POPUP_VIEWED, SWITCH_ANY],
      required: [RUN_CODE],
    },
  ],
};

const GRANTS: ExtensionGrantsResponse = {
  extension: 'figma-wireframing',
  version: '1.2.0',
  revision: 'blake3:abcd',
  publisher: 'metacraft',
  parts: [
    {
      ...PLAN.parts[0]!,
      approved: [RUN_CODE, POPUP_VIEWED],
      effective: [RUN_CODE, POPUP_VIEWED],
      state: 'granted',
      missingRequired: [],
    },
  ],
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
    // Effective set is empty before install, then carries the installed Extension.
    listExtensions.mockResolvedValueOnce({
      default: [],
      installed: [],
      clamped: [],
    } satisfies ExtensionsListResponse);
    listExtensions.mockResolvedValue({
      default: ['figma-wireframing'],
      installed: ['figma-wireframing'],
      clamped: [],
    } satisfies ExtensionsListResponse);
    planExtensionInstall.mockResolvedValue(PLAN);
    installExtension.mockResolvedValue({
      extension: 'figma-wireframing',
      version: '1.2.0',
      revision: 'blake3:abcd',
      publisher: 'metacraft',
      parts: [
        { partType: 'ui-plugin', partId: 'figma-panel', state: 'granted', missingRequired: [] },
      ],
      stagedPlugins: ['figma-panel'],
      default: ['figma-wireframing'],
    });
    getExtensionGrants.mockResolvedValue(GRANTS);
    revokeExtensionGrant.mockResolvedValue({
      ...GRANTS,
      parts: [{ ...GRANTS.parts[0]!, approved: [RUN_CODE], effective: [RUN_CODE] }],
    });
    setExtensionDefaults.mockResolvedValue({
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

  it('installs an Extension over the unified model and reflects it in the effective set', async () => {
    renderMarketplace();
    await waitFor(() => expect(screen.getByLabelText('Install figma-wireframing')).toBeTruthy());

    fireEvent.click(screen.getByLabelText('Install figma-wireframing'));

    // The approval screen lists the plugin's requests, intent forms included.
    await waitFor(() => expect(screen.getByTestId('extension-grants')).toBeTruthy());
    expect(planExtensionInstall).toHaveBeenCalledWith({
      name: 'figma-wireframing',
      marketplace: '/srv/market',
    });
    expect(
      screen.getByTestId('grants-request-ui-plugin:figma-panel-intent.session.open-popup')
        .textContent,
    ).toContain('only the session its widget shows');
    // Narrow: untick the account switch, then install.
    fireEvent.click(
      screen.getByLabelText(
        "Switch a session's account, after you confirm — any session (ui-plugin:figma-panel)",
      ),
    );
    fireEvent.click(screen.getByLabelText('Install figma-wireframing with these approvals'));

    // ONE install path, carrying the approvals without the unticked request …
    await waitFor(() =>
      expect(installExtension).toHaveBeenCalledWith({
        name: 'figma-wireframing@1.2.0',
        marketplace: '/srv/market',
        approvals: [
          { partType: 'ui-plugin', partId: 'figma-panel', approved: [RUN_CODE, POPUP_VIEWED] },
        ],
      }),
    );
    // … then PUT /api/v1/extensions/defaults records enablement at the chosen scope.
    expect(setExtensionDefaults).toHaveBeenCalledWith({
      scope: 'org',
      add: [{ name: 'figma-wireframing' }],
    });

    // The install reflects in the effective default set (GET /api/v1/extensions).
    await waitFor(() =>
      expect(screen.getByTestId('effective-set').textContent).toContain('figma-wireframing'),
    );
  });

  it('a required request unticked marks the part as one that will not load', async () => {
    renderMarketplace();
    await waitFor(() => expect(screen.getByLabelText('Install figma-wireframing')).toBeTruthy());
    fireEvent.click(screen.getByLabelText('Install figma-wireframing'));
    await waitFor(() => expect(screen.getByTestId('extension-grants')).toBeTruthy());
    expect(screen.queryByTestId('grants-will-block-ui-plugin:figma-panel')).toBeNull();
    fireEvent.click(screen.getByLabelText('Deny ui-plugin:figma-panel'));
    expect(screen.getByTestId('grants-will-block-ui-plugin:figma-panel')).toBeTruthy();
    fireEvent.click(screen.getByLabelText('Install figma-wireframing with these approvals'));
    await waitFor(() =>
      expect(installExtension).toHaveBeenCalledWith(expect.objectContaining({ approvals: [] })),
    );
  });

  it("revokes one of an installed Extension's grants", async () => {
    listExtensions.mockReset();
    listExtensions.mockResolvedValue({
      default: ['figma-wireframing'],
      installed: ['figma-wireframing'],
      clamped: [],
    } satisfies ExtensionsListResponse);
    renderMarketplace();
    await waitFor(() => expect(screen.getByLabelText('Grants of figma-wireframing')).toBeTruthy());
    fireEvent.click(screen.getByLabelText('Grants of figma-wireframing'));
    await waitFor(() =>
      expect(
        screen.getByLabelText('Revoke intent.session.open-popup for ui-plugin:figma-panel'),
      ).toBeTruthy(),
    );
    fireEvent.click(
      screen.getByLabelText('Revoke intent.session.open-popup for ui-plugin:figma-panel'),
    );
    await waitFor(() =>
      expect(revokeExtensionGrant).toHaveBeenCalledWith('figma-wireframing', {
        partType: 'ui-plugin',
        partId: 'figma-panel',
        access: POPUP_VIEWED,
      }),
    );
    // The answer replaces the screen: the revoked grant can be approved again.
    await waitFor(() =>
      expect(
        screen.getByLabelText('Approve intent.session.open-popup for ui-plugin:figma-panel'),
      ).toBeTruthy(),
    );
  });

  it('reflects a config reload marketplace subsystem in the browse catalog', async () => {
    renderMarketplace();
    await waitFor(() => expect(screen.getByText('Figma Wireframing')).toBeTruthy());
    // repo-stats is not offered until the reload re-scans the catalog.
    expect(screen.queryByText('Repository Stats')).toBeNull();

    fireEvent.click(screen.getByText('Reload catalog'));

    // The admin-gated general config reload targets the marketplace subsystem.
    await waitFor(() => expect(reloadConfig).toHaveBeenCalledWith({ subsystems: ['marketplace'] }));
    // Browse now reflects the reloaded offered catalog (EX15).
    await waitFor(() => expect(screen.getByText('Repository Stats')).toBeTruthy());
  });
});
