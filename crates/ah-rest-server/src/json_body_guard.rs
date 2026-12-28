// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The JSON-body routes that read their raw body require a JSON
//! `Content-Type` (specs/REST-Service/API.md §"Security and Tenancy",
//! **Origin**).
//!
//! These handlers take the body as bytes and parse it as JSON themselves
//! (axum's `Json` extractor, which refuses another media type with `415`,
//! does not run). A browser sends a cross-site `text/plain`,
//! `application/x-www-form-urlencoded` or `multipart/form-data` POST without
//! a preflight, so without this check such a page could reach them with a
//! JSON text. The Origin check (`crate::host_guard`) refuses that page
//! already; this is the second wall: a request that changes state (any
//! method but `GET`, `HEAD` and `OPTIONS`) on one of these routes with a
//! body whose media type is not `application/json` or `application/*+json`
//! is refused with `415 Unsupported Media Type`, whatever its origin.
//!
//! A handler that takes `body: Bytes` and parses it with
//! `serde_json::from_slice` belongs in [`JSON_BODY_ROUTES`]; one that reads
//! another media type (audio, a recording, a file's bytes, a signed webhook,
//! an OTLP export) does not.

use ah_http_guard::PathPattern;
use axum::body::HttpBody as _;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

/// The routes whose handler parses a raw body as JSON (`*`: one path
/// segment).
pub const JSON_BODY_ROUTES: [&str; 36] = [
    "/api/v1/tasks",
    "/api/v1/sandbox-jobs",
    "/api/v1/sandbox-jobs/cleanup",
    "/api/v1/sessions/*/account-switch",
    "/api/v1/areqs/*/approve",
    "/api/v1/areqs/*/reject",
    "/api/v1/manager/conversations/*/settle",
    "/api/v1/manager/conversations/*/reopen",
    "/api/v1/manager/conversations/*/read",
    "/api/v1/login-mailboxes",
    "/api/v1/login-mailboxes/*/pending-logins",
    "/api/v1/login-mailboxes/*/activate",
    "/api/v1/inbox/cursors/*/next",
    "/api/v1/inbox/cursors/*/prev",
    "/api/v1/inbox/items/*/claim",
    "/api/v1/browser-helpers/captcha-reservations",
    "/api/v1/browser-helpers/captcha-settlements",
    "/api/v1/fleet/remedies/*/dismiss",
    "/api/v1/sessions/*/commands/*/keys",
    "/api/v1/sessions/*/connector-record",
    "/api/v1/voice/endpoints/pairings",
    "/api/v1/voice/endpoints/pairings/*/confirm",
    // `PATCH`: an endpoint's room.
    "/api/v1/voice/endpoints/*",
    // A paired endpoint's heartbeat (its segments are audio, not JSON).
    "/api/v1/voice/endpoints/*/heartbeat",
    "/api/v1/session-queue/*",
    "/api/v1/session-snapshot-intents",
    "/api/v1/session-snapshot-intents/*/*",
    "/api/v1/extensions/*/setup/plans",
    "/api/v1/extensions/*/setup/plans/*/apply",
    "/api/v1/account-limits/refresh",
    "/api/v1/account-limits/*/refresh",
    // An account's observations, `observations:batch` among them.
    "/api/v1/account-limits/*",
    "/api/v1/breakage-reports/outbox",
    // `PATCH`.
    "/api/v1/capability-policy/*",
    // `DELETE` with a reason.
    "/api/v1/sessions/*",
    "/api/onboard/complete",
];

/// Whether `value` names JSON: `application/json` or `application/<x>+json`,
/// with any parameters.
fn is_json(value: &HeaderValue) -> bool {
    let Ok(value) = value.to_str() else {
        return false;
    };
    let essence = value.split(';').next().unwrap_or("").trim().to_ascii_lowercase();
    essence == "application/json"
        || essence
            .strip_prefix("application/")
            .is_some_and(|subtype| subtype.ends_with("+json"))
}

/// Whether the request has a body: anything but a body known to be empty
/// (an empty body needs no media type; several of these routes take an
/// optional one). Read from the body itself, not from `Content-Length` or
/// `Transfer-Encoding`: an HTTP/2 request streams its body with neither.
fn has_body(request: &Request) -> bool {
    request.body().size_hint().exact() != Some(0)
}

/// Refuse a body that is not JSON on [`JSON_BODY_ROUTES`] (module docs).
pub async fn json_body_guard(request: Request, next: Next) -> Response {
    let method = request.method();
    let checked = method != Method::GET
        && method != Method::HEAD
        && method != Method::OPTIONS
        && has_body(&request)
        && JSON_BODY_ROUTES
            .iter()
            .any(|route| PathPattern::new(route).matches(request.uri().path()));
    if checked && !request.headers().get(header::CONTENT_TYPE).is_some_and(is_json) {
        let mut response = (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            axum::Json(serde_json::json!({
                "type": "https://docs.agent-harbor.dev/errors/unsupported-media-type",
                "title": "Unsupported Media Type",
                "status": 415,
                "detail": "this route takes a JSON body: send it with Content-Type: application/json",
            })),
        )
            .into_response();
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        return response;
    }
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn request(body: Body, headers: &[(&str, &str)]) -> Request {
        let mut builder = axum::http::Request::builder().method(Method::POST).uri("/api/v1/tasks");
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.body(body).unwrap()
    }

    /// A body counts whatever the headers say: a streamed body (an HTTP/2
    /// request's, with no `Content-Length`) is a body; an empty one is not.
    #[test]
    fn a_body_is_read_from_the_body_not_its_headers() {
        let streamed = Body::from_stream(futures::stream::iter([Ok::<_, std::io::Error>(
            axum::body::Bytes::from_static(b"{}"),
        )]));
        assert!(has_body(&request(streamed, &[])));
        assert!(has_body(&request(Body::from("{}"), &[])));
        assert!(!has_body(&request(Body::empty(), &[])));
        assert!(!has_body(&request(
            Body::empty(),
            &[("content-length", "0")]
        )));
    }
}
