/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Server-side data fetching for SSR
// This file contains server functions that fetch data from the API server during SSR

import { format, t } from '@agent-harbor/webui-shared/l10n';
import { cache } from '@solidjs/router';
import { DraftTask, Session, TaskResponse } from './api.js';
import { resolveServerApiTarget } from './api-target';

// Simple logger that respects quiet mode for testing
const logger = {
  log: (...args: unknown[]) => {
    const isQuietMode = process.env['QUIET_MODE'] === 'true' || process.env['NODE_ENV'] === 'test';
    if (!isQuietMode) {
      console.log(...args);
    }
  },
};

// API base URL for SSR. In dev, this should match the Vite proxy target so
// server-rendered data and browser-side /api/v1 requests observe the same API.
const API_BASE_URL = resolveServerApiTarget();

/**
 * Build request headers for an SSR data fetch, carrying the active team when one
 * is selected (Org-Team OT4).
 *
 * `X-AH-Team` mirrors the REST client's active-team header (`AuthConfig::team_id`
 * → `X-AH-Team`): the server treats it as a hint that is re-verified against live
 * team membership before scoping, so a stale/forged value fails closed to the
 * org-level view. An absent team means the org-level view (today's behavior).
 */
function teamAwareHeaders(activeTeam?: string): Record<string, string> {
  const headers: Record<string, string> = { Accept: 'application/json' };
  if (activeTeam) {
    headers['X-AH-Team'] = activeTeam;
  }
  return headers;
}

/** One entry in the dashboard team switcher (Org-Team OT4). */
export interface TeamOption {
  /** The owning org (the isolation boundary; unchanged by team selection). */
  orgId: string;
  /** The active team, or undefined for the org-level view. */
  teamId?: string;
  /** Human-readable label shown in the switcher. */
  label: string;
}

/**
 * Fetch the teams/orgs the signed-in user can switch between (Org-Team OT4).
 *
 * The list feeds the dashboard team switcher. It reads from the extended
 * `/api/v1/user/me` payload (OT7 wires the real membership list there); until
 * that lands, a missing `teams` field yields an empty switcher rather than an
 * error, so the org-level view keeps working.
 */
export async function getUserTeams(): Promise<TeamOption[]> {
  'use server';

  try {
    const url = `${API_BASE_URL}/api/v1/user/me`;
    const response = await fetch(url, { headers: { Accept: 'application/json' } });
    if (!response.ok) {
      return [];
    }
    const data = (await response.json()) as {
      teams?: Array<{ org_id?: string; team_id?: string; label?: string; name?: string }>;
    };
    const teams = Array.isArray(data.teams) ? data.teams : [];
    return teams
      .filter(team => typeof team.org_id === 'string')
      .map(team => ({
        orgId: team.org_id as string,
        ...(typeof team.team_id === 'string' ? { teamId: team.team_id } : {}),
        label: team.label ?? team.name ?? team.team_id ?? format(t({ ctx: 'noun' })`Team`),
      }));
  } catch (error) {
    console.error('[SSR] Error fetching user teams:', error);
    return [];
  }
}

// Response format matching ah-rest-api-contract SessionListResponse
export interface SessionsResponse {
  items: Session[];
  nextPage?: string; // Optional next page cursor
  total?: number; // Total number of sessions
}

// Response format matching ah-rest-api-contract LongHorizonTaskListResponse.
export interface TasksResponse {
  tasks: TaskResponse[];
  nextPage?: string;
  total?: number;
}

/**
 * Transform a session from the Rust REST API wire format to the TypeScript Session type.
 *
 * The Rust API (ah-rest-api-contract) returns sessions with snake_case field names
 * and nested structures (e.g., task.prompt, agent.agent.software), while the
 * TypeScript Session type uses camelCase and a flatter structure (e.g., prompt at root,
 * agent.type). This function normalizes the wire format.
 *
 * Handles both wire format and already-normalized data gracefully.
 */
