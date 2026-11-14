// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// This is a user-facing CLI subcommand; diagnostics go to stdout/stderr.
#![allow(clippy::disallowed_methods)]

//! `ah agent send-email` — the agent tool for a first message to a new address
//! (`specs/Communication-Channels.md` EML-AREQ2).
//!
//! The agent writes from the organization's agent mailbox to an address it has
//! no thread with. The server raises an approval request for the message and
//! this command **waits** for the outcome: a person approves (or edits and
//! approves), rejects with a reason, or the session's capability grant covers
//! the message. On approval the server sends it, once, with the approved text,
//! and the command prints the `Message-ID` and thread the reply will carry.
//!
//! Exit status: `0` the message was sent; `2` nothing was sent (rejected,
//! expired, withdrawn, or the address is suppressed) and the reason is printed
//! for the agent to read; `1` any other failure.
//!
//! The command speaks the task-scoped SDK credentials the agent's environment
//! carries (`AH_SDK_BASE_URL`, `AH_SDK_TOKEN`), through the REST routes
//! `POST /email/outbound` and `POST /email/outbound/{id}/deliver`.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use ah_rest_api_contract::{FirstEmailState, FirstEmailStatus, SendFirstEmailRequest};
use anyhow::{Context, Result, anyhow, bail};
use clap::Args;

/// The exit status when nothing was sent and the agent must not retry blindly.
pub const EXIT_NOT_SENT: i32 = 2;

/// Arguments for `ah agent send-email`.
#[derive(Args, Clone, Debug)]
pub struct SendEmailArgs {
    /// The recipient: one plain address (`dealer@example.test`).
    #[arg(long, value_name = "ADDRESS")]
    pub to: String,

    /// The subject (not with `--template`: the template defines it).
    #[arg(long, value_name = "TEXT")]
    pub subject: Option<String>,

    /// The text you wrote (not with `--template`).
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["text_file", "template"])]
    pub text: Option<String>,

    /// Read the text from this file (not with `--template`).
    #[arg(long, value_name = "PATH", conflicts_with = "template")]
    pub text_file: Option<std::path::PathBuf>,

    /// Render the message from an approved template of the workspace policy;
    /// only text Agent Harbor renders itself can be covered by a grant limited
    /// to templates.
    #[arg(long, value_name = "NAME", conflicts_with = "subject")]
    pub template: Option<String>,

    /// A template field value, `name=value` (repeatable).
    #[arg(long = "field", value_name = "NAME=VALUE")]
    pub fields: Vec<String>,

    /// The mailbox to send from, when the organization has several.
    #[arg(long, value_name = "CHANNEL_ID")]
    pub channel_id: Option<String>,

    /// Stop waiting after this many seconds (the request stays pending; read it
    /// later with the id printed). Default: wait until it is decided.
    #[arg(long, value_name = "SECONDS")]
    pub wait_seconds: Option<u64>,

    /// Print the final status as JSON.
    #[arg(long)]
    pub json: bool,
}

/// The REST client of the first-email routes, over the SDK credentials.
pub struct FirstEmailClient {
    base_url: String,
    token: String,
    http: reqwest::Client,
}

