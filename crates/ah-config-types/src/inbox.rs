// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `[inbox]` — how the inbox orders the items waiting for the user
//! (`specs/Inbox-Prioritization.md`, Configuration).
//!
//! ```toml
//! [inbox]
//! default-priority = "normal"
//! ```

use serde::{Deserialize, Serialize};

/// `[inbox]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct InboxConfig {
    /// Priority of a session created without one: `urgent`, `high`, `normal`
    /// or `low`. Participates in the standard precedence chain below
    /// `--priority` and `AH_PRIORITY`; `normal` when no layer sets it.
    ///
    /// Typed as a string rather than as the level enum on purpose: a layer
    /// that fails schema validation is dropped whole, so a misspelled level
    /// would silently discard every other key of its file. The CLI resolver
    /// validates the value and reports which layer holds a bad one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_priority: Option<String>,
}
