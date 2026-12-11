/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/calls` page's services: the live ones ({@link createLiveCallsPageServices})
 * unless a story or test provides others (WTA-AREQ4).
 */

import { useNavigate } from '@solidjs/router';
import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveCallsPageServices } from './live-services';
import type { CallsPageServices } from './calls-page-vm';

export type CallsPageServicesFactory = (
  navigate: CallsPageServices['navigate'],
) => CallsPageServices;

const CallsPageServicesContext = createContext<CallsPageServicesFactory>();

export function CallsPageServicesProvider(props: {
  factory: CallsPageServicesFactory;
  children: JSX.Element;
}): JSX.Element {
  return (
    <CallsPageServicesContext.Provider value={props.factory}>
      {props.children}
    </CallsPageServicesContext.Provider>
  );
}

export function useCallsPageServices(): CallsPageServices {
  const navigate = useNavigate();
  return (useContext(CallsPageServicesContext) ?? createLiveCallsPageServices)((path, options) =>
    navigate(path, options?.replace ? { replace: true } : undefined),
  );
}
