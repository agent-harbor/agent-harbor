/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Context, Effect, Layer } from 'effect';
import type {
  CreateTaskRequest,
  CreateTaskResponse,
  Session,
  SessionBranchRequest,
  SessionBranchResponse,
  SessionPromptResponse,
  SessionsListResponse,
  DraftCreate,
  DraftTask,
  DraftUpdate,
  LogsResponse,
  RepositoriesListResponse,
  RepositoryItem,
  RepositoryBranchesResponse,
  AgentType,
  RuntimeType,
  ExecutorSummaryResponse,
  FleetAvailabilityQuery,
  FleetAvailabilityResponse,
  MilestoneProgressResponse,
  FeedbackListResponse,
  RespondToFeedbackRequest,
  RespondToFeedbackResponse,
  SemanticSearchStatusResponse,
  SemanticSearchRequest,
  SemanticSearchResponse,
  TaskDiffResponse,
  SessionDiffResponse,
  SudoApprovalListResponse,
  ResolveSudoApprovalRequest,
  ResolveSudoApprovalResponse,
  DomainApprovalListResponse,
  ResolveDomainApprovalRequest,
  ResolveDomainApprovalResponse,
  ExtensionInfo,
  ExtensionsListResponse,
  AddExtensionRequest,
  ExtensionsMutationResponse,
  ExtensionOptionsResponse,
  ExtensionOptionsScope,
  SetExtensionOptionsRequest,
  ExtensionDefaultsResponse,
  SetExtensionDefaultsRequest,
  MarketplaceBrowseResponse,
  ConfigReloadRequest,
  ConfigReloadResponse,
  RestApiClient,
} from '../api.js';

