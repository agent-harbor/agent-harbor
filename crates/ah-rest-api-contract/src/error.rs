// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for API contract validation and parsing

use thiserror::Error;

/// Errors that can occur during API contract validation and parsing
#[derive(Debug, Error)]
pub enum ApiContractError {
    #[error("Validation error: {0}")]
    Validation(#[from] validator::ValidationErrors),

    #[error("JSON parsing error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("URL parsing error: {0}")]
    Url(#[from] url::ParseError),

    #[error("UUID parsing error: {0}")]
    Uuid(#[from] uuid::Error),

    #[error("Invalid session status: {0}")]
    InvalidSessionStatus(String),

    #[error("Invalid event type: {0}")]
    InvalidEventType(String),

    #[error("Invalid log level: {0}")]
    InvalidLogLevel(String),

    #[error("Invalid repo mode: {0}")]
    InvalidRepoMode(String),

    #[error("Invalid runtime type: {0}")]
    InvalidRuntimeType(String),

    #[error("Invalid delivery mode: {0}")]
    InvalidDeliveryMode(String),

    #[error("Invalid ULID format: {0}")]
    InvalidUlid(String),
}

/// Problem+JSON error response format as per RFC 7807
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "utoipa", derive(utoipa::ToSchema))]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub detail: String,
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty", default)]
    pub errors: std::collections::HashMap<String, Vec<String>>,
}

impl ProblemDetails {
    /// The problem as one user-facing sentence, naming `status` as its HTTP
    /// status (`None` leaves the status out).
    ///
    /// It reads `<title>: <detail> (HTTP <status>)` followed by
    /// `; <field>: <message>, <message>` for each per-field error, fields
    /// sorted so the sentence is stable. An empty title or detail is left
    /// out rather than rendered as a dangling `: `. The members are RFC 9457's
    /// (<https://www.rfc-editor.org/rfc/rfc9457#section-3.1>), so a refusal
    /// reads in the server's own words.
    ///
    /// A REST client names the status the response actually carried, which a
    /// problem document may omit; [`Display`](std::fmt::Display) names the
    /// document's own.
    #[must_use]
    pub fn describe_with_status(&self, status: Option<u16>) -> String {
        let title = self.title.trim();
        let detail = self.detail.trim();
        let mut message = match (title.is_empty(), detail.is_empty()) {
            (false, false) if title != detail => format!("{title}: {detail}"),
            (false, _) => title.to_string(),
            (true, false) => detail.to_string(),
            (true, true) => String::new(),
        };
        if let Some(status) = status {
            if message.is_empty() {
                message = format!("HTTP {status}");
            } else {
                message.push_str(&format!(" (HTTP {status})"));
            }
        }
        let mut fields: Vec<&String> = self.errors.keys().collect();
        fields.sort();
        for field in fields {
            // A field without messages is still named; no separator leads a
            // sentence that has nothing before it.
            let messages = self.errors[field].join(", ");
            let entry = if messages.is_empty() {
                field.clone()
            } else {
                format!("{field}: {messages}")
            };
            if !message.is_empty() {
                message.push_str("; ");
            }
            message.push_str(&entry);
        }
        message
    }
}

impl std::fmt::Display for ProblemDetails {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe_with_status(self.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn problem(title: &str, detail: &str, status: Option<u16>) -> ProblemDetails {
        ProblemDetails {
            problem_type: "about:blank".to_string(),
            title: title.to_string(),
            status,
            detail: detail.to_string(),
            errors: HashMap::new(),
        }
    }

    /// A problem displays as its title, detail and own status.
    #[test]
    fn test_problem_details_display_reads_title_detail_and_status() {
        let problem = problem(
            "Session Not Found",
            "Session with ID 'nope' not found",
            Some(404),
        );
        assert_eq!(
            problem.to_string(),
            "Session Not Found: Session with ID 'nope' not found (HTTP 404)"
        );
    }

    /// Missing members are left out instead of leaving stray separators.
    #[test]
    fn test_problem_details_display_omits_missing_members() {
        assert_eq!(
            problem("Conflict", "", Some(409)).to_string(),
            "Conflict (HTTP 409)"
        );
        assert_eq!(
            problem("", "the session already ended", None).to_string(),
            "the session already ended"
        );
        assert_eq!(
            problem("Bad Gateway", "Bad Gateway", None).to_string(),
            "Bad Gateway"
        );
        assert_eq!(problem("", "", Some(500)).to_string(), "HTTP 500");
    }

    /// Per-field errors follow, sorted by field, each field's messages joined.
    #[test]
    fn test_problem_details_display_lists_field_errors_sorted() {
        let mut problem = problem("Validation Failed", "The request is invalid", Some(422));
        problem.errors = HashMap::from([
            (
                "prompt".to_string(),
                vec!["is empty".to_string(), "is too long".to_string()],
            ),
            ("agent".to_string(), vec!["is required".to_string()]),
        ]);
        assert_eq!(
            problem.to_string(),
            "Validation Failed: The request is invalid (HTTP 422); agent: is required; prompt: is \
             empty, is too long"
        );
    }

    /// Field errors of a problem with no title, detail or status start the
    /// sentence themselves, and a field without messages is still named.
    #[test]
    fn test_problem_details_display_of_field_errors_alone_has_no_stray_separators() {
        let mut problem = problem("", "", None);
        problem.errors = HashMap::from([
            ("agent".to_string(), vec!["is required".to_string()]),
            ("prompt".to_string(), Vec::new()),
        ]);
        assert_eq!(problem.to_string(), "agent: is required; prompt");
    }

    /// The wire format is untouched: the serialized document has the RFC 9457
    /// member names, not the display sentence.
    #[test]
    fn test_problem_details_wire_format_is_unchanged() {
        let json = serde_json::to_value(problem("Conflict", "busy", Some(409))).unwrap();
        assert_eq!(
            json,
            serde_json::json!({"type": "about:blank", "title": "Conflict", "status": 409, "detail": "busy"})
        );
    }
}
