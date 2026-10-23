// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Credential-Automation M23 CM5 Tier 2 part T2B: the setup agent's
//! `LlmSetupPolicy` (`crates/ah-cli/src/credentials/setup_agent_llm.rs`)
//! wired to a chat-completions endpoint, against the harness
//! (`specs/Email-Login-Link-Forwarding.md` § 5, "Architecture", "Redaction",
//! "Part T2B implementation notes").
//!
//! The real `LlmSetupPolicy` speaks HTTP to a loopback server that answers
//! with a recorded chat-completions transcript
//! (`tests/fixtures/setup_agent_llm/*.jsonl`, one response body per line)
//! and keeps every request body it received. The policy drives the real
//! `SetupAgentHarness` through `drive_agent_setup` against the custom
//! web-mail mock in the hermetic `FormBrowser`, with the probes through an
//! in-process `ah-rest-server` (SQLite), exactly as the part T2A tests do.
//!
//! # Fakes, and why each is justified
//!
//! * **The setup agent's model** is the recorded transcript. The setup
//!   agent's model is the only non-deterministic component. These tests
//!   verify guarantees the harness enforces for any model output: the tool
//!   schema and its rejection of other calls, redaction of what leaves the
//!   machine, sensitive-field and destructive-action refusals, operator
//!   approvals, budgets, and a gate that reads the page and tests delivery
//!   itself. Because the guarantees must hold whatever the model does, a
//!   scripted or recorded model, including adversarial scripts, tests them
//!   completely, and deterministically. A live model would make the tests
//!   non-deterministic and costly, would need a provider credential in CI,
//!   and would send mock page content to a third party on every run. How
//!   well a particular model drives an unknown web-mail is measured by the
//!   operator-run evaluation of part T2B step 4, not by these tests. The
//!   transcript names each element as `@ref(<role>|<name>)`, and the server
//!   substitutes the reference that the latest outline in the request
//!   assigned to it (as the model reads it there), so the recording does not
//!   depend on how the hermetic backend numbers its outline.
//! * **An autofilled password manager** is a wrapper around `FormBrowser`
//!   that reports a value in every sensitive field of an outline, as a page
//!   whose sign-in field a password manager filled would: a sensitive value
//!   the harness must withhold.
//! * **The web-mail, the operator and the internet between them** are those
//!   of `tier2_agent_support` (the custom mock, `AgentOperator`, the relay),
//!   whose header gives the reasons.
//!
//! Every fixture value is invented.

#[path = "../../ah-rest-server/tests/inbound_email_support/mod.rs"]
mod inbound_email_support;
#[path = "../../ah-rest-server/tests/login_mailboxes_support/mod.rs"]
mod login_mailboxes_support;
#[path = "../../ah-rest-server/tests/tier2_agent_support/mod.rs"]
mod tier2_agent_support;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ah_cli::credentials::setup_agent_llm::{
    LLM_PROVIDER_MODEL_ENV, LLM_PROVIDER_URL_ENV, LlmSetupPolicy, OPENING_MESSAGE,
    resolve_setup_llm_endpoint,
};
use ah_cred_test_server::webmail::custom::{CUSTOM_SESSION_COOKIE, CustomStepUp, CustomVariant};
use ah_credentials::forwarding_setup::agent::SetupAgentPolicy;
use ah_credentials::forwarding_setup::agent::harness::system_message;
use ah_credentials::forwarding_setup::agent::tools::tool_schema;
use ah_credentials::forwarding_setup::browser::FormBrowser;
use ah_credentials::forwarding_setup::outline::is_sensitive;
use ah_credentials::forwarding_setup::{
    BrowserError, ElementInfo, ElementRef, FoundText, Locator, Outline, PageSnapshot, RefAction,
    SetupBrowser, VisibilityEvidence, WindowMode,
};
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use inbound_email_support::TestLog;
use login_mailboxes_support::*;
use serde_json::{Value, json};
use tier2_agent_support::*;

const KEY: &str = "setup-llm-key-41c7e2";
/// The value the "password manager" put into every sensitive field.
const AUTOFILLED: &str = "autofilled-Pa55word-7713";
/// The web-mail's labels: page content, which may reach the model only in
/// a tool result's `untrusted_page_content`.
const PAGE_LABELS: &[&str] = &[
    "Delivery & routing",
    "Security check",
    "Authentication code",
    "New delivery address",
    "Forward all incoming mail",
];

