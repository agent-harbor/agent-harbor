/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the `/notes` page's services (specs/WebUI-PRD.md WNOTES-AREQ1;
 * WTA-AREQ4): with no provider the route builds the live ones
 * (`live-services.ts`: the hub's notes routes on this origin, the clock and
 * the browse page's shell); a story or a test provides a factory over the
 * stand-in ones (`stand-ins/notes.ts`). As on the inbox page, the factory
 * takes the router's navigation, which the page uses for `?status=` and
 * `?note=`.
 */

import { useNavigate } from '@solidjs/router';
import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveNotesPageServices } from './live-services';
import type { NotesPageServices } from './notes-page-vm';

export type NotesPageServicesFactory = (
  navigate: NotesPageServices['navigate'],
) => NotesPageServices;

const NotesPageServicesContext = createContext<NotesPageServicesFactory>();

export function NotesPageServicesProvider(props: {
  factory: NotesPageServicesFactory;
  children: JSX.Element;
}): JSX.Element {
  return (
    <NotesPageServicesContext.Provider value={props.factory}>
      {props.children}
    </NotesPageServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a route's component body. */
export function useNotesPageServices(): NotesPageServices {
  const navigate = useNavigate();
  return (useContext(NotesPageServicesContext) ?? createLiveNotesPageServices)((path, options) =>
    navigate(path, options?.replace ? { replace: true } : undefined),
  );
}
