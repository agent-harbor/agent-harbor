// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ONE place the server validates a declared output shape.
//!
//! Two SDK capabilities declare a shape and two capabilities must therefore
//! validate one: `submitResult` (a session says what it produced) and `ask`
//! with a `schema` (a provider is asked for a shape). They are deliberately the
//! same mechanism seen from opposite ends — see
//! `specs/Task-Orchestration-SDK.md` §"Structured results" — so they
//! share this module rather than each carrying a validator.
//!
//! That sharing is the point, not an economy. Two validators pinned to
//! different JSON Schema dialects would disagree about the same document: an
//! `ask` whose answer the server accepted could be rejected verbatim by
//! `submitResult`, and a loop author would have no way to tell which of the two
//! was wrong. One compiler, one dialect, one error vocabulary.
//!
//! Nothing here reaches a network, a provider, or a credential. A schema
//! constrains the SHAPE of an answer and nothing else; it never widens what a
//! caller can reach.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The label carrying a sub-session's declared `outputSchema`, verbatim JSON.
pub const OUTPUT_SCHEMA_LABEL: &str = "sdk.outputSchema";
/// The label carrying the session's repair budget, as a decimal integer.
pub const OUTPUT_REPAIR_ATTEMPTS_LABEL: &str = "sdk.outputRepairAttempts";
/// The label counting rejected submissions so far.
pub const OUTPUT_ATTEMPTS_USED_LABEL: &str = "sdk.outputSchemaAttemptsUsed";
/// The label carrying the validated result, verbatim JSON.
pub const RESULT_LABEL: &str = "sdk.result";
/// The label carrying a terminal failure reason the SDK defines.
pub const FAILURE_REASON_LABEL: &str = "sdk.failureReason";

/// `outputRepairAttempts` when the caller names none.
///
/// Two, matching `Task-Orchestration-SDK.md` and M9's voice-lint repair loop:
/// enough for a model to act on a concrete error, few enough that a session
/// which cannot read its own schema fails instead of burning a budget.
pub const DEFAULT_OUTPUT_REPAIR_ATTEMPTS: u32 = 2;

/// The terminal reason a session carries when its repair budget ran out.
///
/// Load-bearing: a session that never produced a conforming result is `failed`
/// with this reason, NEVER `succeeded` with an absent one. A Manager reading
/// `result == null` on a `succeeded` session cannot tell "produced nothing" from
/// "produced garbage", and the second is the one that must stop a campaign.
pub const OUTPUT_SCHEMA_UNSATISFIED: &str = "output_schema_unsatisfied";

/// Labels the SERVER owns. A caller may not set them on a session it spawns.
///
/// Without this a Manager — or a prompt-injected loop wearing its token — could
/// spawn a reviewer whose result was already filled in, and the reviewer's
/// verdict would be whatever the spawner wrote. The declared shape exists to
/// stop a verdict being manufactured; a writable result label would hand back
/// exactly that.
pub fn is_server_owned_label(key: &str) -> bool {
    matches!(
        key,
        RESULT_LABEL
            | OUTPUT_ATTEMPTS_USED_LABEL
            | FAILURE_REASON_LABEL
            // M19: the tier label is what makes the reported agent be
            // withheld. A spawner that could write it could ALSO write it onto
            // a session whose agent it named directly — hiding the substitution
            // rather than revealing it — so the server is its only author.
            | crate::placement::TIER_LABEL
            // GW1: an operation's identity. Recovery ADOPTS the session that
            // carries these labels, so a spawner that could write them could
            // plant the session a recovering operation takes as its execution.
            | crate::task_operations::OPERATION_LABEL
            | crate::task_operations::OPERATION_KEY_LABEL
            | crate::task_operations::OPERATION_ATTEMPT_LABEL
            // GW2: an execution session's marker. The executor runs the
            // program of the operation such a session names; a spawner that
            // could write it could have an executor run a planted program.
            | crate::task_operations::EXECUTION_LABEL
    )
}

/// One failing path in a rejected document.
///
/// `path` is a JSON Pointer into the SUBMITTED value, so an agent repairing its
/// own output can find the field without re-reading the schema. The root is
/// reported as `/` rather than the empty string that a pointer would otherwise
/// render as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemaViolation {
    pub path: String,
    pub message: String,
}

/// The most violations reported for a single document.
///
/// A pathological instance against a deep schema can produce thousands; the
/// point of the response is to be actionable, and a model repairing its output
/// acts on the first handful. Truncation is reported rather than silent.
const MAX_REPORTED_VIOLATIONS: usize = 20;

/// Compile a caller-supplied JSON Schema, or say why it cannot be one.
///
/// A schema that does not compile is a REQUEST error, refused at the point the
/// caller declared it. Deferring it to the first submission would blame the
/// session that obeyed a schema nobody could evaluate.
pub fn compile(schema: &Value) -> Result<jsonschema::Validator, String> {
    if !schema.is_object() && !schema.is_boolean() {
        return Err(
            "a JSON Schema must be an object (or a boolean), not a bare scalar or array"
                .to_string(),
        );
    }
    jsonschema::validator_for(schema).map_err(|err| err.to_string())
}

