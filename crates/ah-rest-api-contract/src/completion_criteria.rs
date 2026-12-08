// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task completion criteria (`specs/Task-Completion-Criteria.md`).
//!
//! The creator of a task or session declares, in the request that creates it,
//! the files that must exist in the workspace and a validator command that
//! judges them (TCC-AREQ1, TCC-AREQ2). The REST server evaluates them each
//! time the agent hands control back (TCC-AREQ3); this module holds only the
//! wire type, its defaults and the structural validation every surface (the
//! REST handlers, the CLI that reads the criteria from a file) applies before
//! anything is created.
//!
//! Validation refuses rather than repairs: a criterion that would silently
//! never run (a misspelled key, an empty argv) or that could reach outside the
//! workspace (an absolute or `..` path) is an error naming the field.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

/// Default for [`CompletionCriteria::max_attempts`] (TCC-AREQ2).
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
/// Largest accepted [`CompletionCriteria::max_attempts`].
pub const MAX_MAX_ATTEMPTS: u32 = 20;
/// Default for [`CompletionValidator::timeout_secs`] (TCC-AREQ2).
pub const DEFAULT_VALIDATOR_TIMEOUT_SECS: u64 = 300;
/// Largest accepted [`CompletionValidator::timeout_secs`].
pub const MAX_VALIDATOR_TIMEOUT_SECS: u64 = 3600;
/// Default for [`CompletionLimits::output_bytes`] (TCC-AREQ8).
pub const DEFAULT_OUTPUT_BYTES: u32 = 64 * 1024;
/// Bounds of [`CompletionLimits::output_bytes`].
pub const OUTPUT_BYTES_RANGE: std::ops::RangeInclusive<u32> = 1024..=1024 * 1024;
/// Default for [`CompletionLimits::notification_chars`] (TCC-AREQ7).
pub const DEFAULT_NOTIFICATION_CHARS: u32 = 2000;
/// Bounds of [`CompletionLimits::notification_chars`].
pub const NOTIFICATION_CHARS_RANGE: std::ops::RangeInclusive<u32> = 200..=8000;
/// Default for [`CompletionLimits::follow_up_chars`] (TCC-AREQ7).
pub const DEFAULT_FOLLOW_UP_CHARS: u32 = 4000;
/// Bounds of [`CompletionLimits::follow_up_chars`].
pub const FOLLOW_UP_CHARS_RANGE: std::ops::RangeInclusive<u32> = 200..=32000;
/// Most entries of [`CompletionCriteria::required_paths`].
pub const MAX_REQUIRED_PATHS: usize = 64;
/// Longest path, in bytes (required paths and the validator's `cwd`).
pub const MAX_PATH_BYTES: usize = 1024;
/// Most entries of [`CompletionValidator::argv`].
pub const MAX_ARGV_ENTRIES: usize = 256;
/// Longest argv entry or environment value, in bytes.
pub const MAX_ARG_BYTES: usize = 4096;
/// Most entries of [`CompletionValidator::env`].
pub const MAX_ENV_ENTRIES: usize = 64;
/// The prefix of the variables Agent Harbor sets for the validator
/// (TCC-AREQ4); a declared variable may not use it.
pub const RESERVED_ENV_PREFIX: &str = "AH_";

/// What completes a task's sessions (TCC-AREQ2): required paths, relative to
/// the workspace, and an optional validator command. At least one of the two
/// is present.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CompletionCriteria {
    /// Paths that must exist: relative to the workspace, or absolute inside
    /// one of the task's writable sandbox paths (`sandbox.rw-paths`), which
    /// the server checks against the request. A path that resolves outside
    /// the directory it is declared in through a symbolic link counts as
    /// missing.
    #[serde(
        rename = "requiredPaths",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub required_paths: Vec<String>,
    /// The command that judges the work, run once every required path exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validator: Option<CompletionValidator>,
    /// How many "not met" verdicts are sent back to the agent before the
    /// session is handed to the manager (TCC-AREQ8). Default
    /// [`DEFAULT_MAX_ATTEMPTS`].
    #[serde(
        rename = "maxAttempts",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub max_attempts: Option<u32>,
    /// How much of the validator's report is kept and shown (TCC-AREQ8).
    /// Each limit defaults when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<CompletionLimits>,
    /// What an exit settles as once the criteria can no longer be met
    /// automatically: the attempts are spent, the validator cannot run, or the
    /// follow-up turn cannot be delivered (TCC-AREQ8). Default
    /// [`ExhaustedOutcome::Wait`].
    #[serde(
        rename = "onExhausted",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub on_exhausted: Option<ExhaustedOutcome>,
}

