/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Marketplace page's ViewModel (EX17; Department SaaS Connectors M6): the
 * open tab (Extensions, Department Connectors), arrow-key movement between the
 * tabs as the WAI-ARIA tabs pattern specifies, and the page's services.
 */

import { createSignal } from 'solid-js';

import type { MarketplaceServices } from './services';

export type MarketplaceTab = 'extensions' | 'department-connectors';

export const MARKETPLACE_TABS: ReadonlyArray<{ id: MarketplaceTab; label: string }> = [
  { id: 'extensions', label: 'Extensions' },
  { id: 'department-connectors', label: 'Department Connectors' },
];

export interface MarketplacePageVM {
  tab: () => MarketplaceTab;
  setTab: (tab: MarketplaceTab) => void;
  /** The tab an arrow key moves to from the open one; undefined for another key. */
  tabAfterKey: (key: string) => MarketplaceTab | undefined;
  services: MarketplaceServices;
}

export function createMarketplacePageVM(
  services: MarketplaceServices,
  options: { tab?: MarketplaceTab } = {},
): MarketplacePageVM {
  const [tab, setTab] = createSignal<MarketplaceTab>(options.tab ?? 'extensions');
  return {
    tab,
    setTab,
    tabAfterKey: key => {
      if (key !== 'ArrowRight' && key !== 'ArrowLeft') return undefined;
      const index = MARKETPLACE_TABS.findIndex(entry => entry.id === tab());
      const step = key === 'ArrowRight' ? 1 : MARKETPLACE_TABS.length - 1;
      return MARKETPLACE_TABS[(index + step) % MARKETPLACE_TABS.length]!.id;
    },
    services,
  };
}
