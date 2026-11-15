/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The dashboard page's ViewModel (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ3 and WTA-AREQ9): what the page shows and what a click on it does,
 * decided from its services alone. It reads no API, no URL and no context; the
 * three dashboard routes differ only in the services they build.
 */

import { createMemo } from 'solid-js';

import type { AgentsResponse, DashboardServices } from './services';

/** The model names the draft cards offer, from the agents the server lists. */
export function modelNames(agents: AgentsResponse | undefined): string[] {
  return (
    agents?.items?.flatMap(agent =>
      agent.versions.map(
        version =>
          `${agent.type.charAt(0).toUpperCase() + agent.type.slice(1)} ${version.replace(/-/g, ' ')}`,
      ),
    ) ?? []
  );
}

export function createDashboardPageVM(services: DashboardServices) {
  const { data } = services;

  // `ready` and `availableModels` are plain accessors, not memos: a memo evaluates when it
  // is created, and reading a pending async resource there suspends the boundary above the
  // page (the app's root, which paints nothing) instead of the View's own.

  /** Every read the route makes has settled (a route with no agents read does not wait for one). */
  const ready = () =>
    !!(data.tasks() && data.sessions() && data.drafts() && (!data.agents || data.agents()));

  /** Model names, or `undefined` where the route reads no agents (the feed then keeps its own). */
  const availableModels = () => (data.agents ? modelNames(data.agents()) : undefined);

  const teamOptions = () => services.teams?.options() ?? [];

  return {
    ready,
    tasks: data.tasks,
    sessions: data.sessions,
    drafts: data.drafts,
    availableModels,
    repositoryCatalog: services.repositoryCatalog,
    events: services.events,
    diffSession: services.diffSession,
    createShare: services.createShare,
    pluginInbox: services.pluginInbox,
    browserHandoffs: services.browserHandoffs,
    /** The team switcher's state, or `undefined` when there is nothing to switch. */
    teamSwitcher: createMemo(() => {
      const teams = services.teams;
      if (!teams || teamOptions().length === 0) return undefined;
      return {
        allowAll: teams.allowAll,
        options: teamOptions(),
        active: teams.active(),
        select: teams.select,
      };
    }),
    onDraftTaskCreated: (taskId: string) => {
      console.log(`Task created: ${taskId}`);
      // Could add announcement here if needed
    },
  };
}

export type DashboardPageVM = ReturnType<typeof createDashboardPageVM>;
