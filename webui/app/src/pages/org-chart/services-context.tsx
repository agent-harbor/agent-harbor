/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Org & Heartbeat page's services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveOrgChartPageServices, type OrgChartPageServices } from './live-services';

const OrgChartPageServicesContext = createContext<OrgChartPageServices>();

export function OrgChartPageServicesProvider(props: {
  services: OrgChartPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <OrgChartPageServicesContext.Provider value={props.services}>
      {props.children}
    </OrgChartPageServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useOrgChartPageServices(): OrgChartPageServices {
  return useContext(OrgChartPageServicesContext) ?? createLiveOrgChartPageServices();
}
