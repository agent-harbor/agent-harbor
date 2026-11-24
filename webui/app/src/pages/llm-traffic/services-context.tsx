/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the `/traffic/{id}` page's services (WTA-AREQ4): the live set
 * unless a provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import type { LlmTrafficServices } from '../../components/llm-traffic/llm-traffic-services';
import { createLiveLlmTrafficServices } from './live-services';

const LlmTrafficServicesContext = createContext<LlmTrafficServices>();

export function LlmTrafficServicesProvider(props: {
  services: LlmTrafficServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <LlmTrafficServicesContext.Provider value={props.services}>
      {props.children}
    </LlmTrafficServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useLlmTrafficServices(): LlmTrafficServices {
  return useContext(LlmTrafficServicesContext) ?? createLiveLlmTrafficServices();
}
