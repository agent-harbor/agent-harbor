// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The typed Manager decision and the parser that extracts it from the
//! Manager's LLM response.
//!
//! Per `specs/Manager-Agent.md` §"The decision the Manager is asked to
//! make", on each invocation the Manager chooses exactly one of four actions;
//! at a sub-agent's question it may instead reframe the question or pass it on
//! (§"A sub-agent's question", FM-AREQ55).
//! The prompt templates instruct the Manager to emit its choice as a single
//! JSON object (optionally inside a ```` ```json ```` fence) so the framework
//! can parse it into a [`ManagerAction`] deterministically — no free-text
//! heuristics.
//!
//! ```json
//! { "action": "continue", "message": "please continue" }
//! { "action": "continue_while_asking_async",
//!   "message": "proceed on the API layer",
//!   "feedback_question": "Confirm the DB choice?" }
//! { "action": "answer_blocking_question", "answer": "Use SQLite." }
//! { "action": "make_product_decision", "decision": "Adopt option B." }
//! { "action": "reframe", "reason": "The specs leave the cache policy open.",
//!   "spec_refs": ["specs/Build.md#cache"], "sources": ["https://…"],
//!   "reframed_request_id": "77" }
//! { "action": "pass_on", "reason": "A product call only the developer makes." }
//! ```

use serde::{Deserialize, Serialize};

/// The kind of action the Manager chose. Mirrors the four options in
/// `specs/Manager-Agent.md`, and the two FM-AREQ55 adds at a sub-agent's
/// question, which send nothing into the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagerActionKind {
    /// **Continue the campaign.** Everything is on track; urge the implementer
    /// to continue (a brief "please continue" or a short steer).
    Continue,
    /// **Continue while asking the user for async feedback.** Steer the
    /// implementer so work proceeds *now*, while a feedback request is left
    /// open for the user to answer at their leisure. Progress is not blocked.
    ContinueWhileAskingAsync,
    /// **Answer a question the agent is blocked on.** The implementer parked on
    /// a feedback request; answer on the user's behalf so the session resumes.
    AnswerBlockingQuestion,
    /// **Make a product decision.** At sufficient autonomy, decide an open
    /// product question directly, aligned with the authoritative requirements.
    MakeProductDecision,
    /// **Reframe the question.** The Manager's fork asked the developer a
    /// reframed question in the item's place, with the feedback tool and
    /// `reframes` naming the item (`specs/Manager-Agent.md` FM-AREQ55).
    /// Nothing is sent into the session.
    Reframe,
    /// **Pass the question on.** The item is left for the developer as the
    /// agent's own (`specs/Manager-Agent.md` FM-AREQ55). Nothing is sent into
    /// the session.
    PassOn,
}

impl ManagerActionKind {
    /// The stable wire tag (matches the `serde` `snake_case` rename).
    pub fn as_str(self) -> &'static str {
        match self {
            ManagerActionKind::Continue => "continue",
            ManagerActionKind::ContinueWhileAskingAsync => "continue_while_asking_async",
            ManagerActionKind::AnswerBlockingQuestion => "answer_blocking_question",
            ManagerActionKind::MakeProductDecision => "make_product_decision",
            ManagerActionKind::Reframe => "reframe",
            ManagerActionKind::PassOn => "pass_on",
        }
    }
}

/// A fully-parsed Manager decision.
///
/// The optional payload fields carry the *content* of the decision (the steer
/// text, the async feedback question, the answer, the product decision). M0
/// yields this value; **M1** is what delivers it via the Session abstraction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerAction {
    /// Which of the four actions was chosen.
    pub action: ManagerActionKind,
    /// The steer/continue message pushed to the implementer, when applicable
    /// (`continue`, `continue_while_asking_async`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The async feedback question opened for the user
    /// (`continue_while_asking_async`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback_question: Option<String>,
    /// The answer delivered to unblock a parked session
    /// (`answer_blocking_question`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer: Option<String>,
    /// The product decision the Manager made (`make_product_decision`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    /// A short rationale for the choice (optional, for the timeline/logs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    /// The one-line reason recorded on the item (`reframe`, `pass_on`; any
    /// action may give one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The spec references the decision rests on (`path#heading` or
    /// `path:line`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spec_refs: Vec<String>,
    /// The sources (URLs, files) that informed the decision.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<String>,
    /// The feedback request the fork created as the reframed question
    /// (`reframe`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reframed_request_id: Option<String>,
}

