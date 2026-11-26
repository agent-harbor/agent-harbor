/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Credentials & Sessions page's services (WTA-AREQ4): the live
 * set unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveCredentialsPageServices } from './live-services';
import type { CredentialsPageServices } from './services';

const CredentialsPageServicesContext = createContext<CredentialsPageServices>();

export function CredentialsPageServicesProvider(props: {
  services: CredentialsPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <CredentialsPageServicesContext.Provider value={props.services}>
      {props.children}
    </CredentialsPageServicesContext.Provider>
  );
}

export function useCredentialsPageServices(): CredentialsPageServices {
  return useContext(CredentialsPageServicesContext) ?? createLiveCredentialsPageServices();
}
