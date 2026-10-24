// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the client runtime tests (`client_gate.rs`,
//! `client_sender.rs`), milestone BI5.
//!
//! # The loopback fixture server, and why it is not the real service
//!
//! The ideal counterpart is the real ingest service
//! (`platform/crates/ah-breakage-ingest`) on loopback with Postgres. This
//! crate cannot reach it: `platform` is a submodule whose crates depend on
//! `agent-harbor` crates, so an `agent-harbor` crate may not depend on a
//! `platform` one (spec § Placement). The fixture is therefore a small HTTP
//! server on a real loopback socket, reached by the client's real `reqwest`
//! transport, implementing only what spec § Endpoints and § Responses
//! document:
//!
//! - `POST /api/v1/breakage-reports` runs the **real** shared validator
//!   (`validate_report_at`, with the injected clock) over every body: an
//!   unscripted request is answered `202 accepted` or `422 <reason>` exactly as
//!   the service decides, and every body is recorded with its verdict, so a
//!   test can assert that only validator-approved bytes left the client;
//! - a test may script the next answers (any status, Problem+JSON reason and
//!   `Retry-After`), which is how `429`, `503`, `5xx`, `401` and `403` are
//!   produced on demand; the real service produces them only under load,
//!   after 180 idle days or after an operator's revocation;
//! - `POST …/installations` issues a fresh, syntactically valid token;
//!   `DELETE …/installations/self` answers `204`.
//!
//! The leg against the real service is the platform-side end-to-end test of
//! milestone BI7 (`test_bi7_client_runtime_against_real_service_pg`), which
//! may depend on this crate.
//!
//! Time is a manual [`ManualTimer`]: its `sleep` advances the clock, so a
//! 24-hour retry budget runs in milliseconds and spacing is measured on the
//! injected clock. Randomness is a seeded [`SeededRandom`].
//!
//! Every value is invented: version `0.7.3`, the registry's own ids, and
//! tokens assembled at run time from a seeded generator, never a literal.

#![allow(dead_code)]

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use ah_breakage_report::client::{RandomSource, Timer};
use ah_breakage_report::{
    BreakageEvent, ChangedField, Component, ErrorClass, Expected, FieldPath, Observed, OsFamily,
    ReportingClient, parse_window_start, validate_report_at,
};
use axum::body::Bytes;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

/// The report route.
pub const REPORTS_PATH: &str = "/api/v1/breakage-reports";
/// The registration route.
pub const INSTALLATIONS_PATH: &str = "/api/v1/breakage-reports/installations";
/// The deletion route.
pub const INSTALLATION_SELF_PATH: &str = "/api/v1/breakage-reports/installations/self";

/// A whole hour as Unix seconds.
pub fn hour(text: &str) -> i64 {
    parse_window_start(text).expect("a whole hour")
}

/// A manual clock whose `sleep` advances it.
#[derive(Debug, Default)]
pub struct ManualTimer {
    now: AtomicI64,
    sleeps: Mutex<Vec<u64>>,
}

impl ManualTimer {
    /// A timer reading `now`.
    pub fn at(now: i64) -> Arc<Self> {
        Arc::new(Self {
            now: AtomicI64::new(now),
            sleeps: Mutex::new(Vec::new()),
        })
    }

    /// Set the clock.
    pub fn set(&self, now: i64) {
        self.now.store(now, Ordering::SeqCst);
    }

    /// Every non-zero sleep so far, in order.
    pub fn sleeps(&self) -> Vec<u64> {
        self.sleeps.lock().expect("sleeps").clone()
    }
}

impl Timer for ManualTimer {
    fn now_unix(&self) -> i64 {
        self.now.load(Ordering::SeqCst)
    }

