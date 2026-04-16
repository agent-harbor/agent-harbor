/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * REST API client for Agent Harbor.
 *
 * Provides typed methods for interacting with the Agent Harbor REST API,
 * including task creation, session management, and metadata operations.
 *
 * @example
 * ```typescript
 * import { ApiClient, createApiClient } from '@agent-harbor/rest-client';
 *
 * // Create a client
 * const client = createApiClient('http://localhost:8080/api/v1');
 *
 * // Create a task
 * const response = await client.createTask({
 *   prompt: 'Fix the bug in main.ts',
 *   repo: { mode: 'git', url: 'https://github.com/example/repo' },
 *   runtime: { type: 'devcontainer' },
 *   agent: { type: 'claude-code', version: 'latest' },
 *   output: { format: 'stream-json', flavor: 'ah' },
 * });
 *
 * // Monitor the session
 * const session = await client.getSession(response.session_ids[0]);
 * console.log(`Session status: ${session.status}`);
 * ```
 */

import { ApiClientError } from './errors.js';
import type {
  AgentType,
  CreateTaskRequest,
  CreateTaskResponse,
  DraftCreate,
  DraftTask,
  DraftUpdate,
  ExecutorSummaryResponse,
  FeedbackListResponse,
  FleetAvailabilityQuery,
  FleetAvailabilityResponse,
  LogsResponse,
  MilestoneProgressResponse,
  RepositoriesListResponse,
  RepositoryItem,
  RespondToFeedbackRequest,
  RespondToFeedbackResponse,
  RuntimeType,
  SemanticSearchRequest,
  SemanticSearchResponse,
  SemanticSearchStatusResponse,
  Session,
  SessionEventHandler,
  SessionsListResponse,
  TaskDiffResponse,
  TaskExecutorRequest,
} from './types.js';

// =============================================================================
// Environment Detection & Task Executor Helpers
// =============================================================================
// These utilities help detect the execution context (browser, Electron, etc.)
// and provide appropriate default settings for task execution.

/**
 * Checks if the code is running in an Electron renderer process.
 *
 * This detects the presence of the `electronAPI` object that is typically
 * exposed via Electron's contextBridge preload script.
 *
 * @returns `true` if running in an Electron renderer context
 *
 * @example
 * ```typescript
 * if (isElectronContext()) {
 *   console.log('Running in Agent Harbor GUI');
 * } else {
 *   console.log('Running in browser or Node.js');
 * }
 * ```
 *
 * TODO: When the Electron wrapper is created, this function may need to be
 * updated to check for additional Electron-specific APIs or IPC channels.
 * The `electronAPI` interface should be defined in the Electron preload script
 * and may include methods for:
 * - Getting the bundled Node.js/Electron path
 * - Accessing native file system dialogs
 * - IPC communication with the main process
 */
export function isElectronContext(): boolean {
  return typeof window !== 'undefined' && 'electronAPI' in window;
}

/**
 * Returns the default task executor configuration based on the current context.
 *
 * - In Electron (GUI): Returns `agent-harbor` engine with `electron` interpreter
 * - In browser/Node.js: Returns `native` engine
 *
 * The GUI uses the orchestrated `agent-harbor` executor by default because it
 * leverages the long-horizon loop driver for complex, multi-step tasks that
 * benefit from the Start-Up Agent's planning and coordination.
 *
 * @returns Default task executor configuration for the current environment
 *
 * @example
 * ```typescript
 * // In a browser or Node.js environment
 * const executor = getDefaultTaskExecutor();
 * // => { engine: 'native' }
 *
 * // In Electron GUI
 * const executor = getDefaultTaskExecutor();
 * // => { engine: 'agent-harbor', nodejsInterpreter: 'electron' }
 * ```
 *
 * TODO: When the Electron wrapper is implemented, consider:
 * - Allowing user preference override via Electron's settings storage
 * - Dynamically detecting the Electron binary path for nodejsInterpreter
 * - Supporting IPC-based configuration from the main process
 */
export function getDefaultTaskExecutor(): TaskExecutorRequest {
  if (isElectronContext()) {
    return { engine: 'agent-harbor', nodejsInterpreter: 'electron' };
  }
  return { engine: 'native' };
}

/**
 * Creates a task executor configuration for native (direct) execution.
 *
 * Use this when you want the agent to execute directly without orchestration.
 *
 * @returns Task executor configured for native execution
 */