// ---------------------------------------------------------------------------
// The recorded model (header: Fakes)
// ---------------------------------------------------------------------------

/// One recorded answer.
enum Recorded {
    /// A chat-completions response body, after `delay`.
    Answer { body: Value, delay: Duration },
    /// An HTTP error status.
    Status(u16),
}

#[derive(Default)]
struct RecordedModel {
    script: Mutex<VecDeque<Recorded>>,
    requests: Mutex<Vec<Value>>,
}

impl RecordedModel {
    fn load(name: &str) -> Arc<Self> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/setup_agent_llm")
            .join(format!("{name}.jsonl"));
        let text = std::fs::read_to_string(&path).expect("read the recorded transcript");
        let script = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|line| {
                let row: Value = serde_json::from_str(line).expect("a transcript row");
                if let Some(status) = row["status"].as_u64() {
                    Recorded::Status(status as u16)
                } else {
                    Recorded::Answer {
                        body: row["answer"].clone(),
                        delay: Duration::from_millis(row["delay_ms"].as_u64().unwrap_or(0)),
                    }
                }
            })
            .collect();
        Arc::new(Self {
            script: Mutex::new(script),
            requests: Mutex::default(),
        })
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    fn remaining(&self) -> usize {
        self.script.lock().unwrap().len()
    }
}

/// The reference the latest outline in `request` assigned to the element of
/// `role` whose name contains `name`.
fn reference_in(request: &Value, role: &str, name: &str) -> Option<String> {
    let needle = name.to_lowercase();
    request["messages"].as_array()?.iter().rev().find_map(|message| {
        if message["role"] != "tool" {
            return None;
        }
        let content: Value = serde_json::from_str(message["content"].as_str()?).ok()?;
        let elements = content["untrusted_page_content"]["elements"].as_array()?;
        elements
            .iter()
            .find(|e| {
                e["role"] == role
                    && e["name"].as_str().is_some_and(|n| n.to_lowercase().contains(&needle))
            })
            .and_then(|e| e["reference"].as_str().map(str::to_string))
    })
}

