/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Supplies the Plan page's task creation (WTA-AREQ4): the API client's
 * unless a provider (a test, a story) supplies another.
 */

import { createContext, useContext, type JSX } from 'solid-js';

import { apiClient } from '../../lib/api.js';
import type { PlanPageServices } from './plan-page-vm';

type CreateTask = PlanPageServices['createTask'];

const PlanTaskCreationContext = createContext<CreateTask>();

export function PlanTaskCreationProvider(props: {
  createTask: CreateTask;
  children: JSX.Element;
}): JSX.Element {
  return (
    <PlanTaskCreationContext.Provider value={props.createTask}>
      {props.children}
    </PlanTaskCreationContext.Provider>
  );
}

/** The provided task creation, or the live client's. Call inside a component. */
export function usePlanTaskCreation(): CreateTask {
  return useContext(PlanTaskCreationContext) ?? (request => apiClient.createTask(request));
}
