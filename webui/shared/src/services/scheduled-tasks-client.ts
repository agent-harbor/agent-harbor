/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Lightweight REST client for the Scheduled Tasks subsystem.
 *
 * The WebUI's main `ApiClient` is Effect-based.  This module exposes a small,
 * pure-fetch helper for the call paths used by the Scheduling sub-section of
 * the Launch Options modal (Phase S.8): the validate-schedule endpoint, the
 * scheduled-tasks creation endpoint, and the per-task next-fires endpoint.
 *
 * The thin shape keeps it trivially mockable from vitest (`vi.spyOn(globalThis,
 * 'fetch')`) without forcing the rest of the dialog state machine to be wrapped
 * inside an Effect runtime.
 */
import type { CreateTaskRequest, CreateTaskResponse } from '../api.js';
import { format, t } from '../l10n';

// =============================================================================
// Schedule trigger discriminated union (mirrors the Rust `ScheduleTrigger` enum
// exposed by =POST /api/v1/scheduled-tasks/validate-schedule=).
// =============================================================================

/** Cron trigger using POSIX five-field syntax (no =@reboot=). */
export interface CronScheduleTrigger {
  kind: 'cron';
  expression: string;
}

/** Fixed-interval trigger anchored at task creation. */
export interface IntervalScheduleTrigger {
  kind: 'interval';
  every_secs: number;
  anchor?: string | null;
}

/** RRULE subset trigger (FREQ + BYDAY / BYMONTHDAY / BYHOUR / BYMINUTE / INTERVAL). */
export interface RRuleScheduleTrigger {
  kind: 'r_rule';
  rule: string;
}

export type ScheduleTrigger = CronScheduleTrigger | IntervalScheduleTrigger | RRuleScheduleTrigger;

/** Schedule spec posted to the validate-schedule endpoint. */
export interface ScheduleSpec {
  trigger: ScheduleTrigger;
  /** IANA timezone identifier (e.g. =UTC=, =Europe/London=). */
  timezone: string;
  /** Random jitter in seconds applied to each fire. */
  jitter_secs: number;
  /** Optional natural-language hint persisted alongside the spec. */
  natural_language_hint?: string | null;
}

/** Body for =POST /api/v1/scheduled-tasks/validate-schedule=. */
export interface ValidateScheduleRequest {
  schedule: ScheduleSpec;
  /** Optional anchor for next-fire computation (default: now). */
  after?: string;
  /** Number of next fires to return (default: 5). */
  count?: number;
}

/** Successful response from the validate endpoint. */
export interface ValidateScheduleResponse {
  parsed: ScheduleSpec;
  /** Upcoming wall-clock fires in ISO-8601 UTC. */
  next_fires: string[];
}

/** Error envelope returned by the scheduled-task endpoints on 4xx / 5xx. */
export interface ValidateScheduleErrorBody {
  error?: string;
  kind?: string;
  message?: string;
  /**
   * The server's explanation, shown to the operator. A refused edit of a
   * practice-owned task carries why: the owning Extension and the option that
   * controls the field.
   */
  detail?: string;
  /** The owning Extension of a refused practice-owned task. */
  extension?: string;
  /** The option that controls the refused field, when one does. */
  option?: string | null;
}

// =============================================================================
// Wave D: dashboard list / detail DTOs.
// =============================================================================
//
// Mirrors the server response shapes for =GET /scheduled-tasks=,
// =GET /scheduled-tasks/{id}=, and =GET /scheduled-tasks/{id}/runs=.
// Kept as plain interfaces (no class wrappers) so the WebUI's
// vitest harness can spread mock JSON over them directly.

/** Lifecycle status flag exposed by the REST surface. */
export type ScheduledTaskStatus = 'Enabled' | 'Paused' | 'Disabled';

/** Run-state machine.  Mirrors =ah_domain_types::scheduled_task::RunState=. */
export type ScheduledTaskRunState =
  | 'Pending'
  | 'Running'
  | 'Succeeded'
  | 'Failed'
  | 'Skipped'
  | 'Cancelled'
  | 'Replaced';

