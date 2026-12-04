/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the inbox page's services (WTA-AREQ4): with no provider the route
 * builds the live ones; a story or a test provides a factory over the
 * stand-in data.
 */

import { useNavigate } from '@solidjs/router';
import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveInboxPageServices } from './live-services';
import type { InboxPageServices } from './services';

export type InboxPageServicesFactory = (
  navigate: InboxPageServices['navigate'],
) => InboxPageServices;

const InboxPageServicesContext = createContext<InboxPageServicesFactory>();

export function InboxPageServicesProvider(props: {
  factory: InboxPageServicesFactory;
  children: JSX.Element;
}): JSX.Element {
  return (
    <InboxPageServicesContext.Provider value={props.factory}>
      {props.children}
    </InboxPageServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a route's component body. */
export function useInboxPageServices(): InboxPageServices {
  const navigate = useNavigate();
  return (useContext(InboxPageServicesContext) ?? createLiveInboxPageServices)((path, options) =>
    navigate(path, options?.replace ? { replace: true } : undefined),
  );
}
