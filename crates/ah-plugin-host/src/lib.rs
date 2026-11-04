// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-plugin-host`: the reusable Rust plugin-process supervisor
//! (Plugin Framework X10).
//!
//! Each long-running owner — the unified daemon for UI/service plugins, each
//! foreground Active Proxy for its session's correction plugins — embeds its
//! own [`PluginHost`]. There is no separately deployed host service, no
//! central data-path process and no state shared between owners: two owners
//! share this library, never a child, stream, queue or circuit.
//!
//! # Pieces
//!
//! * [`HostPlan`] — the immutable, digest-pinned plan an owner's management
//!   plane produces: owner identity, and per `(plugin, isolation scope)` the
//!   package identity, executable + digest, constructed environment, protocol
//!   range, granted capabilities and effective limits. Invalid plans (duplicate
//!   identities, path escape, digest drift, unsupported protocols, impossible
//!   or widening resource requests) are rejected before any child starts.
//! * [`PluginHostPolicy`] — the trusted, deny-unknown-fields `[plugin-host]`
//!   policy: defaults and hard ceilings for restart delay/jitter, crash window,
//!   maximum crashes, restart budget, stable recovery, handshake, deadlines,
//!   shutdown, stderr, line/nesting limits, queues and memory. Manifest
//!   requests may only tighten it ([`PluginHostPolicy::tighten`]).
//!   [`config::effective_policy`] loads it from an owner's layered
//!   configuration, from trusted scopes only.
//! * [`RuntimeAdapter`] — the provider-neutral seam: handshake, cancellation
//!   notification and graceful-shutdown request. Payload types stay in the
//!   adapter's crate.
//! * [`PluginHealthSink`] — the injected health contract: telemetry for
//!   transient crashes, one typed persistent crash-loop transition per crash
//!   episode, a clear transition only after stable recovery; bounded,
//!   payload-free diagnostics.
//! * [`PluginHost`] — one OS process per `(plugin, isolation scope)` with its
//!   own stdin/stdout/stderr, queue, deadline, in-flight limit, restart
//!   generation, crash circuit and contained process tree; strict correlated
//!   NDJSON transport; process-tree cleanup on stop, failed handshake,
//!   cancellation, crash, owner drop and owner death.
//! * [`reaper::main_if_requested`] — the hook every Linux / macOS owner
//!   executable calls first thing in `main`, so that it can serve as its own
//!   per-generation reaper (see [`reaper`]).
//!
//! # Wire contract (generic)
//!
//! JSON-RPC 2.0-style messages, one compact JSON object per line, over the
//! child's stdin/stdout. The host writes requests
//! `{"jsonrpc":"2.0","id":"<generation>:<sequence>","method":…,"params":…}`
//! and notifications (no `id`). The child writes responses (`id` + exactly one
//! of `result`/`error`), notifications, or its own requests. Stdout is
//! protocol-only; stderr is bounded diagnostics. The first request of every
//! generation is the adapter's handshake. A child must exit when its stdin
//! reaches EOF.
//!
//! See `specs/Plugin-Framework.md` §"Rust plugin host (`ah-plugin-host`)".

pub mod adapter;
pub mod codec;
pub mod config;
pub mod correlation;
pub mod health;
pub mod host;
pub mod identity;
pub mod plan;
pub mod policy;
pub mod process;
pub mod reaper;
pub mod stderr;
pub mod supervision;

#[cfg(test)]
mod test_log;
// The reaper executable of the unit tests (unix: Windows has no reaper).
#[cfg(all(test, unix))]
mod test_reaper;
// Fixture tools resolved from PATH (unix: these tests are unix-only).
#[cfg(all(test, unix))]
mod test_tools;

pub use adapter::{HandshakeAccepted, HandshakeRejection, OutboundCall, RuntimeAdapter};
pub use codec::{Inbound, LineFramer, RemoteError, ViolationKind, decode_line, exceeds_depth};
pub use correlation::{PendingTable, RequestId};
pub use health::{
    ExitReport, ExitStatusInfo, FaultKind, HealthEvent, HealthEventKind, HealthGeneration,
    HealthSubject, HealthTransition, NoopHealthSink, PluginHealthSink, StderrStats, Telemetry,
};
pub use host::{
    ChildPhase, ChildStatus, HostError, InboundKind, InboundMessage, PluginHost, RequestError,
    RequestOptions, SendError,
};
pub use identity::{
    ChildKey, Digest, IdentityError, IsolationScope, OwnerInstance, OwnerInstanceId, OwnerRole,
    PackageId, PackageIdentity, PackageVersion, PluginId, ProtocolRange, ProtocolVersion,
};
pub use plan::{ChildPlan, ChildSpec, HostPlan, HostPlanBuilder, PlanError};
pub use policy::{
    Knob, PluginHostPolicy, PluginHostPolicyConfig, PolicyError, RestartPolicy, Tighter,
};
pub use process::{
    HostOptions, LinuxCgroupUse, MemoryEnforcement, ReaperExecutable, TreeContainment,
    memory_enforcement,
};
pub use stderr::StderrTail;
pub use supervision::{
    CircuitState, CrashLoopTracker, ExitDecision, PersistentReason, apply_jitter, backoff_delay,
    jitter_seed, jitter_step,
};
pub use tokio_util::sync::CancellationToken;
