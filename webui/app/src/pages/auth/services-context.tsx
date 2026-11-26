/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the hosted auth pages' services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveAuthPageServices } from './live-services';
import type { AuthPageServices } from './services';

const AuthPageServicesContext = createContext<AuthPageServices>();

export function AuthPageServicesProvider(props: {
  services: AuthPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <AuthPageServicesContext.Provider value={props.services}>
      {props.children}
    </AuthPageServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useAuthPageServices(): AuthPageServices {
  return useContext(AuthPageServicesContext) ?? createLiveAuthPageServices();
}
