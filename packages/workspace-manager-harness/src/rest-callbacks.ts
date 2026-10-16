/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The REST callbacks the manager harness CLI gives the agent loop.
 *
 * A manager inside a task is a TaskOrchestrationSDK client: it authenticates
 * with `Authorization: AhSdkToken <token>` and spawns work as sub-sessions of
 * its task (`POST /api/v1/tasks/{taskId}/sub-sessions`), so the work stays in
 * the task's envelope (its `requires`, tiers and spend ceiling) and, in a
 * hosted deployment, is placed on the organization's executor
 * (`specs/Task-Orchestration-SDK.md` §spawnSession;
 * `specs/REST-Service/API.md` §TaskOrchestrationSDK;
 * `specs/Hosted-Tenant-Isolation.md` §Engines).
 *
 * The SDK credentials arrive in the environment: on a hosted executor the
 * executor redeems the command's single-use credential reference and exports
 * `AH_SDK_TOKEN`, `AH_SDK_BASE_URL`, `AH_TASK_ID` and `AH_PARENT_SESSION_ID`
 * to the harness. Without a token and a task (a local, single-user run with no
 * SDK credentials) the harness keeps creating top-level tasks on the local
 * API, which needs no authentication there.
 */

import type { SessionConfig, SessionInfo } from './harness-types.js';

/** The TaskOrchestrationSDK credentials a placed manager harness runs with. */
export interface SdkEnvironment {
  /** The task-scoped SDK bearer (`AH_SDK_TOKEN`). */
  token: string;
  /** The task the token is scoped to (`AH_TASK_ID`). */
  taskId: string;
  /** The hosted API base, `.../api/v1` (`AH_SDK_BASE_URL`), when given. */
  baseUrl?: string | undefined;
  /** The manager's own session, the fan-out parent (`AH_PARENT_SESSION_ID`). */
  parentSessionId?: string | undefined;
}

/**
 * Read the SDK credentials from `env`. Returns `undefined` unless both
 * `AH_SDK_TOKEN` and `AH_TASK_ID` are set: a token scoped to no known task
 * cannot spawn sub-sessions.
 */
export function sdkEnvironmentFrom(
  env: Record<string, string | undefined>,
): SdkEnvironment | undefined {
  const token = env['AH_SDK_TOKEN']?.trim();
  const taskId = env['AH_TASK_ID']?.trim();
  if (!token || !taskId) {
    return undefined;
  }
  const baseUrl = env['AH_SDK_BASE_URL']?.trim() || undefined;
  const parentSessionId = env['AH_PARENT_SESSION_ID']?.trim() || undefined;
  return { token, taskId, baseUrl, parentSessionId };
}

/**
 * The API base the harness calls: the SDK base URL its credentials name
 * first, then `--api-url`, then the local default.
 */
export function resolveApiUrl(
  sdk: SdkEnvironment | undefined,
  cliApiUrl: string | undefined,
): string {
  return (sdk?.baseUrl ?? cliApiUrl ?? 'http://localhost:8374/api/v1').replace(/\/+$/, '');
}

/** The `fetch` the callbacks use (injectable for tests). */
export type FetchFn = (input: string, init: RequestInit) => Promise<Response>;

/**
 * Build the harness's `createSession` callback.
 *
 * With SDK credentials it spawns a sub-session of the token's task and sends
 * the token; the role comes from the session config (`implementation` when
 * absent), and the agent is the task's to choose. The manager's session is
 * recorded as the sub-session's parent. Without SDK credentials it creates a
 * top-level task on the local API.
 */
export function createRestApiCallbacks(
  apiUrl: string,
  defaultWorkspace: string,
  parentSessionId?: string,
  sdk?: SdkEnvironment,
  fetchFn: FetchFn = fetch,
) {
  const createSdkSubSession = async (
    config: SessionConfig,
    credentials: SdkEnvironment,
  ): Promise<SessionInfo> => {
    if (config.taskId && config.taskId !== credentials.taskId) {
      throw new Error(
        `Failed to create session: the SDK token is scoped to task ${credentials.taskId}, not ${config.taskId}`,
      );
    }
    const role = config.role ?? 'implementation';
    const parent = credentials.parentSessionId ?? parentSessionId;
    const response = await fetchFn(
      `${apiUrl}/tasks/${encodeURIComponent(credentials.taskId)}/sub-sessions`,
      {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          Authorization: `AhSdkToken ${credentials.token}`,
        },
        body: JSON.stringify({
          role,
          prompt: config.prompt,
          ...(parent ? { parentSessionIds: [parent] } : {}),
          ...(config.labels ? { labels: config.labels } : {}),
        }),
      },
    );
    if (!response.ok) {
      const body = await response.text();
      throw new Error(`Failed to create session (${response.status}): ${body}`);
    }
    const data = (await response.json()) as { id?: string; status?: string; agent?: string };
    if (!data.id) {
      throw new Error('No session ID returned');
    }
    const agentType = data.agent ?? config.agent?.type ?? 'task-default';
    return {
      id: data.id,
      status: data.status ?? 'queued',
      taskId: credentials.taskId,
      prompt: config.prompt,
      role,
      agent: { type: agentType, version: config.agent?.version ?? 'latest' },
    };
  };

  const createLocalTask = async (config: SessionConfig): Promise<SessionInfo> => {
    const agentType = config.agent?.type ?? 'claude-code';
    const agentVersion = config.agent?.version ?? 'latest';

    const response = await fetchFn(`${apiUrl}/tasks`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        prompt: config.prompt,
        repo: { mode: 'none' },
        runtime: { type: 'disabled' },
        agents: [
          {
            type: agentType,
            version: agentVersion,
            settings: config.agent?.settings ?? { model: 'sonnet' },
          },
        ],
        output: { format: 'text', flavor: 'native' },
        workspacePath: defaultWorkspace,
        ...(config.taskId ? { parentTaskId: config.taskId } : {}),
        ...(parentSessionId ? { parentSessionId } : {}),
        ...(config.labels ? { labels: config.labels } : {}),
      }),
    });
    if (!response.ok) {
      const body = await response.text();
      throw new Error(`Failed to create session (${response.status}): ${body}`);
    }
    const data = (await response.json()) as {
      task_id?: string;
      session_ids?: string[];
    };
    const sessionId = data.session_ids?.[0];
    if (!sessionId) {
      throw new Error('No session ID returned');
    }
    return {
      id: sessionId,
      status: 'queued',
      taskId: data.task_id,
      prompt: config.prompt,
      role: config.role,
      agent: { type: agentType, version: agentVersion },
    };
  };

  const createSession = async (config: SessionConfig): Promise<SessionInfo> =>
    sdk ? createSdkSubSession(config, sdk) : createLocalTask(config);

  return { createSession };
}
