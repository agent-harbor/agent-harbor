/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Marketplace page's services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveMarketplaceServices } from './live-services';
import type { MarketplaceServices } from './services';

const MarketplaceServicesContext = createContext<MarketplaceServices>();

export function MarketplaceServicesProvider(props: {
  services: MarketplaceServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <MarketplaceServicesContext.Provider value={props.services}>
      {props.children}
    </MarketplaceServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useMarketplaceServices(): MarketplaceServices {
  return useContext(MarketplaceServicesContext) ?? createLiveMarketplaceServices();
}
