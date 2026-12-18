// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared, versioned Plugin Protocol contract for the experimental Agent Harbor
//! Plugin Framework, plus the core-side helpers that consume it.
//!
//! See `specs/Plugin-Framework.md`. This crate holds:
//!
//! - [`messages`] — the typed JSON-RPC-style protocol messages, with
//!   unknown-field preservation and version negotiation (AMPA discipline).
//! - [`schema`] — the shared JSON Schema and a validator, used identically by the
//!   JavaScript Plugin Host (producer) and the Rust core (consumer).
//! - [`compositor`] — VT-parsing a plugin's ANSI terminal frame and compositing
//!   it into a host-allocated ratatui `Rect` (the `ah-tui` path).
//! - [`palette`] — palette parity: a plugin frame's 16 ANSI colours drawn in
//!   the TUI theme's roles at each rung of its colour ladder.
//! - [`relay`] — turning a WebUI HTML frame into an SSE event on the existing
//!   `ah-rest-server` fan-out, demuxed by contribution id.
//! - [`gate`] — the `experimental.plugins` gate that keeps everything inert
//!   unless explicitly opted in.
//!
//! The whole framework is EXPERIMENTAL and off by default.

pub mod activity;
pub mod capabilities;
pub mod compositor;
pub mod conformance;
pub mod container;
pub mod extensions;
pub mod forge_refs;
pub mod gate;
pub mod host_data;
pub mod inbox;
pub mod marketplace;
pub mod messages;
pub mod palette;
pub mod plugin_options;
pub mod poll;
pub mod providers;
pub mod relay;
pub mod repo_stats;
pub mod repositories;
pub mod sanitize;
pub mod schema;
pub mod secrets;
pub mod services;
pub mod shared;
pub mod slot;
pub mod timeseries;
pub mod webhook;

pub use activity::{
    ActivityFeed, ActivityLimits, RenderedActivityItem, build_activity_feed, sanitize_activity_item,
};
pub use capabilities::{
    CallContext, Capability, CapabilityBroker, CapabilityError, CapabilityGrants, PluginId,
    ScopeKind, StateNamespace, TenancyScope, TenantId,
};
pub use conformance::{
    BreakKind, BreakingChange, CONTRACT_MAJOR, CONTRACT_MINOR, Compatibility, ConformanceReport,
    FROZEN_EXTENSION_POINTS, FROZEN_SERVICE_INTERFACES, FrozenBaseline, MockHost, MockPlugin,
    V1_BACKCOMPAT_GUARANTEE, check_compatibility, compute_baseline, recorded_baseline,
    run_conformance,
};
pub use container::{PanelContainer, Scope};
pub use extensions::{
    DeploymentTier, ExtensionPoint, PluginTargets, ScopedContribution, Tier, scoped_contributions,
};
pub use host_data::{AnalyticsRollup, RollupCounter, RollupSample, TenantAnalytics};
pub use inbox::{
    ActionOutcome, HeldItem, InboxActionKind, InboxItemState, InboxModel, ItemSource, Urgency,
};
pub use marketplace::{
    HostContract, InstallError, InstallPlan, commit_install, disable, plan_install,
    requested_capabilities,
};
pub use messages::{
    ActivityFrame, ActivityItem, ActivityItemParams, BoxSize, ContributionCloseParams,
    ContributionEventParams, ContributionOpenParams, ContributionResizeParams, DataQueryParams,
    DataSampleParams, DataSamplePoint, DataSubscribeParams, EventPayload, HelloParams,
    INTENT_ERROR_INVALID, INTENT_ERROR_NOT_GRANTED, INTENT_ERROR_REFUSED, INTENT_ERROR_UNAVAILABLE,
    INTENT_RESULT_METHOD, INTENT_RUN_METHOD, INTENT_URL_MAX_BYTES, InboxAction, InboxItem,
    InboxRetractParams, InboxUpsertParams, IntentResultParams, IntentRunError, IntentRunParams,
    ItemLink, Message, Negotiation, PROTOCOL_MAJOR, PROTOCOL_MINOR, PanelContribution,
    PanelTuiFrameParams, PanelWebFrameParams, PanelsRegisterParams, PluginManifest,
    PluginOptionsParams, PluginSession, SESSIONS_ERROR_FAILED, SESSIONS_ERROR_INVALID,
    SESSIONS_ERROR_NOT_GRANTED, SESSIONS_ERROR_SHARED_TIER, SESSIONS_ERROR_UNAVAILABLE,
    SESSIONS_QUERY_MAX, SESSIONS_QUERY_METHOD, SESSIONS_RESULT_METHOD, SLOT_VIEWS,
    SessionsQueryError, SessionsQueryParams, SessionsResultParams, SlotAction, SlotContribution,
    SlotForm, SlotFrameParams, SlotUpsertParams, TimeseriesAppendParams, TimeseriesPoint,
    TimeseriesQueryParams, is_status_word, negotiate,
};
pub use plugin_options::{
    OptionDeclError, PLUGIN_OPTION_INVALID, PLUGIN_OPTION_MISSING, PLUGIN_OPTIONS_METHOD,
    PluginOptionDecl, PluginOptionType, check_option_value, check_schema_patterns,
    declared_options,
};
pub use poll::{CursorStore, InMemoryCursorStore, PollCursor, PollItem, PollScheduler};
pub use providers::{
    CiConclusion, CiData, CiJob, CiRun, Commit, ForgeData, MetricRecord, PrState, PullRequest,
    Review, ReviewDecision, UserKind, UserRef, ci_metric_series, ci_provider_handler,
    forge_provider_handler, ingest_ci_metrics, iso8601_to_unix, normalize_ci_runs,
    normalize_github, normalize_gitlab, parse_metrics_jsonl,
};
pub use repo_stats::{
    CiStatusEntry, RepoStatsReport, ReviewerStat, WaitingSpan, build_inbox_items, compute,
    render_tui_panel, render_web_panel,
};
pub use sanitize::{is_neutralized, sanitize_item_text, sanitize_terminal_text};
pub use secrets::SecretStore;
pub use services::{
    BrokeredCall, CallOutcome, Cardinality, ConsumeRequirement, InterfaceVersion,
    ProvideDeclaration, ProviderContext, ProviderHandler, ProviderRef, RateLimit, RegistryHandle,
    RepoRef, ScopedConsume, ScopedProvide, ServiceError, ServiceHost, ServiceInterface,
    ServiceInvokeParams, ServiceResultParams, SupportsRepo, VersionReq,
    negotiate as negotiate_interface, parse_consumes, parse_consumes_scoped, parse_provides,
    parse_provides_scoped,
};
pub use shared::HostStateStore;
pub use slot::{
    PlacedSlot, SLOT_UPDATES_PER_SECOND, STATUS_BAR_SLOT_LOCATION, SlotLocation, SlotUpdateCap,
    StatusBarWidget, StatusWidgetAction, ThemeRole, clamp_frame_text, declared_panel_titles,
    declared_status_bar_widgets, place_slot, status_bar_widget_name,
};
pub use timeseries::{QueriedPoint, StoredPoint, TimeseriesResult, TimeseriesStore};
pub use webhook::{WEBHOOK_SIGNATURE_HEADER, WebhookError, verify_webhook};
