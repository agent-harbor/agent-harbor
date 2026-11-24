/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the Configure Credentials wizard (Department SaaS
 * Connectors M6, decision H). Each story is one state of the production
 * component over the Department Connectors fixtures: the card a catalog
 * entry yields and the health its fixture credential status yields.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { ConfigureCredentialsWizard } from './ConfigureCredentialsWizard';
import { connectorCard } from '~/viewmodel/department-connectors-vm';
import { credentialHealth } from '~/viewmodel/connector-credential-health-vm';
import {
  CREDENTIAL_STATUSES,
  DOCUSIGN_PANDADOC,
  HUBSPOT_CRM,
  MERCURY_BREX,
  NOTION_KNOWLEDGE,
  QUICKBOOKS_ACCOUNTING,
  STRIPE_FINANCE,
  STRIPE_FROM_AN_OLDER_SERVER,
  STRIPE_WRITE_KEY_MISSING,
} from '~/test/fixtures/department-connectors';

type Entry = Parameters<typeof connectorCard>[0];

function argsFor(entry: Entry) {
  return {
    card: connectorCard(entry)!,
    health: credentialHealth(CREDENTIAL_STATUSES[entry.name]!),
    onRecheck: () => {},
    copy: async () => {},
  };
}

export default {
  title: 'Components/Portal/ConfigureCredentialsWizard',
  component: ConfigureCredentialsWizard,
  parameters: {
    backgrounds: {
      options: { dark: { name: 'dark', value: '#030712' } },
    },
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof ConfigureCredentialsWizard>;

type Story = StoryObj<typeof ConfigureCredentialsWizard>;

/** Stripe: a ready session key and a ready executor write key. */
export const SessionAndExecutor: Story = { args: argsFor(STRIPE_FINANCE) };

/** Stripe: the session key ready, the executor's write key not sealed. */
export const ExecutorMissing: Story = {
  args: { ...argsFor(STRIPE_FINANCE), health: credentialHealth(STRIPE_WRITE_KEY_MISSING) },
};

/** Stripe against a server from before `role`: the executor's state is not reported. */
export const OlderServer: Story = {
  args: { ...argsFor(STRIPE_FINANCE), health: credentialHealth(STRIPE_FROM_AN_OLDER_SERVER) },
};

/** QuickBooks (operator option 4): only the executor's OAuth sign-in, not sealed. */
export const ExecutorOnly: Story = { args: argsFor(QUICKBOOKS_ACCOUNTING) };

/** DocuSign & PandaDoc: one OAuth sign-in missing, one token sealed. */
export const NeedsSetup: Story = { args: argsFor(DOCUSIGN_PANDADOC) };

/** HubSpot: a sealed OAuth bundle whose access token expired. */
export const TokenExpired: Story = { args: argsFor(HUBSPOT_CRM) };

/** Notion: the server cannot unlock its vault, so the state is unavailable. */
export const VaultLocked: Story = { args: argsFor(NOTION_KNOWLEDGE) };

/** A connector that declares no credential: nothing to set up. */
export const NothingDeclared: Story = { args: argsFor(MERCURY_BREX) };

/** The status is still loading. */
export const Checking: Story = { args: { ...argsFor(STRIPE_FINANCE), health: undefined } };

/** A re-check is in flight. */
export const Rechecking: Story = { args: { ...argsFor(STRIPE_FINANCE), rechecking: true } };
