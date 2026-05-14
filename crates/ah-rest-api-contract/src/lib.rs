// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! agent-harbor REST API contract types and validation
//!
//! This crate defines the schema types and validation for the REST API
//! as specified in REST-Service.md. These types are shared between
//! the mock server, production server, and REST client implementations.

pub mod error;
pub mod fleet;
pub mod recording;
pub mod types;
pub mod validation;

pub use ah_domain_types::{AcpLaunchCommand, AgentCatalog, AgentChoice, AgentMetadata, LogLevel};
pub use error::*;
pub use fleet::*;
pub use recording::*;
pub use types::*;

/// Generate OpenAPI schema for the API contract types
#[cfg(feature = "utoipa")]
pub fn openapi_schema() -> utoipa::openapi::OpenApi {
    use utoipa::OpenApi;
    #[derive(OpenApi)]
    #[openapi(
        info(title = "Agent Harbor REST API"),
        paths(),
        components(schemas(
            SessionStatus,
            RepoMode,
            RuntimeType,
            DeliveryMode,
            EventType,
            LogLevel,
            RepoConfig,
            RuntimeConfig,
            ResourceLimits,
            WorkspaceConfig,
            AgentChoice,
            DeliveryConfig,
            OutputFormatConfig,
            OutputFlavorConfig,
            OutputConfig,
            CreateTaskRequest,
            WebhookConfig,
            CreateTaskResponse,
            TaskLinks,
            Session,
            TaskInfo,
            WorkspaceInfo,
            DevcontainerInfo,
            VcsInfo,
            SessionLinks,
            SessionListResponse,
            SessionEvent,
            HostResult,
            DeliveryInfo,
            LogEntry,
            SessionLogsResponse,
            AgentCapability,
            AgentCatalog,
            RuntimeCapability,
            AcpLaunchCommand,
            Executor,
            OverlayInfo,
            Project,
            Repository,
            BranchInfo,
            RepositoryBranchesResponse,
            RepositoryFile,
            RepositoryFilesResponse,
            AutocompleteQuery,
            AutocompleteFile,
            AutocompleteWorkflow,
            AutocompleteResponse,
            Workspace,
            SessionInfoResponse,
            FleetInfo,
            FollowerInfo,
            SessionEndpoints,
            SessionControlRequest,
            PaginationQuery,
            FilterQuery,
            LogQuery,
            IdempotencyKey,
            ProblemDetails,
            TaskExecutorEngineConfig,
            NodejsInterpreterConfig,
            TaskExecutorRequest,
            // Fleet shape types
            FleetMode,
            OsRequirement,
            FleetShape,
            LeaderPreference,
            FleetConfig,
            AssignmentType,
            HostAssignment,
            FleetAssignment,
            FleetRequirementsError,
            UnmetRequirement,
            // Fleet availability types (M12.3)
            OsAvailability,
            FleetAvailabilityQuery,
            FleetAvailabilityResponse,
            FleetAvailabilityCheckRequest,
            FleetAvailabilityCheckResponse,
            // Executor summary types (M12)
            ExecutorSummaryResponse,
            OsExecutorCount,
            // Milestone progress types (M13)
            MilestoneProgressResponse,
            MilestoneFileProgress,
            MilestoneProgress,
            DeliverableCounts,
            VerificationCounts,
            MilestoneProgressSummary,
            PendingFeedbackSummary,
            // M10 — AHR upstream streaming
            RecordingAppendRequest,
            RecordingAppendResponse,
            RecordingFinalizeRequest,
            RecordingFinalizeResponse,
            // M7 — AgentFS task-management snapshots
            ListSnapshotsQuery,
            CreateSnapshotRequest,
            SnapshotReference,
            SnapshotMetadata,
            ListSnapshotsResponse,
            DeleteSnapshotResponse,
            SnapshotDiffQuery,
            SnapshotDiffResponse,
            SessionForkPoint,
            SessionBranchRequest,
            SessionBranchResponse,
            // M12 — session timeline and time-travel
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
            // M8 — AgentFS task-management branches
            ListAgentFsBranchesQuery,
            CreateAgentFsBranchRequest,
            AgentFsBranchReference,
            AgentFsBranchInfo,
            ListAgentFsBranchesResponse,
            DeleteAgentFsBranchResponse,
            AgentFsBranchDiffResponse,
            // M11 — per-session file browsing
            ListSessionFilesQuery,
            SessionFileQuery,
            SessionFileDiffQuery,
            SessionFileMetadata,
            ListSessionFilesResponse,
            SessionFileDiffResponse
        ))
    )]
    struct ApiDoc;
    ApiDoc::openapi()
}
