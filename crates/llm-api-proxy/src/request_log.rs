// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `llm_proxy_request_completed` and `llm_proxy_upstream_failed`
//! (specs/Fleet-Observability.md § 3.5, FOBS-AREQ13): one DEBUG line for
//! every request the forwarding proxy serves, and a WARN when its upstream
//! failed, each with the status the client was given.
//!
//! Those two facts are known in different places. The provider and its
//! answer are known inside [`crate::proxy::LlmApiProxy::proxy_request`]; the
//! status the client gets is chosen afterwards by the HTTP handler, which
//! answers most proxy errors with a `200` carrying an error document and
//! relays some provider errors unchanged. So `proxy_request` reports what it
//! knows with [`report`], and [`log_request_outcomes`], a middleware around
//! the handlers, logs each report once the handler's response exists.
//! A request served outside that middleware (a WebSocket turn, a Cursor
//! stream served from a spawned task, a library caller) is logged at once,
//! its client status "not reported". So is a request whose client went away
//! before it was answered.

use std::fmt::Display;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::Error;
use crate::proxy::ProxyResponse;

/// How a field the proxy cannot know is logged (specs/Fleet-Observability.md
/// § 3.1).
const NOT_REPORTED: &str = "not reported";

/// What `proxy_request` learns about a request while serving it: who served
/// it, what that upstream answered, and how long the proxy waited on its
/// behalf.
#[derive(Debug, Default)]
pub struct RequestRecord {
    /// The provider or local backend the request was sent to, once chosen.
    pub provider: Option<String>,
    /// The HTTP status the upstream answered with, when it answered.
    pub upstream_status: Option<u16>,
    /// Time spent absorbing credential and rate-limit waits, ms.
    pub wait_ms: u64,
    /// Whether the request left for its upstream. An error after that is
    /// the upstream's; one before it is the proxy's own.
    pub sent: bool,
}

/// A request `proxy_request` is serving, reported when it finishes or, if
/// its future is dropped first (the client went away), when it is dropped.
#[derive(Debug)]
pub struct PendingRequest {
    request_id: String,
    model: Option<String>,
    started: Instant,
    record: RequestRecord,
    reported: bool,
}

impl PendingRequest {
    /// Start timing the request `request_id` for `model`.
    pub fn new(request_id: String, model: Option<String>) -> Self {
        Self {
            request_id,
            model,
            started: Instant::now(),
            record: RequestRecord::default(),
            reported: false,
        }
    }

    /// Where the request's serving records what it learns.
    pub fn record(&mut self) -> &mut RequestRecord {
        &mut self.record
    }

    /// Report the request with the result `proxy_request` returns.
    pub fn finish(mut self, result: &crate::error::Result<ProxyResponse>) {
        self.reported = true;
        report(self.outcome(Some(result)));
    }

    fn outcome(&mut self, result: Option<&crate::error::Result<ProxyResponse>>) -> RequestOutcome {
        RequestOutcome::new(
            std::mem::take(&mut self.request_id),
            self.model.take(),
            std::mem::take(&mut self.record),
            result,
            self.started.elapsed(),
        )
    }
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        if !self.reported {
            // Abandoned: no result, and no client left to answer.
            self.outcome(None).log(None);
        }
    }
}

/// A served request, ready to be logged once the client's status is known.
#[derive(Debug, Clone)]
pub struct RequestOutcome {
    request_id: String,
    model: Option<String>,
    provider: Option<String>,
    upstream_status: Option<u16>,
    duration_ms: u64,
    wait_ms: u64,
    /// Why the upstream failed, scrubbed; `None` when it did not.
    failure: Option<String>,
}

impl RequestOutcome {
    /// The outcome of the request `request_id` for `model`, from what
    /// `proxy_request` recorded and the result it returns; `None` when the
    /// request was abandoned before it had one.
    pub fn new(
        request_id: String,
        model: Option<String>,
        record: RequestRecord,
        result: Option<&crate::error::Result<ProxyResponse>>,
        duration: Duration,
    ) -> Self {
        // A provider error that carries the upstream's status names it; `0`
        // is the proxy's marker for "no answer" (a transport failure).
        let upstream_status =
            match result {
                Some(Err(
                    Error::Provider { status, .. } | Error::CredentialError { status, .. },
                )) if *status != 0 => Some(*status),
                _ => record.upstream_status,
            };
        Self {
            request_id,
            model,
            provider: record.provider.clone(),
            upstream_status,
            duration_ms: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
            wait_ms: record.wait_ms,
            failure: result.and_then(|result| upstream_failure(result, &record, upstream_status)),
        }
    }

