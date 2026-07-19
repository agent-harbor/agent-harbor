/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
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
import type { AdminCustomer, AdminCustomerDetail, AdminExecutorFleetItem, AgentType, AcceptInvitationResponse, AppendContextFileRequest, AgentFsAhrDocument, AgentFsAhrExportQuery, AgentFsBranchDiffResponse, AgentFsBranchFileDocument, AgentFsBranchInfo, AgentFsBlobDocument, AgentFsManifestQuery, AgentFsManifestResponse, AgentFsBranchStatusResponse, AgentFsPrefetchRequest, AgentFsPrefetchResponse, BranchFsMoveRequest, BranchFsMutationResponse, AuthMessageResponse, BrowserSignInResponse, BillingPeriodSummary, BranchMaintenanceStatusResponse, ChangeRoleRequest, ConversationExportDocument, ConversationExportDownloadFormat, CheckoutSessionResponse, ConversationExportResponse, CreateSnapshotRequest, CreateAgentFsBranchRequest, CreateAgentFsImportRequest, CreateAgentFsImportResponse, CreateAgentFsShareRequest, CreateAgentFsShareResponse, CreateOrgRequest, CreateTaskRequest, CreateWorkspaceRequest, DeleteOrgConfirmation, DeleteSnapshotResponse, DeleteAgentFsBranchResponse, DeleteAgentFsShareResponse, CreateTaskResponse, DraftCreate, DraftTask, DraftUpdate, ExecutorSummaryResponse, ExecutorUsageData, ExtraInfo, ExtrasListResponse, AddExtraRequest, ExtrasMutationResponse, ExtraSku, EntitlementCheck, MarketplaceBrowseResponse, EditorWindowFocusResponse, EditorWindowInfo, EditorWindowListResponse, RegisterEditorWindowRequest, EditorStashDocument, EditorStashResponse, FeatureCatalogResponse, CreateFeedbackRequest, CreateFeedbackResponse, FeedbackContentListResponse, FeedbackContentPutResponse, FeedbackListResponse, FeedbackResponse, FeedbackResponseItem, FleetAvailabilityQuery, FleetAvailabilityResponse, Invitation, Invoice, InviteMembersRequest, ListContextFilesResponse, ListSnapshotsQuery, ListAgentFsBranchesQuery, ListAgentFsBranchesResponse, ListSessionFilesQuery, ListSessionFilesResponse, ListSnapshotsResponse, LogsResponse, MachineClass, ManagedExecutor, MintByoExecutorTokenRequest, MintByoExecutorTokenResponse, ManagerVoiceDescriptorsResponse, MilestoneProgressResponse, OrgDeletionJob, OrgMember, OrgResponse, OrgSettings, PaymentMethod, PlanInfo, PortalSessionResponse, SetupIntentResponse, ProvisionExecutorRequest, RefreshTokenRequest, RepositoriesListResponse, RepositoryItem, ResetPasswordConfirmRequest, ResetPasswordRequest, RecordingAppendRequest, RecordingAppendResponse, RecordingFinalizeRequest, RecordingFinalizeResponse, ResearchThreadsResponse, ResolveSudoApprovalRequest, ResolveSudoApprovalResponse, DomainApprovalListResponse, ResolveDomainApprovalRequest, ResolveDomainApprovalResponse, LoginRequest, LoginRequestListResponse, TransitionLoginRequest, TransitionLoginResponse, AgentQuestionAnswer, RespondToFeedbackRequest, RespondToFeedbackResponse, RevenueMetrics, RuntimeType, SeatUsageData, SemanticSearchRequest, SemanticSearchResponse, SemanticSearchStatusResponse, SudoApprovalListResponse, SendInvitationRequest, Session, SandboxRetargetRequest, SandboxRetargetResponse, CreateSessionFsSnapshotRequest, CreateSessionMomentRequest, SessionBranchRequest, SessionBranchFromMomentRequest, SessionBranchFromMomentResponse, SessionBranchResponse, SessionBranchesResponse, SessionDiffResponse, SessionEventHandler, SessionFileDiffQuery, SessionFileDiffResponse, SessionFileDocument, SessionFileMetadata, SessionFileQuery, ListSessionFsSnapshotsQuery, ListSessionFsSnapshotsResponse, ReclaimSessionFsSnapshotsRequest, ReclaimSessionFsSnapshotsResponse, AnalyticsQuery, AnalyticsRollup, PlatformAnalyticsPayload, PromptFeedPayload, SessionPromptResponse, SessionRecordingQuery, SessionRecordingResponse, SessionSeekRequest, SessionSeekResponse, SessionSummarizeRequest, SessionSummarizeResponse, SessionTimelineResponse, MintShareRequest, MintShareResponse, ShareListResponse, SessionParticipantsResponse, DowngradeParticipantRequest, RosterEntry, SessionFsSnapshot, SessionMoment, SessionsListResponse, SignInRequest, SignInResponse, SignUpRequest, SnapshotDiffResponse, SnapshotMetadata, StartingPointImageGcStatusResponse, SubscriptionInfo, TaskDiffResponse, TaskExecutorRequest, TaskListResponse, TaskResponse, TaskSessionsResponse, UpdateOrgRequest, UsageExportParams, MemoryFile, MemoryFileContent, MemorySearchResult, SearchResponse, Workspace, WorkspaceDetail, ManagerNotification, NotificationListResponse, NotificationChannel, CreateChannelRequest, UpdateChannelRequest, Credential, CreateCredentialRequest, DesktopSession, RemoteViewStatusResponse, AccessibilityNode, VoiceSession, VoiceCallChunkJsonRequest, VoiceCallChunkResponse, VoiceCallFinalizeResponse, VoiceCallReconnectResponse, VoiceCallStartRequest, VoiceCallStartResponse, VoiceTtsBackendsResponse, VoiceTtsPreviewRequest, VoiceTtsPreviewResponse, VoiceTranscript, ConfigEntry, ConfigUpdateRequest, MilestoneTracker, BrowserProfile, BrowserProfileListResponse, FsBranch, SnapshotBrowserData, ArenaStartRequest, ArenaBattle, ArenaVoteRequest, ArenaVoteResponse, ArenaCategory, LeaderboardFilters, LeaderboardResponse, UserPreferences } from './types.js';
/**
 * Name of the JS-readable CSRF mirror cookie set alongside the `__Host-`
 * session cookie by the browser cookie-session flow. The SPA reads it and
 * echoes the value back in the {@link CSRF_HEADER} on every mutating request.
 * Kept in sync with `CSRF_COOKIE_NAME` in
 * platform/crates/ah-auth/src/csrf.rs.
 */
export declare const CSRF_COOKIE_NAME = "__Host-ah_csrf";
/**
 * Request header the SPA echoes the CSRF token in (synchronizer-token pattern).
 * Kept in sync with `CSRF_HEADER` in platform/crates/ah-auth/src/csrf.rs.
 */
export declare const CSRF_HEADER = "X-CSRF-Token";
/**
 * Reads the value of a cookie from a cookie string (defaults to
 * `document.cookie` in a browser). Returns `undefined` when the cookie is
 * absent or no cookie jar is available (e.g. SSR / Node).
 *
 * Exported so the browser cookie-session flow can locate the readable CSRF
 * mirror cookie without pulling in a cookie-parsing dependency.
 */
