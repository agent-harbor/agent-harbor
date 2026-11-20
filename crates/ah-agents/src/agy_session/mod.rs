// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! AntiGravity session module.

pub mod history;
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

/// The step types `agy` writes for the result of a tool call. `agy` names
/// them after the tool that ran rather than tagging them with a shared
/// "result" type, so the set is closed and kept in sync with the research
/// doc. A trajectory store also names the call a step answers
/// (`tool_call`), which makes any step type a result; see
/// `crate::session_watchers::agy::AntiGravitySessionWatcher`. The
/// transcript overlay uses the set too, to find the steps that executed a
/// planner step's calls (`overlay`).
pub(crate) const TOOL_RESULT_TYPES: &[&str] = &[
    "VIEW_FILE",
    "RUN_COMMAND",
    "GREP_SEARCH",
    "CODE_ACTION",
    "LIST_DIRECTORY",
    "FIND",
    "SEARCH_WEB",
    "READ_URL_CONTENT",
    "INVOKE_SUBAGENT",
    // The result of a `browser_subagent` call: the browser sub-agent's
    // report, written as one step after the planner step that made the call
    // (FSA2m, m1-mini). A store also has the browser's own steps
    // (`OPEN_BROWSER_URL`, …), which name their calls.
    "BROWSER_SUBAGENT",
    "GENERIC",
];
