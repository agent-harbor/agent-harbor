/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the dashboard services (WTA-AREQ4). A route calls
 * `useDashboardServices(variant)` in its component body: with no provider that
 * builds the live services of that route's variant, so production needs no
 * wiring. A test or a Storybook story wraps the page in
 * `DashboardServicesProvider` with a factory that builds a fake, and the same
 * route and View run over it.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import {
  createCsrDashboardServices,
  createDefaultDashboardServices,
  createSsrDashboardServices,
} from './live-services';
import type { DashboardServices, DashboardServicesFactory } from './services';

/** The three dashboard routes. */
export type DashboardVariant = 'default' | 'csr' | 'ssr';

const LIVE: Record<DashboardVariant, DashboardServicesFactory> = {
  default: createDefaultDashboardServices,
  csr: createCsrDashboardServices,
  ssr: createSsrDashboardServices,
};

const DashboardServicesContext = createContext<DashboardServicesFactory>();

export function DashboardServicesProvider(props: {
  factory: DashboardServicesFactory;
  children: JSX.Element;
}): JSX.Element {
  return (
    <DashboardServicesContext.Provider value={props.factory}>
      {props.children}
    </DashboardServicesContext.Provider>
  );
}

/** The provided services, or the live ones of `variant`. Call inside a component body. */
export function useDashboardServices(variant: DashboardVariant): DashboardServices {
  return (useContext(DashboardServicesContext) ?? LIVE[variant])();
}