impl FirstEmailClient {
    /// A client for the API at `base_url` (`…/api/v1`) with an SDK `token`.
    pub fn new(base_url: &str, token: &str) -> Result<Self> {
        Ok(Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(60))
                .build()
                .context("build the HTTP client")?,
        })
    }

    /// The client of this process's task, from `AH_SDK_BASE_URL` and
    /// `AH_SDK_TOKEN`.
    pub fn from_env() -> Result<Self> {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .ok_or_else(|| anyhow!("{name} is not set: run this inside an agent session"))
        };
        Self::new(&read("AH_SDK_BASE_URL")?, &read("AH_SDK_TOKEN")?)
    }

    async fn call(
        &self,
        path: &str,
        body: Option<&SendFirstEmailRequest>,
    ) -> Result<FirstEmailStatus> {
        let url = format!("{}{path}", self.base_url);
        let request = match body {
            Some(body) => self.http.post(&url).json(body),
            None if path.ends_with("/deliver") => self.http.post(&url),
            None => self.http.get(&url),
        };
        let response = request
            .header("Authorization", format!("AhSdkToken {}", self.token))
            .send()
            .await
            .with_context(|| format!("request {url}"))?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            bail!("{url} answered {status}: {}", text.trim());
        }
        serde_json::from_str(&text).with_context(|| format!("{url} answered unreadable JSON"))
    }

    /// Start the first message.
    pub async fn start(&self, request: &SendFirstEmailRequest) -> Result<FirstEmailStatus> {
        self.call("/email/outbound", Some(request)).await
    }

    /// Ask the server to send the message if it is approved, and report where it
    /// is (idempotent).
    pub async fn deliver(&self, request_id: &str) -> Result<FirstEmailStatus> {
        self.call(&format!("/email/outbound/{request_id}/deliver"), None).await
    }

    /// Deliver until the message reaches a final state, polling every `poll`.
    /// When `timeout` passes first, the last (non-final) status is returned and
    /// the request stays pending: read it later by its id.
    pub async fn wait_final(
        &self,
        mut status: FirstEmailStatus,
        poll: Duration,
        timeout: Option<Duration>,
    ) -> Result<FirstEmailStatus> {
        let deadline = timeout.map(|limit| std::time::Instant::now() + limit);
        loop {
            if status.state.is_final() {
                return Ok(status);
            }
            if deadline.is_some_and(|at| std::time::Instant::now() >= at) {
                return Ok(status);
            }
            tokio::time::sleep(poll).await;
            status = self.deliver(&status.request_id).await?;
        }
    }
}

/// Parse `name=value` template fields.
pub fn parse_fields(raw: &[String]) -> Result<BTreeMap<String, String>> {
    let mut fields = BTreeMap::new();
    for entry in raw {
        let (name, value) = entry
            .split_once('=')
            .filter(|(name, _)| !name.is_empty())
            .ok_or_else(|| anyhow!("--field wants NAME=VALUE, got '{entry}'"))?;
        if fields.insert(name.to_string(), value.to_string()).is_some() {
            bail!("--field {name} is given twice");
        }
    }
    Ok(fields)
}

impl SendEmailArgs {
    /// The request these arguments make.
    pub fn request(&self) -> Result<SendFirstEmailRequest> {
        let text = match (&self.text, &self.text_file) {
            (Some(text), _) => Some(text.clone()),
            (None, Some(path)) => Some(
                std::fs::read_to_string(path)
                    .with_context(|| format!("read the text from {}", path.display()))?,
            ),
            (None, None) => None,
        };
        if self.template.is_none() && !self.fields.is_empty() {
            bail!("--field only fills a --template");
        }
        if self.template.is_none() && (text.is_none() || self.subject.is_none()) {
            bail!("give --subject and --text (or --text-file), or --template with --field values");
        }
        Ok(SendFirstEmailRequest {
            channel_id: self.channel_id.clone(),
            to: self.to.clone(),
            subject: self.subject.clone(),
            text,
            template: self.template.clone(),
            template_fields: self
                .template
                .as_ref()
                .map(|_| parse_fields(&self.fields))
                .transpose()?,
            ..SendFirstEmailRequest::default()
        })
    }
}

/// Print `status` for the agent (or as JSON).
fn report(status: &FirstEmailStatus, json: bool) -> Result<()> {
    let mut out = std::io::stdout().lock();
    if json {
        writeln!(out, "{}", serde_json::to_string(status)?)?;
        return Ok(());
    }
    match (&status.state, &status.sent) {
        (FirstEmailState::Sent, Some(sent)) => writeln!(
            out,
            "sent to {} from {}; Message-ID <{}>, thread {} (a reply reaches this session)",
            status.to, status.from, sent.message_id, sent.thread_id
        )?,
        (state, _) => writeln!(
            out,
            "not sent ({state:?}) to {}: {}",
            status.to,
            status
                .reason
                .as_deref()
                .unwrap_or("still waiting; request id is the resource id")
        )?,
    }
    writeln!(out, "request: {}", status.request_id)?;
    Ok(())
}

