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

import { ApiClientError, assertDeliveryAccepted } from './errors.js';
import type {
  OriginFrontEnd,
  ApproveBudgetRequest,
  ApproveBudgetResponse,
  InboxResponse,
  ResolvePathRequest,
  ResolvePathResponse,
  SessionPriority,
  SessionSubprocessesResponse,
  AdminCustomer,
  AdminCustomerDetail,
  AdminExecutorFleetItem,
  AgentType,
  AcceptInvitationResponse,
  InvitationDetailsResponse,
  AppendContextFileRequest,
  AgentHarborFsAhrDocument,
  AgentHarborFsAhrExportQuery,
  AgentHarborFsBranchDiffResponse,
  AgentHarborFsBranchFileDocument,
  AgentHarborFsBranchInfo,
  AgentHarborFsBlobDocument,
  AgentHarborFsManifestQuery,
  AgentHarborFsManifestResponse,
  AgentHarborFsBranchStatusResponse,
  AgentHarborFsPrefetchRequest,
  AgentHarborFsPrefetchResponse,
  BranchFsMoveRequest,
  BranchFsMutationResponse,
  AuthMessageResponse,
  BrowserSignInResponse,
  BillingPeriodSummary,
  BranchMaintenanceStatusResponse,
  ChangeRoleRequest,
  ConversationExportDocument,
  ConversationExportDownloadFormat,
  CheckoutSessionResponse,
  ConversationExportResponse,
  CreateSnapshotRequest,
  CreateAgentHarborFsBranchRequest,
  CreateAgentHarborFsImportRequest,
  CreateAgentHarborFsImportResponse,
  CreateAgentHarborFsShareRequest,
  CreateAgentHarborFsShareResponse,
  CreateOrgRequest,
  CreateTaskRequest,
  CreateWorkspaceRequest,
  CatalogWorkspace,
  WorkspaceOrgChartResponse,
  WorkspaceIndexSummary,
  WorkspaceIssueList,
  WorkspaceIssueDetail,
  WorkspaceAreqList,
  WorkspaceAreqDetail,
  WorkspaceTemplateCatalogResponse,
  ConnectorCatalogResponse,
  ExtensionCredentialStatusResponse,
  ConnectorProposal,
  ConnectorProposalDecideRequest,
  ConnectorProposalListQuery,
  ConnectorProposalListResponse,
  ApplyWorkspaceTemplateRequest,
  ApplyWorkspaceTemplateResponse,
  EnrollWorkspaceRequest,
  ExecutionProfilePreview,
  ExecutionProfilePreviewRequest,
  ExecutionProfileRevision,
  ExecutionContractRecord,
  PutBindingBudgetRequest,
  BindingLedger,
  ConversationDispatch,
  ConversationDispatchList,
  ConversationDispatchState,
  PublishExecutionProfileRequest,
  DeleteOrgConfirmation,
  DeleteSnapshotResponse,
  DeleteAgentHarborFsBranchResponse,
  DeleteAgentHarborFsShareResponse,
  CreateTaskResponse,
  DraftCreate,
  DraftTask,
  DraftUpdate,
  ExecutorSummaryResponse,
  FleetExecutorsResponse,
  FleetServersResponse,
  SessionSearchParams,
  SessionSearchResponse,
  ExecutorUsageData,
  ExtensionInfo,
  ExtensionsListResponse,
  AddExtensionRequest,
  ExtensionsMutationResponse,
  ExtensionInstallPlanRequest,
  ExtensionInstallPlanResponse,
  ExtensionInstallRequest,
  ExtensionInstallResponse,
  ExtensionGrantsResponse,
  ExtensionApprovalsRequest,
  ExtensionRevokeRequest,
  ExtensionOptionsResponse,
  SetExtensionOptionsRequest,
  ExtensionOptionsScope,
  ExtensionDefaultsResponse,
  SetExtensionDefaultsRequest,
  ConfigReloadRequest,
  ConfigReloadResponse,
  ExtensionSku,
  EntitlementCheck,
  MarketplaceBrowseResponse,
  EditorWindowFocusResponse,
  EditorWindowInfo,
  EditorWindowListResponse,
  RegisterEditorWindowRequest,
  EditorStashDocument,
  EditorStashResponse,
  FeatureCatalogResponse,
  CreateFeedbackRequest,
  CreateFeedbackResponse,
  FeedbackContentListResponse,
  FeedbackContentPutResponse,
  FeedbackListResponse,
  FeedbackTagsChange,
  FeedbackTagsResponse,
  FeedbackResponse,
  FeedbackResponseItem,
  FleetAvailabilityQuery,
  FleetAvailabilityResponse,
  Invitation,
  Invoice,
  InviteMembersRequest,
  ListContextFilesResponse,
  ListSnapshotsQuery,
  ListAgentHarborFsBranchesQuery,
  ListAgentHarborFsBranchesResponse,
  ListSessionFilesQuery,
  ListSessionFilesResponse,
  ListSnapshotsResponse,
  LogsResponse,
  MachineClass,
  ManagedExecutor,
  MintByoExecutorTokenRequest,
  MintByoExecutorTokenResponse,
  ManagerVoiceDescriptorsResponse,
  MilestoneProgressResponse,
  AddTeamMemberRequest,
  ChangeTeamRoleRequest,
  CreateTeamRequest,
  MeResponse,
  MoveWorkspaceRequest,
  OrgWorkspace,
  SessionConfiguration,
  TeamExecutor,
  OrgConfigFragment,
  OrgDeletionJob,
  OrgMember,
  OrgResponse,
  OrgSettings,
  PutOrgConfigFragmentRequest,
  RenameTeamRequest,
  Team,
  TeamMemberRecord,
  PaymentMethod,
  PlanInfo,
  PortalSessionResponse,
  SetupIntentResponse,
  ProvisionExecutorRequest,
  RefreshTokenRequest,
  RepositoriesListResponse,
  RepositoryItem,
  BranchInfo,
  RepositoryBranchesResponse,
  RepositoryAutocompleteQuery,
  RepositoryAutocompleteResponse,
  ComposerAutocompleteQuery,
  ComposerAutocompleteResponse,
  PromptHistoryQuery,
  PromptHistoryResponse,
  ResetPasswordConfirmRequest,
  ResetPasswordRequest,
  RecordingAppendRequest,
  RecordingAppendResponse,
  RecordingFinalizeRequest,
  RecordingFinalizeResponse,
  ResearchThreadsResponse,
  ResolveSudoApprovalRequest,
  ResolveSudoApprovalResponse,
  DomainApprovalListResponse,
  ResolveDomainApprovalRequest,
  ResolveDomainApprovalResponse,
  LoginRequest,
  LoginRequestListResponse,
  TransitionLoginRequest,
  TransitionLoginResponse,
  CreateLoginRequest,
  ApprovalRequest,
  ApprovalRequestListResponse,
  CapabilityPolicy,
  CapabilityPolicyUpdate,
  CapabilitySummary,
  PendingSettlements,
  PolicyPreview,
  PresetDescription,
  ApprovalDecisionRequest,
  PersonPasskeyAssertion,
  PersonPasskeyAssertionOptionsRequest,
  PersonPasskeyConfirmation,
  PersonPasskeyOptions,
  PersonPasskeyRegistered,
  RegisterPersonPasskey,
  ComputeOrder,
  CreateComputeOrder,
  CreateLoginResponse,
  LoginSurfaceViewerQuery,
  LoginSurfaceResponse,
  LoginEnrollmentStatusResponse,
  LoginCapabilitiesResponse,
  LoginProvidersResponse,
  CreateAccountRequest,
  CreateAccountResponse,
  SubmitSuggestionRequest,
  SubmitSuggestionResponse,
  ListSuggestionsResponse,
  ApproveSuggestionRequest,
  DismissSuggestionRequest,
  ResolveSuggestionResponse,
  AgentQuestionAnswer,
  RespondToFeedbackRequest,
  RespondToFeedbackResponse,
  RevenueMetrics,
  RuntimeType,
  SeatUsageData,
  SemanticSearchRequest,
  SemanticSearchResponse,
  SemanticSearchStatusResponse,
  SudoApprovalListResponse,
  SendInvitationRequest,
  Session,
  SandboxRetargetRequest,
  SandboxRetargetResponse,
  CreateSessionFsSnapshotRequest,
  CreateSessionMomentRequest,
  SessionBranchRequest,
  SessionBranchFromMomentRequest,
  SessionBranchFromMomentResponse,
  SessionBranchResponse,
  SessionBranchesResponse,
  SessionDiffResponse,
  SessionEventHandler,
  SessionFileDiffQuery,
  SessionFileDiffResponse,
  SessionFileDocument,
  SessionFileMetadata,
  SessionFileQuery,
  ListSessionFsSnapshotsQuery,
  ListSessionFsSnapshotsResponse,
  ReclaimSessionFsSnapshotsRequest,
  ReclaimSessionFsSnapshotsResponse,
  AnalyticsQuery,
  AnalyticsRollup,
  PreventedHaltLeafTable,
  PlatformAnalyticsPayload,
  PromptFeedPayload,
  SessionPromptResponse,
  DeleteSessionRequest,
  SessionRecordingQuery,
  SessionRecordingResponse,
  SessionSeekRequest,
  SessionSeekResponse,
  SessionSummarizeRequest,
  SessionSummarizeResponse,
  SessionTimelineResponse,
  MintShareRequest,
  MintShareResponse,
  ShareListResponse,
  SessionParticipantsResponse,
  DowngradeParticipantRequest,
  RosterEntry,
  SessionFsSnapshot,
  SessionMoment,
  SessionsListResponse,
  SignInRequest,
  SignInResponse,
  SignUpRequest,
  SnapshotDiffResponse,
  SnapshotMetadata,
  StartingPointImageGcStatusResponse,
  SubscriptionInfo,
  TaskDiffResponse,
  TaskExecutorRequest,
  TaskListResponse,
  TaskResponse,
  TaskSessionsResponse,
  UpdateOrgRequest,
  UsageExportParams,
  MemoryFile,
  MemoryFileContent,
  MemorySearchResult,
  SearchResponse,
  Workspace,
  WorkspaceConfiguration,
  ManagerNotification,
  NotificationListResponse,
  NotificationChannel,
  CreateChannelRequest,
  UpdateChannelRequest,
  Credential,
  CreateCredentialRequest,
  CredentialHealthView,
  CredentialFactorView,
  CredentialBrowserSessionView,
  CredentialVerifyOutcome,
  CredentialRefreshOutcome,
  CredentialResetOutcome,
  AddCredentialFactorRequest,
  SetCredentialBrowserSessionRequest,
  DesktopSession,
  RemoteViewStatusResponse,
  AccessibilityNode,
  VoiceSession,
  VoiceCallChunkJsonRequest,
  VoiceCallChunkResponse,
  VoiceCallFinalizeResponse,
  VoiceCallReconnectResponse,
  VoiceCallStartRequest,
  VoiceCallStartResponse,
  VoiceTtsBackendsResponse,
  VoiceTtsPreviewRequest,
  VoiceTtsPreviewResponse,
  VoiceTranscript,
  ConfigEntry,
  ConfigUpdateRequest,
  MilestoneTracker,
  BrowserProfile,
  BrowserProfileListResponse,
  FsBranch,
  SnapshotBrowserData,
  ArenaStartRequest,
  ArenaBattle,
  ArenaVoteRequest,
  ArenaVoteResponse,
  ArenaCategory,
  LeaderboardFilters,
  LeaderboardResponse,
  UserPreferences,
  AccountLimitHistory,
  AccountLimitHistoryQuery,
  AccountLimits,
  PlanWorthList,
  AccountLimitsEvent,
  AccountLimitsList,
  AccountLimitsQuery,
  AccountLimitsRefreshAccepted,
  AccountLimitsRefreshRefused,
  AccountLimitsRefreshRequest,
  AccountLimitsRefreshResult,
  HomeCapacitySnapshot,
  TaskResourceMetrics,
  AccountPickerItems,
  AccountSwitchRequest,
  AccountSwitchResponse,
  SessionUsageSummary,
  SessionWatchCardFrame,
  SessionWatchDetailFrame,
  SessionWatchHandlers,
  SessionWatchLevel,
  SessionLifecycleCaughtUp,
  SessionLifecycleEvent,
  SessionLifecycleFailure,
  SessionLifecycleHandlers,
  SessionLifecycleResync,
  SessionLifecycleSubscription,
  ContextBreakdown,
  ContextBreakdownQuery,
  AccountPickerQuery,
} from './types.js';
import {
  SESSION_LIFECYCLE_CAUGHT_UP_EVENT,
  SESSION_LIFECYCLE_EVENT,
  SESSION_LIFECYCLE_RESYNC_EVENT,
  SESSION_WATCH_CHANGE_EVENT,
  SESSION_WATCH_SNAPSHOT_EVENT,
} from './types.js';
import { llmTrafficFilterQuery } from './llm-traffic.js';
import {
  readVoiceCallVerdict,
  readVoiceInboxModeRefusal,
  readVoiceInboxModeStarted,
  readVoiceRingLost,
  readVoiceRingWon,
  readVoiceRings,
  readVoiceSurfaces,
  voiceRingResponseRequest,
  type VoiceCallVerdict,
  type VoiceCallVerdictAction,
  type VoiceInboxModeStart,
  type VoiceKnownSurface,
  type VoiceRing,
  type VoiceRingRespondResult,
  type VoiceRingResponse,
  type VoiceSurface,
  type VoiceSurfaceDeclaration,
} from './voice-rings.js';
import {
  readVoiceEndpointAnswer,
  readVoiceEndpointPairings,
  readVoiceEndpoints,
  readWrongCode,
  type VoiceEndpoint,
  type VoiceEndpointConfirm,
  type VoiceEndpointPairing,
} from './voice-endpoints.js';
import {
  readVoiceCallRecords,
  type VoiceCallRecord,
  type VoiceUrgentMark,
} from './voice-call-records.js';
import type {
  LlmTrafficAvailability,
  LlmTrafficExchangeDetail,
  LlmTrafficExportFormat,
  LlmTrafficFilter,
  LlmTrafficList,
  TerminalAtMoment,
} from './llm-traffic.js';

/**
 * Name of the JS-readable CSRF mirror cookie set alongside the `__Host-`
 * session cookie by the browser cookie-session flow. The SPA reads it and
 * echoes the value back in the {@link CSRF_HEADER} on every mutating request.
 * Kept in sync with `CSRF_COOKIE_NAME` in
 * platform/crates/ah-auth/src/csrf.rs.
 */
export const CSRF_COOKIE_NAME = '__Host-ah_csrf';

/**
 * Request header the SPA echoes the CSRF token in (synchronizer-token pattern).
 * Kept in sync with `CSRF_HEADER` in platform/crates/ah-auth/src/csrf.rs.
 */
export const CSRF_HEADER = 'X-CSRF-Token';

/**
 * Reserved, non-secret browser routing hint used when a native transport
 * cannot attach {@link SELECTED_TEAM_HEADER}. The server treats this exactly
 * like the header: it parses it strictly and re-authorizes the selected team
 * against live organization and team memberships for every request.
 */
export const SELECTED_TEAM_QUERY_PARAM = '__ah_selected_team';

/** Browser-selected team header used by ordinary fetch requests. */
export const SELECTED_TEAM_HEADER = 'X-AH-Team';

/**
 * Reads the value of a cookie from a cookie string (defaults to
 * `document.cookie` in a browser). Returns `undefined` when the cookie is
 * absent or no cookie jar is available (e.g. SSR / Node).
 *
 * Exported so the browser cookie-session flow can locate the readable CSRF
 * mirror cookie without pulling in a cookie-parsing dependency.
 */
export function readCookie(name: string, cookieString?: string): string | undefined {
  const jar =
    cookieString ??
    (typeof document !== 'undefined' && typeof document.cookie === 'string'
      ? document.cookie
      : undefined);
  if (!jar) {
    return undefined;
  }
  for (const part of jar.split(';')) {
    const eq = part.indexOf('=');
    if (eq === -1) {
      continue;
    }
    const key = part.slice(0, eq).trim();
    if (key === name) {
      return decodeURIComponent(part.slice(eq + 1).trim());
    }
  }
  return undefined;
}

const AHR_CONTENT_TYPE = 'application/vnd.ah.ahr';
const AHR_FRAMES_CONTENT_TYPE = 'application/vnd.ah.ahr-frames';
const HEADER_LAST_EVENT_SEQ = 'X-AH-Last-Event-Seq';
const HEADER_FRAME_COUNT = 'X-AH-Frame-Count';
const HEADER_AH_SESSION_ID = 'X-Ah-Session-Id';
const HEADER_AH_EXPORT_FORMAT = 'X-Ah-Export-Format';

type WireRecord = Record<string, unknown>;