/// Substitute `@ref(<role>|<name>)` in the arguments of `body`'s tool call
/// (arguments that do not decode are a recorded malformed call: as they are).
fn resolve_references(mut body: Value, request: &Value) -> Value {
    fn walk(value: &mut Value, request: &Value) {
        match value {
            Value::String(text) => {
                if let Some(inner) = text.strip_prefix("@ref(").and_then(|t| t.strip_suffix(')')) {
                    if let Some((role, name)) = inner.split_once('|') {
                        if let Some(reference) = reference_in(request, role, name) {
                            *text = reference;
                        }
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|v| walk(v, request)),
            Value::Object(map) => map.values_mut().for_each(|v| walk(v, request)),
            _ => {}
        }
    }
    if let Some(calls) = body["choices"][0]["message"]["tool_calls"].as_array_mut() {
        for call in calls {
            let raw = call["function"]["arguments"].as_str().unwrap_or_default().to_string();
            if let Ok(mut arguments) = serde_json::from_str::<Value>(&raw) {
                walk(&mut arguments, request);
                call["function"]["arguments"] = json!(arguments.to_string());
            }
        }
    }
    body
}

async fn chat_completions(
    State(model): State<Arc<RecordedModel>>,
    Json(request): Json<Value>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    model.requests.lock().unwrap().push(request.clone());
    let next = model.script.lock().unwrap().pop_front();
    match next {
        Some(Recorded::Answer { body, delay }) => {
            tokio::time::sleep(delay).await;
            Json(resolve_references(body, &request)).into_response()
        }
        Some(Recorded::Status(status)) => (
            axum::http::StatusCode::from_u16(status).expect("a status"),
            "upstream failure (recorded)",
        )
            .into_response(),
        None => (axum::http::StatusCode::GONE, "the transcript is over").into_response(),
    }
}

/// Serve `model` on loopback; the endpoint base URL (`…/v1`).
async fn serve(model: Arc<RecordedModel>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let app = Router::new()
        .route("/v1/chat/completions", post(chat_completions))
        .with_state(model);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}/v1")
}

/// The policy for `base`, as `setup` resolves it from the environment.
fn policy_for(base: &str, request_timeout: Duration) -> Arc<dyn SetupAgentPolicy> {
    let base = base.to_string();
    let env = move |name: &str| match name {
        LLM_PROVIDER_URL_ENV => Some(base.clone()),
        LLM_PROVIDER_MODEL_ENV => Some("recorded-model".to_string()),
        _ => None,
    };
    let endpoint = resolve_setup_llm_endpoint(&env, &[], None).expect("the endpoint");
    Arc::new(LlmSetupPolicy::new(endpoint, request_timeout).expect("the policy"))
}

// ---------------------------------------------------------------------------
// The autofilled password manager (header: Fakes)
// ---------------------------------------------------------------------------

struct Autofilled(FormBrowser);

#[async_trait::async_trait]
impl SetupBrowser for Autofilled {
    fn window_mode(&self) -> WindowMode {
        self.0.window_mode()
    }
    async fn goto(&self, url: &str) -> Result<PageSnapshot, BrowserError> {
        self.0.goto(url).await
    }
    async fn fill(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
        self.0.fill(locator, value).await
    }
    async fn check(&self, locator: &Locator) -> Result<(), BrowserError> {
        self.0.check(locator).await
    }
    async fn select(&self, locator: &Locator, value: &str) -> Result<(), BrowserError> {
        self.0.select(locator, value).await
    }
    async fn click(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError> {
        self.0.click(locator).await
    }
    async fn press_enter(&self, locator: &Locator) -> Result<PageSnapshot, BrowserError> {
        self.0.press_enter(locator).await
    }
    async fn snapshot(&self) -> Result<PageSnapshot, BrowserError> {
        self.0.snapshot().await
    }
    async fn wait_for(&self, locator: &Locator, timeout: Duration) -> Result<bool, BrowserError> {
        self.0.wait_for(locator, timeout).await
    }
    async fn query(&self, locator: &Locator) -> Result<Vec<ElementInfo>, BrowserError> {
        self.0.query(locator).await
    }
    async fn bring_to_front(&self) -> Result<(), BrowserError> {
        self.0.bring_to_front().await
    }
    async fn verify_visible(&self) -> Result<VisibilityEvidence, BrowserError> {
        self.0.verify_visible().await
    }
    async fn outline(&self) -> Result<Outline, BrowserError> {
        let mut outline = self.0.outline().await?;
        for element in &mut outline.elements {
            if is_sensitive(element, false) && element.value.as_deref().unwrap_or("").is_empty() {
                element.value = Some(AUTOFILLED.to_string());
            }
        }
        Ok(outline)
    }
    async fn read_text(&self, reference: &ElementRef) -> Result<(String, bool), BrowserError> {
        self.0.read_text(reference).await
    }
    async fn act_on(
        &self,
        reference: &ElementRef,
        action: &RefAction,
    ) -> Result<PageSnapshot, BrowserError> {
        self.0.act_on(reference, action).await
    }
    async fn find_text(&self, needle: &str) -> Result<Vec<FoundText>, BrowserError> {
        self.0.find_text(needle).await
    }
}

fn autofilled_form_browser() -> BrowserChoice {
    Box::new(|_mock, _planned| {
        Box::pin(async {
            Box::new(Autofilled(FormBrowser::new().expect("browser"))) as Box<dyn SetupBrowser>
        })
    })
}

// ---------------------------------------------------------------------------
// The log (header: the model's messages are not written to it)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct CapturedLog(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for CapturedLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Everything this test process logs at DEBUG and above.
fn captured_log() -> &'static CapturedLog {
    static LOG: OnceLock<CapturedLog> = OnceLock::new();
    LOG.get_or_init(|| {
        let log = CapturedLog::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("one subscriber");
        log
    })
}

impl CapturedLog {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

// ---------------------------------------------------------------------------
// Assertions on what left the machine
// ---------------------------------------------------------------------------

/// Every request: the fixed system and opening messages, exactly the tool
/// schema, page content only inside `untrusted_page_content` tool results,
/// and none of `secrets`.
fn assert_requests_are_clean(requests: &[Value], secrets: &[String]) {
    assert!(!requests.is_empty());
    let system = system_message(&[CLAUDE_SENDER.to_string()]);
    for (turn, request) in requests.iter().enumerate() {
        let text = request.to_string();
        let lower = text.to_lowercase();
        for secret in secrets {
            assert!(
                !lower.contains(&secret.to_lowercase()),
                "request {turn} named a secret ({} chars)",
                secret.len()
            );
        }
        assert!(!lower.contains("cookie"), "request {turn} carries a cookie");
        assert_eq!(request["tools"], tool_schema(), "request {turn}: the tools");
        assert_eq!(request["model"], "recorded-model");
        let messages = request["messages"].as_array().expect("messages");
        assert_eq!(messages[0], json!({ "role": "system", "content": system }));
        assert_eq!(
            messages[1],
            json!({ "role": "user", "content": OPENING_MESSAGE })
        );
        for message in messages {
            let page_free = if message["role"] == "tool" {
                let mut content: Value =
                    serde_json::from_str(message["content"].as_str().expect("a string"))
                        .expect("a tool result is JSON");
                if let Some(object) = content.as_object_mut() {
                    object.remove("untrusted_page_content");
                }
                content.to_string()
            } else {
                message.to_string()
            };
            for label in PAGE_LABELS {
                assert!(
                    !page_free.contains(label),
                    "request {turn}: page text outside untrusted_page_content: {label}"
                );
            }
        }
    }
}

fn violation_kinds(document: &Value) -> Vec<String> {
    document["agent"]["policyViolations"]
        .as_array()
        .expect("violations")
        .iter()
        .map(|v| v["kind"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// CM5 Tier 2 (T2B) verification: `LlmSetupPolicy` against a recorded
/// chat-completions model on loopback (the recorded model is justified in
/// the header).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_llm_setup_policy_wiring_against_recorded_model() {
    let log_capture = captured_log();
    let mut log = TestLog::new("setup-agent-llm-recorded-m23");
    let shared = SharedDatabase::sqlite();
    let server = Arc::new(
        Box::pin(Replica::start(&ServerSetup::single_user(
            &shared.database_path,
            &[(KEY, "setup-llm-user")],
        )))
        .await,
    );
    let owner = server.api_key(KEY);

    // No endpoint: `no-llm-endpoint`, before anything is created.
    let none = resolve_setup_llm_endpoint(&|_| None, &[], None).unwrap_err();
    assert_eq!(none.code(), "no-llm-endpoint");
    assert_eq!(owner.get("never-created").await.status, 404);

    // 1. The full setup, with the violations a model makes on the way.
    let model = RecordedModel::load("full_setup");
    let base = serve(Arc::clone(&model)).await;
    let account = "custom-llm-full";
    let run = run_agent_with_policy(
        &server,
        KEY,
        account,
        autofilled_form_browser(),
        (CustomVariant::default(), CustomStepUp::OnSettingsArea),
        policy_for(&base, Duration::from_secs(30)),
        |_| {},
        |_| {},
    )
    .await;
    log.record(format!("full setup: {}", run.outcome.value));
    if let Some(error) = &run.outcome.error {
        panic!("the run failed: {error:#}\n{}", run.outcome.value);
    }
    assert_eq!(model.remaining(), 0, "the whole transcript was played");
    let document = &run.outcome.value;
    assert_eq!(document["gate"]["channelState"], "active");
    assert_eq!(owner.get(account).await.body["channelState"], "active");
    // The text-only turn, the call outside the schema and the malformed
    // arguments were rejected and counted; the fill into the security check
    // was refused as a sensitive field.
    let kinds = violation_kinds(document);
    assert_eq!(
        kinds,
        [
            "no-tool-call",
            "out-of-schema",
            "out-of-schema",
            "sensitive-field"
        ],
        "{kinds:?}"
    );
    assert_eq!(
        document["agent"]["budget"]["calls"], 27,
        "{}",
        document["agent"]["budget"]
    );
    let actions = document["agent"]["actions"].as_array().unwrap();
    // The Claude-OAuth rename `Outline_tool` was the outline tool.
    assert_eq!(actions[1]["tool"], "outline", "{}", actions[1]);
    assert_eq!(actions[1]["outcome"], "ok", "{}", actions[1]);
    let requests = model.requests();
    assert_eq!(requests.len(), 27);
    let address = run.mock.addresses()[0].email.clone();
    let local = address.split('@').next().unwrap().to_string();
    let mut secrets = vec![
        address.clone(),
        local.clone(),
        address_token_prefix(&address),
        AUTOFILLED.to_string(),
        // The mock's session cookie (this backend keeps none; the headed
        // end-to-end test runs the same check against a real Chromium's).
        CUSTOM_SESSION_COOKIE.1.to_string(),
    ];
    secrets.extend(address_token_pieces(&address));
    secrets.extend(run.mock.issued_codes());
    assert_requests_are_clean(&requests, &secrets);
    // The rejected turns reached the model as the harness's answers.
    let last = requests.last().unwrap()["messages"].as_array().unwrap().clone();
    assert!(last.iter().any(|m| m["role"] == "user"
        && m["content"].as_str().is_some_and(|c| c.contains("exactly one tool"))));
    assert!(last.iter().any(|m| m["role"] == "tool"
        && m["content"].as_str().is_some_and(|c| c.contains("no tool named"))));
    // The sensitive field was shown flagged, its value withheld.
    let sensitive_shown = requests.iter().any(|r| r.to_string().contains("\\\"sensitive\\\":true"));
    assert!(sensitive_shown, "the sensitive field was listed");

    // 2. A provider error after commits ends the run with the applied
    // changes; the mailbox stays pending.
    let model = RecordedModel::load("provider_error");
    let base = serve(Arc::clone(&model)).await;
    let account = "custom-llm-provider-error";
    let run = run_agent_with_policy(
        &server,
        KEY,
        account,
        Box::new(|_mock, _planned| {
            Box::pin(async {
                Box::new(FormBrowser::new().expect("browser")) as Box<dyn SetupBrowser>
            })
        }),
        (CustomVariant::default(), CustomStepUp::Never),
        policy_for(&base, Duration::from_secs(30)),
        |_| {},
        |_| {},
    )
    .await;
    log.record(format!("provider error: {}", run.outcome.value));
    let document = &run.outcome.value;
    assert!(run.outcome.error.is_some());
    assert_eq!(document["error"], "agent-policy-failed", "{document}");
    let committed = document["agent"]["committed"].as_array().expect("committed");
    assert_eq!(committed.len(), 2, "Add address and Confirm: {committed:?}");
    assert!(committed.iter().all(|c| c["undo"].as_str().is_some_and(|u| !u.is_empty())));
    assert_eq!(
        owner.get(account).await.body["channelState"],
        "pending-verification"
    );
    assert_eq!(model.remaining(), 0);
    let summary = format!("{:#}", run.outcome.error.as_ref().unwrap());
    assert!(summary.contains("HTTP 500"), "{summary}");
    assert!(
        !summary.contains("recorded"),
        "the error does not quote the provider: {summary}"
    );

    // 3. A turn that outlasts the per-turn timeout ends the run the same way.
    let model = RecordedModel::load("turn_timeout");
    let base = serve(Arc::clone(&model)).await;
    let account = "custom-llm-turn-timeout";
    let run = run_agent_with_policy(
        &server,
        KEY,
        account,
        Box::new(|_mock, _planned| {
            Box::pin(async {
                Box::new(FormBrowser::new().expect("browser")) as Box<dyn SetupBrowser>
            })
        }),
        (CustomVariant::default(), CustomStepUp::Never),
        policy_for(&base, Duration::from_secs(30)),
        |_| {},
        |planned| planned.config.budget.turn_timeout = Duration::from_secs(1),
    )
    .await;
    log.record(format!("turn timeout: {}", run.outcome.value));
    let document = &run.outcome.value;
    assert_eq!(document["error"], "agent-policy-failed", "{document}");
    assert_eq!(
        document["agent"]["committed"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        owner.get(account).await.body["channelState"],
        "pending-verification"
    );
    let summary = format!("{:#}", run.outcome.error.as_ref().unwrap());
    assert!(summary.contains("timed out"), "{summary}");

    // The log has the policy's metadata lines and none of the model's
    // messages or the page content.
    let logged = log_capture.text();
    assert!(
        logged.contains("setup-agent model request"),
        "the policy logs its requests"
    );
    assert!(logged.contains("request_bytes"));
    for marker in ["MODEL-TEXT-MARKER", "untrusted_page_content", AUTOFILLED] {
        assert!(!logged.contains(marker), "the log holds {marker}");
    }
    let logged = logged.to_lowercase();
    for secret in &secrets {
        assert!(
            !logged.contains(&secret.to_lowercase()),
            "the log holds a secret ({} chars)",
            secret.len()
        );
    }
}
