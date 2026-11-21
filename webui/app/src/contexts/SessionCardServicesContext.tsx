/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What a session card reaches beyond its session record: the live event
 * subscription it follows its session through, and the diff summary it shows for
 * a finished session, the share link its Share dialog mints (specs/WebUI-Testing-Architecture.md, WTA-AREQ9). The
 * dashboard View provides the ones its services name; with no provider a card
 * uses the app's SSE manager and API client, so every other page is unchanged.
 * A story or a test provides fakes, and no card opens an `EventSource` or makes
 * a request of its own. A card's compact cost chip reads its figure from the
 * session's watch stream (`level=card`) and the Show real cost choice once, when it
 * has a figure to show (M12a; REST-Service/API.md § Session watch streams).
 */

import { createContext, useContext, type JSX } from 'solid-js';

import type { SessionWatchHandlers, SessionWatchLevel } from '@agent-harbor/rest-client';

import { apiClient } from '../lib/api.js';
import { subscribeToSession } from '../lib/sse-manager.js';

/** The live session event subscription (one multiplexed SSE per session). */
export type SessionEventsSubscribe = typeof subscribeToSession;

/** A finished session's change summary. */
export type SessionDiffRead = (sessionId: string) => ReturnType<typeof apiClient.diffSession>;

/** Mints an AgentHarborFS branch/snapshot share link for the card's Share dialog. */
export type SessionShareCreate = (
  request: Parameters<typeof apiClient.createAgentHarborFsShare>[0],
) => ReturnType<typeof apiClient.createAgentHarborFsShare>;

/** A session's watch stream at `level`; the returned function closes it. */
export type SessionWatchOpen = (
  sessionId: string,
  level: SessionWatchLevel,
  handlers: SessionWatchHandlers,
) => () => void;

/** The URL of a session's watch stream at `level`, which the transport decision reads. */
export type SessionWatchUrl = (sessionId: string, level: SessionWatchLevel) => string;

export interface SessionCardServices {
  subscribe: SessionEventsSubscribe;
  diffSession: SessionDiffRead;
  createShare: SessionShareCreate;
  /** Opens a card's `level=card` watch stream. */
  openWatch: SessionWatchOpen;
  watchUrl: SessionWatchUrl;
  /** The Show real cost choice (`show_real_cost`); true when unset. */
  readShowRealCost: () => Promise<boolean>;
}

/** The Show real cost choice, read once per page; a failed read keeps the default (on). */
let showRealCostRead: Promise<boolean> | null = null;
function readShowRealCostOnce(): Promise<boolean> {
  showRealCostRead ??= Promise.resolve()
    .then(() => apiClient.getUserPreferences())
    .then(preferences => preferences.show_real_cost ?? true)
    .catch(() => true);
  return showRealCostRead;
}

/** What a provider may supply; whatever it leaves out is the app's. */
export type SessionCardServicesOverride = Partial<SessionCardServices>;

const SessionCardServicesContext = createContext<SessionCardServicesOverride>();

export function SessionCardServicesProvider(props: {
  services: SessionCardServicesOverride;
  children: JSX.Element;
}): JSX.Element {
  return (
    <SessionCardServicesContext.Provider value={props.services}>
      {props.children}
    </SessionCardServicesContext.Provider>
  );
}

/** The provided services, or the app's. Call inside a component or hook body. */
export function useSessionCardServices(): SessionCardServices {
  const provided = useContext(SessionCardServicesContext);
  return {
    subscribe: provided?.subscribe ?? subscribeToSession,
    diffSession: provided?.diffSession ?? (id => apiClient.diffSession(id)),
    createShare: provided?.createShare ?? (request => apiClient.createAgentHarborFsShare(request)),
    openWatch:
      provided?.openWatch ??
      ((sessionId, level, handlers) => {
        const source = apiClient.subscribeToSessionWatch(sessionId, level, handlers);
        return () => source.close();
      }),
    watchUrl:
      provided?.watchUrl ?? ((sessionId, level) => apiClient.getSessionWatchUrl(sessionId, level)),
    readShowRealCost: provided?.readShowRealCost ?? readShowRealCostOnce,
  };
}
