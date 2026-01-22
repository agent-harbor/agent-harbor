/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * REST API client for the Agent Harbor REST service.
 *
 * Provides typed methods for interacting with the Agent Harbor REST API,
 * including task creation, session management, and feedback operations.
 *
 * @see webui/app/src/lib/api.ts for the original browser-based client
 */

import type {
  AgentConfig,
  ApiError,
  Delivery,
  OutputConfig,
  Repository,
  Runtime,
} from '../types.js';

// =============================================================================
// Request/Response Types
// =============================================================================

/**
 * Request body for creating a new task.
 */
export interface CreateTaskRequest {
  tenantId?: string;
  projectId?: string;
  prompt: string;
  repo: Repository;
  runtime: Runtime;
  agent: AgentConfig;
  /** Local filesystem path for in-place task execution */
  workspace_path?: string;
  /** Working copy mode: 'in_place', 'git_worktree', 'overlay', 'snapshot' */
  working_copy_mode?: string;
  delivery?: Delivery;
  output: OutputConfig;
  labels?: Record<string, string>;
  webhooks?: Array<{
    event: string;
    url: string;
  }>;
}

/**
 * Response from task creation.
 */
export interface CreateTaskResponse {
  session_ids: string[];
  status: string;
  links: {
    self: string;
    events: string;
    logs: string;
  };
}

/**
 * Session status values.
 */
export type SessionStatus =
  | 'queued'
  | 'provisioning'
  | 'running'
  | 'pausing'
  | 'paused'
  | 'resuming'
  | 'stopping'
  | 'stopped'
  | 'completed'
  | 'failed'
  | 'cancelled';

/**
 * Session information from the API.
 */
export interface Session {
  id: string;
  tenantId?: string;
  projectId?: string;
  status: SessionStatus;
  createdAt: string;
  prompt: string;
  repo: Repository;
  runtime: Runtime;
  agent: AgentConfig;
  delivery?: Delivery;
  labels?: Record<string, string>;
  links: {
    self: string;
    events: string;
    logs: string;
  };
  /** Last 3 events for SSR pre-population (active sessions only) */
  recent_events?: SessionEvent[];
}

/**
 * Paginated list of sessions.
 */
export interface SessionsListResponse {
  items: Session[];
  pagination: {
    page: number;
    perPage: number;
    total: number;
    totalPages: number;
  };
}

/**
 * Session event types for SSE streaming.
 */
export type SessionEvent =
  | StatusEvent
  | LogEvent
  | ProgressEvent
  | ThinkingEvent
  | ToolExecutionEvent
  | FileEditEvent;

export interface StatusEvent {
  type: 'status';
  sessionId: string;
  status: string;
  ts: string;
}

export interface LogEvent {
  type: 'log';
  sessionId: string;
  level: string;
  message: string;
  ts: string;
}

export interface ProgressEvent {
  type: 'progress';
  sessionId: string;
  progress: number;
  stage: string;
  ts: string;
}

export interface ThinkingEvent {
  type: 'thinking';
  sessionId: string;
  thought: string;
  ts: string;
}

export interface ToolExecutionEvent {
  type: 'tool_execution';
  sessionId: string;
  tool_name: string;
  tool_args: Record<string, unknown>;
  tool_output?: string;
  tool_status?: string;
  last_line?: string;
  ts: string;
}

export interface FileEditEvent {
  type: 'file_edit';
  sessionId: string;
  file_path: string;
  lines_added?: number;
  lines_removed?: number;
  diff_preview?: string;
  ts: string;
}

/**
 * Log entry from session logs.
 */
export interface LogEntry {
  level: string;
  message: string;
  ts: string;
}

/**
 * Response from session logs endpoint.
 */
export interface LogsResponse {
  logs: LogEntry[];
}

/**
 * Agent type metadata.
 */
export interface AgentType {
  type: string;
  versions: string[];
  settingsSchemaRef?: string;
}

/**
 * Runtime type metadata.
 */
export interface RuntimeType {
  type: string;
  images?: string[];
  paths?: string[];
  sandboxProfiles?: string[];
}

// =============================================================================
// Error Types
// =============================================================================

/**
 * Custom error class for API errors.
 *
 * Wraps the API error response with additional context.
 */
export class ApiClientError extends Error {
  constructor(
    message: string,
    public readonly status: number,
    public readonly apiError?: ApiError,
  ) {
    super(message);
    this.name = 'ApiClientError';
  }
}

// =============================================================================
// API Client
// =============================================================================

/**
 * REST API client for Agent Harbor.
 *
 * Provides typed methods for interacting with the Agent Harbor REST API.
 * Uses Node.js native fetch for HTTP requests.
 */
export class ApiClient {
  private readonly baseUrl: string;

  /**
   * Creates a new API client instance.
   *
   * @param baseUrl - Base URL for the Agent Harbor REST API (e.g., 'http://localhost:8080/api/v1')
   */
  constructor(baseUrl: string) {
    // Ensure base URL doesn't have trailing slash
    this.baseUrl = baseUrl.replace(/\/$/, '');
  }