/// Validate `instance` against `schema`, reporting every failing path.
///
/// `Err` carries at least one violation; an empty violation list is never
/// returned, because "invalid with nothing to say" is indistinguishable from
/// valid to the caller repairing it.
pub fn validate(schema: &Value, instance: &Value) -> Result<(), Vec<SchemaViolation>> {
    let validator = match compile(schema) {
        Ok(validator) => validator,
        Err(message) => {
            return Err(vec![SchemaViolation {
                path: "/".to_string(),
                message: format!("the declared output schema does not compile: {message}"),
            }]);
        }
    };

    let mut violations = validator
        .iter_errors(instance)
        .map(|error| SchemaViolation {
            path: pointer_of(&error.instance_path.to_string()),
            message: error.to_string(),
        })
        .collect::<Vec<_>>();

    if violations.is_empty() {
        return Ok(());
    }

    if violations.len() > MAX_REPORTED_VIOLATIONS {
        let dropped = violations.len() - MAX_REPORTED_VIOLATIONS;
        violations.truncate(MAX_REPORTED_VIOLATIONS);
        violations.push(SchemaViolation {
            path: "/".to_string(),
            message: format!("and {dropped} further violation(s) not shown"),
        });
    }
    Err(violations)
}

fn pointer_of(instance_path: &str) -> String {
    if instance_path.is_empty() {
        "/".to_string()
    } else {
        instance_path.to_string()
    }
}

/// Render violations as the text fed back to a model repairing its output.
///
/// Verbatim, one per line, path first — the same shape M9's voice-lint repair
/// feeds back. A summarised error tells a model there was a problem; the path
/// and the validator's own words tell it which field and why.
pub fn violations_text(violations: &[SchemaViolation]) -> String {
    violations
        .iter()
        .map(|violation| format!("{}: {}", violation.path, violation.message))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The instruction appended to a prompt when an `ask` declares a schema.
///
/// The SDK spec says the server asks the provider for structured output "using
/// whatever the provider supports natively — a forced tool call, a
/// response-format constraint, a grammar". The ask fan-out's transports are
/// browser chat sessions and agent CLIs, and NEITHER exposes such a knob: there
/// is no response-format field on a chat window. So the provider-neutral
/// constraint is the prompt, and the guarantee is restored on this side of the
/// boundary — the answer is parsed and validated here before the caller sees it,
/// and a provider that cannot comply comes back carrying `error` rather than
/// prose the caller would have to parse.
pub fn structured_output_instruction(schema: &Value) -> String {
    let rendered = serde_json::to_string_pretty(schema)
        .unwrap_or_else(|_| "{\"type\":\"object\"}".to_string());
    format!(
        "\n\n---\n\nRespond with a single JSON document and NOTHING else — no prose \
         before it, no explanation after it, no commentary inside it. The document \
         MUST validate against this JSON Schema:\n\n```json\n{rendered}\n```\n"
    )
}

/// The repair instruction for a provider whose answer did not validate.
///
/// The ORIGINAL question is carried verbatim, and that is not padding. Each ask
/// starts a fresh chat (`ah ask` over REST never continues a conversation), so a
/// repair prompt that carried only the errors would ask a model to fix an answer
/// to a question it can no longer see — it would have the shape and none of the
/// subject matter. It also keeps the repair request RECOGNISABLE: scenario roles
/// route on prompt content, so a repair that dropped the original markers would
/// be routed to no role at all and answered by whatever the fixture happened to
/// have left.
pub fn structured_output_repair_instruction(
    original_prompt: &str,
    schema: &Value,
    previous: &str,
    violations: &[SchemaViolation],
) -> String {
    format!(
        "{original_prompt}\n\n---\n\n\
         Your previous answer to the question above did not satisfy the required \
         JSON Schema.\n\n\
         Your previous answer was:\n\n```\n{previous}\n```\n\n\
         The validator reported:\n\n{}\n\n\
         Answer the question again as a corrected JSON document. Change ONLY what \
         the errors name.{}",
        violations_text(violations),
        structured_output_instruction(schema)
    )
}

/// Pull the JSON document out of a provider's answer.
///
/// Providers wrap answers in prose and in fenced code blocks whatever the
/// prompt says, so the whole body is tried first (the compliant case), then a
/// fenced block, then the outermost brace/bracket span. `None` means there was
/// no JSON to find — which is a validation failure with a specific message, not
/// a silently empty object.
pub fn extract_json(content: &str) -> Option<Value> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        return Some(value);
    }
    if let Some(value) = fenced_block(trimmed).and_then(|body| serde_json::from_str(&body).ok()) {
        return Some(value);
    }
    outermost_span(trimmed).and_then(|body| serde_json::from_str(&body).ok())
}

fn fenced_block(content: &str) -> Option<String> {
    let start = content.find("```")?;
    let after = &content[start + 3..];
    // Skip an optional language tag on the opening fence line.
    let body_start = after.find('\n').map(|idx| idx + 1).unwrap_or(0);
    let body = &after[body_start..];
    let end = body.find("```")?;
    Some(body[..end].to_string())
}