/**
 * ApiClient service interface wrapping the @agent-harbor/rest-client.
 * Provides Effect-based API for all REST operations with dependency injection.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export interface ApiClient {
  /**
   * Creates a new task.
   *
   * @param data - Task creation request data
   * @returns Effect that yields task creation response
   */
  readonly createTask: (data: CreateTaskRequest) => Effect.Effect<CreateTaskResponse, Error>;

  /**
   * Lists sessions with optional filtering.
   *
   * @param params - Optional filter parameters
   * @returns Effect that yields paginated list of sessions
   */
  readonly listSessions: (params?: {
    status?: string;
    tenantId?: string;
    projectId?: string;
    page?: number;
    perPage?: number;
  }) => Effect.Effect<SessionsListResponse, Error>;

  /**
   * Gets a specific session by ID.
   *
   * @param sessionId - Session ID
   * @returns Effect that yields session details
   */
  readonly getSession: (sessionId: string) => Effect.Effect<Session, Error>;

  /**
   * Stops a running session.
   *
   * @param sessionId - Session ID
   * @returns Effect that completes when session is stopped
   */
  readonly stopSession: (sessionId: string) => Effect.Effect<void, Error>;

  /**
   * Sends a prompt to a running session.
   *
   * @param sessionId - Session ID
   * @param text - Prompt text
   * @returns Effect that yields prompt acceptance response
   */
  readonly promptSession: (
    sessionId: string,
    text: string,
  ) => Effect.Effect<SessionPromptResponse, Error>;

  /**
   * Cancels a session.
   *
   * @param sessionId - Session ID
   * @returns Effect that completes when session is cancelled
   */
  readonly cancelSession: (sessionId: string) => Effect.Effect<void, Error>;

  /**
   * Gets logs for a session.
   *
   * @param sessionId - Session ID
   * @param tail - Optional number of recent log lines to retrieve
   * @returns Effect that yields logs response
   */
  readonly getSessionLogs: (sessionId: string, tail?: number) => Effect.Effect<LogsResponse, Error>;

  /**
   * Lists the repositories the service has indexed (`GET /api/v1/repos`).
   *
   * `tenantId`/`projectId` mirror {@link listDrafts}: the scope is threaded as
   * `org_id`/`project_id`, because an unscoped read returns the default
   * tenant's repositories rather than the caller's.
   *
   * @param params - Optional tenant/project scope
   * @returns Effect that yields repositories list
   */
  readonly listRepositories: (params?: {
    tenantId?: string;
    projectId?: string;
  }) => Effect.Effect<RepositoriesListResponse, Error>;

  /**
   * Lists a repository's branches (`GET /api/v1/repositories/{id}/branches`).
   *
   * Backs the branch selector's "Live autocomplete from git repository"
   * (`specs/WebUI-PRD.md` §"Branch Selector Details").
   *
   * @param repositoryId - Repository ID from {@link listRepositories}
   * @param params - Optional tenant/project scope
   * @returns Effect that yields the repository's branches
   */
  readonly listRepositoryBranches: (
    repositoryId: string,
    params?: { tenantId?: string; projectId?: string },
  ) => Effect.Effect<RepositoryBranchesResponse, Error>;

  /**
   * Gets a specific repository by ID.
   *
   * @param repoId - Repository ID
   * @returns Effect that yields repository details
   */
  readonly getRepository: (repoId: string) => Effect.Effect<RepositoryItem, Error>;

  /**
   * Lists available agent types.
   *
   * @returns Effect that yields object with items array of agent types
   */
  readonly listAgents: () => Effect.Effect<{ items: AgentType[] }, Error>;

  /**
   * Lists available runtime types.
   *
   * @returns Effect that yields object with items array of runtime types
   */
  readonly listRuntimes: () => Effect.Effect<{ items: RuntimeType[] }, Error>;

  /**
   * Creates a new draft.
   *
   * @param data - Draft creation data
   * @returns Effect that yields created draft
   */
  readonly createDraft: (data: DraftCreate) => Effect.Effect<DraftTask, Error>;

  /**
   * Updates an existing draft.
   *
   * @param id - Draft ID
   * @param data - Draft update data
   * @returns Effect that yields updated draft
   */
  readonly updateDraft: (id: string, data: DraftUpdate) => Effect.Effect<DraftTask, Error>;

  /**
   * Deletes a draft.
   *
   * @param id - Draft ID
   * @returns Effect that completes when draft is deleted
   */
  readonly deleteDraft: (id: string) => Effect.Effect<void, Error>;

  /**
   * Lists all drafts.
   *
   * @param params - Optional tenant/project scope, mirroring {@link listSessions}.
   *   Omitting it reads the default tenant, which silently returns another
   *   scope's drafts when the caller is operating inside one.
   * @returns Effect that yields object with items array of drafts
   */
  readonly listDrafts: (params?: {
    tenantId?: string;
    projectId?: string;
  }) => Effect.Effect<{ items: DraftTask[] }, Error>;

  /**
   * Gets executor summary for dashboard badge.
   *
   * @returns Effect that yields executor summary
   */
  readonly getExecutorSummary: () => Effect.Effect<ExecutorSummaryResponse, Error>;

  /**
   * Gets current executor fleet availability.
   *
   * @param params - Optional filter parameters
   * @returns Effect that yields fleet availability
   */
  readonly getFleetAvailability: (
    params?: FleetAvailabilityQuery,
  ) => Effect.Effect<FleetAvailabilityResponse, Error>;

  /**
   * Gets milestone progress for a task.
   *
   * @param taskId - Task ID
   * @returns Effect that yields milestone progress
   */
  readonly getTaskMilestones: (taskId: string) => Effect.Effect<MilestoneProgressResponse, Error>;

  /**
   * Lists feedback requests for a task.
   *
   * @param taskId - Task ID
   * @param params - Optional filter parameters
   * @returns Effect that yields feedback list
   */
  readonly listFeedback: (
    taskId: string,
    params?: { status?: string; type?: string; limit?: number; offset?: number },
  ) => Effect.Effect<FeedbackListResponse, Error>;

  /**
   * Responds to a feedback request.
   *
   * @param taskId - Task ID
   * @param feedbackId - Feedback request ID
   * @param request - Response data
   * @returns Effect that yields response confirmation
   */
  readonly respondToFeedback: (
    taskId: string,
    feedbackId: string,
    request: RespondToFeedbackRequest,
  ) => Effect.Effect<RespondToFeedbackResponse, Error>;

  /**
   * Gets the status of a workspace's semantic index.
   *
   * @param workspacePath - Path to the workspace directory
   * @returns Effect that yields semantic search status
   */
  readonly getSemanticSearchStatus: (
    workspacePath: string,
  ) => Effect.Effect<SemanticSearchStatusResponse, Error>;

  /**
   * Performs a semantic search against a workspace's index.
   *
   * @param request - Search request
   * @returns Effect that yields search results
   */
  readonly semanticSearch: (
    request: SemanticSearchRequest,
  ) => Effect.Effect<SemanticSearchResponse, Error>;

  /**
   * Gets the accumulated git diff for a task.
   *
   * @param taskId - Task ID
   * @returns Effect that yields task diff
   */
  readonly getTaskDiff: (taskId: string) => Effect.Effect<TaskDiffResponse, Error>;

  /**
   * Gets the snapshot-backed diff for a session.
   *
   * @param sessionId - Session ID
   * @returns Effect that yields session diff
   */
  readonly diffSession: (sessionId: string) => Effect.Effect<SessionDiffResponse, Error>;

  /**
   * Branches a session from a persisted snapshot or minimal moment ID.
   */
  readonly branchSession: (
    sessionId: string,
    request: SessionBranchRequest,
  ) => Effect.Effect<SessionBranchResponse, Error>;

  /**
   * Lists pending sudo approvals for a session (M5/M6 sudo broker).
   *
   * @param sessionId - Session ID
   * @returns Effect that yields the pending sudo approvals
   */
  readonly listSudoApprovals: (sessionId: string) => Effect.Effect<SudoApprovalListResponse, Error>;

  /**
   * Resolves a pending sudo approval with a decision (and optional transient
   * credential that arms the fallback backend; never persisted/logged).
   *
   * @param sessionId - Session ID
   * @param requestId - Broker-assigned approval request id
   * @param request - Decision plus optional transient credential
   * @returns Effect that yields whether the request was resolved
   */
  readonly resolveSudoApproval: (
    sessionId: string,
    requestId: number,
    request: ResolveSudoApprovalRequest,
  ) => Effect.Effect<ResolveSudoApprovalResponse, Error>;

  /**
   * Lists pending domain approvals for a session (EG1 egress broker).
   *
   * @param sessionId - Session ID
   * @returns Effect that yields the pending domain approvals
   */
  readonly listDomainApprovals: (
    sessionId: string,
  ) => Effect.Effect<DomainApprovalListResponse, Error>;

  /**
   * Resolves a pending domain approval with a decision (no credential — a
   * domain grant needs none).
   *
   * @param sessionId - Session ID
   * @param requestId - Broker-assigned approval request id
   * @param request - The decision to apply
   * @returns Effect that yields whether the request was resolved
   */
  readonly resolveDomainApproval: (
    sessionId: string,
    requestId: number,
    request: ResolveDomainApprovalRequest,
  ) => Effect.Effect<ResolveDomainApprovalResponse, Error>;

  /**
   * Lists the effective default Extension set plus the installed store (EX5).
   *
   * @returns Effect that yields the Extensions list response
   */
  readonly listExtensions: () => Effect.Effect<ExtensionsListResponse, Error>;

  /**
   * Gets an Extension's parsed manifest summary (capability audit surface).
   *
   * @param name - The Extension name
   * @returns Effect that yields the Extension info
   */
  readonly getExtra: (name: string) => Effect.Effect<ExtensionInfo, Error>;

  /**
   * Adds an Extension to the `[extensions] default` set at the chosen scope.
   *
   * @param request - The Extension reference plus optional scope/source
   * @returns Effect that yields the mutation result
   */
  readonly addExtra: (
    request: AddExtensionRequest,
  ) => Effect.Effect<ExtensionsMutationResponse, Error>;

  /**
   * Removes an Extension from the `[extensions] default` set at the chosen scope.
   *
   * @param name - The Extension name to remove
   * @param options - Optional scope and purge flag
   * @returns Effect that yields the mutation result
   */
  readonly removeExtra: (
    name: string,
    options?: { scope?: string; purge?: boolean },
  ) => Effect.Effect<ExtensionsMutationResponse, Error>;

  /**
   * Gets an Extension's `[[options]]` schema plus stored + resolved values (EX13).
   *
   * @param name - The Extension name
   * @returns Effect that yields the options schema + values
   */
  readonly getExtensionOptions: (name: string) => Effect.Effect<ExtensionOptionsResponse, Error>;

  /**
   * Persists an Extension's option map at the chosen scope (EX13).
   *
   * @param name - The Extension name
   * @param request - The scope + option map
   * @returns Effect that yields the updated options view
   */
  readonly setExtensionOptions: (
    name: string,
    request: SetExtensionOptionsRequest,
  ) => Effect.Effect<ExtensionOptionsResponse, Error>;

  /**
   * Reads a scope's enabled Extension set + the effective union (EX17).
   *
   * @param scope - The scope to read
   * @param options - The `workspaceId`/`repoId` selector when needed
   * @returns Effect that yields the scope set + effective union
   */
  readonly getExtensionDefaults: (
    scope: ExtensionOptionsScope,
    options?: { workspaceId?: string; repoId?: number },
  ) => Effect.Effect<ExtensionDefaultsResponse, Error>;

  /**
   * Edits a scope's enabled Extension set (add/remove with option overrides, EX17).
   *
   * @param request - The scope + add/remove edit
   * @returns Effect that yields the updated scope set + effective union
   */
  readonly setExtensionDefaults: (
    request: SetExtensionDefaultsRequest,
  ) => Effect.Effect<ExtensionDefaultsResponse, Error>;

  /**
   * Browses the offered Marketplace catalog (D10).
   *
   * @param options - Optional registry root + search term
   * @returns Effect that yields the browse response
   */
  readonly browseMarketplace: (options?: {
    registry?: string;
    q?: string;
  }) => Effect.Effect<MarketplaceBrowseResponse, Error>;

  /**
   * Triggers an admin-gated hot config reload; the `marketplace` subsystem
   * re-scans the offered catalog (EX15/EX17).
   *
   * @param request - Optional subsystem selection
   * @returns Effect that yields the per-subsystem reload effects
   */
  readonly reloadConfig: (
    request?: ConfigReloadRequest,
  ) => Effect.Effect<ConfigReloadResponse, Error>;

  /**
   * Gets the underlying REST client (for advanced use cases).
   *
   * @returns Effect that yields the raw REST client
   */
  readonly getClient: () => Effect.Effect<RestApiClient, Error>;
}

