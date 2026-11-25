/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the sign-out page's services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveSignOutServices } from './live-services';
import type { SignOutServices } from './services';

const SignOutServicesContext = createContext<SignOutServices>();

export function SignOutServicesProvider(props: {
  services: SignOutServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <SignOutServicesContext.Provider value={props.services}>
      {props.children}
    </SignOutServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useSignOutServices(): SignOutServices {
  return useContext(SignOutServicesContext) ?? createLiveSignOutServices();
}
