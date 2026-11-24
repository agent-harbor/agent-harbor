/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the leaderboard page's services (WTA-AREQ4): the live set unless a
 * provider (a test, a story) supplies others.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveLeaderboardServices } from './live-services';
import type { LeaderboardServices } from './services';

const LeaderboardServicesContext = createContext<LeaderboardServices>();

export function LeaderboardServicesProvider(props: {
  services: LeaderboardServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <LeaderboardServicesContext.Provider value={props.services}>
      {props.children}
    </LeaderboardServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useLeaderboardServices(): LeaderboardServices {
  return useContext(LeaderboardServicesContext) ?? createLiveLeaderboardServices();
}