export function createNativeExecutor(): TaskExecutorRequest {
  return { engine: 'native' };
}

/**
 * Creates a task executor configuration for Agent Harbor orchestrated execution.
 *
 * @param nodejsInterpreter - Optional Node.js interpreter setting.
 *   Defaults to 'auto' which will detect the best available interpreter.
 * @returns Task executor configured for Agent Harbor orchestration
 *
 * @example
 * ```typescript
 * // Use auto-detection for Node.js interpreter
 * const executor = createAgentHarborExecutor();
 *
 * // Use Electron's bundled Node.js
 * const executor = createAgentHarborExecutor('electron');
 *
 * // Use a specific Node.js path
 * const executor = createAgentHarborExecutor('/usr/local/bin/node');
 * ```
 */
export function createAgentHarborExecutor(
  nodejsInterpreter: 'auto' | 'electron' | string = 'auto',
): TaskExecutorRequest {
  return { engine: 'agent-harbor', nodejsInterpreter };
}

// =============================================================================
// Client Options
// =============================================================================

/**
 * Options for configuring the API client.
 */
export interface ApiClientOptions {
  /**
   * Base URL for the Agent Harbor REST API.
   *
   * Should include the API version path (e.g., 'http://localhost:8080/api/v1').
   */
  baseUrl: string;

  /**
   * Custom headers to include in all requests.
   */
  headers?: Record<string, string>;

  /**
   * Custom fetch implementation.
   *
   * Useful for testing or for environments where global fetch is not available.
   */
  fetch?: typeof fetch;
}

// =============================================================================
// API Client
// =============================================================================

/**
 * REST API client for Agent Harbor.
 *
 * Provides typed methods for all Agent Harbor REST API operations.
 * Thread-safe and supports multiple concurrent requests.
 */
export class ApiClient {
  private readonly baseUrl: string;
  private readonly headers: Record<string, string>;
  private readonly fetchFn: typeof fetch;

  /**
   * Creates a new API client instance.
   *
   * @param options - Client configuration options
   */
  constructor(options: ApiClientOptions | string) {
    if (typeof options === 'string') {
      // Legacy constructor: just baseUrl
      this.baseUrl = options.replace(/\/$/, '');
      this.headers = {};
      // Use arrow function wrapper to avoid "Illegal invocation" errors
      // that occur when fetch loses its window context
      this.fetchFn = (...args: Parameters<typeof fetch>) => fetch(...args);
    } else {
      this.baseUrl = options.baseUrl.replace(/\/$/, '');
      this.headers = options.headers ?? {};
      // Wrap custom fetch or default fetch to preserve context
      const baseFetch = options.fetch ?? fetch;
      this.fetchFn = (...args: Parameters<typeof fetch>) => baseFetch(...args);
    }
  }

  /**
   * Gets the base URL for this client.
   */
  getBaseUrl(): string {
    return this.baseUrl;
  }

  // ===========================================================================
  // Private Helpers
  // ===========================================================================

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

    const response = await this.fetchFn(url, {
      ...options,
      headers: {
        'Content-Type': 'application/json',
        ...this.headers,
        ...options.headers,
      },
    });

    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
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
   * A task represents a unit of work to be performed by an AI agent.
   * Creating a task spawns one or more sessions.
   *
   * @param data - Task creation request data
   * @returns Task creation response with session IDs
   * @throws ApiClientError if the request fails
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
   * @throws ApiClientError if session not found or request fails
   */
  async getSession(id: string): Promise<Session> {
    return this.request(`/sessions/${id}`);
  }

  /**
   * Stops a running session gracefully.
   *
   * Allows the agent to complete its current operation before stopping.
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
   * Cancels a session immediately.
   *
   * Terminates the session without waiting for graceful shutdown.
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
   * The session can be resumed later with resumeSession().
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
  // SSE Event Streaming
  // ===========================================================================

  /**
   * Gets the SSE events URL for a session.
   *
   * Use this URL with an SSE client to subscribe to real-time events.
   *
   * @param id - Session ID
   * @returns SSE events endpoint URL
   *
   * @example
   * ```typescript
   * const url = client.getSessionEventsUrl(sessionId);
   * const sseClient = new SSEClient(url);
   * sseClient.onEvent(event => console.log(event));
   * sseClient.connect();
   * ```
   */
  getSessionEventsUrl(id: string): string {
    return `${this.baseUrl}/sessions/${id}/events`;
  }