fn outermost_span(content: &str) -> Option<String> {
    let open_object = content.find('{');
    let open_array = content.find('[');
    let (open, close) = match (open_object, open_array) {
        (Some(object), Some(array)) if array < object => ('[', ']'),
        (Some(_), _) => ('{', '}'),
        (None, Some(_)) => ('[', ']'),
        (None, None) => return None,
    };
    let start = content.find(open)?;
    let end = content.rfind(close)?;
    if end <= start {
        return None;
    }
    Some(content[start..=end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn triage_schema() -> Value {
        json!({
            "type": "object",
            "required": ["category", "confidence"],
            "properties": {
                "category": { "enum": ["flake", "regression", "infra"] },
                "confidence": { "type": "number", "minimum": 0, "maximum": 1 }
            }
        })
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_conforming_document_validates() {
        assert!(
            validate(
                &triage_schema(),
                &json!({"category": "flake", "confidence": 0.5})
            )
            .is_ok()
        );
    }

    // The response the spec promises is `errors: [{ path, message }]`, and the
    // path is what makes a repair possible without guessing.
    #[test]
    #[serial_test::parallel(env)]
    fn every_violation_names_its_path() {
        let violations = validate(
            &triage_schema(),
            &json!({"category": "cosmic-ray", "confidence": 4}),
        )
        .expect_err("neither field conforms");

        let paths = violations.iter().map(|v| v.path.as_str()).collect::<Vec<_>>();
        assert!(paths.contains(&"/category"), "{paths:?}");
        assert!(paths.contains(&"/confidence"), "{paths:?}");
        assert!(violations.iter().all(|v| !v.message.trim().is_empty()));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_missing_required_field_is_reported_at_the_root() {
        let violations =
            validate(&triage_schema(), &json!({"confidence": 0.1})).expect_err("category missing");
        assert!(violations.iter().any(|v| v.path == "/"), "{violations:?}");
        assert!(
            violations.iter().any(|v| v.message.contains("category")),
            "{violations:?}"
        );
    }

    // A schema nobody can evaluate must be refused where it was DECLARED, not
    // charged to the session that later obeyed it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_schema_that_cannot_compile_is_refused() {
        assert!(compile(&json!({"type": "not-a-type"})).is_err());
        assert!(compile(&json!("just a string")).is_err());
        assert!(compile(&json!(["a", "list"])).is_err());
        assert!(compile(&triage_schema()).is_ok());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn json_is_recovered_from_the_prose_providers_actually_return() {
        let bare = extract_json("{\"a\":1}").expect("bare object");
        assert_eq!(bare, json!({"a": 1}));

        let fenced = extract_json("Here you go:\n\n```json\n{\"a\": 2}\n```\n\nHope that helps!")
            .expect("fenced object");
        assert_eq!(fenced, json!({"a": 2}));

        let inline = extract_json("Sure. {\"a\": 3} — that's the answer.").expect("inline object");
        assert_eq!(inline, json!({"a": 3}));

        let array = extract_json("[1, 2, 3]").expect("array");
        assert_eq!(array, json!([1, 2, 3]));

        // Nothing to find is None, never an empty object: an empty object would
        // silently validate against a permissive schema.
        assert!(extract_json("no json at all").is_none());
        assert!(extract_json("   ").is_none());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn server_owned_labels_are_not_caller_writable() {
        assert!(is_server_owned_label(RESULT_LABEL));
        assert!(is_server_owned_label(FAILURE_REASON_LABEL));
        assert!(is_server_owned_label(OUTPUT_ATTEMPTS_USED_LABEL));
        // The DECLARATION is the caller's to make; only the outcome is ours.
        assert!(!is_server_owned_label(OUTPUT_SCHEMA_LABEL));
        assert!(!is_server_owned_label(OUTPUT_REPAIR_ATTEMPTS_LABEL));
        assert!(!is_server_owned_label("subsystem"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn repair_feedback_carries_the_validator_words_verbatim() {
        let violations =
            validate(&triage_schema(), &json!({"confidence": 9})).expect_err("two problems here");
        let text = violations_text(&violations);
        for violation in &violations {
            assert!(text.contains(&violation.message), "{text}");
            assert!(text.contains(&violation.path), "{text}");
        }
        let instruction = structured_output_repair_instruction(
            "# Un-primed Triage\n\nJudge each finding.",
            &triage_schema(),
            "{\"confidence\": 9}",
            &violations,
        );
        assert!(instruction.contains(&text), "{instruction}");
        assert!(instruction.contains("\"confidence\": 9"), "{instruction}");
        // The ORIGINAL question rides along: each ask is a fresh chat, so a
        // repair carrying only the errors would ask a model to fix an answer to
        // a question it can no longer see — and would be routed to no scenario
        // role, because roles match on prompt content.
        assert!(instruction.contains("# Un-primed Triage"), "{instruction}");
        assert!(instruction.contains("Judge each finding."), "{instruction}");
    }
}
