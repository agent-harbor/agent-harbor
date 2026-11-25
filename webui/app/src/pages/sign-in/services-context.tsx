/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the sign-in pages' services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveSignInPageServices } from './live-services';
import type { SignInPageServices } from './services';

const SignInPageServicesContext = createContext<SignInPageServices>();

export function SignInPageServicesProvider(props: {
  services: SignInPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <SignInPageServicesContext.Provider value={props.services}>
      {props.children}
    </SignInPageServicesContext.Provider>
  );
}

export function useSignInPageServices(): SignInPageServices {
  return useContext(SignInPageServicesContext) ?? createLiveSignInPageServices();
}
