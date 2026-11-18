/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Marketplace Department Connectors tab
 * (Department SaaS Connectors M6). The production component is rendered with
 * its `services` prop pointing at fixture-backed functions in place of the
 * REST client, so each story is one state of the same View and view-models.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import type { ConnectorProposalListResponse } from '@agent-harbor/rest-client';
import { DepartmentConnectors, type DepartmentConnectorsTabServices } from './DepartmentConnectors';
import {
  CONNECTORS,
  CREDENTIAL_STATUSES,
  EXECUTED_REFUND,
  PENDING_REFUND,
  PRESETS,
} from '~/test/fixtures/department-connectors';

/** The fixture status of `name`, or the 404 of a connector with none. */
async function credentialStatus(name: string) {
  const status = CREDENTIAL_STATUSES[name];
  if (!status) throw Object.assign(new Error('Not Found'), { status: 404 });
  return status;
}

function services(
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
    ...overrides,
  };
}

const never = <T,>() => new Promise<T>(() => {});

export default {
  title: 'Components/Marketplace/DepartmentConnectors',
  component: DepartmentConnectors,
  parameters: {
    backgrounds: {
      options: { dark: { name: 'dark', value: '#030712' } },
    },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof DepartmentConnectors>;

type Story = StoryObj<typeof DepartmentConnectors>;

/**
 * The built-in-like catalog with a pending refund in the queue, and each
 * credential health state: Connected (Stripe), Token Expired (HubSpot), Needs
 * Setup (DocuSign & PandaDoc), no credentials (Mercury), a locked vault
 * (Notion) and no status (the installed HR connector).
 */
export const Loaded: Story = { args: { services: services() } };

/** No connector offered and no proposal held. */
export const Empty: Story = {
  args: {
    services: services({
      listSaasConnectors: async () => ({ extensions: [], problems: [] }),
      listDepartmentPresets: async () => ({ extensions: [], problems: [] }),
      listConnectorProposals: async (): Promise<ConnectorProposalListResponse> => ({
        proposals: [],
      }),
    }),
  },
};

/** Manifests the server could not read are reported above the groups. */
export const WithProblems: Story = {
  args: {
    services: services({
      listSaasConnectors: async () => ({
        ...CONNECTORS,
        problems: ['Extension acme-broken: extension.toml: missing field `version`'],
      }),
    }),
  },
};

/** A server with no device vault reports no credential status: no badges. */
export const CredentialStatusUnavailable: Story = {
  args: {
    services: services({
      getExtensionCredentialStatus: async () => {
        throw Object.assign(new Error('Not Found'), { status: 404 });
      },
    }),
  },
};

/** A multi-tenant server serves no proposals. */
export const ProposalsUnavailable: Story = {
  args: {
    services: services({
      listConnectorProposals: async () => {
        throw Object.assign(new Error('Not Found'), { status: 404 });
      },
    }),
  },
};

/** The catalog request failed. */
export const CatalogError: Story = {
  args: {
    services: services({
      listSaasConnectors: async () => {
        throw new Error('catalog unavailable');
      },
    }),
  },
};

/** Still loading. */
export const Loading: Story = {
  args: {
    services: services({
      listSaasConnectors: never,
      listDepartmentPresets: never,
      listConnectorProposals: never,
      getExtensionCredentialStatus: never,
    }),
  },
};
