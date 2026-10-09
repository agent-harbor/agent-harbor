// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Delegated-Agent session lifecycle orchestration (Phase F.4).
//!
//! Owns the per-session state machine that turns an AMPA inbound into
//! an LLM-ready sandbox + workspace + session row.  Composes:
//!
//! - `ah-local-db::delegated_agents` (F.1) for persistence,
//! - `ah-delegated-agent-workspace::Materializer` (F.3) for the
//!   per-session workspace tree, and
//! - the [`SandboxProvisioner`] trait (this crate) for sandbox
//!   creation / teardown.
//!
//! See `specs/Delegated-Agent-Layer.md` §"Session lifecycle"
//! for the 10-step diagram this crate implements + §"Session lifetime
//! data model" for the state graph.
//!
//! # Public API surface
//!
//! - [`SessionManager`] - main entrypoint; owns the
//!   pool, materializer, and provisioner.
//! - [`compute_scope_key`] - derive the stable
//!   scope key for an inbound per the agent's `session_scope`.
//! - [`SessionStateMachine`] - the allowed-transition table; useful
//!   for callers that want to validate a transition before
//!   asking the manager to perform it.
//! - [`SandboxProvisioner`] - the trait callers implement to
//!   integrate with their sandbox subsystem.
//! - [`StubSandboxProvisioner`] - a test-only impl that records
//!   calls without actually launching sandboxes.  Suitable for the
//!   F.4 state-machine tests and the lifecycle integration test;
//!   production code uses a real provisioner.
//! - `LinuxSandboxProvisioner` (Linux only) - the production
//!   provisioner: native sandbox-core sandboxes for the Wave F
//!   profiles ([`DEFAULT_TIGHT_PROFILE`], [`MASTODON_EGRESS_PROFILE`]).
//!   It replaces the deprecated bubblewrap-based
//!   `LinuxBwrapSandboxProvisioner`.
//! - [`SessionReaper`] - the background TTL reaper.
//!
//! # Production provisioners
//!
//! On Linux, `LinuxSandboxProvisioner` is the production provisioner.
//! Other platforms have no production provisioner yet, and the REST
//! server does not wire a session runtime at boot on any platform
//! (its sessions endpoints answer `503` until the F-track wiring
//! lands); tests use the [`StubSandboxProvisioner`].

#![deny(missing_docs)]

pub mod audit_log_reaper;
pub mod draft_enqueuer;
pub mod engagement;
pub mod error;
pub mod manager;
pub mod outbound;
pub mod output_filter;
pub mod quota_gate;
pub mod reaper;
pub mod sandbox;
pub mod scope_key;
pub mod self_reflection;
pub mod state_machine;
pub mod system_prompt;
pub mod tool_gateway;

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub mod test_support;

pub use audit_log_reaper::{
    AUDIT_LOG_REAP_KIND, DEFAULT_RETENTION_DAYS as AUDIT_LOG_REAP_DEFAULT_RETENTION_DAYS,
    ReaperSweepStats as AuditLogReaperSweepStats, SCHEDULED_TASK_ID as AUDIT_LOG_REAP_TASK_ID,
    SCHEDULED_TASK_NAME as AUDIT_LOG_REAP_TASK_NAME, build_payload as audit_log_reap_build_payload,
    payload_matches as audit_log_reap_payload_matches,
    payload_retention_days as audit_log_reap_payload_retention_days,
    run_for_tenant as audit_log_reap_run_for_tenant,
};
pub use draft_enqueuer::{StoreBackedDraftEnqueuer, build_draft_approval_notification};
pub use engagement::{
    EngagementDecision, EngagementGateway, EngagementRejectReason, InboundMetadata,
};
pub use error::{SessionError, TerminationReason};
pub use manager::{
    InboundOutcome, SANDBOX_ADOPTION_REFUSED_AUDIT_KIND, SessionBootstrap, SessionHandle,
    SessionLookupKey, SessionManager,
};
pub use outbound::{
    ApiNativeSender, Attachment, DraftEnqueuer, DraftEnqueuerError, InstallEndpoint,
    InstallResolver, InstallResolverError, OutboundAuditWriter, OutboundDecision,
    OutboundDispatcher, OutboundReceipt, OutboundRejectReason, OutboundTransport, PendingOutbound,
    ProductionOutboundTransport, STUB_API_NATIVE_DEFERRED_MESSAGE,
    STUB_UI_AUTOMATION_DEFERRED_MESSAGE, StoreBackedOutboundAuditWriter,
    StubProductionApiNativeSender, StubProductionOutboundTransport,
    StubProductionUiAutomationSender, TestApiNativeSendCall, TestApiNativeSender,
    TestDraftEnqueuer, TestDraftEnqueuerCall, TestInstallResolver, TestOutboundAuditWriter,
    TestOutboundDraftedEntry, TestOutboundRejectedEntry, TestOutboundSentEntry,
    TestOutboundTransport, TestSendCall, TestUiAutomationSendCall, TestUiAutomationSender,
    TransportError, UiAutomationSender, detect_impersonation,
};
pub use output_filter::{
    CompileError as OutputFilterCompileError, FilterDecision, FilteredBody, MutationRecord,
    OutputFilterChain, REDACTED_PLACEHOLDER,
};
pub use quota_gate::{
    BucketKind, InMemoryQuotaStore, QuotaDecision, QuotaError, QuotaGate, QuotaRejectReason,
    QuotaStore, StoreBackedQuotaStore, day_bucket_key, hour_bucket_key, month_bucket_key,
    per_target_day_bucket_key,
};
pub use reaper::{DEFAULT_REAPER_INTERVAL, SessionReaper, reap_idle_sessions};
#[cfg(target_os = "linux")]
#[allow(deprecated)] // Kept exported until Bwrap-Retirement M4 removes it.
pub use sandbox::LinuxBwrapSandboxProvisioner;
pub use sandbox::{
    AdoptCall, DEFAULT_TIGHT_PROFILE, MASTODON_EGRESS_PROFILE, ProvisionCall, SandboxError,
    SandboxHandle, SandboxProvisioner, StubSandboxProvisioner, TeardownCall,
};
#[cfg(target_os = "linux")]
pub use sandbox::{LINUX_NATIVE_HANDLE_KIND_PREFIX, LinuxSandboxProvisioner};
// The sandbox-core command and output types
// `LinuxSandboxProvisioner::run` takes and returns.
#[cfg(target_os = "linux")]
pub use sandbox_core::{SandboxOutput, SessionCommand};
pub use scope_key::{ScopeKeyInputs, compute_scope_key};
pub use self_reflection::{
    AuditReader, SelfReflectionError, SelfReflectionTool, StoreBackedAuditReader,
};
pub use state_machine::SessionStateMachine;
pub use system_prompt::{
    AssembleError, AssembledSystemPrompt, CONTINUITY_HINT_HEADER, ContinuityHint,
    MISSING_AGENTS_MD_PLACEHOLDER, SYSTEM_PROMPT_TEMPLATE, SystemPromptAssembler,
    wrap_untrusted_input,
};
pub use tool_gateway::{
    AcceptedInvocation, AuditWriter, AuditWriterError, StoreBackedAuditWriter, TestAuditEntry,
    TestAuditWriter, TestEngagementAuditEntry, ToolDescription, ToolGateway, ToolGatewayDecision,
    ToolInvocation, ToolNamespace,
};