impl ManagerAction {
    /// The action kind.
    pub fn kind(&self) -> ManagerActionKind {
        self.action
    }

    /// `true` if this action keeps a session progressing when it would
    /// otherwise sit awaiting user action — i.e. every action except a pure
    /// deferral. All four action kinds are progress-keeping by construction
    /// (see `specs/Manager-Agent.md`: a continue/steer at turn-end is a
    /// prevented halt just as much as answering a blocked question).
    pub fn keeps_progress(&self) -> bool {
        true
    }
}

/// Errors from parsing a Manager response into a [`ManagerAction`].
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ParseActionError {
    /// No JSON object could be located in the response text.
    #[error("no JSON action object found in Manager response")]
    NoJsonFound,
    /// A JSON object was found but did not deserialize into a [`ManagerAction`].
    #[error("malformed action JSON: {0}")]
    Malformed(String),
    /// The action's required payload for its kind was missing (e.g.
    /// `answer_blocking_question` with no `answer`).
    #[error("action {kind} is missing its required field {field}")]
    MissingField {
        /// The action kind (wire tag).
        kind: &'static str,
        /// The missing field name.
        field: &'static str,
    },
}

impl ManagerAction {
    /// Parse a Manager response into a [`ManagerAction`].
    ///
    /// Accepts either a bare JSON object or one wrapped in a ```` ```json ````
    /// (or plain ```` ``` ````) fence, so it tolerates the Manager prefixing a
    /// sentence of reasoning before the machine-readable block. The **last**
    /// balanced JSON object in the text is used, so a worked example quoted
    /// from the prompt earlier in the reply never wins over the actual answer.
    pub fn parse(response: &str) -> Result<Self, ParseActionError> {
        let json = extract_last_json_object(response).ok_or(ParseActionError::NoJsonFound)?;
        let action: ManagerAction =
            serde_json::from_str(&json).map_err(|e| ParseActionError::Malformed(e.to_string()))?;
        action.validate()?;
        Ok(action)
    }

    /// Ensure the payload required for the chosen kind is present.
    fn validate(&self) -> Result<(), ParseActionError> {
        match self.action {
            ManagerActionKind::Continue => {
                if self.message.is_none() {
                    return Err(ParseActionError::MissingField {
                        kind: self.action.as_str(),
                        field: "message",
                    });
                }
            }
            ManagerActionKind::ContinueWhileAskingAsync => {
                if self.message.is_none() {
                    return Err(ParseActionError::MissingField {
                        kind: self.action.as_str(),
                        field: "message",
                    });
                }
                if self.feedback_question.is_none() {
                    return Err(ParseActionError::MissingField {
                        kind: self.action.as_str(),
                        field: "feedback_question",
                    });
                }
            }
            ManagerActionKind::AnswerBlockingQuestion => {
                if self.answer.is_none() {
                    return Err(ParseActionError::MissingField {
                        kind: self.action.as_str(),
                        field: "answer",
                    });
                }
            }
            ManagerActionKind::MakeProductDecision => {
                if self.decision.is_none() {
                    return Err(ParseActionError::MissingField {
                        kind: self.action.as_str(),
                        field: "decision",
                    });
                }
            }
            ManagerActionKind::Reframe => {
                self.require(self.reason.is_some(), "reason")?;
                self.require(self.reframed_request_id.is_some(), "reframed_request_id")?;
            }
            ManagerActionKind::PassOn => self.require(self.reason.is_some(), "reason")?,
        }
        Ok(())
    }
}