  /**
   * Subscribes to session events using browser EventSource.
   *
   * This method is only available in browser environments. For Node.js,
   * use the @agent-harbor/sse-client package.
   *
   * @param id - Session ID
   * @param onEvent - Handler function called for each event
   * @returns EventSource instance (call .close() to unsubscribe)
   */
  subscribeToSessionEvents(id: string, onEvent: SessionEventHandler): EventSource {
    // Check if EventSource is available (browser environment)
    if (typeof EventSource === 'undefined') {
      throw new Error(
        'EventSource is not available. Use @agent-harbor/sse-client for Node.js environments.',
      );
    }

    const eventSource = new EventSource(`${this.baseUrl}/sessions/${id}/events`);

    // The Rust REST server sends all SessionEvent variants as SSE events with
    // event type "session" (see crates/ah-rest-server/src/handlers/sessions.rs).
    // The JSON payload contains a "type" discriminator field produced by
    // serde's `#[serde(tag = "type", rename_all = "snake_case")]` on the
    // SessionEvent enum. We parse that JSON and forward it directly -- the
    // `type` field inside the JSON IS the discriminator, so we must NOT
    // overwrite it with the SSE event name.
    const handleSessionEvent = (event: MessageEvent<string>) => {
      try {
        const data = JSON.parse(event.data) as Parameters<SessionEventHandler>[0];
        onEvent(data);
      } catch (error) {
        console.error('Failed to parse SSE event:', error);
      }
    };

    // Primary listener: the Rust server emits all session events with
    // SSE event type "session".
    eventSource.addEventListener('session', handleSessionEvent);

    // Fallback: also handle unnamed messages (for mock servers or future
    // SSE implementations that send events without a named event type).
    eventSource.onmessage = handleSessionEvent;

    eventSource.onerror = error => {
      console.error('SSE connection error:', error);
    };

    return eventSource;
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

  /**
   * Lists repositories with optional pagination.
   *
   * @param params - Optional pagination parameters
   * @returns Paginated list of repositories
   */
  async listRepositories(params?: {
    page?: number;
    perPage?: number;
  }): Promise<RepositoriesListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.page) searchParams.set('page', params.page.toString());
    if (params?.perPage) searchParams.set('perPage', params.perPage.toString());

