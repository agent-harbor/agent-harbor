/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Analytics page's services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { usePlatform } from '../../contexts/PlatformContext';
import { createLiveAnalyticsServices } from './live-services';
import type { AnalyticsServices } from './services';

const AnalyticsServicesContext = createContext<AnalyticsServices>();

export function AnalyticsServicesProvider(props: {
  services: AnalyticsServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <AnalyticsServicesContext.Provider value={props.services}>
      {props.children}
    </AnalyticsServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useAnalyticsServices(): AnalyticsServices {
  const platform = usePlatform();
  return useContext(AnalyticsServicesContext) ?? createLiveAnalyticsServices(platform);
}