function transformApiSession(apiSession: Record<string, unknown>): Session {
  // Access nested or flat fields with fallbacks for both formats
  const raw = apiSession as any;

  // prompt: Rust has task.prompt, TS has prompt at root
  const prompt: string = raw.prompt ?? raw.task?.prompt ?? '';

  // agent: Rust has { agent: { software, version }, model, count, settings }
  //        TS has { type, version, settings }
  let agent: Session['agent'];
  if (raw.agent?.type && typeof raw.agent.type === 'string' && raw.agent.type !== 'local') {
    // Already in TS format (has type as a string agent identifier, not RuntimeType)
    agent = raw.agent;
  } else if (raw.agent?.agent?.software) {
    // Rust wire format: agent.agent.software → agent.type
    agent = {
      type: raw.agent.agent.software,
      version: raw.agent.agent.version ?? 'latest',
      settings: raw.agent.settings,
    };
  } else {
    agent = { type: 'unknown', version: 'latest' };
  }

  // vcs: Both formats use snake_case (repo_url, branch, commit)
  const vcs: Session['vcs'] = raw.vcs ?? {};

  // runtime: Rust has { type: RuntimeType }, TS also has { type: string }
  // Both formats are compatible
  const runtime: Session['runtime'] = raw.runtime ?? { type: 'local' };

  // links: Rust has { self, events, logs }, TS matches
  const links: Session['links'] = raw.links ?? { self: '', events: '', logs: '' };

  // createdAt: Rust has started_at, TS expects createdAt
  const createdAt: string =
    raw.createdAt ?? raw.created_at ?? raw.started_at ?? new Date().toISOString();

  // updatedAt: falls back to createdAt when the payload predates the field
  const updatedAt: string = raw.updatedAt ?? raw.updated_at ?? raw.ended_at ?? createdAt;

  return {
    id: raw.id ?? '',
    tenantId: raw.tenantId ?? raw.org_id ?? raw.tenant_id,
    projectId: raw.projectId ?? raw.project_id,
    status: raw.status ?? 'queued',
    createdAt,
    updatedAt,
    prompt,
    ...(typeof raw.description === 'string' ? { description: raw.description } : {}),
    vcs,
    runtime,
    workspace: raw.workspace,
    agent,
    labels: raw.labels ?? raw.task?.labels,
    agentharborfsBranchId: raw.agentharborfsBranchId ?? raw.agentharborfs_branch_id,
    baseSnapshot: raw.baseSnapshot ?? raw.base_snapshot,
    headSnapshot: raw.headSnapshot ?? raw.head_snapshot,
    links,
    recent_events: raw.recent_events,
    awaiting_input: raw.awaiting_input,
    awaiting_input_source: raw.awaiting_input_source,
    failure_reason: raw.failure_reason,
    reported_outcome: raw.reported_outcome,
  };
}

/**
 * Fetch sessions from the API server during SSR
 * NOTE: Caching removed to support tenant/project isolation in tests
 */
export async function getSessions(params?: {
  status?: string;
  projectId?: string;
  tenantId?: string;
  activeTeam?: string;
  page?: number;
  perPage?: number;
}): Promise<SessionsResponse> {
  'use server';

  try {
    const queryParams = new URLSearchParams();
    if (params?.status) queryParams.append('status', params.status);
    if (params?.projectId) queryParams.append('project_id', params.projectId);
    if (params?.tenantId) queryParams.append('org_id', params.tenantId);
    if (params?.page) queryParams.append('page', params.page.toString());
    if (params?.perPage) queryParams.append('perPage', params.perPage.toString());

    const url = `${API_BASE_URL}/api/v1/sessions${queryParams.toString() ? `?${queryParams.toString()}` : ''}`;

    logger.log(`[SSR] Fetching sessions from: ${url}`);

    const response = await fetch(url, {
      // Org-Team OT4: carry the active team on the SSR fetch so the dashboard is
      // scoped to the currently-selected team. `X-AH-Team` mirrors the REST
      // client header; the server re-verifies it against live membership.
      headers: teamAwareHeaders(params?.activeTeam),
    });

    if (!response.ok) {
      console.error(`[SSR] Failed to fetch sessions: ${response.status} ${response.statusText}`);
      throw new Error(`Failed to fetch sessions: ${response.statusText}`);
    }

    const data = await response.json();
    // Transform from Rust wire format (snake_case, task.prompt, agent.agent.software)
    // to TypeScript Session format (camelCase, prompt at root, agent.type)
    const items = (data.items || []).map(transformApiSession);
    logger.log(`[SSR] Fetched ${items.length} sessions`);

    return { items, total: data.total, nextPage: data.next_page };
  } catch (error) {
    console.error('[SSR] Error fetching sessions:', error);
    // Return empty result on error to prevent SSR failure
    return {
      items: [],
      total: 0,
    };
  }
}

