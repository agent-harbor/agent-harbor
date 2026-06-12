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

/** Error envelope returned by the validate endpoint on 4xx / 5xx. */
export interface ValidateScheduleErrorBody {
  error?: string;
  kind?: string;
  message?: string;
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
    super(message ?? body.error ?? body.message ?? `HTTP ${status}`);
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
        signal,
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
        signal,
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
        signal,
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