function isRecord(value: unknown): value is WireRecord {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function normalizeAgent(value: unknown): Session['agent'] {
  const rawAgent = isRecord(value) ? value : undefined;
  const nestedAgent = rawAgent && isRecord(rawAgent['agent']) ? rawAgent['agent'] : undefined;

  if (nestedAgent && typeof nestedAgent['software'] === 'string') {
    return {
      type: nestedAgent['software'],
      version: typeof nestedAgent['version'] === 'string' ? nestedAgent['version'] : 'latest',
      ...(isRecord(rawAgent?.['settings'])
        ? { settings: rawAgent['settings'] as Record<string, unknown> }
        : {}),
    };
  }

  if (rawAgent && typeof rawAgent['type'] === 'string') {
    return {
      ...(rawAgent as Partial<Session['agent']>),
      type: rawAgent['type'],
      version: typeof rawAgent['version'] === 'string' ? rawAgent['version'] : 'latest',
    };
  }

  return { type: 'unknown', version: 'latest' };
}

function normalizeRuntime(value: unknown): Session['runtime'] {
  if (isRecord(value) && typeof value['type'] === 'string') {
    return value as unknown as Session['runtime'];
  }

  return { type: 'local' };
}

function normalizeLinks(value: unknown): Session['links'] {
  if (!isRecord(value)) {
    return { self: '', events: '', logs: '' };
  }

  return {
    self: typeof value['self'] === 'string' ? value['self'] : '',
    events: typeof value['events'] === 'string' ? value['events'] : '',
    logs: typeof value['logs'] === 'string' ? value['logs'] : '',
  };
}

function normalizeLabels(value: unknown): Record<string, string> | undefined {
  if (!isRecord(value)) {
    return undefined;
  }

  const labels: Record<string, string> = {};
  for (const [key, entryValue] of Object.entries(value)) {
    if (typeof entryValue === 'string') {
      labels[key] = entryValue;
    }
  }

  return Object.keys(labels).length > 0 ? labels : undefined;
}

function stringArray(value: unknown): string[] | undefined {
  return Array.isArray(value) && value.every(item => typeof item === 'string') ? value : undefined;
}

function normalizeSession(value: unknown): Session {
  if (!isRecord(value)) {
    return {
      id: '',
      status: 'queued',
      createdAt: new Date(0).toISOString(),
      updatedAt: new Date(0).toISOString(),
      prompt: '',
      vcs: {},
      runtime: { type: 'local' },
      agent: { type: 'unknown', version: 'latest' },
      links: { self: '', events: '', logs: '' },
    };
  }

  const raw = value;
  const rawTask = isRecord(raw['task']) ? raw['task'] : undefined;
  const rawLabels = normalizeLabels(raw['labels']) ?? normalizeLabels(rawTask?.['labels']);

  const createdAt =
    typeof raw['createdAt'] === 'string'
      ? raw['createdAt']
      : typeof raw['created_at'] === 'string'
        ? raw['created_at']
        : typeof raw['started_at'] === 'string'
          ? raw['started_at']
          : new Date(0).toISOString();
  const updatedAt =
    typeof raw['updatedAt'] === 'string'
      ? raw['updatedAt']
      : typeof raw['updated_at'] === 'string'
        ? raw['updated_at']
        : typeof raw['ended_at'] === 'string'
          ? raw['ended_at']
          : createdAt;
  const tenantId =
    typeof raw['tenantId'] === 'string'
      ? raw['tenantId']
      : typeof raw['tenant_id'] === 'string'
        ? raw['tenant_id']
        : undefined;
  const projectId =
    typeof raw['projectId'] === 'string'
      ? raw['projectId']
      : typeof raw['project_id'] === 'string'
        ? raw['project_id']
        : undefined;

  const session: Session = {
    ...(raw as Partial<Session>),
    id: typeof raw['id'] === 'string' ? raw['id'] : '',
    status: (raw['status'] ?? 'queued') as Session['status'],
    createdAt,
    updatedAt,
    prompt:
      typeof raw['prompt'] === 'string'
        ? raw['prompt']
        : typeof rawTask?.['prompt'] === 'string'
          ? rawTask['prompt']
          : '',
    vcs: isRecord(raw['vcs']) ? (raw['vcs'] as Session['vcs']) : {},
    runtime: normalizeRuntime(raw['runtime']),
    agent: normalizeAgent(raw['agent']),
    links: normalizeLinks(raw['links']),
  };

  if (tenantId !== undefined) session.tenantId = tenantId;
  if (projectId !== undefined) session.projectId = projectId;
  if (raw['workspace'] !== undefined) {
    session.workspace = raw['workspace'] as NonNullable<Session['workspace']>;
  }
  if (raw['delivery'] !== undefined) {
    session.delivery = raw['delivery'] as NonNullable<Session['delivery']>;
  }
  if (rawLabels !== undefined) session.labels = rawLabels;

  const parentSessionIds =
    stringArray(raw['parentSessionIds']) ?? stringArray(raw['parent_session_ids']);
  if (parentSessionIds !== undefined) session.parentSessionIds = parentSessionIds;

  const continuesFrom =
    typeof raw['continuesFrom'] === 'string'
      ? raw['continuesFrom']
      : typeof raw['continues_from'] === 'string'
        ? raw['continues_from']
        : undefined;
  if (continuesFrom !== undefined) session.continuesFrom = continuesFrom;

  const forkedFrom = raw['forkedFrom'] ?? raw['forked_from'];
  if (forkedFrom !== undefined) {
    session.forkedFrom = forkedFrom as NonNullable<Session['forkedFrom']>;
  }

  const agentharborfsBranchId =
    typeof raw['agentharborfsBranchId'] === 'string'
      ? raw['agentharborfsBranchId']
      : typeof raw['agentharborfs_branch_id'] === 'string'
        ? raw['agentharborfs_branch_id']
        : undefined;
  if (agentharborfsBranchId !== undefined) session.agentharborfsBranchId = agentharborfsBranchId;

  const baseSnapshot = raw['baseSnapshot'] ?? raw['base_snapshot'];
  if (baseSnapshot !== undefined) {
    session.baseSnapshot = baseSnapshot as NonNullable<Session['baseSnapshot']>;
  }

  const startingPointSelection = raw['startingPointSelection'] ?? raw['starting_point_selection'];
  if (startingPointSelection !== undefined) {
    session.startingPointSelection = startingPointSelection as NonNullable<
      Session['startingPointSelection']
    >;
  }

  const startingPointFallbackReason =
    typeof raw['startingPointFallbackReason'] === 'string'
      ? raw['startingPointFallbackReason']
      : typeof raw['starting_point_fallback_reason'] === 'string'
        ? raw['starting_point_fallback_reason']
        : undefined;
  if (startingPointFallbackReason !== undefined) {
    session.startingPointFallbackReason = startingPointFallbackReason;
  }

  const headSnapshot = raw['headSnapshot'] ?? raw['head_snapshot'];
  if (headSnapshot !== undefined) {
    session.headSnapshot = headSnapshot as NonNullable<Session['headSnapshot']>;
  }

  session.awaiting_input = raw['awaiting_input'] as boolean | undefined;
  session.awaiting_input_source = raw['awaiting_input_source'] as string | undefined;
  session.failure_reason = raw['failure_reason'] as string | undefined;
  session.reported_outcome = raw['reported_outcome'] as string | undefined;
  if (typeof raw['contextReconstruction'] === 'string') {
    session.contextReconstruction = raw['contextReconstruction'];
  }
  if (typeof raw['contextReconstructionWarning'] === 'string') {
    session.contextReconstructionWarning = raw['contextReconstructionWarning'];
  }
  if (raw['recent_events'] !== undefined) {
    session.recent_events = raw['recent_events'] as NonNullable<Session['recent_events']>;
  }

  return session;
}

function normalizeSessionsListResponse(value: unknown): SessionsListResponse {
  const raw = isRecord(value) ? value : {};
  const items = Array.isArray(raw['items']) ? raw['items'].map(normalizeSession) : [];
  const rawPagination = isRecord(raw['pagination']) ? raw['pagination'] : undefined;
  const total =
    typeof raw['total'] === 'number'
      ? raw['total']
      : typeof rawPagination?.['total'] === 'number'
        ? rawPagination['total']
        : items.length;
  const perPage =
    typeof rawPagination?.['perPage'] === 'number'
      ? rawPagination['perPage']
      : typeof rawPagination?.['per_page'] === 'number'
        ? rawPagination['per_page']
        : items.length;
  const totalPages =
    typeof rawPagination?.['totalPages'] === 'number'
      ? rawPagination['totalPages']
      : typeof rawPagination?.['total_pages'] === 'number'
        ? rawPagination['total_pages']
        : perPage > 0
          ? Math.ceil(total / perPage)
          : 0;
  const nextPage =
    typeof raw['nextPage'] === 'string'
      ? raw['nextPage']
      : typeof raw['next_page'] === 'string'
        ? raw['next_page']
        : undefined;

  return {
    ...(raw as Partial<SessionsListResponse>),
    items,
    ...(nextPage !== undefined ? { nextPage } : {}),
    total,
    pagination: {
      page: typeof rawPagination?.['page'] === 'number' ? rawPagination['page'] : 1,
      perPage,
      total,
      totalPages,
    },
  };
}

/**
 * Derives a human-readable repository name from a remote URL.
 *
 * The server's `displayName` is already the repository path (`org/repo`), so
 * this is only the fallback for servers/fixtures that send a bare URL.
 */
function repositoryNameFromUrl(url: string): string {
  const withoutQuery = url.split(/[?#]/)[0] ?? url;
  const trimmed = withoutQuery.replace(/\/+$/, '');
  const basename = trimmed.split('/').pop() ?? trimmed;
  return basename.replace(/\.git$/i, '') || trimmed;
}

/**
 * Normalizes one `GET /api/v1/repos` item.
 *
 * The server sends the contract shape (`displayName`/`remoteUrl`/`defaultBranch`);
 * this fills in the legacy `name`/`branch`/`url` aliases this client has always
 * exposed so both spellings are always populated, whichever the server used.
 */
function normalizeRepositoryItem(value: unknown): RepositoryItem {
  const raw = isRecord(value) ? value : {};
  const readString = (...keys: string[]): string | undefined => {
    for (const key of keys) {
      const candidate = raw[key];
      if (typeof candidate === 'string' && candidate.length > 0) {
        return candidate;
      }
    }
    return undefined;
  };

  const remoteUrl = readString('remoteUrl', 'remote_url', 'url') ?? '';
  const id = readString('id') ?? remoteUrl;
  const displayName =
    readString('displayName', 'display_name', 'name') ?? repositoryNameFromUrl(remoteUrl);
  const defaultBranch = readString('defaultBranch', 'default_branch', 'branch') ?? '';
  const lastCommit = readString('lastCommit', 'last_commit');
  const lastUsedAt = readString('lastUsedAt', 'last_used_at');

  return {
    id,
    name: displayName,
    branch: defaultBranch,
    displayName,
    scmProvider: readString('scmProvider', 'scm_provider') ?? '',
    remoteUrl,
    defaultBranch,
    ...(remoteUrl ? { url: remoteUrl } : {}),
    ...(lastCommit !== undefined ? { lastCommit } : {}),
    ...(lastUsedAt !== undefined ? { lastUsedAt } : {}),
  };
}

/**
 * Normalizes `GET /api/v1/repos`, which returns a BARE `Vec<Repository>` array.
 *
 * An envelope (`{ items, pagination }`) is also accepted so a future paginated
 * server, and the E2E mock fixtures, both work without a client change.
 */
function normalizeRepositoriesListResponse(value: unknown): RepositoriesListResponse {
  const rawItems = Array.isArray(value)
    ? value
    : isRecord(value) && Array.isArray(value['items'])
      ? value['items']
      : [];
  const items = rawItems.map(normalizeRepositoryItem);
  const rawPagination =
    isRecord(value) && isRecord(value['pagination']) ? value['pagination'] : undefined;
  const total =
    typeof rawPagination?.['total'] === 'number' ? rawPagination['total'] : items.length;
  const perPage =
    typeof rawPagination?.['perPage'] === 'number'
      ? rawPagination['perPage']
      : typeof rawPagination?.['per_page'] === 'number'
        ? rawPagination['per_page']
        : items.length;

  return {
    items,
    pagination: {
      page: typeof rawPagination?.['page'] === 'number' ? rawPagination['page'] : 1,
      perPage,
      total,
      totalPages:
        typeof rawPagination?.['totalPages'] === 'number'
          ? rawPagination['totalPages']
          : perPage > 0
            ? Math.ceil(total / perPage)
            : 0,
    },
  };
}

/**
 * Normalizes one branch entry, accepting both the implemented camelCase
 * spelling (`isDefault`/`lastCommit`) and the snake_case spelling used in the
 * `specs/REST-Service/API.md` example (`is_default`/`last_commit`).
 */
function normalizeBranchInfo(value: unknown): BranchInfo | null {
  if (typeof value === 'string') {
    // Tolerate a bare branch-name array, the simplest shape a fixture can send.
    return value.length > 0 ? { name: value, isDefault: false } : null;
  }
  if (!isRecord(value)) {
    return null;
  }
  const name = typeof value['name'] === 'string' ? value['name'] : undefined;
  if (!name) {
    return null;
  }
  const isDefault =
    typeof value['isDefault'] === 'boolean'
      ? value['isDefault']
      : typeof value['is_default'] === 'boolean'
        ? value['is_default']
        : false;
  const lastCommit =
    typeof value['lastCommit'] === 'string'
      ? value['lastCommit']
      : typeof value['last_commit'] === 'string'
        ? value['last_commit']
        : undefined;

  return {
    name,
    isDefault,
    ...(lastCommit !== undefined ? { lastCommit } : {}),
  };
}

/**
 * Normalizes `GET /api/v1/repositories/{id}/branches`.
 *
 * Unparsable entries are dropped rather than surfaced as `undefined` branch
 * names, so a partially-malformed payload degrades to the branches that ARE
 * usable instead of poisoning the selector with blank options.
 */
function normalizeRepositoryBranchesResponse(
  value: unknown,
  requestedRepositoryId: string,
): RepositoryBranchesResponse {
  const raw = isRecord(value) ? value : {};
  const rawBranches = Array.isArray(value)
    ? value
    : Array.isArray(raw['branches'])
      ? raw['branches']
      : [];
  const repositoryId =
    typeof raw['repositoryId'] === 'string'
      ? raw['repositoryId']
      : typeof raw['repository_id'] === 'string'
        ? raw['repository_id']
        : requestedRepositoryId;

  return {
    repositoryId,
    branches: rawBranches
      .map(normalizeBranchInfo)
      .filter((branch): branch is BranchInfo => branch !== null),
  };
}

function defaultContentType(format: ConversationExportDownloadFormat): string {
  switch (format) {
    case 'html':
      return 'text/html; charset=utf-8';
    case 'pdf':
      return 'application/pdf';
    case 'markdown':
      return 'text/markdown; charset=utf-8';
  }
}

function sanitizeFilenameComponent(value: string): string {
  const sanitized = value.replace(/[^a-zA-Z0-9._-]/g, '-');
  return sanitized.length > 0 ? sanitized : 'unknown';
}

function encodeRelativePath(path: string): string {
  return path.split('/').map(encodeURIComponent).join('/');
}

function filenameFromContentDisposition(value: string | undefined): string | undefined {
  if (!value) {
    return undefined;
  }
  const filename = value
    .split(';')
    .map(part => part.trim())
    .find(part => part.toLowerCase().startsWith('filename='))
    ?.slice('filename='.length)
    .replace(/^"|"$/g, '');
  return filename && filename.length > 0 ? filename : undefined;
}

function parseOptionalInteger(value: string | null): number | undefined {
  if (!value) {
    return undefined;
  }
  const parsed = Number.parseInt(value, 10);
  return Number.isFinite(parsed) ? parsed : undefined;
}

function encodeBranchFilePath(path: string): string {
  return path
    .split('/')
    .map(segment => encodeURIComponent(segment))
    .join('/');
}

function agentHarborFsManifestQueryParams(query?: AgentHarborFsManifestQuery): URLSearchParams {
  const params = new URLSearchParams();
  if (query?.prefix) {
    params.set('prefix', query.prefix);
  }
  if (query?.limit !== undefined) {
    params.set('limit', query.limit.toString());
  }
  if (query?.cursor) {
    params.set('cursor', query.cursor);
  }
  if (query?.token) {
    params.set('token', query.token);
  }
  return params;
}

function agentHarborFsAhrExportQueryParams(query?: AgentHarborFsAhrExportQuery): URLSearchParams {
  const params = new URLSearchParams();
  if (query?.includeSnapshot) {
    params.set('includeSnapshot', query.includeSnapshot);
  }
  if (query?.token) {
    params.set('token', query.token);
  }
  return params;
}

function toBranchFsBodyInit(bytes: Blob | ArrayBuffer | Uint8Array | string): BodyInit {
  if (bytes instanceof Uint8Array) {
    const copy = new Uint8Array(bytes.byteLength);
    copy.set(bytes);
    return copy.buffer;
  }
  return bytes;
}

function appendSessionFileQuery(params: URLSearchParams, query?: SessionFileQuery): void {
  if (query?.snapshotId) {
    params.set('snapshotId', query.snapshotId);
  }
}

function appendSessionFileDiffQuery(params: URLSearchParams, query?: SessionFileDiffQuery): void {
  if (query?.snapshotId) {
    params.set('snapshotId', query.snapshotId);
  }
  if (query?.context !== undefined) {
    params.set('context', query.context.toString());
  }
}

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

  /**
   * The front-end this client belongs to (`webui`, an extension's front-end
   * id, ...). `createTask` sends it as the request's `originFrontEnd` when the
   * request names none, so every session the front-end starts records it
   * (specs/Session-Lifecycle.md FES-AREQ10).
   */
  originFrontEnd?: OriginFrontEnd;
}

// =============================================================================
// API Client
// =============================================================================

/** `?org_id=…&project_id=…` for a request scoped like the session list, or ''. */
function scopeQuery(params?: { tenantId?: string; projectId?: string }): string {
  const searchParams = new URLSearchParams();
  if (params?.tenantId) searchParams.set('org_id', params.tenantId);
  if (params?.projectId) searchParams.set('project_id', params.projectId);
  const query = searchParams.toString();
  return query ? `?${query}` : '';
}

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
  /** See {@link ApiClientOptions.originFrontEnd}. */
  private readonly originFrontEnd: OriginFrontEnd | undefined;
  /**
   * Browser-selected team routing hint. It is deliberately mutable because the
   * singleton WebUI client survives route navigation. The server treats the
   * value as untrusted and re-authorizes it against live membership.
   */
  private activeTeam: string | undefined;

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
      this.originFrontEnd = undefined;
    } else {
      this.baseUrl = options.baseUrl.replace(/\/$/, '');
      this.headers = options.headers ?? {};
      // Wrap custom fetch or default fetch to preserve context
      const baseFetch = options.fetch ?? fetch;
      this.fetchFn = (...args: Parameters<typeof fetch>) => baseFetch(...args);
      this.originFrontEnd = options.originFrontEnd;
    }
  }

  /**
   * Gets the base URL for this client.
   */
  getBaseUrl(): string {
    return this.baseUrl;
  }

  /**
   * Select the team sent on subsequent requests.
   *
   * This is client-side routing state only, never authorization. Keeping it on
   * the client instance means every API surface (not just the dashboard list
   * calls) follows the same selection after navigation.
   */
  setActiveTeam(teamId: string | undefined): void {
    this.activeTeam = teamId;
  }

  /** Return the team currently propagated by this client. */
  getActiveTeam(): string | undefined {
    return this.activeTeam;
  }

  private activeTeamHeaders(): Record<string, string> {
    return this.activeTeam ? { [SELECTED_TEAM_HEADER]: this.activeTeam } : {};
  }

  /**
   * Add the selected-team routing hint to a URL without disturbing endpoint
   * parameters (for example SSE cursors or terminal observer mode). Native
   * EventSource, WebSocket, and browser-navigation transports cannot attach
   * custom headers, so this is their sole selected-team propagation path.
   */
  private activeTeamUrl(url: string): string {
    if (!this.activeTeam) return url;

    const hashIndex = url.indexOf('#');
    const hash = hashIndex >= 0 ? url.slice(hashIndex) : '';
    const withoutHash = hashIndex >= 0 ? url.slice(0, hashIndex) : url;
    const separator = withoutHash.includes('?') ? '&' : '?';
    return `${withoutHash}${separator}${encodeURIComponent(SELECTED_TEAM_QUERY_PARAM)}=${encodeURIComponent(this.activeTeam)}${hash}`;
  }

  // ===========================================================================
  // Private Helpers
  // ===========================================================================

  /**
   * Applies the authentication transport shared by JSON and raw API calls.
   *
   * Browser callers authenticate with the ambient `__Host-ah_session` cookie,
   * so every request explicitly includes credentials. Mutations also echo the
   * URL-decoded `__Host-ah_csrf` mirror cookie. In SSR, Node, and CLI contexts
   * there is no `document.cookie`, so no CSRF header is fabricated and caller-
   * supplied bearer authentication continues to pass through unchanged.
   */
  private async fetchUrl(
    url: string,
    options: RequestInit = {},
    jsonContentType = false,
  ): Promise<Response> {
    const method = (options.method ?? 'GET').toUpperCase();
    const isMutating = method !== 'GET' && method !== 'HEAD' && method !== 'OPTIONS';
    const csrfHeader: Record<string, string> = {};
    if (isMutating) {
      const token = readCookie(CSRF_COOKIE_NAME);
      if (token) {
        csrfHeader[CSRF_HEADER] = token;
      }
    }

    return this.fetchFn(url, {
      ...options,
      credentials: 'include',
      headers: {
        ...(jsonContentType ? { 'Content-Type': 'application/json' } : {}),
        ...this.headers,
        ...options.headers,
        ...csrfHeader,
        ...this.activeTeamHeaders(),
      },
    });
  }

  /** Applies the shared transport to one API-relative endpoint. */
  private async fetchResponse(
    endpoint: string,
    options: RequestInit = {},
    jsonContentType = false,
  ): Promise<Response> {
    return this.fetchUrl(`${this.baseUrl}${endpoint}`, options, jsonContentType);
  }

  /**
   * Makes an HTTP request to the API and parses a successful JSON response.
   *
   * @param endpoint - API endpoint (e.g., '/tasks')
   * @param options - Fetch options
   * @returns Parsed JSON response
   * @throws ApiClientError if the request fails
   */
  private async request<T>(endpoint: string, options: RequestInit = {}): Promise<T> {
    const response = await this.fetchResponse(endpoint, options, true);

    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }

    // Handle responses with no body. Some REST handlers return 200 OK with an
    // empty body for command-style operations such as session stop.
    if (response.status === 204) {
      return undefined as T;
    }

    const text = await response.text();
    if (text.length === 0) {
      return undefined as T;
    }

    try {
      return JSON.parse(text) as T;
    } catch {
      // A 2xx body that is not JSON means something other than the API answered
      // (an SPA fallback route, a CDN error page, a sign-in redirect). Report
      // that instead of letting a bare `SyntaxError: Unexpected token '<'`
      // escape, which gives the caller nothing to act on.
      throw ApiClientError.fromNonJsonBody(response, text);
    }
  }

  /**
   * Makes an HTTP request without parsing a successful response as JSON.
   *
   * Use this for endpoints that intentionally return raw documents such as
   * `text/html` and `application/pdf`.
   */
  private async requestRaw(endpoint: string, options: RequestInit = {}): Promise<Response> {
    const response = await this.fetchResponse(endpoint, options);

    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }

    return response;
  }

  /**
   * Makes an explicitly cookie-session-oriented JSON request.
   *
   * Kept as a semantic marker for hosted platform methods. The core dashboard
   * now uses the same transport through {@link request}; maintaining two fetch
   * implementations previously let core mutations omit the CSRF header.
   */
  private async requestWithCookies<T>(endpoint: string, options: RequestInit = {}): Promise<T> {
    return this.request(endpoint, options);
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
    const body: CreateTaskRequest =
      data.originFrontEnd === undefined && this.originFrontEnd !== undefined
        ? { ...data, originFrontEnd: this.originFrontEnd }
        : data;
    return this.request('/tasks', {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  /**
   * Lists logical tasks with optional filtering.
   *
   * @param params - Optional filter and pagination parameters
   * @returns Paginated task list including loop metadata
   */
  async listTasks(params?: {
    status?: string;
    loopType?: string;
    workspacePath?: string;
    limit?: number;
    offset?: number;
    /** Live team sub-scope, re-verified by the server against membership. */
    activeTeam?: string;
  }): Promise<TaskListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.status) searchParams.set('status', params.status);
    if (params?.loopType) searchParams.set('loop_type', params.loopType);
    if (params?.workspacePath) searchParams.set('workspace_path', params.workspacePath);
    if (params?.limit != null) searchParams.set('limit', params.limit.toString());
    if (params?.offset != null) searchParams.set('offset', params.offset.toString());

    const query = searchParams.toString();
    return this.request(`/tasks${query ? `?${query}` : ''}`, {
      headers: params?.activeTeam ? { 'X-AH-Team': params.activeTeam } : {},
    });
  }

  /**
   * Gets a logical task by ID.
   *
   * @param taskId - Task ID
   * @returns Task details including loop metadata
   */
  async getTask(taskId: string): Promise<TaskResponse> {
    return this.request(`/tasks/${taskId}`);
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
    tenantId?: string;
    projectId?: string;
    taskId?: string;
    page?: number;
    perPage?: number;
    /** Live team sub-scope, re-verified by the server against membership. */
    activeTeam?: string;
  }): Promise<SessionsListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.status) searchParams.set('status', params.status);
    if (params?.tenantId) searchParams.set('org_id', params.tenantId);
    if (params?.projectId) searchParams.set('project_id', params.projectId);
    if (params?.taskId) searchParams.set('task_id', params.taskId);
    if (params?.page) searchParams.set('page', params.page.toString());
    if (params?.perPage) searchParams.set('perPage', params.perPage.toString());

    const query = searchParams.toString();
    const response = await this.request<unknown>(`/sessions${query ? `?${query}` : ''}`, {
      headers: params?.activeTeam ? { 'X-AH-Team': params.activeTeam } : {},
    });
    return normalizeSessionsListResponse(response);
  }

  /**
   * Gets a specific session by ID.
   *
   * @param id - Session ID
   * @returns Session details
   * @throws ApiClientError if session not found or request fails
   */
  async getSession(id: string): Promise<Session> {
    const response = await this.request<unknown>(`/sessions/${id}`);
    return normalizeSession(response);
  }

  /**
   * The items waiting for the operator, in the server's next-item selector
   * order (`GET /api/v1/inbox`, specs/Inbox-Prioritization.md).
   */
  async getInbox(params?: {
    tenantId?: string;
    projectId?: string;
    /** The inbox search (specs/Inbox-Prioritization.md § Searching the inbox). */
    q?: string;
    /** Adds `tag:<tag>` to the search. */
    tag?: string;
    /** Adds `session:<session>` to the search. */
    session?: string;
  }): Promise<InboxResponse> {
    // The session list's scope, in its spellings.
    const searchParams = new URLSearchParams();
    if (params?.tenantId) searchParams.set('org_id', params.tenantId);
    if (params?.projectId) searchParams.set('project_id', params.projectId);
    if (params?.q) searchParams.set('q', params.q);
    if (params?.tag) searchParams.set('tag', params.tag);
    if (params?.session) searchParams.set('session', params.session);
    const query = searchParams.toString();
    return this.request<InboxResponse>(`/inbox${query ? `?${query}` : ''}`);
  }

  /**
   * Changes a session's priority (`PATCH /api/v1/sessions/{id}`). The server
   * records a `priority_changed` event and broadcasts it over SSE.
   */
  async updateSessionPriority(
    id: string,
    priority: SessionPriority,
    params?: { tenantId?: string; projectId?: string },
  ): Promise<Session> {
    // The session list's scope, in its spellings (as `getInbox`).
    const searchParams = new URLSearchParams();
    if (params?.tenantId) searchParams.set('org_id', params.tenantId);
    if (params?.projectId) searchParams.set('project_id', params.projectId);
    const query = searchParams.toString();
    const path = `/sessions/${encodeURIComponent(id)}${query ? `?${query}` : ''}`;
    const response = await this.request<unknown>(path, {
      method: 'PATCH',
      body: JSON.stringify({ priority }),
    });
    return normalizeSession(response);
  }

  /**
   * Tells the server the operator is looking at the session now
   * (`PUT /api/v1/sessions/{id}/viewing`, no body; specs/REST-Service/API.md
   * § Viewing heartbeat): its Manager holds the session's waiting item for 60 s
   * after the last one. A surface sends it every 20 s while the item is visible.
   */
  async putSessionViewing(id: string): Promise<void> {
    await this.request<unknown>(`/sessions/${encodeURIComponent(id)}/viewing`, { method: 'PUT' });
  }

  /**
   * Gets tracked branch maintenance status for image-backed starting points.
   *
   * This exposes configured tracked refs plus any in-flight refresh and last
   * completed build result metadata known to the REST server.
   */
  async getStartingPointBranchMaintenanceStatus(): Promise<BranchMaintenanceStatusResponse> {
    return this.request<BranchMaintenanceStatusResponse>(
      '/starting-points/branch-maintenance/status',
    );
  }

  /**
   * Gets read-only image artifact GC/cleanup observability for starting points.
   *
   * This only reports REST-owned database state; it does not trigger provider
   * reconciliation or destructive cleanup.
   */
  async getStartingPointImageGcStatus(): Promise<StartingPointImageGcStatusResponse> {
    return this.request<StartingPointImageGcStatusResponse>('/starting-points/gc/status');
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
   * Sends a prompt to an existing session.
   *
   * This mirrors ACP `session/prompt` over REST and injects text into a
   * running session.
   *
   * @param id - Session ID
   * @param text - Prompt text
   * @returns Prompt acceptance response
   */
  async promptSession(id: string, text: string): Promise<SessionPromptResponse> {
    return this.request(`/sessions/${id}/prompt`, {
      method: 'POST',
      body: JSON.stringify({ prompt: text }),
    });
  }

  /**
   * Cancels a session immediately and deletes it.
   *
   * Terminates the session without waiting for graceful shutdown. Deleting is
   * the only way to abandon a session; for a sub-session, `reason` is
   * delivered to the agent that launched it.
   *
   * @param id - Session ID
   * @param reason - Optional reason, sent as the request's JSON body
   */
  async cancelSession(id: string, reason?: string): Promise<void> {
    // `request` labels a body JSON; no reason sends no body at all.
    const body: DeleteSessionRequest | undefined = reason === undefined ? undefined : { reason };
    await this.request(`/sessions/${id}`, {
      method: 'DELETE',
      ...(body === undefined ? {} : { body: JSON.stringify(body) }),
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
   * Approves a budget top-up for a session paused by a spend circuit-breaker
   * and resumes it, with every session paused on the same ceiling
   * (`POST /api/v1/sessions/{id}/approve-budget`;
   * specs/Spend-Circuit-Breakers.md § "Authority Check and Audit Trail").
   *
   * A refusal throws an `ApiClientError` whose body
   * `readSpendApprovalRefusal` reads: `spend_approval_forbidden` or
   * `spend_envelope_exceeded` (403, naming the next approver),
   * `not_paused_by_budget`, `spend_pause_already_approved` or
   * `spend_ancestor_top_up_required` (409, naming each ancestor level's
   * minimum top-up in `topUpGaps`), or `spend_top_up_invalid` or
   * `spend_top_up_not_required` (422).
   *
   * @param id - The paused session's id
   * @param request - The top-up, in the tripped ceiling's unit
   * @param params - The session list's scope (`org_id`, `project_id`)
   */
  async approveSessionBudget(
    id: string,
    request: ApproveBudgetRequest,
    params?: { tenantId?: string; projectId?: string },
  ): Promise<ApproveBudgetResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/approve-budget${scopeQuery(params)}`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Approves a budget top-up for the one ceiling a task's (campaign's) paused
   * sessions stand on, and resumes them
   * (`POST /api/v1/tasks/{taskId}/approve-budget`). Refused like
   * {@link approveSessionBudget}, and with `spend_approval_ambiguous` (409)
   * when the task's sessions are paused on more than one ceiling.
   *
   * @param taskId - The campaign (task) id
   * @param request - The top-up, in the tripped ceiling's unit
   * @param params - The session list's scope (`org_id`, `project_id`)
   */
  async approveTaskBudget(
    taskId: string,
    request: ApproveBudgetRequest,
    params?: { tenantId?: string; projectId?: string },
  ): Promise<ApproveBudgetResponse> {
    return this.request(
      `/tasks/${encodeURIComponent(taskId)}/approve-budget${scopeQuery(params)}`,
      {
        method: 'POST',
        body: JSON.stringify(request),
      },
    );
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
   * Exports a session's conversation in the requested format.
   *
   * Serializes session events into a human-readable document (currently
   * only "markdown" format is supported).
   *
   * @param sessionId - Session ID
   * @param format - Export format (defaults to "markdown")
   * @returns Exported conversation content
   */
  async exportConversation(
    sessionId: string,
    format?: string,
  ): Promise<ConversationExportResponse> {
    const params = format ? `?format=${encodeURIComponent(format)}` : '';
    return this.request(`/sessions/${sessionId}/conversation${params}`);
  }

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
  async exportConversationDocument(
    sessionId: string,
    format: ConversationExportDownloadFormat,
  ): Promise<ConversationExportDocument> {
    if (format === 'markdown') {
      const envelope = await this.exportConversation(sessionId, 'markdown');
      const contentType = 'text/markdown; charset=utf-8';
      return {
        blob: new Blob([envelope.content], { type: contentType }),
        contentType,
        filename: `session-${sanitizeFilenameComponent(envelope.session_id)}.md`,
        sessionId: envelope.session_id,
        format: 'markdown',
      };
    }

    const response = await this.requestRaw(
      `/sessions/${sessionId}/conversation?format=${encodeURIComponent(format)}`,
    );
    const contentType = response.headers.get('content-type') ?? defaultContentType(format);
    const contentDisposition = response.headers.get('content-disposition') ?? undefined;
    const filename =
      filenameFromContentDisposition(contentDisposition) ??
      `session-${sanitizeFilenameComponent(sessionId)}.${format}`;

    const document: ConversationExportDocument = {
      blob: await response.blob(),
      contentType,
      filename,
      sessionId: response.headers.get(HEADER_AH_SESSION_ID) ?? sessionId,
      format: (response.headers.get(HEADER_AH_EXPORT_FORMAT) ??
        format) as ConversationExportDownloadFormat,
      headers: response.headers,
    };
    if (contentDisposition) {
      document.contentDisposition = contentDisposition;
    }

    return document;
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

  /**
   * Appends length-prefixed AHR record frames to a session recording.
   *
   * Sends the binary upload format by default and falls back to the legacy JSON
   * envelope only when the server explicitly rejects the binary media type.
   */
  async recordingAppend(
    id: string,
    data: RecordingAppendRequest,
  ): Promise<RecordingAppendResponse> {
    const frames = toUint8Array(data.frames);
    const binaryHeaders: Record<string, string> = {
      'Content-Type': AHR_FRAMES_CONTENT_TYPE,
      [HEADER_LAST_EVENT_SEQ]: data.lastEventSeq.toString(),
    };
    const frameCount = countLengthPrefixedFrames(frames);
    if (frameCount !== undefined) {
      binaryHeaders[HEADER_FRAME_COUNT] = frameCount.toString();
    }

    try {
      return await this.request(`/sessions/${id}/recording/append`, {
        method: 'POST',
        headers: binaryHeaders,
        body: toArrayBuffer(frames),
      });
    } catch (error) {
      if (error instanceof ApiClientError && error.status === 415) {
        return this.request(`/sessions/${id}/recording/append`, {
          method: 'POST',
          body: JSON.stringify({
            frames: Array.from(frames),
            last_event_seq: data.lastEventSeq,
          }),
        });
      }
      throw error;
    }
  }

  /**
   * Marks a session recording stream as finalized.
   */
  async recordingFinalize(
    id: string,
    data: RecordingFinalizeRequest,
  ): Promise<RecordingFinalizeResponse> {
    return this.request(`/sessions/${id}/recording/finalize`, {
      method: 'POST',
      body: JSON.stringify({
        final_event_seq: data.finalEventSeq,
      }),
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
    return this.activeTeamUrl(`${this.baseUrl}/sessions/${encodeURIComponent(id)}/events`);
  }

  /**
   * Builds the absolute `ws(s)://` URL for the live-terminal WebSocket
   * (`GET /api/v1/sessions/{id}/terminal`, M8). The WebUI xterm.js panel opens
   * this socket to stream PTY output and forward keystrokes/resize.
   *
   * When `observer` is set the connection is read-only (output only; the server
   * drops its input). Otherwise it asks for `mode=auto`: read-write when the
   * caller may type into the session, read-only (with the reason in the
   * socket's first `hello` frame) when it may only watch. The base URL may be
   * relative (`/api/v1`) in the browser, so it is resolved against
   * `window.location` and the scheme upgraded to `ws`/`wss`.
   */
  getSessionTerminalWsUrl(id: string, opts?: { observer?: boolean }): string {
    const path = `${this.baseUrl}/sessions/${encodeURIComponent(id)}/terminal`;
    const query = opts?.observer ? '?mode=observer' : '?mode=auto';
    // Absolute base URL: swap http(s) -> ws(s) directly.
    if (/^https?:\/\//i.test(this.baseUrl)) {
      return this.activeTeamUrl(`${path.replace(/^http/i, 'ws')}${query}`);
    }
    // Relative base URL (browser same-origin): resolve against the page origin.
    if (typeof window !== 'undefined' && window.location) {
      const origin = window.location.origin.replace(/^http/i, 'ws');
      const rel = path.startsWith('/') ? path : `/${path}`;
      return this.activeTeamUrl(`${origin}${rel}${query}`);
    }
    return this.activeTeamUrl(`${path}${query}`);
  }

  /**
   * Builds the absolute `ws(s)://` URL for an interactive backgrounded
   * subprocess terminal WebSocket
   * (`GET /api/v1/sessions/{id}/subprocesses/{commandId}/terminal`).
   */
  getSubprocessTerminalWsUrl(
    sessionId: string,
    commandId: string,
    opts?: { observer?: boolean },
  ): string {
    const path = `${this.baseUrl}/sessions/${encodeURIComponent(sessionId)}/subprocesses/${encodeURIComponent(commandId)}/terminal`;
    const query = opts?.observer ? '?mode=observer' : '?mode=auto';
    if (/^https?:\/\//i.test(this.baseUrl)) {
      return this.activeTeamUrl(`${path.replace(/^http/i, 'ws')}${query}`);
    }
    if (typeof window !== 'undefined' && window.location) {
      const origin = window.location.origin.replace(/^http/i, 'ws');
      const rel = path.startsWith('/') ? path : `/${path}`;
      return this.activeTeamUrl(`${origin}${rel}${query}`);
    }
    return this.activeTeamUrl(`${path}${query}`);
  }

  /**
   * Lists live backgrounded / taken-over subprocesses for a session
   * (`GET /api/v1/sessions/{id}/subprocesses`).
   */
  async listSessionSubprocesses(sessionId: string): Promise<SessionSubprocessesResponse> {
    return this.request<SessionSubprocessesResponse>(
      `/sessions/${encodeURIComponent(sessionId)}/subprocesses`,
      { method: 'GET' },
    );
  }

  /**
   * Sends raw keystrokes (base64-encoded bytes) to a command handed to a person
   * (`POST /api/v1/sessions/{id}/commands/{commandId}/keys`).
   */
  async sendCommandKeys(
    sessionId: string,
    commandId: string,
    base64Data: string,
  ): Promise<{ commandId: string; bytes: number }> {
    return this.request<{ commandId: string; bytes: number }>(
      `/sessions/${encodeURIComponent(sessionId)}/commands/${encodeURIComponent(commandId)}/keys`,
      {
        method: 'POST',
        body: JSON.stringify({ data: base64Data }),
      },
    );
  }

  /**
   * Terminates a command handed to a person
   * (`POST /api/v1/sessions/{id}/commands/{commandId}/kill`).
   */
  async killCommand(
    sessionId: string,
    commandId: string,
  ): Promise<{ commandId: string; survivors: number[] }> {
    return this.request<{ commandId: string; survivors: number[] }>(
      `/sessions/${encodeURIComponent(sessionId)}/commands/${encodeURIComponent(commandId)}/kill`,
      { method: 'POST' },
    );
  }

  /**
   * Hands a command back to the agent
   * (`POST /api/v1/sessions/{id}/commands/{commandId}/hand-back`).
   */
  async handBackCommand(
    sessionId: string,
    commandId: string,
  ): Promise<{ commandId: string; handedOverAtMs: number; autoTerminateInSecs: number }> {
    return this.request<{
      commandId: string;
      handedOverAtMs: number;
      autoTerminateInSecs: number;
    }>(
      `/sessions/${encodeURIComponent(sessionId)}/commands/${encodeURIComponent(commandId)}/hand-back`,
      { method: 'POST' },
    );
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

    const eventSource = new EventSource(this.getSessionEventsUrl(id));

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
      if (eventSource.readyState === EventSource.CLOSED) {
        console.error('SSE connection closed with error:', error);
      } else {
        console.warn('SSE connection interrupted; EventSource will retry:', error);
      }
    };

    return eventSource;
  }

  // ===========================================================================
  // Account Limits (specs/Account-Limits-Dashboard.md § REST API)
  // ===========================================================================

  /** `?provider=…&agent=…&sort=…&changed_since=…`, or `''` for no filter. */
  private static accountLimitsQueryString(
    query?: AccountLimitsQuery,
    includeChangedSince = true,
  ): string {
    const params = new URLSearchParams();
    if (query?.provider) params.set('provider', query.provider);
    if (query?.agent) params.set('agent', query.agent);
    if (query?.sort) params.set('sort', query.sort);
    if (includeChangedSince && query?.changed_since !== undefined) {
      params.set('changed_since', String(query.changed_since));
    }
    const text = params.toString();
    return text ? `?${text}` : '';
  }

  /**
   * Lists every account's usage-limit windows, credential expiry and
   * availability (`GET /api/v1/account-limits`). A data endpoint: the caller
   * needs a UI credential, a REST credential or an `account-limits` grant.
   */
  async listAccountLimits(query?: AccountLimitsQuery): Promise<AccountLimitsList> {
    return this.request(`/account-limits${ApiClient.accountLimitsQueryString(query)}`);
  }

  /**
   * What the account picker lists for an agent
   * (`GET /api/v1/account-picker?agent=<agent>[&sessionId=<id>][&repo=<url>]`):
   * the Auto strategies and the accounts, with the reason an account cannot be
   * chosen. A data endpoint, like the account limits it is read from.
   */
  async getAccountPicker(query: AccountPickerQuery): Promise<AccountPickerItems> {
    const params = new URLSearchParams();
    params.set('agent', query.agent);
    if (query.sessionId) params.set('sessionId', query.sessionId);
    if (query.repo) params.set('repo', query.repo);
    return this.request(`/account-picker?${params.toString()}`);
  }

  /**
   * The operator-initiated switch of a session's LLM account
   * (`POST /api/v1/sessions/{id}/account-switch`, REST-Service/API.md
   * § Switch Session Account): `target_account` names an account, `strategy`
   * an automatic strategy, never both (neither is the default `balanced`). A
   * refusal (`400`, `409`, `429`, `502` to `504`) throws `ApiClientError`;
   * {@link readAccountSwitchFailure} reads its status, `reason` and `error`
   * code.
   */
  async postAccountSwitch(
    sessionId: string,
    request: AccountSwitchRequest,
  ): Promise<AccountSwitchResponse> {
    return this.request(`/sessions/${encodeURIComponent(sessionId)}/account-switch`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /** The plan-worth listing (`GET /api/v1/account-limits/plan-worth`, AL-AREQ12). */
  async getPlanWorth(): Promise<PlanWorthList> {
    return this.request('/account-limits/plan-worth');
  }

  /**
   * A session's cost, spending rate and context occupancy as the server computed
   * them (`GET /api/v1/sessions/{id}/usage-summary`, REST-Service/API.md
   * § Session Usage Summary): the initial state, before the stream connects.
   * `401` and `404` (a session the caller may not read, or none) throw
   * `ApiClientError`.
   */
  async getSessionUsageSummary(id: string): Promise<SessionUsageSummary> {
    return this.request(`/sessions/${encodeURIComponent(id)}/usage-summary`);
  }

  /**
   * The context breakdown of a session's request: the files still in the context
   * with their line ranges, the parts, the largest results and the cache
   * (`GET /api/v1/sessions/{id}/context-breakdown`, REST-Service/API.md
   * § Context Breakdown). The component holding the request counts it, so the
   * call may take seconds. A refusal (`401`, `404`, `409`, `410`, `422`, `429`,
   * `502` to `504`) throws `ApiClientError`; {@link readContextBreakdownRefusal}
   * reads its `code` and its own fields.
   */
  async getContextBreakdown(
    id: string,
    query: ContextBreakdownQuery = {},
  ): Promise<ContextBreakdown> {
    const params = new URLSearchParams();
    if (query.requestId !== undefined) params.set('requestId', query.requestId);
    if (query.refresh) params.set('refresh', 'true');
    const text = params.toString();
    const suffix = text ? `?${text}` : '';
    return this.request(`/sessions/${encodeURIComponent(id)}/context-breakdown${suffix}`);
  }

  /** The URL of a session's watch stream at `level`, for an `EventSource`. */
  getSessionWatchUrl(id: string, level: SessionWatchLevel): string {
    return this.activeTeamUrl(
      `${this.baseUrl}/sessions/${encodeURIComponent(id)}/watch?level=${level}`,
    );
  }

  /**
   * Subscribes to a session's watch stream at `level` with the browser's
   * EventSource (`GET /api/v1/sessions/{id}/watch?level=card|detail`,
   * REST-Service/API.md § Session watch streams). `snapshot` is the complete
   * state at the level and `change` a later one; each replaces what it names.
   * A dropped connection is reconnected by the browser, which gets a new
   * snapshot first (no id, nothing is replayed). Authenticates as the session
   * event stream does.
   *
   * @returns EventSource instance (call .close() to unsubscribe)
   */
  subscribeToSessionWatch(
    id: string,
    level: SessionWatchLevel,
    handlers: SessionWatchHandlers,
  ): EventSource {
    if (typeof EventSource === 'undefined') {
      throw new Error(
        'EventSource is not available. Use @agent-harbor/sse-client outside the browser.',
      );
    }
    const eventSource = new EventSource(this.getSessionWatchUrl(id, level));
    const parse = (event: MessageEvent<string>) => {
      try {
        return JSON.parse(event.data) as SessionWatchCardFrame | SessionWatchDetailFrame;
      } catch (error) {
        console.error('Failed to parse a session watch frame:', error);
        return null;
      }
    };
    eventSource.addEventListener(SESSION_WATCH_SNAPSHOT_EVENT, (event: MessageEvent<string>) => {
      const frame = parse(event);
      if (frame) handlers.onSnapshot(frame);
    });
    eventSource.addEventListener(SESSION_WATCH_CHANGE_EVENT, (event: MessageEvent<string>) => {
      const frame = parse(event);
      if (frame) handlers.onChange(frame);
    });
    eventSource.onerror = () => {
      handlers.onError?.(eventSource.readyState === EventSource.CLOSED);
    };
    return eventSource;
  }

  /** The URL of the session lifecycle feed, resuming after `after` when given. */
  getSessionLifecycleEventsUrl(after?: string): string {
    const query = after === undefined ? '' : `?after=${encodeURIComponent(after)}`;
    return this.activeTeamUrl(`${this.baseUrl}/session-lifecycle/events${query}`);
  }

  /**
   * Follows the session lifecycle feed with the browser's EventSource
   * (`GET /api/v1/session-lifecycle/events[?after=<cursor>]`, REST-Service/API.md
   * § Session Lifecycle Feed), as the other streams of this client do; the
   * session cookie authenticates it.
   *
   * Frames arrive typed: `lifecycle` with its cursor, `resync` (rebuild from
   * `GET /api/v1/sessions` and keep reading) and `caught_up`. The cursor of the
   * last frame is kept (`cursor()`).
   *
   * On any error the subscription closes and reports it once: the browser's
   * own retry would resend the URL's `?after=`, which the server prefers to
   * `Last-Event-ID`, so the caller reopens it with `after: cursor()` on its own
   * backoff. EventSource does not expose the status of a refused connection,
   * so one plain request to the same URL reads it (aborted once the headers
   * arrive): 501 is `unavailable` (the server keeps no journal), another
   * non-2xx is `refused`, and no answer is `network`. A stream that had opened
   * and dropped is `closed`.
   */
  subscribeSessionLifecycle(
    handlers: SessionLifecycleHandlers,
    options: { after?: string } = {},
  ): SessionLifecycleSubscription {
    if (typeof EventSource === 'undefined') {
      throw new Error(
        'EventSource is not available. Use @agent-harbor/sse-client with getSessionLifecycleEventsUrl() outside the browser.',
      );
    }
    const url = this.getSessionLifecycleEventsUrl(options.after);
    const eventSource = new EventSource(url, { withCredentials: true });
    let cursor = options.after;
    let opened = false;
    let done = false;
    const parse = <T>(event: MessageEvent<string>): T | null => {
      try {
        return JSON.parse(event.data) as T;
      } catch (error) {
        console.error(`Failed to parse a session lifecycle ${event.type} frame:`, error);
        return null;
      }
    };
    eventSource.onopen = () => {
      if (done) return;
      opened = true;
      handlers.onOpen?.();
    };
    eventSource.addEventListener(SESSION_LIFECYCLE_EVENT, (event: MessageEvent<string>) => {
      if (done) return;
      const frame = parse<SessionLifecycleEvent>(event);
      if (!frame) return;
      if (event.lastEventId) cursor = event.lastEventId;
      handlers.onLifecycle(frame, event.lastEventId);
    });
    eventSource.addEventListener(SESSION_LIFECYCLE_RESYNC_EVENT, (event: MessageEvent<string>) => {
      if (done) return;
      const frame = parse<SessionLifecycleResync>(event);
      if (!frame) return;
      cursor = frame.cursor;
      handlers.onResync(frame);
    });
    eventSource.addEventListener(
      SESSION_LIFECYCLE_CAUGHT_UP_EVENT,
      (event: MessageEvent<string>) => {
        if (done) return;
        const frame = parse<SessionLifecycleCaughtUp>(event);
        if (!frame) return;
        cursor = frame.cursor;
        handlers.onCaughtUp?.(frame);
      },
    );
    const fail = (failure: SessionLifecycleFailure) => {
      if (done) return;
      done = true;
      handlers.onError(failure);
    };
    eventSource.onerror = () => {
      if (done) return;
      const neverOpened = !opened && eventSource.readyState === EventSource.CLOSED;
      eventSource.close();
      if (!neverOpened) {
        fail(opened ? { kind: 'closed' } : { kind: 'network' });
        return;
      }
      // Refused before it opened: read the status the browser does not expose.
      const abort = typeof AbortController === 'undefined' ? undefined : new AbortController();
      this.fetchUrl(url, abort ? { signal: abort.signal } : {}).then(
        response => {
          abort?.abort();
          if (response.status === 501) fail({ kind: 'unavailable', status: 501 });
          else if (!response.ok) fail({ kind: 'refused', status: response.status });
          else fail({ kind: 'network' });
        },
        () => fail({ kind: 'network' }),
      );
    };
    return {
      close: () => {
        done = true;
        eventSource.close();
      },
      cursor: () => cursor,
    };
  }

  /** One account's limits (`GET /api/v1/account-limits/{account_id}`). */
  async getAccountLimits(accountId: string): Promise<AccountLimits> {
    return this.request(`/account-limits/${encodeURIComponent(accountId)}`);
  }

  /**
   * One window's stored history (`GET /api/v1/account-limits/{account_id}/history`,
   * AL18): the newest `limit` rows of the range, oldest first, and whether
   * older rows were left out (`truncated`).
   */
  async getAccountLimitHistory(
    accountId: string,
    query: AccountLimitHistoryQuery,
  ): Promise<AccountLimitHistory> {
    const params = new URLSearchParams();
    params.set('window_kind', query.window_kind);
    if (query.scope !== undefined) params.set('scope', query.scope);
    if (query.since_ms !== undefined) params.set('since_ms', String(query.since_ms));
    if (query.until_ms !== undefined) params.set('until_ms', String(query.until_ms));
    if (query.before_observation_id !== undefined) {
      params.set('before_observation_id', query.before_observation_id);
    }
    if (query.limit !== undefined) params.set('limit', String(query.limit));
    return this.request(`/account-limits/${encodeURIComponent(accountId)}/history?${params}`);
  }

  /**
   * URL of the account limits event stream, for the
   * `@agent-harbor/sse-client` package outside the browser. `changed_since`
   * is not sent: it narrows the list only.
   */
  getAccountLimitsEventsUrl(query?: Omit<AccountLimitsQuery, 'changed_since'>): string {
    return this.activeTeamUrl(
      `${this.baseUrl}/account-limits/events${ApiClient.accountLimitsQueryString(query, false)}`,
    );
  }

  /**
   * Subscribes to the account limits stream with the browser's EventSource
   * (`GET /api/v1/account-limits/events`): first a `snapshot` (the list), then
   * `window_updated` and `credentials_updated`, the refresh and sync events,
   * and from a daemon that relays the hub (AL39, AL40; the WebUI applies them
   * from AL41) `device_status_updated`, `view` (where the data now comes from;
   * a fresh `snapshot` follows it) and `refresh_pushed`. The WebUI
   * authenticates with its session cookie, which EventSource sends.
   *
   * @returns EventSource instance (call .close() to unsubscribe)
   */
  subscribeAccountLimits(
    onEvent: (event: AccountLimitsEvent) => void,
    query?: Omit<AccountLimitsQuery, 'changed_since'>,
  ): EventSource {
    if (typeof EventSource === 'undefined') {
      throw new Error(
        'EventSource is not available. Use @agent-harbor/sse-client with getAccountLimitsEventsUrl() outside the browser.',
      );
    }
    const eventSource = new EventSource(this.getAccountLimitsEventsUrl(query), {
      withCredentials: true,
    });
    const listen = (type: AccountLimitsEvent['type']) => {
      eventSource.addEventListener(type, (event: MessageEvent<string>) => {
        try {
          onEvent({ type, data: JSON.parse(event.data) } as AccountLimitsEvent);
        } catch (error) {
          console.error(`Failed to parse the account limits ${type} event:`, error);
        }
      });
    };
    listen('snapshot');
    listen('window_updated');
    listen('credentials_updated');
    listen('refresh_started');
    listen('refresh_finished');
    listen('refresh_recorded');
    listen('sync_status');
    listen('device_status_updated');
    listen('view');
    listen('refresh_pushed');
    eventSource.onerror = () => {
      if (eventSource.readyState === EventSource.CLOSED) {
        console.error('Account limits stream closed');
      }
    };
    return eventSource;
  }

  /**
   * Asks the daemon for a manual refresh (AL11): of one account
   * (`POST /api/v1/account-limits/{account_id}/refresh`), or of every account
   * (`POST /api/v1/account-limits/refresh`) when `accountId` is omitted. It
   * resolves when the refresh is accepted (`202`, its progress arrives as
   * `refresh_started` and `refresh_finished` events) or refused (`409`, with
   * the reason and when it ends); other failures throw `ApiClientError`.
   *
   * It sends `X-AH-Requested-With: webui`, which the daemon requires before
   * the WebUI's session cookie may authenticate a refresh
   * (`specs/Account-Limits-Dashboard.md` § Open Questions 1, Option A).
   */
  async refreshAccountLimits(
    accountId?: string,
    request: AccountLimitsRefreshRequest = {},
  ): Promise<AccountLimitsRefreshResult> {
    const endpoint =
      accountId === undefined
        ? '/account-limits/refresh'
        : `/account-limits/${encodeURIComponent(accountId)}/refresh`;
    const response = await this.fetchResponse(
      endpoint,
      {
        method: 'POST',
        body: JSON.stringify(request),
        headers: { 'X-AH-Requested-With': 'webui' },
      },
      true,
    );
    if (response.status === 409) {
      const refused = JSON.parse(await response.text()) as AccountLimitsRefreshRefused;
      return { status: 'refused', refused };
    }
    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }
    const accepted = JSON.parse(await response.text()) as AccountLimitsRefreshAccepted;
    return { status: 'accepted', accepted };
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
   * Lists the repositories the service has indexed.
   *
   * Hits `GET /api/v1/repos`, which is the route the server actually mounts
   * (`crates/ah-rest-server/src/server.rs`, `handlers::projects::list_repositories`)
   * and the one `specs/REST-Service/API.md` documents:
   *
   * > `GET /api/v1/repos?tenantId=<id>&projectId=<id>` → Returns repositories
   * > the service has indexed (from historical tasks or explicit imports).
   *
   * This previously requested `/repositories`, which no server route serves, so
   * every call 404'd.
   *
   * `tenantId`/`projectId` mirror {@link listSessions} and {@link listDrafts}:
   * they are sent as `org_id`/`project_id`, the spellings the server's scope
   * plumbing understands. Omitting them reads the default tenant, which is how
   * a scoped page silently gets another scope's repositories.
   *
   * @param params - Optional scope and pagination parameters
   * @returns Paginated list of repositories
   */
  async listRepositories(params?: {
    tenantId?: string;
    projectId?: string;
    page?: number;
    perPage?: number;
  }): Promise<RepositoriesListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.tenantId) searchParams.set('org_id', params.tenantId);
    if (params?.projectId) searchParams.set('project_id', params.projectId);
    if (params?.page) searchParams.set('page', params.page.toString());
    if (params?.perPage) searchParams.set('perPage', params.perPage.toString());

    const query = searchParams.toString();
    const response = await this.request<unknown>(`/repos${query ? `?${query}` : ''}`);
    return normalizeRepositoriesListResponse(response);
  }

  /**
   * Lists the branches of an indexed repository.
   *
   * `GET /api/v1/repositories/{id}/branches`
   * (`specs/REST-Service/API.md` §"Repository Branches"). The server
   * resolves them from the actual VCS repository
   * (`RepositoryService::get_repository_branches` → `VcsRepo::list_branches_with_info`),
   * which is what makes the WebUI's "Live autocomplete from git repository"
   * (`specs/WebUI-PRD.md` §"Branch Selector Details") live rather than
   * synthetic.
   *
   * @param repositoryId - The repository `id` from {@link listRepositories}
   * @param params - Optional tenant/project scope, threaded as `org_id`/`project_id`
   * @returns The repository's branches, with the default branch flagged
   */
  async listRepositoryBranches(
    repositoryId: string,
    params?: {
      tenantId?: string;
      projectId?: string;
    },
  ): Promise<RepositoryBranchesResponse> {
    const searchParams = new URLSearchParams();
    if (params?.tenantId) searchParams.set('org_id', params.tenantId);
    if (params?.projectId) searchParams.set('project_id', params.projectId);

    const query = searchParams.toString();
    const response = await this.request<unknown>(
      `/repositories/${encodeURIComponent(repositoryId)}/branches${query ? `?${query}` : ''}`,
    );
    return normalizeRepositoryBranchesResponse(response, repositoryId);
  }

  /**
   * Completes a prompt token against one repository's checkout.
   *
   * `GET /api/v1/repositories/{id}/autocomplete`
   * (`specs/REST-Service/API.md` §"Repository Autocomplete"): files,
   * workflows, workspace terms, paths and shell commands, each list present
   * when its type was asked for.
   */
  async repositoryAutocomplete(
    repositoryId: string,
    query: RepositoryAutocompleteQuery,
    init?: { signal?: AbortSignal },
  ): Promise<RepositoryAutocompleteResponse> {
    const searchParams = new URLSearchParams();
    if (query.q !== undefined) searchParams.set('q', query.q);
    if (query.types?.length) searchParams.set('types', query.types.join(','));
    if (query.limit !== undefined) searchParams.set('limit', String(query.limit));
    if (query.includeHidden !== undefined)
      searchParams.set('include_hidden', String(query.includeHidden));
    if (query.currentPath !== undefined) searchParams.set('current_path', query.currentPath);
    const qs = searchParams.toString();
    return this.request<RepositoryAutocompleteResponse>(
      `/repositories/${encodeURIComponent(repositoryId)}/autocomplete${qs ? `?${qs}` : ''}`,
      init?.signal ? { signal: init.signal } : {},
    );
  }

  /**
   * Completes the composer's token where the prompt will go: a new task's
   * repository (or workspace) or a running session's own workspace.
   *
   * `GET /api/v1/autocomplete` (`specs/REST-Service/API.md` §"Composer
   * Autocomplete"): the server tokenizes (`line`/`cursor`) or takes the
   * token (`trigger`/`needle`), ranks, and returns each candidate's
   * replacement and the ghost text.
   */
  async composerAutocomplete(
    query: ComposerAutocompleteQuery,
    init?: { signal?: AbortSignal },
  ): Promise<ComposerAutocompleteResponse> {
    const searchParams = new URLSearchParams();
    if (query.trigger !== undefined) searchParams.set('trigger', query.trigger);
    if (query.needle !== undefined) searchParams.set('needle', query.needle);
    if (query.line !== undefined) searchParams.set('line', query.line);
    if (query.cursor !== undefined) searchParams.set('cursor', String(query.cursor));
    if (query.mode !== undefined) searchParams.set('mode', query.mode);
    if (query.repositoryId !== undefined) searchParams.set('repository_id', query.repositoryId);
    if (query.branch !== undefined) searchParams.set('branch', query.branch);
    if (query.sessionId !== undefined) searchParams.set('session_id', query.sessionId);
    if (query.workspaceId !== undefined) searchParams.set('workspace_id', query.workspaceId);
    if (query.limit !== undefined) searchParams.set('limit', String(query.limit));
    return this.request<ComposerAutocompleteResponse>(
      `/autocomplete?${searchParams.toString()}`,
      init?.signal ? { signal: init.signal } : {},
    );
  }

  /**
   * The operator's earlier prompts where the composer sends, newest first.
   *
   * `GET /api/v1/prompt-history` (`specs/REST-Service/API.md` §"Prompt History").
   */
  async promptHistory(
    query: PromptHistoryQuery,
    init?: { signal?: AbortSignal },
  ): Promise<PromptHistoryResponse> {
    const searchParams = new URLSearchParams();
    if (query.mode !== undefined) searchParams.set('mode', query.mode);
    if (query.repositoryId !== undefined) searchParams.set('repository_id', query.repositoryId);
    if (query.sessionId !== undefined) searchParams.set('session_id', query.sessionId);
    if (query.workspaceId !== undefined) searchParams.set('workspace_id', query.workspaceId);
    if (query.limit !== undefined) searchParams.set('limit', String(query.limit));
    const qs = searchParams.toString();
    return this.request<PromptHistoryResponse>(
      `/prompt-history${qs ? `?${qs}` : ''}`,
      init?.signal ? { signal: init.signal } : {},
    );
  }

  /**
   * Gets a specific repository by ID.
   *
   * @param id - Repository ID
   * @returns Repository details
   */
  async getRepository(id: string): Promise<RepositoryItem> {
    const response = await this.request<unknown>(`/repositories/${encodeURIComponent(id)}`);
    return normalizeRepositoryItem(response);
  }

  // ===========================================================================
  // Draft Operations
  // ===========================================================================

  /**
   * Lists all draft tasks.
   *
   * @returns List of draft tasks
   */
  /**
   * Lists persisted task drafts.
   *
   * `tenantId`/`projectId` are optional and mirror {@link listSessions}: they
   * become `org_id`/`project_id`, which the server already understands. They
   * exist because omitting them made the client always read the default
   * tenant — so a caller operating in a specific scope silently got another
   * scope's drafts (in the E2E harness, an empty list, which then fell back to
   * a synthesized local draft). Additive and optional, so existing callers are
   * unaffected.
   */
  async listDrafts(params?: {
    tenantId?: string;
    projectId?: string;
  }): Promise<{ items: DraftTask[] }> {
    const searchParams = new URLSearchParams();
    if (params?.tenantId) searchParams.set('org_id', params.tenantId);
    if (params?.projectId) searchParams.set('project_id', params.projectId);

    const query = searchParams.toString();
    return this.request(`/drafts${query ? `?${query}` : ''}`);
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
  // Auth Operations
  // ===========================================================================

  /**
   * Registers a new user account.
   *
   * @param data - Sign-up request data
   * @returns Message response (may include userId)
   */
  async signup(data: SignUpRequest): Promise<AuthMessageResponse> {
    return this.request('/auth/signup', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Signs in with email and password.
   *
   * @param data - Sign-in credentials
   * @returns Access token, refresh token, and user info
   */
  async signin(data: SignInRequest): Promise<SignInResponse> {
    return this.request('/auth/signin', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Refreshes an access token using a refresh token.
   *
   * @param data - Refresh token request
   * @returns New access token, refresh token, and user info
   */
  async refreshToken(data: RefreshTokenRequest): Promise<SignInResponse> {
    return this.request('/auth/refresh', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Initiates a password reset flow.
   *
   * @param data - Email address to send the reset link to
   * @returns Message response
   */
  async resetPassword(data: ResetPasswordRequest): Promise<AuthMessageResponse> {
    return this.request('/auth/reset-password', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Confirms a password reset with a new password.
   *
   * @param data - Reset token and new password
   * @returns Message response
   */
  async confirmResetPassword(data: ResetPasswordConfirmRequest): Promise<AuthMessageResponse> {
    return this.request('/auth/reset-password/confirm', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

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
  async signinBrowser(data: SignInRequest): Promise<BrowserSignInResponse> {
    return this.requestWithCookies('/auth/signin', {
      method: 'POST',
      body: JSON.stringify({ ...data, clientType: 'browser' }),
    });
  }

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
  async verifyEmail(token: string): Promise<AuthMessageResponse> {
    return this.requestWithCookies(`/auth/verify-email/${encodeURIComponent(token)}`, {
      method: 'GET',
    });
  }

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
  async acceptInvitation(token: string): Promise<AcceptInvitationResponse> {
    return this.requestWithCookies(`/auth/invite/${encodeURIComponent(token)}/accept`, {
      method: 'POST',
    });
  }

  /**
   * Reads an invitation by its token, before it is accepted, so the
   * invitation page can name the organization, the role, the invited email
   * and (when the server sends it) the inviter, and tell a pending invitation
   * from an expired or used one.
   *
   * Calls `GET /api/v1/auth/invite/:token`. Read-only: the token stays
   * acceptable. An unknown or revoked token is a 404 {@link ApiClientError}.
   *
   * @param token - Raw invitation token from the invite link
   * @returns The invitation's details
   */
  async getInvitationDetails(token: string): Promise<InvitationDetailsResponse> {
    return this.requestWithCookies(`/auth/invite/${encodeURIComponent(token)}`, {
      method: 'GET',
    });
  }

  /**
   * Ends this browser's hosted cookie session.
   *
   * Calls `POST /api/v1/auth/logout` (credentials and the CSRF header, as any
   * mutation). The server clears the session cookies and answers with a
   * redirect to its public root, which is not followed (`redirect: 'manual'`):
   * the caller decides where to go next. A redirect, a 2xx or a 401 (no
   * session left to end) resolves; any other answer throws an
   * {@link ApiClientError}.
   */
  async signOutBrowser(): Promise<void> {
    const response = await this.fetchResponse('/auth/logout', {
      method: 'POST',
      redirect: 'manual',
    });
    // A browser reports a manual redirect as an opaque response with status 0;
    // a runtime without that filter reports the 3xx itself.
    const redirected =
      response.type === 'opaqueredirect' || (response.status >= 300 && response.status < 400);
    if (response.ok || redirected || response.status === 401) {
      return;
    }
    throw await ApiClientError.fromResponse(response);
  }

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
  oauthStartUrl(provider: string): string {
    return `${this.baseUrl}/auth/oauth/${encodeURIComponent(provider)}/start`;
  }

  // ===========================================================================
  // Organization Operations
  // ===========================================================================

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
  async createOrg(data: CreateOrgRequest): Promise<OrgResponse> {
    return this.requestWithCookies('/orgs', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Invites members to an organization (cookie-session + CSRF transport, same
   * rationale as {@link createOrg} — the invite step runs in the onboarding
   * browser session).
   *
   * @param orgId - Organization ID
   * @param data - Invitation request with email/role pairs
   * @returns Message response
   */
  async inviteMembers(orgId: string, data: InviteMembersRequest): Promise<AuthMessageResponse> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/invitations`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  // ===========================================================================
  // Organization Settings Operations (M13)
  // ===========================================================================

  /**
   * Gets organization settings.
   *
   * @param orgId - Organization ID
   * @returns Organization settings
   */
  async getOrgSettings(orgId: string): Promise<OrgSettings> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}`);
  }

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
  async updateOrgSettings(orgId: string, data: UpdateOrgRequest): Promise<OrgSettings> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}`, {
      method: 'PATCH',
      body: JSON.stringify(data),
    });
  }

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
  async deleteOrg(orgId: string, confirmation: DeleteOrgConfirmation): Promise<OrgDeletionJob> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}`, {
      method: 'DELETE',
      body: JSON.stringify(confirmation),
    });
  }

  /**
   * Reads the status of an in-flight or completed org-deletion saga job.
   *
   * @param orgId - Organization ID
   * @param jobId - Deletion job ID returned by {@link deleteOrg}
   * @returns The current deletion job status
   */
  async getOrgDeletionStatus(orgId: string, jobId: string): Promise<OrgDeletionJob> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/deletion/${encodeURIComponent(jobId)}`,
    );
  }

  // ===========================================================================
  // Org/People/Grants Configuration Fragment (Configuration-System Reform CFG5)
  // ===========================================================================

  /**
   * Reads the org/team `org` configuration fragment (roles/people/grants) for the
   * commercial org-fragment editor. Cookie-session + CSRF transport (a safe GET,
   * so no CSRF token is needed). Admin-gated + org-scoped server-side.
   *
   * @param orgId - Organization ID
   * @returns The `org` subtree plus its optimistic-concurrency `version`.
   */
  async getOrgConfigFragment(orgId: string): Promise<OrgConfigFragment> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/config/org-fragment`);
  }

  /**
   * Validates + writes the org/team `org` configuration fragment. The server
   * validates against the org schema, enforces optimistic concurrency via
   * `expectedVersion` (a mismatch is rejected 409 Conflict), pins the `org.*`
   * keys at the org/team layer, records `updatedBy`, and audits the edit.
   *
   * @param orgId - Organization ID
   * @param body - The desired `org` subtree + the version last read.
   * @returns The persisted fragment (bumped `version`).
   */
  async putOrgConfigFragment(
    orgId: string,
    body: PutOrgConfigFragmentRequest,
  ): Promise<OrgConfigFragment> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/config/org-fragment`, {
      method: 'PUT',
      body: JSON.stringify(body),
    });
  }

  // ===========================================================================
  // Team Management Operations (M5)
  // ===========================================================================
  //
  // The M5 Team Management UI runs in the authenticated browser session, so all
  // of these calls use the cookie-session + CSRF transport (`requestWithCookies`)
  // — exactly like the M2 auth flows and M3 onboarding — rather than a bearer
  // token. The ambient `__Host-ah_session` cookie authenticates the request and
  // the JS-readable `__Host-ah_csrf` mirror cookie is echoed as `X-CSRF-Token`
  // on every mutating verb. The browser never holds a long-lived bearer token.
  //
  // Paths and verbs mirror the M4 backend router
  // (`platform/crates/ah-platform-api/src/lib.rs::team_router`):
  //   GET    /orgs/:orgId/members
  //   PATCH  /orgs/:orgId/members/:userId            (change role)
  //   DELETE /orgs/:orgId/members/:userId            (remove member)
  //   GET    /orgs/:orgId/team/invitations           (list pending)
  //   POST   /orgs/:orgId/team/invitations           (send invitation)
  //   DELETE /orgs/:orgId/team/invitations/:inviteId (revoke)

  /**
   * Lists members of an organization.
   *
   * @param orgId - Organization ID
   * @returns Array of organization members
   */
  async listMembers(orgId: string): Promise<OrgMember[]> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/members`);
  }

  /**
   * Changes a member's role in an organization (admins/owners only — the backend
   * enforces RBAC; non-admin callers receive `403`).
   *
   * @param orgId - Organization ID
   * @param userId - User ID of the member to update
   * @param data - New role assignment
   * @returns Updated member record
   */
  async changeMemberRole(
    orgId: string,
    userId: string,
    data: ChangeRoleRequest,
  ): Promise<OrgMember> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/members/${encodeURIComponent(userId)}`,
      {
        method: 'PATCH',
        body: JSON.stringify(data),
      },
    );
  }

  /**
   * Removes a member from an organization (admins/owners only).
   *
   * @param orgId - Organization ID
   * @param userId - User ID of the member to remove
   */
  async removeMember(orgId: string, userId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/members/${encodeURIComponent(userId)}`,
      {
        method: 'DELETE',
      },
    );
  }

  /**
   * Lists pending (un-accepted, un-expired) invitations for an organization.
   *
   * @param orgId - Organization ID
   * @returns Array of pending invitations
   */
  async listInvitations(orgId: string): Promise<Invitation[]> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/team/invitations`);
  }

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
  async sendInvitation(orgId: string, data: SendInvitationRequest): Promise<Invitation> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/team/invitations`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Invites a NEW person by email directly onto a first-class team: they are
   * invited to the org and, on accept, become BOTH an org member AND a member of
   * `teamId` in one flow. Convenience wrapper over {@link sendInvitation} that
   * fills in the `teamId`/`teamRole` fields; it posts the SAME
   * `/orgs/:orgId/team/invitations` endpoint.
   *
   * The backend validates that `teamId` exists and belongs to `orgId` (else
   * 404) and that `teamRole` is one of `team_admin | member | viewer`
   * (defaulting to `member`).
   *
   * @param orgId - Organization ID
   * @param teamId - First-class team the invitee should also join on accept
   * @param data - Invitation details (email, org `role`, optional team `role`)
   * @returns Created invitation (includes the raw single-use accept token)
   */
  async inviteToTeam(
    orgId: string,
    teamId: string,
    data: { email: string; role: string; teamRole?: string },
  ): Promise<Invitation> {
    return this.sendInvitation(orgId, {
      email: data.email,
      role: data.role,
      teamId,
      // Only forward `teamRole` when the caller set one — under
      // `exactOptionalPropertyTypes` an explicit `undefined` is not assignable to
      // the optional `teamRole?: string` field (the server defaults it to
      // `member` when absent).
      ...(data.teamRole !== undefined ? { teamRole: data.teamRole } : {}),
    });
  }

  /**
   * Revokes a pending invitation (admins/owners only).
   *
   * @param orgId - Organization ID
   * @param invitationId - Invitation ID to revoke
   */
  async revokeInvitation(orgId: string, invitationId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/team/invitations/${encodeURIComponent(invitationId)}`,
      {
        method: 'DELETE',
      },
    );
  }

  // ===========================================================================
  // First-class TEAM management (Org-Team OT7)
  // ===========================================================================
  //
  // The commercial-WebUI team manager over the first-class `teams` entity. All
  // calls use the same cookie-session + CSRF transport as the M5 org-member
  // flows above. Paths/verbs mirror the platform `team_management_router`:
  //   GET    /orgs/:orgId/teams
  //   POST   /orgs/:orgId/teams
  //   PATCH  /orgs/:orgId/teams/:teamId
  //   DELETE /orgs/:orgId/teams/:teamId
  //   GET    /orgs/:orgId/teams/:teamId/members
  //   POST   /orgs/:orgId/teams/:teamId/members
  //   PATCH  /orgs/:orgId/teams/:teamId/members/:userId
  //   DELETE /orgs/:orgId/teams/:teamId/members/:userId
  //   PATCH  /orgs/:orgId/workspaces/:workspaceId/team
  //   POST   /orgs/:orgId/teams/:teamId/executors/:executorId
  //   DELETE /orgs/:orgId/teams/:teamId/executors/:executorId
  // All are org-admin-gated server-side; a non-admin caller receives `403`.

  /** Lists the org's active teams (+ live member counts). */
  async listTeams(orgId: string): Promise<Team[]> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/teams`);
  }

  /** Creates a team in the org. */
  async createTeam(orgId: string, data: CreateTeamRequest): Promise<Team> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/teams`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /** Renames a team. */
  async renameTeam(orgId: string, teamId: string, data: RenameTeamRequest): Promise<Team> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}`,
      { method: 'PATCH', body: JSON.stringify(data) },
    );
  }

  /** Soft-deletes a team (its resources fall back to org-level). */
  async deleteTeam(orgId: string, teamId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}`,
      { method: 'DELETE' },
    );
  }

  /** Lists a team's members (with team roles). */
  async listTeamMembers(orgId: string, teamId: string): Promise<TeamMemberRecord[]> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}/members`,
    );
  }

  /** Adds (or reactivates) a team member with a team role. */
  async addTeamMember(
    orgId: string,
    teamId: string,
    data: AddTeamMemberRequest,
  ): Promise<TeamMemberRecord> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}/members`,
      { method: 'POST', body: JSON.stringify(data) },
    );
  }

  /** Changes a team member's team role. */
  async changeTeamMemberRole(
    orgId: string,
    teamId: string,
    userId: string,
    data: ChangeTeamRoleRequest,
  ): Promise<TeamMemberRecord> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}/members/${encodeURIComponent(userId)}`,
      { method: 'PATCH', body: JSON.stringify(data) },
    );
  }

  /** Removes a team member (soft delete). */
  async removeTeamMember(orgId: string, teamId: string, userId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}/members/${encodeURIComponent(userId)}`,
      { method: 'DELETE' },
    );
  }

  /**
   * Lists the org's workspaces with their OT1 `teamId` sub-scope (READ twin of
   * {@link moveWorkspace}). Feeds the team-management UI's real assignment view:
   * a `null` `teamId` means org-level, otherwise the workspace belongs to that
   * team. Platform-only; cookie-session + admin-gated.
   */
  async listOrgWorkspaces(orgId: string): Promise<OrgWorkspace[]> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/workspaces`);
  }

  /**
   * Lists the executors that reach a team, tagged with `scope` (READ twin of
   * {@link enrollTeamExecutor}/{@link revokeTeamExecutor}). `scope = "team"` is
   * enrolled specifically for this team; `scope = "org"` is org-enrolled (shared
   * with every team). Platform-only; cookie-session + admin-gated.
   */
  async listTeamExecutors(orgId: string, teamId: string): Promise<TeamExecutor[]> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}/executors`,
    );
  }

  /** Moves a workspace between teams (or to org-level with a `null` `teamId`). */
  async moveWorkspace(
    orgId: string,
    workspaceId: string,
    data: MoveWorkspaceRequest,
  ): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/workspaces/${encodeURIComponent(workspaceId)}/team`,
      { method: 'PATCH', body: JSON.stringify(data) },
    );
  }

  /** Enrolls (authorizes) an executor to serve a team (OT5). */
  async enrollTeamExecutor(orgId: string, teamId: string, executorId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}/executors/${encodeURIComponent(executorId)}`,
      { method: 'POST' },
    );
  }

  /** Revokes an executor's team enrollment. */
  async revokeTeamExecutor(orgId: string, teamId: string, executorId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/teams/${encodeURIComponent(teamId)}/executors/${encodeURIComponent(executorId)}`,
      { method: 'DELETE' },
    );
  }

  /**
   * Fetches the signed-in user's profile + team memberships (OT7). Feeds the
   * WebUI team switcher; the `teams` array spans every org the user has a team in.
   */
  async getMe(): Promise<MeResponse> {
    return this.requestWithCookies('/user/me');
  }

  // ===========================================================================
  // Subscription & Billing Operations (M7)
  //
  // The web dashboard's subscription & plan UI talks to the standalone
  // `ah-billing` service (M6) THROUGH the access-point proxy, which forwards
  // `/api/v1/orgs/:orgId/subscription*` and `/api/v1/orgs/:orgId/payment-methods*`
  // to ah-billing. Because these are browser-originated calls, every one uses the
  // cookie-session + CSRF transport (`requestWithCookies`) — the `__Host-`
  // session cookie rides along on the credentialed request and the JS-readable
  // `__Host-ah_csrf` mirror cookie is echoed as `X-CSRF-Token` on mutations —
  // exactly like the M2 auth flows and the M5 team calls. Browser JS never holds
  // a bearer token. Path segments are `encodeURIComponent`-escaped.
  // ===========================================================================

  /**
   * Lists the subscribable plans advertised by the billing service. Drives the
   * plan-comparison feature matrix + pricing so the UI never hard-codes prices.
   *
   * @param orgId - Organization ID (plan availability can be org-scoped)
   * @returns Array of plans in display order
   */
  async listPlans(orgId: string): Promise<PlanInfo[]> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/subscription/plans`);
  }

  /**
   * Gets the current subscription for an organization.
   *
   * @param orgId - Organization ID
   * @returns Current subscription information
   */
  async getSubscription(orgId: string): Promise<SubscriptionInfo> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/subscription`);
  }

  /**
   * Creates a Stripe Checkout session for upgrading to a paid plan. The caller
   * redirects the browser to the returned URL; on completion Stripe redirects
   * back and the subscription state is reconciled via webhook by ah-billing.
   *
   * @param orgId - Organization ID
   * @param plan - Target plan tier (e.g., 'team')
   * @returns Checkout session URL and ID
   */
  async createCheckoutSession(orgId: string, plan: string): Promise<CheckoutSessionResponse> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/subscription/checkout`, {
      method: 'POST',
      body: JSON.stringify({ plan }),
    });
  }

  /**
   * Changes the plan of an existing paid subscription in place (upgrade or
   * downgrade between paid tiers), without a new checkout. ah-billing applies the
   * change with proration and returns the updated subscription.
   *
   * @param orgId - Organization ID
   * @param plan - Target plan tier
   * @returns Updated subscription information
   */
  async changePlan(orgId: string, plan: string): Promise<SubscriptionInfo> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/subscription`, {
      method: 'PATCH',
      body: JSON.stringify({ plan }),
    });
  }

  /**
   * Cancels the current subscription at the end of the billing period.
   *
   * @param orgId - Organization ID
   */
  async cancelSubscription(orgId: string): Promise<void> {
    await this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/subscription`, {
      method: 'DELETE',
    });
  }

  /**
   * Lists saved payment methods for an organization.
   *
   * @param orgId - Organization ID
   * @returns Array of payment methods
   */
  async listPaymentMethods(orgId: string): Promise<PaymentMethod[]> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/payment-methods`);
  }

  /**
   * Creates a Stripe Customer Portal session for managing billing.
   *
   * @param orgId - Organization ID
   * @returns Portal session URL
   */
  async createPortalSession(orgId: string): Promise<PortalSessionResponse> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/subscription/portal`, {
      method: 'POST',
    });
  }

  // ===========================================================================
  // Billing & Invoice Operations (M8)
  // ===========================================================================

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
  async listInvoices(
    orgId: string,
    params?: { limit?: number; offset?: number; startDate?: string; endDate?: string },
  ): Promise<Invoice[]> {
    const searchParams = new URLSearchParams();
    if (params?.limit) searchParams.set('limit', params.limit.toString());
    if (params?.offset) searchParams.set('offset', params.offset.toString());
    if (params?.startDate) searchParams.set('startDate', params.startDate);
    if (params?.endDate) searchParams.set('endDate', params.endDate);

    const query = searchParams.toString();
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/invoices${query ? `?${query}` : ''}`,
    );
  }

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
  getInvoicePdfUrl(orgId: string, invoiceId: string): string {
    return this.activeTeamUrl(
      `${this.baseUrl}/orgs/${encodeURIComponent(orgId)}/invoices/${encodeURIComponent(invoiceId)}/pdf`,
    );
  }

  /**
   * Gets the billing period summary for an organization.
   *
   * Like {@link listInvoices}, this read goes over the cookie-session + CSRF
   * transport so the dashboard never relies on a bearer token for billing data.
   *
   * @param orgId - Organization ID
   * @returns Current billing period summary with estimated charges
   */
  async getBillingPeriodSummary(orgId: string): Promise<BillingPeriodSummary> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/billing/summary`);
  }

  /**
   * Begins adding a new payment method. ah-billing creates a Stripe SetupIntent
   * and returns its client secret; the browser then confirms the card with
   * Stripe.js (Stripe Elements) so the raw PAN never reaches our servers. Uses
   * the cookie-session + CSRF transport like the rest of the billing surface.
   *
   * @param orgId - Organization ID
   * @returns SetupIntent client secret for Stripe.js confirmation
   */
  async addPaymentMethod(orgId: string): Promise<SetupIntentResponse> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/payment-methods`, {
      method: 'POST',
    });
  }

  /**
   * Removes a saved payment method.
   *
   * @param orgId - Organization ID
   * @param paymentMethodId - Payment method ID to remove
   */
  async removePaymentMethod(orgId: string, paymentMethodId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/payment-methods/${encodeURIComponent(paymentMethodId)}`,
      {
        method: 'DELETE',
      },
    );
  }

  /**
   * Sets a payment method as the default for an organization.
   *
   * @param orgId - Organization ID
   * @param paymentMethodId - Payment method ID to set as default
   */
  async setDefaultPaymentMethod(orgId: string, paymentMethodId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/payment-methods/${encodeURIComponent(paymentMethodId)}/default`,
      {
        method: 'PUT',
      },
    );
  }

  // ===========================================================================
  // Usage Dashboard Operations (M9)
  // ===========================================================================
  //
  // The M9 Enhanced Usage Dashboard runs in the authenticated browser session, so
  // these reads go over the cookie-session + CSRF transport (`requestWithCookies`)
  // — exactly like the M5 team and M8 billing reads — rather than a bearer token.
  // The ambient `__Host-ah_session` cookie authenticates the request; browser JS
  // never holds a long-lived bearer token for usage data.
  //
  // Paths mirror the platform usage router
  // (`platform/crates/ah-platform-api/src/lib.rs::usage_router`):
  //   GET /orgs/:orgId/usage/seats
  //   GET /orgs/:orgId/usage/executors
  //   GET /orgs/:orgId/usage/export   (text/csv)

  /**
   * Gets seat usage data for an organization over time.
   *
   * @param orgId - Organization ID
   * @param params - Optional query parameters (`days` trailing window)
   * @returns Seat usage time series and current/limit counts
   */
  async getSeatUsage(orgId: string, params?: { days?: number }): Promise<SeatUsageData> {
    const searchParams = new URLSearchParams();
    if (params?.days) searchParams.set('days', params.days.toString());

    const query = searchParams.toString();
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/usage/seats${query ? `?${query}` : ''}`,
    );
  }

  /**
   * Gets executor usage data for an organization over time.
   *
   * @param orgId - Organization ID
   * @param params - Optional query parameters (`days` trailing window)
   * @returns Executor usage time series and per-machine-class breakdown
   */
  async getExecutorUsage(orgId: string, params?: { days?: number }): Promise<ExecutorUsageData> {
    const searchParams = new URLSearchParams();
    if (params?.days) searchParams.set('days', params.days.toString());

    const query = searchParams.toString();
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/usage/executors${query ? `?${query}` : ''}`,
    );
  }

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
  getUsageExportUrl(orgId: string, params: UsageExportParams): string {
    const searchParams = new URLSearchParams();
    searchParams.set('startDate', params.startDate);
    searchParams.set('endDate', params.endDate);
    searchParams.set('format', params.format);
    return this.activeTeamUrl(
      `${this.baseUrl}/orgs/${encodeURIComponent(orgId)}/usage/export?${searchParams.toString()}`,
    );
  }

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
  async exportUsage(orgId: string, params: UsageExportParams): Promise<Blob> {
    const url = this.getUsageExportUrl(orgId, params);

    // Cookie-session raw fetch: include credentials so the session cookie rides
    // along; the CSV endpoint is a safe GET so no CSRF header is required.
    const response = await this.fetchUrl(url);

    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }

    return response.blob();
  }

  // ===========================================================================
  // Managed Executor Operations (M11)
  // ===========================================================================
  //
  // The M11 Managed Executor UI runs in the authenticated browser session, so
  // every call uses the cookie-session + CSRF transport (`requestWithCookies`)
  // — the `__Host-` session cookie carries identity and the mutating verbs
  // attach the `X-CSRF-Token` mirror — exactly like the M7/M8/M9 dashboards.
  // Browser JS never holds a bearer token for these reads or actions.

  /**
   * Lists available machine classes for provisioning executors.
   *
   * @returns Array of machine classes
   */
  async listMachineClasses(): Promise<MachineClass[]> {
    return this.requestWithCookies('/catalog/machine-classes');
  }

  /** Mint a short-lived single-use token for an operator-owned executor. */
  async mintByoExecutorToken(
    data: MintByoExecutorTokenRequest,
  ): Promise<MintByoExecutorTokenResponse> {
    return this.requestWithCookies('/executors/bootstrap-token', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Lists managed executors for an organization.
   *
   * @param orgId - Organization ID
   * @returns Array of managed executors
   */
  async listExecutors(orgId: string): Promise<ManagedExecutor[]> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/executors`);
  }

  /**
   * Provisions a new managed executor.
   *
   * @param orgId - Organization ID
   * @param data - Provision request data
   * @returns Created managed executor
   */
  async provisionExecutor(orgId: string, data: ProvisionExecutorRequest): Promise<ManagedExecutor> {
    return this.requestWithCookies(`/orgs/${encodeURIComponent(orgId)}/executors`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Stops a running managed executor.
   *
   * @param orgId - Organization ID
   * @param executorId - Executor ID
   */
  async stopExecutor(orgId: string, executorId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/executors/${encodeURIComponent(executorId)}/stop`,
      { method: 'POST' },
    );
  }

  /**
   * Starts a stopped managed executor.
   *
   * @param orgId - Organization ID
   * @param executorId - Executor ID
   */
  async startExecutor(orgId: string, executorId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/executors/${encodeURIComponent(executorId)}/start`,
      { method: 'POST' },
    );
  }

  /**
   * Terminates a managed executor permanently.
   *
   * @param orgId - Organization ID
   * @param executorId - Executor ID
   */
  async terminateExecutor(orgId: string, executorId: string): Promise<void> {
    await this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/executors/${encodeURIComponent(executorId)}`,
      { method: 'DELETE' },
    );
  }

  // ===========================================================================
  // Executor Operations (origin/main)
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
   * Lists the local daemon's connected servers (Self-Hosted-Fleet M14): the
   * fleet targets a new task may name. Empty on a server connected to no
   * other.
   */
  async listFleetServers(): Promise<FleetServersResponse> {
    return this.request('/fleet/servers');
  }

  /**
   * Returns aggregated inference capacity by provider type and cloud-fit
   * execution target assessments for the New Conversation Capacity Dashboard
   * (`GET /api/v1/fleet/home-capacity`, HOME-50).
   */
  async getHomeCapacity(): Promise<HomeCapacitySnapshot> {
    return this.request('/fleet/home-capacity');
  }

  /**
   * Returns per-session CoW storage delta, CPU time, peak RAM, and CPU/RAM
   * weight-shape distributions (`GET /api/v1/sessions/{id}/resource-metrics`, HOME-53).
   */
  async getSessionResourceMetrics(sessionId: string): Promise<TaskResourceMetrics> {
    return this.request(`/sessions/${encodeURIComponent(sessionId)}/resource-metrics`);
  }

  /**
   * Lists the executors of the connected server `name`, read by the local
   * daemon over its connection (Self-Hosted-Fleet M14).
   */
  async listFleetServerExecutors(name: string): Promise<FleetExecutorsResponse> {
    return this.request(`/fleet/servers/${encodeURIComponent(name)}/executors`);
  }

  /**
   * Lists the executors registered with this server (`GET /api/v1/executors`,
   * the host registry's view; `crates/ah-rest-server/src/handlers/capabilities.rs`,
   * `list_executors`). The session search box completes `host:` from their ids.
   * A caller the server does not entitle to enumerate the fleet gets an error
   * (403), not an empty list.
   */
  async listRegisteredExecutors(): Promise<FleetExecutorsResponse> {
    return this.request('/executors');
  }

  /**
   * Searches the sessions the server holds (`GET /api/v1/search/sessions`,
   * `specs/Federated-Session-Search.md` §3.3 and §5; milestone FSA5). `q` is
   * the query text as typed in the session-search language
   * (`specs/Hub-Synced-Session-Search.md`, HSS2); the server parses it.
   *
   * @param params - The query and the hit limit
   * @param signal - Aborts the request (a newer query supersedes it)
   */
  async searchSessions(
    params: SessionSearchParams,
    signal?: AbortSignal,
  ): Promise<SessionSearchResponse> {
    const searchParams = new URLSearchParams({ q: params.q });
    if (params.limit !== undefined) searchParams.set('limit', String(params.limit));
    if (params.agent) searchParams.set('agent', params.agent);
    return this.request(`/search/sessions?${searchParams.toString()}`, signal ? { signal } : {});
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
  // Feedback Operations (Human-in-the-Loop)
  // ===========================================================================

  /**
   * Lists feedback requests for a session.
   *
   * @param sessionId - Session ID
   * @returns Feedback requests and pending count
   */
  async listFeedbackRequests(sessionId: string): Promise<FeedbackListResponse> {
    return this.request(`/sessions/${sessionId}/feedback`);
  }

  /**
   * Responds to a feedback request (session-scoped).
   *
   * @param sessionId - Session ID
   * @param requestId - Feedback request ID
   * @param data - Response data
   */
  async respondToSessionFeedback(
    sessionId: string,
    requestId: string,
    data: FeedbackResponse,
  ): Promise<void> {
    await this.request(`/sessions/${sessionId}/feedback/${requestId}/respond`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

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
   * `specs/Agent-Question-Automation.md` §"Human Fallback"; the inline
   * AGENT QUESTION card and the Input-Required inbox both call this method.
   *
   * @param sessionId - Session ID the question is parked on
   * @param requestId - The originating request id (`SessionAgentQuestionEvent.request`)
   * @param answer - The per-kind answer payload
   * @throws AnswerNotAcceptedError when the server answers `accepted: false`
   *   (its `message` and `reason` are on the error)
   */
  async answerQuestion(
    sessionId: string,
    requestId: string,
    answer: AgentQuestionAnswer,
  ): Promise<void> {
    const body = await this.request<unknown>(
      `/sessions/${sessionId}/feedback/${requestId}/respond`,
      {
        method: 'POST',
        body: JSON.stringify({ response: answer } satisfies RespondToFeedbackRequest),
      },
    );
    // A 200 that says `accepted: false` delivered nothing (a native TUI
    // session whose recorder could not take the answer, a question no longer
    // held): it is a failure carrying the server's reason, never a success.
    assertDeliveryAccepted(body);
  }

  /**
   * Gets the number of pending feedback requests for a session.
   *
   * @param sessionId - Session ID
   * @returns Number of pending feedback requests
   */
  async getPendingFeedbackCount(sessionId: string): Promise<number> {
    const result = await this.request<{ count: number }>(
      `/sessions/${sessionId}/feedback/pending-count`,
    );
    return result.count;
  }

  // ===========================================================================
  // Feedback Operations (REST API - Task-scoped)
  // ===========================================================================

  /**
   * Creates a feedback request for a task.
   *
   * @param taskId - Task ID
   * @param request - Feedback request data
   * @returns Created feedback request metadata
   */
  async createFeedback(
    taskId: string,
    request: CreateFeedbackRequest,
  ): Promise<CreateFeedbackResponse> {
    return this.request(`/tasks/${taskId}/feedback`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Lists feedback requests for a task.
   *
   * @param taskId - Task ID
   * @param params - Optional filter parameters
   * @returns Feedback list response
   */
  async listFeedback(
    taskId: string,
    params?: {
      status?: string;
      type?: string;
      sessionId?: string;
      /** Only the requests carrying this tag (AFB-REQ8). */
      tag?: string;
      limit?: number;
      offset?: number;
    },
  ): Promise<FeedbackListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.status) searchParams.set('status', params.status);
    if (params?.type) searchParams.set('type', params.type);
    if (params?.sessionId) searchParams.set('sessionId', params.sessionId);
    if (params?.tag) searchParams.set('tag', params.tag);
    if (params?.limit) searchParams.set('limit', params.limit.toString());
    if (params?.offset) searchParams.set('offset', params.offset.toString());

    const query = searchParams.toString();
    return this.request(`/tasks/${taskId}/feedback${query ? `?${query}` : ''}`);
  }

  /**
   * Gets one task-scoped feedback request.
   *
   * @param taskId - Task ID
   * @param feedbackId - Feedback request ID
   * @returns Feedback request details
   */
  async getFeedback(taskId: string, feedbackId: string): Promise<FeedbackResponseItem> {
    return this.request(`/tasks/${taskId}/feedback/${feedbackId}`);
  }

  /**
   * Responds to a feedback request (task-scoped).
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
    const body = await this.request<RespondToFeedbackResponse>(
      `/tasks/${taskId}/feedback/${feedbackId}/respond`,
      {
        method: 'POST',
        body: JSON.stringify(request),
      },
    );
    // `accepted: false` is a refusal with the server's reason (see answerQuestion).
    assertDeliveryAccepted(body);
    return body;
  }

  /**
   * Changes a feedback request's tags at any time, whatever its status
   * (`PATCH /api/v1/tasks/{taskId}/feedback/{feedbackId}/tags`;
   * specs/Agent-Feedback.md § Tags, AFB-REQ8).
   */
  async updateFeedbackTags(
    taskId: string,
    feedbackId: string,
    change: FeedbackTagsChange,
  ): Promise<FeedbackTagsResponse> {
    return this.request(
      `/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}/tags`,
      { method: 'PATCH', body: JSON.stringify(change) },
    );
  }

  /**
   * Changes the tags of a feedback request a session raised, by the inbox
   * item's session and `requestId`
   * (`PATCH /api/v1/sessions/{sessionId}/feedback/{requestId}/tags`).
   */
  async updateSessionFeedbackTags(
    sessionId: string,
    requestId: string,
    change: FeedbackTagsChange,
  ): Promise<FeedbackTagsResponse> {
    return this.request(
      `/sessions/${encodeURIComponent(sessionId)}/feedback/${encodeURIComponent(requestId)}/tags`,
      { method: 'PATCH', body: JSON.stringify(change) },
    );
  }

  /**
   * Withdraws one feedback request.
   *
   * @param taskId - Task ID
   * @param feedbackId - Feedback request ID
   */
  async deleteFeedback(
    taskId: string,
    feedbackId: string,
  ): Promise<{ id: string; taskId: string; status: string; message?: string }> {
    return this.request(`/tasks/${taskId}/feedback/${feedbackId}`, {
      method: 'DELETE',
    });
  }

  /**
   * Lists files under a feedback content directory.
   */
  async listFeedbackContent(
    taskId: string,
    feedbackId: string,
  ): Promise<FeedbackContentListResponse> {
    return this.request(`/tasks/${taskId}/feedback/${feedbackId}/content`, {
      headers: { Accept: 'application/json' },
    });
  }

  /**
   * Uploads or replaces one feedback content file.
   */
  async putFeedbackContent(
    taskId: string,
    feedbackId: string,
    path: string,
    body: BodyInit,
    contentType = 'application/octet-stream',
  ): Promise<FeedbackContentPutResponse> {
    return this.request(
      `/tasks/${taskId}/feedback/${feedbackId}/content/${encodeRelativePath(path)}`,
      {
        method: 'PUT',
        headers: { 'Content-Type': contentType },
        body,
      },
    );
  }

  /**
   * Reads one feedback content file as a raw response.
   */
  async getFeedbackContent(taskId: string, feedbackId: string, path: string): Promise<Response> {
    return this.requestRaw(
      `/tasks/${taskId}/feedback/${feedbackId}/content/${encodeRelativePath(path)}`,
    );
  }

  /**
   * Deletes one feedback content file.
   */
  async deleteFeedbackContent(taskId: string, feedbackId: string, path: string): Promise<void> {
    await this.request(
      `/tasks/${taskId}/feedback/${feedbackId}/content/${encodeRelativePath(path)}`,
      {
        method: 'DELETE',
      },
    );
  }

  /**
   * Fetches the stable custom-form iframe helper script.
   */
  async getFeedbackClientScript(): Promise<string> {
    const response = await this.requestRaw('/feedback-client.js');
    return response.text();
  }

  // ===========================================================================
  // Workspace Operations
  // ===========================================================================

  /**
   * Lists the workspace catalog of the caller's team (`GET /api/v1/workspaces`).
   *
   * @returns The team's catalog workspaces with their enrollments
   */
  async listWorkspaces(): Promise<CatalogWorkspace[]> {
    return this.request('/workspaces');
  }

  /**
   * Reads one workspace of the caller's team (`GET /api/v1/workspaces/{id}`).
   *
   * @param id - Workspace identity (`ws_<ULID>`)
   * @returns The workspace with its enrollment
   */
  async getWorkspace(id: string): Promise<CatalogWorkspace> {
    return this.request(`/workspaces/${encodeURIComponent(id)}`);
  }

  /**
   * Creates an unenrolled workspace owned by the caller's team
   * (`POST /api/v1/workspaces`); the server mints its identity.
   *
   * @param data - Workspace creation request data
   * @returns The new workspace
   */
  async createWorkspace(data: CreateWorkspaceRequest): Promise<CatalogWorkspace> {
    return this.request('/workspaces', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Enrolls a workspace for the caller's team, registering its identity when
   * the catalog does not have it. Requires workspace-administration permission.
   *
   * @param id - Workspace identity (`ws_<ULID>`)
   * @param data - The accepted source and revision
   * @returns The enrolled workspace
   */
  async enrollWorkspace(id: string, data: EnrollWorkspaceRequest): Promise<CatalogWorkspace> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/enrollment`, {
      method: 'PUT',
      body: JSON.stringify(data),
    });
  }

  /**
   * Revokes a workspace's enrollment; the workspace and its history remain.
   *
   * @param id - Workspace identity (`ws_<ULID>`)
   * @returns The unenrolled workspace
   */
  async unenrollWorkspace(id: string): Promise<CatalogWorkspace> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/enrollment`, {
      method: 'DELETE',
    });
  }

  /**
   * Deletes a workspace of the caller's team from the catalog
   * (`DELETE /api/v1/workspaces/{id}`). Requires workspace-administration
   * permission; the tasks and sessions that referenced it remain.
   *
   * @param id - Workspace identity (`ws_<ULID>`)
   * @returns The deleted workspace, as it was
   */
  async deleteWorkspace(id: string): Promise<CatalogWorkspace> {
    return this.request(`/workspaces/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  /**
   * Fetches a workspace's Org-Chart & Heartbeat projection
   * (`GET /api/v1/workspaces/{id}/org-chart`): roles, people, escalation
   * chains, persistent agents, heartbeats and the spend circuit-breaker. Live
   * fields are absent when their source was not read (see `liveSources`).
   *
   * @param id - Workspace identity (`ws_<ULID>`)
   * @returns The projection
   */
  async getWorkspaceOrgChart(id: string): Promise<WorkspaceOrgChartResponse> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/org-chart`);
  }

  /**
   * The workspace index's counts (`GET /api/v1/workspaces/{id}/index`,
   * `specs/Workspace-Index.md`): live issues by status and outstanding AREQs.
   * `409` when the server does not host the workspace's checkout.
   *
   * @param id - Workspace identity (`ws_<ULID>`)
   */
  async getWorkspaceIndex(id: string): Promise<WorkspaceIndexSummary> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/index`);
  }

  /** Every issue file of the workspace's checkout (`GET .../issues`). */
  async listWorkspaceIssues(id: string): Promise<WorkspaceIssueList> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/issues`);
  }

  /** One issue with its org source (`GET .../issues/{name}`). */
  async getWorkspaceIssue(id: string, name: string): Promise<WorkspaceIssueDetail> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/issues/${encodeURIComponent(name)}`);
  }

  /** Every AREQ card of the workspace's checkout (`GET .../areqs`). */
  async listWorkspaceAreqs(id: string): Promise<WorkspaceAreqList> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/areqs`);
  }

  /** One AREQ with its card text and spec section (`GET .../areqs/{areqId}`). */
  async getWorkspaceAreq(id: string, areqId: string): Promise<WorkspaceAreqDetail> {
    return this.request(
      `/workspaces/${encodeURIComponent(id)}/areqs/${encodeURIComponent(areqId)}`,
    );
  }

  /**
   * Lists the installed and built-in Workspace Templates
   * (`GET /api/v1/extensions?category=workspace-template`).
   *
   * @returns The template catalog and any unreadable-manifest problems
   */
  async listWorkspaceTemplates(): Promise<WorkspaceTemplateCatalogResponse> {
    return this.request('/extensions?category=workspace-template');
  }

  /**
   * Lists the installed and built-in Department SaaS Connectors
   * (`GET /api/v1/extensions?category=saas-connector`) with their connector
   * policy summary. It carries no credential status.
   *
   * @returns The connector catalog and any unreadable-manifest problems
   */
  async listSaasConnectors(): Promise<ConnectorCatalogResponse> {
    return this.request('/extensions?category=saas-connector');
  }

  /**
   * Lists the installed and built-in Department Presets
   * (`GET /api/v1/extensions?category=department-preset`) with their members.
   *
   * @returns The preset catalog and any unreadable-manifest problems
   */
  async listDepartmentPresets(): Promise<ConnectorCatalogResponse> {
    return this.request('/extensions?category=department-preset');
  }

  /**
   * Reads the state of each credential an Extension declares in the
   * server's device vault (`GET /api/v1/extensions/{name}/credential-status`),
   * the session's and then the executor's, each with its `role`: sealed,
   * missing, ambiguous or unknown, with the OAuth expiry and the intersected
   * egress hosts. The answer is returned as sent: an older server's entries
   * carry no `role`, which a reader takes as `session`. Never carries a
   * secret or token. A multi-tenant server, or one with no device vault,
   * answers 404.
   *
   * @param name - The Extension name
   * @returns The declared credentials' states
   */
  async getExtensionCredentialStatus(name: string): Promise<ExtensionCredentialStatusResponse> {
    return this.request(`/extensions/${encodeURIComponent(name)}/credential-status`);
  }

  /**
   * Lists write-gated connector tool proposals, oldest first
   * (`GET /api/v1/proposals`). Served by single-user servers only; a
   * multi-tenant server answers 404.
   *
   * @param query - Optional department and status filters
   * @returns The matching proposals
   */
  async listConnectorProposals(
    query: ConnectorProposalListQuery = {},
  ): Promise<ConnectorProposalListResponse> {
    const params = new URLSearchParams();
    if (query.department) params.set('department', query.department);
    if (query.status) params.set('status', query.status);
    const suffix = params.toString();
    return this.request(suffix ? `/proposals?${suffix}` : '/proposals');
  }

  /**
   * One write-gated connector tool proposal (`GET /api/v1/proposals/{id}`).
   *
   * @param id - The proposal id (`prop_<ULID>`)
   * @returns The proposal
   */
  async getConnectorProposal(id: string): Promise<ConnectorProposal> {
    return this.request(`/proposals/${encodeURIComponent(id)}`);
  }

  /**
   * Approves a held write-gated tool call, which runs it once
   * (`POST /api/v1/proposals/{id}/approve`). Answers the updated proposal,
   * whose `execution` says whether the effect ran.
   *
   * On a single-user server the WebUI decides as the local owner (operator
   * decision Q, `specs/Department-SaaS-Connectors.md` § Approval Proposals):
   * in the Electron app with the GUI token the app adds, and in a plain
   * browser with its session cookie, which the server accepts only with
   * `Sec-Fetch-Site: same-origin` (the browser adds it) and
   * `X-AH-Requested-With: webui`, which this call sends (the SDS5 CSRF rule).
   * A refusal throws `ApiClientError`: 403 (no accepted credential, such as
   * an expired session, or over the approver's spend envelope and
   * escalated), 404
   * (no such proposal, or a multi-tenant server), 409 (already decided) and
   * 422 (no integration action is registered for the tool).
   *
   * @param id - The proposal id (`prop_<ULID>`)
   * @param request - An optional note
   * @returns The proposal after the decision
   */
  async approveConnectorProposal(
    id: string,
    request: ConnectorProposalDecideRequest = {},
  ): Promise<ConnectorProposal> {
    return this.decideConnectorProposal(id, 'approve', request);
  }

  /**
   * Rejects a held write-gated tool call, which then never runs
   * (`POST /api/v1/proposals/{id}/reject`). The feedback is the `note`, which
   * the server requires (400 when blank); it is recorded on the proposal and
   * appended to its artifact for the requesting agent. Credentials and
   * refusals as {@link approveConnectorProposal}.
   *
   * @param id - The proposal id (`prop_<ULID>`)
   * @param note - The feedback
   * @returns The rejected proposal
   */
  async rejectConnectorProposal(id: string, note: string): Promise<ConnectorProposal> {
    return this.decideConnectorProposal(id, 'reject', { note });
  }

  /**
   * `POST /api/v1/proposals/{id}/{verdict}`, with `X-AH-Requested-With: webui`
   * so the WebUI's session cookie may decide (see
   * {@link approveConnectorProposal}).
   */
  private async decideConnectorProposal(
    id: string,
    verdict: 'approve' | 'reject',
    request: ConnectorProposalDecideRequest,
  ): Promise<ConnectorProposal> {
    return this.request(`/proposals/${encodeURIComponent(id)}/${verdict}`, {
      method: 'POST',
      body: JSON.stringify(request),
      headers: { 'X-AH-Requested-With': 'webui' },
    });
  }

  /**
   * Applies a Workspace Template to a workspace the server hosts, or previews
   * the application with `dryRun`
   * (`POST /api/v1/workspaces/{id}/template`): the server-side
   * `ah workspace init --template`. Requires workspace-administration
   * permission on the workspace's team. A server that does not host the
   * workspace's checkout answers 409, and a refused template or override 422;
   * both throw and nothing was written.
   *
   * @param id - The workspace identity (`ws_<ULID>`)
   * @param data - The template, overrides, connectors and dry-run flag
   * @returns The plan and, unless a dry run, what was applied
   */
  async applyWorkspaceTemplate(
    id: string,
    data: ApplyWorkspaceTemplateRequest,
  ): Promise<ApplyWorkspaceTemplateResponse> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/template`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Previews a launch's execution contract
   * (`POST /api/v1/execution-profiles/preview`): the resolved fields with
   * their origins, the dependency closure and field-level diagnostics. Pure:
   * the server clones, runs, releases and creates nothing.
   *
   * @param data - The profile, overrides and inline launch to preview
   * @returns The preview
   */
  async previewExecutionProfile(
    data: ExecutionProfilePreviewRequest,
  ): Promise<ExecutionProfilePreview> {
    return this.request('/execution-profiles/preview', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Publishes a profile as an immutable revision of the caller's team
   * (`POST /api/v1/execution-profiles/{name}/publish`).
   *
   * @param name - The profile name
   * @param data - The workspace whose configuration scope it resolves in
   * @returns The stored revision (`created` false when it already existed)
   */
  async publishExecutionProfile(
    name: string,
    data: PublishExecutionProfileRequest = {},
  ): Promise<ExecutionProfileRevision> {
    return this.request(`/execution-profiles/${encodeURIComponent(name)}/publish`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Reads a published execution profile revision of the caller's team
   * (`GET /api/v1/execution-profile-revisions/{revision}`).
   *
   * @param revision - The revision (`sha256:…`)
   * @returns The revision
   */
  async getExecutionProfileRevision(revision: string): Promise<ExecutionProfileRevision> {
    return this.request(`/execution-profile-revisions/${encodeURIComponent(revision)}`);
  }

  /**
   * Reads the execution contract a task was admitted under
   * (`GET /api/v1/tasks/{id}/execution-contract`).
   *
   * @param taskId - The task id
   * @returns The admitted contract and its launch record
   */
  async getTaskExecutionContract(taskId: string): Promise<ExecutionContractRecord> {
    return this.request(`/tasks/${encodeURIComponent(taskId)}/execution-contract`);
  }

  /**
   * Reads the execution contract a session launches under — its own, or its
   * task's (`GET /api/v1/sessions/{id}/execution-contract`).
   *
   * @param sessionId - The session id
   * @returns The admitted contract and its launch record
   */
  async getSessionExecutionContract(sessionId: string): Promise<ExecutionContractRecord> {
    return this.request(`/sessions/${encodeURIComponent(sessionId)}/execution-contract`);
  }

  /**
   * Reads a binding's budget ledger (`GET /api/v1/binding-budgets/{binding}`):
   * its ceiling, what its tasks spent (child sessions included) and its
   * unfinished obligations.
   *
   * @param binding - `schedule:<id>` or `conversation:<channel-id>`
   */
  async getBindingBudget(binding: string): Promise<BindingLedger> {
    return this.request(`/binding-budgets/${encodeURIComponent(binding)}`);
  }

  /**
   * Sets (or tops up) a binding's lifetime spend ceiling
   * (`PUT /api/v1/binding-budgets/{binding}`).
   *
   * @param binding - `schedule:<id>` or `conversation:<channel-id>`
   * @param budget - The ceiling
   * @returns The ledger under the new ceiling
   */
  async putBindingBudget(binding: string, budget: PutBindingBudgetRequest): Promise<BindingLedger> {
    return this.request(`/binding-budgets/${encodeURIComponent(binding)}`, {
      method: 'PUT',
      body: JSON.stringify(budget),
    });
  }

  /**
   * Removes a binding's spend ceiling (`DELETE /api/v1/binding-budgets/{binding}`).
   *
   * @param binding - `schedule:<id>` or `conversation:<channel-id>`
   */
  async deleteBindingBudget(binding: string): Promise<void> {
    await this.request(`/binding-budgets/${encodeURIComponent(binding)}`, {
      method: 'DELETE',
    });
  }

  /**
   * Lists the organization's conversation dispatches
   * (`GET /api/v1/conversation-dispatches`), oldest first.
   *
   * @param state - Only dispatches in this state
   */
  async listConversationDispatches(
    state?: ConversationDispatchState,
  ): Promise<ConversationDispatchList> {
    const query = state ? `?state=${encodeURIComponent(state)}` : '';
    return this.request(`/conversation-dispatches${query}`);
  }

  /**
   * Approves or rejects a draft conversation reply
   * (`POST /api/v1/conversation-dispatches/{id}/approve|reject`).
   *
   * @param id - The dispatch (`cdp_…`)
   * @param decision - `approve` or `reject`
   */
  async decideConversationDispatch(
    id: string,
    decision: 'approve' | 'reject',
  ): Promise<ConversationDispatch> {
    return this.request(`/conversation-dispatches/${encodeURIComponent(id)}/${decision}`, {
      method: 'POST',
      body: '{}',
    });
  }

  /**
   * Reads a workspace of the caller's team and its DB workspace configuration
   * layer (`GET /api/v1/workspaces/{id}/configuration`).
   *
   * @param id - Workspace identity (`ws_<ULID>`)
   * @returns The workspace and the fragments of its DB workspace layer
   */
  async getWorkspaceConfiguration(id: string): Promise<WorkspaceConfiguration> {
    return this.request(`/workspaces/${encodeURIComponent(id)}/configuration`);
  }

  /**
   * Reads the database configuration a session resolves
   * (`GET /api/v1/sessions/{id}/configuration`).
   *
   * @param sessionId - Session id
   * @returns The merged document with each key's origin
   */
  async getSessionConfiguration(sessionId: string): Promise<SessionConfiguration> {
    return this.request(`/sessions/${encodeURIComponent(sessionId)}/configuration`);
  }

  /**
   * Switches the active workspace context.
   *
   * @param id - Workspace ID to switch to
   * @returns The activated workspace
   */
  async switchWorkspace(id: string): Promise<Workspace> {
    return this.request(`/workspaces/${id}/activate`, {
      method: 'POST',
    });
  }

  // ===========================================================================
  // Memory Operations
  // ===========================================================================

  /**
   * Lists memory files in a workspace's `.ah/memory/` directory.
   *
   * @param workspaceId - Workspace ID
   * @returns Array of memory files
   */
  async listMemoryFiles(workspaceId: string): Promise<MemoryFile[]> {
    return this.request(`/workspaces/${workspaceId}/memory`);
  }

  /**
   * Gets a specific memory file with its content.
   *
   * @param workspaceId - Workspace ID
   * @param path - Relative path within the memory directory
   * @returns Memory file with content
   */
  async getMemoryFile(workspaceId: string, path: string): Promise<MemoryFileContent> {
    const encodedPath = encodeURIComponent(path);
    return this.request(`/workspaces/${workspaceId}/memory/${encodedPath}`);
  }

  /**
   * Searches memory files using the Semantic Index.
   *
   * @param workspaceId - Workspace ID
   * @param query - Search query string
   * @returns Array of search results with snippets and scores
   */
  async searchMemory(workspaceId: string, query: string): Promise<MemorySearchResult[]> {
    const searchParams = new URLSearchParams();
    searchParams.set('q', query);
    return this.request(`/workspaces/${workspaceId}/memory/search?${searchParams.toString()}`);
  }

  // ===========================================================================
  // Semantic Search Operations
  // ===========================================================================

  /**
   * Searches the workspace index across specs, milestones, docs, and memory.
   *
   * @param query - Search query string
   * @param filters - Optional type filters
   * @returns Search response with results and total count
   */
  async searchIndex(query: string, filters?: { types?: string[] }): Promise<SearchResponse> {
    const searchParams = new URLSearchParams();
    searchParams.set('q', query);
    if (filters?.types?.length) {
      searchParams.set('types', filters.types.join(','));
    }
    return this.request(`/search?${searchParams.toString()}`);
  }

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
  // Admin Panel Operations (M12)
  // ===========================================================================

  /**
   * Lists all customer organizations for admin view.
   *
   * @param params - Optional filter parameters
   * @returns Array of admin customer records
   */
  async listAdminCustomers(params?: { plan?: string; search?: string }): Promise<AdminCustomer[]> {
    const searchParams = new URLSearchParams();
    if (params?.plan) searchParams.set('plan', params.plan);
    if (params?.search) searchParams.set('search', params.search);

    const query = searchParams.toString();
    return this.request(`/admin/customers${query ? `?${query}` : ''}`);
  }

  /**
   * Gets detailed information about a specific customer organization.
   *
   * @param orgId - Organization ID
   * @returns Detailed admin customer record with members, subscription, and invoices
   */
  async getAdminCustomerDetail(orgId: string): Promise<AdminCustomerDetail> {
    return this.request(`/admin/customers/${orgId}`);
  }

  /**
   * Lists the full executor fleet across all organizations.
   *
   * @returns Array of executor fleet items
   */
  async listAdminExecutorFleet(): Promise<AdminExecutorFleetItem[]> {
    return this.request('/admin/executors');
  }

  /**
   * Gets aggregate revenue metrics for the admin dashboard.
   *
   * @returns Revenue metrics including MRR, customer counts, and revenue split
   */
  async getRevenueMetrics(): Promise<RevenueMetrics> {
    return this.request('/admin/revenue');
  }

  // ===========================================================================
  // Milestone Operations
  // ===========================================================================

  /**
   * Gets the milestone tracker for a project.
   *
   * @param projectId - Project ID
   * @returns Milestone tracker with all milestones and progress
   */
  async getMilestoneTracker(projectId: string): Promise<MilestoneTracker> {
    return this.request(`/projects/${projectId}/milestones`);
  }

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

  /**
   * Lists task-management AgentHarborFS snapshots.
   */
  async listSnapshots(query?: ListSnapshotsQuery): Promise<ListSnapshotsResponse> {
    const params = new URLSearchParams();
    if (query?.workspacePath) {
      params.set('workspacePath', query.workspacePath);
    }
    if (query?.sessionId) {
      params.set('sessionId', query.sessionId);
    }
    if (query?.branchId) {
      params.set('branchId', query.branchId);
    }

    const suffix = params.toString();
    return this.request(`/snapshots${suffix ? `?${suffix}` : ''}`);
  }

  /**
   * Creates a task-management AgentHarborFS snapshot.
   */
  async createSnapshot(request: CreateSnapshotRequest): Promise<SnapshotMetadata> {
    return this.request('/snapshots', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Gets task-management AgentHarborFS snapshot metadata by local or content ID.
   */
  async getSnapshot(id: string): Promise<SnapshotMetadata> {
    return this.request(`/snapshots/${encodeURIComponent(id)}`);
  }

  /**
   * Deletes a task-management AgentHarborFS snapshot by local or content ID.
   */
  async deleteSnapshot(id: string): Promise<DeleteSnapshotResponse> {
    return this.request(`/snapshots/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  /**
   * Diffs a snapshot against another snapshot. The `against` snapshot is the `from` side.
   */
  async diffSnapshots(id: string, against: string): Promise<SnapshotDiffResponse> {
    const params = new URLSearchParams({ against });
    return this.request(`/snapshots/${encodeURIComponent(id)}/diff?${params.toString()}`);
  }

  /**
   * Lists task-management AgentHarborFS branches.
   */
  async listAgentHarborFsBranches(
    query?: ListAgentHarborFsBranchesQuery,
  ): Promise<ListAgentHarborFsBranchesResponse> {
    const params = new URLSearchParams();
    if (query?.workspacePath) {
      params.set('workspacePath', query.workspacePath);
    }
    if (query?.sessionId) {
      params.set('sessionId', query.sessionId);
    }

    const suffix = params.toString();
    return this.request(`/branches${suffix ? `?${suffix}` : ''}`);
  }

  /**
   * Creates a task-management AgentHarborFS branch from a snapshot.
   */
  async createAgentHarborFsBranch(
    request: CreateAgentHarborFsBranchRequest,
  ): Promise<AgentHarborFsBranchInfo> {
    return this.request('/branches', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Gets task-management AgentHarborFS branch metadata.
   */
  async getAgentHarborFsBranch(id: string): Promise<AgentHarborFsBranchInfo> {
    return this.request(`/branches/${encodeURIComponent(id)}`);
  }

  /**
   * Deletes task-management AgentHarborFS branch metadata.
   */
  async deleteAgentHarborFsBranch(id: string): Promise<DeleteAgentHarborFsBranchResponse> {
    return this.request(`/branches/${encodeURIComponent(id)}`, {
      method: 'DELETE',
    });
  }

  /**
   * Diffs a task-management AgentHarborFS branch from base snapshot to head snapshot.
   */
  async diffAgentHarborFsBranch(id: string): Promise<AgentHarborFsBranchDiffResponse> {
    return this.request(`/branches/${encodeURIComponent(id)}/diff`);
  }

  /**
   * Gets local materialization and lazy-fetch status for an AgentHarborFS branch.
   */
  async getAgentHarborFsBranchStatus(id: string): Promise<AgentHarborFsBranchStatusResponse> {
    return this.request(`/agentharborfs/branches/${encodeURIComponent(id)}/status`);
  }

  /**
   * Reads an AgentHarborFS CAS blob by content hash.
   */
  async readAgentHarborFsBlob(
    algorithm: string,
    hash: string,
    token?: string,
  ): Promise<AgentHarborFsBlobDocument> {
    const params = new URLSearchParams();
    if (token) {
      params.set('token', token);
    }
    const suffix = params.toString();
    const response = await this.fetchResponse(
      `/agentharborfs/blobs/${encodeURIComponent(algorithm)}/${encodeURIComponent(hash)}${suffix ? `?${suffix}` : ''}`,
    );
    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }

    const document: AgentHarborFsBlobDocument = {
      blob: await response.blob(),
      status: response.status,
      headers: response.headers,
    };
    const contentType = response.headers.get('content-type');
    if (contentType) document.contentType = contentType;
    const contentLength = parseOptionalInteger(response.headers.get('content-length'));
    if (contentLength !== undefined) document.contentLength = contentLength;
    const responseAlgorithm = response.headers.get('x-ah-agentharborfs-algorithm');
    if (responseAlgorithm) document.algorithm = responseAlgorithm;
    const responseHash = response.headers.get('x-ah-agentharborfs-hash');
    if (responseHash) document.hash = responseHash;
    return document;
  }

  /**
   * Reads the paginated AgentHarborFS manifest for a branch head.
   */
  async getAgentHarborFsBranchManifest(
    id: string,
    query?: AgentHarborFsManifestQuery,
  ): Promise<AgentHarborFsManifestResponse> {
    const params = agentHarborFsManifestQueryParams(query);
    const suffix = params.toString();
    return this.request(
      `/agentharborfs/branches/${encodeURIComponent(id)}/manifest${suffix ? `?${suffix}` : ''}`,
    );
  }

  /**
   * Reads the paginated AgentHarborFS manifest for an immutable snapshot.
   */
  async getAgentHarborFsSnapshotManifest(
    id: string,
    query?: AgentHarborFsManifestQuery,
  ): Promise<AgentHarborFsManifestResponse> {
    const params = agentHarborFsManifestQueryParams(query);
    const suffix = params.toString();
    return this.request(
      `/agentharborfs/snapshots/${encodeURIComponent(id)}/manifest${suffix ? `?${suffix}` : ''}`,
    );
  }

  /**
   * Downloads a branch-head snapshot-carrying AHR from the daemon.
   */
  async downloadAgentHarborFsBranchAhr(
    id: string,
    query?: AgentHarborFsAhrExportQuery,
  ): Promise<AgentHarborFsAhrDocument> {
    const params = agentHarborFsAhrExportQueryParams(query);
    const suffix = params.toString();
    return this.downloadAgentHarborFsAhr(
      `/agentharborfs/branches/${encodeURIComponent(id)}/ahr${suffix ? `?${suffix}` : ''}`,
    );
  }

  /**
   * Downloads a snapshot-carrying AHR from the daemon.
   */
  async downloadAgentHarborFsSnapshotAhr(
    id: string,
    query?: AgentHarborFsAhrExportQuery,
  ): Promise<AgentHarborFsAhrDocument> {
    const params = agentHarborFsAhrExportQueryParams(query);
    const suffix = params.toString();
    return this.downloadAgentHarborFsAhr(
      `/agentharborfs/snapshots/${encodeURIComponent(id)}/ahr${suffix ? `?${suffix}` : ''}`,
    );
  }

  private async downloadAgentHarborFsAhr(path: string): Promise<AgentHarborFsAhrDocument> {
    const response = await this.fetchResponse(path, {
      headers: { Accept: AHR_CONTENT_TYPE },
    });
    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }

    const document: AgentHarborFsAhrDocument = {
      blob: await response.blob(),
      status: response.status,
      headers: response.headers,
    };
    const contentType = response.headers.get('content-type');
    if (contentType) document.contentType = contentType;
    const contentLength = parseOptionalInteger(response.headers.get('content-length'));
    if (contentLength !== undefined) document.contentLength = contentLength;
    const etag = response.headers.get('etag');
    if (etag) document.etag = etag;
    const sourceKind = response.headers.get('x-ah-agentharborfs-source-kind');
    if (sourceKind) document.sourceKind = sourceKind;
    const sourceId = response.headers.get('x-ah-agentharborfs-source-id');
    if (sourceId) document.sourceId = sourceId;
    const snapshotId = response.headers.get('x-ah-agentharborfs-snapshot-id');
    if (snapshotId) document.snapshotId = snapshotId;
    const manifestHash = response.headers.get('x-ah-agentharborfs-manifest-hash');
    if (manifestHash) document.manifestHash = manifestHash;
    const includeSnapshot = response.headers.get('x-ah-agentharborfs-include-snapshot');
    if (includeSnapshot) document.includeSnapshot = includeSnapshot;
    const carriedBlobs = parseOptionalInteger(
      response.headers.get('x-ah-agentharborfs-carried-blobs'),
    );
    if (carriedBlobs !== undefined) document.carriedBlobs = carriedBlobs;
    const carriedBytes = parseOptionalInteger(
      response.headers.get('x-ah-agentharborfs-carried-bytes'),
    );
    if (carriedBytes !== undefined) document.carriedBytes = carriedBytes;
    return document;
  }

  /**
   * Prefetches blobs for an imported AgentHarborFS branch into the local CAS.
   */
  async prefetchAgentHarborFsBranch(
    id: string,
    request: AgentHarborFsPrefetchRequest,
  ): Promise<AgentHarborFsPrefetchResponse> {
    return this.request(`/agentharborfs/branches/${encodeURIComponent(id)}/prefetch`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Imports an AgentHarborFS branch or snapshot URL into a local read-only mount.
   */
  async createAgentHarborFsImport(
    request: CreateAgentHarborFsImportRequest,
  ): Promise<CreateAgentHarborFsImportResponse> {
    return this.request('/agentharborfs/imports', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Issues a short-lived public AgentHarborFS share URL for a branch or snapshot.
   */
  async createAgentHarborFsShare(
    request: CreateAgentHarborFsShareRequest,
  ): Promise<CreateAgentHarborFsShareResponse> {
    return this.request('/agentharborfs/share', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Revokes an AgentHarborFS share capability token by revocation ID.
   */
  async deleteAgentHarborFsShare(tokenId: string): Promise<DeleteAgentHarborFsShareResponse> {
    return this.request(`/agentharborfs/share/${encodeURIComponent(tokenId)}`, {
      method: 'DELETE',
    });
  }

  /**
   * Diffs a session through its AgentHarborFS snapshot anchors.
   */
  async diffSession(id: string): Promise<SessionDiffResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/diff`);
  }

  /**
   * Lists editor windows registered with the daemon focus broker.
   */
  async listEditorWindows(): Promise<EditorWindowListResponse> {
    return this.request('/editor/windows');
  }

  /**
   * Registers or refreshes one editor window's rooted branch path.
   */
  async registerEditorWindow(
    id: string,
    request: RegisterEditorWindowRequest,
  ): Promise<EditorWindowInfo> {
    return this.request(`/editor/windows/${encodeURIComponent(id)}`, {
      method: 'PUT',
      body: JSON.stringify(request),
    });
  }

  /**
   * Requests that a registered editor window focus itself.
   */
  async focusEditorWindow(id: string): Promise<EditorWindowFocusResponse> {
    return this.request(`/editor/windows/${encodeURIComponent(id)}/focus`, {
      method: 'POST',
      body: JSON.stringify({}),
    });
  }

  /**
   * Computes a branch change manifest for editor refresh without retargeting.
   */
  async sandboxDiff(id: string, from: string, to: string): Promise<SandboxRetargetResponse> {
    const params = new URLSearchParams({ from, to });
    return this.request(`/sessions/${encodeURIComponent(id)}/sandbox-diff?${params.toString()}`, {
      method: 'POST',
      body: JSON.stringify({}),
    });
  }

  /**
   * Calls the retired OS-level editor retarget endpoint.
   *
   * Current servers return 410 Gone. Editor integrations should use
   * sandboxDiff plus BranchFS provider operations.
   */
  async sandboxRetarget(
    id: string,
    request: SandboxRetargetRequest,
  ): Promise<SandboxRetargetResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/sandbox-retarget`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Stores raw dirty-buffer bytes in the task-scoped editor stash.
   */
  async stashSessionBuffer(
    id: string,
    editorPid: number,
    path: string,
    bytes: BodyInit,
  ): Promise<EditorStashResponse> {
    const params = new URLSearchParams({
      editor_pid: editorPid.toString(),
      path,
    });
    const response = await this.fetchResponse(
      `/sessions/${encodeURIComponent(id)}/stash?${params.toString()}`,
      {
        method: 'POST',
        headers: { 'Content-Type': 'application/octet-stream' },
        body: bytes,
      },
    );
    if (!response.ok) {
      throw await ApiClientError.fromResponse(response);
    }
    return (await response.json()) as EditorStashResponse;
  }

  /**
   * Reads raw dirty-buffer bytes from the editor stash for one OS editor PID.
   */
  async readStashedSessionBuffer(
    id: string,
    editorPid: number,
    path: string,
    range?: string,
  ): Promise<EditorStashDocument> {
    const params = new URLSearchParams({
      editor_pid: editorPid.toString(),
      path,
    });
    const headers: Record<string, string> = {};
    if (range) {
      headers['Range'] = range;
    }
    const response = await this.fetchResponse(
      `/sessions/${encodeURIComponent(id)}/stash?${params.toString()}`,
      { headers },
    );
    if (!response.ok && response.status !== 416) {
      throw await ApiClientError.fromResponse(response);
    }

    const document: EditorStashDocument = {
      blob: await response.blob(),
      status: response.status,
      headers: response.headers,
    };
    const contentType = response.headers.get('content-type');
    if (contentType) document.contentType = contentType;
    const contentLength = parseOptionalInteger(response.headers.get('content-length'));
    if (contentLength !== undefined) document.contentLength = contentLength;
    const contentRange = response.headers.get('content-range');
    if (contentRange) document.contentRange = contentRange;
    const acceptRanges = response.headers.get('accept-ranges');
    if (acceptRanges) document.acceptRanges = acceptRanges;
    const taskId = response.headers.get('x-ah-task-id');
    if (taskId) document.taskId = taskId;
    const stashEditorPid = response.headers.get('x-ah-editor-pid');
    if (stashEditorPid) document.editorPid = stashEditorPid;
    const basename = response.headers.get('x-ah-stash-basename');
    if (basename) document.basename = basename;
    return document;
  }

  /**
   * Lists files modified between a session's base and selected/head snapshot.
   */
  async listSessionFiles(
    id: string,
    query?: ListSessionFilesQuery,
  ): Promise<ListSessionFilesResponse> {
    const params = new URLSearchParams();
    if (query?.status) {
      params.set('status', query.status);
    }
    if (query?.path) {
      params.set('path', query.path);
    }
    if (query?.snapshotId) {
      params.set('snapshotId', query.snapshotId);
    }
    if (query?.page !== undefined) {
      params.set('page', query.page.toString());
    }
    if (query?.perPage !== undefined) {
      params.set('perPage', query.perPage.toString());
    }
    const suffix = params.toString();
    return this.request(`/sessions/${encodeURIComponent(id)}/files${suffix ? `?${suffix}` : ''}`);
  }

  /**
   * Fetches metadata for one file modified in a session diff.
   */
  async getSessionFileMetadata(
    id: string,
    path: string,
    query?: SessionFileQuery,
  ): Promise<SessionFileMetadata> {
    const params = new URLSearchParams();
    appendSessionFileQuery(params, query);
    const suffix = params.toString();
    return this.request(
      `/sessions/${encodeURIComponent(id)}/files/${encodeBranchFilePath(path)}${suffix ? `?${suffix}` : ''}`,
    );
  }

  /**
   * Resolves one path token against the session's workspace
   * (`POST /api/v1/sessions/{id}/resolve-path`, specs/Click-To-Open-File.md
   * § Transport). The server runs the executor's resolver on the workspace it
   * holds or reaches; the candidates are ranked, and none means the token names
   * nothing there.
   */
  async resolveSessionPath(id: string, request: ResolvePathRequest): Promise<ResolvePathResponse> {
    return this.request<ResolvePathResponse>(`/sessions/${encodeURIComponent(id)}/resolve-path`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Returns the diff chunk for one file modified in a session.
   */
  async diffSessionFile(
    id: string,
    path: string,
    query?: SessionFileDiffQuery,
  ): Promise<SessionFileDiffResponse> {
    const params = new URLSearchParams();
    appendSessionFileDiffQuery(params, query);
    const suffix = params.toString();
    return this.request(
      `/sessions/${encodeURIComponent(id)}/diff/${encodeBranchFilePath(path)}${suffix ? `?${suffix}` : ''}`,
    );
  }

  /**
   * Branches a session from a persisted AgentHarborFS snapshot or minimal moment ID.
   */
  async branchSession(id: string, request: SessionBranchRequest): Promise<SessionBranchResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/branch`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Returns the durable timeline for a session.
   */
  async getSessionTimeline(id: string): Promise<SessionTimelineResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/timeline`);
  }

  // ===========================================================================
  // LLM traffic visualizer (specs/LLM-Traffic-Visualizer.md § "REST API")
  // ===========================================================================

  /**
   * A session's LLM exchanges and threads that pass `filter`
   * (`GET /api/v1/sessions/{id}/llm-traffic`).
   */
  async getLlmTraffic(sessionId: string, filter: LlmTrafficFilter = {}): Promise<LlmTrafficList> {
    const query = llmTrafficFilterQuery(filter);
    return this.request(
      `/sessions/${encodeURIComponent(sessionId)}/llm-traffic${query ? `?${query}` : ''}`,
    );
  }

  /**
   * What every source of a session's traffic held
   * (`GET /api/v1/sessions/{id}/llm-traffic/availability`,
   * `specs/LLM-Traffic-Sources.md`). Cheap: the task page asks it on load.
   */
  async getLlmTrafficAvailability(sessionId: string): Promise<LlmTrafficAvailability> {
    return this.request(`/sessions/${encodeURIComponent(sessionId)}/llm-traffic/availability`);
  }

  /**
   * One exchange's headers, bodies and parsed conversation
   * (`GET /api/v1/sessions/{id}/llm-traffic/exchanges/{exchangeId}`).
   */
  async getLlmTrafficExchange(
    sessionId: string,
    exchangeId: string,
  ): Promise<LlmTrafficExchangeDetail> {
    return this.request(
      `/sessions/${encodeURIComponent(sessionId)}/llm-traffic/exchanges/${encodeURIComponent(exchangeId)}`,
    );
  }

  /**
   * The session's terminal as it was at `atMs` (Unix milliseconds), replayed
   * from its recording (`POST /api/v1/sessions/{id}/recording/seek` with
   * `tsNs`). The traffic views show it beside an exchange.
   */
  async getTerminalAt(sessionId: string, atMs: number): Promise<TerminalAtMoment> {
    return this.request(`/sessions/${encodeURIComponent(sessionId)}/recording/seek`, {
      method: 'POST',
      body: JSON.stringify({ tsNs: Math.round(atMs) * 1_000_000, includeGrid: true }),
    });
  }

  /** The URL of a session's traffic export, for a download link. */
  llmTrafficExportUrl(sessionId: string, format: LlmTrafficExportFormat): string {
    return `${this.baseUrl}/sessions/${encodeURIComponent(sessionId)}/llm-traffic/export?format=${format}`;
  }

  /** The URL of a session's live traffic stream, for an `EventSource`. */
  llmTrafficStreamUrl(sessionId: string): string {
    return `${this.baseUrl}/sessions/${encodeURIComponent(sessionId)}/llm-traffic/stream`;
  }

  // ===========================================================================
  // Rings of calls (REST-Service/API.md § Voice Input, TTS, and Calls)
  // ===========================================================================

  /** What rings now (`GET /api/v1/voice/rings`); malformed rings are dropped. */
  async listVoiceRings(): Promise<VoiceRing[]> {
    return readVoiceRings(await this.request<unknown>('/voice/rings'));
  }

  /**
   * The URL of the ring stream (`GET /api/v1/voice/rings/events`), for an
   * `EventSource`: first a `ring_started` for every ring still ringing, then
   * every change. Read its frames with `parseVoiceRingEvent`. With
   * `surfaceId`, it names the subscribing surface, declared before with
   * `declareVoiceSurface`, whose last-seen time the hub refreshes.
   */
  voiceRingEventsUrl(surfaceId?: string): string {
    const url = `${this.baseUrl}/voice/rings/events`;
    return surfaceId ? `${url}?surface=${encodeURIComponent(surfaceId)}` : url;
  }

  /**
   * Declares or corrects a surface (`PUT /api/v1/voice/surfaces/{surfaceId}`;
   * specs/Voice-Channel.md § Surface capabilities): its label, and any of its
   * capabilities; one left out keeps what was declared before.
   */
  async declareVoiceSurface(
    surfaceId: string,
    declaration: VoiceSurfaceDeclaration,
  ): Promise<void> {
    await this.request<unknown>(`/voice/surfaces/${encodeURIComponent(surfaceId)}`, {
      method: 'PUT',
      body: JSON.stringify(declaration),
    });
  }

  /**
   * The user's surfaces, the one seen last first (`GET /api/v1/voice/surfaces`;
   * specs/Voice-Channel.md § Surface capabilities), each with its
   * capabilities and whether a page is subscribed as it now (`online`).
   */
  async listVoiceSurfaces(): Promise<VoiceKnownSurface[]> {
    return readVoiceSurfaces(await this.request<unknown>('/voice/surfaces'));
  }

  /**
   * Show on… (`POST /api/v1/voice/calls/{callId}/display`; specs/WebUI-PRD.md
   * WCALL-AREQ9): sends the call to surface `surfaceId`, which the hub tells
   * on the ring stream with a `display` event. A call that is unknown or over
   * (`404`), or a surface that is unknown, has no screen or carries the
   * call's audio (`422`), rejects.
   */
  async showVoiceCallOn(callId: string, surfaceId: string): Promise<void> {
    await this.request<unknown>(`/voice/calls/${encodeURIComponent(callId)}/display`, {
      method: 'POST',
      body: JSON.stringify({ surface: surfaceId }),
    });
  }

  /**
   * The pairings waiting on the hub (`GET /api/v1/voice/endpoints/pairings`;
   * specs/Voice-Apps.md § Pairing and signed requests, step 4): each with its
   * device name, surface and expiry. The hub never returns a code.
   */
  async listVoiceEndpointPairings(): Promise<VoiceEndpointPairing[]> {
    return readVoiceEndpointPairings(await this.request<unknown>('/voice/endpoints/pairings'));
  }

  /**
   * Confirms a waiting pairing with the code the device shows and the room it
   * is placed in (`POST /api/v1/voice/endpoints/pairings/{pairingId}/confirm`).
   * A wrong code and a pairing that ended meanwhile are answers
   * ({@link VoiceEndpointConfirm}); any other refusal rejects.
   */
  async confirmVoiceEndpointPairing(
    pairingId: string,
    code: string,
    room: string,
  ): Promise<VoiceEndpointConfirm> {
    let body: unknown;
    try {
      body = await this.request<unknown>(
        `/voice/endpoints/pairings/${encodeURIComponent(pairingId)}/confirm`,
        { method: 'POST', body: JSON.stringify({ code, room }) },
      );
    } catch (error) {
      if (error instanceof ApiClientError) {
        const wrong = readWrongCode(error.status, error.apiError);
        if (wrong) return { outcome: 'wrong_code', cancelled: wrong.cancelled };
        if (error.status === 404 || error.status === 409 || error.status === 410) {
          return { outcome: 'ended', status: error.status };
        }
      }
      throw error;
    }
    const endpoint = readVoiceEndpointAnswer(body);
    if (!endpoint) {
      throw new ApiClientError('The hub paired the endpoint but did not return it', 201);
    }
    return { outcome: 'paired', endpoint };
  }

  /**
   * Cancels a waiting pairing (`DELETE /api/v1/voice/endpoints/pairings/{pairingId}`).
   * One that already ended rejects (`404`, `409`, `410`).
   */
  async cancelVoiceEndpointPairing(pairingId: string): Promise<void> {
    await this.request<unknown>(`/voice/endpoints/pairings/${encodeURIComponent(pairingId)}`, {
      method: 'DELETE',
    });
  }

  /**
   * The paired endpoints (`GET /api/v1/voice/endpoints`): device name, room,
   * surface, when each was paired and last seen.
   */
  async listVoiceEndpoints(): Promise<VoiceEndpoint[]> {
    return readVoiceEndpoints(await this.request<unknown>('/voice/endpoints'));
  }

  /**
   * Places a paired endpoint in another room
   * (`PATCH /api/v1/voice/endpoints/{endpointId}`). An unknown endpoint
   * (`404`) or a room the hub refuses (`422`) rejects.
   */
  async setVoiceEndpointRoom(endpointId: string, room: string): Promise<VoiceEndpoint> {
    const endpoint = readVoiceEndpointAnswer(
      await this.request<unknown>(`/voice/endpoints/${encodeURIComponent(endpointId)}`, {
        method: 'PATCH',
        body: JSON.stringify({ room }),
      }),
    );
    if (!endpoint) {
      throw new ApiClientError('The hub changed the room but did not return the endpoint', 200);
    }
    return endpoint;
  }

  /**
   * Unpairs an endpoint (`DELETE /api/v1/voice/endpoints/{endpointId}`): the
   * hub deletes its key at once, so the device stops working until it is
   * paired again. An unknown endpoint rejects (`404`).
   */
  async unpairVoiceEndpoint(endpointId: string): Promise<void> {
    await this.request<unknown>(`/voice/endpoints/${encodeURIComponent(endpointId)}`, {
      method: 'DELETE',
    });
  }

  /**
   * The user's call records, newest first (`GET /api/v1/voice/call-records`;
   * specs/WebUI-PRD.md WCALL-AREQ7), those that rang at or after `since`
   * (RFC 3339) when given; malformed records are dropped.
   */
  async listVoiceCallRecords(since?: string): Promise<VoiceCallRecord[]> {
    const query = since ? `?since=${encodeURIComponent(since)}` : '';
    return readVoiceCallRecords(await this.request<unknown>(`/voice/call-records${query}`));
  }

  /**
   * The user's "was this urgent?" mark of an urgent call
   * (`POST /api/v1/manager/urgent-calls/{callId}/mark`).
   */
  async markUrgentCall(callId: string, mark: VoiceUrgentMark): Promise<void> {
    await this.request<unknown>(`/manager/urgent-calls/${encodeURIComponent(callId)}/mark`, {
      method: 'POST',
      body: JSON.stringify({ mark }),
    });
  }

  /**
   * The URL of an answered call's event stream
   * (`GET /api/v1/voice/calls/{callId}/events`), for an `EventSource`: the
   * call so far first, then each event as it happens.
   */
  voiceCallEventsUrl(callId: string): string {
    return `${this.baseUrl}/voice/calls/${encodeURIComponent(callId)}/events`;
  }

  /**
   * The URL of an answered call's media socket
   * (`GET /api/v1/voice/calls/{callId}/media?surface=<id>`), for the surface
   * that answered only. It is an http(s) URL relative to the client's base;
   * the caller turns it into ws(s) for a `WebSocket`.
   */
  voiceCallMediaUrl(callId: string, surfaceId: string): string {
    return `${this.baseUrl}/voice/calls/${encodeURIComponent(callId)}/media?surface=${encodeURIComponent(surfaceId)}`;
  }

  /** Hangs up an answered call (`POST /api/v1/voice/calls/{callId}/hangup`, `user_requested`). */
  async hangUpVoiceCall(callId: string): Promise<void> {
    await this.request<unknown>(`/voice/calls/${encodeURIComponent(callId)}/hangup`, {
      method: 'POST',
    });
  }

  /**
   * Confirms (with the verdict's text, or `text` edited) or discards verdict
   * `n` of an answered call (`POST /api/v1/voice/calls/{callId}/verdicts/{n}`;
   * specs/WebUI-PRD.md WCALL-AREQ5). Resolves to the verdict as the hub now
   * keeps it; the same answer again is a no-op there. A verdict already
   * decided the other way (`409`) or unknown (`404`) rejects.
   */
  async answerVoiceCallVerdict(
    callId: string,
    n: number,
    action: VoiceCallVerdictAction,
    text?: string,
  ): Promise<VoiceCallVerdict> {
    const body = await this.request<unknown>(
      `/voice/calls/${encodeURIComponent(callId)}/verdicts/${n}`,
      {
        method: 'POST',
        body: JSON.stringify(text === undefined ? { action } : { action, text }),
      },
    );
    const verdict = readVoiceCallVerdict(
      typeof body === 'object' && body !== null
        ? (body as Record<string, unknown>)['verdict']
        : undefined,
    );
    if (!verdict) throw new Error('The hub answered without the verdict.');
    return verdict;
  }

  /**
   * Responds to a ring from `surface`: a call request through its `accept`
   * or `decline` route, an urgent call through `respond`. The first response
   * wins; a later one gets the hub's `409`, which is returned as
   * `{won: false, outcome, by}` because losing the race is an answer, not a
   * failure. Every other refusal throws `ApiClientError`.
   *
   * @param laterUntil - For `later`: the ISO time the ring is deferred until
   * @throws Error before sending for Later without a time, or Text me on a
   *   call request (neither of which the hub accepts)
   */
  async respondToVoiceRing(
    ring: Pick<VoiceRing, 'ringId' | 'kind'>,
    response: VoiceRingResponse,
    surface: VoiceSurface,
    laterUntil?: string,
  ): Promise<VoiceRingRespondResult> {
    const { path, body } = voiceRingResponseRequest(ring, response, surface, laterUntil);
    try {
      const won = readVoiceRingWon(
        await this.request<unknown>(path, { method: 'POST', body: JSON.stringify(body) }),
      );
      if (!won) throw new Error(`the hub's answer to ${path} names no outcome`);
      return won;
    } catch (error) {
      if (error instanceof ApiClientError && error.status === 409) {
        const lost = readVoiceRingLost(error.apiError);
        if (lost) return lost;
      }
      throw error;
    }
  }

  /**
   * Turns the inbox voice mode on for `surface`
   * (`POST /api/v1/voice/inbox-mode`; specs/WebUI-PRD.md WCALL-AREQ6): the hub
   * opens one call over the waiting items, bound to `surface`, whose media
   * socket then carries its audio. Nothing waiting, or the mode already on,
   * comes back as `{on: false, reason}`; every other refusal throws
   * `ApiClientError`.
   */
  async startInboxVoiceMode(surface: VoiceSurface): Promise<VoiceInboxModeStart> {
    try {
      const started = readVoiceInboxModeStarted(
        await this.request<unknown>('/voice/inbox-mode', {
          method: 'POST',
          body: JSON.stringify({ surface }),
        }),
      );
      if (!started) throw new Error("the hub's answer to /voice/inbox-mode names no call");
      return started;
    } catch (error) {
      if (error instanceof ApiClientError && error.status === 409) {
        const refused = readVoiceInboxModeRefusal(error.apiError);
        if (refused) return refused;
      }
      throw error;
    }
  }

  /**
   * Turns the inbox voice mode off (`DELETE /api/v1/voice/inbox-mode`): its
   * call is hung up at once. Resolves to that call's id, or `undefined` when
   * the mode was not on (`404`).
   */
  async stopInboxVoiceMode(): Promise<string | undefined> {
    try {
      const body = await this.request<unknown>('/voice/inbox-mode', { method: 'DELETE' });
      const callId =
        typeof body === 'object' && body !== null
          ? (body as Record<string, unknown>)['callId']
          : undefined;
      return typeof callId === 'string' ? callId : undefined;
    } catch (error) {
      if (error instanceof ApiClientError && error.status === 404) return undefined;
      throw error;
    }
  }

  // ===========================================================================
  // Session Sharing (Session-Sharing M6/M7)
  // ===========================================================================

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
  async mintShare(id: string, request: MintShareRequest): Promise<MintShareResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/shares`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Lists the active grants for a session (`GET /api/v1/sessions/{id}/shares`).
   * Powers the Share Control's Manage panel (active links list).
   */
  async listShares(id: string): Promise<ShareListResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/shares`);
  }

  /**
   * Revokes a grant (`DELETE /api/v1/sessions/{id}/shares/{grantId}`),
   * invalidating its token without touching the session or other links.
   */
  async revokeShare(id: string, grantId: string): Promise<void> {
    await this.request(
      `/sessions/${encodeURIComponent(id)}/shares/${encodeURIComponent(grantId)}`,
      { method: 'DELETE' },
    );
  }

  /**
   * Lists the live participant roster for a session
   * (`GET /api/v1/sessions/{id}/participants`, Multi-Participant-Sessions M0).
   * Powers the Share Control Manage panel's participant list.
   */
  async listParticipants(id: string): Promise<SessionParticipantsResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/participants`);
  }

  /**
   * Removes a participant from the roster
   * (`DELETE /api/v1/sessions/{id}/participants/{participantId}`,
   * Session-Sharing M7 — the Manage panel's per-participant Remove).
   */
  async removeParticipant(id: string, participantId: string): Promise<void> {
    await this.request(
      `/sessions/${encodeURIComponent(id)}/participants/${encodeURIComponent(participantId)}`,
      { method: 'DELETE' },
    );
  }

  /**
   * Downgrades a participant's authority
   * (`PATCH /api/v1/sessions/{id}/participants/{participantId}`,
   * Session-Sharing M7 — the Manage panel's per-participant Downgrade).
   *
   * @returns The updated roster entry.
   */
  async downgradeParticipant(
    id: string,
    participantId: string,
    request: DowngradeParticipantRequest = {},
  ): Promise<RosterEntry> {
    return this.request(
      `/sessions/${encodeURIComponent(id)}/participants/${encodeURIComponent(participantId)}`,
      { method: 'PATCH', body: JSON.stringify(request) },
    );
  }

  /**
   * Lists filesystem snapshots on a session timeline.
   */
  async listSessionFsSnapshots(
    id: string,
    query?: ListSessionFsSnapshotsQuery,
  ): Promise<ListSessionFsSnapshotsResponse> {
    const params = new URLSearchParams();
    if (query?.branchable !== undefined) {
      params.set('branchable', query.branchable ? 'true' : 'false');
    }
    if (query?.limit !== undefined) {
      params.set('limit', query.limit.toString());
    }
    const suffix = params.toString();
    return this.request(
      `/sessions/${encodeURIComponent(id)}/fs-snapshots${suffix ? `?${suffix}` : ''}`,
    );
  }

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
  async reclaimSessionFsSnapshots(
    id: string,
    request: ReclaimSessionFsSnapshotsRequest,
  ): Promise<ReclaimSessionFsSnapshotsResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/fs-snapshots/reclaim`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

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
  async getAnalytics(query: AnalyticsQuery): Promise<AnalyticsRollup> {
    const params = new URLSearchParams();
    params.set('scope', query.scope);
    if (query.id !== undefined && query.id !== '') {
      params.set('id', query.id);
    }
    return this.request(`/analytics?${params.toString()}`);
  }

  /**
   * Fetches the prevented-halt leaves' names, their groups and the groups'
   * notes, as the server generates them from the one table in code
   * (`specs/Prevented-Halts-Metric.md` § "Leaf counters and their names").
   * A session's published level carries leaf keys and counts only; this table
   * names them.
   *
   * Backs `GET /api/v1/analytics/prevented-halt-leaves` (Session-Analytics M7).
   */
  async getPreventedHaltLeaves(): Promise<PreventedHaltLeafTable> {
    return this.request('/analytics/prevented-halt-leaves');
  }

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
  async getPlatformAnalytics(): Promise<PlatformAnalyticsPayload> {
    return this.request('/platform/analytics');
  }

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
  async getPromptFeed(userId: string): Promise<PromptFeedPayload> {
    const params = new URLSearchParams();
    params.set('userId', userId);
    return this.request(`/platform/analytics/prompt-feed?${params.toString()}`);
  }

  /**
   * Creates a filesystem snapshot on a session timeline.
   */
  async createSessionFsSnapshot(
    id: string,
    request: CreateSessionFsSnapshotRequest,
  ): Promise<SessionFsSnapshot> {
    return this.request(`/sessions/${encodeURIComponent(id)}/fs-snapshots`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Creates a named user moment and an associated branchable filesystem snapshot.
   */
  async createSessionMoment(
    id: string,
    request: CreateSessionMomentRequest,
  ): Promise<SessionMoment> {
    return this.request(`/sessions/${encodeURIComponent(id)}/moments`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Resolves a read-only seek surface for a session timeline reference.
   */
  async seekSession(id: string, request: SessionSeekRequest): Promise<SessionSeekResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/seek`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Branches a session from a timeline timestamp, moment, or snapshot.
   */
  async branchSessionFromMoment(
    id: string,
    request: SessionBranchFromMomentRequest,
  ): Promise<SessionBranchFromMomentResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/session-branch`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Lists child session branches in the session DAG.
   */
  async listSessionBranches(id: string): Promise<SessionBranchesResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/branches`);
  }

  /**
   * Produces a deterministic lightweight session summary.
   */
  async summarizeSession(
    id: string,
    request: SessionSummarizeRequest,
  ): Promise<SessionSummarizeResponse> {
    return this.request(`/sessions/${encodeURIComponent(id)}/summarize`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Downloads durable session recording data reconstructed from AHR events.
   */
  async downloadSessionRecording(
    id: string,
    query?: SessionRecordingQuery,
  ): Promise<SessionRecordingResponse> {
    const params = new URLSearchParams();
    if (query?.startTime !== undefined) {
      params.set('startTime', query.startTime.toString());
    }
    if (query?.endTime !== undefined) {
      params.set('endTime', query.endTime.toString());
    }
    const suffix = params.toString();
    return this.request(
      `/sessions/${encodeURIComponent(id)}/recording${suffix ? `?${suffix}` : ''}`,
    );
  }

  /**
   * Reads bytes from a task-management AgentHarborFS branch head snapshot.
   */
  async readAgentHarborFsBranchFile(
    id: string,
    path: string,
    range?: string,
  ): Promise<AgentHarborFsBranchFileDocument> {
    const headers: Record<string, string> = {};
    if (range) {
      headers['Range'] = range;
    }
    const response = await this.fetchResponse(
      `/branches/${encodeURIComponent(id)}/files/${encodeBranchFilePath(path)}`,
      { headers },
    );
    if (!response.ok && response.status !== 416) {
      throw await ApiClientError.fromResponse(response);
    }

    const document: AgentHarborFsBranchFileDocument = {
      blob: await response.blob(),
      status: response.status,
      headers: response.headers,
    };
    const contentType = response.headers.get('content-type');
    if (contentType) document.contentType = contentType;
    const contentLength = parseOptionalInteger(response.headers.get('content-length'));
    if (contentLength !== undefined) document.contentLength = contentLength;
    const contentRange = response.headers.get('content-range');
    if (contentRange) document.contentRange = contentRange;
    const acceptRanges = response.headers.get('accept-ranges');
    if (acceptRanges) document.acceptRanges = acceptRanges;
    const branchId = response.headers.get('x-ah-branch-id');
    if (branchId) document.branchId = branchId;
    const snapshotId = response.headers.get('x-ah-snapshot-id');
    if (snapshotId) document.snapshotId = snapshotId;
    const filePath = response.headers.get('x-ah-file-path');
    if (filePath) document.path = filePath;
    return document;
  }

  /**
   * Creates or replaces bytes in a task-management AgentHarborFS branch head.
   */
  async writeAgentHarborFsBranchFile(
    id: string,
    path: string,
    bytes: Blob | ArrayBuffer | Uint8Array | string,
    expectedHead?: string,
  ): Promise<BranchFsMutationResponse> {
    const headers: Record<string, string> = {
      ...this.headers,
      'Content-Type': 'application/octet-stream',
    };
    if (expectedHead) {
      headers['If-Match'] = `"${expectedHead}"`;
    }
    return this.request(`/branches/${encodeURIComponent(id)}/files/${encodeBranchFilePath(path)}`, {
      method: 'PUT',
      headers,
      body: toBranchFsBodyInit(bytes),
    });
  }

  /**
   * Creates a directory in a task-management AgentHarborFS branch head.
   */
  async createAgentHarborFsBranchDirectory(
    id: string,
    path: string,
    expectedHead?: string,
  ): Promise<BranchFsMutationResponse> {
    const headers: Record<string, string> = { ...this.headers };
    if (expectedHead) {
      headers['If-Match'] = `"${expectedHead}"`;
    }
    return this.request(
      `/branches/${encodeURIComponent(id)}/directories/${encodeBranchFilePath(path)}`,
      { method: 'POST', headers },
    );
  }

  /**
   * Deletes a file or empty directory from a task-management AgentHarborFS branch head.
   */
  async deleteAgentHarborFsBranchPath(
    id: string,
    path: string,
    expectedHead?: string,
  ): Promise<BranchFsMutationResponse> {
    const headers: Record<string, string> = { ...this.headers };
    if (expectedHead) {
      headers['If-Match'] = `"${expectedHead}"`;
    }
    return this.request(`/branches/${encodeURIComponent(id)}/files/${encodeBranchFilePath(path)}`, {
      method: 'DELETE',
      headers,
    });
  }

  /**
   * Moves or renames a file or directory in a task-management AgentHarborFS branch head.
   */
  async moveAgentHarborFsBranchPath(
    id: string,
    request: BranchFsMoveRequest,
    expectedHead?: string,
  ): Promise<BranchFsMutationResponse> {
    const headers: Record<string, string> = { ...this.headers };
    if (expectedHead) {
      headers['If-Match'] = `"${expectedHead}"`;
    }
    return this.request(`/branches/${encodeURIComponent(id)}/moves`, {
      method: 'POST',
      headers,
      body: JSON.stringify(request),
    });
  }

  /**
   * Reads raw bytes from a session's selected/head snapshot.
   */
  async readSessionFile(
    id: string,
    path: string,
    options?: { range?: string; snapshotId?: string },
  ): Promise<SessionFileDocument> {
    const headers: Record<string, string> = {};
    if (options?.range) {
      headers['Range'] = options.range;
    }
    const params = new URLSearchParams();
    if (options?.snapshotId) {
      params.set('snapshotId', options.snapshotId);
    }
    const suffix = params.toString();
    const response = await this.fetchResponse(
      `/sessions/${encodeURIComponent(id)}/files/content/${encodeBranchFilePath(path)}${suffix ? `?${suffix}` : ''}`,
      { headers },
    );
    if (!response.ok && response.status !== 416) {
      throw await ApiClientError.fromResponse(response);
    }

    const document: SessionFileDocument = {
      blob: await response.blob(),
      status: response.status,
      headers: response.headers,
    };
    const contentType = response.headers.get('content-type');
    if (contentType) document.contentType = contentType;
    const contentLength = parseOptionalInteger(response.headers.get('content-length'));
    if (contentLength !== undefined) document.contentLength = contentLength;
    const contentRange = response.headers.get('content-range');
    if (contentRange) document.contentRange = contentRange;
    const acceptRanges = response.headers.get('accept-ranges');
    if (acceptRanges) document.acceptRanges = acceptRanges;
    const sessionId = response.headers.get('x-ah-session-id');
    if (sessionId) document.sessionId = sessionId;
    const snapshotId = response.headers.get('x-ah-snapshot-id');
    if (snapshotId) document.snapshotId = snapshotId;
    const filePath = response.headers.get('x-ah-file-path');
    if (filePath) document.path = filePath;
    return document;
  }

  /**
   * Lists research threads for a task.
   *
   * Returns all sessions associated with the task represented as research
   * threads. Each session's prompt is used as the thread query.
   *
   * @param taskId - Task ID
   * @returns Research threads response
   */
  async listResearchThreads(taskId: string): Promise<ResearchThreadsResponse> {
    return this.request(`/tasks/${taskId}/research-threads`);
  }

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
  async getTaskSessions(taskId: string): Promise<TaskSessionsResponse> {
    return this.request(`/tasks/${taskId}/sessions`);
  }

  /**
   * Lists the task-associated context files (registered + auto-discovered).
   *
   * See `Long-Horizon-Task-Execution.md` §Context Files API. The daemon
   * returns metadata only (no contents).
   *
   * @param taskId - Task ID
   */
  async listContextFiles(taskId: string): Promise<ListContextFilesResponse> {
    return this.request(`/tasks/${taskId}/context-files`);
  }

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
  async appendContextFile(
    taskId: string,
    name: string,
    body: AppendContextFileRequest,
  ): Promise<void> {
    await this.request<unknown>(
      `/tasks/${taskId}/context-files/${encodeURIComponent(name)}/append`,
      { method: 'POST', body: JSON.stringify(body) },
    );
  }

  /**
   * Returns the feature catalog for a task.
   *
   * Reads the feature catalog from the task's workspace loop-state directory.
   * Returns an empty feature list if no feature catalog has been created yet.
   *
   * @param taskId - Task ID
   * @returns Feature catalog response with features, total count, and status counts
   */
  async getFeatureCatalog(taskId: string): Promise<FeatureCatalogResponse> {
    return this.request(`/tasks/${taskId}/features`);
  }

  // ===========================================================================
  // Notification Operations (Manager Agent)
  // ===========================================================================

  /**
   * Lists manager agent notifications.
   *
   * @param params - Optional filter parameters
   * @returns Notification list with unread count
   */
  async listNotifications(params?: {
    unreadOnly?: boolean;
    limit?: number;
  }): Promise<NotificationListResponse> {
    const searchParams = new URLSearchParams();
    if (params?.unreadOnly) searchParams.set('unreadOnly', 'true');
    if (params?.limit) searchParams.set('limit', params.limit.toString());

    const query = searchParams.toString();
    return this.request(`/notifications${query ? `?${query}` : ''}`);
  }

  /**
   * Marks a single notification as read.
   *
   * @param id - Notification ID
   * @returns Updated notification
   */
  async markNotificationRead(id: string): Promise<ManagerNotification> {
    return this.request(`/notifications/${id}/read`, {
      method: 'POST',
    });
  }

  /**
   * Marks all notifications as read.
   */
  async markAllNotificationsRead(): Promise<void> {
    await this.request('/notifications/read-all', {
      method: 'POST',
    });
  }

  // ===========================================================================
  // Communication Channel Operations
  // ===========================================================================

  /**
   * Lists configured notification channels.
   *
   * @returns Array of notification channels
   */
  async listChannels(): Promise<NotificationChannel[]> {
    return this.request('/manager/channels');
  }

  /**
   * Gets a specific notification channel by ID.
   *
   * @param id - Channel ID
   * @returns Channel details
   */
  async getChannel(id: string): Promise<NotificationChannel> {
    return this.request(`/manager/channels/${id}`);
  }

  /**
   * Creates a new notification channel.
   *
   * Registers a communication channel (Slack, Discord, Email, or Webhook)
   * for the manager agent to send notifications and task updates.
   *
   * @param data - Channel creation request with type, name, and config
   * @returns Created channel
   */
  async createChannel(data: CreateChannelRequest): Promise<NotificationChannel> {
    return this.request('/manager/channels', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Updates a notification channel's configuration.
   *
   * @param id - Channel ID
   * @param data - Fields to update
   * @returns Updated channel
   */
  async updateChannel(id: string, data: UpdateChannelRequest): Promise<NotificationChannel> {
    return this.request(`/manager/channels/${id}`, {
      method: 'PATCH',
      body: JSON.stringify(data),
    });
  }

  /**
   * Sends a test message through a notification channel.
   *
   * @param id - Channel ID
   * @returns Success status
   */
  async testChannel(id: string): Promise<{ success: boolean; message: string }> {
    return this.request(`/manager/channels/${id}/test`, {
      method: 'POST',
    });
  }

  /**
   * Deletes a notification channel.
   *
   * @param id - Channel ID
   */
  async deleteChannel(id: string): Promise<void> {
    await this.request(`/manager/channels/${id}`, {
      method: 'DELETE',
    });
  }

  /**
   * Gets the manager agent's online status.
   *
   * @returns Manager status including online state and uptime
   */
  async getManagerStatus(): Promise<{ online: boolean; uptime: number; version: string }> {
    return this.request('/manager/status');
  }

  // ===========================================================================
  // Credential Operations
  // ===========================================================================

  /**
   * Lists stored credentials.
   *
   * @returns Array of credentials (without sensitive data)
   */
  async listCredentials(): Promise<Credential[]> {
    return this.request('/credentials');
  }

  /**
   * Adds a new credential.
   *
   * @param data - Credential creation data
   * @returns Created credential (without sensitive data)
   */
  async addCredential(data: CreateCredentialRequest): Promise<Credential> {
    return this.request('/credentials', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Deletes a credential.
   *
   * @param id - Credential ID
   */
  async deleteCredential(id: string): Promise<void> {
    await this.request(`/credentials/${id}`, {
      method: 'DELETE',
    });
  }

  /**
   * Rotates a credential (generates new credential data).
   *
   * @param id - Credential ID
   * @returns Updated credential
   */
  async rotateCredential(id: string): Promise<Credential> {
    return this.request(`/credentials/${id}/rotate`, {
      method: 'POST',
    });
  }

  // ===========================================================================
  // Credential Health Operations (Credential-Automation M12/M13)
  // ===========================================================================
  // These consume the vault-holding-daemon endpoints that surface per-executor
  // credential health/urgency/expiry (NEVER plaintext) and drive Refresh-now /
  // Verify / 2FA / browser-session / reset.

  private credentialOwnerHeaders(): Record<string, string> {
    if (this.headers['X-User-Id'] || this.headers['x-user-id']) {
      return {};
    }
    return { 'X-User-Id': 'local-operator' };
  }

  /**
   * Lists per-executor credential health for the calling principal.
   *
   * `GET /api/v1/credentials` — returns urgency/expiry/health metadata only;
   * never any token, cookie, or seed bytes.
   */
  async listCredentialHealth(): Promise<CredentialHealthView[]> {
    return this.request('/credentials', {
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Gets one credential's per-executor health/metadata.
   *
   * `GET /api/v1/credentials/{id}`.
   */
  async getCredentialHealth(id: string): Promise<CredentialHealthView> {
    return this.request(`/credentials/${encodeURIComponent(id)}`, {
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Verifies one credential's live health.
   *
   * `POST /api/v1/credentials/{id}/verify`.
   */
  async verifyCredential(id: string): Promise<CredentialVerifyOutcome> {
    return this.request(`/credentials/${encodeURIComponent(id)}/verify`, {
      method: 'POST',
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Re-runs the login flow for one credential (optionally for a named
   * executor's lineage) and returns the updated telemetry/urgency.
   *
   * `POST /api/v1/credentials/{id}/refresh`.
   */
  async refreshCredential(id: string, executor?: string): Promise<CredentialRefreshOutcome> {
    const query = executor ? `?executor=${encodeURIComponent(executor)}` : '';
    return this.request(`/credentials/${encodeURIComponent(id)}/refresh${query}`, {
      method: 'POST',
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Deletes one credential.
   *
   * `DELETE /api/v1/credentials/{id}`.
   */
  async deleteCredentialHealth(id: string): Promise<void> {
    await this.request(`/credentials/${encodeURIComponent(id)}`, {
      method: 'DELETE',
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Lists the 2FA factors enrolled for one credential (metadata only — never a
   * seed or code).
   *
   * `GET /api/v1/credentials/{id}/2fa`.
   */
  async listCredentialFactors(id: string): Promise<CredentialFactorView[]> {
    return this.request(`/credentials/${encodeURIComponent(id)}/2fa`, {
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Enrolls a 2FA factor for one credential. A seed/code is never sent or
   * returned — the server mints/holds the factor material.
   *
   * `POST /api/v1/credentials/{id}/2fa`.
   */
  async addCredentialFactor(
    id: string,
    data: AddCredentialFactorRequest,
  ): Promise<CredentialFactorView> {
    return this.request(`/credentials/${encodeURIComponent(id)}/2fa`, {
      method: 'POST',
      body: JSON.stringify(data),
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Removes a 2FA factor from one credential.
   *
   * `DELETE /api/v1/credentials/{id}/2fa/{factorId}`.
   */
  async deleteCredentialFactor(id: string, factorId: string): Promise<void> {
    await this.request(
      `/credentials/${encodeURIComponent(id)}/2fa/${encodeURIComponent(factorId)}`,
      { method: 'DELETE', headers: this.credentialOwnerHeaders() },
    );
  }

  /**
   * Gets the captured browser session metadata for one credential (origins /
   * migratability / counts — never cookie values).
   *
   * `GET /api/v1/credentials/{id}/browser-session`.
   */
  async getCredentialBrowserSession(id: string): Promise<CredentialBrowserSessionView | null> {
    return this.request(`/credentials/${encodeURIComponent(id)}/browser-session`, {
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Captures/replaces the browser session for one credential.
   *
   * `POST /api/v1/credentials/{id}/browser-session`.
   */
  async setCredentialBrowserSession(
    id: string,
    data: SetCredentialBrowserSessionRequest = {},
  ): Promise<CredentialBrowserSessionView> {
    return this.request(`/credentials/${encodeURIComponent(id)}/browser-session`, {
      method: 'POST',
      body: JSON.stringify(data),
      headers: this.credentialOwnerHeaders(),
    });
  }

  /**
   * Clears a provider-side usage meter / exhaustion for one credential.
   * Provider-gated: refused with `400` when the provider has no reset.
   *
   * `POST /api/v1/credentials/{id}/reset`.
   */
  async resetCredential(id: string): Promise<CredentialResetOutcome> {
    return this.request(`/credentials/${encodeURIComponent(id)}/reset`, {
      method: 'POST',
      headers: this.credentialOwnerHeaders(),
    });
  }

  // ===========================================================================
  // Desktop Session / Computer Use Operations
  // ===========================================================================

  /**
   * Lists desktop sessions for a given parent session.
   *
   * @param sessionId - Parent session ID
   * @returns Array of desktop sessions
   */
  async listDesktopSessions(sessionId: string): Promise<DesktopSession[]> {
    return this.request(`/sessions/${sessionId}/desktop-sessions`);
  }

  /**
   * Gets the accessibility tree for a desktop session.
   *
   * @param desktopSessionId - Desktop session ID
   * @returns Root accessibility node with children
   */
  async getAccessibilityTree(desktopSessionId: string): Promise<AccessibilityNode> {
    return this.request(`/desktop-sessions/${desktopSessionId}/accessibility-tree`);
  }

  /**
   * Gets the latest screenshot URL for a desktop session.
   *
   * @param desktopSessionId - Desktop session ID
   * @returns Screenshot as a Blob
   */
  async getDesktopScreenshot(desktopSessionId: string): Promise<Blob> {
    const response = await this.fetchResponse(
      `/desktop-sessions/${encodeURIComponent(desktopSessionId)}/screenshot`,
    );
    if (!response.ok) {
      throw new ApiClientError(`Failed to get screenshot: ${response.statusText}`, response.status);
    }
    return response.blob();
  }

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
  async getRemoteViewStatus(): Promise<RemoteViewStatusResponse> {
    return this.request('/desktop/remote-view');
  }

  // ===========================================================================
  // Voice Channel Operations
  // ===========================================================================

  /**
   * Gets the voice session for a given parent session.
   *
   * @param sessionId - Parent session ID
   * @returns Voice session details
   */
  async getVoiceSession(sessionId: string): Promise<VoiceSession> {
    return this.request(`/sessions/${sessionId}/voice`);
  }

  /**
   * Gets the full transcript for a voice session.
   *
   * @param sessionId - Parent session ID
   * @returns Voice transcript with segments
   */
  async getVoiceTranscript(sessionId: string): Promise<VoiceTranscript> {
    return this.request(`/sessions/${sessionId}/voice/transcript`);
  }

  /**
   * Gets configured TTS backends and voices for voice output selection.
   *
   * @returns TTS backend health and voice metadata
   */
  async getVoiceTtsBackends(): Promise<VoiceTtsBackendsResponse> {
    return this.request('/voice/tts/backends');
  }

  /**
   * Gets MCP-style descriptor metadata for manager voice resources, prompts, and tools.
   *
   * @returns Deterministic REST descriptor metadata for future MCP/UI wiring
   */
  async getManagerVoiceDescriptors(): Promise<ManagerVoiceDescriptorsResponse> {
    return this.request('/manager/voice-descriptors');
  }

  /**
   * Synthesizes a bounded preview phrase with the selected local TTS backend.
   *
   * @param data - Backend, voice, optional preview text, and synthesis options
   * @returns Base64 WAV preview audio plus metadata
   */
  async previewVoiceTts(data: VoiceTtsPreviewRequest): Promise<VoiceTtsPreviewResponse> {
    return this.request('/voice/tts/preview', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Opens a persistent voice-call session.
   *
   * @param data - Call source, preferences, and source-context metadata
   * @returns Server-backed call identity and sequencing state
   */
  async startVoiceCall(data: VoiceCallStartRequest): Promise<VoiceCallStartResponse> {
    return this.request('/voice/calls', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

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
  async pushVoiceCallChunk(
    callId: string,
    data: VoiceCallChunkJsonRequest,
  ): Promise<VoiceCallChunkResponse> {
    return this.request(`/voice/calls/${encodeURIComponent(callId)}/chunks`, {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Reconnects to an existing persistent voice-call session.
   *
   * @param callId - Persistent voice-call id
   * @returns Current call state and buffered events
   */
  async reconnectVoiceCall(callId: string): Promise<VoiceCallReconnectResponse> {
    return this.request(`/voice/calls/${encodeURIComponent(callId)}/reconnect`, {
      method: 'POST',
    });
  }

  /**
   * Finalizes a persistent voice-call session.
   *
   * @param callId - Persistent voice-call id
   * @returns Final call state and terminal events
   */
  async finalizeVoiceCall(callId: string): Promise<VoiceCallFinalizeResponse> {
    return this.request(`/voice/calls/${encodeURIComponent(callId)}`, {
      method: 'DELETE',
    });
  }

  // ===========================================================================
  // Configuration Management Operations
  // ===========================================================================

  /**
   * Lists configuration entries, optionally filtered by scope.
   *
   * @param scope - Optional scope filter (e.g., "user", "repo")
   * @returns Array of configuration entries
   */
  async listConfig(scope?: string): Promise<ConfigEntry[]> {
    const params = scope ? `?scope=${encodeURIComponent(scope)}` : '';
    return this.request(`/config${params}`);
  }

  /**
   * Updates a configuration value.
   *
   * @param data - Configuration update request
   * @returns Updated configuration entry
   */
  async updateConfig(data: ConfigUpdateRequest): Promise<ConfigEntry> {
    return this.request('/config', {
      method: 'PUT',
      body: JSON.stringify(data),
    });
  }

  /**
   * Resets a configuration key to its default value.
   *
   * @param key - Configuration key to reset
   */
  async resetConfig(key: string): Promise<void> {
    await this.request(`/config/${encodeURIComponent(key)}`, {
      method: 'DELETE',
    });
  }

  // ===========================================================================
  // Browser Profile Operations
  // ===========================================================================

  /**
   * Lists all browser profiles.
   *
   * @returns List of browser profiles
   */
  async listBrowserProfiles(): Promise<BrowserProfileListResponse> {
    return this.request('/browser-profiles');
  }

  /**
   * Creates a new browser profile.
   *
   * @param data - Profile creation data
   * @returns Created browser profile
   */
  async createBrowserProfile(
    data: Omit<BrowserProfile, 'id' | 'status' | 'lastUsed'>,
  ): Promise<BrowserProfile> {
    return this.request('/browser-profiles', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Deletes a browser profile.
   *
   * @param id - Profile ID to delete
   */
  async deleteBrowserProfile(id: string): Promise<void> {
    await this.request(`/browser-profiles/${id}`, {
      method: 'DELETE',
    });
  }

  /**
   * Checks the authentication status of a browser profile.
   *
   * @param id - Profile ID
   * @returns Updated profile with current status
   */
  async checkProfileStatus(id: string): Promise<BrowserProfile> {
    return this.request(`/browser-profiles/${id}/status`, {
      method: 'POST',
    });
  }

  /**
   * Launches the login flow for a browser profile.
   *
   * Opens a browser window for the user to authenticate.
   *
   * @param id - Profile ID
   * @returns Status response
   */
  async launchLoginFlow(id: string): Promise<{ status: string }> {
    return this.request(`/browser-profiles/${id}/login`, {
      method: 'POST',
    });
  }

  // ===========================================================================
  // Snapshot Browser Operations
  // ===========================================================================

  /**
   * Gets snapshot browser data for a session.
   *
   * @param sessionId - Session ID
   * @returns Snapshot browser data including snapshots, branches, and provider status
   */
  async getSnapshotBrowser(sessionId: string): Promise<SnapshotBrowserData> {
    return this.request(`/sessions/${sessionId}/snapshots`);
  }

  /**
   * Creates a branch from a snapshot.
   *
   * @param snapshotId - Snapshot ID to branch from
   * @param branchName - Name for the new branch
   * @returns Created branch
   */
  async createBranchFromSnapshot(snapshotId: string, branchName: string): Promise<FsBranch> {
    return this.request(`/snapshots/${snapshotId}/branch`, {
      method: 'POST',
      body: JSON.stringify({ name: branchName }),
    });
  }

  /**
   * Lists branches for a session.
   *
   * @param sessionId - Session ID
   * @returns Array of branches
   */
  async listBranches(sessionId: string): Promise<FsBranch[]> {
    return this.request(`/sessions/${sessionId}/branches`);
  }

  // ===========================================================================
  // Arena Operations
  // ===========================================================================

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
  async startArenaBattle(data: ArenaStartRequest): Promise<ArenaBattle> {
    return this.request('/arena/battles', {
      method: 'POST',
      body: JSON.stringify(data),
    });
  }

  /**
   * Submits a vote for an arena battle.
   *
   * Reveals the actual model identities and returns updated ELO ratings.
   *
   * @param data - Vote request with battle ID and result
   * @returns Model reveals and new ELO ratings
   */
  async voteArenaBattle(data: ArenaVoteRequest): Promise<ArenaVoteResponse> {
    return this.request(`/arena/battles/${data.battleId}/vote`, {
      method: 'POST',
      body: JSON.stringify({ result: data.result }),
    });
  }

  /**
   * Gets leaderboard data for a category with optional filters.
   *
   * @param filters - Category, optional language, and time range
   * @returns Leaderboard with ranked model ratings
   */
  async getLeaderboard(filters: LeaderboardFilters): Promise<LeaderboardResponse> {
    const params = new URLSearchParams();
    params.set('category', filters.category);
    if (filters.language) params.set('language', filters.language);
    if (filters.timeRange) params.set('timeRange', filters.timeRange);

    return this.request(`/arena/leaderboard?${params.toString()}`);
  }

  /**
   * Gets arena battle history with optional filters.
   *
   * @param params - Optional limit and category filter
   * @returns Array of past arena battles
   */
  async getArenaBattleHistory(params?: {
    limit?: number;
    category?: ArenaCategory;
  }): Promise<ArenaBattle[]> {
    const searchParams = new URLSearchParams();
    if (params?.limit) searchParams.set('limit', params.limit.toString());
    if (params?.category) searchParams.set('category', params.category);

    const query = searchParams.toString();
    return this.request(`/arena/battles${query ? `?${query}` : ''}`);
  }

  // ===========================================================================
  // User Preferences
  // ===========================================================================

  /**
   * Gets the current user preferences.
   *
   * Returns default (empty) preferences if none have been saved yet.
   *
   * @returns Current user preferences
   */
  async getUserPreferences(): Promise<UserPreferences> {
    return this.request('/user/preferences');
  }

  /**
   * Updates user preferences with merge semantics.
   *
   * Only the fields present in `prefs` are updated; absent fields retain
   * their previous values.
   *
   * @param prefs - Partial preferences to merge
   * @returns Full merged preferences after the update
   */
  async updateUserPreferences(prefs: Partial<UserPreferences>): Promise<UserPreferences> {
    return this.request('/user/preferences', {
      method: 'PUT',
      body: JSON.stringify(prefs),
    });
  }

  // ===========================================================================
  // Extension install and grants — the one install path
  // ===========================================================================

  /**
   * What installing an Extension would request, part by part, intent forms
   * included, without installing it.
   *
   * Backed by `POST /api/v1/extensions/install/plan`.
   */
  async planExtensionInstall(
    request: ExtensionInstallPlanRequest,
  ): Promise<ExtensionInstallPlanResponse> {
    return this.request('/extensions/install/plan', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Installs an Extension for the caller's organization with the given
   * approvals, staging its UI plugins into the plugin host.
   *
   * Backed by `POST /api/v1/extensions/install` (organization owner or operator).
   */
  async installExtension(request: ExtensionInstallRequest): Promise<ExtensionInstallResponse> {
    return this.request('/extensions/install', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Removes an Extension from the caller's organization.
   *
   * Backed by `POST /api/v1/extensions/uninstall`.
   */
  async uninstallExtension(name: string): Promise<{ extension: string; removed: boolean }> {
    return this.request('/extensions/uninstall', {
      method: 'POST',
      body: JSON.stringify({ name }),
    });
  }

  /**
   * An installed Extension's parts: requests, approvals and effective grants.
   *
   * Backed by `GET /api/v1/extensions/{name}/grants`.
   */
  async getExtensionGrants(name: string): Promise<ExtensionGrantsResponse> {
    return this.request(`/extensions/${encodeURIComponent(name)}/grants`);
  }

  /**
   * Approves, narrows or denies parts of an installed Extension.
   *
   * Backed by `PUT /api/v1/extensions/{name}/grants`.
   */
  async setExtensionApprovals(
    name: string,
    request: ExtensionApprovalsRequest,
  ): Promise<ExtensionGrantsResponse> {
    return this.request(`/extensions/${encodeURIComponent(name)}/grants`, {
      method: 'PUT',
      body: JSON.stringify(request),
    });
  }

  /**
   * Revokes one grant of a part of an installed Extension.
   *
   * Backed by `POST /api/v1/extensions/{name}/grants/revoke`.
   */
  async revokeExtensionGrant(
    name: string,
    request: ExtensionRevokeRequest,
  ): Promise<ExtensionGrantsResponse> {
    return this.request(`/extensions/${encodeURIComponent(name)}/grants/revoke`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // Extensions Management (EX5 — `/api/v1/extensions`)
  // ===========================================================================

  /**
   * Lists the effective default Extension set plus the installed store.
   *
   * Backed by `GET /api/v1/extensions`. The `default` list is the layered set after
   * the monotonic policy floor; `installed` is the local store; `clamped` names
   * privileged grants the policy floor clamped.
   *
   * @returns The effective default set and installed store
   */
  async listExtensions(): Promise<ExtensionsListResponse> {
    return this.request('/extensions');
  }

  /**
   * Gets an Extension's parsed manifest summary (capability audit surface).
   *
   * Backed by `GET /api/v1/extensions/{name}`.
   *
   * @param name - The Extension name
   * @returns The Extension's manifest summary
   */
  async getExtra(name: string): Promise<ExtensionInfo> {
    return this.request(`/extensions/${encodeURIComponent(name)}`);
  }

  /**
   * Adds an Extension to the `[extensions] default` set at the chosen scope.
   *
   * Backed by `POST /api/v1/extensions`. The scope defaults to `user` server-side.
   *
   * @param request - The Extension reference plus optional scope/source
   * @returns The mutation result, including any policy-floor warning
   */
  async addExtra(request: AddExtensionRequest): Promise<ExtensionsMutationResponse> {
    return this.request('/extensions', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Removes an Extension from the `[extensions] default` set at the chosen scope.
   *
   * Backed by `DELETE /api/v1/extensions/{name}`. Pass `purge` to also delete the
   * Extension's files from the local store.
   *
   * @param name - The Extension name to remove
   * @param options - Optional scope (`user` default) and purge flag
   * @returns The mutation result
   */
  async removeExtra(
    name: string,
    options?: { scope?: string; purge?: boolean },
  ): Promise<ExtensionsMutationResponse> {
    const searchParams = new URLSearchParams();
    if (options?.scope) searchParams.set('scope', options.scope);
    if (options?.purge) searchParams.set('purge', 'true');
    const query = searchParams.toString();
    return this.request(`/extensions/${encodeURIComponent(name)}${query ? `?${query}` : ''}`, {
      method: 'DELETE',
    });
  }

  /**
   * Gets an Extension's `[[options]]` schema plus stored + resolved option values
   * (EX13). The schema drives the settings + launch-options dialogs.
   *
   * Backed by `GET /api/v1/extensions/{name}/options`.
   *
   * @param name - The Extension name
   * @returns The options schema and stored/resolved values
   */
  async getExtensionOptions(name: string): Promise<ExtensionOptionsResponse> {
    return this.request(`/extensions/${encodeURIComponent(name)}/options`);
  }

  /**
   * Persists an Extension's option map at the chosen scope (EX13): writes
   * `extensions.{name}.options.{key}` into the `extensions` fragment at
   * `org`/`team`/`workspace`/`repo`. For a `secret-ref` option the value is the
   * vault credential reference — never a plaintext secret.
   *
   * Backed by `PUT /api/v1/extensions/{name}/options`.
   *
   * @param name - The Extension name
   * @param request - The scope + option map to persist
   * @returns The updated options view (schema + stored + resolved)
   */
  async setExtensionOptions(
    name: string,
    request: SetExtensionOptionsRequest,
  ): Promise<ExtensionOptionsResponse> {
    return this.request(`/extensions/${encodeURIComponent(name)}/options`, {
      method: 'PUT',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // Per-scope default editors (EX17 — `/api/v1/extensions/defaults`)
  // ===========================================================================

  /**
   * Reads a scope's enabled Extension set (each entry carrying its `state` + option
   * overrides) plus the computed effective UNION set (EX17). The default editors
   * render this per scope, surfacing a disabled Extension's remediation card.
   *
   * Backed by `GET /api/v1/extensions/defaults?scope=…[&workspaceId=…|&repoId=…]`.
   *
   * @param scope - The scope to read (`org`/`team`/`workspace`/`repo`)
   * @param options - The `workspaceId`/`repoId` selector when the scope needs one
   * @returns The scope's enabled set + the effective union
   */
  async getExtensionDefaults(
    scope: ExtensionOptionsScope,
    options?: { workspaceId?: string; repoId?: number },
  ): Promise<ExtensionDefaultsResponse> {
    const searchParams = new URLSearchParams({ scope });
    if (options?.workspaceId !== undefined)
      searchParams.set('workspaceId', String(options.workspaceId));
    if (options?.repoId !== undefined) searchParams.set('repoId', String(options.repoId));
    return this.request(`/extensions/defaults?${searchParams.toString()}`);
  }

  /**
   * Edits a scope's enabled Extension set (EX17): `add` structured
   * `{ name, version?, options? }` entries and/or `remove` names (removals win),
   * writing the `extensions.<name>.enabled` (and any `extensions.<name>.options.<key>`
   * overrides) keys of the `extensions` config fragment at the chosen scope.
   *
   * Backed by `PUT /api/v1/extensions/defaults`.
   *
   * @param request - The scope + add/remove edit
   * @returns The updated scope set + effective union
   */
  async setExtensionDefaults(
    request: SetExtensionDefaultsRequest,
  ): Promise<ExtensionDefaultsResponse> {
    return this.request('/extensions/defaults', {
      method: 'PUT',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // General config reload (EX15/EX17 — `/api/v1/config/reload`)
  // ===========================================================================

  /**
   * Triggers an admin-gated hot server-config reload (EX15). Omit `subsystems`
   * to reload every reloadable subsystem, or pass `["marketplace"]` to re-scan
   * the signed registry + offered set — the response's `marketplace` result
   * carries the refreshed catalog, the added/removed diff, and the disabled
   * transitions a `removed` entry drove. A non-admin caller is refused (403).
   *
   * Backed by `POST /api/v1/config/reload`.
   *
   * @param request - Optional subsystem selection
   * @returns The per-subsystem reload effects
   */
  async reloadConfig(request?: ConfigReloadRequest): Promise<ConfigReloadResponse> {
    return this.request('/config/reload', {
      method: 'POST',
      body: JSON.stringify(request ?? {}),
    });
  }

  // ===========================================================================
  // Marketplace Catalog Browse (D10 — `/api/v1/marketplace/extensions`)
  // ===========================================================================

  /**
   * Browses the Extensions PUBLISHED in a Marketplace registry — the registry
   * catalog counterpart to {@link listExtensions} (which lists the local store).
   *
   * Backed by `GET /api/v1/marketplace/extensions`. Each returned Extension carries its
   * available versions, publisher id, and the latest version's declared
   * capability-audit surface (MCP hosts, credential scopes, plugins) so the
   * surface can be reviewed before install.
   *
   * @param options - Optional `registry` root to browse (defaults to the
   *   server's workspace `.ah/org/extensions`) and a `q` search term matched against
   *   each Extension's name + description.
   * @returns The published-Extension catalog for the browsed registry
   */
  async browseMarketplace(options?: {
    registry?: string;
    q?: string;
  }): Promise<MarketplaceBrowseResponse> {
    const searchParams = new URLSearchParams();
    if (options?.registry) searchParams.set('registry', options.registry);
    if (options?.q) searchParams.set('q', options.q);
    const query = searchParams.toString();
    return this.request(`/marketplace/extensions${query ? `?${query}` : ''}`);
  }

  // ===========================================================================
  // Per-Extension SKU catalog + entitlement + checkout (PM1/PM2)
  // ===========================================================================

  /**
   * Lists the paid Extension SKU catalog — the price-book rows a paid Extension entitles
   * against. Backed by `GET /api/v1/catalog/extras` (unauthenticated static
   * registry, mirroring `catalog/machine-classes`). Each entry carries its
   * `id` (`extra-*` SKU), display copy, billing `unit`, `priceCents`, and whether
   * it is `selfServe`. Consumed by the in-product Marketplace feature-slot (PM2).
   *
   * @returns The paid Extension SKU catalog
   */
  async listExtensionCatalog(): Promise<ExtensionSku[]> {
    return this.request('/catalog/extras');
  }

  /**
   * Checks an organization's entitlement for a paid Extension SKU. Backed by
   * `GET /api/v1/orgs/:org/entitlements/:sku` (cookie-session; a non-member is
   * denied `403`). Fail-safe: a stale, non-active, or absent entitlement yields
   * `entitled: false` with a `reason`. This is the same endpoint the agent-harbor
   * client gate (EX9) consumes at Extension launch.
   *
   * @param orgId - Organization ID
   * @param sku - The `extra-*` SKU to check
   * @returns The entitlement decision
   */
  async getEntitlement(orgId: string, sku: string): Promise<EntitlementCheck> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/entitlements/${encodeURIComponent(sku)}`,
    );
  }

  /**
   * Creates a Stripe Checkout session for purchasing a paid Extension. Backed by
   * `POST /api/v1/orgs/:org/extensions/:sku/checkout` (cookie-session + CSRF;
   * requires `ManageBilling`). The caller redirects the browser to the returned
   * URL; on completion the platform reconciles the per-SKU entitlement via the
   * signed-projection inbox (a client can never self-assign an entitlement).
   *
   * @param orgId - Organization ID
   * @param sku - The self-serve `extra-*` SKU to purchase
   * @returns Checkout session URL and ID
   */
  async createExtensionCheckout(orgId: string, sku: string): Promise<CheckoutSessionResponse> {
    return this.requestWithCookies(
      `/orgs/${encodeURIComponent(orgId)}/extras/${encodeURIComponent(sku)}/checkout`,
      { method: 'POST' },
    );
  }

  // ===========================================================================
  // Sudo Broker Approvals (M5/M6 — Configurable Sudo Broker)
  // ===========================================================================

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
  async listSudoApprovals(sessionId: string): Promise<SudoApprovalListResponse> {
    return this.request(`/sessions/${sessionId}/sudo-approvals`);
  }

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
  async resolveSudoApproval(
    sessionId: string,
    requestId: number,
    request: ResolveSudoApprovalRequest,
  ): Promise<ResolveSudoApprovalResponse> {
    return this.request(`/sessions/${sessionId}/sudo-approvals/${requestId}/decision`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // Egress (Domain) Broker Approvals (EG1 — Configurable Egress Broker)
  // ===========================================================================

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
  async listDomainApprovals(sessionId: string): Promise<DomainApprovalListResponse> {
    return this.request(`/sessions/${sessionId}/domain-approvals`);
  }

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
  async resolveDomainApproval(
    sessionId: string,
    requestId: number,
    request: ResolveDomainApprovalRequest,
  ): Promise<ResolveDomainApprovalResponse> {
    return this.request(`/sessions/${sessionId}/domain-approvals/${requestId}/decision`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // Interactive Login Requests
  // ===========================================================================

  /**
   * Lists login requests, optionally filtered by status.
   *
   * Backed by `GET /api/v1/login-requests`. A `LoginRequest` is a durable,
   * top-level resource that turns a missing/expired provider session into a
   * user-visible Inbox task; the WebUI blocked-bucket "LOGIN REQUIRED" card
   * surfaces `pending` requests. See
   * `specs/Interactive-Login-Requests.md`.
   *
   * @param status - Optional status filter (e.g. `pending`)
   * @returns The matching login requests
   */
  async listLoginRequests(status?: string): Promise<LoginRequestListResponse> {
    const query = status ? `?status=${encodeURIComponent(status)}` : '';
    return this.request(`/login-requests${query}`);
  }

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
  async getLoginRequest(requestId: string): Promise<LoginRequest> {
    return this.request(`/login-requests/${requestId}`);
  }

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
  async transitionLoginRequest(
    requestId: string,
    request: TransitionLoginRequest,
  ): Promise<TransitionLoginResponse> {
    return this.request(`/login-requests/${requestId}/transition`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  // ===========================================================================
  // Approval requests (specs/Interactive-Login-Requests.md § Approval requests)
  // ===========================================================================

  /**
   * Lists approval requests, optionally by status and session.
   *
   * Backed by `GET /api/v1/approval-requests`. The inbox card for an
   * `approval_request` item loads the step's exact content, evidence, expiry
   * and required category here (the inbox item carries only a summary).
   *
   * @param status - Optional status filter (e.g. `pending`)
   * @param sessionId - Optional session filter
   */
  async listApprovalRequests(
    status?: string,
    sessionId?: string,
  ): Promise<ApprovalRequestListResponse> {
    const params = new URLSearchParams();
    if (status) params.set('status', status);
    if (sessionId) params.set('sessionId', sessionId);
    const query = params.toString();
    return this.request(`/approval-requests${query ? `?${query}` : ''}`);
  }

  /**
   * Decides an approval request: approve, edit-and-approve (`editedText`, text
   * steps only) or reject (`reason` required).
   *
   * Backed by `POST /api/v1/approval-requests/{id}/decision`.
   */
  async decideApprovalRequest(
    requestId: string,
    decision: ApprovalDecisionRequest,
  ): Promise<ApprovalRequest> {
    return this.request(`/approval-requests/${encodeURIComponent(requestId)}/decision`, {
      method: 'POST',
      body: JSON.stringify(decision),
    });
  }

  /**
   * Withdraws an approval request; for a granted step in its cancel window this
   * is the cancellation. Backed by `POST /api/v1/approval-requests/{id}/withdraw`.
   */
  async withdrawApprovalRequest(requestId: string, reason?: string): Promise<ApprovalRequest> {
    return this.request(`/approval-requests/${encodeURIComponent(requestId)}/withdraw`, {
      method: 'POST',
      body: JSON.stringify(reason ? { reason } : {}),
    });
  }

  // ===========================================================================
  // The capability policy (specs/Interactive-Login-Requests.md APR-AREQ7 to
  // APR-AREQ11)
  // ===========================================================================

  /**
   * The organization's policy and a workspace's (the tenant default without
   * `workspace`). Backed by `GET /api/v1/capability-policy`.
   */
  async getCapabilityPolicy(workspace?: string): Promise<CapabilityPolicy[]> {
    const query = workspace ? `?workspace=${encodeURIComponent(workspace)}` : '';
    return this.request(`/capability-policy${query}`);
  }

  /**
   * Sets the fields `update` names; the others keep their values. `revision`
   * goes in `If-Match`, so a change based on an older revision is refused
   * with 409. Backed by `PUT /api/v1/capability-policy/{scope}`.
   */
  async putCapabilityPolicy(
    scope: 'org' | 'workspace',
    update: CapabilityPolicyUpdate,
    options: { workspace?: string; revision?: number } = {},
  ): Promise<CapabilityPolicy> {
    const query = options.workspace ? `?workspace=${encodeURIComponent(options.workspace)}` : '';
    return this.request(`/capability-policy/${scope}${query}`, {
      method: 'PUT',
      body: JSON.stringify(update),
      headers: options.revision === undefined ? {} : { 'If-Match': `"${options.revision}"` },
    });
  }

  /**
   * A JSON merge patch of the policy, in which `null` removes an entry.
   * Backed by `PATCH /api/v1/capability-policy/{scope}`.
   */
  async patchCapabilityPolicy(
    scope: 'org' | 'workspace',
    patch: Record<string, unknown>,
    options: { workspace?: string; revision?: number } = {},
  ): Promise<CapabilityPolicy> {
    const query = options.workspace ? `?workspace=${encodeURIComponent(options.workspace)}` : '';
    return this.request(`/capability-policy/${scope}${query}`, {
      method: 'PATCH',
      body: JSON.stringify(patch),
      headers: {
        'Content-Type': 'application/merge-patch+json',
        ...(options.revision === undefined ? {} : { 'If-Match': `"${options.revision}"` }),
      },
    });
  }

  /**
   * What a merge patch of the policy would change, without writing it: every
   * capability whose effective effect would change, whether saving needs the
   * person's confirmation (`os` or `passkey`), and the unattended entries with
   * no limits. Backed by `POST /api/v1/capability-policy/{scope}/preview`.
   */
  async previewCapabilityPolicy(
    scope: 'org' | 'workspace',
    patch: Record<string, unknown>,
    options: { workspace?: string; revision?: number } = {},
  ): Promise<PolicyPreview> {
    const query = options.workspace ? `?workspace=${encodeURIComponent(options.workspace)}` : '';
    return this.request(`/capability-policy/${scope}/preview${query}`, {
      method: 'POST',
      body: JSON.stringify(patch),
      headers: options.revision === undefined ? {} : { 'If-Match': `"${options.revision}"` },
    });
  }

  /** The presets and their entries. Backed by `GET /api/v1/capability-policy/presets`. */
  async listPolicyPresets(): Promise<PresetDescription[]> {
    return this.request('/capability-policy/presets');
  }

  /**
   * The capability registry; with `workspace` (`ws_<ULID>` or `default`)
   * each capability's effects. Backed by `GET /api/v1/capabilities`.
   */
  async listCapabilities(workspace?: string): Promise<CapabilitySummary[]> {
    const query = workspace ? `?workspace=${encodeURIComponent(workspace)}` : '';
    return this.request(`/capabilities${query}`);
  }

  /**
   * The pending requests the policy in force would settle. Backed by
   * `GET /api/v1/capability-policy/workspace/pending-settlements`.
   */
  async listPendingSettlements(workspace?: string): Promise<PendingSettlements> {
    const query = workspace ? `?workspace=${encodeURIComponent(workspace)}` : '';
    return this.request(`/capability-policy/workspace/pending-settlements${query}`);
  }

  /**
   * Settles the selected ones, each as the caller's own approval (with the
   * per-request confirmation an approval by hand needs); nothing else is
   * settled. Backed by `POST /api/v1/capability-policy/workspace/pending-settlements`.
   */
  async settlePendingRequests(
    requestIds: string[],
    workspace?: string,
  ): Promise<PendingSettlements> {
    const query = workspace ? `?workspace=${encodeURIComponent(workspace)}` : '';
    return this.request(`/capability-policy/workspace/pending-settlements${query}`, {
      method: 'POST',
      body: JSON.stringify({ requestIds }),
    });
  }

  // ===========================================================================
  // The hosted person credential (specs/Interactive-Login-Requests.md APR-AREQ6)
  // ===========================================================================

  /**
   * Starts registering a passkey of the signed-in person (hosted deployments;
   * the browser session only). Backed by
   * `POST /api/v1/person-passkeys/registration/options`.
   */
  async personPasskeyRegistrationOptions(): Promise<PersonPasskeyOptions> {
    return this.request('/person-passkeys/registration/options', {
      method: 'POST',
      body: JSON.stringify({}),
    });
  }

  /**
   * Finishes registering a passkey with the credential
   * `navigator.credentials.create()` returned. Backed by
   * `POST /api/v1/person-passkeys/registration`.
   */
  async registerPersonPasskey(body: RegisterPersonPasskey): Promise<PersonPasskeyRegistered> {
    return this.request('/person-passkeys/registration', {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  /**
   * Starts an assertion confirming `purpose` (for `approval_request`, the
   * challenge carries `requestId`). Backed by
   * `POST /api/v1/person-passkeys/assertion/options`.
   */
  async personPasskeyAssertionOptions(
    request: PersonPasskeyAssertionOptionsRequest,
  ): Promise<PersonPasskeyOptions> {
    return this.request('/person-passkeys/assertion/options', {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Finishes an assertion with the credential `navigator.credentials.get()`
   * returned; the server then holds the confirmation the decision, surface or
   * payment-grant route accepts. Backed by `POST /api/v1/person-passkeys/assertion`.
   */
  async assertPersonPasskey(body: PersonPasskeyAssertion): Promise<PersonPasskeyConfirmation> {
    return this.request('/person-passkeys/assertion', {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  // ===========================================================================
  // Prepared compute orders (specs/Fleet-Balance/Compute-Remedies.md § 7,
  // FBAL-AREQ9)
  // ===========================================================================

  /**
   * Prepares the order of an acquisition review's recommendation and raises it
   * as an approval request (FBAL-AREQ9).
   *
   * Backed by `POST /api/v1/compute-orders`. The request needs `spend.approve`,
   * and a lease, colocation or contract also needs `legal.approve`. A person
   * holding every required category decides it, unless the session holds a
   * grant for each: `pay` (within its caps and payees) for `spend.approve`, and
   * `sign` for `legal.approve`; then it completes on those grants after their
   * cancel window (`request.coveredBy`, `request.alsoCoveredBy`). With `pay`
   * alone a lease still waits for a person. The delivery or hosting details
   * come from the organization's acquisition document, never from the body;
   * without that document the server answers `409`.
   */
  async createComputeOrder(body: CreateComputeOrder): Promise<ComputeOrder> {
    return this.request('/compute-orders', {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  /**
   * Reads a compute order: its approval request and whether the machines it
   * bought have enrolled (`order.verification`).
   *
   * Backed by `GET /api/v1/compute-orders/{id}`, where `id` is the approval
   * request's id; `404` when that request carries no order.
   */
  async getComputeOrder(id: string): Promise<ComputeOrder> {
    return this.request(`/compute-orders/${encodeURIComponent(id)}`);
  }

  /**
   * Creates a top-level login request, provisioning a live login surface.
   *
   * Backed by `POST /api/v1/login-requests`. The WebUI "Add account" flow calls
   * this after the viewer picks a provider; the daemon marks the request
   * `pending` and (when auto-provisioning is enabled) spawns a real system
   * Chromium the viewer drives via the returned {@link LoginSurfaceResponse}.
   *
   * @param request - Provider + managed profile the login must land in
   * @returns The created login request id, provider, status, and links
   */
  async createLoginRequest(request: CreateLoginRequest): Promise<CreateLoginResponse> {
    return this.request(`/login-requests`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Resolves the viewer-centric surface for a pending login request.
   *
   * Backed by `GET /api/v1/login-requests/{id}/surface`. For a `remote_view`
   * surface the `handle` is the request-scoped, same-origin `/novnc/{id}/…`
   * path the WebUI loads in an `<iframe>`. Poll this after
   * {@link createLoginRequest} until a `handle` appears (the surface is live).
   *
   * @param requestId - Login request id
   * @param viewer - Optional viewer-environment hints for surface selection
   * @returns The selected surface kind and (for remote view) its handle
   */
  async getLoginSurface(
    requestId: string,
    viewer?: LoginSurfaceViewerQuery,
  ): Promise<LoginSurfaceResponse> {
    const params = new URLSearchParams();
    if (viewer?.onAhHost) params.set('onAhHost', 'true');
    if (viewer?.hasLocalDisplay) params.set('hasLocalDisplay', 'true');
    const query = params.toString() ? `?${params.toString()}` : '';
    return this.request(`/login-requests/${requestId}/surface${query}`);
  }

  /**
   * Lists every provider an account can be added for, in display order.
   *
   * Backed by `GET /api/v1/login-capabilities` (specs/Account-Onboarding.md
   * OB6), so the Add-account picker is data rather than a hard-coded list.
   *
   * @returns The providers with their preferred onboarding method
   */
  async getLoginProviders(): Promise<LoginProvidersResponse> {
    return this.request(`/login-capabilities`);
  }

  /**
   * Fetches the per-provider login capabilities that drive the Add-account
   * consent step (benefit headline + hard-credential grant options).
   *
   * Backed by `GET /api/v1/login-capabilities/{provider}`. The WebUI renders its
   * checkboxes from this descriptor so copy and available options are data, not
   * hardcoded UI. See `specs/Hard-Credential-Enrollment-and-Transfer.md` §1.2.
   *
   * @param provider - Provider key (`chatgpt` / `claude` / `gemini` / …)
   * @returns The provider's consent descriptor
   */
  async getLoginCapabilities(provider: string): Promise<LoginCapabilitiesResponse> {
    return this.request(`/login-capabilities/${encodeURIComponent(provider)}`);
  }

  /**
   * Adds an account with a key-shaped onboarding method: the server checks the
   * key with the provider and stores it only if accepted.
   *
   * Backed by `POST /api/v1/accounts` (specs/Account-Onboarding.md OB5). The
   * response never contains a submitted field; refusals answer 400 (a missing
   * or unknown field), 409 (label taken), 422 (key refused) or 503 (provider
   * unreachable), each naming the dashboard to act on.
   *
   * @param request - The provider, method, label and fields
   * @returns What was stored and how the key was checked
   */
  async createAccount(request: CreateAccountRequest): Promise<CreateAccountResponse> {
    return this.request(`/accounts`, {
      method: 'POST',
      body: JSON.stringify(request),
    });
  }

  /**
   * Reads the enrollment step of a login request: which requested hard
   * credentials (passkey / TOTP / email channel / setup-token) are pending,
   * established or failed, and the command that runs them.
   *
   * Backed by `GET /api/v1/login-requests/{id}/enrollment`. Metadata only. The
   * ceremonies are not started from the server: they run on the host that holds
   * the account's browser profile and vault, in a window the developer sees, so
   * the WebUI shows the returned `command` and polls this for progress. See
   * `specs/Hard-Credential-Enrollment-and-Transfer.md` §1.5.2.
   *
   * @param requestId - Login request id
   */
  async getLoginEnrollment(requestId: string): Promise<LoginEnrollmentStatusResponse> {
    return this.request(`/login-requests/${requestId}/enrollment`);
  }

  /**
   * Sends a viewer-liveness heartbeat for a login request's surface.
   *
   * Backed by `POST /api/v1/login-requests/{id}/surface/heartbeat`. The WebUI
   * surface panel pings this on a ~10s interval while mounted; each ping keeps
   * the surface warm (resetting the idle-reap grace) and respawns it on view if
   * it was reaped while idle. See `specs/Login-Surface-Lifecycle.md`.
   *
   * @param requestId - Login request id
   */
  async heartbeatLoginSurface(requestId: string): Promise<void> {
    await this.request(`/login-requests/${requestId}/surface/heartbeat`, {
      method: 'POST',
    });
  }

  // ===========================================================================
  // Session-Sharing M9 — Moderated Driving (Suggest-and-Approve)
  // ===========================================================================

  /**
   * Submits a moderated-driving proposal for a session.
   *
   * Backed by `POST /api/v1/sessions/{id}/suggestions`. A `suggest`-mode
   * participant proposes a message; it is NOT delivered to the agent but held
   * as a pending {@link Suggestion} for an approver (unless the approval policy
   * auto-approves it). See `specs/Session-Sharing.md` §"Moderated
   * Driving (Suggest-and-Approve)".
   *
   * @param sessionId - The session the proposal targets
   * @param body - The proposal content
   * @returns The persisted proposal and whether it auto-approved on submit
   */
  async submitSuggestion(
    sessionId: string,
    body: SubmitSuggestionRequest,
  ): Promise<SubmitSuggestionResponse> {
    return this.request(`/sessions/${sessionId}/suggestions`, {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  /**
   * Lists a session's proposals, defaulting to the pending approver queue.
   *
   * Backed by `GET /api/v1/sessions/{id}/suggestions`. Pass `status: 'all'` to
   * include resolved proposals; omit for the `pending` queue the approver card
   * surfaces.
   *
   * @param sessionId - The session whose queue to list
   * @param status - Optional status filter (`pending` default, or `all`)
   * @returns The matching proposals
   */
  async listSuggestions(sessionId: string, status?: string): Promise<ListSuggestionsResponse> {
    const query = status ? `?status=${encodeURIComponent(status)}` : '';
    return this.request(`/sessions/${sessionId}/suggestions${query}`);
  }

  /**
   * Approves a pending proposal, delivering it to the agent.
   *
   * Backed by `POST /api/v1/sessions/{id}/suggestions/{sid}/approve`. Passing an
   * `editedBody` turns the approve into **edit-and-approve** — the edited text
   * is delivered instead of the original proposal, with nested attribution
   * `[from: X (suggested), approved by Y]`.
   *
   * @param sessionId - The session the proposal belongs to
   * @param suggestionId - The proposal id
   * @param body - Optional `editedBody` for edit-and-approve
   * @returns The resolved proposal and delivery result
   */
  async approveSuggestion(
    sessionId: string,
    suggestionId: string,
    body: ApproveSuggestionRequest = {},
  ): Promise<ResolveSuggestionResponse> {
    return this.request(`/sessions/${sessionId}/suggestions/${suggestionId}/approve`, {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }

  /**
   * Dismisses a pending proposal without delivering it.
   *
   * Backed by `POST /api/v1/sessions/{id}/suggestions/{sid}/dismiss`.
   *
   * @param sessionId - The session the proposal belongs to
   * @param suggestionId - The proposal id
   * @param body - Optional dismiss `reason` returned to the suggester
   * @returns The resolved proposal (never delivered)
   */
  async dismissSuggestion(
    sessionId: string,
    suggestionId: string,
    body: DismissSuggestionRequest = {},
  ): Promise<ResolveSuggestionResponse> {
    return this.request(`/sessions/${sessionId}/suggestions/${suggestionId}/dismiss`, {
      method: 'POST',
      body: JSON.stringify(body),
    });
  }
}

function toUint8Array(buffer: RecordingAppendRequest['frames']): Uint8Array {
  if (buffer instanceof Uint8Array) {
    return buffer;
  }
  if (ArrayBuffer.isView(buffer)) {
    return new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
  }
  if (buffer instanceof ArrayBuffer) {
    return new Uint8Array(buffer);
  }
  return Uint8Array.from(buffer);
}

function toArrayBuffer(buffer: Uint8Array): ArrayBuffer {
  const copy = new Uint8Array(buffer.byteLength);
  copy.set(buffer);
  return copy.buffer;
}

function countLengthPrefixedFrames(buffer: Uint8Array): number | undefined {
  let offset = 0;
  let count = 0;

  while (offset < buffer.byteLength) {
    if (offset + 4 > buffer.byteLength) {
      return undefined;
    }
    const view = new DataView(buffer.buffer, buffer.byteOffset + offset, 4);
    const frameLength = view.getUint32(0, true);
    offset += 4;
    if (offset + frameLength > buffer.byteLength) {
      return undefined;
    }
    offset += frameLength;
    count += 1;
  }

  return count;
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
