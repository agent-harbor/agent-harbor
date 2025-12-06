// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

mod codex;
mod copilot;
mod cursor;
mod jules;
#[cfg(test)]
mod tests;
mod types;

pub use codex::CodexAdapter;
pub use copilot::CopilotAdapter;
pub use cursor::CursorClaudeAdapter;
pub use jules::GoogleJulesAdapter;
pub use types::*;
