// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Search and filters (`specs/LLM-Traffic-Visualizer.md` § "Search and
//! filters"). Every surface filters through [`TrafficFilter::matches`], so the
//! WebUI, the terminal UI and the REST list agree on what a filter keeps.

use serde::{Deserialize, Serialize};

use crate::model::{ExchangeDetail, ExchangeState, ExchangeSummary, ThreadKind, TrafficThread};

/// A filter over exchanges. Deserializes from the list route's query string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::IntoParams))]
#[cfg_attr(feature = "utoipa", into_params(parameter_in = Query))]
#[serde(rename_all = "camelCase", default)]
pub struct TrafficFilter {
    /// Case-insensitive substring over the summary and, when given, the
    /// redacted bodies.
    pub q: Option<String>,
    /// The requested model, exactly.
    pub model: Option<String>,
    /// A thread id.
    pub thread: Option<String>,
    /// `complete`, `incomplete`, `error` or `partial`.
    pub state: Option<String>,
    /// An exchange that called or answered this tool.
    pub tool: Option<String>,
    /// Only inference exchanges (the default); `false` shows everything.
    #[cfg_attr(feature = "utoipa", param(default = true))]
    pub inference: bool,
    /// Only `error` and `incomplete` exchanges.
    pub errors: bool,
}

impl Default for TrafficFilter {
    fn default() -> Self {
        Self {
            q: None,
            model: None,
            thread: None,
            state: None,
            tool: None,
            inference: true,
            errors: false,
        }
    }
}

fn contains_folded(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

impl TrafficFilter {
    /// A filter that keeps every exchange, non-inference traffic included.
    pub fn everything() -> Self {
        Self {
            inference: false,
            ..Self::default()
        }
    }

    /// Whether `summary` passes. `threads` resolves the `other` thread;
    /// `detail`, when given, extends the search to the bodies.
    pub fn matches(
        &self,
        summary: &ExchangeSummary,
        threads: &[TrafficThread],
        detail: Option<&ExchangeDetail>,
    ) -> bool {
        let is_other = threads
            .iter()
            .find(|thread| thread.id == summary.thread_id)
            .is_some_and(|thread| thread.kind == ThreadKind::Other);
        if self.inference
            && (!summary.inference || is_other)
            && self.thread.as_deref() != Some(summary.thread_id.as_str())
        {
            return false;
        }
        if self.errors
            && !matches!(
                summary.state,
                ExchangeState::Error | ExchangeState::Incomplete
            )
        {
            return false;
        }
        if let Some(state) = self.state.as_deref().filter(|state| !state.is_empty()) {
            if summary.state.as_str() != state {
                return false;
            }
        }
        if let Some(model) = self.model.as_deref().filter(|model| !model.is_empty()) {
            if summary.model.as_deref() != Some(model) {
                return false;
            }
        }
        if let Some(thread) = self.thread.as_deref().filter(|thread| !thread.is_empty()) {
            if summary.thread_id != thread {
                return false;
            }
        }
        if let Some(tool) = self.tool.as_deref().filter(|tool| !tool.is_empty()) {
            let called = summary.tool_calls.iter().any(|call| call.name == tool);
            let answered = detail.and_then(|detail| detail.conversation.as_ref()).is_some_and(
                |conversation| {
                    let ids: Vec<&str> = conversation
                        .messages
                        .iter()
                        .flat_map(|message| &message.blocks)
                        .filter(|block| block.tool_name.as_deref() == Some(tool))
                        .filter_map(|block| block.tool_id.as_deref())
                        .collect();
                    // Only the newest message: every later request of the
                    // conversation resends the whole history, so "answered" means
                    // the request that delivered the result.
                    conversation
                        .messages
                        .last()
                        .into_iter()
                        .flat_map(|message| &message.blocks)
                        .any(|block| {
                            block.kind == crate::model::BlockKind::ToolResult
                                && block.tool_id.as_deref().is_some_and(|id| ids.contains(&id))
                        })
                },
            );
            if !called && !answered {
                return false;
            }
        }
        if let Some(q) = self.q.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
            let needle = q.to_lowercase();
            let in_summary = [
                summary.id.as_str(),
                summary.preview.as_str(),
                summary.route.as_str(),
                summary.model.as_deref().unwrap_or_default(),
                summary.account.as_deref().unwrap_or_default(),
                summary.stop_reason.as_deref().unwrap_or_default(),
            ]
            .iter()
            .any(|field| contains_folded(field, &needle))
                || summary.tool_calls.iter().any(|call| contains_folded(&call.name, &needle));
            let in_bodies = detail.is_some_and(|detail| {
                [&detail.request, &detail.response]
                    .into_iter()
                    .flatten()
                    .any(|part| contains_folded(&part.body, &needle))
            });
            if !in_summary && !in_bodies {
                return false;
            }
        }
        true
    }
}
