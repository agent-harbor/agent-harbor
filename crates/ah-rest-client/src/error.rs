// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Error types for the REST API client

use ah_rest_api_contract::ProblemDetails;
use reqwest::StatusCode;
use thiserror::Error;

/// Errors that can occur when using the REST API client
#[derive(Debug, Error)]
pub enum RestClientError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),

    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("URL parsing error: {0}")]
    Url(#[from] url::ParseError),

    #[error("API contract error: {0}")]
    ApiContract(#[from] ah_rest_api_contract::ApiContractError),

    #[error("Authentication error: {0}")]
    Auth(String),

    /// A test run asked to reach a server that is not on this host
    /// ([`crate::test_isolation::off_host_refusal`]); nothing was sent.
    #[error("{0}")]
    RefusedUnderTest(String),

    /// The server refused the request. It reads as the problem document's
    /// title, detail and field errors, with the status the response carried
    /// (which the document may omit), e.g.
    /// `Session Not Found: Session with ID 'x' not found (HTTP 404)`.
    #[error("{}", .details.describe_with_status(Some(.status.as_u16())))]
    ServerError {
        status: StatusCode,
        // Box the potentially large ProblemDetails to reduce enum size per clippy::result_large_err
        details: Box<ProblemDetails>,
    },

    #[error("Unexpected response format: {0}")]
    UnexpectedResponse(String),

    #[error("SSE stream error: {0}")]
    Sse(String),

    #[error("Connection timeout")]
    Timeout,

    #[error("Rate limited: {0}")]
    RateLimited(String),
}

/// Result type alias for REST client operations
pub type RestClientResult<T> = Result<T, RestClientError>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn server_error(
        status: StatusCode,
        title: &str,
        detail: &str,
        errors: HashMap<String, Vec<String>>,
    ) -> RestClientError {
        RestClientError::ServerError {
            status,
            details: Box::new(ProblemDetails {
                problem_type: "https://docs.example.com/errors/not-found".to_string(),
                title: title.to_string(),
                status: Some(status.as_u16()),
                detail: detail.to_string(),
                errors,
            }),
        }
    }

    /// The `Debug` dump's markers: struct and field names, `Some(..)` and the
    /// empty `errors` map. None of them belongs in a user-facing message.
    fn assert_no_debug_dump(message: &str) {
        for marker in ["ProblemDetails {", "problem_type", "Some(", "errors: {}"] {
            assert!(
                !message.contains(marker),
                "the message carries the Debug dump marker {marker:?}: {message}"
            );
        }
    }

    /// A refusal reads as the problem's title, detail and status
    /// (RFC 9457 §3.1), as `ah session show <unknown-id>` prints it.
    #[test]
    fn test_server_error_renders_problem_title_detail_and_status() {
        let error = server_error(
            StatusCode::NOT_FOUND,
            "Session Not Found",
            "Session with ID 'nope' not found",
            HashMap::new(),
        );
        let message = error.to_string();
        assert_eq!(
            message,
            "Session Not Found: Session with ID 'nope' not found (HTTP 404)"
        );
        assert_no_debug_dump(&message);
    }

    /// Per-field validation errors are listed by field, sorted, with each
    /// field's messages joined.
    #[test]
    fn test_server_error_renders_field_errors_readably() {
        let error = server_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Validation Failed",
            "The request is invalid",
            HashMap::from([
                (
                    "prompt".to_string(),
                    vec!["is empty".to_string(), "is too long".to_string()],
                ),
                ("agent".to_string(), vec!["is required".to_string()]),
            ]),
        );
        let message = error.to_string();
        assert_eq!(
            message,
            "Validation Failed: The request is invalid (HTTP 422); agent: is required; \
             prompt: is empty, is too long"
        );
        assert_no_debug_dump(&message);
    }

    /// A problem document without its own `status` member still names the
    /// status the server answered with.
    #[test]
    fn test_server_error_names_the_response_status_when_the_problem_omits_it() {
        let error = RestClientError::ServerError {
            status: StatusCode::BAD_GATEWAY,
            details: Box::new(ProblemDetails {
                problem_type: "about:blank".to_string(),
                title: "Bad Gateway".to_string(),
                status: None,
                detail: String::new(),
                errors: HashMap::new(),
            }),
        };
        let message = error.to_string();
        assert_eq!(message, "Bad Gateway (HTTP 502)");
        assert_no_debug_dump(&message);
    }
}