    fn sleep(
        &self,
        seconds: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>> {
        if seconds > 0 {
            self.sleeps.lock().expect("sleeps").push(seconds);
            self.now.fetch_add(seconds as i64, Ordering::SeqCst);
        }
        Box::pin(async {})
    }
}

/// A deterministic generator (SplitMix64, <https://prng.di.unimi.it/splitmix64.c>).
#[derive(Debug, Clone)]
pub struct SeededRandom(u64);

impl SeededRandom {
    /// Seeded with `seed`.
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// The next 64 bits.
    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

impl RandomSource for SeededRandom {
    fn up_to(&mut self, max: u64) -> u64 {
        if max == u64::MAX {
            return self.next_u64();
        }
        self.next_u64() % (max + 1)
    }
}

/// A syntactically valid installation token, assembled at run time from
/// `seed` so that no token-shaped literal is in the source.
pub fn fake_token(seed: u64) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    const B64: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut random = SeededRandom::new(seed);
    let id: String = (0..32).map(|_| char::from(HEX[(random.next_u64() % 16) as usize])).collect();
    let mut secret: String =
        (0..42).map(|_| char::from(B64[(random.next_u64() % 64) as usize])).collect();
    // The last of 43 characters carries two padding bits, which must be zero.
    secret.push(char::from(B64[((random.next_u64() % 16) * 4) as usize]));
    [["ahbr", "1"].concat(), id, secret].join(".")
}

/// One scripted answer of the report route.
#[derive(Debug, Clone)]
pub enum Scripted {
    /// `202` with this disposition.
    Accepted(&'static str),
    /// A Problem+JSON answer.
    Problem {
        /// The status.
        status: u16,
        /// The reason code (`type` = `about:blank#<reason>`).
        reason: &'static str,
        /// `Retry-After` seconds.
        retry_after: Option<u64>,
    },
    /// A bare status with an empty body.
    Bare(u16),
    /// What an unscripted request gets: the real validator's verdict.
    Real,
}

/// One request the fixture received.
#[derive(Debug, Clone)]
pub struct Recorded {
    /// `POST`, `DELETE`, …
    pub method: String,
    /// The path.
    pub path: String,
    /// The `Authorization` header, if any.
    pub authorization: Option<String>,
    /// The body bytes.
    pub body: Vec<u8>,
    /// The injected clock when it arrived.
    pub at: i64,
    /// For a report: whether the real validator accepted the body.
    pub valid: Option<bool>,
}

struct State {
    timer: Arc<ManualTimer>,
    script: Mutex<VecDeque<Scripted>>,
    requests: Mutex<Vec<Recorded>>,
    issued: Mutex<Vec<String>>,
    next_token_seed: AtomicI64,
}

/// The loopback fixture server; see the module header.
pub struct Fixture {
    addr: SocketAddr,
    state: Arc<State>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl Fixture {
    /// Start a fixture on `127.0.0.1` reading time from `timer`.
    pub async fn start(timer: Arc<ManualTimer>) -> Self {
        let state = Arc::new(State {
            timer,
            script: Mutex::new(VecDeque::new()),
            requests: Mutex::new(Vec::new()),
            issued: Mutex::new(Vec::new()),
            next_token_seed: AtomicI64::new(1000),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let addr = listener.local_addr().expect("local address");
        let router = axum::Router::new().fallback(handle).with_state(Arc::clone(&state));
        let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .await;
        });
        Self {
            addr,
            state,
            shutdown: Some(shutdown),
        }
    }

    /// The configured endpoint (the report route).
    pub fn endpoint(&self) -> String {
        format!("http://{}{REPORTS_PATH}", self.addr)
    }

    /// Queue answers for the next report requests.
    pub fn script(&self, answers: impl IntoIterator<Item = Scripted>) {
        self.state.script.lock().expect("script").extend(answers);
    }

    /// Every request so far.
    pub fn requests(&self) -> Vec<Recorded> {
        self.state.requests.lock().expect("requests").clone()
    }

    /// The report requests so far.
    pub fn report_requests(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|request| request.path == REPORTS_PATH)
            .collect()
    }

    /// The tokens the registration route issued, in order.
    pub fn issued_tokens(&self) -> Vec<String> {
        self.state.issued.lock().expect("issued").clone()
    }

