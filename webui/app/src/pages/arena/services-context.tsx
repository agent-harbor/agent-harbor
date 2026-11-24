/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the arena page's services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveArenaServices } from './live-services';
import type { ArenaServices } from './services';

const ArenaServicesContext = createContext<ArenaServices>();

export function ArenaServicesProvider(props: {
  services: ArenaServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <ArenaServicesContext.Provider value={props.services}>
      {props.children}
    </ArenaServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useArenaServices(): ArenaServices {
  return useContext(ArenaServicesContext) ?? createLiveArenaServices();
}
