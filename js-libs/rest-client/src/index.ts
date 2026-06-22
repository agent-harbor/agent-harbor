/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * @agent-harbor/rest-client - Shared REST API client for Agent Harbor.
 *
 * This package provides a typed client for interacting with the Agent Harbor
 * REST API, including task creation, session management, and metadata operations.
 *
 * @example
 * ```typescript
 * import { createApiClient, ApiClientError } from '@agent-harbor/rest-client';
 *
 * const client = createApiClient('http://localhost:8080/api/v1');
 *
 * try {
 *   const response = await client.createTask({
 *     prompt: 'Fix the bug',
 *     repo: { mode: 'git', url: 'https://github.com/example/repo' },
 *     runtime: { type: 'devcontainer' },
 *     agent: { type: 'claude-code', version: 'latest' },
 *     output: { format: 'stream-json', flavor: 'ah' },
 *   });
 *   console.log('Created sessions:', response.session_ids);
 * } catch (error) {
 *   if (error instanceof ApiClientError) {
 *     console.error('API error:', error.message);
 *   }
 * }
 * ```
 *
 * @packageDocumentation
 */

// Re-export client class and factory function
export {
  ApiClient,
  createApiClient,
  // Browser cookie-session CSRF helpers
  CSRF_COOKIE_NAME,
  CSRF_HEADER,
  readCookie,
  // Task executor helper functions
  isElectronContext,
  getDefaultTaskExecutor,
  createNativeExecutor,
  createAgentHarborExecutor,
} from './client.js';
export type { ApiClientOptions } from './client.js';

// Re-export error types
export { ApiClientError, TimeoutError, NetworkError } from './errors.js';
export type { ApiError } from './errors.js';

