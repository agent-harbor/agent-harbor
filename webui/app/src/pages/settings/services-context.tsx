/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Settings page's services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveSettingsServices } from './live-services';
import type { SettingsServices } from './services';

const SettingsServicesContext = createContext<SettingsServices>();

export function SettingsServicesProvider(props: {
  services: SettingsServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <SettingsServicesContext.Provider value={props.services}>
      {props.children}
    </SettingsServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useSettingsServices(): SettingsServices {
  return useContext(SettingsServicesContext) ?? createLiveSettingsServices();
}