/**
 * ApiClient service context tag for dependency injection.
 */
// eslint-disable-next-line @typescript-eslint/no-unsafe-declaration-merging
export class ApiClient extends Context.Tag('ApiClient')<ApiClient, ApiClient>() {}

/**
 * Creates an ApiClient implementation from a REST client instance.
 *
 * @param client - The REST client to wrap
 * @returns ApiClient service implementation
 */
export function createApiClientService(client: RestApiClient) {
  const service = {
    createTask: (data: CreateTaskRequest) =>
      Effect.tryPromise({
        try: () => client.createTask(data),
        catch: error => error as Error,
      }),

    listSessions: (params?: {
      status?: string;
      tenantId?: string;
      projectId?: string;
      page?: number;
      perPage?: number;
    }) =>
      Effect.tryPromise({
        try: () => client.listSessions(params),
        catch: error => error as Error,
      }),

    getSession: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.getSession(sessionId),
        catch: error => error as Error,
      }),

    stopSession: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.stopSession(sessionId),
        catch: error => error as Error,
      }),

    promptSession: (sessionId: string, text: string) =>
      Effect.tryPromise({
        try: () => client.promptSession(sessionId, text),
        catch: error => error as Error,
      }),

    cancelSession: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.cancelSession(sessionId),
        catch: error => error as Error,
      }),

    getSessionLogs: (sessionId: string, tail?: number) =>
      Effect.tryPromise({
        try: () => client.getSessionLogs(sessionId, tail),
        catch: error => error as Error,
      }),

    listRepositories: (params?: { tenantId?: string; projectId?: string }) =>
      Effect.tryPromise({
        try: () => client.listRepositories(params),
        catch: error => error as Error,
      }),

    listRepositoryBranches: (
      repositoryId: string,
      params?: { tenantId?: string; projectId?: string },
    ) =>
      Effect.tryPromise({
        try: () => client.listRepositoryBranches(repositoryId, params),
        catch: error => error as Error,
      }),

    getRepository: (repoId: string) =>
      Effect.tryPromise({
        try: () => client.getRepository(repoId),
        catch: error => error as Error,
      }),

    listAgents: () =>
      Effect.tryPromise({
        try: () => client.listAgents(),
        catch: error => error as Error,
      }),

    listRuntimes: () =>
      Effect.tryPromise({
        try: () => client.listRuntimes(),
        catch: error => error as Error,
      }),

    createDraft: (data: DraftCreate) =>
      Effect.tryPromise({
        try: () => client.createDraft(data),
        catch: error => error as Error,
      }),

    updateDraft: (id: string, data: DraftUpdate) =>
      Effect.tryPromise({
        try: () => client.updateDraft(id, data),
        catch: error => error as Error,
      }),

    deleteDraft: (id: string) =>
      Effect.tryPromise({
        try: () => client.deleteDraft(id),
        catch: error => error as Error,
      }),

    listDrafts: (params?: { tenantId?: string; projectId?: string }) =>
      Effect.tryPromise({
        try: () => client.listDrafts(params),
        catch: error => error as Error,
      }),

    getExecutorSummary: () =>
      Effect.tryPromise({
        try: () => client.getExecutorSummary(),
        catch: error => error as Error,
      }),

    getFleetAvailability: (params?: FleetAvailabilityQuery) =>
      Effect.tryPromise({
        try: () => client.getFleetAvailability(params),
        catch: error => error as Error,
      }),

    getTaskMilestones: (taskId: string) =>
      Effect.tryPromise({
        try: () => client.getTaskMilestones(taskId),
        catch: error => error as Error,
      }),

    listFeedback: (
      taskId: string,
      params?: { status?: string; type?: string; limit?: number; offset?: number },
    ) =>
      Effect.tryPromise({
        try: () => client.listFeedback(taskId, params),
        catch: error => error as Error,
      }),

    respondToFeedback: (taskId: string, feedbackId: string, request: RespondToFeedbackRequest) =>
      Effect.tryPromise({
        try: () => client.respondToFeedback(taskId, feedbackId, request),
        catch: error => error as Error,
      }),

    getSemanticSearchStatus: (workspacePath: string) =>
      Effect.tryPromise({
        try: () => client.getSemanticSearchStatus(workspacePath),
        catch: error => error as Error,
      }),

    semanticSearch: (request: SemanticSearchRequest) =>
      Effect.tryPromise({
        try: () => client.semanticSearch(request),
        catch: error => error as Error,
      }),

    getTaskDiff: (taskId: string) =>
      Effect.tryPromise({
        try: () => client.getTaskDiff(taskId),
        catch: error => error as Error,
      }),

    diffSession: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.diffSession(sessionId),
        catch: error => error as Error,
      }),

    branchSession: (sessionId: string, request: SessionBranchRequest) =>
      Effect.tryPromise({
        try: () => client.branchSession(sessionId, request),
        catch: error => error as Error,
      }),

    listSudoApprovals: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.listSudoApprovals(sessionId),
        catch: error => error as Error,
      }),

    resolveSudoApproval: (
      sessionId: string,
      requestId: number,
      request: ResolveSudoApprovalRequest,
    ) =>
      Effect.tryPromise({
        try: () => client.resolveSudoApproval(sessionId, requestId, request),
        catch: error => error as Error,
      }),

    listDomainApprovals: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.listDomainApprovals(sessionId),
        catch: error => error as Error,
      }),

    resolveDomainApproval: (
      sessionId: string,
      requestId: number,
      request: ResolveDomainApprovalRequest,
    ) =>
      Effect.tryPromise({
        try: () => client.resolveDomainApproval(sessionId, requestId, request),
        catch: error => error as Error,
      }),

    listExtensions: () =>
      Effect.tryPromise({
        try: () => client.listExtensions(),
        catch: error => error as Error,
      }),

    getExtra: (name: string) =>
      Effect.tryPromise({
        try: () => client.getExtra(name),
        catch: error => error as Error,
      }),

    addExtra: (request: AddExtensionRequest) =>
      Effect.tryPromise({
        try: () => client.addExtra(request),
        catch: error => error as Error,
      }),

    removeExtra: (name: string, options?: { scope?: string; purge?: boolean }) =>
      Effect.tryPromise({
        try: () => client.removeExtra(name, options),
        catch: error => error as Error,
      }),

    getExtensionOptions: (name: string) =>
      Effect.tryPromise({
        try: () => client.getExtensionOptions(name),
        catch: error => error as Error,
      }),

    setExtensionOptions: (name: string, request: SetExtensionOptionsRequest) =>
      Effect.tryPromise({
        try: () => client.setExtensionOptions(name, request),
        catch: error => error as Error,
      }),

    getExtensionDefaults: (
      scope: ExtensionOptionsScope,
      options?: { workspaceId?: string; repoId?: number },
    ) =>
      Effect.tryPromise({
        try: () => client.getExtensionDefaults(scope, options),
        catch: error => error as Error,
      }),

    setExtensionDefaults: (request: SetExtensionDefaultsRequest) =>
      Effect.tryPromise({
        try: () => client.setExtensionDefaults(request),
        catch: error => error as Error,
      }),

    browseMarketplace: (options?: { registry?: string; q?: string }) =>
      Effect.tryPromise({
        try: () => client.browseMarketplace(options),
        catch: error => error as Error,
      }),

    reloadConfig: (request?: ConfigReloadRequest) =>
      Effect.tryPromise({
        try: () => client.reloadConfig(request),
        catch: error => error as Error,
      }),

    getClient: () => Effect.succeed(client),
  };

  return service;
}

export function createApiClientLayer(client: RestApiClient): Layer.Layer<ApiClient> {
  return Layer.succeed(ApiClient, createApiClientService(client) as any);
}

/**
 * Creates a test ApiClient Layer with a mock client.
 * Useful for testing without making real HTTP requests.
 *
 * @param mockClient - Mock REST client implementation
 * @returns Layer providing the mock ApiClient service
 */
export function TestApiClient(mockClient: Partial<RestApiClient>): Layer.Layer<ApiClient> {
  // Create a proxy that throws for unimplemented methods
  const fullClient = new Proxy(mockClient as RestApiClient, {
    get(target, prop) {
      if (prop in target) {
        return target[prop as keyof RestApiClient];
      }
      return () => {
        throw new Error(`Mock REST client method ${String(prop)} not implemented`);
      };
    },
  });

  return Layer.succeed(ApiClient, createApiClientService(fullClient) as any);
}