  /**
   * Makes an HTTP request to the API.
   *
   * @param endpoint - API endpoint (e.g., '/tasks')
   * @param options - Fetch options
   * @returns Parsed JSON response
   * @throws ApiClientError if the request fails
   */
  private async request<T>(endpoint: string, options: RequestInit = {}): Promise<T> {
    const url = `${this.baseUrl}${endpoint}`;

    const response = await fetch(url, {
      headers: {
        'Content-Type': 'application/json',
        ...options.headers,
      },
      ...options,
    });

    if (!response.ok) {
      const errorData: ApiError = await response.json().catch(() => ({
        type: 'unknown',
        title: 'Network Error',
        status: response.status,
        detail: response.statusText,
      }));

      throw new ApiClientError(
        `API request failed: ${errorData.title} - ${errorData.detail}`,
        response.status,
        errorData,
      );
    }

    // Handle 204 No Content responses
    if (response.status === 204) {
      return undefined as T;
    }

    return response.json() as Promise<T>;
  }

  // ===========================================================================
  // Task Operations
  // ===========================================================================

  /**
   * Creates a new task.
   *
   * @param data - Task creation request data
   * @returns Task creation response with session IDs
   */
  async createTask(data: CreateTaskRequest): Promise<CreateTaskResponse> {
    return this.request('/tasks', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  // ===========================================================================
  // Session Operations
  // ===========================================================================

  /**
   * Lists sessions with optional filtering.
   *
   * @param params - Optional filter parameters
   * @returns Paginated list of sessions
   */
  async listSessions(params?: {
    status?: string;
    projectId?: string;
    page?: number;
    perPage?: number;
  }): Promise<SessionsListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.status) searchParams.set('status', params.status);
    if (params?.projectId) searchParams.set('projectId', params.projectId);
    if (params?.page) searchParams.set('page', params.page.toString());
    if (params?.perPage) searchParams.set('perPage', params.perPage.toString());

    const query = searchParams.toString();
    return this.request(`/sessions${query ? `?${query}` : ''}`);
  }

  /**
   * Gets a specific session by ID.
   *
   * @param id - Session ID
   * @returns Session details
   */
  async getSession(id: string): Promise<Session> {
    return this.request(`/sessions/${id}`);
  }

  /**
   * Stops a running session.
   *
   * @param id - Session ID
   * @returns Status response
   */
  async stopSession(id: string): Promise<{ status: string }> {
    return this.request(`/sessions/${id}/stop`, {
      method: 'POST',
    });
  }

  /**
   * Cancels a session.
   *
   * @param id - Session ID
   */
  async cancelSession(id: string): Promise<void> {
    await this.request(`/sessions/${id}`, {
      method: 'DELETE',
    });
  }

  /**
   * Pauses a running session.
   *
   * @param id - Session ID
   * @returns Status response
   */
  async pauseSession(id: string): Promise<{ status: string }> {
    return this.request(`/sessions/${id}/pause`, {
      method: 'POST',
    });
  }

  /**
   * Resumes a paused session.
   *
   * @param id - Session ID
   * @returns Status response
   */
  async resumeSession(id: string): Promise<{ status: string }> {
    return this.request(`/sessions/${id}/resume`, {
      method: 'POST',
    });
  }

  /**
   * Gets session logs.
   *
   * @param id - Session ID
   * @param tail - Optional number of lines to return from the end
   * @returns Log entries
   */
  async getSessionLogs(id: string, tail?: number): Promise<LogsResponse> {
    const params = tail ? `?tail=${tail}` : '';
    return this.request(`/sessions/${id}/logs${params}`);
  }

  /**
   * Sends a follow-up message to a session.
   *
   * This is used to send additional context or instructions to an active session,
   * such as feedback responses or verification results.
   *
   * @param id - Session ID
   * @param message - Message content
   * @returns Status response
   */
  async sendMessage(id: string, message: string): Promise<{ status: string }> {
    return this.request(`/sessions/${id}/messages`, {
      method: 'POST',
      body: JSON.stringify({ message }),
    });
  }

  // ===========================================================================
  // Metadata Operations
  // ===========================================================================

  /**
   * Lists available agent types.
   *
   * @returns List of agent types with their versions
   */
  async listAgents(): Promise<{ items: AgentType[] }> {
    return this.request('/agents');
  }

  /**
   * Lists available runtime types.
   *
   * @returns List of runtime types
   */
  async listRuntimes(): Promise<{ items: RuntimeType[] }> {
    return this.request('/runtimes');
  }

  // ===========================================================================
  // SSE Event Streaming
  // ===========================================================================

  /**
   * Gets the SSE events URL for a session.
   *
   * Use this URL with the SSE client to subscribe to real-time events.
   *
   * @param id - Session ID
   * @returns SSE events endpoint URL
   */
  getSessionEventsUrl(id: string): string {
    return `${this.baseUrl}/sessions/${id}/events`;
  }
}

/**
 * Creates a new API client with default configuration.
 *
 * @param baseUrl - Base URL for the Agent Harbor REST API
 * @returns Configured API client instance
 */
export function createApiClient(baseUrl: string): ApiClient {
  return new ApiClient(baseUrl);
}