/// What an exit settles as once a task's criteria can no longer be met
/// automatically (TCC-AREQ8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(rename_all = "snake_case")]
pub enum ExhaustedOutcome {
    /// The session waits for its manager or the operator (`interrupted`), as
    /// SS-15 makes an exit without a completion proof wait.
    #[default]
    Wait,
    /// The session ends `failed`: the creator decided in advance that work
    /// that cannot meet its criteria has failed. For a supervised session this
    /// is the authorized terminal action `abandon`.
    Fail,
}

/// The per-task bounds on a validator's report (TCC-AREQ7, TCC-AREQ8).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CompletionLimits {
    /// Bytes kept of each of the validator's output streams. Default
    /// [`DEFAULT_OUTPUT_BYTES`].
    #[serde(
        rename = "outputBytes",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub output_bytes: Option<u32>,
    /// Characters of the `completion.unmet` summary. Default
    /// [`DEFAULT_NOTIFICATION_CHARS`].
    #[serde(
        rename = "notificationChars",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub notification_chars: Option<u32>,
    /// Characters of the report a follow-up turn quotes. Default
    /// [`DEFAULT_FOLLOW_UP_CHARS`].
    #[serde(
        rename = "followUpChars",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub follow_up_chars: Option<u32>,
}

/// The validator of a [`CompletionCriteria`] (TCC-AREQ2, TCC-AREQ9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
#[serde(deny_unknown_fields)]
pub struct CompletionValidator {
    /// The program and its arguments, executed directly, never through a
    /// shell.
    pub argv: Vec<String>,
    /// The working directory, relative to the workspace. Default `.`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Seconds the validator may run before it is killed. Default
    /// [`DEFAULT_VALIDATOR_TIMEOUT_SECS`].
    #[serde(
        rename = "timeoutSecs",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub timeout_secs: Option<u64>,
    /// Extra environment variables. Names starting with
    /// [`RESERVED_ENV_PREFIX`] are refused.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
}

/// Why a [`CompletionCriteria`] was refused: the offending field, in its wire
/// spelling, and what is wrong with it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("completionCriteria.{field}: {reason}")]
pub struct CompletionCriteriaError {
    /// The field, e.g. `requiredPaths[2]` or `validator.timeoutSecs`.
    pub field: String,
    /// What is wrong.
    pub reason: String,
}

fn refuse(field: impl Into<String>, reason: impl Into<String>) -> CompletionCriteriaError {
    CompletionCriteriaError {
        field: field.into(),
        reason: reason.into(),
    }
}

impl CompletionCriteria {
    /// `max_attempts`, defaulted.
    pub fn effective_max_attempts(&self) -> u32 {
        self.max_attempts.unwrap_or(DEFAULT_MAX_ATTEMPTS)
    }

    /// `onExhausted`, defaulted.
    pub fn effective_on_exhausted(&self) -> ExhaustedOutcome {
        self.on_exhausted.unwrap_or_default()
    }

    /// `limits.outputBytes`, defaulted.
    pub fn effective_output_bytes(&self) -> usize {
        let bytes = self.limits.and_then(|limits| limits.output_bytes);
        usize::try_from(bytes.unwrap_or(DEFAULT_OUTPUT_BYTES)).unwrap_or(usize::MAX)
    }

    /// `limits.notificationChars`, defaulted.
    pub fn effective_notification_chars(&self) -> usize {
        let chars = self.limits.and_then(|limits| limits.notification_chars);
        usize::try_from(chars.unwrap_or(DEFAULT_NOTIFICATION_CHARS)).unwrap_or(usize::MAX)
    }

