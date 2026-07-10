/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Server-side data fetching for SSR
// This file contains server functions that fetch data from the API server during SSR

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

  return {
    id: raw.id ?? '',
    tenantId: raw.tenantId ?? raw.tenant_id,
    projectId: raw.projectId ?? raw.project_id,
    status: raw.status ?? 'queued',
    createdAt,
    prompt,
    vcs,
    runtime,
    workspace: raw.workspace,
    agent,
    labels: raw.labels ?? raw.task?.labels,
    agentfsBranchId: raw.agentfsBranchId ?? raw.agentfs_branch_id,
    baseSnapshot: raw.baseSnapshot ?? raw.base_snapshot,
    headSnapshot: raw.headSnapshot ?? raw.head_snapshot,
    links,
    recent_events: raw.recent_events,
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
  page?: number;
  perPage?: number;
}): Promise<SessionsResponse> {
  'use server';

  try {
    const queryParams = new URLSearchParams();
    if (params?.status) queryParams.append('status', params.status);
    if (params?.projectId) queryParams.append('project_id', params.projectId);
    if (params?.tenantId) queryParams.append('tenant_id', params.tenantId);
    if (params?.page) queryParams.append('page', params.page.toString());
    if (params?.perPage) queryParams.append('perPage', params.perPage.toString());

    const url = `${API_BASE_URL}/api/v1/sessions${queryParams.toString() ? `?${queryParams.toString()}` : ''}`;

    logger.log(`[SSR] Fetching sessions from: ${url}`);

    const response = await fetch(url, {
      headers: {
        Accept: 'application/json',
      },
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
      headers: {
        Accept: 'application/json',
      },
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
 * Fetch drafts from the API server during SSR
 */
export const getDrafts = cache(async (): Promise<DraftTask[]> => {
  'use server';

  try {
    const url = `${API_BASE_URL}/api/v1/drafts`;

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
}, 'drafts');
