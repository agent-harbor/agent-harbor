/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Context, Effect, Layer } from 'effect';
import {
  apiClient as defaultApiClient,
  type CreateTaskRequest,
  type CreateTaskResponse,
  type Session,
  type SessionsListResponse,
  type DraftCreate,
  type DraftTask,
  type DraftUpdate,
  type LogsResponse,
  type RepositoriesListResponse,
  type RepositoryItem,
  type AgentType,
  type RuntimeType,
} from '~/lib/api';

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
   * Lists available repositories.
   *
   * @returns Effect that yields repositories list
   */
  readonly listRepositories: () => Effect.Effect<RepositoriesListResponse, Error>;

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
   * @returns Effect that yields object with items array of drafts
   */
  readonly listDrafts: () => Effect.Effect<{ items: DraftTask[] }, Error>;

  /**
   * Gets the underlying REST client (for advanced use cases).
   *
   * @returns Effect that yields the raw REST client
   */
  readonly getClient: () => Effect.Effect<typeof defaultApiClient, Error>;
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
export function createApiClientService(client: typeof defaultApiClient) {
  const service = {
    createTask: (data: CreateTaskRequest) =>
      Effect.tryPromise({
        try: () => client.createTask(data),
        catch: (error) => error as Error,
      }),

    listSessions: (params?: {
      status?: string;
      projectId?: string;
      page?: number;
      perPage?: number;
    }) =>
      Effect.tryPromise({
        try: () => client.listSessions(params),
        catch: (error) => error as Error,
      }),

    getSession: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.getSession(sessionId),
        catch: (error) => error as Error,
      }),

    stopSession: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.stopSession(sessionId),
        catch: (error) => error as Error,
      }),

    cancelSession: (sessionId: string) =>
      Effect.tryPromise({
        try: () => client.cancelSession(sessionId),
        catch: (error) => error as Error,
      }),

    getSessionLogs: (sessionId: string, tail?: number) =>
      Effect.tryPromise({
        try: () => client.getSessionLogs(sessionId, tail),
        catch: (error) => error as Error,
      }),

    listRepositories: () =>
      Effect.tryPromise({
        try: () => client.listRepositories(),
        catch: (error) => error as Error,
      }),

    getRepository: (repoId: string) =>
      Effect.tryPromise({
        try: () => client.getRepository(repoId),
        catch: (error) => error as Error,
      }),

    listAgents: () =>
      Effect.tryPromise({
        try: () => client.listAgents(),
        catch: (error) => error as Error,
      }),

    listRuntimes: () =>
      Effect.tryPromise({
        try: () => client.listRuntimes(),
        catch: (error) => error as Error,
      }),

    createDraft: (data: DraftCreate) =>
      Effect.tryPromise({
        try: () => client.createDraft(data),
        catch: (error) => error as Error,
      }),

    updateDraft: (id: string, data: DraftUpdate) =>
      Effect.tryPromise({
        try: () => client.updateDraft(id, data),
        catch: (error) => error as Error,
      }),

    deleteDraft: (id: string) =>
      Effect.tryPromise({
        try: () => client.deleteDraft(id),
        catch: (error) => error as Error,
      }),

    listDrafts: () =>
      Effect.tryPromise({
        try: () => client.listDrafts(),
        catch: (error) => error as Error,
      }),

    getClient: () => Effect.succeed(client),
  };

  return service;
}

/**
 * Live ApiClient Layer for production use.
 * Uses the default apiClient from ~/lib/api with production configuration.
 */
export const LiveApiClient: Layer.Layer<ApiClient> = Layer.succeed(
  ApiClient,
  createApiClientService(defaultApiClient) as any,
);

/**
 * Creates a test ApiClient Layer with a mock client.
 * Useful for testing without making real HTTP requests.
 *
 * @param mockClient - Mock REST client implementation
 * @returns Layer providing the mock ApiClient service
 */
export function TestApiClient(mockClient: Partial<typeof defaultApiClient>): Layer.Layer<ApiClient> {
  // Create a proxy that throws for unimplemented methods
  const fullClient = new Proxy(mockClient as typeof defaultApiClient, {
    get(target, prop) {
      if (prop in target) {
        return target[prop as keyof typeof defaultApiClient];
      }
      return () => {
        throw new Error(`Mock REST client method ${String(prop)} not implemented`);
      };
    },
  });

  return Layer.succeed(ApiClient, createApiClientService(fullClient) as any);
}