/**
 * Fetch logical tasks from the API server during SSR.
 */
export async function getTasks(params?: {
  status?: string;
  loopType?: string;
  workspacePath?: string;
  activeTeam?: string;
  limit?: number;
  offset?: number;
}): Promise<TasksResponse> {
  'use server';

  try {
    const queryParams = new URLSearchParams();
    if (params?.status) queryParams.append('status', params.status);
    if (params?.loopType) queryParams.append('loop_type', params.loopType);
    if (params?.workspacePath) queryParams.append('workspace_path', params.workspacePath);
    if (params?.limit != null) queryParams.append('limit', params.limit.toString());
    if (params?.offset != null) queryParams.append('offset', params.offset.toString());

    const url = `${API_BASE_URL}/api/v1/tasks${queryParams.toString() ? `?${queryParams.toString()}` : ''}`;

    logger.log(`[SSR] Fetching tasks from: ${url}`);

    const response = await fetch(url, {
      // Org-Team OT4: scope the task list to the active team (see getSessions).
      headers: teamAwareHeaders(params?.activeTeam),
    });

    if (!response.ok) {
      console.error(`[SSR] Failed to fetch tasks: ${response.status} ${response.statusText}`);
      throw new Error(`Failed to fetch tasks: ${response.statusText}`);
    }

    const data = await response.json();
    const tasks = Array.isArray(data.tasks) ? data.tasks : [];
    logger.log(`[SSR] Fetched ${tasks.length} tasks`);

    return { tasks, total: data.total, nextPage: data.next_page };
  } catch (error) {
    console.error('[SSR] Error fetching tasks:', error);
    return {
      tasks: [],
      total: 0,
    };
  }
}

/**
 * Fetch agents list from the API server during SSR
 */
export const getAgents = cache(async (): Promise<Array<{ type: string; version: string }>> => {
  'use server';

  try {
    const url = `${API_BASE_URL}/api/v1/agents`;

    logger.log(`[SSR] Fetching agents from: ${url}`);

    const response = await fetch(url, {
      headers: {
        Accept: 'application/json',
      },
    });

    if (!response.ok) {
      console.error(`[SSR] Failed to fetch agents: ${response.status} ${response.statusText}`);
      // Return default agents on error
      return [
        { type: 'claude-code', version: 'latest' },
        { type: 'openhands', version: 'latest' },
      ];
    }

    const data = await response.json();
    return data.agents || [];
  } catch (error) {
    console.error('[SSR] Error fetching agents:', error);
    // Return default agents on error
    return [
      { type: 'claude-code', version: 'latest' },
      { type: 'openhands', version: 'latest' },
    ];
  }
}, 'agents');

/**
 * Fetch drafts from the API server during SSR.
 *
 * Takes the same optional tenant/project scope as {@link getSessions}. Without
 * it the request resolves to the mock server's default tenant, so a Playwright
 * spec that seeded drafts under its own `org_id` via `__mock__/state` got an
 * empty list back and the dashboard fell through to `createFallbackDraft()` —
 * meaning dashboard draft specs exercised the fallback draft rather than their
 * own fixture.
 */
export const getDrafts = cache(
  async (params?: { tenantId?: string; projectId?: string }): Promise<DraftTask[]> => {
    'use server';

    try {
      const queryParams = new URLSearchParams();
      if (params?.tenantId) queryParams.append('org_id', params.tenantId);
      if (params?.projectId) queryParams.append('project_id', params.projectId);
      const query = queryParams.toString();
      const url = `${API_BASE_URL}/api/v1/drafts${query ? `?${query}` : ''}`;

      logger.log(`[SSR] Fetching drafts from: ${url}`);

      const response = await fetch(url, {
        headers: {
          Accept: 'application/json',
        },
      });

      if (!response.ok) {
        console.error(`[SSR] Failed to fetch drafts: ${response.status} ${response.statusText}`);
        return [];
      }

      const data = await response.json();
      logger.log(`[SSR] Fetched ${data.items?.length || 0} drafts`);
      return data.items || [];
    } catch (error) {
      console.error('[SSR] Error fetching drafts:', error);
      return [];
    }
  },
  'drafts',
);
