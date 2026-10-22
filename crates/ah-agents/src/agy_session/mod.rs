// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity session module.

pub mod live_source;
pub mod live_state;
pub mod metadata;
pub mod overlay;
pub mod session_writer;
pub mod source;
pub mod trajectory;

pub use session_writer::{
    AntiGravitySessionWriter, AntiGravityToolCall, AntiGravityTranscriptEntry,
};
