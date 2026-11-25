/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the workspace index page's services (WTA-AREQ4): with no provider
 * the route builds the live ones; a story or a test provides a factory over
 * the stand-in data.
 */

import { useNavigate } from '@solidjs/router';
import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveWorkspaceIndexServices } from './live-services';
import type { WorkspaceIndexServices } from './services';

export type WorkspaceIndexServicesFactory = (
  navigate: WorkspaceIndexServices['navigate'],
) => WorkspaceIndexServices;

const WorkspaceIndexServicesContext = createContext<WorkspaceIndexServicesFactory>();

export function WorkspaceIndexServicesProvider(props: {
  factory: WorkspaceIndexServicesFactory;
  children: JSX.Element;
}): JSX.Element {
  return (
    <WorkspaceIndexServicesContext.Provider value={props.factory}>
      {props.children}
    </WorkspaceIndexServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a route's component body. */
export function useWorkspaceIndexServices(): WorkspaceIndexServices {
  const navigate = useNavigate();
  return (useContext(WorkspaceIndexServicesContext) ?? createLiveWorkspaceIndexServices)(
    (path, options) => navigate(path, options?.replace ? { replace: true } : undefined),
  );
}
