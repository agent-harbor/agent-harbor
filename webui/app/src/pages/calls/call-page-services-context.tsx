/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/calls/{id}` page's services: the live ones
 * ({@link createLiveCallPageServices}) unless a story or test provides others
 * (WTA-AREQ4).
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveCallPageServices } from './call-live-services';
import type { CallPageServices } from './call-page-vm';

const CallPageServicesContext = createContext<() => CallPageServices>();

export function CallPageServicesProvider(props: {
  factory: () => CallPageServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <CallPageServicesContext.Provider value={props.factory}>
      {props.children}
    </CallPageServicesContext.Provider>
  );
}

export function useCallPageServices(): CallPageServices {
  return (useContext(CallPageServicesContext) ?? createLiveCallPageServices)();
}