    /// Log the outcome: `llm_proxy_request_completed` at DEBUG, and
    /// `llm_proxy_upstream_failed` at WARN when the upstream failed.
    /// `client_status` is `None` when the client's status is not known here.
    pub fn log(&self, client_status: Option<u16>) {
        // The fields are formatted below, so a proxy that logs no DEBUG
        // skips that work for every request that did not fail.
        if self.failure.is_none() && !tracing::enabled!(tracing::Level::DEBUG) {
            return;
        }
        let client_status = shown(client_status);
        let upstream_status = shown(self.upstream_status);
        let provider = self.provider.as_deref().unwrap_or(NOT_REPORTED);
        tracing::debug!(
            event = "llm_proxy_request_completed",
            request_id = %self.request_id,
            provider,
            model = self.model.as_deref().unwrap_or(NOT_REPORTED),
            client_status = %client_status,
            upstream_status = %upstream_status,
            duration_ms = self.duration_ms,
            wait_ms = self.wait_ms,
            "served a request"
        );
        if let Some(error) = &self.failure {
            tracing::warn!(
                event = "llm_proxy_upstream_failed",
                request_id = %self.request_id,
                provider,
                upstream_status = %upstream_status,
                client_status = %client_status,
                error = %error,
                "the upstream of a request failed"
            );
        }
    }
}

/// `value`, or "not reported" when it is not known.
fn shown(value: Option<impl Display>) -> String {
    value.map_or_else(|| NOT_REPORTED.to_string(), |value| value.to_string())
}

/// The longest `error` logged, in bytes: an upstream's error can quote a
/// whole HTML page or a truncated completion (FOBS-AREQ13: the log stays
/// readable).
const MAX_ERROR_LEN: usize = 1024;

/// Why the upstream failed, or `None` when it did not: the provider or the
/// local backend could not be reached or read, refused the request, or
/// answered with an error status. A refusal the proxy made itself (a spend
/// limit, a parked session, a request it could not convert) never reached an
/// upstream and is not one. The text quotes what the upstream sent, so it is
/// scrubbed (FOBS-AREQ4, decision D8) and bounded.
fn upstream_failure(
    result: &crate::error::Result<ProxyResponse>,
    record: &RequestRecord,
    upstream_status: Option<u16>,
) -> Option<String> {
    match result {
        Err(
            error @ (Error::Provider { .. }
            | Error::HttpClient { .. }
            | Error::CredentialsExhausted { .. }
            | Error::CredentialError { .. }
            | Error::RateLimit { .. }),
        ) => Some(scrubbed(&error.to_string())),
        Err(error) if record.sent => Some(scrubbed(&error.to_string())),
        Err(_) => None,
        Ok(_) if record.sent => upstream_status
            .filter(|status| *status >= 400)
            .map(|status| format!("the upstream answered HTTP {status}")),
        Ok(_) => None,
    }
}