export declare function readCookie(name: string, cookieString?: string): string | undefined;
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
     * Makes an HTTP request without parsing a successful response as JSON.
     *
     * Use this for endpoints that intentionally return raw documents such as
     * `text/html` and `application/pdf`.
     */
    private requestRaw;
    /**
     * Makes a request as part of the browser cookie-session flow.
     *
     * Differs from {@link request} in two security-relevant ways:
     *   1. `credentials: 'include'` — so the browser attaches the `__Host-`
     *      session cookie (and sends the response `Set-Cookie` for login). Without
     *      this the ambient cookie is never sent/stored cross-fetch.
     *   2. On mutating verbs it attaches the CSRF token (read from the JS-readable
     *      `__Host-ah_csrf` mirror cookie) in the `X-CSRF-Token` header so the
     *      server's synchronizer-token check passes. A cross-site attacker can
     *      cause the cookie to ride along but cannot read the mirror to forge the
     *      header (same-origin policy) — which is the whole point of the pattern.
     *
     * This is the ONLY auth path the web dashboard uses, ensuring browser JS never
     * holds a long-lived bearer token.
     */
    private requestWithCookies;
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
     * Lists logical tasks with optional filtering.
     *
     * @param params - Optional filter and pagination parameters
     * @returns Paginated task list including loop metadata
     */
    listTasks(params?: {
        status?: string;
        loopType?: string;
        workspacePath?: string;
        limit?: number;
        offset?: number;
    }): Promise<TaskListResponse>;
    /**
     * Gets a logical task by ID.
     *
     * @param taskId - Task ID
     * @returns Task details including loop metadata
     */
    getTask(taskId: string): Promise<TaskResponse>;
    /**
     * Lists sessions with optional filtering.
     *
     * @param params - Optional filter parameters
     * @returns Paginated list of sessions
     */
    listSessions(params?: {
        status?: string;
        tenantId?: string;
        projectId?: string;
        taskId?: string;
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
     * Gets tracked branch maintenance status for image-backed starting points.
     *
     * This exposes configured tracked refs plus any in-flight refresh and last
     * completed build result metadata known to the REST server.
     */
    getStartingPointBranchMaintenanceStatus(): Promise<BranchMaintenanceStatusResponse>;
    /**
     * Gets read-only image artifact GC/cleanup observability for starting points.
     *
     * This only reports REST-owned database state; it does not trigger provider
     * reconciliation or destructive cleanup.
     */
    getStartingPointImageGcStatus(): Promise<StartingPointImageGcStatusResponse>;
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
     * Sends a prompt to an existing session.
     *
     * This mirrors ACP `session/prompt` over REST and injects text into a
     * running session.
     *
     * @param id - Session ID
     * @param text - Prompt text
     * @returns Prompt acceptance response
     */
    promptSession(id: string, text: string): Promise<SessionPromptResponse>;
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
     * Exports a session's conversation in the requested format.
     *
     * Serializes session events into a human-readable document (currently
     * only "markdown" format is supported).
     *
     * @param sessionId - Session ID
     * @param format - Export format (defaults to "markdown")
     * @returns Exported conversation content
     */
    exportConversation(sessionId: string, format?: string): Promise<ConversationExportResponse>;
    /**
     * Exports a session's conversation as a downloadable document.
     *
     * Markdown is fetched through the legacy JSON envelope for backwards
     * compatibility. HTML and PDF use a raw response path so they are never
     * parsed by the JSON request helper.
     *
     * @param sessionId - Session ID
     * @param format - Download format
     * @returns Blob plus response metadata for browser downloads
     */
    exportConversationDocument(sessionId: string, format: ConversationExportDownloadFormat): Promise<ConversationExportDocument>;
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
     * Appends length-prefixed AHR record frames to a session recording.
     *
     * Sends the binary upload format by default and falls back to the legacy JSON
     * envelope only when the server explicitly rejects the binary media type.
     */
    recordingAppend(id: string, data: RecordingAppendRequest): Promise<RecordingAppendResponse>;
    /**
     * Marks a session recording stream as finalized.
     */
    recordingFinalize(id: string, data: RecordingFinalizeRequest): Promise<RecordingFinalizeResponse>;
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
     * Builds the absolute `ws(s)://` URL for the live-terminal WebSocket
     * (`GET /api/v1/sessions/{id}/terminal`, M8). The WebUI xterm.js panel opens
     * this socket to stream PTY output and forward keystrokes/resize.
     *
     * When `observer` is set the connection is read-only (output only; the server
     * drops its input). The base URL may be relative (`/api/v1`) in the browser,
     * so it is resolved against `window.location` and the scheme upgraded to
     * `ws`/`wss`.
     */
    getSessionTerminalWsUrl(id: string, opts?: {
        observer?: boolean;
    }): string;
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
    /**
     * Registers a new user account.
     *
     * @param data - Sign-up request data
     * @returns Message response (may include userId)
     */
    signup(data: SignUpRequest): Promise<AuthMessageResponse>;
    /**
     * Signs in with email and password.
     *
     * @param data - Sign-in credentials
     * @returns Access token, refresh token, and user info
     */
    signin(data: SignInRequest): Promise<SignInResponse>;
    /**
     * Refreshes an access token using a refresh token.
     *
     * @param data - Refresh token request
     * @returns New access token, refresh token, and user info
     */
    refreshToken(data: RefreshTokenRequest): Promise<SignInResponse>;
    /**
     * Initiates a password reset flow.
     *
     * @param data - Email address to send the reset link to
     * @returns Message response
     */
    resetPassword(data: ResetPasswordRequest): Promise<AuthMessageResponse>;
    /**
     * Confirms a password reset with a new password.
     *
     * @param data - Reset token and new password
     * @returns Message response
     */
    confirmResetPassword(data: ResetPasswordConfirmRequest): Promise<AuthMessageResponse>;
    /**
     * Signs in using the BROWSER cookie-session model.
     *
     * Sends `clientType: "browser"` so the server establishes a `__Host-` session
     * cookie (HttpOnly/Secure) plus the readable `__Host-ah_csrf` mirror and
     * returns ONLY the user identity — NEVER a long-lived bearer token. The
     * request uses `credentials: 'include'` so the browser stores the
     * `Set-Cookie` credentials. This is the sign-in path the web dashboard MUST
     * use (no bearer token ever reaches browser JS).
     *
     * @param data - Sign-in credentials (clientType is forced to "browser")
     * @returns The authenticated user identity (no tokens)
     */
    signinBrowser(data: SignInRequest): Promise<BrowserSignInResponse>;
    /**
     * Verifies an email address using the single-use token from the verification
     * email link.
     *
     * Calls `GET /api/v1/auth/verify-email/:token` (the token is a path segment,
     * matching the platform route). Idempotent from the caller's perspective: a
     * server error surfaces as an {@link ApiClientError}.
     *
     * @param token - Raw verification token from the email link
     * @returns Message response
     */
    verifyEmail(token: string): Promise<AuthMessageResponse>;
    /**
     * Accepts an organization invitation by its single-use token.
     *
     * Calls `POST /api/v1/auth/invite/:token/accept`. The caller must already be
     * authenticated (browser cookie session), so this goes through the
     * cookie-session path (credentials + CSRF header).
     *
     * @param token - Raw invitation token from the invite link
     * @returns Acceptance confirmation
     */
    acceptInvitation(token: string): Promise<AcceptInvitationResponse>;
    /**
     * Builds the absolute URL the browser navigates to in order to start an OAuth
     * sign-in. The server (`GET /api/v1/auth/oauth/:provider/start`) mints a
     * single-use `state` and 302-redirects to the provider's authorize page; the
     * provider then redirects back to `.../oauth/:provider/callback`, which the
     * server handles (server-side code exchange) and issues a `__Host-` browser
     * session cookie. The browser only ever follows redirects — it never sees
     * provider tokens.
     *
     * Returning a URL (rather than fetching) is deliberate: OAuth start is a
     * top-level browser navigation, not an XHR.
     *
     * @param provider - OAuth provider slug (e.g. "github", "google")
     * @returns Absolute URL for the OAuth start endpoint
     */
    oauthStartUrl(provider: string): string;
    /**
     * Creates a new organization (the org auto-creates its tenant on the backend).
     *
     * Onboarding runs in the browser immediately after a cookie-session sign-in,
     * so this mutating call uses the cookie-session + CSRF transport
     * (`requestWithCookies`) — exactly like the M2 browser auth flows — rather than
     * a bearer token. The ambient `__Host-ah_session` cookie authenticates the
     * request and the readable `__Host-ah_csrf` cookie is echoed as the
     * `X-CSRF-Token` header.
     *
     * @param data - Organization creation request data
     * @returns Created organization details
     */
    createOrg(data: CreateOrgRequest): Promise<OrgResponse>;
    /**
     * Invites members to an organization (cookie-session + CSRF transport, same
     * rationale as {@link createOrg} — the invite step runs in the onboarding
     * browser session).
     *
     * @param orgId - Organization ID
     * @param data - Invitation request with email/role pairs
     * @returns Message response
     */
    inviteMembers(orgId: string, data: InviteMembersRequest): Promise<AuthMessageResponse>;
    /**
     * Gets organization settings.
     *
     * @param orgId - Organization ID
     * @returns Organization settings
     */
    getOrgSettings(orgId: string): Promise<OrgSettings>;
    /**
     * Updates organization settings (name, logo, and org-wide defaults).
     *
     * Runs in the authenticated browser session, so it uses the cookie-session +
     * CSRF transport (`requestWithCookies`) — exactly like the M5 team flows.
     *
     * @param orgId - Organization ID
     * @param data - Fields to update
     * @returns Updated organization settings
     */
    updateOrgSettings(orgId: string, data: UpdateOrgRequest): Promise<OrgSettings>;
    /**
     * Starts the organization-deletion saga (a durable JOB — NOT an instant
     * delete). The caller must provide the org slug as type-to-confirm. Returns
     * the deletion job's status (HTTP 202): the saga drains sessions, confirms
     * managed-executor termination, closes billing, retains evidence, then purges.
     *
     * @param orgId - Organization ID
     * @param confirmation - Deletion confirmation with slug
     * @returns The deletion job status
     */
    deleteOrg(orgId: string, confirmation: DeleteOrgConfirmation): Promise<OrgDeletionJob>;
    /**
     * Reads the status of an in-flight or completed org-deletion saga job.
     *
     * @param orgId - Organization ID
     * @param jobId - Deletion job ID returned by {@link deleteOrg}
     * @returns The current deletion job status
     */
    getOrgDeletionStatus(orgId: string, jobId: string): Promise<OrgDeletionJob>;
    /**
     * Lists members of an organization.
     *
     * @param orgId - Organization ID
     * @returns Array of organization members
     */
    listMembers(orgId: string): Promise<OrgMember[]>;
    /**
     * Changes a member's role in an organization (admins/owners only — the backend
     * enforces RBAC; non-admin callers receive `403`).
     *
     * @param orgId - Organization ID
     * @param userId - User ID of the member to update
     * @param data - New role assignment
     * @returns Updated member record
     */
    changeMemberRole(orgId: string, userId: string, data: ChangeRoleRequest): Promise<OrgMember>;
    /**
     * Removes a member from an organization (admins/owners only).
     *
     * @param orgId - Organization ID
     * @param userId - User ID of the member to remove
     */
    removeMember(orgId: string, userId: string): Promise<void>;
    /**
     * Lists pending (un-accepted, un-expired) invitations for an organization.
     *
     * @param orgId - Organization ID
     * @returns Array of pending invitations
     */
    listInvitations(orgId: string): Promise<Invitation[]>;
    /**
     * Sends a single invitation to join an organization (admins/owners only).
     *
     * The backend rejects the call with `403` when the org is already at its seat
     * limit (members + pending invitations >= `tenants.plan_seats_limit`); the UI
     * additionally disables the invite button up-front via the team viewmodel's
     * `isAtSeatLimit` so the user gets immediate feedback.
     *
     * @param orgId - Organization ID
     * @param data - Invitation details (email and role)
     * @returns Created invitation (includes the raw single-use accept token)
     */
    sendInvitation(orgId: string, data: SendInvitationRequest): Promise<Invitation>;
    /**
     * Revokes a pending invitation (admins/owners only).
     *
     * @param orgId - Organization ID
     * @param invitationId - Invitation ID to revoke
     */
    revokeInvitation(orgId: string, invitationId: string): Promise<void>;
    /**
     * Lists the subscribable plans advertised by the billing service. Drives the
     * plan-comparison feature matrix + pricing so the UI never hard-codes prices.
     *
     * @param orgId - Organization ID (plan availability can be org-scoped)
     * @returns Array of plans in display order
     */
    listPlans(orgId: string): Promise<PlanInfo[]>;
    /**
     * Gets the current subscription for an organization.
     *
     * @param orgId - Organization ID
     * @returns Current subscription information
     */
    getSubscription(orgId: string): Promise<SubscriptionInfo>;
    /**
     * Creates a Stripe Checkout session for upgrading to a paid plan. The caller
     * redirects the browser to the returned URL; on completion Stripe redirects
     * back and the subscription state is reconciled via webhook by ah-billing.
     *
     * @param orgId - Organization ID
     * @param plan - Target plan tier (e.g., 'team')
     * @returns Checkout session URL and ID
     */
    createCheckoutSession(orgId: string, plan: string): Promise<CheckoutSessionResponse>;
    /**
     * Changes the plan of an existing paid subscription in place (upgrade or
     * downgrade between paid tiers), without a new checkout. ah-billing applies the
     * change with proration and returns the updated subscription.
     *
     * @param orgId - Organization ID
     * @param plan - Target plan tier
     * @returns Updated subscription information
     */
    changePlan(orgId: string, plan: string): Promise<SubscriptionInfo>;
    /**
     * Cancels the current subscription at the end of the billing period.
     *
     * @param orgId - Organization ID
     */
    cancelSubscription(orgId: string): Promise<void>;
    /**
     * Lists saved payment methods for an organization.
     *
     * @param orgId - Organization ID
     * @returns Array of payment methods
     */
    listPaymentMethods(orgId: string): Promise<PaymentMethod[]>;
    /**
     * Creates a Stripe Customer Portal session for managing billing.
     *
     * @param orgId - Organization ID
     * @returns Portal session URL
     */
    createPortalSession(orgId: string): Promise<PortalSessionResponse>;
    /**
     * Lists invoices for an organization.
     *
     * The billing surface (M8) is part of the web dashboard and is reached over
     * the cookie-session + CSRF transport (`requestWithCookies`) — exactly like
     * the M7 subscription flows — so browser JS never holds a long-lived bearer
     * token for billing reads.
     *
     * @param orgId - Organization ID
     * @param params - Optional pagination + date-range filter. `startDate`/`endDate`
     *   are ISO 8601 instants; the server filters invoices whose creation falls in
     *   `[startDate, endDate]` (inclusive). All fields are optional.
     * @returns Array of invoices
     */
    listInvoices(orgId: string, params?: {
        limit?: number;
        offset?: number;
        startDate?: string;
        endDate?: string;
    }): Promise<Invoice[]>;
    /**
     * Builds the absolute URL the browser uses to download a single invoice PDF.
     *
     * The PDF itself is streamed by the billing service over the same
     * cookie-session origin, so the anchor the UI renders simply points the
     * browser at this same-origin endpoint (the ambient `__Host-` session cookie
     * rides along on the navigation). Prefer the Stripe-hosted `pdfUrl` from the
     * {@link Invoice} when present; this fallback covers invoices whose hosted PDF
     * link is not (yet) populated.
     *
     * @param orgId - Organization ID
     * @param invoiceId - Invoice ID
     * @returns Absolute URL to the invoice PDF
     */
    getInvoicePdfUrl(orgId: string, invoiceId: string): string;
    /**
     * Gets the billing period summary for an organization.
     *
     * Like {@link listInvoices}, this read goes over the cookie-session + CSRF
     * transport so the dashboard never relies on a bearer token for billing data.
     *
     * @param orgId - Organization ID
     * @returns Current billing period summary with estimated charges
     */
    getBillingPeriodSummary(orgId: string): Promise<BillingPeriodSummary>;
    /**
     * Begins adding a new payment method. ah-billing creates a Stripe SetupIntent
     * and returns its client secret; the browser then confirms the card with
     * Stripe.js (Stripe Elements) so the raw PAN never reaches our servers. Uses
     * the cookie-session + CSRF transport like the rest of the billing surface.
     *
     * @param orgId - Organization ID
     * @returns SetupIntent client secret for Stripe.js confirmation
     */
    addPaymentMethod(orgId: string): Promise<SetupIntentResponse>;
    /**
     * Removes a saved payment method.
     *
     * @param orgId - Organization ID
     * @param paymentMethodId - Payment method ID to remove
     */
    removePaymentMethod(orgId: string, paymentMethodId: string): Promise<void>;
    /**
     * Sets a payment method as the default for an organization.
     *
     * @param orgId - Organization ID
     * @param paymentMethodId - Payment method ID to set as default
     */
    setDefaultPaymentMethod(orgId: string, paymentMethodId: string): Promise<void>;
    /**
     * Gets seat usage data for an organization over time.
     *
     * @param orgId - Organization ID
     * @param params - Optional query parameters (`days` trailing window)
     * @returns Seat usage time series and current/limit counts
     */
    getSeatUsage(orgId: string, params?: {
        days?: number;
    }): Promise<SeatUsageData>;
    /**
     * Gets executor usage data for an organization over time.
     *
     * @param orgId - Organization ID
     * @param params - Optional query parameters (`days` trailing window)
     * @returns Executor usage time series and per-machine-class breakdown
     */
    getExecutorUsage(orgId: string, params?: {
        days?: number;
    }): Promise<ExecutorUsageData>;
    /**
     * Builds the absolute, same-origin URL the browser uses to download the usage
     * CSV. The CSV is streamed by the platform API over the cookie-session origin,
     * so an anchor pointing the browser at this URL carries the ambient
     * `__Host-` session cookie along on the navigation (a GET — no CSRF needed).
     * The viewmodel uses this for the "Export CSV" download link.
     *
     * @param orgId - Organization ID
     * @param params - Export parameters (date range, format)
     * @returns Absolute URL to the usage CSV export endpoint
     */
    getUsageExportUrl(orgId: string, params: UsageExportParams): string;
    /**
     * Exports usage data as CSV for an organization.
     *
     * Goes over the cookie-session transport (`credentials: 'include'`) so the
     * ambient `__Host-` session cookie authenticates the request — no bearer
     * token. The raw `text/csv` body is returned as a Blob for a browser download.
     *
     * @param orgId - Organization ID
     * @param params - Export parameters (date range, format)
     * @returns CSV file as Blob
     */
    exportUsage(orgId: string, params: UsageExportParams): Promise<Blob>;
    /**
     * Lists available machine classes for provisioning executors.
     *
     * @returns Array of machine classes
     */
    listMachineClasses(): Promise<MachineClass[]>;
    /** Mint a short-lived single-use token for an operator-owned executor. */
    mintByoExecutorToken(data: MintByoExecutorTokenRequest): Promise<MintByoExecutorTokenResponse>;
    /**
     * Lists managed executors for an organization.
     *
     * @param orgId - Organization ID
     * @returns Array of managed executors
     */
    listExecutors(orgId: string): Promise<ManagedExecutor[]>;
    /**
     * Provisions a new managed executor.
     *
     * @param orgId - Organization ID
     * @param data - Provision request data
     * @returns Created managed executor
     */
    provisionExecutor(orgId: string, data: ProvisionExecutorRequest): Promise<ManagedExecutor>;
    /**
     * Stops a running managed executor.
     *
     * @param orgId - Organization ID
     * @param executorId - Executor ID
     */
    stopExecutor(orgId: string, executorId: string): Promise<void>;
    /**
     * Starts a stopped managed executor.
     *
     * @param orgId - Organization ID
     * @param executorId - Executor ID
     */
    startExecutor(orgId: string, executorId: string): Promise<void>;
    /**
     * Terminates a managed executor permanently.
     *
     * @param orgId - Organization ID
     * @param executorId - Executor ID
     */
    terminateExecutor(orgId: string, executorId: string): Promise<void>;
    /**
     * Gets executor summary for dashboard badge.
     *
     * Returns per-OS counts and totals for the WebUI executor badge.
     *
     * @returns Executor summary with total/available counts and per-OS breakdown
     */
    getExecutorSummary(): Promise<ExecutorSummaryResponse>;
    /**
     * Gets current executor fleet availability.
     *
     * Returns executor availability grouped by operating system.
     *
     * @param params - Optional filter parameters (os, status, tag)
     * @returns Fleet availability response with per-OS breakdown
     */
    getFleetAvailability(params?: FleetAvailabilityQuery): Promise<FleetAvailabilityResponse>;
    /**
     * Lists feedback requests for a session.
     *
     * @param sessionId - Session ID
     * @returns Feedback requests and pending count
     */
    listFeedbackRequests(sessionId: string): Promise<FeedbackListResponse>;
    /**
     * Responds to a feedback request (session-scoped).
     *
     * @param sessionId - Session ID
     * @param requestId - Feedback request ID
     * @param data - Response data
     */
    respondToSessionFeedback(sessionId: string, requestId: string, data: FeedbackResponse): Promise<void>;
    /**
     * Answers a blocking `agentQuestion` the agent parked on (Agent-Question
     * Automation M6). The answer is shaped per the question kind carried by
     * `SessionEvent::AgentQuestion`:
     *
     * - `free_form`   → `{ text }`
     * - `single_choice` → `{ optionIds: [id] }`
     * - `multi_choice`  → `{ optionIds: [id, …] }`
     * - `confirmation`  → `{ confirm: boolean }`
     *
     * It reaches the same production delivery seam as any human answer: the
     * session-scoped feedback `respond` endpoint routes the reply through the
     * unified `Session::deliver` entry point, which resolves the held
     * `request_permission` RPC (via the ACP client's `answer_question` sink),
     * resumes the session if it went dormant, and lets the real agent continue.
     * This is the human half of the fallback described in
     * `specs/Public/Agent-Question-Automation.md` §"Human Fallback"; the inline
     * AGENT QUESTION card and the Input-Required inbox both call this method.
     *
     * @param sessionId - Session ID the question is parked on
     * @param requestId - The originating request id (`SessionAgentQuestionEvent.request`)
     * @param answer - The per-kind answer payload
     */
    answerQuestion(sessionId: string, requestId: string, answer: AgentQuestionAnswer): Promise<void>;
    /**
     * Gets the number of pending feedback requests for a session.
     *
     * @param sessionId - Session ID
     * @returns Number of pending feedback requests
     */
    getPendingFeedbackCount(sessionId: string): Promise<number>;
    /**
     * Creates a feedback request for a task.
     *
     * @param taskId - Task ID
     * @param request - Feedback request data
     * @returns Created feedback request metadata
     */
    createFeedback(taskId: string, request: CreateFeedbackRequest): Promise<CreateFeedbackResponse>;
    /**
     * Lists feedback requests for a task.
     *
     * @param taskId - Task ID
     * @param params - Optional filter parameters
     * @returns Feedback list response
     */
    listFeedback(taskId: string, params?: {
        status?: string;
        type?: string;
        sessionId?: string;
        limit?: number;
        offset?: number;
    }): Promise<FeedbackListResponse>;
    /**
     * Gets one task-scoped feedback request.
     *
     * @param taskId - Task ID
     * @param feedbackId - Feedback request ID
     * @returns Feedback request details
     */
    getFeedback(taskId: string, feedbackId: string): Promise<FeedbackResponseItem>;
    /**
     * Responds to a feedback request (task-scoped).
     *
     * @param taskId - Task ID
     * @param feedbackId - Feedback request ID
     * @param request - Response data
     * @returns Response confirmation
     */
    respondToFeedback(taskId: string, feedbackId: string, request: RespondToFeedbackRequest): Promise<RespondToFeedbackResponse>;
    /**
     * Withdraws one feedback request.
     *
     * @param taskId - Task ID
     * @param feedbackId - Feedback request ID
     */
    deleteFeedback(taskId: string, feedbackId: string): Promise<{
        id: string;
        taskId: string;
        status: string;
        message?: string;
    }>;
    /**
     * Lists files under a feedback content directory.
     */
    listFeedbackContent(taskId: string, feedbackId: string): Promise<FeedbackContentListResponse>;
    /**
     * Uploads or replaces one feedback content file.
     */
    putFeedbackContent(taskId: string, feedbackId: string, path: string, body: BodyInit, contentType?: string): Promise<FeedbackContentPutResponse>;
    /**
     * Reads one feedback content file as a raw response.
     */
    getFeedbackContent(taskId: string, feedbackId: string, path: string): Promise<Response>;
    /**
     * Deletes one feedback content file.
     */
    deleteFeedbackContent(taskId: string, feedbackId: string, path: string): Promise<void>;
    /**
     * Fetches the stable custom-form iframe helper script.
     */
    getFeedbackClientScript(): Promise<string>;
    /**
     * Lists all workspaces registered with the server.
     *
     * @returns Array of workspaces
     */
    listWorkspaces(): Promise<Workspace[]>;
    /**
     * Gets detailed information about a specific workspace.
     *
     * @param id - Workspace ID
     * @returns Workspace details including repository list
     */
    getWorkspace(id: string): Promise<WorkspaceDetail>;
    /**
     * Creates a new workspace.
     *
     * @param data - Workspace creation request data
     * @returns Created workspace details
     */
    createWorkspace(data: CreateWorkspaceRequest): Promise<Workspace>;
    /**
     * Switches the active workspace context.
     *
     * @param id - Workspace ID to switch to
     * @returns The activated workspace
     */
    switchWorkspace(id: string): Promise<Workspace>;
    /**
     * Lists memory files in a workspace's `.ah/memory/` directory.
     *
     * @param workspaceId - Workspace ID
     * @returns Array of memory files
     */
    listMemoryFiles(workspaceId: string): Promise<MemoryFile[]>;
    /**
     * Gets a specific memory file with its content.
     *
     * @param workspaceId - Workspace ID
     * @param path - Relative path within the memory directory
     * @returns Memory file with content
     */
    getMemoryFile(workspaceId: string, path: string): Promise<MemoryFileContent>;
    /**
     * Searches memory files using the Semantic Index.
     *
     * @param workspaceId - Workspace ID
     * @param query - Search query string
     * @returns Array of search results with snippets and scores
     */
    searchMemory(workspaceId: string, query: string): Promise<MemorySearchResult[]>;
    /**
     * Searches the workspace index across specs, milestones, docs, and memory.
     *
     * @param query - Search query string
     * @param filters - Optional type filters
     * @returns Search response with results and total count
     */
    searchIndex(query: string, filters?: {
        types?: string[];
    }): Promise<SearchResponse>;
    /**
     * Gets the status of a workspace's semantic index.
     *
     * @param workspacePath - Path to the workspace directory
     * @returns Semantic search status response
     */
    getSemanticSearchStatus(workspacePath: string): Promise<SemanticSearchStatusResponse>;
    /**
     * Performs a semantic search against a workspace's index.
     *
     * @param request - Search request with workspace path, query, and options
     * @returns Search results with relevance scoring
     */
    semanticSearch(request: SemanticSearchRequest): Promise<SemanticSearchResponse>;
    /**
     * Lists all customer organizations for admin view.
     *
     * @param params - Optional filter parameters
     * @returns Array of admin customer records
     */
    listAdminCustomers(params?: {
        plan?: string;
        search?: string;
    }): Promise<AdminCustomer[]>;
    /**
     * Gets detailed information about a specific customer organization.
     *
     * @param orgId - Organization ID
     * @returns Detailed admin customer record with members, subscription, and invoices
     */
    getAdminCustomerDetail(orgId: string): Promise<AdminCustomerDetail>;
    /**
     * Lists the full executor fleet across all organizations.
     *
     * @returns Array of executor fleet items
     */
    listAdminExecutorFleet(): Promise<AdminExecutorFleetItem[]>;
    /**
     * Gets aggregate revenue metrics for the admin dashboard.
     *
     * @returns Revenue metrics including MRR, customer counts, and revenue split
     */
    getRevenueMetrics(): Promise<RevenueMetrics>;
    /**
     * Gets the milestone tracker for a project.
     *
     * @param projectId - Project ID
     * @returns Milestone tracker with all milestones and progress
     */
    getMilestoneTracker(projectId: string): Promise<MilestoneTracker>;
    /**
     * Gets milestone progress for a task.
     *
     * Returns structured progress parsed from `.milestones.org` files
     * in the task's workspace.
     *
     * @param taskId - Task ID
     * @returns Milestone progress response
     */
    getTaskMilestones(taskId: string): Promise<MilestoneProgressResponse>;
    /**
     * Gets the accumulated git diff for a task's workspace.
     *
     * @param taskId - Task ID
     * @returns Task diff response with diff content and statistics
     */
    getTaskDiff(taskId: string): Promise<TaskDiffResponse>;
    /**
     * Lists task-management AgentFS snapshots.
     */
    listSnapshots(query?: ListSnapshotsQuery): Promise<ListSnapshotsResponse>;
    /**
     * Creates a task-management AgentFS snapshot.
     */
    createSnapshot(request: CreateSnapshotRequest): Promise<SnapshotMetadata>;
    /**
     * Gets task-management AgentFS snapshot metadata by local or content ID.
     */
    getSnapshot(id: string): Promise<SnapshotMetadata>;
    /**
     * Deletes a task-management AgentFS snapshot by local or content ID.
     */
    deleteSnapshot(id: string): Promise<DeleteSnapshotResponse>;
    /**
     * Diffs a snapshot against another snapshot. The `against` snapshot is the `from` side.
     */
    diffSnapshots(id: string, against: string): Promise<SnapshotDiffResponse>;
    /**
     * Lists task-management AgentFS branches.
     */
    listAgentFsBranches(query?: ListAgentFsBranchesQuery): Promise<ListAgentFsBranchesResponse>;
    /**
     * Creates a task-management AgentFS branch from a snapshot.
     */
    createAgentFsBranch(request: CreateAgentFsBranchRequest): Promise<AgentFsBranchInfo>;
    /**
     * Gets task-management AgentFS branch metadata.
     */
    getAgentFsBranch(id: string): Promise<AgentFsBranchInfo>;
    /**
     * Deletes task-management AgentFS branch metadata.
     */
    deleteAgentFsBranch(id: string): Promise<DeleteAgentFsBranchResponse>;
    /**
     * Diffs a task-management AgentFS branch from base snapshot to head snapshot.
     */
    diffAgentFsBranch(id: string): Promise<AgentFsBranchDiffResponse>;
    /**
     * Gets local materialization and lazy-fetch status for an AgentFS branch.
     */
    getAgentFsBranchStatus(id: string): Promise<AgentFsBranchStatusResponse>;
    /**
     * Reads an AgentFS CAS blob by content hash.
     */
    readAgentFsBlob(algorithm: string, hash: string, token?: string): Promise<AgentFsBlobDocument>;
    /**
     * Reads the paginated AgentFS manifest for a branch head.
     */
    getAgentFsBranchManifest(id: string, query?: AgentFsManifestQuery): Promise<AgentFsManifestResponse>;
    /**
     * Reads the paginated AgentFS manifest for an immutable snapshot.
     */
    getAgentFsSnapshotManifest(id: string, query?: AgentFsManifestQuery): Promise<AgentFsManifestResponse>;
    /**
     * Downloads a branch-head snapshot-carrying AHR from the daemon.
     */
    downloadAgentFsBranchAhr(id: string, query?: AgentFsAhrExportQuery): Promise<AgentFsAhrDocument>;
    /**
     * Downloads a snapshot-carrying AHR from the daemon.
     */
    downloadAgentFsSnapshotAhr(id: string, query?: AgentFsAhrExportQuery): Promise<AgentFsAhrDocument>;
    private downloadAgentFsAhr;
    /**
     * Prefetches blobs for an imported AgentFS branch into the local CAS.
     */
    prefetchAgentFsBranch(id: string, request: AgentFsPrefetchRequest): Promise<AgentFsPrefetchResponse>;
    /**
     * Imports an AgentFS branch or snapshot URL into a local read-only mount.
     */
    createAgentFsImport(request: CreateAgentFsImportRequest): Promise<CreateAgentFsImportResponse>;
    /**
     * Issues a short-lived public AgentFS share URL for a branch or snapshot.
     */
    createAgentFsShare(request: CreateAgentFsShareRequest): Promise<CreateAgentFsShareResponse>;
    /**
     * Revokes an AgentFS share capability token by revocation ID.
     */
    deleteAgentFsShare(tokenId: string): Promise<DeleteAgentFsShareResponse>;
    /**
     * Diffs a session through its AgentFS snapshot anchors.
     */
    diffSession(id: string): Promise<SessionDiffResponse>;
    /**
     * Lists editor windows registered with the daemon focus broker.
     */
    listEditorWindows(): Promise<EditorWindowListResponse>;
    /**
     * Registers or refreshes one editor window's rooted branch path.
     */
    registerEditorWindow(id: string, request: RegisterEditorWindowRequest): Promise<EditorWindowInfo>;
    /**
     * Requests that a registered editor window focus itself.
     */
    focusEditorWindow(id: string): Promise<EditorWindowFocusResponse>;
    /**
     * Computes a branch change manifest for editor refresh without retargeting.
     */
    sandboxDiff(id: string, from: string, to: string): Promise<SandboxRetargetResponse>;
    /**
     * Calls the retired OS-level editor retarget endpoint.
     *
     * Current servers return 410 Gone. Editor integrations should use
     * sandboxDiff plus BranchFS provider operations.
     */
    sandboxRetarget(id: string, request: SandboxRetargetRequest): Promise<SandboxRetargetResponse>;
    /**
     * Stores raw dirty-buffer bytes in the task-scoped editor stash.
     */
    stashSessionBuffer(id: string, editorPid: number, path: string, bytes: BodyInit): Promise<EditorStashResponse>;
    /**
     * Reads raw dirty-buffer bytes from the editor stash for one OS editor PID.
     */
    readStashedSessionBuffer(id: string, editorPid: number, path: string, range?: string): Promise<EditorStashDocument>;
    /**
     * Lists files modified between a session's base and selected/head snapshot.
     */
    listSessionFiles(id: string, query?: ListSessionFilesQuery): Promise<ListSessionFilesResponse>;
    /**
     * Fetches metadata for one file modified in a session diff.
     */
    getSessionFileMetadata(id: string, path: string, query?: SessionFileQuery): Promise<SessionFileMetadata>;
    /**
     * Returns the diff chunk for one file modified in a session.
     */
    diffSessionFile(id: string, path: string, query?: SessionFileDiffQuery): Promise<SessionFileDiffResponse>;
    /**
     * Branches a session from a persisted AgentFS snapshot or minimal moment ID.
     */
    branchSession(id: string, request: SessionBranchRequest): Promise<SessionBranchResponse>;
    /**
     * Returns the durable timeline for a session.
     */
    getSessionTimeline(id: string): Promise<SessionTimelineResponse>;
    /**
     * Mints a capability grant for a session and returns the permalink
     * (`POST /api/v1/sessions/{id}/shares`, Session-Sharing M6). Used by the
     * Share Control's Copy link action.
     *
     * @param id - Session ID
     * @param request - Mode / scope / expiry to grant
     * @returns The persisted grant, its opaque token, the permalink, and the
     *   visibility preview.
     */
    mintShare(id: string, request: MintShareRequest): Promise<MintShareResponse>;
    /**
     * Lists the active grants for a session (`GET /api/v1/sessions/{id}/shares`).
     * Powers the Share Control's Manage panel (active links list).
     */
    listShares(id: string): Promise<ShareListResponse>;
    /**
     * Revokes a grant (`DELETE /api/v1/sessions/{id}/shares/{grantId}`),
     * invalidating its token without touching the session or other links.
     */
    revokeShare(id: string, grantId: string): Promise<void>;
    /**
     * Lists the live participant roster for a session
     * (`GET /api/v1/sessions/{id}/participants`, Multi-Participant-Sessions M0).
     * Powers the Share Control Manage panel's participant list.
     */
    listParticipants(id: string): Promise<SessionParticipantsResponse>;
    /**
     * Removes a participant from the roster
     * (`DELETE /api/v1/sessions/{id}/participants/{participantId}`,
     * Session-Sharing M7 — the Manage panel's per-participant Remove).
     */
    removeParticipant(id: string, participantId: string): Promise<void>;
    /**
     * Downgrades a participant's authority
     * (`PATCH /api/v1/sessions/{id}/participants/{participantId}`,
     * Session-Sharing M7 — the Manage panel's per-participant Downgrade).
     *
     * @returns The updated roster entry.
     */
    downgradeParticipant(id: string, participantId: string, request?: DowngradeParticipantRequest): Promise<RosterEntry>;
    /**
     * Lists filesystem snapshots on a session timeline.
     */
    listSessionFsSnapshots(id: string, query?: ListSessionFsSnapshotsQuery): Promise<ListSessionFsSnapshotsResponse>;
    /**
     * Reclaims disk space by deleting the selected session filesystem snapshots.
     *
     * Pinned snapshots (the active snapshot and branch points with live
     * descendants) are rejected server-side and reported in `rejected`; the
     * response returns the recomputed session footprint so the caller can update
     * the storage bar and the Task Details "changes recorded" chip live.
     *
     * Backs `POST /api/v1/sessions/:id/fs-snapshots/reclaim`.
     */
    reclaimSessionFsSnapshots(id: string, request: ReclaimSessionFsSnapshotsRequest): Promise<ReclaimSessionFsSnapshotsResponse>;
    /**
     * Fetches the rolled-up analytics records for the Analytics screen at the
     * requested scope (`session` / `project` / `global`).
     *
     * The response carries the session→project→global rolled-up counters and
     * time-series samples plus the aggregated snapshot footprint; the Analytics
     * view-model derives the rendered metric sections (halts, wait-time, context
     * heatmap, models, tokens, …) from these records.
     *
     * Backs `GET /api/v1/analytics` (Session-Analytics M5).
     */
    getAnalytics(query: AnalyticsQuery): Promise<AnalyticsRollup>;
    /**
     * Fetches the commercial (platform-only) analytics payload for the global
     * Analytics view: per-user token totals, served-token facts + rate table
     * (priced into the equivalent-cost report), per-user activity breakdowns and
     * average concurrent sessions per user.
     *
     * A projection of the PM0/PM1 `ah-platform-analytics` reports. Only served on
     * the commercial deployment — the WebUI gates its use (and this call) behind
     * the `commercialAnalytics` platform capability, so it is absent in
     * open-source deployments.
     *
     * Backs `GET /api/v1/platform/analytics` (Platform-Analytics PM2).
     */
    getPlatformAnalytics(): Promise<PlatformAnalyticsPayload>;
    /**
     * Fetches the per-user prompt feed for the Analytics screen scoped to a
     * selected user: that user's authored messages (task prompts, follow-up
     * instructions, feedback responses) across all their sessions/tasks, with
     * surrounding agent activity as secondary context, plus the per-org review
     * policy that gates who may review whom.
     *
     * A commercial-only projection over the already-captured session record (it
     * captures NO new content). Only served on the commercial deployment — the
     * WebUI gates its use (and this call) behind the `promptFeed` platform
     * capability AND the review policy, so it is absent in open-source
     * deployments.
     *
     * Backs `GET /api/v1/platform/analytics/prompt-feed` (Platform-Analytics PM3).
     */
    getPromptFeed(userId: string): Promise<PromptFeedPayload>;
    /**
     * Creates a filesystem snapshot on a session timeline.
     */
    createSessionFsSnapshot(id: string, request: CreateSessionFsSnapshotRequest): Promise<SessionFsSnapshot>;
    /**
     * Creates a named user moment and an associated branchable filesystem snapshot.
     */
    createSessionMoment(id: string, request: CreateSessionMomentRequest): Promise<SessionMoment>;
    /**
     * Resolves a read-only seek surface for a session timeline reference.
     */
    seekSession(id: string, request: SessionSeekRequest): Promise<SessionSeekResponse>;
    /**
     * Branches a session from a timeline timestamp, moment, or snapshot.
     */
    branchSessionFromMoment(id: string, request: SessionBranchFromMomentRequest): Promise<SessionBranchFromMomentResponse>;
    /**
     * Lists child session branches in the session DAG.
     */
    listSessionBranches(id: string): Promise<SessionBranchesResponse>;
    /**
     * Produces a deterministic lightweight session summary.
     */
    summarizeSession(id: string, request: SessionSummarizeRequest): Promise<SessionSummarizeResponse>;
    /**
     * Downloads durable session recording data reconstructed from AHR events.
     */
    downloadSessionRecording(id: string, query?: SessionRecordingQuery): Promise<SessionRecordingResponse>;
    /**
     * Reads bytes from a task-management AgentFS branch head snapshot.
     */
    readAgentFsBranchFile(id: string, path: string, range?: string): Promise<AgentFsBranchFileDocument>;
    /**
     * Creates or replaces bytes in a task-management AgentFS branch head.
     */
    writeAgentFsBranchFile(id: string, path: string, bytes: Blob | ArrayBuffer | Uint8Array | string, expectedHead?: string): Promise<BranchFsMutationResponse>;
    /**
     * Creates a directory in a task-management AgentFS branch head.
     */
    createAgentFsBranchDirectory(id: string, path: string, expectedHead?: string): Promise<BranchFsMutationResponse>;
    /**
     * Deletes a file or empty directory from a task-management AgentFS branch head.
     */
    deleteAgentFsBranchPath(id: string, path: string, expectedHead?: string): Promise<BranchFsMutationResponse>;
    /**
     * Moves or renames a file or directory in a task-management AgentFS branch head.
     */
    moveAgentFsBranchPath(id: string, request: BranchFsMoveRequest, expectedHead?: string): Promise<BranchFsMutationResponse>;
    /**
     * Reads raw bytes from a session's selected/head snapshot.
     */
    readSessionFile(id: string, path: string, options?: {
        range?: string;
        snapshotId?: string;
    }): Promise<SessionFileDocument>;
    /**
     * Lists research threads for a task.
     *
     * Returns all sessions associated with the task represented as research
     * threads. Each session's prompt is used as the thread query.
     *
     * @param taskId - Task ID
     * @returns Research threads response
     */
    listResearchThreads(taskId: string): Promise<ResearchThreadsResponse>;
    /**
     * Gets sessions belonging to a task with DAG topology information.
     *
     * Returns all sessions for a task with parent relationships needed
     * for SessionGraph visualization. Sessions include `parentSessionIds`
     * and `continuesFrom` fields for constructing the session DAG.
     *
     * @param taskId - Task ID
     * @returns Task sessions response with DAG topology
     */
    getTaskSessions(taskId: string): Promise<TaskSessionsResponse>;
    /**
     * Lists the task-associated context files (registered + auto-discovered).
     *
     * See `Long-Horizon-Task-Execution.md` §Context Files API. The daemon
     * returns metadata only (no contents).
     *
     * @param taskId - Task ID
     */
    listContextFiles(taskId: string): Promise<ListContextFilesResponse>;
    /**
     * Appends text to an append-only task context file.
     *
     * Used by the WebUI to push follow-up instructions into the manager
     * agent's `.ah/instructions.md` inbox without restarting the loop. The
     * `name` segment must already exist in the task's registered or
     * auto-discovered context files (e.g. `"instructions"`).
     *
     * @param taskId - Task ID
     * @param name - Stable kebab-case file identifier
     * @param body - Text to append (verbatim — caller controls newlines)
     */
    appendContextFile(taskId: string, name: string, body: AppendContextFileRequest): Promise<void>;
    /**
     * Returns the feature catalog for a task.
     *
     * Reads the feature catalog from the task's workspace loop-state directory.
     * Returns an empty feature list if no feature catalog has been created yet.
     *
     * @param taskId - Task ID
     * @returns Feature catalog response with features, total count, and status counts
     */
    getFeatureCatalog(taskId: string): Promise<FeatureCatalogResponse>;
    /**
     * Lists manager agent notifications.
     *
     * @param params - Optional filter parameters
     * @returns Notification list with unread count
     */
    listNotifications(params?: {
        unreadOnly?: boolean;
        limit?: number;
    }): Promise<NotificationListResponse>;
    /**
     * Marks a single notification as read.
     *
     * @param id - Notification ID
     * @returns Updated notification
     */
    markNotificationRead(id: string): Promise<ManagerNotification>;
    /**
     * Marks all notifications as read.
     */
    markAllNotificationsRead(): Promise<void>;
    /**
     * Lists configured notification channels.
     *
     * @returns Array of notification channels
     */
    listChannels(): Promise<NotificationChannel[]>;
    /**
     * Gets a specific notification channel by ID.
     *
     * @param id - Channel ID
     * @returns Channel details
     */
    getChannel(id: string): Promise<NotificationChannel>;
    /**
     * Creates a new notification channel.
     *
     * Registers a communication channel (Slack, Discord, Email, or Webhook)
     * for the manager agent to send notifications and task updates.
     *
     * @param data - Channel creation request with type, name, and config
     * @returns Created channel
     */
    createChannel(data: CreateChannelRequest): Promise<NotificationChannel>;
    /**
     * Updates a notification channel's configuration.
     *
     * @param id - Channel ID
     * @param data - Fields to update
     * @returns Updated channel
     */
    updateChannel(id: string, data: UpdateChannelRequest): Promise<NotificationChannel>;
    /**
     * Sends a test message through a notification channel.
     *
     * @param id - Channel ID
     * @returns Success status
     */
    testChannel(id: string): Promise<{
        success: boolean;
        message: string;
    }>;
    /**
     * Deletes a notification channel.
     *
     * @param id - Channel ID
     */
    deleteChannel(id: string): Promise<void>;
    /**
     * Gets the manager agent's online status.
     *
     * @returns Manager status including online state and uptime
     */
    getManagerStatus(): Promise<{
        online: boolean;
        uptime: number;
        version: string;
    }>;
    /**
     * Lists stored credentials.
     *
     * @returns Array of credentials (without sensitive data)
     */
    listCredentials(): Promise<Credential[]>;
    /**
     * Adds a new credential.
     *
     * @param data - Credential creation data
     * @returns Created credential (without sensitive data)
     */
    addCredential(data: CreateCredentialRequest): Promise<Credential>;
    /**
     * Deletes a credential.
     *
     * @param id - Credential ID
     */
    deleteCredential(id: string): Promise<void>;
    /**
     * Rotates a credential (generates new credential data).
     *
     * @param id - Credential ID
     * @returns Updated credential
     */
    rotateCredential(id: string): Promise<Credential>;
    /**
     * Lists desktop sessions for a given parent session.
     *
     * @param sessionId - Parent session ID
     * @returns Array of desktop sessions
     */
    listDesktopSessions(sessionId: string): Promise<DesktopSession[]>;
    /**
     * Gets the accessibility tree for a desktop session.
     *
     * @param desktopSessionId - Desktop session ID
     * @returns Root accessibility node with children
     */
    getAccessibilityTree(desktopSessionId: string): Promise<AccessibilityNode>;
    /**
     * Gets the latest screenshot URL for a desktop session.
     *
     * @param desktopSessionId - Desktop session ID
     * @returns Screenshot as a Blob
     */
    getDesktopScreenshot(desktopSessionId: string): Promise<Blob>;
    /**
     * Gets the status of the headless-desktop remote-view (noVNC) session.
     *
     * Used by the WebUI Remote View page to discover whether a live desktop
     * session is available and, if so, the noVNC web-client URL to embed in an
     * `<iframe>` so the user can see and drive the session (for example to log
     * into chatgpt.com inside the headless desktop).
     *
     * @returns Remote-view status including the embeddable `webClientUrl` when
     *   a session is active
     */
    getRemoteViewStatus(): Promise<RemoteViewStatusResponse>;
    /**
     * Gets the voice session for a given parent session.
     *
     * @param sessionId - Parent session ID
     * @returns Voice session details
     */
    getVoiceSession(sessionId: string): Promise<VoiceSession>;
    /**
     * Gets the full transcript for a voice session.
     *
     * @param sessionId - Parent session ID
     * @returns Voice transcript with segments
     */
    getVoiceTranscript(sessionId: string): Promise<VoiceTranscript>;
    /**
     * Gets configured TTS backends and voices for voice output selection.
     *
     * @returns TTS backend health and voice metadata
     */
    getVoiceTtsBackends(): Promise<VoiceTtsBackendsResponse>;
    /**
     * Gets MCP-style descriptor metadata for manager voice resources, prompts, and tools.
     *
     * @returns Deterministic REST descriptor metadata for future MCP/UI wiring
     */
    getManagerVoiceDescriptors(): Promise<ManagerVoiceDescriptorsResponse>;
    /**
     * Synthesizes a bounded preview phrase with the selected local TTS backend.
     *
     * @param data - Backend, voice, optional preview text, and synthesis options
     * @returns Base64 WAV preview audio plus metadata
     */
    previewVoiceTts(data: VoiceTtsPreviewRequest): Promise<VoiceTtsPreviewResponse>;
    /**
     * Opens a persistent voice-call session.
     *
     * @param data - Call source, preferences, and source-context metadata
     * @returns Server-backed call identity and sequencing state
     */
    startVoiceCall(data: VoiceCallStartRequest): Promise<VoiceCallStartResponse>;
    /**
     * Pushes a WAV audio chunk into a persistent voice-call session.
     *
     * This JSON helper sends base64-encoded WAV bytes. Raw WAV uploads can be
     * added later without changing the persistent-call response contract.
     *
     * @param callId - Persistent voice-call id returned by startVoiceCall
     * @param data - Base64 WAV chunk payload and sequencing metadata
     * @returns Accepted chunk state and any emitted voice-call events
     */
    pushVoiceCallChunk(callId: string, data: VoiceCallChunkJsonRequest): Promise<VoiceCallChunkResponse>;
    /**
     * Reconnects to an existing persistent voice-call session.
     *
     * @param callId - Persistent voice-call id
     * @returns Current call state and buffered events
     */
    reconnectVoiceCall(callId: string): Promise<VoiceCallReconnectResponse>;
    /**
     * Finalizes a persistent voice-call session.
     *
     * @param callId - Persistent voice-call id
     * @returns Final call state and terminal events
     */
    finalizeVoiceCall(callId: string): Promise<VoiceCallFinalizeResponse>;
    /**
     * Lists configuration entries, optionally filtered by scope.
     *
     * @param scope - Optional scope filter (e.g., "user", "repo")
     * @returns Array of configuration entries
     */
    listConfig(scope?: string): Promise<ConfigEntry[]>;
    /**
     * Updates a configuration value.
     *
     * @param data - Configuration update request
     * @returns Updated configuration entry
     */
    updateConfig(data: ConfigUpdateRequest): Promise<ConfigEntry>;
    /**
     * Resets a configuration key to its default value.
     *
     * @param key - Configuration key to reset
     */
    resetConfig(key: string): Promise<void>;
    /**
     * Lists all browser profiles.
     *
     * @returns List of browser profiles
     */
    listBrowserProfiles(): Promise<BrowserProfileListResponse>;
    /**
     * Creates a new browser profile.
     *
     * @param data - Profile creation data
     * @returns Created browser profile
     */
    createBrowserProfile(data: Omit<BrowserProfile, 'id' | 'status' | 'lastUsed'>): Promise<BrowserProfile>;
    /**
     * Deletes a browser profile.
     *
     * @param id - Profile ID to delete
     */
    deleteBrowserProfile(id: string): Promise<void>;
    /**
     * Checks the authentication status of a browser profile.
     *
     * @param id - Profile ID
     * @returns Updated profile with current status
     */
    checkProfileStatus(id: string): Promise<BrowserProfile>;
    /**
     * Launches the login flow for a browser profile.
     *
     * Opens a browser window for the user to authenticate.
     *
     * @param id - Profile ID
     * @returns Status response
     */
    launchLoginFlow(id: string): Promise<{
        status: string;
    }>;
    /**
     * Gets snapshot browser data for a session.
     *
     * @param sessionId - Session ID
     * @returns Snapshot browser data including snapshots, branches, and provider status
     */
    getSnapshotBrowser(sessionId: string): Promise<SnapshotBrowserData>;
    /**
     * Creates a branch from a snapshot.
     *
     * @param snapshotId - Snapshot ID to branch from
     * @param branchName - Name for the new branch
     * @returns Created branch
     */
    createBranchFromSnapshot(snapshotId: string, branchName: string): Promise<FsBranch>;
    /**
     * Lists branches for a session.
     *
     * @param sessionId - Session ID
     * @returns Array of branches
     */
    listBranches(sessionId: string): Promise<FsBranch[]>;
    /**
     * Starts a new arena battle between two anonymized models.
     *
     * The server selects two models based on the arena mode and returns
     * a battle object with anonymized identities. Model names are revealed
     * only after voting.
     *
     * @param data - Arena start request with prompt, category, mode, and thinking level
     * @returns The created arena battle
     */
    startArenaBattle(data: ArenaStartRequest): Promise<ArenaBattle>;
    /**
     * Submits a vote for an arena battle.
     *
     * Reveals the actual model identities and returns updated ELO ratings.
     *
     * @param data - Vote request with battle ID and result
     * @returns Model reveals and new ELO ratings
     */
    voteArenaBattle(data: ArenaVoteRequest): Promise<ArenaVoteResponse>;
    /**
     * Gets leaderboard data for a category with optional filters.
     *
     * @param filters - Category, optional language, and time range
     * @returns Leaderboard with ranked model ratings
     */
    getLeaderboard(filters: LeaderboardFilters): Promise<LeaderboardResponse>;
    /**
     * Gets arena battle history with optional filters.
     *
     * @param params - Optional limit and category filter
     * @returns Array of past arena battles
     */
    getArenaBattleHistory(params?: {
        limit?: number;
        category?: ArenaCategory;
    }): Promise<ArenaBattle[]>;
    /**
     * Gets the current user preferences.
     *
     * Returns default (empty) preferences if none have been saved yet.
     *
     * @returns Current user preferences
     */
    getUserPreferences(): Promise<UserPreferences>;
    /**
     * Updates user preferences with merge semantics.
     *
     * Only the fields present in `prefs` are updated; absent fields retain
     * their previous values.
     *
     * @param prefs - Partial preferences to merge
     * @returns Full merged preferences after the update
     */
    updateUserPreferences(prefs: Partial<UserPreferences>): Promise<UserPreferences>;
    /**
     * Lists the effective default Extra set plus the installed store.
     *
     * Backed by `GET /api/v1/extras`. The `default` list is the layered set after
     * the monotonic policy floor; `installed` is the local store; `clamped` names
     * privileged grants the policy floor clamped.
     *
     * @returns The effective default set and installed store
     */
    listExtras(): Promise<ExtrasListResponse>;
    /**
     * Gets an Extra's parsed manifest summary (capability audit surface).
     *
     * Backed by `GET /api/v1/extras/{name}`.
     *
     * @param name - The Extra name
     * @returns The Extra's manifest summary
     */
    getExtra(name: string): Promise<ExtraInfo>;
    /**
     * Adds an Extra to the `[extras] default` set at the chosen scope.
     *
     * Backed by `POST /api/v1/extras`. The scope defaults to `user` server-side.
     *
     * @param request - The Extra reference plus optional scope/source
     * @returns The mutation result, including any policy-floor warning
     */
    addExtra(request: AddExtraRequest): Promise<ExtrasMutationResponse>;
    /**
     * Removes an Extra from the `[extras] default` set at the chosen scope.
     *
     * Backed by `DELETE /api/v1/extras/{name}`. Pass `purge` to also delete the
     * Extra's files from the local store.
     *
     * @param name - The Extra name to remove
     * @param options - Optional scope (`user` default) and purge flag
     * @returns The mutation result
     */
    removeExtra(name: string, options?: {
        scope?: string;
        purge?: boolean;
    }): Promise<ExtrasMutationResponse>;
    /**
     * Browses the Extras PUBLISHED in a Marketplace registry — the registry
     * catalog counterpart to {@link listExtras} (which lists the local store).
     *
     * Backed by `GET /api/v1/marketplace/extras`. Each returned Extra carries its
     * available versions, publisher id, and the latest version's declared
     * capability-audit surface (MCP hosts, credential scopes, plugins) so the
     * surface can be reviewed before install.
     *
     * @param options - Optional `registry` root to browse (defaults to the
     *   server's workspace `.ah/org/extras`) and a `q` search term matched against
     *   each Extra's name + description.
     * @returns The published-Extra catalog for the browsed registry
     */
    browseMarketplace(options?: {
        registry?: string;
        q?: string;
    }): Promise<MarketplaceBrowseResponse>;
    /**
     * Lists the paid Extra SKU catalog — the price-book rows a paid Extra entitles
     * against. Backed by `GET /api/v1/catalog/extras` (unauthenticated static
     * registry, mirroring `catalog/machine-classes`). Each entry carries its
     * `id` (`extra-*` SKU), display copy, billing `unit`, `priceCents`, and whether
     * it is `selfServe`. Consumed by the in-product Marketplace feature-slot (PM2).
     *
     * @returns The paid Extra SKU catalog
     */
    listExtraCatalog(): Promise<ExtraSku[]>;
    /**
     * Checks an organization's entitlement for a paid Extra SKU. Backed by
     * `GET /api/v1/orgs/:org/entitlements/:sku` (cookie-session; a non-member is
     * denied `403`). Fail-safe: a stale, non-active, or absent entitlement yields
     * `entitled: false` with a `reason`. This is the same endpoint the agent-harbor
     * client gate (EX9) consumes at Extra launch.
     *
     * @param orgId - Organization ID
     * @param sku - The `extra-*` SKU to check
     * @returns The entitlement decision
     */
    getEntitlement(orgId: string, sku: string): Promise<EntitlementCheck>;
    /**
     * Creates a Stripe Checkout session for purchasing a paid Extra. Backed by
     * `POST /api/v1/orgs/:org/extras/:sku/checkout` (cookie-session + CSRF;
     * requires `ManageBilling`). The caller redirects the browser to the returned
     * URL; on completion the platform reconciles the per-SKU entitlement via the
     * signed-projection inbox (a client can never self-assign an entitlement).
     *
     * @param orgId - Organization ID
     * @param sku - The self-serve `extra-*` SKU to purchase
     * @returns Checkout session URL and ID
     */
    createExtraCheckout(orgId: string, sku: string): Promise<CheckoutSessionResponse>;
    /**
     * Lists pending sudo approvals for a session.
     *
     * Backed by the broker's in-process `PendingRegistry` via
     * `GET /api/v1/sessions/{id}/sudo-approvals`. Returns an empty list when no
     * broker is armed for the session.
     *
     * @param sessionId - Session ID
     * @returns Pending sudo approvals (ordered by request id)
     */
    listSudoApprovals(sessionId: string): Promise<SudoApprovalListResponse>;
    /**
     * Resolves a pending sudo approval with a decision.
     *
     * Posts to `POST /api/v1/sessions/{id}/sudo-approvals/{rid}/decision`,
     * unblocking the parked broker invocation. When the broker is unarmed and the
     * decision is an approval, an optional transient `credential` arms the
     * fallback backend — it is moved out-of-band straight into the broker's
     * `ApprovalOutcome.credential` and is never persisted, logged, or audited.
     *
     * @param sessionId - Session ID
     * @param requestId - Broker-assigned approval request id
     * @param request - Decision plus optional transient credential
     * @returns Whether the pending request was found and resolved
     */
    resolveSudoApproval(sessionId: string, requestId: number, request: ResolveSudoApprovalRequest): Promise<ResolveSudoApprovalResponse>;
    /**
     * Lists pending domain approvals for a session.
     *
     * Backed by the egress broker's in-process `PendingRegistry` via
     * `GET /api/v1/sessions/{id}/domain-approvals`. Returns an empty list when no
     * broker is armed for the session.
     *
     * @param sessionId - Session ID
     * @returns Pending domain approvals (ordered by request id)
     */
    listDomainApprovals(sessionId: string): Promise<DomainApprovalListResponse>;
    /**
     * Resolves a pending domain approval with a decision.
     *
     * Posts to `POST /api/v1/sessions/{id}/domain-approvals/{rid}/decision`,
     * unblocking the parked broker invocation. A domain grant carries no
     * credential (contrast {@link resolveSudoApproval}).
     *
     * @param sessionId - Session ID
     * @param requestId - Broker-assigned approval request id
     * @param request - The decision to apply
     * @returns Whether the pending request was found and resolved
     */
    resolveDomainApproval(sessionId: string, requestId: number, request: ResolveDomainApprovalRequest): Promise<ResolveDomainApprovalResponse>;
    /**
     * Lists login requests, optionally filtered by status.
     *
     * Backed by `GET /api/v1/login-requests`. A `LoginRequest` is a durable,
     * top-level resource that turns a missing/expired provider session into a
     * user-visible Inbox task; the WebUI blocked-bucket "LOGIN REQUIRED" card
     * surfaces `pending` requests. See
     * `specs/Public/Interactive-Login-Requests.md`.
     *
     * @param status - Optional status filter (e.g. `pending`)
     * @returns The matching login requests
     */
    listLoginRequests(status?: string): Promise<LoginRequestListResponse>;
    /**
     * Gets a single login request by id.
     *
     * Backed by `GET /api/v1/login-requests/{id}`. The card polls this to observe
     * the request advancing to `completed` (render the explicit success state) or
     * an inline carry error (kept `pending`).
     *
     * @param requestId - Login request id
     * @returns The login request record
     */
    getLoginRequest(requestId: string): Promise<LoginRequest>;
    /**
     * Transitions a login request to a terminal state.
     *
     * Backed by `POST /api/v1/login-requests/{id}/transition`. The WebUI Cancel
     * action transitions the request to `withdrawn`, tearing down the owned
     * surface. Only a `pending` request may transition.
     *
     * @param requestId - Login request id
     * @param request - The target terminal status
     * @returns The new status
     */
    transitionLoginRequest(requestId: string, request: TransitionLoginRequest): Promise<TransitionLoginResponse>;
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