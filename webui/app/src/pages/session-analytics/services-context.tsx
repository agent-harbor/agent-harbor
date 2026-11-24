/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Session Analytics page's services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveSessionAnalyticsPageServices } from './live-services';
import type { SessionAnalyticsPageServices } from './services';

const SessionAnalyticsPageServicesContext = createContext<SessionAnalyticsPageServices>();

export function SessionAnalyticsPageServicesProvider(props: {
  services: SessionAnalyticsPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <SessionAnalyticsPageServicesContext.Provider value={props.services}>
      {props.children}
    </SessionAnalyticsPageServicesContext.Provider>
  );
}

export function useSessionAnalyticsPageServices(): SessionAnalyticsPageServices {
  return (
    useContext(SessionAnalyticsPageServicesContext) ?? createLiveSessionAnalyticsPageServices()
  );
}