/// `text` scrubbed of secrets and cut to [`MAX_ERROR_LEN`] bytes, on a
/// character boundary.
fn scrubbed(text: &str) -> String {
    let mut text = ah_rest_api_contract::redaction::redact_secrets(text);
    if text.len() > MAX_ERROR_LEN {
        let mut end = MAX_ERROR_LEN;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

/// The outcomes of the requests one HTTP handler served.
type Outcomes = Arc<Mutex<Vec<RequestOutcome>>>;

tokio::task_local! {
    /// The outcomes of the requests the current HTTP handler served, set by
    /// [`log_request_outcomes`] around the handler.
    static PENDING: Outcomes;
}

/// Takes the outcomes of one handler; logs what is left, without a client
/// status, when the handler's future is dropped before it answered (the
/// client went away, or the handler panicked).
struct HandlerOutcomes(Outcomes);

impl HandlerOutcomes {
    fn take(&self) -> Vec<RequestOutcome> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }
}

impl Drop for HandlerOutcomes {
    fn drop(&mut self) {
        for outcome in self.take() {
            outcome.log(None);
        }
    }
}

/// Hand `outcome` to the middleware serving the current HTTP request, or log
/// it now, without a client status, when there is none.
pub fn report(outcome: RequestOutcome) {
    let mut outcome = Some(outcome);
    let _ = PENDING.try_with(|pending| {
        if let Some(outcome) = outcome.take() {
            pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(outcome);
        }
    });
    if let Some(outcome) = outcome {
        outcome.log(None);
    }
}

/// Middleware that logs every request the handler served through
/// `proxy_request`, with the status the handler answered the client with.
pub async fn log_request_outcomes(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let outcomes = HandlerOutcomes(Outcomes::default());
    let response = PENDING.scope(outcomes.0.clone(), next.run(request)).await;
    let client_status = response.status().as_u16();
    for outcome in outcomes.take() {
        outcome.log(Some(client_status));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("log lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
        type Writer = Captured;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn logged(run: impl FnOnce()) -> String {
        let log = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        let text = String::from_utf8_lossy(&log.0.lock().expect("log lock")).into_owned();
        text
    }

    fn record(provider: &str, upstream_status: Option<u16>) -> RequestRecord {
        RequestRecord {
            provider: Some(provider.to_string()),
            upstream_status,
            wait_ms: 7,
            sent: true,
        }
    }

    fn provider_error(status: u16, message: &str) -> Error {
        Error::Provider {
            provider: "anthropic".to_string(),
            status,
            message: message.to_string(),
            retry_after: None,
            headers: HashMap::new(),
        }
    }

    #[test]
    fn a_served_request_is_one_debug_line_and_no_warning() {
        let ok = Ok(ProxyResponse::with_defaults(
            200,
            serde_json::Value::Null,
            HashMap::new(),
            None,
        ));
        let text = logged(|| {
            RequestOutcome::new(
                "req-1".into(),
                Some("m".into()),
                record("anthropic", Some(200)),
                Some(&ok),
                Duration::from_millis(42),
            )
            .log(Some(200));
        });
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1, "{text}");
        for field in [
            "DEBUG",
            "event=\"llm_proxy_request_completed\"",
            "request_id=req-1",
            "provider=\"anthropic\"",
            "model=\"m\"",
            "client_status=200",
            "upstream_status=200",
            "duration_ms=42",
            "wait_ms=7",
        ] {
            assert!(lines[0].contains(field), "{field}: {}", lines[0]);
        }
    }

    #[test]
    fn a_failed_upstream_warns_with_the_status_the_client_got_and_no_secret() {
        let failed = Err(provider_error(
            503,
            "overloaded; key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA was refused",
        ));
        let text = logged(|| {
            RequestOutcome::new(
                "req-2".into(),
                None,
                record("anthropic", None),
                Some(&failed),
                Duration::ZERO,
            )
            .log(Some(200));
        });
        let warn: Vec<&str> =
            text.lines().filter(|line| line.contains("llm_proxy_upstream_failed")).collect();
        assert_eq!(warn.len(), 1, "{text}");
        assert!(warn[0].contains(" WARN "), "{}", warn[0]);
        assert!(
            warn[0].contains("upstream_status=503") && warn[0].contains("client_status=200"),
            "{}",
            warn[0]
        );
        assert!(
            warn[0].contains("overloaded"),
            "the text is kept: {}",
            warn[0]
        );
        assert!(
            !text.contains("AAAAAAAAAAAAAAAA"),
            "the key is scrubbed: {text}"
        );
        assert!(text.contains("model=\"not reported\""), "{text}");
    }

    #[test]
    fn a_transport_failure_has_no_upstream_status_and_a_refusal_is_no_failure() {
        let unreachable = Err(provider_error(0, "connection refused"));
        let refused: crate::error::Result<ProxyResponse> = Err(Error::Routing {
            message: "no provider".into(),
        });
        let text = logged(|| {
            RequestOutcome::new(
                "req-3".into(),
                None,
                record("gpu-box", None),
                Some(&unreachable),
                Duration::ZERO,
            )
            .log(None);
            RequestOutcome::new(
                "req-4".into(),
                None,
                RequestRecord::default(),
                Some(&refused),
                Duration::ZERO,
            )
            .log(Some(200));
        });
        let warn: Vec<&str> =
            text.lines().filter(|line| line.contains("llm_proxy_upstream_failed")).collect();
        assert_eq!(warn.len(), 1, "{text}");
        assert!(
            warn[0].contains("request_id=req-3")
                && warn[0].contains("upstream_status=not reported")
                && warn[0].contains("client_status=not reported"),
            "{}",
            warn[0]
        );
        assert_eq!(
            text.matches("llm_proxy_request_completed").count(),
            2,
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_report_outside_the_middleware_is_logged_at_once() {
        let text = logged(|| {
            report(RequestOutcome::new(
                "req-5".into(),
                None,
                RequestRecord::default(),
                Some(&Err(Error::Routing {
                    message: "x".into(),
                })),
                Duration::ZERO,
            ));
        });
        assert!(
            text.contains("request_id=req-5") && text.contains("client_status=not reported"),
            "{text}"
        );
    }
    #[test]
    fn an_unreadable_answer_is_a_failure_and_a_refusal_before_sending_is_not() {
        let unreadable: crate::error::Result<ProxyResponse> =
            Err(serde_json::from_str::<serde_json::Value>("<html>").unwrap_err().into());
        let mut unsent = record("anthropic", None);
        unsent.sent = false;
        let text = logged(|| {
            RequestOutcome::new(
                "req-6".into(),
                None,
                record("anthropic", Some(502)),
                Some(&unreadable),
                Duration::ZERO,
            )
            .log(Some(200));
            RequestOutcome::new(
                "req-7".into(),
                None,
                unsent,
                Some(&unreadable),
                Duration::ZERO,
            )
            .log(Some(200));
        });
        let warn: Vec<&str> =
            text.lines().filter(|line| line.contains("llm_proxy_upstream_failed")).collect();
        assert_eq!(warn.len(), 1, "{text}");
        assert!(
            warn[0].contains("request_id=req-6") && warn[0].contains("upstream_status=502"),
            "{}",
            warn[0]
        );
    }

    #[test]
    fn an_error_answer_of_a_local_backend_is_a_failure() {
        let answered = Ok(ProxyResponse::with_defaults(
            404,
            serde_json::Value::Null,
            HashMap::new(),
            None,
        ));
        let text = logged(|| {
            RequestOutcome::new(
                "req-8".into(),
                None,
                record("gpu-box", Some(404)),
                Some(&answered),
                Duration::ZERO,
            )
            .log(Some(404));
        });
        assert!(
            text.contains("llm_proxy_upstream_failed")
                && text.contains("the upstream answered HTTP 404"),
            "{text}"
        );
    }

    #[test]
    fn a_long_error_is_cut_on_a_character_boundary() {
        let long = format!("{}é{}", "a".repeat(MAX_ERROR_LEN - 1), "b".repeat(4096));
        let cut = scrubbed(&long);
        assert!(cut.len() <= MAX_ERROR_LEN + "…".len(), "{}", cut.len());
        assert!(cut.ends_with('…'));
    }

    #[test]
    fn an_abandoned_request_is_logged_when_it_is_dropped() {
        let text = logged(|| {
            let mut pending = PendingRequest::new("req-9".into(), Some("m".into()));
            pending.record().provider = Some("anthropic".into());
            drop(pending);
        });
        assert_eq!(
            text.matches("llm_proxy_request_completed").count(),
            1,
            "{text}"
        );
        assert!(
            text.contains("request_id=req-9") && text.contains("client_status=not reported"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn the_middleware_logs_the_status_the_handler_answered_with() {
        use axum::routing::get;
        let log = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(log.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);
        // A handler that, as the proxy's do, answers a failed request with a
        // 200 error document.
        let app = axum::Router::new()
            .route(
                "/",
                get(|| async {
                    report(RequestOutcome::new(
                        "req-10".into(),
                        None,
                        record("anthropic", Some(503)),
                        Some(&Err(provider_error(503, "overloaded"))),
                        Duration::ZERO,
                    ));
                    "{\"error\":\"overloaded\"}"
                }),
            )
            .layer(axum::middleware::from_fn(log_request_outcomes));
        let response = tower::ServiceExt::oneshot(
            app,
            axum::http::Request::builder()
                .uri("/")
                .body(axum::body::Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
        assert_eq!(response.status(), 200);
        let text = String::from_utf8_lossy(&log.0.lock().expect("log lock")).into_owned();
        assert_eq!(text.matches("request_id=req-10").count(), 2, "{text}");
        assert!(
            text.lines()
                .all(|line| !line.contains("req-10") || line.contains("client_status=200")),
            "{text}"
        );
    }
}
