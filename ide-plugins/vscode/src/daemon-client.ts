/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createApiClient, type ApiClient } from '@agent-harbor/rest-client';
import { createSSEClient, type SSEClient, type SSEClientOptions } from '@agent-harbor/sse-client';

export interface HealthResponse {
  status: string;
  timestamp?: string | number;
}

export interface PlatformCapabilitiesResponse {
  mode: string;
  auth: boolean;
  billing: boolean;
  teams: boolean;
  managedExecutors: boolean;
  pdfExport: boolean;
  [key: string]: unknown;
}

export interface DaemonProbeResult {
  baseUrl: string;
  apiBaseUrl: string;
  health: HealthResponse;
  capabilities: PlatformCapabilitiesResponse;
  probedAt: string;
}

export interface DaemonClientOptions {
  fetch?: typeof fetch;
  requestTimeoutMs?: number;
}

export class DaemonClientError extends Error {
  constructor(
    message: string,
    readonly url: string,
    readonly status?: number,
    options?: ErrorOptions,
  ) {
    super(message, options);
    this.name = 'DaemonClientError';
  }
}

const DEFAULT_REQUEST_TIMEOUT_MS = 750;

function defaultFetch(...args: Parameters<typeof fetch>): ReturnType<typeof fetch> {
  return fetch(...args);
}

export function normalizeDaemonUrl(value: string): string {
  const trimmed = value.trim();
  if (!trimmed) {
    throw new DaemonClientError('daemon URL is empty', value);
  }

  const withProtocol = /^[a-z][a-z0-9+.-]*:\/\//i.test(trimmed) ? trimmed : `http://${trimmed}`;
  const parsed = new URL(withProtocol);
  parsed.pathname = parsed.pathname.replace(/\/+$/, '');
  parsed.search = '';
  parsed.hash = '';
  return parsed.toString().replace(/\/$/, '');
}

function apiBaseUrl(baseUrl: string): string {
  return `${baseUrl}/api/v1`;
}

async function fetchJson<T>(fetchFn: typeof fetch, url: string, timeoutMs: number): Promise<T> {
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), timeoutMs);

  try {
    const response = await fetchFn(url, {
      headers: { Accept: 'application/json' },
      signal: controller.signal,
    });
    if (!response.ok) {
      throw new DaemonClientError(
        `daemon request failed with HTTP ${response.status}`,
        url,
        response.status,
      );
    }
    return (await response.json()) as T;
  } catch (error) {
    if (error instanceof DaemonClientError) {
      throw error;
    }
    throw new DaemonClientError(`daemon request failed: ${String(error)}`, url, undefined, {
      cause: error,
    });
  } finally {
    clearTimeout(timeout);
  }
}

async function fetchFirstJson<T>(
  fetchFn: typeof fetch,
  urls: string[],
  timeoutMs: number,
): Promise<T> {
  let lastError: unknown;
  for (const url of urls) {
    try {
      return await fetchJson<T>(fetchFn, url, timeoutMs);
    } catch (error) {
      lastError = error;
    }
  }

  const message =
    lastError instanceof Error ? lastError.message : `daemon request failed: ${String(lastError)}`;
  throw new DaemonClientError(message, urls.join(', '), undefined, { cause: lastError });
}

export class AgentHarborDaemonClient {
  readonly baseUrl: string;
  readonly apiBaseUrl: string;
  readonly rest: ApiClient;

  private readonly fetchFn: typeof fetch;
  private readonly requestTimeoutMs: number;

  constructor(baseUrl: string, options: DaemonClientOptions = {}) {
    this.baseUrl = normalizeDaemonUrl(baseUrl);
    this.apiBaseUrl = apiBaseUrl(this.baseUrl);
    this.fetchFn = options.fetch ?? defaultFetch;
    this.requestTimeoutMs = options.requestTimeoutMs ?? DEFAULT_REQUEST_TIMEOUT_MS;
    this.rest = createApiClient({ baseUrl: this.apiBaseUrl, fetch: this.fetchFn });
  }

  async health(): Promise<HealthResponse> {
    return fetchFirstJson<HealthResponse>(
      this.fetchFn,
      [`${this.apiBaseUrl}/healthz`, `${this.baseUrl}/api/health`, `${this.baseUrl}/health`],
      this.requestTimeoutMs,
    );
  }

  async capabilities(): Promise<PlatformCapabilitiesResponse> {
    return fetchJson<PlatformCapabilitiesResponse>(
      this.fetchFn,
      `${this.apiBaseUrl}/platform/capabilities`,
      this.requestTimeoutMs,
    );
  }

  async probe(): Promise<DaemonProbeResult> {
    const [health, capabilities] = await Promise.all([this.health(), this.capabilities()]);
    return {
      baseUrl: this.baseUrl,
      apiBaseUrl: this.apiBaseUrl,
      health,
      capabilities,
      probedAt: new Date().toISOString(),
    };
  }

  createSessionEventsClient(sessionId: string, options: SSEClientOptions = {}): SSEClient {
    return createSSEClient(
      `${this.apiBaseUrl}/sessions/${encodeURIComponent(sessionId)}/events`,
      options,
    );
  }

  createEditorWindowEventsClient(windowId: string, options: SSEClientOptions = {}): SSEClient {
    return createSSEClient(
      `${this.apiBaseUrl}/editor/windows/${encodeURIComponent(windowId)}/events`,
      options,
    );
  }
}

export function createDaemonClient(
  baseUrl: string,
  options?: DaemonClientOptions,
): AgentHarborDaemonClient {
  return new AgentHarborDaemonClient(baseUrl, options);
}
