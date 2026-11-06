/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the dashboard's ViewModel may reach (specs/WebUI-Testing-Architecture.md,
 * WTA-AREQ9). The dashboard has three routes (`index.csr.tsx`, which the CSR
 * build promotes to `index.tsx`, `index.tsx` and `index.ssr.tsx`) that share one
 * page and differ in where the data comes from, how a team is chosen and whether
 * the plugin inbox exists. All of that is in the services a route supplies; the
 * ViewModel and the View are the same for all three, and a Storybook story
 * supplies a fake.
 *
 * The reads are reactive handles, not promises: a route builds them with the
 * router's `createAsync` (which is also how the server-rendered route gets its
 * data pre-rendered), so building the services must happen in the route's
 * component body, under its reactive owner. That is why a route obtains a
 * factory (`DashboardServicesFactory`), not a ready object.
 */

import type { DraftTask, apiClient } from '../../lib/api.js';
import type { SessionsResponse, TasksResponse } from '../../lib/server-data.js';
import type { RepositoryCatalog } from '../../state/repository-catalog';
import type {
  SessionDiffRead,
  SessionShareCreate,
  SessionEventsSubscribe,
} from '../../contexts/SessionCardServicesContext';

/** The agents the server offers: `GET /api/v1/agents`. */
export type AgentsResponse = Awaited<ReturnType<typeof apiClient.listAgents>>;

/** One team the signed-in user can switch to. */
export interface TeamOption {
  id: string;
  label: string;
}

/** The team switcher, when the user belongs to teams. */
export interface DashboardTeams {
  /** Whether an "All teams" button precedes the teams (the server-rendered route). */
  allowAll: boolean;
  options: () => TeamOption[];
  /** The selected team; `undefined` is "all teams" where that is offered. */
  active: () => string | undefined;
  /** Select a team (or `undefined` for all teams). The route decides what that changes. */
  select: (teamId: string | undefined) => void;
}

/** The experimental plugin inbox surface (off unless `experimental.plugins`). */
export interface DashboardPluginInbox {
  enabled: () => boolean;
  inboxUrl: () => string;
  eventsUrl: () => string;
  /** The viewer's tenant, which the inbox stream is bound to. */
  tenant: () => string | undefined;
}

export interface DashboardServices {
  /** The dashboard's reads; each is `undefined` until it settles. */
  data: {
    tasks: () => TasksResponse | undefined;
    sessions: () => SessionsResponse | undefined;
    drafts: () => DraftTask[] | undefined;
    /** Absent where the route reads no agents (the server-rendered one). */
    agents?: () => AgentsResponse | undefined;
  };
  /** Absent where the route has no team switcher. */
  teams?: DashboardTeams;
  /** Absent where the route has no plugin inbox. */
  pluginInbox?: DashboardPluginInbox;
  /** For the draft cards' repository and branch selectors; absent on the server. */
  repositoryCatalog?: RepositoryCatalog;
  /** The live session event subscription the session cards follow their sessions through. */
  events?: SessionEventsSubscribe;
  /** A finished session card's change summary read. */
  diffSession?: SessionDiffRead;
  /** The share dialog's link minting. */
  createShare?: SessionShareCreate;
}

/** Builds a route's services. Called once, in the route's component body. */
export type DashboardServicesFactory = () => DashboardServices;
