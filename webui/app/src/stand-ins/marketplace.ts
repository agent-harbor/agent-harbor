/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace page's stand-in services (WTA-AREQ10): the unified Extras
 * surface over an offered catalog, with an effective default set that an
 * install changes (so Install round-trips into the "installed" badge and the
 * effective-set panel), and the Department Connectors catalog, proposal
 * queue and credential statuses of the connector fixtures.
 */

import type { DepartmentConnectorsTabServices } from '../components/marketplace/DepartmentConnectors';
import type { MarketplaceApi } from '../components/marketplace/MarketplaceFramework';
import type { MarketplaceBrowseResponse } from '../lib/api';
import {
  APPROVED_BY_WEBUI,
  CONNECTORS,
  CREDENTIAL_STATUSES,
  EXECUTED_REFUND,
  PENDING_REFUND,
  PRESETS,
  REJECTED_BY_WEBUI,
} from '../test/fixtures/department-connectors';

export const MARKETPLACE_CATALOG: MarketplaceBrowseResponse = {
  registry: '/srv/market',
  extras: [
    {
      name: 'figma-wireframing',
      title: 'Figma Wireframing',
      latestVersion: '1.2.0',
      publisherId: 'metacraft',
      description: 'Figma design bridge — turns wireframes into task context.',
      privileged: true,
      contentAddress: 'blake3:abcd',
      skills: ['skills/figma.md'],
      mcpServers: [{ name: 'figma', transport: 'http', url: 'https://mcp.figma.com' }],
      plugins: ['figma-plugin'],
      // The bundled workspace UI surface — landed under the SAME install path.
      uiPlugins: ['figma-panel'],
    },
    {
      name: 'repo-stats',
      title: 'Repository Stats',
      latestVersion: '1.1.0',
      publisherId: 'metacraft',
      description: 'Adds a repository health dashboard panel.',
      privileged: false,
      contentAddress: 'blake3:ef01',
      uiPlugins: ['repo-stats-panel'],
    },
  ],
};

export interface StandInMarketplaceOptions {
  /** The browse catalog, `'pending'` to keep the browse read in flight, `'fails'` to refuse it. */
  browse?: MarketplaceBrowseResponse | 'pending' | 'fails';
  /** The initial effective default set (names). */
  effectiveDefault?: string[];
}

export function createStandInMarketplaceApi(
  options: StandInMarketplaceOptions = {},
): MarketplaceApi {
  const browse = options.browse ?? MARKETPLACE_CATALOG;
  const effective = new Set<string>(options.effectiveDefault ?? []);
  const installed = new Set<string>(options.effectiveDefault ?? []);
  return {
    browseMarketplace: () =>
      browse === 'pending'
        ? new Promise(() => {})
        : browse === 'fails'
          ? Promise.reject(new Error('The registry /srv/market could not be read.'))
          : Promise.resolve(browse),
    listExtras: async () => ({ default: [...effective], installed: [...installed], clamped: [] }),
    addExtra: async ({ name }) => {
      installed.add(name);
      return { scope: 'user', reference: name, default: [...effective] };
    },
    setExtraDefaults: async request => {
      for (const entry of request.add ?? []) effective.add(entry.name);
      return {
        scope: request.scope,
        enabled: [...effective].map(name => ({ name, state: 'enabled' as const })),
      };
    },
    reloadConfig: async () => ({ subsystems: {} }),
  };
}

async function credentialStatus(name: string) {
  const status = CREDENTIAL_STATUSES[name];
  if (!status) throw Object.assign(new Error('Not Found'), { status: 404 });
  return status;
}

/** The Department Connectors tab over the connector fixtures; a decision answers as the server would. */
export function createStandInDepartmentConnectorsServices(
  overrides: Partial<DepartmentConnectorsTabServices> = {},
): DepartmentConnectorsTabServices {
  return {
    listSaasConnectors: async () => CONNECTORS,
    listDepartmentPresets: async () => PRESETS,
    getExtensionCredentialStatus: credentialStatus,
    listConnectorProposals: async query => ({
      proposals: [PENDING_REFUND, EXECUTED_REFUND].filter(
        p => query.status === undefined || p.status === query.status,
      ),
    }),
    decideConnectorProposals: {
      approve: async () => APPROVED_BY_WEBUI,
      reject: async () => REJECTED_BY_WEBUI,
    },
    ...overrides,
  };
}
