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
export function isElectronContext() {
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
export function getDefaultTaskExecutor() {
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
export function createNativeExecutor() {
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
export function createAgentHarborExecutor(nodejsInterpreter = 'auto') {
    return { engine: 'agent-harbor', nodejsInterpreter };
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
    baseUrl;
    headers;
    fetchFn;
    /**
     * Creates a new API client instance.
     *
     * @param options - Client configuration options
     */
    constructor(options) {
        if (typeof options === 'string') {
            // Legacy constructor: just baseUrl
            this.baseUrl = options.replace(/\/$/, '');
            this.headers = {};
            // Use arrow function wrapper to avoid "Illegal invocation" errors
            // that occur when fetch loses its window context
            this.fetchFn = (...args) => fetch(...args);
        }
        else {
            this.baseUrl = options.baseUrl.replace(/\/$/, '');
            this.headers = options.headers ?? {};
            // Wrap custom fetch or default fetch to preserve context
            const baseFetch = options.fetch ?? fetch;
            this.fetchFn = (...args) => baseFetch(...args);
        }
    }
    /**
     * Gets the base URL for this client.
     */
    getBaseUrl() {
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
    async request(endpoint, options = {}) {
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
            return undefined;
        }
        return response.json();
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
    async createTask(data) {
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
    async listSessions(params) {
        const searchParams = new URLSearchParams();
        if (params?.status)
            searchParams.set('status', params.status);
        if (params?.projectId)
            searchParams.set('projectId', params.projectId);
        if (params?.page)
            searchParams.set('page', params.page.toString());
        if (params?.perPage)
            searchParams.set('perPage', params.perPage.toString());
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
    async getSession(id) {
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
    async stopSession(id) {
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
    async cancelSession(id) {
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
    async pauseSession(id) {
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
    async resumeSession(id) {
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
    async getSessionLogs(id, tail) {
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
    async sendMessage(id, message) {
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
    getSessionEventsUrl(id) {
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
    subscribeToSessionEvents(id, onEvent) {
        // Check if EventSource is available (browser environment)
        if (typeof EventSource === 'undefined') {
            throw new Error('EventSource is not available. Use @agent-harbor/sse-client for Node.js environments.');
        }
        const eventSource = new EventSource(`${this.baseUrl}/sessions/${id}/events`);
        // The Rust REST server sends all SessionEvent variants as SSE events with
        // event type "session" (see crates/ah-rest-server/src/handlers/sessions.rs).
        // The JSON payload contains a "type" discriminator field produced by
        // serde's `#[serde(tag = "type", rename_all = "snake_case")]` on the
        // SessionEvent enum. We parse that JSON and forward it directly -- the
        // `type` field inside the JSON IS the discriminator, so we must NOT
        // overwrite it with the SSE event name.
        const handleSessionEvent = (event) => {
            try {
                const data = JSON.parse(event.data);
                onEvent(data);
            }
            catch (error) {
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
    async listAgents() {
        return this.request('/agents');
    }
    /**
     * Lists available runtime types.
     *
     * @returns List of runtime types
     */
    async listRuntimes() {
        return this.request('/runtimes');
    }
    /**
     * Lists repositories with optional pagination.
     *
     * @param params - Optional pagination parameters
     * @returns Paginated list of repositories
     */
    async listRepositories(params) {
        const searchParams = new URLSearchParams();
        if (params?.page)
            searchParams.set('page', params.page.toString());
        if (params?.perPage)
            searchParams.set('perPage', params.perPage.toString());
        const query = searchParams.toString();
        return this.request(`/repositories${query ? `?${query}` : ''}`);
    }
    /**
     * Gets a specific repository by ID.
     *
     * @param id - Repository ID
     * @returns Repository details
     */
    async getRepository(id) {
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
    async listDrafts() {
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
    async createDraft(draft) {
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
    async updateDraft(id, updates) {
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
    async deleteDraft(id) {
        await this.request(`/drafts/${id}`, {
            method: 'DELETE',
        });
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
export function createApiClient(optionsOrUrl) {
    return new ApiClient(optionsOrUrl);
}
//# sourceMappingURL=client.js.map