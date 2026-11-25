/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the portal platform pages' services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLivePortalPlatformServices } from './platform-live-services';
import type { PortalPlatformServices } from './platform-services';

const PortalPlatformServicesContext = createContext<PortalPlatformServices>();

export function PortalPlatformServicesProvider(props: {
  services: PortalPlatformServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <PortalPlatformServicesContext.Provider value={props.services}>
      {props.children}
    </PortalPlatformServicesContext.Provider>
  );
}

export function usePortalPlatformServices(): PortalPlatformServices {
  return useContext(PortalPlatformServicesContext) ?? createLivePortalPlatformServices();
}
