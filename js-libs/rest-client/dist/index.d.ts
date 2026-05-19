/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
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
export { ApiClient, createApiClient, isElectronContext, getDefaultTaskExecutor, createNativeExecutor, createAgentHarborExecutor, } from './client.js';
export type { ApiClientOptions } from './client.js';
export { ApiClientError, TimeoutError, NetworkError } from './errors.js';
export type { ApiError } from './errors.js';
export type { TaskExecutorEngine, NodejsInterpreter, TaskExecutorRequest, Repository, Runtime, WorkspaceConfig, Agent, Delivery, OutputConfig, OperatingSystem, OsRequirement, FleetShape, LeaderPreference, FleetConfig, CreateTaskRequest, CreateTaskResponse, TaskResponse, TaskStatus, ContextFile, ContextFileSource, ListContextFilesResponse, AppendContextFileRequest, SessionStatus, Session, SessionsListResponse, VcsConfig, CreateSessionRequest, CreateSessionResponse, AhrFrameBuffer, RecordingAppendRequest, RecordingAppendResponse, RecordingFinalizeRequest, RecordingFinalizeResponse, SessionEvent, StatusEvent, LogEvent, ProgressEvent, ThinkingEvent, ToolExecutionEvent, FileEditEvent, SessionFileReadEvent, SessionUserInputEvent, SessionPlanEvent, SessionPlanEntry, PlanPriority, PlanStatus, SessionTurnCompleteEvent, SessionDiffEvent, SessionErrorEvent, SubAgentEvent, DelegationEvent, OrchestrationEvent, LlmRequestEvent, ContextFilesEvent, OutputMetrics, PipelineStage, SessionEventHandler, LogEntry, LogsResponse, AgentType, RuntimeType, RepositoryItem, RepositoriesListResponse, DraftCreate, DraftTask, DraftUpdate, FeedbackPriority, FeedbackType, FeedbackAttachmentType, FeedbackAttachment, FeedbackOption, FeedbackRequest, FeedbackResponse, FeedbackListResponse, SignUpRequest, SignInRequest, SignInResponse, RefreshTokenRequest, ResetPasswordRequest, ResetPasswordConfirmRequest, AuthMessageResponse, CreateOrgRequest, OrgResponse, InviteMembersRequest, OrgSettings, UpdateOrgRequest, DeleteOrgConfirmation, OrgMember, ChangeRoleRequest, Invitation, SendInvitationRequest, SubscriptionInfo, PaymentMethod, CheckoutSessionResponse, PortalSessionResponse, Invoice, BillingPeriodSummary, UsageDataPoint, SeatUsageData, ExecutorUsageData, UsageExportParams, MachineClass, ManagedExecutor, ProvisionExecutorRequest, OsExecutorCount, ExecutorSummaryResponse, OsAvailability, FleetAvailabilityQuery, FleetAvailabilityResponse, Workspace, WorkspaceDetail, CreateWorkspaceRequest, MemoryType, MemoryFile, MemoryFileContent, MemorySearchResult, SearchResultType, SearchResult, SearchResponse, SemanticSearchStatusResponse, SemanticSearchRequest, SemanticSearchResponse, DocumentMeta, MatchType, RankedResult, AdminCustomer, AdminCustomerDetail, AdminExecutorFleetItem, RevenueMetrics, DeliverableCounts, VerificationCounts, MilestoneDetail, MilestoneSummary, MilestoneFileProgress, PendingFeedbackItem, MilestoneProgressResponse, FeedbackStatus, FeedbackLinks, CreateFeedbackRequest, CreateFeedbackResponse, FeedbackResponseItem, RespondToFeedbackRequest, RespondToFeedbackResponse, FeedbackContentFile, FeedbackContentListResponse, FeedbackContentPutResponse, FeatureEntry, FeatureStatusCounts, FeatureCatalogResponse, TaskSessionInfo, TaskSessionsResponse, SessionPromptRequest, SessionPromptResponse, TaskDiffResponse, ListSnapshotsQuery, CreateSnapshotRequest, SnapshotReference, SessionForkPoint, SnapshotMetadata, ListSnapshotsResponse, DeleteSnapshotResponse, SnapshotDiffResponse, SnapshotDiffFileStat, ListAgentFsBranchesQuery, CreateAgentFsBranchRequest, CreateAgentFsImportRequest, CreateAgentFsImportResponse, CreateAgentFsShareRequest, CreateAgentFsShareResponse, DeleteAgentFsShareResponse, SessionBranchRequest, SessionBranchResponse, SessionTimelineRecording, SessionFsSnapshotRef, SessionFsSnapshot, SessionMoment, SessionTimelineResponse, CreateSessionFsSnapshotRequest, ListSessionFsSnapshotsQuery, ListSessionFsSnapshotsResponse, CreateSessionMomentRequest, SessionSeekRequest, SessionSeekResponse, SessionBranchFromMomentRequest, SessionBranchFromMomentResponse, SessionBranchSummary, SessionBranchesResponse, SessionSummarizeRequest, SessionSummarizeResponse, SessionRecordingQuery, SessionRecordingEvent, SessionRecordingResponse, AgentFsBranchReference, SessionReference, AgentFsBranchInfo, ListAgentFsBranchesResponse, DeleteAgentFsBranchResponse, AgentFsBranchDiffResponse, AgentFsBranchFileDocument, AgentFsBranchStatusResponse, AgentFsMaterializationStatus, AgentFsFetchStatus, AgentFsImportEvidence, AgentFsVerifiedBlobEvidence, AgentFsImportErrorEvidence, SessionDiffResponse, EditorWindowInfo, EditorWindowListResponse, RegisterEditorWindowRequest, EditorWindowFocusEvent, EditorWindowFocusResponse, EditorChangeKind, EditorChangeManifestEntry, SandboxRetargetRequest, SandboxRetargetStatus, SandboxRetargetResponse, EditorStashResponse, EditorStashDocument, ListSessionFilesQuery, SessionFileQuery, SessionFileDiffQuery, SessionFileMetadata, ListSessionFilesResponse, SessionFileDiffResponse, SessionFileDocument, ConversationExportResponse, ConversationExportDownloadFormat, ConversationExportDocument, ManagerNotificationType, ManagerNotification, NotificationSeverity, NotificationListResponse, ChannelType, ChannelStatus, NotificationChannel, SlackChannelConfig, DiscordChannelConfig, EmailChannelConfig, WebhookChannelConfig, CreateChannelRequest, UpdateChannelRequest, CredentialStatus, Credential, CreateCredentialRequest, DesktopSessionStatus, DesktopSession, AccessibilityNode, VoiceSessionStatus, VoiceSpeaker, VoiceSession, VoiceTranscriptSegment, VoiceTranscript, VoiceTtsAvailability, VoiceTtsVoice, VoiceTtsEngine, VoiceTtsBackendsResponse, ConfigSource, ConfigType, ConfigEntry, ConfigUpdateRequest, MilestoneStatus, MilestoneDeliverable, Milestone, MilestoneTracker, BrowserProfileAgent, BrowserProfileStatus, BrowserProfile, BrowserProfileListResponse, FsSnapshotProvider, FsSnapshot, FsBranch, FsProviderStatus, SnapshotBrowserData, ArenaCategory, ArenaMode, ArenaBattleResult, ThinkingLevel, ArenaBattle, ArenaStartRequest, ArenaVoteRequest, ArenaVoteResponse, ModelRating, LeaderboardResponse, LeaderboardFilters, OpenIdePreference, VoiceAudioModePreference, VoiceScreenContextModePreference, UserPreferences, UserVoicePreferences, } from './types.js';
export { isStatusEvent, isLogEvent, isProgressEvent, isThinkingEvent, isToolExecutionEvent, isFileEditEvent, isFileReadEvent, isUserInputEvent, isPlanEvent, isTurnCompleteEvent, isDiffEvent, isErrorEvent, isSubAgentEvent, isDelegationEvent, isOrchestrationEvent, isLlmRequestEvent, isContextFilesEvent, } from './types.js';
//# sourceMappingURL=index.d.ts.map