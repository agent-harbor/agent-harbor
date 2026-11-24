/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for ConfigurationPanel.
 *
 * Demonstrates the configuration management panel with various states.
 *
 * Stories: Default, Filtered, WithEnumValues, ReadOnly
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { userEvent, within } from 'storybook/test';
import { ConfigurationPanel } from './ConfigurationPanel';
import type { ConfigEntry } from '~/viewmodel/config-vm';

// =============================================================================
// Meta
// =============================================================================

export default {
  title: 'Portal/ConfigurationPanel',
  component: ConfigurationPanel,

  decorators: [
    (Story: () => any) => (
      <div class="w-[700px] p-6 bg-surface-page">
        <Story />
      </div>
    ),
  ],

  parameters: {
    layout: 'centered',
    backgrounds: {
      options: {
        dark: { name: 'dark', value: '#030712' },
      },
    },
  },

  globals: {
    backgrounds: {
      value: 'dark',
    },
  },
} satisfies Meta<typeof ConfigurationPanel>;

type Story = StoryObj<typeof ConfigurationPanel>;

// =============================================================================
// Fixtures
// =============================================================================

const defaultEntries: ConfigEntry[] = [
  {
    key: 'database.pool-size',
    value: '10',
    source: 'user',
    editable: true,
    description: 'Maximum number of connections in the database pool',
    type: 'number',
  },
  {
    key: 'database.host',
    value: 'localhost',
    source: 'default',
    editable: true,
    description: 'Database server hostname',
    type: 'string',
  },
  {
    key: 'database.timeout',
    value: '30',
    source: 'repo',
    editable: true,
    description: 'Connection timeout in seconds',
    type: 'number',
  },
  {
    key: 'auth.provider',
    value: 'oauth',
    source: 'user',
    editable: true,
    description: 'Authentication provider',
    type: 'enum',
    enumValues: ['oauth', 'saml', 'local'],
  },
  {
    key: 'auth.session-ttl',
    value: '3600',
    source: 'default',
    editable: true,
    description: 'Session time-to-live in seconds',
    type: 'number',
  },
  {
    key: 'auth.mfa-required',
    value: 'false',
    source: 'system',
    editable: false,
    description: 'Whether MFA is required (admin-enforced)',
    type: 'boolean',
  },
  {
    key: 'billing.currency',
    value: 'USD',
    source: 'system',
    editable: false,
    description: 'Billing currency (admin-enforced)',
    type: 'string',
  },
  {
    key: 'billing.auto-charge',
    value: 'true',
    source: 'user',
    editable: true,
    description: 'Enable automatic billing charges',
    type: 'boolean',
  },
  {
    key: 'log-level',
    value: 'info',
    source: 'env',
    editable: true,
    description: 'Application log level',
    type: 'enum',
    enumValues: ['debug', 'info', 'warn', 'error'],
  },
  {
    key: 'ui',
    value: 'electron',
    source: 'user',
    editable: true,
    description: 'Default UI mode',
    type: 'enum',
    enumValues: ['electron', 'browser', 'tui'],
  },
];

const enumEntries: ConfigEntry[] = [
  {
    key: 'auth.provider',
    value: 'oauth',
    source: 'user',
    editable: true,
    description: 'Authentication provider',
    type: 'enum',
    enumValues: ['oauth', 'saml', 'local'],
  },
  {
    key: 'log-level',
    value: 'info',
    source: 'env',
    editable: true,
    description: 'Application log level',
    type: 'enum',
    enumValues: ['debug', 'info', 'warn', 'error'],
  },
  {
    key: 'ui',
    value: 'electron',
    source: 'user',
    editable: true,
    description: 'Default UI mode',
    type: 'enum',
    enumValues: ['electron', 'browser', 'tui'],
  },
  {
    key: 'theme',
    value: 'dark',
    source: 'default',
    editable: true,
    description: 'Application theme',
    type: 'enum',
    enumValues: ['dark', 'light', 'system'],
  },
];

const readOnlyEntries: ConfigEntry[] = [
  {
    key: 'auth.mfa-required',
    value: 'true',
    source: 'system',
    editable: false,
    description: 'Multi-factor authentication is required (admin-enforced)',
    type: 'boolean',
  },
  {
    key: 'billing.currency',
    value: 'USD',
    source: 'system',
    editable: false,
    description: 'Billing currency (admin-enforced)',
    type: 'string',
  },
  {
    key: 'security.max-sessions',
    value: '5',
    source: 'system',
    editable: false,
    description: 'Maximum concurrent sessions per user (admin-enforced)',
    type: 'number',
  },
  {
    key: 'database.host',
    value: 'prod-db.internal',
    source: 'system',
    editable: false,
    description: 'Database host (admin-enforced)',
    type: 'string',
  },
];

// =============================================================================
// Stories
// =============================================================================

/**
 * Default configuration panel with a mix of editable and read-only entries.
 */
export const Default: Story = {
  render: () => (
    <ConfigurationPanel
      entries={defaultEntries}
      onUpdate={(key, value) => console.log('Update:', key, value)}
      onReset={key => console.log('Reset:', key)}
    />
  ),
};

/**
 * The panel filtered by the query "pool": the play function types it into the
 * search field.
 */
export const Filtered: Story = {
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    await userEvent.type(await canvas.findByTestId('config-search'), 'pool');
  },
  render: () => (
    <ConfigurationPanel
      entries={defaultEntries}
      onUpdate={(key, value) => console.log('Update:', key, value)}
      onReset={key => console.log('Reset:', key)}
    />
  ),
};

/**
 * Configuration entries with enum-type values showing dropdown selectors.
 */
export const WithEnumValues: Story = {
  render: () => (
    <ConfigurationPanel
      entries={enumEntries}
      onUpdate={(key, value) => console.log('Update:', key, value)}
    />
  ),
};

/**
 * All entries are read-only (admin-enforced), showing lock icons.
 */
export const ReadOnly: Story = {
  render: () => <ConfigurationPanel entries={readOnlyEntries} />,
};