    /// Stop serving (the port then refuses connections).
    pub fn stop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stop();
    }
}

fn problem(status: u16, reason: &str, retry_after: Option<u64>) -> Response {
    let body = serde_json::json!({
        "type": format!("about:blank#{reason}"),
        "title": "fixture",
        "status": status,
        "detail": "fixture",
        "request_id": "00000000-0000-0000-0000-000000000000",
    })
    .to_string();
    let mut response = (
        StatusCode::from_u16(status).expect("a status"),
        [("content-type", "application/problem+json")],
        body,
    )
        .into_response();
    if let Some(seconds) = retry_after {
        response.headers_mut().insert(
            "retry-after",
            seconds.to_string().parse().expect("a header value"),
        );
    }
    response
}

fn accepted(disposition: &str) -> Response {
    (
        StatusCode::ACCEPTED,
        [("content-type", "application/json")],
        serde_json::json!({ "disposition": disposition }).to_string(),
    )
        .into_response()
}

async fn handle(
    axum::extract::State(state): axum::extract::State<Arc<State>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let now = state.timer.now_unix();
    let path = uri.path().to_string();
    let authorization = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let is_report = method == Method::POST && path == REPORTS_PATH;
    let verdict = is_report.then(|| validate_report_at(&body, now));
    state.requests.lock().expect("requests").push(Recorded {
        method: method.to_string(),
        path: path.clone(),
        authorization: authorization.clone(),
        body: body.to_vec(),
        at: now,
        valid: verdict.as_ref().map(Result::is_ok),
    });

    if is_report {
        let scripted = state.script.lock().expect("script").pop_front();
        if let Some(scripted) = scripted.filter(|s| !matches!(s, Scripted::Real)) {
            return match scripted {
                Scripted::Accepted(disposition) => accepted(disposition),
                Scripted::Problem {
                    status,
                    reason,
                    retry_after,
                } => problem(status, reason, retry_after),
                Scripted::Bare(status) => {
                    StatusCode::from_u16(status).expect("a status").into_response()
                }
                Scripted::Real => unreachable!("filtered above"),
            };
        }
        if authorization.is_none() {
            return problem(401, "installation_credential_missing", None);
        }
        return match verdict {
            Some(Ok(_)) => accepted("accepted"),
            Some(Err(rejection)) => {
                let status = match rejection.reason().as_str() {
                    "malformed_json" => 400,
                    "body_too_large" => 413,
                    _ => 422,
                };
                problem(status, rejection.reason().as_str(), None)
            }
            None => problem(500, "unreachable", None),
        };
    }
    if method == Method::POST && path == INSTALLATIONS_PATH {
        if body.as_ref() != b"{\"schema_version\":1}" {
            return problem(422, "unknown_field", None);
        }
        let seed = state.next_token_seed.fetch_add(1, Ordering::SeqCst) as u64;
        let token = fake_token(seed);
        state.issued.lock().expect("issued").push(token.clone());
        return (
            StatusCode::CREATED,
            [("content-type", "application/json")],
            serde_json::json!({ "token": token }).to_string(),
        )
            .into_response();
    }
    if method == Method::DELETE && path == INSTALLATION_SELF_PATH {
        if authorization.is_none() {
            return problem(401, "installation_credential_missing", None);
        }
        return StatusCode::NO_CONTENT.into_response();
    }
    problem(404, "not_found", None)
}

/// The reporting process of every test: an invented release.
pub fn reporting_client() -> ReportingClient {
    ReportingClient::new("0.7.3", Component::Daemon, OsFamily::Linux).expect("a release version")
}

/// A distinct, valid `account-limits` event per `index` (0..36): a missing
/// member named from two word lists.
pub fn event(index: usize) -> BreakageEvent {
    const FIRST: [&str; 4] = ["used", "limit", "reset", "window"];
    const SECOND: [&str; 9] = [
        "total",
        "daily",
        "weekly",
        "monthly",
        "hourly",
        "current",
        "remaining",
        "percent",
        "seconds",
    ];
    // `push_key` takes only a `&'static str`; the 36 names are leaked once.
    static NAMES: OnceLock<Vec<&'static str>> = OnceLock::new();
    let names = NAMES.get_or_init(|| {
        FIRST
            .iter()
            .flat_map(|first| {
                SECOND
                    .iter()
                    .map(move |second| &*Box::leak(format!("{first}_{second}").into_boxed_str()))
            })
            .collect()
    });
    BreakageEvent::builder(
        "account-limits",
        "anthropic",
        "provider_api",
        "anthropic.oauth_usage",
    )
    .variant("v1")
    .error_class(ErrorClass::MissingField)
    .changed_field(
        ChangedField::expected(FieldPath::root().push_key(names[index]), Expected::Number)
            .observed(Observed::Missing),
    )
    .build()
    .expect("a registered tuple builds")
}