    /// `limits.followUpChars`, defaulted.
    pub fn effective_follow_up_chars(&self) -> usize {
        let chars = self.limits.and_then(|limits| limits.follow_up_chars);
        usize::try_from(chars.unwrap_or(DEFAULT_FOLLOW_UP_CHARS)).unwrap_or(usize::MAX)
    }

    /// Refuse criteria a server could not evaluate as declared (TCC-AREQ2).
    pub fn validate(&self) -> Result<(), CompletionCriteriaError> {
        if self.required_paths.is_empty() && self.validator.is_none() {
            return Err(refuse(
                "requiredPaths",
                "a criterion needs at least one required path or a validator",
            ));
        }
        if self.required_paths.len() > MAX_REQUIRED_PATHS {
            return Err(refuse(
                "requiredPaths",
                format!("at most {MAX_REQUIRED_PATHS} paths are accepted"),
            ));
        }
        for (index, path) in self.required_paths.iter().enumerate() {
            validate_required_path(path)
                .map_err(|reason| refuse(format!("requiredPaths[{index}]"), reason))?;
        }
        if let Some(max_attempts) = self.max_attempts {
            if !(1..=MAX_MAX_ATTEMPTS).contains(&max_attempts) {
                return Err(refuse(
                    "maxAttempts",
                    format!("must be between 1 and {MAX_MAX_ATTEMPTS}"),
                ));
            }
        }
        if let Some(validator) = &self.validator {
            validator.validate()?;
        }
        if let Some(limits) = self.limits {
            for (field, value, range) in [
                (
                    "limits.outputBytes",
                    limits.output_bytes,
                    OUTPUT_BYTES_RANGE,
                ),
                (
                    "limits.notificationChars",
                    limits.notification_chars,
                    NOTIFICATION_CHARS_RANGE,
                ),
                (
                    "limits.followUpChars",
                    limits.follow_up_chars,
                    FOLLOW_UP_CHARS_RANGE,
                ),
            ] {
                if let Some(value) = value.filter(|value| !range.contains(value)) {
                    return Err(refuse(
                        field,
                        format!("{value} is outside {} to {}", range.start(), range.end()),
                    ));
                }
            }
        }
        Ok(())
    }
}

impl CompletionValidator {
    /// `timeout_secs`, defaulted.
    pub fn effective_timeout_secs(&self) -> u64 {
        self.timeout_secs.unwrap_or(DEFAULT_VALIDATOR_TIMEOUT_SECS)
    }

    /// `cwd`, defaulted.
    pub fn effective_cwd(&self) -> &str {
        self.cwd.as_deref().unwrap_or(".")
    }

    fn validate(&self) -> Result<(), CompletionCriteriaError> {
        if self.argv.is_empty() {
            return Err(refuse("validator.argv", "names no program"));
        }
        if self.argv.len() > MAX_ARGV_ENTRIES {
            return Err(refuse(
                "validator.argv",
                format!("at most {MAX_ARGV_ENTRIES} entries are accepted"),
            ));
        }
        for (index, arg) in self.argv.iter().enumerate() {
            let field = format!("validator.argv[{index}]");
            if index == 0 {
                validate_program(arg).map_err(|reason| refuse(field.clone(), reason))?;
            }
            if arg.len() > MAX_ARG_BYTES {
                return Err(refuse(field, format!("longer than {MAX_ARG_BYTES} bytes")));
            }
            if arg.contains('\0') {
                return Err(refuse(field, "contains a NUL byte"));
            }
        }
        if let Some(cwd) = &self.cwd {
            // `.` is the workspace itself, which the path rule below accepts.
            validate_relative_path(cwd).map_err(|reason| refuse("validator.cwd", reason))?;
        }
        if let Some(timeout) = self.timeout_secs {
            if !(1..=MAX_VALIDATOR_TIMEOUT_SECS).contains(&timeout) {
                return Err(refuse(
                    "validator.timeoutSecs",
                    format!("must be between 1 and {MAX_VALIDATOR_TIMEOUT_SECS}"),
                ));
            }
        }
        if self.env.len() > MAX_ENV_ENTRIES {
            return Err(refuse(
                "validator.env",
                format!("at most {MAX_ENV_ENTRIES} variables are accepted"),
            ));
        }
        for (name, value) in &self.env {
            let field = format!("validator.env.{name}");
            if !is_env_name(name) {
                return Err(refuse(
                    field,
                    "is not a variable name ([A-Za-z_][A-Za-z0-9_]*)",
                ));
            }
            if name.starts_with(RESERVED_ENV_PREFIX) {
                return Err(refuse(
                    field,
                    format!("names starting with {RESERVED_ENV_PREFIX} are Agent Harbor's"),
                ));
            }
            if value.len() > MAX_ARG_BYTES || value.contains('\0') {
                return Err(refuse(
                    field,
                    format!(
                        "the value is longer than {MAX_ARG_BYTES} bytes or contains a NUL byte"
                    ),
                ));
            }
        }
        Ok(())
    }
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(first) if first == '_' || first.is_ascii_alphabetic())
        && chars.all(|ch| ch == '_' || ch.is_ascii_alphanumeric())
}

