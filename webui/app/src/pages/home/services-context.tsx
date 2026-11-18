/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the home page's services (WTA-AREQ4): with no provider the route
 * builds the live ones; a story or a test provides a factory over the fixture.
 */

import { useNavigate } from '@solidjs/router';
import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveHomeServices } from './live-services';
import type { HomeServices } from './services';

export type HomeServicesFactory = (
  navigate: (path: string, state?: Record<string, unknown>) => void,
) => HomeServices;

const HomeServicesContext = createContext<HomeServicesFactory>();

export function HomeServicesProvider(props: {
  factory: HomeServicesFactory;
  children: JSX.Element;
}): JSX.Element {
  return (
    <HomeServicesContext.Provider value={props.factory}>
      {props.children}
    </HomeServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a route's component body. */
export function useHomeServices(): HomeServices {
  const navigate = useNavigate();
  return (useContext(HomeServicesContext) ?? createLiveHomeServices)((path, state) =>
    navigate(path, state ? { state } : undefined),
  );
}
