/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Scheduled Tasks pages' services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveScheduledTasksPageServices } from './live-services';
import type { ScheduledTasksPageServices } from './services';

const ScheduledTasksPageServicesContext = createContext<ScheduledTasksPageServices>();

export function ScheduledTasksPageServicesProvider(props: {
  services: ScheduledTasksPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <ScheduledTasksPageServicesContext.Provider value={props.services}>
      {props.children}
    </ScheduledTasksPageServicesContext.Provider>
  );
}

export function useScheduledTasksPageServices(): ScheduledTasksPageServices {
  return useContext(ScheduledTasksPageServicesContext) ?? createLiveScheduledTasksPageServices();
}
