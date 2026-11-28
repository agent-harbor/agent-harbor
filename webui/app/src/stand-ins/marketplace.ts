/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace page's stand-in services (WTA-AREQ10): the unified Extensions
 * surface over an offered catalog, with an effective default set that an
 * install changes (so Install, through its approval screen, round-trips into
 * the "installed" badge and the effective-set panel) and the grants each
 * installed Extension holds, and the Department Connectors catalog, proposal
 * queue and credential statuses of the connector fixtures.
 */

import type { DepartmentConnectorsTabServices } from '../components/marketplace/DepartmentConnectors';
import type { MarketplaceApi } from '../components/marketplace/MarketplaceFramework';
import type {
  ExtensionGrantsResponse,
  ExtensionInstallPlanResponse,
  ExtensionPartApproval,
  ExtensionPartRequests,
  MarketplaceBrowseResponse,
} from '../lib/api';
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

const RUN_CODE = { name: 'packaged-code.execute', scope: { kind: 'packaged-code' } };
const POPUP_VIEWED = {
  name: 'intent.session.open-popup',
  scope: { kind: 'intent-sessions', sessions: 'viewed' },
};

/** What installing a catalog entry requests: its UI plugin runs packaged code
 *  and asks to open a session popup for the session its widget shows. */
export function planOf(name: string): ExtensionInstallPlanResponse {
  const entry = MARKETPLACE_CATALOG.extras?.find(extra => extra.name === name);
  return {
    extension: name,
    version: entry?.latestVersion ?? '1.0.0',
    revision: `blake3:${name}`,
    publisher: entry?.publisherId ?? 'metacraft',
    parts: (entry?.uiPlugins ?? []).map(plugin => ({
      partType: 'ui-plugin' as const,
      partId: plugin,
      pluginId: plugin,
      requested: [RUN_CODE, POPUP_VIEWED],
      required: [RUN_CODE],
    })),
  };
}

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
  // The approvals each installed Extension holds; one installed from the
  // start holds everything it requests.
  const approved = new Map<string, ExtensionPartApproval[]>(
    (options.effectiveDefault ?? []).map(name => [
      name,
      planOf(name).parts.map(part => ({
        partType: part.partType,
        partId: part.partId,
        approved: part.requested,
      })),
    ]),
  );
  const stateOf = (part: ExtensionPartRequests, approvals: ExtensionPartApproval[]) => {
    const held = approvals.find(a => a.partType === part.partType && a.partId === part.partId);
    const keys = new Set((held?.approved ?? []).map(a => JSON.stringify(a)));
    return part.required.every(r => keys.has(JSON.stringify(r)))
      ? ('granted' as const)
      : ('grant-blocked' as const);
  };
  const grantsOf = (name: string): ExtensionGrantsResponse => {
    const plan = planOf(name);
    const approvals = approved.get(name) ?? [];
    return {
      extension: name,
      version: plan.version,
      revision: plan.revision,
      publisher: plan.publisher ?? '',
      parts: plan.parts.map(part => {
        const held =
          approvals.find(a => a.partType === part.partType && a.partId === part.partId)?.approved ??
          [];
        const keys = new Set(held.map(a => JSON.stringify(a)));
        return {
          ...part,
          approved: held,
          effective: held,
          state: stateOf(part, approvals),
          missingRequired: part.required.filter(r => !keys.has(JSON.stringify(r))),
        };
      }),
    };
  };
  return {
    browseMarketplace: () =>
      browse === 'pending'
        ? new Promise(() => {})
        : browse === 'fails'
          ? Promise.reject(new Error('The registry /srv/market could not be read.'))
          : Promise.resolve(browse),
    listExtras: async () => ({ default: [...effective], installed: [...installed], clamped: [] }),
    planExtensionInstall: async ({ name }) => planOf(name),
    installExtension: async ({ name, approvals }) => {
      const extension = name.split('@')[0] ?? name;
      installed.add(extension);
      const plan = planOf(extension);
      approved.set(extension, approvals);
      return {
        extension,
        version: plan.version,
        revision: plan.revision,
        publisher: plan.publisher ?? '',
        parts: plan.parts.map(part => ({
          partType: part.partType,
          partId: part.partId,
          state: stateOf(part, approvals),
          missingRequired: [],
        })),
        stagedPlugins: plan.parts.flatMap(part => (part.pluginId ? [part.pluginId] : [])),
        default: [...effective],
      };
    },
    getExtensionGrants: async name => grantsOf(name),
    setExtensionApprovals: async (name, request) => {
      const current = approved.get(name) ?? [];
      const changed = request.approvals.map(a => `${a.partType}:${a.partId}`);
      approved.set(name, [
        ...current.filter(a => !changed.includes(`${a.partType}:${a.partId}`)),
        ...request.approvals.filter(a => a.approved.length > 0),
      ]);
      return grantsOf(name);
    },
    revokeExtensionGrant: async (name, request) => {
      const key = JSON.stringify(request.access);
      approved.set(
        name,
        (approved.get(name) ?? []).map(a =>
          a.partType === request.partType && a.partId === request.partId
            ? { ...a, approved: a.approved.filter(x => JSON.stringify(x) !== key) }
            : a,
        ),
      );
      return grantsOf(name);
    },
    setExtensionDefaults: async request => {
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