/// Whether `path` is absolute on any platform a request may reach: a leading
/// `/` or `\`, or a drive prefix (`C:`). Checked as text rather than through
/// `Path`, so a Windows-only form is recognized on every host.
pub fn is_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic())
}

/// The validator's program, `argv[0]` (TCC-AREQ9): an absolute path, or a
/// bare name looked up on the validator's `PATH`. A relative path with a
/// separator (`./check.sh`, `scripts/validate`) is refused: it would resolve
/// against the working directory, inside the workspace the agent writes, so
/// the agent could replace the program that judges it and have it run
/// outside its sandbox. `.` and `..` are refused for the same reason.
fn validate_program(program: &str) -> Result<(), String> {
    if program.trim().is_empty() {
        return Err("the program name is empty".to_string());
    }
    if is_absolute_path(program) {
        return Ok(());
    }
    if program.contains(['/', '\\']) {
        return Err(
            "the program must be an absolute path or a bare name looked up on PATH; a relative \
             path would resolve inside the workspace the agent can write"
                .to_string(),
        );
    }
    if program == "." || program == ".." {
        return Err("the program must name an executable".to_string());
    }
    Ok(())
}

/// A required path: a workspace-relative path ([`validate_relative_path`]),
/// or an absolute one with the same bounds and no `..` component, which the
/// server must then find inside a writable sandbox path of the same request
/// (TCC-AREQ2).
fn validate_required_path(path: &str) -> Result<(), String> {
    if !is_absolute_path(path) {
        return validate_relative_path(path);
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(format!("longer than {MAX_PATH_BYTES} bytes"));
    }
    if path.contains('\0') {
        return Err("contains a NUL byte".to_string());
    }
    if path.split(['/', '\\']).any(|segment| segment == "..") {
        return Err("may not contain a `..` component".to_string());
    }
    Ok(())
}