/**
 * The owner of a practice-owned scheduled task (Enabled-Practices EP5): the
 * Extension part that materialized it in one instantiation scope. Its
 * recurrence, target, concurrency policy and scope come from the Extension's
 * manifest and options; the server refuses to change them directly or to
 * delete the task, and pause / resume stay allowed.
 */
export interface ScheduledTaskOwnerDto {
  extension: string;
  part_kind: string;
  part_id: string;
  scope:
    | { kind: 'workspace'; workspace_id: string }
    | { kind: 'repository'; workspace_id: string; repository_id: number };
  extension_title?: string | null;
  on_retire?: 'finish' | 'cancel';
  /** Managed field (=recurrence=, =target=, =concurrency_policy=) -> option key. */
  controls?: Record<string, string>;
  /** The part's latest reconciliation failure, naming the part and option. */
  error?: string | null;
}

/** One scheduled-task row as returned by =GET /scheduled-tasks=. */
export interface ScheduledTaskDto {
  id: string;
  tenant_id: string;
  name: string;
  description?: string | null;
  status: ScheduledTaskStatus;
  paused_until?: string | null;
  schedule: ScheduleSpec;
  target: Record<string, unknown>;
  concurrency_policy: 'Allow' | 'Forbid' | 'Replace';
  misfire_policy: Record<string, unknown>;
  history_retention: { max_runs?: number | null; max_age_days?: number | null };
  next_fire_at?: string | null;
  last_fire_at?: string | null;
  last_run_state?: ScheduledTaskRunState | null;
  consecutive_failure_count: number;
  timeout_secs?: number | null;
  notify_on_failure: boolean;
  created_at: string;
  updated_at: string;
  /** The workspace the task is instantiated for (=ws_<ULID>=). */
  workspace_uid?: string | null;
  /** The catalog repository the task is instantiated for. */
  repository_id?: number | null;
  /** The owning practice, or =null= for a manual task. */
  owner?: ScheduledTaskOwnerDto | null;
  /** When reconciliation retired this practice-owned task. */
  retired_at?: string | null;
}

/**
 * "practice <title>" for a practice-owned task (the Extension's title, else
 * its name), or =undefined= for a manual one: how the surfaces label a task
 * a practice manages.
 */
export function managedByLabel(task: Pick<ScheduledTaskDto, 'owner'>): string | undefined {
  const owner = task.owner;
  if (!owner) {
    return undefined;
  }
  const practice = owner.extension_title ?? owner.extension;
  return format(
    t({
      comment: "practice: the Extension's title (or name) that manages the task",
    })`practice ${practice}`,
  );
}

/** Run-history row. */
export interface ScheduledTaskRunDto {
  id: string;
  scheduled_task_id: string;
  tenant_id: string;
  fire_at: string;
  started_at?: string | null;
  ended_at?: string | null;
  state: ScheduledTaskRunState;
  target_session_id?: string | null;
  target_task_id?: string | null;
  error?: string | null;
  skipped_reason?: string | null;
  failure_reason?: string | null;
  metadata_json?: Record<string, unknown> | null;
  created_at: string;
}

/** List-endpoint envelope. */
export interface ScheduledTaskListResponse {
  items: ScheduledTaskDto[];
}

/** Run-list envelope. */
export interface ScheduledTaskRunListResponse {
  items: ScheduledTaskRunDto[];
}

/** Optional query parameters for =listScheduledTasks=. */
export interface ListScheduledTasksParams {
  include_disabled?: boolean;
  paused?: boolean;
}

/** Optional query parameters for =listScheduledTaskRuns=. */
export interface ListRunsParams {
  state?: ScheduledTaskRunState;
  limit?: number;
  since?: string;
}

// =============================================================================
// Client surface
// =============================================================================

/** Configuration for the scheduled-tasks REST helper. */
export interface ScheduledTasksClientOptions {
  /**
   * Base URL for the REST API.  Must include the version segment
   * (e.g. =http://localhost:8080/api/v1=).  No trailing slash is required;
   * any trailing slash is stripped.
   */
  baseUrl: string;
  /** Optional custom fetch (defaults to =globalThis.fetch=). */
  fetch?: typeof fetch;
  /** Optional headers merged into every request. */
  headers?: Record<string, string>;
}

