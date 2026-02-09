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
import type { AgentType, CreateTaskRequest, CreateTaskResponse, DraftCreate, DraftTask, DraftUpdate, LogsResponse, RepositoriesListResponse, RepositoryItem, RuntimeType, Session, SessionEventHandler, SessionsListResponse, TaskExecutorRequest } from './types.js';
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
export declare function isElectronContext(): boolean;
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
export declare function getDefaultTaskExecutor(): TaskExecutorRequest;
/**
 * Creates a task executor configuration for native (direct) execution.
 *
 * Use this when you want the agent to execute directly without orchestration.
 *
 * @returns Task executor configured for native execution
 */
export declare function createNativeExecutor(): TaskExecutorRequest;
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
export declare function createAgentHarborExecutor(nodejsInterpreter?: 'auto' | 'electron' | string): TaskExecutorRequest;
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
/**
 * REST API client for Agent Harbor.
 *
 * Provides typed methods for all Agent Harbor REST API operations.
 * Thread-safe and supports multiple concurrent requests.
 */
export declare class ApiClient {
    private readonly baseUrl;
    private readonly headers;
    private readonly fetchFn;
    /**
     * Creates a new API client instance.
     *
     * @param options - Client configuration options
     */
    constructor(options: ApiClientOptions | string);
    /**
     * Gets the base URL for this client.
     */
    getBaseUrl(): string;
    /**
     * Makes an HTTP request to the API.
     *
     * @param endpoint - API endpoint (e.g., '/tasks')
     * @param options - Fetch options
     * @returns Parsed JSON response
     * @throws ApiClientError if the request fails
     */
    private request;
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
    createTask(data: CreateTaskRequest): Promise<CreateTaskResponse>;
    /**
     * Lists sessions with optional filtering.
     *
     * @param params - Optional filter parameters
     * @returns Paginated list of sessions
     */
    listSessions(params?: {
        status?: string;
        projectId?: string;
        page?: number;
        perPage?: number;
    }): Promise<SessionsListResponse>;
    /**
     * Gets a specific session by ID.
     *
     * @param id - Session ID
     * @returns Session details
     * @throws ApiClientError if session not found or request fails
     */
    getSession(id: string): Promise<Session>;
    /**
     * Stops a running session gracefully.
     *
     * Allows the agent to complete its current operation before stopping.
     *
     * @param id - Session ID
     * @returns Status response
     */
    stopSession(id: string): Promise<{
        status: string;
    }>;
    /**
     * Cancels a session immediately.
     *
     * Terminates the session without waiting for graceful shutdown.
     *
     * @param id - Session ID
     */
    cancelSession(id: string): Promise<void>;
    /**
     * Pauses a running session.
     *
     * The session can be resumed later with resumeSession().
     *
     * @param id - Session ID
     * @returns Status response
     */
    pauseSession(id: string): Promise<{
        status: string;
    }>;
    /**
     * Resumes a paused session.
     *
     * @param id - Session ID
     * @returns Status response
     */
    resumeSession(id: string): Promise<{
        status: string;
    }>;
    /**
     * Gets session logs.
     *
     * @param id - Session ID
     * @param tail - Optional number of lines to return from the end
     * @returns Log entries
     */
    getSessionLogs(id: string, tail?: number): Promise<LogsResponse>;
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
    sendMessage(id: string, message: string): Promise<{
        status: string;
    }>;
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
    getSessionEventsUrl(id: string): string;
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
    subscribeToSessionEvents(id: string, onEvent: SessionEventHandler): EventSource;
    /**
     * Lists available agent types.
     *
     * @returns List of agent types with their versions
     */
    listAgents(): Promise<{
        items: AgentType[];
    }>;
    /**
     * Lists available runtime types.
     *
     * @returns List of runtime types
     */
    listRuntimes(): Promise<{
        items: RuntimeType[];
    }>;
    /**
     * Lists repositories with optional pagination.
     *
     * @param params - Optional pagination parameters
     * @returns Paginated list of repositories
     */
    listRepositories(params?: {
        page?: number;
        perPage?: number;
    }): Promise<RepositoriesListResponse>;
    /**
     * Gets a specific repository by ID.
     *
     * @param id - Repository ID
     * @returns Repository details
     */
    getRepository(id: string): Promise<RepositoryItem>;
    /**
     * Lists all draft tasks.
     *
     * @returns List of draft tasks
     */
    listDrafts(): Promise<{
        items: DraftTask[];
    }>;
    /**
     * Creates a new draft task.
     *
     * Drafts allow users to save task configurations before execution.
     *
     * @param draft - Draft creation data
     * @returns Created draft task
     */
    createDraft(draft: DraftCreate): Promise<DraftTask>;
    /**
     * Updates an existing draft task.
     *
     * @param id - Draft ID
     * @param updates - Properties to update
     * @returns Updated draft task
     */
    updateDraft(id: string, updates: DraftUpdate): Promise<DraftTask>;
    /**
     * Deletes a draft task.
     *
     * @param id - Draft ID
     */
    deleteDraft(id: string): Promise<void>;
}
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
export declare function createApiClient(optionsOrUrl: ApiClientOptions | string): ApiClient;
//# sourceMappingURL=client.d.ts.map