/// A path the server joins onto the workspace: non-empty, bounded, relative on
/// every platform (no root, no drive or UNC prefix), and without a `..`
/// component, so the joined path stays below the workspace lexically. Symbolic
/// links are the evaluator's to resolve.
fn validate_relative_path(path: &str) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("is empty".to_string());
    }
    if path.len() > MAX_PATH_BYTES {
        return Err(format!("longer than {MAX_PATH_BYTES} bytes"));
    }
    if path.contains('\0') {
        return Err("contains a NUL byte".to_string());
    }
    if is_absolute_path(path) {
        return Err("must be relative to the workspace".to_string());
    }
    if path.split(['/', '\\']).any(|segment| segment == "..") {
        return Err("may not contain a `..` component".to_string());
    }
    for component in Path::new(path).components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir => return Err("may not contain a `..` component".to_string()),
            Component::RootDir | Component::Prefix(_) => {
                return Err("must be relative to the workspace".to_string());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn criteria(json: serde_json::Value) -> Result<CompletionCriteria, String> {
        let parsed: CompletionCriteria =
            serde_json::from_value(json).map_err(|error| error.to_string())?;
        parsed.validate().map_err(|error| error.to_string())?;
        Ok(parsed)
    }

    /// TCC-AREQ9: the validator's program is an absolute path or a bare name
    /// looked up on `PATH`. A relative path with a separator would resolve
    /// inside the workspace the agent writes, so the agent could replace the
    /// program that judges it; it is refused, naming the field.
    #[test]
    fn test_tcc_a_validator_program_is_absolute_or_a_bare_name() {
        let with_program = |program: &str| {
            criteria(serde_json::json!({
                "requiredPaths": ["out.txt"],
                "validator": { "argv": [program, "out.txt"] }
            }))
        };
        with_program("/opt/checks/lint-report").expect("an absolute program is accepted");
        with_program("python3").expect("a bare name is looked up on PATH");
        for relative in [
            "./check.sh",
            "scripts/validate",
            "../outside/check",
            "bin\\check.exe",
            ".",
            "..",
        ] {
            let refused = with_program(relative).expect_err(relative);
            assert!(
                refused.contains("validator.argv[0]"),
                "{relative}: the refusal names the field: {refused}"
            );
        }
        // Only the program is constrained: an argument may be any path.
        criteria(serde_json::json!({
            "requiredPaths": ["out.txt"],
            "validator": { "argv": ["/opt/checks/lint-report", "./reports/out.txt"] }
        }))
        .expect("arguments are the program's to interpret");
    }

    /// TCC-AREQ2: the documented example parses, validates and keeps its
    /// wire spelling; the defaults are the documented ones.
    #[test]
    fn test_tcc_the_documented_criteria_parse_and_default() {
        let parsed = criteria(serde_json::json!({
            "requiredPaths": ["reports/summary.md"],
            "validator": {
                "argv": ["/opt/checks/lint-report", "reports/summary.md"],
                "cwd": ".",
                "timeoutSecs": 300,
                "env": { "REPORT_SCHEMA": "/opt/checks/report.schema.json" }
            },
            "maxAttempts": 3
        }))
        .expect("the spec's example is valid");
        let round_trip = serde_json::to_value(&parsed).expect("serializes");
        assert_eq!(round_trip["requiredPaths"][0], "reports/summary.md");
        assert_eq!(round_trip["validator"]["timeoutSecs"], 300);

        criteria(serde_json::json!({ "requiredPaths": ["/srv/reports/r1/report.json"] }))
            .expect("an absolute path is the server's to place inside a writable path");
        let minimal = criteria(serde_json::json!({ "requiredPaths": ["out.txt"] }))
            .expect("a path alone is a criterion");
        assert_eq!(minimal.effective_max_attempts(), DEFAULT_MAX_ATTEMPTS);
        assert_eq!(minimal.effective_on_exhausted(), ExhaustedOutcome::Wait);
        let failing =
            criteria(serde_json::json!({ "requiredPaths": ["a"], "onExhausted": "fail" }))
                .expect("onExhausted fail");
        assert_eq!(failing.effective_on_exhausted(), ExhaustedOutcome::Fail);
        assert!(
            criteria(serde_json::json!({ "requiredPaths": ["a"], "onExhausted": "retry" }))
                .is_err()
        );
        assert_eq!(minimal.effective_output_bytes(), 64 * 1024);
        assert_eq!(minimal.effective_notification_chars(), 2000);
        assert_eq!(minimal.effective_follow_up_chars(), 4000);
        let limited = criteria(serde_json::json!({
            "requiredPaths": ["out.txt"],
            "limits": { "outputBytes": 2048, "notificationChars": 300, "followUpChars": 9000 }
        }))
        .expect("limits inside their bounds");
        assert_eq!(limited.effective_output_bytes(), 2048);
        assert_eq!(limited.effective_notification_chars(), 300);
        assert_eq!(limited.effective_follow_up_chars(), 9000);
        let validator_only = criteria(serde_json::json!({ "validator": { "argv": ["true"] } }))
            .expect("a validator alone is a criterion");
        let validator = validator_only.validator.expect("validator");
        assert_eq!(
            validator.effective_timeout_secs(),
            DEFAULT_VALIDATOR_TIMEOUT_SECS
        );
        assert_eq!(validator.effective_cwd(), ".");
    }

    /// TCC-AREQ2: every malformed criterion is refused, naming its field.
    #[test]
    fn test_tcc_malformed_criteria_are_refused_naming_the_field() {
        let cases: Vec<(serde_json::Value, &str)> = vec![
            (serde_json::json!({}), "requiredPaths"),
            (
                serde_json::json!({ "requiredPaths": ["/reports/../etc/passwd"] }),
                "requiredPaths[0]",
            ),
            (
                serde_json::json!({ "validator": { "argv": ["x"], "cwd": "/abs" } }),
                "validator.cwd",
            ),
            (
                serde_json::json!({ "requiredPaths": ["a/../../b"] }),
                "requiredPaths[0]",
            ),
            (
                serde_json::json!({ "requiredPaths": ["C:\\x\\..\\y"] }),
                "requiredPaths[0]",
            ),
            (
                serde_json::json!({ "requiredPaths": [""] }),
                "requiredPaths[0]",
            ),
            (
                serde_json::json!({ "requiredPaths": ["a"], "limits": { "outputBytes": 10 } }),
                "limits.outputBytes",
            ),
            (
                serde_json::json!({ "requiredPaths": ["a"], "limits": { "notificationChars": 9000 } }),
                "limits.notificationChars",
            ),
            (
                serde_json::json!({ "requiredPaths": ["a"], "limits": { "followUpChars": 1 } }),
                "limits.followUpChars",
            ),
            (
                serde_json::json!({ "requiredPaths": ["a"], "maxAttempts": 0 }),
                "maxAttempts",
            ),
            (
                serde_json::json!({ "requiredPaths": ["a"], "maxAttempts": 21 }),
                "maxAttempts",
            ),
            (
                serde_json::json!({ "validator": { "argv": [] } }),
                "validator.argv",
            ),
            (
                serde_json::json!({ "validator": { "argv": [" "] } }),
                "validator.argv[0]",
            ),
            (
                serde_json::json!({ "validator": { "argv": ["x"], "cwd": "../up" } }),
                "validator.cwd",
            ),
            (
                serde_json::json!({ "validator": { "argv": ["x"], "timeoutSecs": 0 } }),
                "validator.timeoutSecs",
            ),
            (
                serde_json::json!({ "validator": { "argv": ["x"], "timeoutSecs": 3601 } }),
                "validator.timeoutSecs",
            ),
            (
                serde_json::json!({ "validator": { "argv": ["x"], "env": { "AH_SESSION_ID": "x" } } }),
                "validator.env.AH_SESSION_ID",
            ),
            (
                serde_json::json!({ "validator": { "argv": ["x"], "env": { "1BAD": "x" } } }),
                "validator.env.1BAD",
            ),
        ];
        for (json, field) in cases {
            let refusal = criteria(json.clone()).expect_err(&format!("{json} must be refused"));
            assert!(
                refusal.contains(&format!("completionCriteria.{field}:")),
                "{json}: the refusal names {field}: {refusal}"
            );
        }
        let too_many: Vec<String> = (0..=MAX_REQUIRED_PATHS).map(|i| format!("p{i}")).collect();
        assert!(criteria(serde_json::json!({ "requiredPaths": too_many })).is_err());
    }

    /// TCC-AREQ2: a misspelled key is an error, never a criterion that is
    /// silently ignored.
    #[test]
    fn test_tcc_unknown_keys_are_refused() {
        for json in [
            serde_json::json!({ "requiredPath": ["a"] }),
            serde_json::json!({ "validator": { "argv": ["x"], "timeout": 5 } }),
        ] {
            let error = criteria(json.clone()).expect_err("unknown key");
            assert!(error.contains("unknown field"), "{json}: {error}");
        }
    }
}
