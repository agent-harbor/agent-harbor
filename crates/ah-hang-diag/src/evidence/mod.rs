// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Evidence collection and management for hang diagnosis.
//!
//! This module provides structures and utilities for:
//!
//! - **Evidence Bundles**: Complete diagnosis results that can be
//!   stored, transmitted, or presented to LLMs for analysis.
//! - **Redaction**: Removing sensitive information (API keys, tokens, etc.)
//!   from evidence bundles before external transmission.
//! - **Artifact Storage**: Persistent storage of evidence bundles
//!   with date-based organization and retention policies.
//!
//! # Security
//!
//! Evidence bundles may contain sensitive information from process
//! output or environment. Always use `redact_evidence_bundle` before
//! sending bundles to external services.
//!
//! # Example
//!
//! ```ignore
//! use ah_hang_diag::evidence::{
//!     HangEvidenceBundle, OutputSample, ArtifactStore,
//!     redact_evidence_bundle,
//! };
//! use ah_hang_diag::Classification;
//! use std::path::PathBuf;
//!
//! // Create a diagnosis bundle
//! let classification = Classification::unknown();
//! let mut bundle = HangEvidenceBundle::new(1234, classification)
//!     .with_command("npm install")
//!     .with_output(OutputSample::from_output("Installing...\nAPI_KEY=secret", 10, 10));
//!
//! // Redact sensitive information before sending to LLM
//! redact_evidence_bundle(&mut bundle);
//!
//! // Store for later analysis
//! let store = ArtifactStore::new(PathBuf::from("/var/lib/ah/artifacts"));
//! let path = store.store_bundle(&bundle)?;
//! # Ok::<(), std::io::Error>(())
//! ```

mod artifacts;
mod behaviour;
mod bundle;
mod ladder;
mod redaction;

pub use artifacts::ArtifactStore;
pub use behaviour::{BehaviourConclusion, BehaviourEvent, BehaviourPattern};
pub use bundle::{
    DiagnosticLevel, HangEvidenceBundle, LevelRecord, OutputSample, ProgressEvidence,
    StackEvidence, ThreadStackSummary,
};
pub use ladder::{
    EscalationStep, LadderEvent, StallConclusion, StallDelivery, StallReminder, StallSubject,
};
pub use redaction::{
    CustomRedactionPattern, PRIVATE_IP_REDACTED, RedactionPolicy, SENSITIVE_PATH_REDACTED,
    is_private_ip, looks_like_secret_path, looks_like_secret_path_with, redact_args,
    redact_args_with, redact_evidence_bundle, redact_evidence_bundle_copy,
    redact_evidence_bundle_with, redact_socket_endpoint, redact_string, redact_text,
};
