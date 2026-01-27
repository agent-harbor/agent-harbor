// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Terminal environment detection and multiplexer status checks

mod detection;
mod multiplexers;

pub use detection::detect_current_shell;
pub use detection::get_terminal_environments_with_versions;
pub use multiplexers::get_multiplexer_status;
