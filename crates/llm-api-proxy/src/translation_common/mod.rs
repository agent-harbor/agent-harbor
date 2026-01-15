// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared translation infrastructure for API format conversion
//!
//! This module provides a hybrid approach to API format translation:
//! - Common types for concepts with clear mappings (tools, stop reasons, usage)
//! - Shared utility functions for common operations (extraction, emission)
//! - Support for pair-specific translators that can use these utilities selectively
//!
//! Rather than forcing everything through a rigid intermediate representation,
//! this design allows translators to take shortcuts where formats are similar
//! while still providing reusable components for common patterns.
//!
//! ## Supported API Formats
//!
//! - **OpenAI Chat** (`/v1/chat/completions`) - Used by OpenCode and most agents
//! - **OpenAI Responses** (`/v1/responses`) - Used by Codex (GPT-5)
//! - **Anthropic Messages** (`/v1/messages`) - Used by Claude Code

pub mod emitters;
pub mod extractors;
pub mod mappings;
pub mod types;

#[cfg(test)]
mod tests;

pub use emitters::*;
pub use extractors::*;
pub use mappings::*;
pub use types::*;
