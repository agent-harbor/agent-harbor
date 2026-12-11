// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox isolation abstractions for Agent Harbor.
//!
//! This crate provides abstractions for different sandboxing technologies
//! (Linux namespaces, Docker, etc.) to enable secure agent execution.

use async_trait::async_trait;

pub mod conformance;
pub mod error;
pub mod grant_router;
pub mod linux_local;
pub mod path_classifier;
pub mod path_policy_builder;
pub mod spec_admission;

pub use conformance::{
    ConformanceOs, ConformanceResult, ConformanceTrustRoot, DemonstratedDenial, IsolationMechanism,
    SandboxConformanceArtifact, THIRD_PARTY_PROFILE_NAME, THIRD_PARTY_PROFILE_V2_NAME,
    THIRD_PARTY_PROFILE_V2_VERSION, THIRD_PARTY_PROFILE_VERSION, ThirdPartyProfile, UnixMillis,
    UnverifiedArtifact, VerifiedArtifact,
};
pub use grant_router::{
    ApprovedConnectorCallSelection, ConfinementSubject, GateRefusal, GenericProfile,
    GrantRouterPolicy, HostFacts, NativeRoutingWitness, ProfileSelection, RoutingDecision,
    StrongerExecutor, gate_native_routing, route_third_party_grant, select_third_party_confinement,
};
pub use path_classifier::{PathCategory, PathClassifier, PathClassifierBuilder};
pub use path_policy_builder::PathPolicyBuilder;

/// Result type for sandbox operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Error type for sandbox operations.
pub use error::Error;

/// One command to execute inside a sandbox provider: the root filesystem,
/// working directory, environment and argv of a single execution.
///
/// This is an **execution request**, not configuration: the sandbox
/// configuration types are `ah_config_types::sandbox::SandboxConfig` (the
/// `[sandbox]` section) and the resolved `ah_domain_types::sandbox::SandboxSpec`
/// (`specs/Sandboxing/Sandbox-Spec.md`). It was called `SandboxConfig` until
/// SBP-M1, which renamed it so that name stays with the configuration type.
#[derive(Debug, Clone)]
pub struct SandboxExecRequest {
    /// Root filesystem for the sandbox.
    pub rootfs: std::path::PathBuf,
    /// Working directory inside the sandbox.
    pub working_dir: Option<std::path::PathBuf>,
    /// Environment variables to set.
    pub env: Vec<(String, String)>,
    /// Command and arguments to execute.
    pub command: Vec<String>,
}

/// Result of sandbox execution.
#[derive(Debug)]
pub struct SandboxResult {
    /// Exit code of the process.
    pub exit_code: i32,
    /// Whether the execution was successful.
    pub success: bool,
}

/// Core trait for sandbox providers.
#[async_trait]
pub trait SandboxProvider: Send + Sync {
    /// Execute a command in the sandbox.
    async fn execute(&self, config: &SandboxExecRequest) -> Result<SandboxResult>;

    /// Check if this provider is available on the current system.
    fn is_available() -> bool
    where
        Self: Sized;
}

/// Get the best available sandbox provider for the current platform.
pub fn default_provider() -> Result<Box<dyn SandboxProvider>> {
    // For now, return an error as sandbox providers need to be integrated
    // TODO: Implement proper provider detection when subcrates are integrated
    Err(Error::NoAvailableProvider)
}