    const query = searchParams.toString();
    return this.request(`/repositories${query ? `?${query}` : ''}`);
  }

  /**
   * Gets a specific repository by ID.
   *
   * @param id - Repository ID
   * @returns Repository details
   */
  async getRepository(id: string): Promise<RepositoryItem> {
    return this.request(`/repositories/${id}`);
  }

  // ===========================================================================
  // Draft Operations
  // ===========================================================================

  /**
   * Lists all draft tasks.
   *
   * @returns List of draft tasks
   */
  async listDrafts(): Promise<{ items: DraftTask[] }> {
    return this.request('/drafts');
  }

  /**
   * Creates a new draft task.
   *
   * Drafts allow users to save task configurations before execution.
   *
   * @param draft - Draft creation data
   * @returns Created draft task
   */
  async createDraft(draft: DraftCreate): Promise<DraftTask> {
    return this.request('/drafts', {
      method: 'POST',
      body: JSON.stringify(draft),
    });
  }

  /**
   * Updates an existing draft task.
   *
   * @param id - Draft ID
   * @param updates - Properties to update
   * @returns Updated draft task
   */
  async updateDraft(id: string, updates: DraftUpdate): Promise<DraftTask> {
    return this.request(`/drafts/${id}`, {
      method: 'PUT',
      body: JSON.stringify(updates),
    });
  }

  /**
   * Deletes a draft task.
   *
   * @param id - Draft ID
   */
  async deleteDraft(id: string): Promise<void> {
    await this.request(`/drafts/${id}`, {
      method: 'DELETE',
    });
  }

  // ===========================================================================
  // Executor Operations
  // ===========================================================================

  /**
   * Gets executor summary for dashboard badge.
   *
   * Returns per-OS counts and totals for the WebUI executor badge.
   *
   * @returns Executor summary with total/available counts and per-OS breakdown
   */
  async getExecutorSummary(): Promise<ExecutorSummaryResponse> {
    return this.request('/executors/summary');
  }

  /**
   * Gets current executor fleet availability.
   *
   * Returns executor availability grouped by operating system.
   *
   * @param params - Optional filter parameters (os, status, tag)
   * @returns Fleet availability response with per-OS breakdown
   */
  async getFleetAvailability(params?: FleetAvailabilityQuery): Promise<FleetAvailabilityResponse> {
    const searchParams = new URLSearchParams();
    if (params?.os) searchParams.set('os', params.os);
    if (params?.status) searchParams.set('status', params.status);
    if (params?.tag) searchParams.set('tag', params.tag);

    const query = searchParams.toString();
    return this.request(`/executors/fleet-availability${query ? `?${query}` : ''}`);
  }

  // ===========================================================================
  // Milestone Operations
  // ===========================================================================

  /**
   * Gets milestone progress for a task.
   *
   * Returns structured progress parsed from `.milestones.org` files
   * in the task's workspace.
   *
   * @param taskId - Task ID
   * @returns Milestone progress response
   */
  async getTaskMilestones(taskId: string): Promise<MilestoneProgressResponse> {
    return this.request(`/tasks/${taskId}/milestones`);
  }

  // ===========================================================================
  // Feedback Operations (REST API)
  // ===========================================================================

  /**
   * Lists feedback requests for a task.
   *
   * @param taskId - Task ID
   * @param params - Optional filter parameters
   * @returns Feedback list response
   */
  async listFeedback(
    taskId: string,
    params?: { status?: string; type?: string; limit?: number; offset?: number },
  ): Promise<FeedbackListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.status) searchParams.set('status', params.status);
    if (params?.type) searchParams.set('type', params.type);
    if (params?.limit) searchParams.set('limit', params.limit.toString());
    if (params?.offset) searchParams.set('offset', params.offset.toString());

    const query = searchParams.toString();
    return this.request(`/tasks/${taskId}/feedback${query ? `?${query}` : ''}`);
  }

  /**
   * Responds to a feedback request.
   *
   * @param taskId - Task ID
   * @param feedbackId - Feedback request ID
   * @param request - Response data
   * @returns Response confirmation
   */
  async respondToFeedback(
    taskId: string,
    feedbackId: string,
    request: RespondToFeedbackRequest,
  ): Promise<RespondToFeedbackResponse> {
    return this.request(`/tasks/${taskId}/feedback/${feedbackId}/respond`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // Semantic Search Operations
  // ===========================================================================

  /**
   * Gets the status of a workspace's semantic index.
   *
   * @param workspacePath - Path to the workspace directory
   * @returns Semantic search status response
   */
  async getSemanticSearchStatus(workspacePath: string): Promise<SemanticSearchStatusResponse> {
    const searchParams = new URLSearchParams();
    searchParams.set('workspace_path', workspacePath);
    return this.request(`/semantic-search/status?${searchParams.toString()}`);
  }

  /**
   * Performs a semantic search against a workspace's index.
   *
   * @param request - Search request with workspace path, query, and options
   * @returns Search results with relevance scoring
   */
  async semanticSearch(request: SemanticSearchRequest): Promise<SemanticSearchResponse> {
    return this.request('/semantic-search', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // Task Diff Operations
  // ===========================================================================

  /**
   * Gets the accumulated git diff for a task's workspace.
   *
   * @param taskId - Task ID
   * @returns Task diff response with diff content and statistics
   */
  async getTaskDiff(taskId: string): Promise<TaskDiffResponse> {
    return this.request(`/tasks/${taskId}/diff`);
  }
}

// =============================================================================
// Factory Functions
// =============================================================================

/**
 * Creates a new API client.
 *
 * Can be called with either a base URL string or a full options object.
 *
 * @param optionsOrUrl - Base URL string or client configuration options
 * @returns Configured API client instance
 *
 * @example
 * ```typescript
 * // With base URL
 * const client = createApiClient('http://localhost:8080/api/v1');
 *
 * // With options
 * const client = createApiClient({
 *   baseUrl: 'http://localhost:8080/api/v1',
 *   headers: { 'Authorization': 'Bearer token' },
 * });
 * ```
 */
export function createApiClient(optionsOrUrl: ApiClientOptions | string): ApiClient {
  return new ApiClient(optionsOrUrl);
}
