/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the onboarding page's services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveOnboardingPageServices } from './live-services';
import type { OnboardingPageServices } from './services';

const OnboardingPageServicesContext = createContext<OnboardingPageServices>();

export function OnboardingPageServicesProvider(props: {
  services: OnboardingPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <OnboardingPageServicesContext.Provider value={props.services}>
      {props.children}
    </OnboardingPageServicesContext.Provider>
  );
}

export function useOnboardingPageServices(): OnboardingPageServices {
  return useContext(OnboardingPageServicesContext) ?? createLiveOnboardingPageServices();
}
