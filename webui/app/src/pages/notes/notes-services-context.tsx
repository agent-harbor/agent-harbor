/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the `/notes` page's services (WTA-AREQ4): the hub's notes routes
 * on this origin and the clock, unless a provider (a test, a story) supplies
 * others. The route adds how the status reaches the URL.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createNotesApi } from '../../lib/notes/notes-api';
import type { NotesPageServices } from './notes-page-vm';

/** The page's services less the URL, which the route owns. */
export type NotesPageWorld = Omit<NotesPageServices, 'setStatusParam'>;

const NotesPageServicesContext = createContext<NotesPageWorld>();

export function NotesPageServicesProvider(props: {
  services: NotesPageWorld;
  children: JSX.Element;
}): JSX.Element {
  return (
    <NotesPageServicesContext.Provider value={props.services}>
      {props.children}
    </NotesPageServicesContext.Provider>
  );
}

/** The provided services, or the browser's. Call inside a component. */
export function useNotesPageServices(): NotesPageWorld {
  return useContext(NotesPageServicesContext) ?? { api: createNotesApi(), now: () => Date.now() };
}
