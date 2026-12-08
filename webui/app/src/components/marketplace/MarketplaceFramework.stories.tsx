/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Storybook stories for the OSS Marketplace FRAMEWORK (EX17), over the
 * stand-in Extensions surface (`stand-ins/marketplace.ts`): the offered catalog,
 * the ONE install path, and an effective default set that Install changes, so
 * Install round-trips into the "installed" badge and the effective-set panel.
 */
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { createStandInMarketplaceApi } from '../../stand-ins/marketplace';
import { MarketplaceFramework } from './MarketplaceFramework';

export default {
  title: 'Components/Marketplace/MarketplaceFramework',
  component: MarketplaceFramework,
  parameters: {
    layout: 'fullscreen',
  },
  globals: { backgrounds: { value: 'dark' } },
} satisfies Meta<typeof MarketplaceFramework>;

type Story = StoryObj<typeof MarketplaceFramework>;

/**
 * Loaded catalog: two offered Extensions (agent pieces + `[[ui_plugins]]`) with an
 * empty effective set, so both show the Install action. Installing round-trips
 * into the "installed" badge and the effective-set panel.
 */
export const Default: Story = {
  render: () => <MarketplaceFramework api={createStandInMarketplaceApi()} />,
};

/**
 * One Extension already installed: it renders the "installed" badge and appears in
 * the effective default set, while the other still offers Install.
 */
export const WithInstalled: Story = {
  render: () => (
    <MarketplaceFramework
      api={createStandInMarketplaceApi({ effectiveDefault: ['figma-wireframing'] })}
    />
  ),
};

/** Loading: the browse read is still in flight (loading copy). */
export const Loading: Story = {
  render: () => <MarketplaceFramework api={createStandInMarketplaceApi({ browse: 'pending' })} />,
};

/** Empty: the registry offers no Extensions. */
export const Empty: Story = {
  render: () => (
    <MarketplaceFramework
      api={createStandInMarketplaceApi({ browse: { registry: '/srv/market', extensions: [] } })}
    />
  ),
};

/** The registry could not be read: the catalog's error. */
export const CatalogError: Story = {
  render: () => <MarketplaceFramework api={createStandInMarketplaceApi({ browse: 'fails' })} />,
};
