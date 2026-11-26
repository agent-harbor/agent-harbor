/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the shared-session page's services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveSharedSessionPageServices } from './live-services';
import type { SharedSessionPageServices } from './services';

const SharedSessionPageServicesContext = createContext<SharedSessionPageServices>();

export function SharedSessionPageServicesProvider(props: {
  services: SharedSessionPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <SharedSessionPageServicesContext.Provider value={props.services}>
      {props.children}
    </SharedSessionPageServicesContext.Provider>
  );
}

export function useSharedSessionPageServices(): SharedSessionPageServices {
  return useContext(SharedSessionPageServicesContext) ?? createLiveSharedSessionPageServices();
}
