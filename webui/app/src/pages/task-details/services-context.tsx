/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the task details page services (WTA-AREQ4). The route reads them
 * with `useTaskDetailsServices()`; with no provider that is the live set, so
 * production needs no wiring. A test or a Storybook story wraps the page in
 * `TaskDetailsServicesProvider` with a fake, and the same route and View run
 * over it.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { createLiveTaskDetailsServices } from './live-services';
import type { TaskDetailsServices } from './services';

const TaskDetailsServicesContext = createContext<TaskDetailsServices>();

export function TaskDetailsServicesProvider(props: {
  services: TaskDetailsServices;
  children: JSX.Element;
}): JSX.Element {
  return (
    <TaskDetailsServicesContext.Provider value={props.services}>
      {props.children}
    </TaskDetailsServicesContext.Provider>
  );
}

/** The provided services, or the live ones. Call inside a component. */
export function useTaskDetailsServices(): TaskDetailsServices {
  return useContext(TaskDetailsServicesContext) ?? createLiveTaskDetailsServices();
}