/** Error thrown by the scheduled-tasks client on a non-2xx response. */
export class ScheduledTasksClientError extends Error {
  public readonly status: number;
  public readonly body: ValidateScheduleErrorBody;

  constructor(status: number, body: ValidateScheduleErrorBody, message?: string) {
    // The server's explanation first: a refusal of a practice-owned task's
    // edit names the Extension and the controlling option in =detail=.
    super(message ?? body.detail ?? body.error ?? body.message ?? `HTTP ${status}`);
    this.name = 'ScheduledTasksClientError';
    this.status = status;
    this.body = body;
  }
}

/** Sentinel error thrown when fetch was aborted. */
export class ScheduledTasksAbortError extends Error {
  constructor() {
    super('aborted');
    this.name = 'ScheduledTasksAbortError';
  }
}

/**
 * Thin REST client for the scheduled-tasks endpoints used by the WebUI's
 * Scheduling sub-section.
 */
export class ScheduledTasksClient {
  private readonly baseUrl: string;
  private readonly fetchFn: typeof fetch;
  private readonly headers: Record<string, string>;

  constructor(options: ScheduledTasksClientOptions) {
    this.baseUrl = options.baseUrl.replace(/\/$/, '');
    this.headers = options.headers ?? {};
    const baseFetch = options.fetch ?? globalThis.fetch;
    if (!baseFetch) {
      throw new Error('ScheduledTasksClient: no fetch implementation available');
    }
    // Preserve fetch's window context: wrap to avoid "Illegal invocation".
    this.fetchFn = (...args: Parameters<typeof fetch>) => baseFetch(...args);
  }

  getBaseUrl(): string {
    return this.baseUrl;
  }

