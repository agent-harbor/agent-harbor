/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the `/changes` page's changes API (WTA-AREQ4): the live one unless
 * a provider (a test, a story) supplies another.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import type { ChangesApi } from '../../components/changes-sidebar/changes-api';
import { createLiveChangesPageApi } from './live-services';

const ChangesPageApiContext = createContext<ChangesApi>();

export function ChangesPageApiProvider(props: {
  api: ChangesApi;
  children: JSX.Element;
}): JSX.Element {
  return (
    <ChangesPageApiContext.Provider value={props.api}>
      {props.children}
    </ChangesPageApiContext.Provider>
  );
}

/** The provided changes API, or the live one. Call inside a component. */
export function useChangesPageApi(): ChangesApi {
  return useContext(ChangesPageApiContext) ?? createLiveChangesPageApi();
}