/// Run the command: start, wait, report. Returns the process exit status.
pub async fn execute(args: SendEmailArgs) -> Result<i32> {
    let client = FirstEmailClient::from_env()?;
    let started = client.start(&args.request()?).await?;
    let poll = Duration::from_millis(
        std::env::var("AH_FIRST_EMAIL_POLL_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2000),
    );
    // `start` already sends a message a grant with no cancel window covers.
    let finished = client
        .wait_final(started, poll, args.wait_seconds.map(Duration::from_secs))
        .await?;
    report(&finished, args.json)?;
    Ok(match finished.state {
        FirstEmailState::Sent => 0,
        state if state.is_final() => EXIT_NOT_SENT,
        // Still waiting when the wait ran out.
        _ => 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> SendEmailArgs {
        SendEmailArgs {
            to: "dealer@example.test".into(),
            subject: Some("Quote".into()),
            text: Some("Please quote.".into()),
            text_file: None,
            template: None,
            fields: Vec::new(),
            channel_id: None,
            wait_seconds: None,
            json: false,
        }
    }

    #[test]
    fn free_text_needs_a_subject_and_text() {
        let request = args().request().expect("request");
        assert_eq!(request.to, "dealer@example.test");
        assert_eq!(request.subject.as_deref(), Some("Quote"));
        assert!(request.template.is_none() && request.template_fields.is_none());
        let mut no_subject = args();
        no_subject.subject = None;
        assert!(no_subject.request().is_err());
        let mut no_text = args();
        no_text.text = None;
        assert!(no_text.request().is_err());
    }

    #[test]
    fn a_template_message_carries_fields_and_no_text() {
        let mut templated = args();
        templated.subject = None;
        templated.text = None;
        templated.template = Some("intro-quote".into());
        templated.fields = vec!["seller=Seller A".into(), "item=two servers".into()];
        let request = templated.request().expect("request");
        assert_eq!(request.template.as_deref(), Some("intro-quote"));
        let fields = request.template_fields.expect("fields");
        assert_eq!(fields["seller"], "Seller A");
        assert_eq!(fields["item"], "two servers");
        assert!(request.text.is_none() && request.subject.is_none());
    }

    /// The arguments as clap reads them (a wrapper stands in for the
    /// `ah agent` subcommand that carries them).
    #[derive(clap::Parser, Debug)]
    struct Wrapper {
        #[command(flatten)]
        args: SendEmailArgs,
    }

    #[test]
    fn the_command_line_accepts_free_text_or_a_template_but_not_both() {
        use clap::Parser;
        let free = Wrapper::try_parse_from([
            "send-email",
            "--to",
            "dealer@example.test",
            "--subject",
            "Quote",
            "--text",
            "Hi",
        ])
        .expect("free text");
        assert!(free.args.request().is_ok());
        let templated = Wrapper::try_parse_from([
            "send-email",
            "--to",
            "dealer@example.test",
            "--template",
            "intro-quote",
            "--field",
            "seller=A",
            "--field",
            "item=B",
            "--wait-seconds",
            "30",
        ])
        .expect("template");
        assert_eq!(templated.args.wait_seconds, Some(30));
        assert!(templated.args.request().is_ok());
        // Text or a subject next to a template, and no recipient, are refused
        // by the parser.
        for bad in [
            vec![
                "send-email",
                "--to",
                "a@b.test",
                "--template",
                "t",
                "--text",
                "x",
            ],
            vec![
                "send-email",
                "--to",
                "a@b.test",
                "--template",
                "t",
                "--subject",
                "x",
            ],
            vec!["send-email", "--subject", "s", "--text", "x"],
        ] {
            assert!(Wrapper::try_parse_from(bad.clone()).is_err(), "{bad:?}");
        }
        // Fields without a template parse, and the request refuses them.
        let stray = Wrapper::try_parse_from([
            "send-email",
            "--to",
            "a@b.test",
            "--subject",
            "s",
            "--text",
            "x",
            "--field",
            "a=1",
        ])
        .expect("parses");
        assert!(stray.args.request().is_err());
    }

    #[test]
    fn fields_are_name_equals_value_without_repeats() {
        assert!(parse_fields(&["a=1".into(), "b=x=y".into()]).is_ok());
        assert_eq!(parse_fields(&["b=x=y".into()]).unwrap()["b"], "x=y");
        assert!(parse_fields(&["novalue".into()]).is_err());
        assert!(parse_fields(&["=v".into()]).is_err());
        assert!(parse_fields(&["a=1".into(), "a=2".into()]).is_err());
    }

    /// A first-message status as the server serves it.
    fn status_json(state: &str, sent: bool) -> serde_json::Value {
        let mut value = serde_json::json!({
            "requestId": "7",
            "state": state,
            "from": "procurement@acme.test",
            "to": "dealer@example.test",
            "subject": "Quote",
            "approval": {
                "id": "7",
                "status": "pending",
                "category": "publication.approve",
                "step": {
                    "kind": "message",
                    "summary": "Email to dealer@example.test: Quote",
                    "text": "Hi"
                },
                "createdAt": "2026-11-13T10:00:00.000Z",
                "links": {
                    "self": "/api/v1/approval-requests/7",
                    "decision": "/api/v1/approval-requests/7/decision",
                    "withdraw": "/api/v1/approval-requests/7/withdraw"
                }
            }
        });
        if sent {
            value["sent"] =
                serde_json::json!({"messageId": "m-1@acme.test", "threadId": "m-1@acme.test"});
        }
        value
    }

    #[tokio::test]
    async fn waiting_delivers_until_the_message_is_sent_with_the_sdk_token() {
        use wiremock::matchers::{header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/email/outbound/7/deliver"))
            .and(header("Authorization", "AhSdkToken secret-token"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(status_json("awaiting_approval", false)),
            )
            .up_to_n_times(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/email/outbound/7/deliver"))
            .and(header("Authorization", "AhSdkToken secret-token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(status_json("sent", true)))
            .mount(&server)
            .await;
        let client = FirstEmailClient::new(&server.uri(), "secret-token").expect("client");
        let started: FirstEmailStatus =
            serde_json::from_value(status_json("awaiting_approval", false)).expect("status");
        let done = client
            .wait_final(
                started,
                Duration::from_millis(5),
                Some(Duration::from_secs(10)),
            )
            .await
            .expect("wait");
        assert_eq!(done.state, FirstEmailState::Sent);
        assert_eq!(done.sent.expect("ids").message_id, "m-1@acme.test");
        // Two waiting answers, then the sent one.
        assert_eq!(server.received_requests().await.expect("requests").len(), 3);
    }

    #[tokio::test]
    async fn waiting_stops_at_the_timeout_and_a_refusal_is_final() {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/email/outbound/7/deliver"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(status_json("awaiting_approval", false)),
            )
            .mount(&server)
            .await;
        let client = FirstEmailClient::new(&server.uri(), "t").expect("client");
        let waiting: FirstEmailStatus =
            serde_json::from_value(status_json("awaiting_approval", false)).unwrap();
        let out = client
            .wait_final(
                waiting,
                Duration::from_millis(5),
                Some(Duration::from_millis(50)),
            )
            .await
            .expect("wait");
        assert_eq!(
            out.state,
            FirstEmailState::AwaitingApproval,
            "the timeout returns the last status"
        );
        // A rejected (or refused) message is final at once: no further call.
        let rejected: FirstEmailStatus =
            serde_json::from_value(status_json("rejected", false)).unwrap();
        let before = server.received_requests().await.expect("requests").len();
        let out = client.wait_final(rejected, Duration::from_millis(5), None).await.expect("wait");
        assert_eq!(out.state, FirstEmailState::Rejected);
        assert_eq!(
            server.received_requests().await.expect("requests").len(),
            before
        );
        // An answer that is not a success is an error carrying the server's words.
        let failing = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(409).set_body_string("dealer@example.test is suppressed"),
            )
            .mount(&failing)
            .await;
        let client = FirstEmailClient::new(&failing.uri(), "t").expect("client");
        let error = client.start(&SendFirstEmailRequest::default()).await.expect_err("refused");
        assert!(error.to_string().contains("suppressed"), "{error}");
    }
}
