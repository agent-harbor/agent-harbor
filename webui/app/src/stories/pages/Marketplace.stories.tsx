/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Marketplace page stories (WTA-AREQ5): the production MarketplacePageView
 * over createMarketplacePageVM and the stand-in Marketplace services
 * (`stand-ins/marketplace.ts`), in the app frame. A story is the open tab and
 * the Extensions already installed.
 */

import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import { MarketplacePageView } from '../../pages/marketplace/MarketplacePageView';
import {
  createMarketplacePageVM,
  type MarketplaceTab,
} from '../../pages/marketplace/marketplace-page-vm';
import { standInServices } from '../../stand-ins';
import {
  createStandInDepartmentConnectorsServices,
  createStandInMarketplaceApi,
} from '../../stand-ins/marketplace';
import { AppPageFrame } from '../app-page-frame';
import { StorybookProviders } from '../MockProviders';

function page(tab: MarketplaceTab, effectiveDefault: string[] = []) {
  const vm = createMarketplacePageVM(
    standInServices({
      extensions: createStandInMarketplaceApi({ effectiveDefault }),
      connectors: createStandInDepartmentConnectorsServices(),
    }),
    { tab },
  );
  return (
    <StorybookProviders>
      <AppPageFrame title="Marketplace">
        <MarketplacePageView vm={vm} />
      </AppPageFrame>
    </StorybookProviders>
  );
}

const meta = {
  title: 'Pages/Marketplace',
  component: MarketplacePageView,
  parameters: { layout: 'fullscreen' },
} satisfies Meta<typeof MarketplacePageView>;

export default meta;
type Story = StoryObj<typeof meta>;

/** The Extensions tab: two offered Extensions, none installed. */
export const Extensions: Story = { render: () => page('extensions') };

/** The Extensions tab with one Extension installed. */
export const ExtensionsWithInstalled: Story = {
  render: () => page('extensions', ['figma-wireframing']),
};

/** The Department Connectors tab: the catalog and the proposal queue. */
export const DepartmentConnectors: Story = { render: () => page('department-connectors') };