  /**
   * Posts to =POST /api/v1/scheduled-tasks/validate-schedule= and returns the
   * parsed spec + next-fire list.  Throws =ScheduledTasksClientError= on a 4xx
   * / 5xx response and =ScheduledTasksAbortError= on abort.
   */
  async validateSchedule(
    req: ValidateScheduleRequest,
    signal?: AbortSignal,
  ): Promise<ValidateScheduleResponse> {
    let response: Response;
    try {
      response = await this.fetchFn(`${this.baseUrl}/scheduled-tasks/validate-schedule`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...this.headers,
        },
        body: JSON.stringify(req),
        signal: signal ?? null,
      });
    } catch (err) {
      if (isAbortError(err, signal)) {
        throw new ScheduledTasksAbortError();
      }
      throw err;
    }

    if (!response.ok) {
      const body = await safeReadErrorBody(response);
      throw new ScheduledTasksClientError(response.status, body);
    }

    return (await response.json()) as ValidateScheduleResponse;
  }

  /**
   * Posts to =POST /api/v1/scheduled-tasks= to create a scheduled task.  Body
   * shape mirrors the regular task-create envelope, but with the schedule spec
   * carried alongside the payload.  The server response is opaque to the
   * dialog — the WebUI threads the returned task identifier back into the
   * dashboard.
   */
  async createScheduledTask(
    body: Record<string, unknown>,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>> {
    let response: Response;
    try {
      response = await this.fetchFn(`${this.baseUrl}/scheduled-tasks`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...this.headers,
        },
        body: JSON.stringify(body),
        signal: signal ?? null,
      });
    } catch (err) {
      if (isAbortError(err, signal)) {
        throw new ScheduledTasksAbortError();
      }
      throw err;
    }

    if (!response.ok) {
      const errBody = await safeReadErrorBody(response);
      throw new ScheduledTasksClientError(response.status, errBody);
    }

    if (response.status === 204) {
      return {};
    }
    const text = await response.text();
    if (text.length === 0) {
      return {};
    }
    return JSON.parse(text) as Record<string, unknown>;
  }

  /**
   * Posts to =POST /api/v1/tasks= for the non-scheduled launch path.  Mirrors
   * =ApiClient.createTask= but uses the same fetch wrapper as the scheduled
   * path, so the dialog can route launch vs. schedule through a single client.
   */
  async createTask(body: CreateTaskRequest, signal?: AbortSignal): Promise<CreateTaskResponse> {
    let response: Response;
    try {
      response = await this.fetchFn(`${this.baseUrl}/tasks`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...this.headers,
        },
        body: JSON.stringify(body),
        signal: signal ?? null,
      });
    } catch (err) {
      if (isAbortError(err, signal)) {
        throw new ScheduledTasksAbortError();
      }
      throw err;
    }

    if (!response.ok) {
      const errBody = await safeReadErrorBody(response);
      throw new ScheduledTasksClientError(response.status, errBody);
    }

    return (await response.json()) as CreateTaskResponse;
  }

  // ===========================================================================
  // Wave D: dashboard list / detail surface.
  // ===========================================================================

  /** =GET /api/v1/scheduled-tasks= — list scheduled tasks for the tenant. */
  async listScheduledTasks(
    params?: ListScheduledTasksParams,
    signal?: AbortSignal,
  ): Promise<ScheduledTaskListResponse> {
    const q = new URLSearchParams();
    if (params?.include_disabled !== undefined) {
      q.set('include_disabled', String(params.include_disabled));
    }
    if (params?.paused !== undefined) {
      q.set('paused', String(params.paused));
    }
    const url = q.size
      ? `${this.baseUrl}/scheduled-tasks?${q.toString()}`
      : `${this.baseUrl}/scheduled-tasks`;
    return this.getJson<ScheduledTaskListResponse>(url, signal);
  }

  /** =GET /api/v1/scheduled-tasks/{id}= — fetch a single task. */
  async getScheduledTask(id: string, signal?: AbortSignal): Promise<ScheduledTaskDto> {
    return this.getJson<ScheduledTaskDto>(
      `${this.baseUrl}/scheduled-tasks/${encodeURIComponent(id)}`,
      signal,
    );
  }

  /** =GET /api/v1/scheduled-tasks/{id}/runs= — list run history. */
  async listRuns(
    id: string,
    params?: ListRunsParams,
    signal?: AbortSignal,
  ): Promise<ScheduledTaskRunListResponse> {
    const q = new URLSearchParams();
    if (params?.state) {
      q.set('state', params.state);
    }
    if (params?.limit !== undefined) {
      q.set('limit', String(params.limit));
    }
    if (params?.since) {
      q.set('since', params.since);
    }
    const base = `${this.baseUrl}/scheduled-tasks/${encodeURIComponent(id)}/runs`;
    const url = q.size ? `${base}?${q.toString()}` : base;
    return this.getJson<ScheduledTaskRunListResponse>(url, signal);
  }

  /** =POST /api/v1/scheduled-tasks/{id}/pause= — pause a task. */
  async pauseScheduledTask(id: string, signal?: AbortSignal): Promise<void> {
    return this.postNoBody(
      `${this.baseUrl}/scheduled-tasks/${encodeURIComponent(id)}/pause`,
      signal,
    );
  }

  /** =POST /api/v1/scheduled-tasks/{id}/resume= — resume a paused task. */
  async resumeScheduledTask(id: string, signal?: AbortSignal): Promise<void> {
    return this.postNoBody(
      `${this.baseUrl}/scheduled-tasks/${encodeURIComponent(id)}/resume`,
      signal,
    );
  }

  /** =POST /api/v1/scheduled-tasks/{id}/trigger= — fire a task immediately. */
  async triggerScheduledTask(
    id: string,
    body?: Record<string, unknown>,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>> {
    return this.postJson(
      `${this.baseUrl}/scheduled-tasks/${encodeURIComponent(id)}/trigger`,
      body ?? {},
      signal,
    );
  }

  /** =DELETE /api/v1/scheduled-tasks/{id}= — soft-delete a task. */
  async deleteScheduledTask(id: string, signal?: AbortSignal): Promise<void> {
    let response: Response;
    try {
      response = await this.fetchFn(`${this.baseUrl}/scheduled-tasks/${encodeURIComponent(id)}`, {
        method: 'DELETE',
        headers: { ...this.headers },
        signal: signal ?? null,
      });
    } catch (err) {
      if (isAbortError(err, signal)) {
        throw new ScheduledTasksAbortError();
      }
      throw err;
    }
    if (!response.ok) {
      const body = await safeReadErrorBody(response);
      throw new ScheduledTasksClientError(response.status, body);
    }
  }

  /** =POST /api/v1/scheduled-tasks/{id}/runs/{run_id}/cancel= — cancel a run. */
  async cancelRun(id: string, runId: string, signal?: AbortSignal): Promise<void> {
    return this.postNoBody(
      `${this.baseUrl}/scheduled-tasks/${encodeURIComponent(id)}/runs/${encodeURIComponent(runId)}/cancel`,
      signal,
    );
  }

  // ---------------------------------------------------------------------------
  // Internal helpers
  // ---------------------------------------------------------------------------

  private async getJson<T>(url: string, signal?: AbortSignal): Promise<T> {
    let response: Response;
    try {
      response = await this.fetchFn(url, {
        method: 'GET',
        headers: { Accept: 'application/json', ...this.headers },
        signal: signal ?? null,
      });
    } catch (err) {
      if (isAbortError(err, signal)) {
        throw new ScheduledTasksAbortError();
      }
      throw err;
    }
    if (!response.ok) {
      const body = await safeReadErrorBody(response);
      throw new ScheduledTasksClientError(response.status, body);
    }
    return (await response.json()) as T;
  }

  private async postJson(
    url: string,
    body: Record<string, unknown>,
    signal?: AbortSignal,
  ): Promise<Record<string, unknown>> {
    let response: Response;
    try {
      response = await this.fetchFn(url, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', ...this.headers },
        body: JSON.stringify(body),
        signal: signal ?? null,
      });
    } catch (err) {
      if (isAbortError(err, signal)) {
        throw new ScheduledTasksAbortError();
      }
      throw err;
    }
    if (!response.ok) {
      const errBody = await safeReadErrorBody(response);
      throw new ScheduledTasksClientError(response.status, errBody);
    }
    if (response.status === 204) {
      return {};
    }
    const text = await response.text();
    if (text.length === 0) {
      return {};
    }
    return JSON.parse(text) as Record<string, unknown>;
  }

  private async postNoBody(url: string, signal?: AbortSignal): Promise<void> {
    let response: Response;
    try {
      response = await this.fetchFn(url, {
        method: 'POST',
        headers: { ...this.headers },
        signal: signal ?? null,
      });
    } catch (err) {
      if (isAbortError(err, signal)) {
        throw new ScheduledTasksAbortError();
      }
      throw err;
    }
    if (!response.ok) {
      const body = await safeReadErrorBody(response);
      throw new ScheduledTasksClientError(response.status, body);
    }
  }
}

// =============================================================================
// Helpers
// =============================================================================

async function safeReadErrorBody(response: Response): Promise<ValidateScheduleErrorBody> {
  try {
    const text = await response.text();
    if (text.length === 0) {
      return {};
    }
    return JSON.parse(text) as ValidateScheduleErrorBody;
  } catch {
    return {};
  }
}

function isAbortError(err: unknown, signal: AbortSignal | undefined): boolean {
  if (signal?.aborted) {
    return true;
  }
  if (typeof err === 'object' && err !== null && 'name' in err) {
    const name = (err as { name?: string }).name;
    return name === 'AbortError';
  }
  return false;
}

/**
 * Convenience standalone function — wraps =new ScheduledTasksClient({ baseUrl
 * }).validateSchedule(...)= for callers that just want to fire a one-shot
 * validation without holding onto the client instance.  Primarily exists for
 * tests + for the dialog's debouncer.
 */
export async function validateSchedule(
  baseUrl: string,
  req: ValidateScheduleRequest,
  signal?: AbortSignal,
): Promise<ValidateScheduleResponse> {
  return new ScheduledTasksClient({ baseUrl }).validateSchedule(req, signal);
}