impl ManagerAction {
    /// [`ParseActionError::MissingField`] for `field` unless `present`.
    fn require(&self, present: bool, field: &'static str) -> Result<(), ParseActionError> {
        if present {
            Ok(())
        } else {
            Err(ParseActionError::MissingField {
                kind: self.action.as_str(),
                field,
            })
        }
    }
}

/// Find the last balanced top-level `{ ... }` JSON object in `text`.
///
/// Scans for `{`/`}` pairs while respecting string literals and escapes so a
/// brace inside a quoted value never miscounts. Returns the substring of the
/// last complete object, which is the Manager's final answer.
fn extract_last_json_object(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut best: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'{' {
            if let Some(end) = scan_balanced_object(bytes, i) {
                best = Some((i, end));
                i = end; // continue after this object to find a later one
                continue;
            }
        }
        i += 1;
    }
    best.map(|(start, end)| text[start..=end].to_string())
}

/// Given `bytes[start] == b'{'`, return the index of the matching `}` or
/// `None` if unbalanced.
fn scan_balanced_object(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(i);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bare_continue() {
        let a = ManagerAction::parse(r#"{"action":"continue","message":"please continue"}"#)
            .expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::Continue);
        assert_eq!(a.message.as_deref(), Some("please continue"));
        assert!(a.keeps_progress());
    }

    #[test]
    fn parses_fenced_json_with_prose_prefix() {
        let resp = "I reviewed the report; work is on track.\n\n```json\n{\n  \"action\": \"continue\",\n  \"message\": \"keep going\",\n  \"rationale\": \"on track\"\n}\n```";
        let a = ManagerAction::parse(resp).expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::Continue);
        assert_eq!(a.rationale.as_deref(), Some("on track"));
    }

    #[test]
    fn parses_answer_blocking_question() {
        let a =
            ManagerAction::parse(r#"{"action":"answer_blocking_question","answer":"Use SQLite."}"#)
                .expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::AnswerBlockingQuestion);
        assert_eq!(a.answer.as_deref(), Some("Use SQLite."));
    }

    #[test]
    fn parses_continue_while_asking_async() {
        let a = ManagerAction::parse(
            r#"{"action":"continue_while_asking_async","message":"work the API layer","feedback_question":"Confirm DB engine?"}"#,
        )
        .expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::ContinueWhileAskingAsync);
        assert_eq!(a.feedback_question.as_deref(), Some("Confirm DB engine?"));
    }

    #[test]
    fn parses_product_decision() {
        let a = ManagerAction::parse(
            r#"{"action":"make_product_decision","decision":"Adopt option B."}"#,
        )
        .expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::MakeProductDecision);
    }

    #[test]
    fn last_object_wins_over_quoted_example() {
        // A worked example quoted from the prompt, then the real answer.
        let resp = "For example a reply looks like {\"action\":\"continue\",\"message\":\"x\"}. My decision:\n{\"action\":\"answer_blocking_question\",\"answer\":\"real\"}";
        let a = ManagerAction::parse(resp).expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::AnswerBlockingQuestion);
        assert_eq!(a.answer.as_deref(), Some("real"));
    }

    #[test]
    fn missing_required_field_is_rejected() {
        let err = ManagerAction::parse(r#"{"action":"answer_blocking_question"}"#).unwrap_err();
        assert_eq!(
            err,
            ParseActionError::MissingField {
                kind: "answer_blocking_question",
                field: "answer",
            }
        );
    }

    #[test]
    fn no_json_is_rejected() {
        assert_eq!(
            ManagerAction::parse("no json here").unwrap_err(),
            ParseActionError::NoJsonFound
        );
    }

    /// FM-AREQ55: the two actions that send nothing into the session carry
    /// the audit of the item (`reason`, `spec_refs`, `sources`) and, for a
    /// reframe, the reframed question's request.
    #[test]
    fn parses_reframe_with_its_audit() {
        let a = ManagerAction::parse(
            r#"{"action":"reframe","reason":"The specs leave the cache policy open.","spec_refs":["specs/Build.md#cache"],"sources":["https://example.com/caching"],"reframed_request_id":"77"}"#,
        )
        .expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::Reframe);
        assert_eq!(
            a.reason.as_deref(),
            Some("The specs leave the cache policy open.")
        );
        assert_eq!(a.spec_refs, ["specs/Build.md#cache"]);
        assert_eq!(a.sources, ["https://example.com/caching"]);
        assert_eq!(a.reframed_request_id.as_deref(), Some("77"));
    }

    #[test]
    fn parses_pass_on_with_its_audit() {
        let a = ManagerAction::parse(
            r#"{"action":"pass_on","reason":"A product call only the developer makes.","spec_refs":["specs/Product.md:12"]}"#,
        )
        .expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::PassOn);
        assert_eq!(
            a.reason.as_deref(),
            Some("A product call only the developer makes.")
        );
        assert_eq!(a.spec_refs, ["specs/Product.md:12"]);
        assert!(a.sources.is_empty());
        assert!(a.reframed_request_id.is_none());
    }

    /// The wire tags are `reframe` and `pass_on`, in `as_str` and in serde
    /// alike, and an action round-trips through its JSON.
    #[test]
    fn reframe_and_pass_on_wire_tags() {
        for (kind, tag) in [
            (ManagerActionKind::Reframe, "reframe"),
            (ManagerActionKind::PassOn, "pass_on"),
        ] {
            assert_eq!(kind.as_str(), tag);
            assert_eq!(serde_json::to_value(kind).expect("serialize"), tag);
            assert_eq!(
                serde_json::from_value::<ManagerActionKind>(serde_json::json!(tag))
                    .expect("deserialize"),
                kind
            );
        }
        let reframe =
            ManagerAction::parse(r#"{"action":"reframe","reason":"r","reframed_request_id":"9"}"#)
                .expect("parse");
        let wire = serde_json::to_string(&reframe).expect("serialize");
        assert_eq!(ManagerAction::parse(&wire).expect("round trip"), reframe);
    }

    #[test]
    fn reframe_without_its_request_or_reason_is_rejected() {
        assert_eq!(
            ManagerAction::parse(r#"{"action":"reframe","reason":"r"}"#).unwrap_err(),
            ParseActionError::MissingField {
                kind: "reframe",
                field: "reframed_request_id",
            }
        );
        assert_eq!(
            ManagerAction::parse(r#"{"action":"reframe","reframed_request_id":"9"}"#).unwrap_err(),
            ParseActionError::MissingField {
                kind: "reframe",
                field: "reason",
            }
        );
    }

    #[test]
    fn pass_on_without_a_reason_is_rejected() {
        assert_eq!(
            ManagerAction::parse(r#"{"action":"pass_on"}"#).unwrap_err(),
            ParseActionError::MissingField {
                kind: "pass_on",
                field: "reason",
            }
        );
    }

    #[test]
    fn brace_inside_string_does_not_confuse_scanner() {
        let a = ManagerAction::parse(r#"{"action":"continue","message":"use {braces} carefully"}"#)
            .expect("parse");
        assert_eq!(a.message.as_deref(), Some("use {braces} carefully"));
    }

    /// A brace inside a quoted value is text even when it is unbalanced: a
    /// lone `}` in the message neither ends the object nor truncates it.
    #[test]
    fn an_unbalanced_brace_inside_a_string_does_not_end_the_object() {
        let a = ManagerAction::parse(
            r#"Done. {"action":"continue","message":"close the } in main.rs, then the {"}"#,
        )
        .expect("parse");
        assert_eq!(a.kind(), ManagerActionKind::Continue);
        assert_eq!(
            a.message.as_deref(),
            Some("close the } in main.rs, then the {")
        );
    }
}