// Re-export all types
export type {
  // Task executor types
  TaskExecutorEngine,
  NodejsInterpreter,
  TaskExecutorRequest,
  // Configuration types
  Repository,
  Runtime,
  WorkspaceConfig,
  Agent,
  Delivery,
  OutputConfig,
  OperatingSystem,
  OsRequirement,
  FleetShape,
  LeaderPreference,
  FleetConfig,
  // Task types
  CreateTaskRequest,
  CreateTaskResponse,
  TaskResponse,
  TaskStatus,
  // Task-associated context files (loop-driver-managed workspace files)
  ContextFile,
  ContextFileSource,
  ListContextFilesResponse,
  AppendContextFileRequest,
  // Session types
  SessionStatus,
  Session,
  SessionsListResponse,
  VcsConfig,
  CreateSessionRequest,
  CreateSessionResponse,
  AhrFrameBuffer,
  RecordingAppendRequest,
  RecordingAppendResponse,
  RecordingFinalizeRequest,
  RecordingFinalizeResponse,
  // Event types
  SessionEvent,
  StatusEvent,
  LogEvent,
  ProgressEvent,
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionFileReadEvent,
  SessionUserInputEvent,
  SessionPlanEvent,
  SessionPlanEntry,
  PlanPriority,
  PlanStatus,
  SessionTurnCompleteEvent,
  SessionDiffEvent,
  SessionErrorEvent,
  SubAgentEvent,
  DelegationEvent,
  OrchestrationEvent,
  LlmRequestEvent,
  ContextFilesEvent,
  OutputMetrics,
  PipelineStage,
  SessionEventHandler,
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
  FeedbackAttachmentType,
  FeedbackAttachment,
  FeedbackOption,
  FeedbackRequest,
  FeedbackResponse,
  FeedbackListResponse,
  // Auth types
  SignUpRequest,
  SignInRequest,
  SignInResponse,
  AuthClientType,
  AuthUser,
  BrowserSignInResponse,
  AcceptInvitationResponse,
  RefreshTokenRequest,
  ResetPasswordRequest,
  ResetPasswordConfirmRequest,
  AuthMessageResponse,
  // Organization types
  CreateOrgRequest,
  OrgResponse,
  InviteMembersRequest,
  // Organization settings types (M13)
  OrgSettings,
  UpdateOrgRequest,
  DeleteOrgConfirmation,
  // Team management types (M5)
  OrgRole,
  OrgMember,
  ChangeRoleRequest,
  Invitation,
  SendInvitationRequest,
  // Subscription & billing types (M7)
  SubscriptionInfo,
  PaymentMethod,
  CheckoutSessionResponse,
  PortalSessionResponse,
  // Billing & invoice types (M8)
  Invoice,
  BillingPeriodSummary,
  // Usage dashboard types (M9)
  UsageDataPoint,
  SeatUsageData,
  ExecutorUsageData,
  UsageExportParams,
  // Managed executor types (M11)
  MachineClass,
  ManagedExecutor,
  ProvisionExecutorRequest,
  // Executor types (M12)
  OsExecutorCount,
  ExecutorSummaryResponse,
  // Fleet availability types (M12.3)
  OsAvailability,
  FleetAvailabilityQuery,
  FleetAvailabilityResponse,
  // Workspace types
  Workspace,
  WorkspaceDetail,
  CreateWorkspaceRequest,
  // Memory types
  MemoryType,
  MemoryFile,
  MemoryFileContent,
  MemorySearchResult,
  // Semantic search types
  SearchResultType,
  SearchResult,
  SearchResponse,
  SemanticSearchStatusResponse,
  SemanticSearchRequest,
  SemanticSearchResponse,
  DocumentMeta,
  MatchType,
  RankedResult,
  // Admin panel types (M12)
  AdminCustomer,
  AdminCustomerDetail,
  AdminExecutorFleetItem,
  RevenueMetrics,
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
  CreateFeedbackRequest,
  CreateFeedbackResponse,
  FeedbackResponseItem,
  RespondToFeedbackRequest,
  RespondToFeedbackResponse,
  FeedbackContentFile,
  FeedbackContentListResponse,
  FeedbackContentPutResponse,
  // Feature catalog types
  FeatureEntry,
  FeatureStatusCounts,
  FeatureCatalogResponse,
  // Task session types (session graph)
  TaskSessionInfo,
  TaskSessionsResponse,
  SessionPromptRequest,
  SessionPromptResponse,
  // Task diff types
  TaskDiffResponse,
  VoiceAssistantReportRequest,
  VoiceAssistantReportStatus,
  VoiceCallAssistantAudioEventResponse,
  VoiceCallChunkJsonRequest,
  VoiceCallChunkResponse,
  VoiceCallEndedEventResponse,
  VoiceCallEventResponse,
  VoiceCallFinalizeResponse,
  VoiceCallLlmProviderRequest,
  VoiceCallReconnectResponse,
  VoiceCallSource,
  VoiceCallStartRequest,
  VoiceCallStartResponse,
  VoiceCallUserTurnEventResponse,
  VoiceChannelAdapterContextRequest,
  VoiceChannelContextRequest,
  VoiceConsentRequest,
  VoiceDesktopContextRequest,
  VoiceParticipantContextRequest,
  VoiceSourceContextRequest,
  VoiceTelegramContextRequest,
  VoiceWebUiContextRequest,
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
  // AgentFS branch types
  ListAgentFsBranchesQuery,
  CreateAgentFsBranchRequest,
  AgentFsImportMaterializationMode,
  CreateAgentFsImportRequest,
  CreateAgentFsImportResponse,
  CreateAgentFsShareRequest,
  CreateAgentFsShareResponse,
  DeleteAgentFsShareResponse,
  SessionBranchRequest,
  SessionBranchResponse,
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
  AgentFsBranchReference,
  SessionReference,
  AgentFsBranchInfo,
  ListAgentFsBranchesResponse,
  DeleteAgentFsBranchResponse,
  AgentFsBranchDiffResponse,
  AgentFsBranchFileDocument,
  AgentFsBlobDocument,
  AgentFsAhrIncludeSnapshot,
  AgentFsAhrExportQuery,
  AgentFsAhrDocument,
  BranchFsMoveRequest,
  BranchFsHeadMetadata,
  BranchFsMutationResponse,
  BranchFsConflictMetadata,
  AgentFsManifestQuery,
  AgentFsManifestEntryKind,
  AgentFsManifestEntry,
  AgentFsManifestResponse,
  AgentFsBranchStatusResponse,
  AgentFsPrefetchRequest,
  AgentFsPrefetchResponse,
  AgentFsMaterializationStatus,
  AgentFsFetchStatus,
  AgentFsImportEvidence,
  AgentFsVerifiedBlobEvidence,
  AgentFsImportErrorEvidence,
  SessionDiffResponse,
  EditorWindowInfo,
  EditorWindowListResponse,
  RegisterEditorWindowRequest,
  EditorWindowFocusEvent,
  EditorWindowFocusResponse,
  EditorChangeKind,
  EditorChangeManifestEntry,
  SandboxRetargetRequest,
  SandboxRetargetStatus,
  SandboxRetargetResponse,
  EditorStashResponse,
  EditorStashDocument,
  ListSessionFilesQuery,
  SessionFileQuery,
  SessionFileDiffQuery,
  SessionFileMetadata,
  ListSessionFilesResponse,
  SessionFileDiffResponse,
  SessionFileDocument,
  // Conversation export types
  ConversationExportResponse,
  ConversationExportDownloadFormat,
  ConversationExportDocument,
  // Manager notification types
  ManagerNotificationType,
  ManagerNotification,
  NotificationSeverity,
  NotificationListResponse,
  // Communication channel types
  ChannelType,
  ChannelStatus,
  NotificationChannel,
  SlackChannelConfig,
  DiscordChannelConfig,
  EmailChannelConfig,
  WebhookChannelConfig,
  CreateChannelRequest,
  UpdateChannelRequest,
  // Credential types
  CredentialStatus,
  Credential,
  CreateCredentialRequest,
  // Desktop session / computer use types
  DesktopSessionStatus,
  DesktopSession,
  AccessibilityNode,
  // Voice channel types
  VoiceSessionStatus,
  VoiceSpeaker,
  VoiceSession,
  VoiceTranscriptSegment,
  VoiceTranscript,
  ManagerVoiceDescriptorsResponse,
  ManagerVoicePromptDescriptor,
  ManagerVoiceResourceDescriptor,
  ManagerVoiceToolDescriptor,
  VoiceTtsAvailability,
  VoiceTtsVoice,
  VoiceTtsEngine,
  VoiceTtsBackendsResponse,
  VoiceTtsPreviewRequest,
  VoiceTtsPreviewResponse,
  // Configuration management types
  ConfigSource,
  ConfigType,
  ConfigEntry,
  ConfigUpdateRequest,
  // Milestone tracking types
  MilestoneStatus,
  MilestoneDeliverable,
  Milestone,
  MilestoneTracker,
  // Browser profile types
  BrowserProfileAgent,
  BrowserProfileStatus,
  BrowserProfile,
  BrowserProfileListResponse,
  // Snapshot browser types
  FsSnapshotProvider,
  FsSnapshot,
  FsBranch,
  FsProviderStatus,
  SnapshotBrowserData,
  // Arena types
  ArenaCategory,
  ArenaMode,
  ArenaBattleResult,
  ThinkingLevel,
  ArenaBattle,
  ArenaStartRequest,
  ArenaVoteRequest,
  ArenaVoteResponse,
  // ELO & leaderboard types
  ModelRating,
  LeaderboardResponse,
  LeaderboardFilters,
  // User preferences types
  OpenIdePreference,
  VoiceAudioModePreference,
  VoiceScreenContextModePreference,
  UserPreferences,
  UserVoicePreferences,
} from './types.js';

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
} from './types.js';
