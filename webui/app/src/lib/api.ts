/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * API client for the Agent Harbor REST service.
 *
 * This module re-exports the shared @agent-harbor/rest-client package
 * with the appropriate base URL configuration for the webui.
 *
 * - Browser: Uses '/api/v1' (proxied by SSR server to access point daemon)
 * - SSR: Uses 'http://localhost:3001/api/v1' (direct call to SSR server's proxy)
 */

// Re-export all types from the shared package for backwards compatibility
export type {
  // Configuration types
  Repository,
  Runtime,
  Agent,
  Delivery,
  OutputConfig,
  // Task types
  CreateTaskRequest,
  CreateTaskResponse,
  // Session types
  SessionStatus,
  Session,
  SessionBranchRequest,
  SessionBranchResponse,
  TaskSessionInfo,
  TaskSessionsResponse,
  SessionPromptRequest,
  SessionPromptResponse,
  SessionsListResponse,
  // Event types
  SessionEvent,
  StatusEvent,
  LogEvent,
  ProgressEvent,
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionEventHandler,
  // Harness event types
  SubAgentEvent,
  DelegationEvent,
  OrchestrationEvent,
  LlmRequestEvent,
  ContextFilesEvent,
  // Log types
  LogEntry,
  LogsResponse,
  // Metadata types
  AgentType,
  RuntimeType,
  RepositoryItem,
  RepositoriesListResponse,
  // Draft types
  DraftCreate,
  DraftTask,
  DraftUpdate,
  // Feedback types
  FeedbackPriority,
  FeedbackType,
  FeedbackOption,
  FeedbackRequest,
  FeedbackResponse,
  // Executor types (M12)
  OsExecutorCount,
  ExecutorSummaryResponse,
  // Fleet availability types (M12.3)
  OsAvailability,
  FleetAvailabilityQuery,
  FleetAvailabilityResponse,
  // Milestone progress types (M13)
  DeliverableCounts,
  VerificationCounts,
  MilestoneDetail,
  MilestoneSummary,
  MilestoneFileProgress,
  PendingFeedbackItem,
  MilestoneProgressResponse,
  // Feedback list/respond types (REST API)
  FeedbackStatus,
  FeedbackLinks,
  FeedbackResponseItem,
  FeedbackListResponse,
  RespondToFeedbackRequest,
  RespondToFeedbackResponse,
  // Semantic search types
  SemanticSearchStatusResponse,
  SemanticSearchRequest,
  SemanticSearchResponse,
  DocumentMeta,
  MatchType,
  RankedResult,
  // Task diff types
  TaskDiffResponse,
  // AgentFS snapshot types
  ListSnapshotsQuery,
  CreateSnapshotRequest,
  SnapshotReference,
  SessionForkPoint,
  SnapshotMetadata,
  ListSnapshotsResponse,
  DeleteSnapshotResponse,
  SnapshotDiffResponse,
  SnapshotDiffFileStat,
  SessionTimelineRecording,
  SessionFsSnapshotRef,
  SessionFsSnapshot,
  SessionMoment,
  SessionTimelineResponse,
  CreateSessionFsSnapshotRequest,
  ListSessionFsSnapshotsQuery,
  ListSessionFsSnapshotsResponse,
  CreateSessionMomentRequest,
  SessionSeekRequest,
  SessionSeekResponse,
  SessionBranchFromMomentRequest,
  SessionBranchFromMomentResponse,
  SessionBranchSummary,
  SessionBranchesResponse,
  SessionSummarizeRequest,
  SessionSummarizeResponse,
  SessionRecordingQuery,
  SessionRecordingEvent,
  SessionRecordingResponse,
  ListAgentFsBranchesQuery,
  CreateAgentFsBranchRequest,
  AgentFsBranchReference,
  SessionReference,
  AgentFsBranchInfo,
  ListAgentFsBranchesResponse,
  AgentFsBranchDiffResponse,
  SessionDiffResponse,
  ListSessionFilesQuery,
  SessionFileQuery,
  SessionFileDiffQuery,
  SessionFileMetadata,
  ListSessionFilesResponse,
  SessionFileDiffResponse,
  SessionFileDocument,
  // Error type
  ApiError,
  // Conversation export types
  ConversationExportDownloadFormat,
  ConversationExportDocument,
  // User preferences types
  OpenIdePreference,
  UserPreferences,
} from '@agent-harbor/rest-client';

// Re-export error classes
export { ApiClientError, TimeoutError, NetworkError } from '@agent-harbor/rest-client';

// Re-export type guards for session events
export {
  isStatusEvent,
  isLogEvent,
  isProgressEvent,
  isThinkingEvent,
  isToolExecutionEvent,
  isFileEditEvent,
  isFileReadEvent,
  isUserInputEvent,
  isPlanEvent,
  isTurnCompleteEvent,
  isDiffEvent,
  isErrorEvent,
  isSubAgentEvent,
  isDelegationEvent,
  isOrchestrationEvent,
  isLlmRequestEvent,
  isContextFilesEvent,
} from '@agent-harbor/rest-client';

// Re-export additional event types for M0.5
export type {
  SessionFileReadEvent,
  SessionUserInputEvent,
  SessionPlanEvent,
  SessionTurnCompleteEvent,
  SessionDiffEvent,
  SessionErrorEvent,
  OutputMetrics,
  PipelineStage,
} from '@agent-harbor/rest-client';

// Re-export auth types (M2)
export type {
  SignUpRequest,
  SignInRequest,
  SignInResponse,
  RefreshTokenRequest,
  ResetPasswordRequest,
  ResetPasswordConfirmRequest,
  AuthMessageResponse,
} from '@agent-harbor/rest-client';

// Re-export organization types (M3)
export type {
  CreateOrgRequest,
  OrgResponse,
  InviteMembersRequest,
} from '@agent-harbor/rest-client';

// Re-export organization settings types (M13)
export type {
  OrgSettings,
  UpdateOrgRequest,
  DeleteOrgConfirmation,
} from '@agent-harbor/rest-client';

// Re-export team management types (M5)
export type {
  OrgMember,
  ChangeRoleRequest,
  Invitation,
  SendInvitationRequest,
} from '@agent-harbor/rest-client';

// Re-export subscription & billing types (M7)
export type {
  SubscriptionInfo,
  PaymentMethod,
  CheckoutSessionResponse,
  PortalSessionResponse,
} from '@agent-harbor/rest-client';

// Re-export billing & invoice types (M8)
export type { Invoice, BillingPeriodSummary } from '@agent-harbor/rest-client';

// Re-export usage dashboard types (M9)
export type {
  UsageDataPoint,
  SeatUsageData,
  ExecutorUsageData,
  UsageExportParams,
} from '@agent-harbor/rest-client';

// Re-export managed executor types (M11)
export type {
  MachineClass,
  ManagedExecutor,
  ProvisionExecutorRequest,
} from '@agent-harbor/rest-client';

// Re-export admin panel types (M12)
export type {
  AdminCustomer,
  AdminCustomerDetail,
  AdminExecutorFleetItem,
  RevenueMetrics,
} from '@agent-harbor/rest-client';

// Import the factory function to create our configured client
import { createApiClient } from '@agent-harbor/rest-client';

// API base URL - proxy-based architecture
// The SSR server proxies all /api/v1/* requests to the access point daemon
// Client uses relative URLs; SSR uses absolute localhost URLs
const SSR_SERVER_URL =
  typeof process !== 'undefined' ? process.env?.['SSR_SERVER_URL']?.replace(/\/$/, '') : undefined;

const API_BASE =
  typeof window !== 'undefined'
    ? '/api/v1' // Browser: use proxy
    : `${SSR_SERVER_URL ?? 'http://localhost:3001'}/api/v1`; // SSR: call SSR server's proxy

/**
 * Pre-configured API client instance for the webui.
 *
 * Uses the appropriate base URL depending on the runtime environment
 * (browser vs SSR).
 */
export const apiClient = createApiClient(API_BASE);
