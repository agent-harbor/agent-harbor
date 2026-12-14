// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Handing a live `ah browser` page to a person, and measuring the handoff
//! (BRW-AREQ2 in `specs/Browser-Automation/Browser-Command.md`; the API is
//! `ah.requestHumanAttention` of `specs/Browser-Automation/README.md` §
//! "`requestHumanAttention` (host bridge)").
//!
//! The Electron automation host runs the agent's script. When the script calls
//! `ah.requestHumanAttention(opts)`, the host starts a CDP-screencast remote
//! view of the live page and sends this process a JSON-RPC **request**
//! (`requestHumanAttention`) over the same stdio link it answers ours on. The
//! [`HandoffBroker`] here turns that request into a notification published
//! through Notification Routing (`specs/Notification-Routing.md`), carrying
//! the remote view's URL in `payload.extras.visual_handoff_url`, pauses the
//! browser instance's idle reaper, and waits for the person's answer. It
//! publishes into the local daemon's notification store and waits there. An
//! agent session never runs this broker: inside one (`AH_SESSION_TOKEN`),
//! where a sandbox hides that store, `ah browser` sends its script to the
//! daemon, whose browser host (an unsandboxed `ah browser`,
//! [`crate::browser_session`]) brokers the handoff here, with the real
//! remote view and the session named in the request. The person answers
//! either from the inbox (`POST /api/v1/notifications/{id}/respond`) or with
//! the remote view's Done / Decline buttons, which the host forwards as
//! `handoffEvent` notifications and this broker records as the response. The
//! answer goes back to the host as the JSON-RPC response, the script's promise
//! settles, and the script carries on with the same page.
//!
//! Each handoff's measurements (BRW-AREQ2: challenge to takeover, the person's
//! minutes, whether the flow then completed) are kept in the notification
//! itself, `payload.extras.handoff`, so they are visible in the request and
//! durable with it; `ah browser handoffs list|export` reads them back.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_automation_sessions::{EntityKind, ProcessRef, Registry, read_process_info};
use ah_notification_routing::{
    AttentionKind, BasicNotificationRouter, ContentFormat, NotificationRecipient,
    NotificationStore, RequestHumanAttentionOpts, ResponsePayload, RouterError, SessionTtlGuard,
    SinkRegistry, Urgency, WebUiInboxSink,
};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The host-to-CLI request a script's `ah.requestHumanAttention` sends.
pub(crate) const HOST_REQUEST_HUMAN_ATTENTION: &str = "requestHumanAttention";
/// The host's notification of what the person did in the remote view.
pub(crate) const HANDOFF_EVENT: &str = "handoffEvent";
/// The host's notification of `ah.reportHandoffOutcome(...)`.
pub(crate) const HANDOFF_OUTCOME: &str = "handoffOutcome";
/// What `sessionEvalScript` tells the host this process can answer, so a
/// script under an older `ah` fails at once instead of waiting forever.
pub(crate) const HOST_REQUESTS_CAPABILITY: &[&str] = &[
    HOST_REQUEST_HUMAN_ATTENTION,
    crate::browser_captcha::HOST_REQUEST_SOLVE_CAPTCHA,
];

/// `payload.extras` key holding a handoff's measurements.
pub(crate) const HANDOFF_EXTRAS_KEY: &str =
    ah_notification_routing::session_handoff::HANDOFF_EXTRAS_KEY;
/// Ceiling on `expires_in_secs`: a handoff is bounded by the script's own
/// run timeout anyway; this only refuses nonsense.
const MAX_EXPIRES_IN_SECS: u64 = 7 * 24 * 60 * 60;
const MAX_TITLE_CHARS: usize = 500;
const MAX_BODY_CHARS: usize = 20_000;
/// How often the broker re-reads the notification while the person works.
const STORE_POLL_INTERVAL: Duration = Duration::from_millis(250);
/// JSON-RPC error code of a handoff that ended without the person finishing
/// it (the `data.code` says how).
pub(crate) const HANDOFF_RPC_ERROR: i64 = -32010;
/// Version of the `payload.extras.handoff` object.
const HANDOFF_RECORD_SCHEMA: u32 = 1;

/// How a handoff ended for the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HandoffOutcome {
    /// Still waiting for the person.
    Pending,
    /// The person said they are done.
    Done,
    /// The person declined to do it.
    Declined,
    /// `expires_in_secs` elapsed first.
    Timeout,
    /// The request was withdrawn: the run ended (timeout, error, killed)
    /// while the person had not finished, or someone retracted it.
    Cancelled,
    /// The request could not be raised or tracked (store unavailable).
    Failed,
}

impl HandoffOutcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Declined => "declined",
            Self::Timeout => "timeout",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    /// The error code the script's promise rejects with, `None` for done.
    fn rejection_code(self) -> Option<&'static str> {
        match self {
            Self::Done | Self::Pending => None,
            Self::Declined => Some("HANDOFF_DECLINED"),
            Self::Timeout => Some("HANDOFF_TIMEOUT"),
            Self::Cancelled => Some("HANDOFF_CANCELLED"),
            Self::Failed => Some("HANDOFF_UNAVAILABLE"),
        }
    }
}

/// One handoff's measurements: the object kept in the notification's
/// `payload.extras.handoff` and exported by `ah browser handoffs export`.
///
/// The three BRW-AREQ2 measurements are `challenge_to_takeover_secs` (the
/// challenge was raised until the person took over: first attach to or input
/// in the remote view, or their answer when they never opened it),
/// `person_secs` (took over until finished) and `completed` (whether the flow
/// went on to complete after the person's turn).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct HandoffRecord {
    pub schema_version: u32,
    pub handoff_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notification_id: Option<String>,
    /// Host of the page the challenge was on.
    pub site: String,
    /// The page's origin and path (no query or fragment, which can carry
    /// tokens).
    pub page_url: String,
    /// `two_factor`, `captcha`, `login_expired` or `attention`.
    pub kind: String,
    pub title: String,
    pub profile: String,
    pub instance_id: String,
    pub challenge_raised_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub taken_over_at: Option<DateTime<Utc>>,
    /// `remote_view` (attached to or used the live view) or `response`
    /// (answered without opening it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover_via: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    pub outcome: HandoffOutcome,
    /// Whether the flow completed after the handoff; `None` while unknown.
    #[serde(default)]
    pub completed: Option<bool>,
    /// `script` (`ah.reportHandoffOutcome`) or `run` (derived from how the
    /// run ended).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completion_detail: Option<String>,
    #[serde(default)]
    pub challenge_to_takeover_secs: Option<f64>,
    #[serde(default)]
    pub person_secs: Option<f64>,
    /// The agent session the script ran in, when `AH_SESSION_ID` names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    /// Why an answer recorded on the request was not taken for the person's
    /// (it carried no valid proof; `ah_notification_routing::person_answer`).
    /// The handoff then ends `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub answer_refused: Option<String>,
}

impl HandoffRecord {
    /// Recompute the derived durations from the timestamps.
    fn refresh_durations(&mut self) {
        let secs = |from: DateTime<Utc>, to: DateTime<Utc>| {
            ((to - from).num_milliseconds().max(0) as f64) / 1000.0
        };
        self.challenge_to_takeover_secs =
            self.taken_over_at.map(|at| secs(self.challenge_raised_at, at));
        self.person_secs = match (self.taken_over_at, self.finished_at) {
            (Some(from), Some(to)) => Some(secs(from, to)),
            _ => None,
        };
    }

    /// The person's minutes on the handoff.
    pub fn person_minutes(&self) -> Option<f64> {
        self.person_secs.map(|secs| secs / 60.0)
    }

    fn mark_taken_over(&mut self, at: DateTime<Utc>, via: &str) {
        if self.taken_over_at.is_none() {
            self.taken_over_at = Some(at.max(self.challenge_raised_at));
            self.takeover_via = Some(via.to_string());
        }
        self.refresh_durations();
    }

    /// Record how the person's turn ended. A person who answered without
    /// ever opening the view took over when they answered.
    fn finish(&mut self, outcome: HandoffOutcome, at: Option<DateTime<Utc>>) {
        self.outcome = outcome;
        if let Some(at) = at {
            let at = at.max(self.challenge_raised_at);
            if matches!(outcome, HandoffOutcome::Done | HandoffOutcome::Declined) {
                self.mark_taken_over(at, "response");
            }
            self.finished_at = Some(at.max(self.taken_over_at.unwrap_or(at)));
        }
        self.refresh_durations();
    }

    /// Settle `completed` once the run is over, unless the script reported
    /// it. Only a handoff the person finished can have led to a completed
    /// flow; for it, a run that ended without an error counts as completed.
    fn settle_completion(&mut self, run_succeeded: bool) {
        if self.completed.is_some() {
            return;
        }
        self.completed = Some(self.outcome == HandoffOutcome::Done && run_succeeded);
        self.completion_source = Some("run".to_string());
    }

    pub fn to_json(&self) -> Value {
        let mut value = serde_json::to_value(self).unwrap_or(Value::Null);
        if let Some(object) = value.as_object_mut() {
            object.insert("person_minutes".to_string(), json!(self.person_minutes()));
        }
        value
    }
}

/// What `ah.requestHumanAttention(opts)` asked for, validated.
#[derive(Debug, Clone)]
pub(crate) struct HandoffParams {
    pub handoff_id: String,
    pub kind: AttentionKind,
    pub title: String,
    pub body: Option<String>,
    pub body_format: ContentFormat,
    pub urgency: Urgency,
    pub expect_response: bool,
    pub response_schema: Option<Value>,
    pub expires_in_secs: Option<u32>,
    pub visual_handoff_url: Option<String>,
    pub page_url: Option<String>,
}

impl HandoffParams {
    /// Parse and validate the host's request parameters (the script's
    /// options plus what the host added: `handoffId`, `visualHandoffUrl`,
    /// `pageUrl`). Option names follow the spec's snake_case.
    pub fn parse(params: &Value) -> Result<Self> {
        let object = params.as_object().ok_or_else(|| anyhow!("params must be an object"))?;
        let text = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
        let handoff_id = text("handoffId")
            .filter(|id| !id.is_empty() && id.len() <= 128)
            .ok_or_else(|| anyhow!("handoffId must be a non-empty string"))?;
        let kind = match text("kind").as_deref() {
            Some("two_factor") => AttentionKind::TwoFactor,
            Some("captcha") => AttentionKind::Captcha,
            Some("login_expired") => AttentionKind::LoginExpired,
            Some("attention") => AttentionKind::Attention,
            other => bail!(
                "kind must be one of two_factor, captcha, login_expired, attention (got {other:?})"
            ),
        };
        let title = text("title")
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .ok_or_else(|| anyhow!("title must be a non-empty string"))?;
        if title.chars().count() > MAX_TITLE_CHARS {
            bail!("title is longer than {MAX_TITLE_CHARS} characters");
        }
        let body = text("body");
        if body.as_ref().is_some_and(|b| b.chars().count() > MAX_BODY_CHARS) {
            bail!("body is longer than {MAX_BODY_CHARS} characters");
        }
        let body_format = match text("body_format").as_deref() {
            None | Some("text") => ContentFormat::Text,
            Some("markdown") => ContentFormat::Markdown,
            Some("html") => ContentFormat::Html,
            Some(other) => bail!("body_format must be text, markdown or html (got {other:?})"),
        };
        let urgency = match text("urgency").as_deref() {
            None | Some("high") => Urgency::High,
            Some("low") => Urgency::Low,
            Some("medium") => Urgency::Medium,
            Some("critical") => Urgency::Critical,
            Some(other) => bail!("urgency must be low, medium, high or critical (got {other:?})"),
        };
        let expect_response = match object.get("expect_response") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => bail!("expect_response must be a boolean"),
        };
        let expires_in_secs = match object.get("expires_in_secs") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let secs = value
                    .as_u64()
                    .filter(|secs| (1..=MAX_EXPIRES_IN_SECS).contains(secs))
                    .ok_or_else(|| {
                    anyhow!("expires_in_secs must be an integer from 1 to {MAX_EXPIRES_IN_SECS}")
                })?;
                Some(secs as u32)
            }
        };
        // The view's URL is the handoff's secret: the person's answer is bound
        // to it (`ah_notification_routing::person_answer`), so a handoff
        // without one could never be answered.
        let visual_handoff_url = text("visualHandoffUrl")
            .filter(|url| !url.is_empty() && url.len() <= 2048 && url::Url::parse(url).is_ok())
            .ok_or_else(|| anyhow!("visualHandoffUrl must be the remote view's URL"))?;
        let response_schema = object.get("response_schema").filter(|v| !v.is_null()).cloned();
        if response_schema.as_ref().is_some_and(|schema| !schema.is_object()) {
            bail!("response_schema must be a JSON Schema object");
        }
        Ok(Self {
            handoff_id,
            kind,
            title,
            body,
            body_format,
            urgency,
            expect_response,
            response_schema,
            expires_in_secs,
            visual_handoff_url: Some(visual_handoff_url),
            page_url: text("pageUrl"),
        })
    }
}

/// The page's host and its URL without query or fragment.
pub(crate) fn page_site(page_url: Option<&str>) -> (String, String) {
    let Some(parsed) = page_url.and_then(|raw| url::Url::parse(raw).ok()) else {
        return (String::new(), String::new());
    };
    let site = parsed.host_str().unwrap_or_default().trim_end_matches('.').to_ascii_lowercase();
    let mut stripped = parsed.clone();
    stripped.set_query(None);
    stripped.set_fragment(None);
    let _ = stripped.set_username("");
    let _ = stripped.set_password(None);
    (site, stripped.to_string())
}

/// How the person's answer ends the handoff: `decline` (a selection) or
/// `false` declines; any other answer means they are done.
fn outcome_of_response(response: &ResponsePayload) -> HandoffOutcome {
    match response {
        ResponsePayload::Boolean { value: false } => HandoffOutcome::Declined,
        ResponsePayload::Selection { choice_id } if choice_id == "decline" => {
            HandoffOutcome::Declined
        }
        _ => HandoffOutcome::Done,
    }
}

/// Pauses the browser instance's idle reaper while a person works
/// (`Registry::pause_idle`); the lifecycle host skips reaping while a live
/// holder's pause marker exists.
struct InstanceIdleGuard {
    instance_id: String,
    holder: Option<ProcessRef>,
}

impl InstanceIdleGuard {
    fn new(instance_id: &str) -> Self {
        let pid = std::process::id();
        let holder = read_process_info(pid).ok().flatten().map(|info| ProcessRef {
            pid,
            start_time: info.start_time,
        });
        Self {
            instance_id: instance_id.to_string(),
            holder,
        }
    }
}

impl SessionTtlGuard for InstanceIdleGuard {
    fn pause_idle_reaper(&self) {
        let Some(holder) = self.holder else { return };
        let result = Registry::open(EntityKind::Browser)
            .and_then(|registry| registry.pause_idle(&self.instance_id, holder));
        if let Err(error) = result {
            tracing::warn!(instance = %self.instance_id, %error, "could not pause the idle reaper");
        }
    }

    fn resume_idle_reaper(&self) {
        let Some(holder) = self.holder else { return };
        let result = Registry::open(EntityKind::Browser)
            .and_then(|registry| registry.resume_idle(&self.instance_id, holder));
        if let Err(error) = result {
            tracing::warn!(instance = %self.instance_id, %error, "could not resume the idle reaper");
        }
    }
}

/// Where a handoff is raised and followed.
#[derive(Debug, Clone)]
pub(crate) enum HandoffChannel {
    /// The local daemon's notification store, in this database.
    Store(PathBuf),
}

impl HandoffChannel {
    /// The channel of this process's environment: the store
    /// (`AH_DAEMON_DB_PATH`/`AH_HOME`). Inside an agent session (a session
    /// token) there is none: the daemon's browser host brokers the session's
    /// handoffs, and a session never opens the store.
    pub fn from_env() -> Result<Self> {
        if crate::history_cmd::client::session_credentials_from_env()?.is_some() {
            bail!(
                "inside an agent session the daemon's browser host raises handoffs; this \
                 process does not open the notification store"
            );
        }
        Ok(Self::Store(handoff_database_path()?))
    }
}

/// Where and as whom handoffs are raised.
#[derive(Debug, Clone)]
pub(crate) struct HandoffContext {
    pub instance_id: String,
    pub profile: String,
    pub channel: HandoffChannel,
    /// The organization the handoff is raised in.
    pub org_id: String,
    pub agent_session_id: Option<String>,
    /// The agent session this run of the daemon's browser host serves
    /// (`AH_SESSION_ID` in a daemon-hosted run, which the daemon sets): its
    /// handoffs name it (`raised_by_session`) and are bounded per session
    /// (`ah_notification_routing::session_handoff::check_session_handoff_quota`).
    /// `None` for a person's `ah browser` at the terminal.
    pub raised_for_session: Option<String>,
    /// The profile's site modes, for `ah.solveCaptcha`
    /// (`crate::browser_captcha`): `None` gives no site to a solver.
    pub site_policy: Option<agent_browser_profiles::SitePolicy>,
    /// Print each request to this process's stderr as soon as it is in the
    /// store ([`raised_announcement`]): set only for `ah browser real-sites
    /// sign-in` ([`Self::announcing_to_the_terminal`]), a person's own
    /// command outside every agent session, so the person who started it
    /// sees where to go even when they come back to it later.
    pub announce_to_terminal: bool,
    /// The local daemon's registration of this terminal command
    /// ([`TerminalViewHost`]): its requests carry the attestation that lets
    /// the daemon serve their view to the person
    /// (`/api/v1/notifications/{id}/remote-view`). `None` for every other
    /// run, and when no daemon runs.
    pub terminal_host: Option<Arc<TerminalViewHost>>,
}

/// A person's terminal command (`ah browser real-sites sign-in`) registered
/// with the running local daemon as the host of its handoffs' views
/// (`ah_rest_server::handoff_hosts`, "A person's terminal command"): the
/// daemon's REST base, the registration's id and key, and the
/// connection-bound UI credential it was made with. The credential lives
/// as long as the control connection held here; when it closes (the
/// command ends, however it ends) the daemon revokes it and the
/// registration attests nothing more.
pub(crate) struct TerminalViewHost {
    base: String,
    org: String,
    id: String,
    key: zeroize::Zeroizing<Vec<u8>>,
    token: zeroize::Zeroizing<String>,
    http: reqwest::Client,
    _control: tokio::sync::Mutex<ah_ipc::BoxedIpcStream>,
}

impl std::fmt::Debug for TerminalViewHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalViewHost")
            .field("base", &self.base)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl TerminalViewHost {
    /// Register with the running local daemon; `Ok(None)` when none runs
    /// (never starts one).
    pub async fn register() -> Result<Option<Self>> {
        let pid_file_path = crate::daemon::resolve_active_pid_file_path();
        let pid = match crate::daemon::read_pid_file_opt(&pid_file_path) {
            Ok(Some(pid)) if crate::daemon::is_pid_alive(pid.pid) => pid,
            _ => return Ok(None),
        };
        let Some(rest) = pid.rest.as_ref() else {
            return Ok(None);
        };
        let base = crate::daemon::local_rest_base_url_from_pid_endpoint(&pid_file_path, rest)?;
        let base = base.trim_end_matches('/').to_string();
        let mut control = match ah_ipc::connect(&pid.control_sock).await {
            Ok(stream) => Box::new(stream) as ah_ipc::BoxedIpcStream,
            Err(_) => return Ok(None),
        };
        let token = zeroize::Zeroizing::new(
            ah_server::rpc::client::request_ui_credential_on_stream(
                &mut control,
                ah_core::control_plane_wire::UI_CREDENTIAL_CONNECTION_GUI_TOKEN,
            )
            .await
            .map_err(|error| anyhow!("obtaining a UI credential from the daemon: {error}"))?,
        );
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .context("building the HTTP client")?;
        let response = http
            .post(format!("{base}/api/v1/browser-handoff-hosts"))
            .header("Authorization", format!("AhUiToken {}", token.as_str()))
            .send()
            .await
            .context("registering with the daemon")?;
        let status = response.status();
        if !status.is_success() {
            bail!("the daemon refused the registration ({status})");
        }
        let body: Value = response.json().await.context("the daemon's registration")?;
        let (Some(id), Some(key), Some(org)) = (
            body["id"].as_str(),
            body["key"].as_str(),
            body["org"].as_str(),
        ) else {
            bail!("the daemon's registration lacks its id, key or organization");
        };
        let key = zeroize::Zeroizing::new(
            hex::decode(key).map_err(|_| anyhow!("the daemon's registration key is not hex"))?,
        );
        Ok(Some(Self {
            base,
            org: org.to_string(),
            id: id.to_string(),
            key,
            token,
            http,
            _control: tokio::sync::Mutex::new(control),
        }))
    }

    /// The daemon's route to request `id`'s view.
    pub fn view_route(&self, id: uuid::Uuid) -> String {
        format!("{}/api/v1/notifications/{id}/remote-view", self.base)
    }

    /// The `raised_by_host` attestation of a request of `org` whose view is
    /// `view_url`; `None` when the daemon registered this command in another
    /// organization (its proxy would not serve the request anyway).
    fn attestation(&self, org: &str, view_url: &str) -> Option<Value> {
        (org == self.org).then(|| {
            json!({
                "id": self.id,
                "mac": ah_notification_routing::session_handoff::host_attestation(
                    &self.key,
                    org,
                    ah_rest_server::handoff_hosts::TERMINAL_HOST_SESSION,
                    view_url,
                ),
            })
        })
    }

    /// End the registration (best effort: closing the control connection,
    /// when this is dropped, revokes its credential anyway).
    pub async fn unregister(&self) {
        let result = self
            .http
            .delete(format!(
                "{}/api/v1/browser-handoff-hosts/{}",
                self.base, self.id
            ))
            .header(
                "Authorization",
                format!("AhUiToken {}", self.token.as_str()),
            )
            .send()
            .await;
        if let Err(error) = result {
            tracing::debug!(%error, "could not end the handoff view registration");
        }
    }
}

impl HandoffContext {
    /// The context for a run of `profile` on `instance_id`, from the
    /// environment ([`HandoffChannel::from_env`], `AH_TENANT_ID`,
    /// `AH_SESSION_ID`).
    pub fn from_env(instance_id: &str, profile: &str) -> Result<Self> {
        let agent_session_id = std::env::var(crate::session_progress::ENV_SESSION_ID)
            .ok()
            .filter(|id| !id.trim().is_empty());
        Ok(Self {
            instance_id: instance_id.to_string(),
            profile: profile.to_string(),
            channel: HandoffChannel::from_env()?,
            org_id: handoff_org_id(),
            raised_for_session: agent_session_id
                .clone()
                .filter(|_| crate::browser::daemon_hosted_run()),
            agent_session_id,
            site_policy: None,
            announce_to_terminal: false,
            terminal_host: None,
        })
    }

    /// This context, printing each raised request to stderr
    /// ([`Self::announce_to_terminal`]).
    pub fn announcing_to_the_terminal(mut self) -> Self {
        self.announce_to_terminal = true;
        self
    }

    /// This context, its requests attested for `host`'s daemon
    /// ([`Self::terminal_host`]).
    pub fn with_terminal_host(mut self, host: Option<Arc<TerminalViewHost>>) -> Self {
        self.terminal_host = host;
        self
    }

    /// This context with the profile's site modes.
    pub fn with_site_policy(mut self, policy: agent_browser_profiles::SitePolicy) -> Self {
        self.site_policy = Some(policy);
        self
    }
}

/// The daemon's attestation key of this helper (`ah browser internal-run`):
/// its id and 32-byte key, from `AH_BROWSER_HANDOFF_HOST_ID` /
/// `AH_BROWSER_HANDOFF_HOST_KEY` (`ah_rest_server::handoff_hosts`). Read
/// once, and taken out of this process's environment at the first call, so
/// no process this helper starts (its Electron host, the script's renderer)
/// inherits the key. `None` outside a daemon-hosted run, or when the
/// variables are malformed.
pub(crate) fn daemon_host_attestation_key() -> Option<&'static (String, zeroize::Zeroizing<Vec<u8>>)>
{
    use ah_rest_server::handoff_hosts::{HELPER_ID_ENV, HELPER_KEY_ENV};
    static KEY: std::sync::OnceLock<Option<(String, zeroize::Zeroizing<Vec<u8>>)>> =
        std::sync::OnceLock::new();
    KEY.get_or_init(|| {
        let id = std::env::var(HELPER_ID_ENV).ok();
        let key = ah_proc_contain::server_secrets::var(HELPER_KEY_ENV)
            .ok()
            .map(zeroize::Zeroizing::new);
        std::env::remove_var(HELPER_ID_ENV);
        std::env::remove_var(HELPER_KEY_ENV);
        let id = id.filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))?;
        let key = hex::decode(key?.as_str()).ok().filter(|key| key.len() == 32)?;
        Some((id, zeroize::Zeroizing::new(key)))
    })
    .as_ref()
}

/// The notification store's database: the local daemon's.
pub(crate) fn handoff_database_path() -> Result<PathBuf> {
    ah_local_db::Database::default_daemon_path()
        .map_err(|error| anyhow!("could not determine the daemon database path: {error}"))
}

pub(crate) fn handoff_org_id() -> String {
    std::env::var(crate::session_progress::ENV_TENANT_ID)
        .ok()
        .filter(|org| !org.trim().is_empty())
        .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string())
}

pub(crate) fn handoff_recipient(org_id: &str) -> NotificationRecipient {
    ah_notification_routing::session_handoff::handoff_recipient(org_id)
}

/// Open the notification store at `database`, creating and migrating it if
/// needed (a handoff must reach the inbox even before a daemon ever ran).
pub(crate) async fn open_store(database: &std::path::Path) -> Result<Arc<NotificationStore>> {
    if let Some(parent) = database.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    let url = format!("sqlite:{}", database.display());
    let store = NotificationStore::open_at_url(&url)
        .await
        .with_context(|| format!("opening the notification store at {}", database.display()))?;
    Ok(Arc::new(store))
}

/// One handoff the broker tracks.
struct Handoff {
    rpc_id: Value,
    expect_response: bool,
    record: HandoffRecord,
    notification_id: Option<uuid::Uuid>,
    task: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Default)]
struct BrokerState {
    handoffs: Vec<Handoff>,
    /// JSON-RPC responses for the host, in order.
    ready: Vec<Value>,
    finalized: bool,
    /// The `ah.solveCaptcha` decisions under way, stopped at the run's end.
    captcha_tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl BrokerState {
    fn handoff_mut(&mut self, handoff_id: &str) -> Option<&mut Handoff> {
        self.handoffs.iter_mut().find(|h| h.record.handoff_id == handoff_id)
    }
}

/// Serves the host's `requestHumanAttention` requests for one run.
pub(crate) struct HandoffBroker {
    context: HandoffContext,
    state: Arc<Mutex<BrokerState>>,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    store: Arc<tokio::sync::OnceCell<Arc<NotificationStore>>>,
}

impl HandoffBroker {
    pub fn new(context: HandoffContext) -> Self {
        Self {
            context,
            state: Arc::new(Mutex::new(BrokerState::default())),
            runtime: Mutex::new(None),
            store: Arc::new(tokio::sync::OnceCell::new()),
        }
    }

    /// Run `future` on the broker's own runtime (built on first use: most
    /// runs never hand off). The broker is driven from the Electron worker
    /// thread, which is not a runtime thread.
    fn spawn<F>(&self, future: F) -> Result<tokio::task::JoinHandle<()>>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        let mut runtime = self.runtime.lock().map_err(|_| anyhow!("handoff runtime poisoned"))?;
        if runtime.is_none() {
            *runtime = Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .thread_name("ah-browser-handoff")
                    .enable_all()
                    .build()
                    .context("starting the handoff runtime")?,
            );
        }
        Ok(runtime.as_ref().expect("runtime built above").spawn(future))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BrokerState> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Handle a host request. Returns the response to send at once (an
    /// unknown method or invalid parameters), or `None` when the answer will
    /// come from [`Self::take_responses`] once the person is done.
    pub fn on_host_request(&self, id: Value, method: &str, params: Value) -> Option<Value> {
        if method == crate::browser_captcha::HOST_REQUEST_SOLVE_CAPTCHA {
            return self.on_solve_captcha(id, params);
        }
        if method != HOST_REQUEST_HUMAN_ATTENTION {
            return Some(rpc_error(
                id,
                -32601,
                &format!("Method not found: {method}"),
                None,
            ));
        }
        let params = match HandoffParams::parse(&params) {
            Ok(params) => params,
            Err(error) => {
                return Some(rpc_error(
                    id,
                    -32602,
                    &format!("ah.requestHumanAttention: {error:#}"),
                    Some("INVALID_ARGUMENT"),
                ));
            }
        };
        let (site, page_url) = page_site(params.page_url.as_deref());
        let mut record = HandoffRecord {
            schema_version: HANDOFF_RECORD_SCHEMA,
            handoff_id: params.handoff_id.clone(),
            notification_id: None,
            site,
            page_url,
            kind: params.kind.as_extras_str().to_string(),
            title: params.title.clone(),
            profile: self.context.profile.clone(),
            instance_id: self.context.instance_id.clone(),
            challenge_raised_at: Utc::now(),
            taken_over_at: None,
            takeover_via: None,
            finished_at: None,
            outcome: HandoffOutcome::Pending,
            completed: None,
            completion_source: None,
            completion_detail: None,
            challenge_to_takeover_secs: None,
            person_secs: None,
            agent_session_id: self.context.agent_session_id.clone(),
            answer_refused: None,
        };
        record.refresh_durations();
        {
            let mut state = self.lock();
            if state.finalized || state.handoff_mut(&params.handoff_id).is_some() {
                return Some(rpc_error(
                    id,
                    -32602,
                    "ah.requestHumanAttention: duplicate or late handoff",
                    Some("INVALID_ARGUMENT"),
                ));
            }
            state.handoffs.push(Handoff {
                rpc_id: id.clone(),
                expect_response: params.expect_response,
                record: record.clone(),
                notification_id: None,
                task: None,
            });
        }
        let handoff_id = params.handoff_id.clone();
        match self.spawn(self.clone_parts().run_handoff(params, record)) {
            Ok(task) => {
                if let Some(handoff) = self.lock().handoff_mut(&handoff_id) {
                    handoff.task = Some(task);
                }
                None
            }
            Err(error) => {
                self.lock().handoffs.retain(|h| h.record.handoff_id != handoff_id);
                Some(rpc_error(
                    id,
                    HANDOFF_RPC_ERROR,
                    &format!("{error:#}"),
                    Some("HANDOFF_UNAVAILABLE"),
                ))
            }
        }
    }

    /// `ah.solveCaptcha`: decide, off the Electron worker thread, whether a
    /// solver provider solves the captcha (`crate::browser_captcha`), and
    /// answer the host with the solution or the reason it goes to the
    /// person. A run that ends first drops the decision (the spend ledger
    /// keeps a reservation made, erring on spending less).
    fn on_solve_captcha(&self, id: Value, params: Value) -> Option<Value> {
        if self.lock().finalized {
            return Some(rpc_error(
                id,
                -32602,
                "ah.solveCaptcha: the run is over",
                Some("INVALID_ARGUMENT"),
            ));
        }
        let HandoffChannel::Store(database) = &self.context.channel;
        let context = self.context.clone();
        let database = database.clone();
        let state = self.state.clone();
        let rpc_id = id.clone();
        let spawned = self.spawn(async move {
            // The daemon that started this helper holds the session's grant
            // and the ledger; the provider is the one it reserves for.
            let ledger = crate::browser_captcha::LedgerClient::from_environment(
                &context.org_id,
                context.raised_for_session.as_deref(),
            );
            let captcha = crate::browser_captcha::CaptchaContext {
                session_id: context.raised_for_session.clone(),
                org_id: context.org_id.clone(),
                database,
                site_policy: context.site_policy.clone(),
                ledger,
                provider_for: std::sync::Arc::new(
                    crate::browser_captcha::provider_from_reservation,
                ),
            };
            let decision = crate::browser_captcha::decide(&captcha, &params).await;
            let mut state = state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !state.finalized {
                state.ready.push(rpc_result(rpc_id, decision.to_json()));
            }
        });
        match spawned {
            Ok(task) => {
                self.lock().captcha_tasks.push(task);
                None
            }
            Err(error) => Some(rpc_result(
                id,
                crate::browser_captcha::CaptchaDecision::HandOff {
                    reason: crate::browser_captcha::HandOffReason::ProviderUnavailable,
                    message: format!("{error:#}"),
                }
                .to_json(),
            )),
        }
    }

    fn clone_parts(&self) -> BrokerParts {
        BrokerParts {
            context: self.context.clone(),
            state: self.state.clone(),
            store: self.store.clone(),
        }
    }

    /// Handle a host notification about a handoff (`handoffEvent`,
    /// `handoffOutcome`). Unknown methods are ignored.
    pub fn on_host_notification(&self, method: &str, params: &Value) {
        let Some(handoff_id) = params.get("handoffId").and_then(Value::as_str) else {
            return;
        };
        let now = Utc::now();
        let mut state = self.lock();
        let Some(handoff) = state.handoff_mut(handoff_id) else {
            return;
        };
        match method {
            HANDOFF_EVENT => match params.get("event").and_then(Value::as_str) {
                Some("attached" | "input") => {
                    if handoff.record.outcome == HandoffOutcome::Pending
                        && handoff.record.taken_over_at.is_none()
                    {
                        handoff.record.mark_taken_over(now, "remote_view");
                        let (record, id) = (handoff.record.clone(), handoff.notification_id);
                        drop(state);
                        self.persist_later(id, record);
                    }
                }
                Some(answer @ ("done" | "declined")) => {
                    let id = handoff.notification_id;
                    drop(state);
                    let choice = if answer == "done" { "done" } else { "decline" };
                    self.answer_later(id, choice);
                }
                _ => {}
            },
            HANDOFF_OUTCOME => {
                let Some(completed) = params.get("completed").and_then(Value::as_bool) else {
                    return;
                };
                handoff.record.completed = Some(completed);
                handoff.record.completion_source = Some("script".to_string());
                handoff.record.completion_detail = params
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(|detail| detail.chars().take(500).collect());
                let (record, id) = (handoff.record.clone(), handoff.notification_id);
                drop(state);
                self.persist_later(id, record);
            }
            _ => {}
        }
    }

    /// Record the person's remote-view answer as the notification's response,
    /// the same record an inbox answer makes, so one wait sees both.
    fn answer_later(&self, notification_id: Option<uuid::Uuid>, choice: &'static str) {
        let Some(id) = notification_id else { return };
        let parts = self.clone_parts();
        let _ = self.spawn(async move {
            // The view accepted the press only from a holder of its token,
            // which reaches the person's delivery alone, so this is the
            // person's answer (`ah_notification_routing::person_answer`).
            if let Err(error) = parts.record_remote_view_press(id, choice).await {
                tracing::warn!(%id, error = %format!("{error:#}"), "could not record the remote view's answer");
            }
        });
    }

    fn persist_later(&self, notification_id: Option<uuid::Uuid>, record: HandoffRecord) {
        let Some(id) = notification_id else { return };
        let parts = self.clone_parts();
        let _ = self.spawn(async move { parts.persist(id, &record).await });
    }

    /// JSON-RPC responses ready for the host.
    pub fn take_responses(&self) -> Vec<Value> {
        std::mem::take(&mut self.lock().ready)
    }

    /// End of the run: withdraw every request the person has not finished,
    /// settle each handoff's `completed`, persist the measurements and return
    /// them (for the run's `events`). Idempotent; blocks until written.
    pub fn finalize(&self, run_succeeded: bool) -> Vec<HandoffRecord> {
        let (pending, all) = {
            let mut state = self.lock();
            if state.finalized {
                return state.handoffs.iter().map(|h| h.record.clone()).collect();
            }
            state.finalized = true;
            for task in state.captcha_tasks.drain(..) {
                task.abort();
            }
            let now = Utc::now();
            let mut pending = Vec::new();
            for handoff in &mut state.handoffs {
                if let Some(task) = handoff.task.take() {
                    task.abort();
                }
                if handoff.record.outcome == HandoffOutcome::Pending {
                    handoff.record.finish(HandoffOutcome::Cancelled, Some(now));
                    pending.extend(handoff.notification_id);
                }
                handoff.record.settle_completion(run_succeeded);
            }
            let all: Vec<(Option<uuid::Uuid>, HandoffRecord)> =
                state.handoffs.iter().map(|h| (h.notification_id, h.record.clone())).collect();
            (pending, all)
        };
        if all.is_empty() {
            return Vec::new();
        }
        let parts = self.clone_parts();
        let records: Vec<HandoffRecord> = all.iter().map(|(_, r)| r.clone()).collect();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let spawned = self.spawn(async move {
            // Withdraw the request and its inbox item first, so a person who
            // answers after the run ended is refused rather than completing a
            // request nobody waits for.
            for id in &pending {
                parts.withdraw(*id).await;
            }
            for (id, record) in all {
                if let Some(id) = id {
                    parts.persist(id, &record).await;
                    parts.scrub_secret(id).await;
                }
            }
            let _ = done_tx.send(());
        });
        if spawned.is_ok() {
            // Bounded: a wedged store must not hold the run's result.
            let _ = done_rx.recv_timeout(Duration::from_secs(15));
        }
        records
    }
}

impl std::fmt::Debug for HandoffBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HandoffBroker")
            .field("context", &self.context)
            .finish_non_exhaustive()
    }
}

impl Drop for HandoffBroker {
    fn drop(&mut self) {
        // `shutdown_background` is the one way to drop a runtime from inside
        // another runtime's thread without panicking.
        if let Ok(mut runtime) = self.runtime.lock() {
            if let Some(runtime) = runtime.take() {
                runtime.shutdown_background();
            }
        }
    }
}

/// The parts of the broker a spawned task needs.
#[derive(Clone)]
struct BrokerParts {
    context: HandoffContext,
    state: Arc<Mutex<BrokerState>>,
    store: Arc<tokio::sync::OnceCell<Arc<NotificationStore>>>,
}

impl BrokerParts {
    /// The notification store of a store-raised handoff.
    async fn store(&self) -> Result<Arc<NotificationStore>> {
        let HandoffChannel::Store(database) = &self.context.channel;
        let database = database.clone();
        self.store
            .get_or_try_init(|| async move { open_store(&database).await })
            .await
            .cloned()
    }

    /// Record the remote view's Done / Decline as the person's answer.
    async fn record_remote_view_press(&self, id: uuid::Uuid, choice: &'static str) -> Result<()> {
        let store = self.store().await?;
        ah_notification_routing::record_person_answer(
            &store,
            &self.registry(&store),
            &self.context.org_id,
            id,
            ResponsePayload::Selection {
                choice_id: choice.to_string(),
            },
            ah_notification_routing::PersonAnswerVia::RemoteView,
            "remote_view",
        )
        .await?;
        Ok(())
    }

    /// Withdraw open handoff `id` and its inbox item.
    async fn withdraw(&self, id: uuid::Uuid) {
        let result = match self.store().await {
            Ok(store) => ah_notification_routing::retract_open_notification(
                &store,
                &self.registry(&store),
                &self.context.org_id,
                id,
            )
            .await
            .map(|_| ())
            .map_err(anyhow::Error::from),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(%id, error = %format!("{error:#}"), "could not withdraw the handoff request");
        }
    }

    fn registry(&self, store: &Arc<NotificationStore>) -> SinkRegistry {
        let registry = SinkRegistry::new();
        registry.register(Arc::new(WebUiInboxSink::new(store.clone())));
        registry
    }

    async fn persist(&self, id: uuid::Uuid, record: &HandoffRecord) {
        let result = match self.store().await {
            Ok(store) => store
                .set_payload_extra(
                    &self.context.org_id,
                    id,
                    HANDOFF_EXTRAS_KEY,
                    record.to_json(),
                )
                .await
                .map_err(anyhow::Error::from),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(%id, error = %format!("{error:#}"), "could not record the handoff's measurements");
        }
    }

    /// The handoff is over: its view is closed, so its URL (the secret the
    /// person's answer is bound to) leaves the store.
    async fn scrub_secret(&self, id: uuid::Uuid) {
        let result = match self.store().await {
            Ok(store) => ah_notification_routing::scrub_person_answer_secret(
                &store,
                &self.context.org_id,
                id,
            )
            .await
            .map_err(anyhow::Error::from),
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            tracing::warn!(%id, error = %format!("{error:#}"), "could not remove the handoff's view URL from the request");
        }
    }

    fn with_handoff<T>(&self, handoff_id: &str, f: impl FnOnce(&mut Handoff) -> T) -> Option<T> {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.handoff_mut(handoff_id).map(f)
    }

    /// Raise the request, wait for the person, answer the host.
    async fn run_handoff(self, params: HandoffParams, initial: HandoffRecord) {
        let handoff_id = params.handoff_id.clone();
        let result = self.raise_and_wait(&params, initial).await;
        // Only the person's answer resumes the script as theirs: the answer
        // must carry the proof bound to this handoff's view URL, checked
        // against our own copy of it, not the store's.
        let result = match result {
            Ok(resolved) => {
                let secret = params.visual_handoff_url.as_deref().unwrap_or_default();
                match ah_notification_routing::verify_person_answer(&resolved.notification, secret)
                {
                    Ok(()) => Ok(resolved),
                    Err(error) => {
                        tracing::warn!(
                            target: "ah_audit",
                            event = "handoff_answer_refused",
                            notification_id = %resolved.notification.id,
                            reason = %error,
                            "a handoff request was answered without the person's proof"
                        );
                        Err(HandoffWaitError::NotThePerson(error))
                    }
                }
            }
            Err(error) => Err(error),
        };
        let (outcome, response, finished_at) = match &result {
            Ok(resolved) => (
                outcome_of_response(&resolved.response),
                Some(resolved.response.clone()),
                Some(resolved.responded_at),
            ),
            Err(HandoffWaitError::Router(RouterError::Timeout(_))) => {
                (HandoffOutcome::Timeout, None, Some(Utc::now()))
            }
            Err(HandoffWaitError::Router(RouterError::Cancelled(_))) => {
                (HandoffOutcome::Cancelled, None, Some(Utc::now()))
            }
            Err(_) => (HandoffOutcome::Failed, None, Some(Utc::now())),
        };
        let refused = match &result {
            Err(HandoffWaitError::NotThePerson(error)) => Some(error.to_string()),
            _ => None,
        };
        let Some((rpc_id, expect_response, record, notification_id)) =
            self.with_handoff(&handoff_id, |handoff| {
                if handoff.record.outcome == HandoffOutcome::Pending {
                    handoff.record.finish(outcome, finished_at);
                    handoff.record.answer_refused = refused.clone();
                }
                (
                    handoff.rpc_id.clone(),
                    handoff.expect_response,
                    handoff.record.clone(),
                    handoff.notification_id,
                )
            })
        else {
            return;
        };
        if let Some(id) = notification_id {
            self.persist(id, &record).await;
            self.scrub_secret(id).await;
        }
        // A raise the session's bound refused is its own code, so a script
        // can tell it from an inbox that is not there.
        let rejection_code = match &result {
            Err(HandoffWaitError::RateLimited(_)) => Some("HANDOFF_RATE_LIMITED"),
            _ => outcome.rejection_code(),
        };
        let reply = match rejection_code {
            None => rpc_result(
                rpc_id,
                json!({
                    "outcome": outcome.as_str(),
                    "notificationId": notification_id.map(|id| id.to_string()),
                    "response": if expect_response { response.map(|r| serde_json::to_value(r).unwrap_or(Value::Null)) } else { None },
                    "handoff": record.to_json(),
                }),
            ),
            Some(code) => {
                let message = match (&result, outcome) {
                    (_, HandoffOutcome::Declined) => "the person declined the handoff".to_string(),
                    (_, HandoffOutcome::Timeout) => {
                        "nobody took the handoff before it expired".to_string()
                    }
                    (Err(error @ HandoffWaitError::RateLimited(_)), _) => {
                        format!("the handoff was not raised: {error}")
                    }
                    (Err(error), _) => format!("the handoff ended: {error}"),
                    (Ok(_), _) => "the handoff ended".to_string(),
                };
                let mut reply = rpc_error(rpc_id, HANDOFF_RPC_ERROR, &message, Some(code));
                reply["error"]["data"]["handoff"] = record.to_json();
                reply
            }
        };
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.ready.push(reply);
    }

    /// Check the session's handoff bound and hold it until the caller's
    /// request is in the store: an exclusive advisory lock (`flock`/
    /// `LockFileEx`, through `fs2`) on a file beside the store, shared by
    /// every helper the daemon runs for any session, so two runs of one
    /// session cannot both pass the check before either inserts. Refused
    /// raises are audited (`ah_audit` event `handoff_rate_limited`).
    async fn reserve_session_handoff(
        &self,
        store: &Arc<NotificationStore>,
        session: &str,
    ) -> std::result::Result<std::fs::File, HandoffWaitError> {
        use ah_notification_routing::session_handoff::{
            SessionHandoffQuotaError, check_session_handoff_quota,
        };
        let HandoffChannel::Store(database) = &self.context.channel;
        let lock_path = database
            .parent()
            .map(|dir| dir.join(SESSION_HANDOFF_LOCK_FILE))
            .unwrap_or_else(|| PathBuf::from(SESSION_HANDOFF_LOCK_FILE));
        let lock = tokio::task::spawn_blocking(move || -> Result<std::fs::File> {
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&lock_path)
                .with_context(|| format!("opening {}", lock_path.display()))?;
            fs2::FileExt::lock_exclusive(&file)
                .with_context(|| format!("locking {}", lock_path.display()))?;
            Ok(file)
        })
        .await
        .map_err(|error| HandoffWaitError::Store(anyhow!("the handoff lock task failed: {error}")))?
        .map_err(HandoffWaitError::Store)?;
        match check_session_handoff_quota(store, &self.context.org_id, session, Utc::now()).await {
            Ok(()) => Ok(lock),
            Err(SessionHandoffQuotaError::Exceeded(exceeded)) => {
                tracing::warn!(
                    target: "ah_audit",
                    event = "handoff_rate_limited",
                    session_id = %session,
                    profile = %self.context.profile,
                    reason = %exceeded,
                    "a session's handoff request was refused: its bound is reached"
                );
                Err(HandoffWaitError::RateLimited(exceeded))
            }
            Err(SessionHandoffQuotaError::Router(error)) => Err(HandoffWaitError::Router(error)),
        }
    }

    /// Record that handoff `handoff_id` was published as `id`, and return
    /// its record.
    fn note_published(&self, handoff_id: &str, id: uuid::Uuid) -> Option<HandoffRecord> {
        self.with_handoff(handoff_id, |handoff| {
            handoff.notification_id = Some(id);
            handoff.record.notification_id = Some(id.to_string());
            handoff.record.clone()
        })
    }

    /// Raise the handoff in the notification store and wait for its answer
    /// there. A run of the daemon's browser host for an agent session names
    /// the session in the request (`raised_by_session`) from the insert that
    /// creates it, so the session can list it.
    async fn raise_and_wait(
        &self,
        params: &HandoffParams,
        initial: HandoffRecord,
    ) -> std::result::Result<ah_notification_routing::ResolvedNotification, HandoffWaitError> {
        let store = self.store().await.map_err(HandoffWaitError::Store)?;
        let router = BasicNotificationRouter::new(
            store.clone(),
            self.registry(&store),
            self.context.org_id.clone(),
        );
        let opts = RequestHumanAttentionOpts {
            session_id: self.context.instance_id.clone(),
            script: format!("ah browser run-script (profile {})", self.context.profile),
            kind: params.kind,
            title: params.title.clone(),
            body: params.body.clone(),
            body_format: params.body_format,
            urgency: params.urgency,
            expect_response: params.expect_response,
            response_schema: params.response_schema.clone(),
            expires_in_secs: params.expires_in_secs,
            visual_handoff_url: params.visual_handoff_url.clone(),
            // Only the person answers a handoff (BRW-AREQ2 measures *their*
            // time): an ordinary answer is refused by the store layer.
            answer_by_person: true,
        };
        let guard = InstanceIdleGuard::new(&self.context.instance_id);
        let parts = self.clone();
        let handoff_id = params.handoff_id.clone();
        let announce = self.context.announce_to_terminal.then(|| params.clone());
        // A session's handoffs are bounded (open at once and per hour), the
        // check serialized with the insert across the session's helpers; the
        // reservation is released once the request is in the store.
        let reservation = match self.context.raised_for_session.as_deref() {
            Some(session) => Some(self.reserve_session_handoff(&store, session).await?),
            None => None,
        };
        let mut extras = serde_json::Map::new();
        if let Some(session) = self.context.raised_for_session.as_deref() {
            extras.insert(
                ah_notification_routing::session_handoff::RAISED_BY_SESSION_EXTRAS_KEY.to_string(),
                Value::String(session.to_string()),
            );
            // Binds the request to this helper, which the daemon started:
            // its proxy of the view forwards only for a request whose
            // attestation verifies against a helper it is running
            // (`ah_rest_server::handoff_hosts`).
            if let (Some((id, key)), Some(view)) = (
                daemon_host_attestation_key(),
                params.visual_handoff_url.as_deref(),
            ) {
                extras.insert(
                    ah_notification_routing::session_handoff::RAISED_BY_HOST_EXTRAS_KEY.to_string(),
                    serde_json::json!({
                        "id": id,
                        "mac": ah_notification_routing::session_handoff::host_attestation(
                            key,
                            &self.context.org_id,
                            session,
                            view,
                        ),
                    }),
                );
            }
        }
        // A person's terminal command registered with the daemon: its
        // request names no session and is attested as that command's.
        let terminal_attestation = match (
            &self.context.raised_for_session,
            self.context.terminal_host.as_deref(),
            params.visual_handoff_url.as_deref(),
        ) {
            (None, Some(host), Some(view)) => host.attestation(&self.context.org_id, view),
            _ => None,
        };
        if let Some(attestation) = terminal_attestation {
            extras.insert(
                ah_notification_routing::session_handoff::RAISED_BY_HOST_EXTRAS_KEY.to_string(),
                attestation,
            );
        }
        let daemon_view = self.context.terminal_host.clone();
        ah_notification_routing::request_human_attention_via_store_with_extras(
            &router,
            handoff_recipient(&self.context.org_id),
            opts,
            extras,
            Some(&guard),
            STORE_POLL_INTERVAL,
            move |notification| {
                drop(reservation);
                let id = notification.id;
                if let Some(params) = &announce {
                    let route = daemon_view.as_deref().map(|host| host.view_route(id));
                    // The person's own terminal (Logging-Guidelines.md: a
                    // command's output to its user, not a log line).
                    let text = raised_announcement(id, params, route.as_deref(), Utc::now());
                    let _ = std::io::Write::write_all(&mut std::io::stderr(), text.as_bytes());
                }
                let record = parts.note_published(&handoff_id, id);
                let record = record.unwrap_or(initial);
                // The measurements are in the request from the start; the
                // wait below does not block on this write.
                tokio::spawn(async move { parts.persist(id, &record).await });
            },
        )
        .await
        .map_err(HandoffWaitError::Router)
    }
}

/// What `ah browser real-sites sign-in` prints to its stderr once its
/// request is in the store ([`HandoffContext::announce_to_terminal`]): the
/// inbox request's id, until when it is open, how to list it, the daemon's
/// route to its view (`daemon_view`, when the command registered with a
/// running daemon, [`TerminalViewHost`]; the WebUI inbox opens the same
/// route) and the remote view's own loopback address.
///
/// The address carries the view's token, the handoff's secret
/// (Browser-Command.md § Handing the page to a person). It goes only to the
/// terminal of the person's own command: the sign-in refuses to run inside
/// an agent session, and an unsandboxed process of the same user could
/// read the same address from the store. It is never logged.
pub(crate) fn raised_announcement(
    id: uuid::Uuid,
    params: &HandoffParams,
    daemon_view: Option<&str>,
    now: DateTime<Utc>,
) -> String {
    let mut text = format!(
        "ah browser: waiting for a person: inbox request {id} ({}: {})",
        params.kind.as_extras_str(),
        params.title
    );
    if let Some(secs) = params.expires_in_secs {
        let until = now + chrono::Duration::seconds(i64::from(secs));
        text.push_str(&format!(
            ", open until {} ({} min)",
            until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            secs.div_ceil(60)
        ));
    }
    text.push('\n');
    text.push_str("  list it:     ah inbox list --kind browser_handoff\n");
    match daemon_view {
        Some(route) => text.push_str(&format!(
            "  open it:     the inbox's Open (signed in), or {route}\n"
        )),
        None => text.push_str(
            "  open it:     no daemon serves this view: use the remote view's address below\n",
        ),
    }
    if let Some(view) = params.visual_handoff_url.as_deref() {
        text.push_str(&format!("  remote view: {view}\n"));
        if let Some(port) = url::Url::parse(view).ok().and_then(|url| url.port()) {
            text.push_str(&format!(
                "               on this machine; from another, forward the port first \
                 (ssh -L {port}:127.0.0.1:{port} <this machine>)\n"
            ));
        }
        text.push_str(
            "  the view's address is this request's secret: whoever opens it answers as you\n",
        );
    }
    text
}

#[derive(Debug, thiserror::Error)]
enum HandoffWaitError {
    #[error("{0:#}")]
    Store(anyhow::Error),
    /// The session's handoff bound was reached; nothing was raised.
    #[error(transparent)]
    RateLimited(ah_notification_routing::session_handoff::SessionHandoffQuotaExceeded),
    #[error(transparent)]
    Router(RouterError),
    #[error(
        "the request was answered without the person's credential ({0}); the answer is not taken for the person's"
    )]
    NotThePerson(ah_notification_routing::PersonAnswerError),
}

/// The lock file, beside the notification store, that serializes a session's
/// handoff bound check with its insert ([`BrokerParts::reserve_session_handoff`]).
const SESSION_HANDOFF_LOCK_FILE: &str = "browser-handoff-quota.lock";

/// The path segment of a remote view's URL that precedes its token
/// (`http://127.0.0.1:<port>/handoff/<64 hex>`, `remote-view.ts`).
const VIEW_TOKEN_PATH: &str = "/handoff/";
/// What a view token reads as in logs.
const REDACTED_VIEW_TOKEN: &str = "<redacted>";

/// `text` with every remote-view token replaced by `<redacted>`: the run of
/// hex digits after each `/handoff/`. The token is the secret a person's
/// answer to a handoff is bound to, so no log line may carry it; the lines
/// the Electron host writes (its JSON-RPC requests carry the view's URL) are
/// passed through this before they are traced.
pub(crate) fn redact_view_tokens(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(VIEW_TOKEN_PATH) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(VIEW_TOKEN_PATH) {
        let (head, tail) = rest.split_at(at + VIEW_TOKEN_PATH.len());
        out.push_str(head);
        let token_len = tail.bytes().take_while(u8::is_ascii_hexdigit).count();
        if token_len > 0 {
            out.push_str(REDACTED_VIEW_TOKEN);
        }
        rest = &tail[token_len..];
    }
    out.push_str(rest);
    std::borrow::Cow::Owned(out)
}

fn rpc_result(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

pub(crate) fn rpc_error(id: Value, code: i64, message: &str, data_code: Option<&str>) -> Value {
    let mut error = json!({ "code": code, "message": message });
    if let Some(data_code) = data_code {
        error["data"] = json!({ "code": data_code });
    }
    json!({ "jsonrpc": "2.0", "id": id, "error": error })
}

impl crate::cloud_coding::HostCallHandler for HandoffBroker {
    fn on_host_request(&self, id: Value, method: &str, params: Value) -> Option<Value> {
        HandoffBroker::on_host_request(self, id, method, params)
    }

    fn on_host_notification(&self, method: &str, params: &Value) {
        HandoffBroker::on_host_notification(self, method, params);
    }

    fn take_responses(&self) -> Vec<Value> {
        HandoffBroker::take_responses(self)
    }
}

// ---------------------------------------------------------------------------
// Reading the measurements back: `ah browser handoffs list|export`
// ---------------------------------------------------------------------------

/// Filters of `ah browser handoffs list|export`.
#[derive(Debug, Clone, Default)]
pub(crate) struct HandoffQuery {
    pub site: Option<String>,
    pub since: Option<DateTime<Utc>>,
    pub limit: u32,
}

/// The recorded handoffs, newest first: inside a session, the handoffs the
/// daemon's browser host raised for the session, from the daemon; outside
/// one, every handoff in the store.
pub(crate) async fn load_handoffs_from_env(query: &HandoffQuery) -> Result<Vec<HandoffRecord>> {
    let Some(client) = crate::browser_session::SessionBrowserClient::from_env()? else {
        return load_handoffs(&handoff_database_path()?, &handoff_org_id(), query).await;
    };
    let site = query.site.as_deref().map(|s| s.trim_end_matches('.').to_ascii_lowercase());
    Ok(client
        .list_handoffs(query.since, query.limit)
        .await?
        .into_iter()
        .filter_map(|value| serde_json::from_value::<HandoffRecord>(value).ok())
        .filter(|record| site.as_deref().is_none_or(|site| record.site == site))
        .collect())
}

/// The recorded handoffs, newest first, read from the notification store at
/// `database`.
pub(crate) async fn load_handoffs(
    database: &std::path::Path,
    org_id: &str,
    query: &HandoffQuery,
) -> Result<Vec<HandoffRecord>> {
    if !database.exists() {
        return Ok(Vec::new());
    }
    let store = open_store(database).await?;
    let filters = ah_notification_routing::ListNotificationsFilters {
        since: query.since,
        until: None,
        state: None,
        open_only: false,
        kind: Some(ah_notification_routing::NotificationKindMatcher::AnyOf(
            ah_notification_routing::session_handoff::HANDOFF_KINDS.to_vec(),
        )),
        // The site is a `payload.extras` key the store cannot select on, so
        // read a wider page of handoff rows and apply `limit` after the site
        // filter: otherwise newer handoffs of other sites would use it up.
        limit: Some(if query.site.is_some() {
            ah_notification_routing::session_handoff::MAX_LIST_SCAN_ROWS.max(query.limit)
        } else {
            query.limit
        }),
        any_session_of_reference: false,
    };
    let notifications = store
        .list_notifications(org_id, &handoff_recipient(org_id), &filters)
        .await
        .context("listing the handoff requests")?;
    let site = query.site.as_deref().map(|s| s.trim_end_matches('.').to_ascii_lowercase());
    Ok(notifications
        .into_iter()
        .filter_map(|notification| {
            let value = notification.payload.extras.get(HANDOFF_EXTRAS_KEY)?.clone();
            serde_json::from_value::<HandoffRecord>(value).ok()
        })
        .filter(|record| site.as_deref().is_none_or(|site| record.site == site))
        .take(usize::try_from(query.limit).unwrap_or(usize::MAX))
        .collect())
}

/// Per-site totals of `records`.
pub(crate) fn site_summaries(records: &[HandoffRecord]) -> Vec<Value> {
    let mut sites: std::collections::BTreeMap<&str, Vec<&HandoffRecord>> =
        std::collections::BTreeMap::new();
    for record in records {
        sites.entry(record.site.as_str()).or_default().push(record);
    }
    sites
        .into_iter()
        .map(|(site, rows)| {
            let takeovers: Vec<f64> =
                rows.iter().filter_map(|r| r.challenge_to_takeover_secs).collect();
            let person_minutes: f64 = rows.iter().filter_map(|r| r.person_minutes()).sum();
            let completed = rows.iter().filter(|r| r.completed == Some(true)).count();
            json!({
                "site": site,
                "handoffs": rows.len(),
                "completed": completed,
                "mean_challenge_to_takeover_secs": if takeovers.is_empty() {
                    Value::Null
                } else {
                    json!(takeovers.iter().sum::<f64>() / takeovers.len() as f64)
                },
                "person_minutes_total": person_minutes,
            })
        })
        .collect()
}

/// The CSV columns of `ah browser handoffs export --format csv`.
pub(crate) const CSV_COLUMNS: &[&str] = &[
    "handoff_id",
    "notification_id",
    "site",
    "kind",
    "profile",
    "challenge_raised_at",
    "taken_over_at",
    "takeover_via",
    "finished_at",
    "outcome",
    "completed",
    "completion_source",
    "challenge_to_takeover_secs",
    "person_secs",
    "person_minutes",
    "page_url",
];

/// RFC 4180 CSV (<https://www.rfc-editor.org/rfc/rfc4180>) of `records`,
/// CRLF line ends, fields quoted when they hold a comma, quote or newline.
/// A field starting with `=`, `+`, `-`, `@`, a tab or a carriage return is
/// prefixed with `'` so a spreadsheet does not evaluate a site name or URL as
/// a formula (OWASP, <https://owasp.org/www-community/attacks/CSV_Injection>).
pub(crate) fn handoffs_csv(records: &[HandoffRecord]) -> String {
    fn field(raw: &str) -> String {
        let raw = if raw.starts_with(['=', '+', '-', '@', '\t', '\r']) {
            format!("'{raw}")
        } else {
            raw.to_string()
        };
        if raw.contains([',', '"', '\n', '\r']) {
            format!("\"{}\"", raw.replace('"', "\"\""))
        } else {
            raw
        }
    }
    let time = |at: Option<DateTime<Utc>>| at.map(|at| at.to_rfc3339()).unwrap_or_default();
    let number = |n: Option<f64>| n.map(|n| format!("{n:.3}")).unwrap_or_default();
    let mut out = CSV_COLUMNS.join(",");
    out.push_str("\r\n");
    for r in records {
        let row = [
            field(&r.handoff_id),
            field(r.notification_id.as_deref().unwrap_or_default()),
            field(&r.site),
            field(&r.kind),
            field(&r.profile),
            r.challenge_raised_at.to_rfc3339(),
            time(r.taken_over_at),
            field(r.takeover_via.as_deref().unwrap_or_default()),
            time(r.finished_at),
            r.outcome.as_str().to_string(),
            r.completed.map(|c| c.to_string()).unwrap_or_default(),
            field(r.completion_source.as_deref().unwrap_or_default()),
            number(r.challenge_to_takeover_secs),
            number(r.person_secs),
            number(r.person_minutes()),
            field(&r.page_url),
        ];
        out.push_str(&row.join(","));
        out.push_str("\r\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(extra: Value) -> Value {
        let mut base = json!({
            "handoffId": "hra-1",
            "kind": "captcha",
            "title": "Solve the challenge",
            "visualHandoffUrl": "http://127.0.0.1:1/handoff/t",
            "pageUrl": "http://Shop.Localhost:8080/item?token=secret#frag",
        });
        for (key, value) in extra.as_object().unwrap() {
            base[key] = value.clone();
        }
        base
    }

    fn context(tmp: &tempfile::TempDir) -> HandoffContext {
        HandoffContext {
            instance_id: "b-test".to_string(),
            profile: "fixture".to_string(),
            channel: HandoffChannel::Store(tmp.path().join("daemon.sqlite")),
            org_id: "org-test".to_string(),
            agent_session_id: None,
            raised_for_session: None,
            site_policy: None,
            announce_to_terminal: false,
            terminal_host: None,
        }
    }

    /// What the sign-in prints once its request is raised: the request's
    /// id, its kind and title, until when it is open, how to list it and the
    /// view's address with the port to forward.
    #[test]
    fn the_sign_in_announcement_names_the_request_and_the_view() {
        let parsed = HandoffParams::parse(&params(json!({
            "kind": "login_expired",
            "title": "Sign in for the real-site suite",
            "expires_in_secs": 1770,
            "visualHandoffUrl": "http://127.0.0.1:5123/handoff/abc123",
        })))
        .expect("valid");
        let id = uuid::Uuid::now_v7();
        let now = DateTime::parse_from_rfc3339("2026-11-17T13:20:00Z").unwrap().to_utc();
        let text = raised_announcement(id, &parsed, None, now);
        assert!(
            text.starts_with(&format!(
                "ah browser: waiting for a person: inbox request {id} \
                 (login_expired: Sign in for the real-site suite), \
                 open until 2026-11-17T13:49:30Z (30 min)\n"
            )),
            "{text}"
        );
        assert!(
            text.contains("ah inbox list --kind browser_handoff\n"),
            "{text}"
        );
        assert!(
            text.contains("remote view: http://127.0.0.1:5123/handoff/abc123\n"),
            "{text}"
        );
        assert!(text.contains("ssh -L 5123:127.0.0.1:5123"), "{text}");
        assert!(
            text.contains("  open it:     no daemon serves this view"),
            "{text}"
        );
        let route = format!("http://127.0.0.1:9/api/v1/notifications/{id}/remote-view");
        let text = raised_announcement(id, &parsed, Some(&route), now);
        assert!(
            text.contains(&format!(
                "  open it:     the inbox's Open (signed in), or {route}\n"
            )),
            "{text}"
        );
        // Without an expiry the request is open until the run ends.
        let open = HandoffParams::parse(&params(json!({}))).expect("valid");
        let text = raised_announcement(id, &open, None, now);
        assert!(
            text.lines().next().is_some_and(|l| !l.contains("open until")),
            "{text}"
        );
    }

    #[test]
    fn view_tokens_are_redacted_from_log_lines() {
        let token = "0123456789abcdef".repeat(4);
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":"host-1","method":"requestHumanAttention","params":{{"visualHandoffUrl":"http://127.0.0.1:5123/handoff/{token}","pageUrl":"http://shop.localhost/handoff/"}}}}"#
        );
        let redacted = redact_view_tokens(&line);
        assert!(!redacted.contains(&token), "{redacted}");
        assert!(
            redacted.contains("http://127.0.0.1:5123/handoff/<redacted>"),
            "{redacted}"
        );
        // A `/handoff/` with no token after it is left as it is.
        assert!(
            redacted.contains("http://shop.localhost/handoff/\""),
            "{redacted}"
        );
        let ws = format!("GET /handoff/{token}/ws twice /handoff/{token}");
        assert_eq!(
            redact_view_tokens(&ws),
            "GET /handoff/<redacted>/ws twice /handoff/<redacted>"
        );
        assert!(matches!(
            redact_view_tokens("no secret here"),
            std::borrow::Cow::Borrowed(_)
        ));
    }

    #[test]
    fn params_parse_and_validate() {
        let parsed = HandoffParams::parse(&params(json!({}))).expect("valid");
        assert_eq!(parsed.kind, AttentionKind::Captcha);
        assert_eq!(parsed.urgency, Urgency::High);
        assert!(!parsed.expect_response);
        for bad in [
            json!({ "kind": "account_flagged" }),
            json!({ "title": "  " }),
            json!({ "expires_in_secs": 0 }),
            json!({ "expires_in_secs": "10" }),
            json!({ "urgency": "urgent" }),
            json!({ "body_format": "rtf" }),
            json!({ "expect_response": "yes" }),
            json!({ "response_schema": "string" }),
            json!({ "handoffId": "" }),
            json!({ "visualHandoffUrl": null }),
            json!({ "visualHandoffUrl": "" }),
            json!({ "visualHandoffUrl": "not a url" }),
        ] {
            assert!(
                HandoffParams::parse(&params(bad.clone())).is_err(),
                "{bad} must be refused"
            );
        }
    }

    #[test]
    fn page_site_strips_query_fragment_and_credentials() {
        let (site, url) = page_site(Some("http://user:pw@Shop.Localhost.:8080/a/b?token=x#f"));
        assert_eq!(site, "shop.localhost");
        assert_eq!(url, "http://shop.localhost.:8080/a/b");
        assert_eq!(page_site(None), (String::new(), String::new()));
        assert_eq!(page_site(Some("not a url")), (String::new(), String::new()));
    }

    #[test]
    fn response_payloads_map_to_outcomes() {
        let selection = |id: &str| ResponsePayload::Selection {
            choice_id: id.to_string(),
        };
        assert_eq!(
            outcome_of_response(&selection("done")),
            HandoffOutcome::Done
        );
        assert_eq!(
            outcome_of_response(&selection("decline")),
            HandoffOutcome::Declined
        );
        assert_eq!(
            outcome_of_response(&ResponsePayload::Boolean { value: false }),
            HandoffOutcome::Declined
        );
        assert_eq!(
            outcome_of_response(&ResponsePayload::Boolean { value: true }),
            HandoffOutcome::Done
        );
        assert_eq!(
            outcome_of_response(&ResponsePayload::Text {
                value: "123456".into()
            }),
            HandoffOutcome::Done
        );
        assert_eq!(
            outcome_of_response(&ResponsePayload::Acknowledge),
            HandoffOutcome::Done
        );
    }

    fn record_at(raised: DateTime<Utc>) -> HandoffRecord {
        HandoffRecord {
            schema_version: HANDOFF_RECORD_SCHEMA,
            handoff_id: "h".into(),
            notification_id: None,
            site: "shop.localhost".into(),
            page_url: "http://shop.localhost/".into(),
            kind: "captcha".into(),
            title: "t".into(),
            profile: "p".into(),
            instance_id: "b".into(),
            challenge_raised_at: raised,
            taken_over_at: None,
            takeover_via: None,
            finished_at: None,
            outcome: HandoffOutcome::Pending,
            completed: None,
            completion_source: None,
            completion_detail: None,
            challenge_to_takeover_secs: None,
            person_secs: None,
            agent_session_id: None,
            answer_refused: None,
        }
    }

    #[test]
    fn timings_follow_takeover_and_finish() {
        let raised = Utc::now();
        let mut record = record_at(raised);
        record.mark_taken_over(raised + chrono::Duration::seconds(30), "remote_view");
        // A later attach does not move the takeover.
        record.mark_taken_over(raised + chrono::Duration::seconds(90), "remote_view");
        record.finish(
            HandoffOutcome::Done,
            Some(raised + chrono::Duration::seconds(150)),
        );
        assert_eq!(record.challenge_to_takeover_secs, Some(30.0));
        assert_eq!(record.person_secs, Some(120.0));
        assert_eq!(record.person_minutes(), Some(2.0));
        assert_eq!(record.takeover_via.as_deref(), Some("remote_view"));
        record.settle_completion(true);
        assert_eq!(record.completed, Some(true));
        assert_eq!(record.completion_source.as_deref(), Some("run"));
        assert_eq!(record.to_json()["person_minutes"], 2.0);
    }

    #[test]
    fn an_answer_without_the_view_is_the_takeover() {
        let raised = Utc::now();
        let mut record = record_at(raised);
        record.finish(
            HandoffOutcome::Done,
            Some(raised + chrono::Duration::seconds(45)),
        );
        assert_eq!(record.challenge_to_takeover_secs, Some(45.0));
        assert_eq!(record.person_secs, Some(0.0));
        assert_eq!(record.takeover_via.as_deref(), Some("response"));
    }

    #[test]
    fn completion_is_false_unless_the_person_finished() {
        for outcome in [
            HandoffOutcome::Declined,
            HandoffOutcome::Timeout,
            HandoffOutcome::Cancelled,
            HandoffOutcome::Failed,
        ] {
            let mut record = record_at(Utc::now());
            record.finish(outcome, Some(Utc::now()));
            record.settle_completion(true);
            assert_eq!(record.completed, Some(false), "{outcome:?}");
        }
        // The script's own report wins over the run's.
        let mut record = record_at(Utc::now());
        record.finish(HandoffOutcome::Done, Some(Utc::now()));
        record.completed = Some(false);
        record.completion_source = Some("script".into());
        record.settle_completion(true);
        assert_eq!(record.completed, Some(false));
        assert_eq!(record.completion_source.as_deref(), Some("script"));
    }

    #[test]
    fn csv_quotes_and_defuses_formulas() {
        let mut record = record_at(Utc::now());
        record.page_url = "=HYPERLINK(\"x\")".into();
        record.site = "a,b".into();
        let csv = handoffs_csv(&[record]);
        let mut lines = csv.split("\r\n");
        assert_eq!(lines.next().unwrap(), CSV_COLUMNS.join(","));
        let row = lines.next().unwrap();
        assert!(row.contains("\"a,b\""), "{row}");
        assert!(row.ends_with("\"'=HYPERLINK(\"\"x\"\")\""), "{row}");
    }

    /// OWASP's list of formula triggers includes a leading tab and carriage
    /// return, which some spreadsheets strip before evaluating the rest.
    #[test]
    fn csv_defuses_tab_and_carriage_return_led_formulas() {
        for (site, expected) in [
            ("\t=1+1", "'\t=1+1"),
            ("\r=1+1", "\"'\r=1+1\""),
            ("-2+3", "'-2+3"),
            ("@SUM(A1)", "'@SUM(A1)"),
        ] {
            let mut record = record_at(Utc::now());
            record.site = site.into();
            let csv = handoffs_csv(&[record]);
            let row = csv.split_once("\r\n").expect("header").1;
            let site_field = row
                .strip_prefix("h,,")
                .unwrap_or_else(|| panic!("row starts with the id: {row:?}"));
            assert!(
                site_field.starts_with(expected),
                "{site:?} must become {expected:?}: {row:?}"
            );
        }
    }

    #[test]
    fn invalid_request_is_answered_at_once() {
        let tmp = tempfile::tempdir().unwrap();
        let broker = HandoffBroker::new(context(&tmp));
        let reply = broker
            .on_host_request(
                json!("x"),
                HOST_REQUEST_HUMAN_ATTENTION,
                json!({ "kind": "x" }),
            )
            .expect("immediate");
        assert_eq!(reply["error"]["data"]["code"], "INVALID_ARGUMENT");
        let unknown =
            broker.on_host_request(json!(2), "somethingElse", json!({})).expect("immediate");
        assert_eq!(unknown["error"]["code"], -32601);
        assert!(broker.finalize(true).is_empty());
    }

    /// Drive the broker from the host's side: request, a view attach, the
    /// view's Done, the script's outcome report, then finalize. The
    /// notification store is a real one in a temp directory.
    #[test]
    #[serial_test::serial(env)]
    fn broker_round_trip_records_timings_in_the_request() {
        let _env = crate::test_env::EnvSnapshot::take();
        // The broker pauses the browser instance's idle reaper in the
        // per-user browser registry (`%LOCALAPPDATA%\agent-harbor\browser-entities`
        // on Windows): this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let tmp = tempfile::tempdir().unwrap();
        let broker = HandoffBroker::new(context(&tmp));
        assert!(
            broker
                .on_host_request(
                    json!("hra-1"),
                    HOST_REQUEST_HUMAN_ATTENTION,
                    params(json!({ "expect_response": true }))
                )
                .is_none()
        );
        let wait_for = |what: &str, f: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + Duration::from_secs(20);
            while !f() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for {what}"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        wait_for("the notification", &|| {
            broker.lock().handoffs[0].notification_id.is_some()
        });
        broker.on_host_notification(
            HANDOFF_EVENT,
            &json!({ "handoffId": "hra-1", "event": "attached" }),
        );
        broker.on_host_notification(
            HANDOFF_EVENT,
            &json!({ "handoffId": "hra-1", "event": "done" }),
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let replies = loop {
            let replies = broker.take_responses();
            if !replies.is_empty() {
                break replies;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for the reply"
            );
            std::thread::sleep(Duration::from_millis(20));
        };
        let reply = &replies[0];
        assert_eq!(reply["id"], "hra-1");
        assert_eq!(reply["result"]["outcome"], "done");
        assert_eq!(reply["result"]["response"]["kind"], "selection");
        broker.on_host_notification(
            HANDOFF_OUTCOME,
            &json!({ "handoffId": "hra-1", "completed": true, "detail": "signed in" }),
        );
        let records = broker.finalize(false);
        assert_eq!(records.len(), 1);
        let record = &records[0];
        assert_eq!(record.outcome, HandoffOutcome::Done);
        assert_eq!(
            record.completed,
            Some(true),
            "the script's report wins over the run"
        );
        assert_eq!(record.site, "shop.localhost");
        assert_eq!(record.page_url, "http://shop.localhost:8080/item");
        assert!(record.challenge_to_takeover_secs.is_some());
        assert!(record.person_secs.is_some());

        // The same measurements are in the request, and the export reads them.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let loaded = rt
            .block_on(load_handoffs(
                &tmp.path().join("daemon.sqlite"),
                "org-test",
                &HandoffQuery {
                    limit: 100,
                    ..HandoffQuery::default()
                },
            ))
            .expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].completed, Some(true));
        assert_eq!(loaded[0].takeover_via.as_deref(), Some("remote_view"));
        assert_eq!(loaded[0].completion_detail.as_deref(), Some("signed in"));
        let summary = site_summaries(&loaded);
        assert_eq!(summary[0]["site"], "shop.localhost");
        assert_eq!(summary[0]["completed"], 1);

        // The view's answer was recorded as the person's, through the view,
        // and the view's URL (its token) left the store with the handoff.
        let row = rt.block_on(async {
            let store = open_store(&tmp.path().join("daemon.sqlite")).await.unwrap();
            let id = uuid::Uuid::parse_str(loaded[0].notification_id.as_deref().unwrap()).unwrap();
            store.get_notification("org-test", id).await.unwrap().unwrap()
        });
        assert_eq!(row.payload.extras["answer_by"], "person");
        assert_eq!(row.payload.extras["person_answer"]["via"], "remote_view");
        assert!(
            row.payload.extras.get("visual_handoff_url").is_none(),
            "the view URL must not outlive the handoff: {}",
            row.payload.extras
        );
    }

    /// An agent-side answer is not the person's: an ordinary answer through
    /// the notification library is refused and the request stays open; a row
    /// forged straight into the store (no proof bound to the view URL) ends
    /// the handoff `failed` with the refusal recorded, never `done`.
    #[test]
    #[serial_test::serial(env)]
    fn an_answer_without_the_persons_proof_is_not_theirs() {
        let _env = crate::test_env::EnvSnapshot::take();
        // The broker pauses the browser instance's idle reaper in the
        // per-user browser registry (`%LOCALAPPDATA%\agent-harbor\browser-entities`
        // on Windows): this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let tmp = tempfile::tempdir().unwrap();
        let broker = HandoffBroker::new(context(&tmp));
        assert!(
            broker
                .on_host_request(json!(3), HOST_REQUEST_HUMAN_ATTENTION, params(json!({})))
                .is_none()
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while broker.lock().handoffs[0].notification_id.is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let id = broker.lock().handoffs[0].notification_id.unwrap();
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let store = open_store(&tmp.path().join("daemon.sqlite")).await.unwrap();
            let refused = ah_notification_routing::record_response(
                &store,
                &SinkRegistry::new(),
                "org-test",
                id,
                ResponsePayload::Selection {
                    choice_id: "done".to_string(),
                },
                None,
            )
            .await;
            assert!(
                matches!(refused, Err(RouterError::PersonAnswerRequired(_))),
                "{refused:?}"
            );
        });
        std::thread::sleep(Duration::from_millis(600));
        assert!(
            broker.take_responses().is_empty(),
            "the refused answer resumed the script"
        );
        // Forge the answer below the library.
        rt.block_on(async {
            let store = open_store(&tmp.path().join("daemon.sqlite")).await.unwrap();
            let deliveries = store.list_deliveries(id).await.unwrap();
            store
                .update_delivery_state(
                    deliveries[0].id,
                    ah_notification_routing::DeliveryState::Responded,
                    Some(&ResponsePayload::Selection {
                        choice_id: "done".to_string(),
                    }),
                )
                .await
                .unwrap();
            store
                .update_notification_state(
                    "org-test",
                    id,
                    ah_notification_routing::NotificationState::Completed,
                )
                .await
                .unwrap();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let replies = loop {
            let replies = broker.take_responses();
            if !replies.is_empty() {
                break replies;
            }
            assert!(std::time::Instant::now() < deadline, "no reply");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(
            replies[0]["error"]["data"]["code"], "HANDOFF_UNAVAILABLE",
            "{}",
            replies[0]
        );
        assert_eq!(replies[0]["error"]["data"]["handoff"]["outcome"], "failed");
        assert!(
            replies[0]["error"]["data"]["handoff"]["answer_refused"]
                .as_str()
                .is_some_and(|reason| reason.contains("proof")),
            "{}",
            replies[0]
        );
        let records = broker.finalize(true);
        assert_eq!(records[0].outcome, HandoffOutcome::Failed);
        assert_eq!(records[0].completed, Some(false));
        assert!(records[0].taken_over_at.is_none(), "nobody took over");
    }

    #[test]
    #[serial_test::serial(env)]
    fn an_unfinished_handoff_is_withdrawn_at_the_end_of_the_run() {
        let _env = crate::test_env::EnvSnapshot::take();
        // The broker pauses the browser instance's idle reaper in the
        // per-user browser registry (`%LOCALAPPDATA%\agent-harbor\browser-entities`
        // on Windows): this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        let tmp = tempfile::tempdir().unwrap();
        let broker = HandoffBroker::new(context(&tmp));
        assert!(
            broker
                .on_host_request(json!(7), HOST_REQUEST_HUMAN_ATTENTION, params(json!({})))
                .is_none()
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while broker.lock().handoffs[0].notification_id.is_none() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        let id = broker.lock().handoffs[0].notification_id.unwrap();
        let records = broker.finalize(true);
        assert_eq!(records[0].outcome, HandoffOutcome::Cancelled);
        assert_eq!(records[0].completed, Some(false));
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let state = rt.block_on(async {
            let store = open_store(&tmp.path().join("daemon.sqlite")).await.unwrap();
            store.get_notification("org-test", id).await.unwrap().unwrap().state
        });
        assert_eq!(state, ah_notification_routing::NotificationState::Retracted);
        // A person who answers the withdrawn request afterwards is refused
        // (the REST handler's 409), and the request stays withdrawn rather
        // than turning `Completed`.
        let (late_answer, state, deliveries) = rt.block_on(async {
            let store = open_store(&tmp.path().join("daemon.sqlite")).await.unwrap();
            let answer = ah_notification_routing::record_response(
                &store,
                &SinkRegistry::new(),
                "org-test",
                id,
                ResponsePayload::Selection {
                    choice_id: "done".to_string(),
                },
                None,
            )
            .await
            .expect("record_response");
            let state = store.get_notification("org-test", id).await.unwrap().unwrap().state;
            let deliveries: Vec<_> =
                store.list_deliveries(id).await.unwrap().into_iter().map(|d| d.state).collect();
            (answer, state, deliveries)
        });
        assert!(late_answer.is_none(), "a late answer must be refused");
        assert_eq!(state, ah_notification_routing::NotificationState::Retracted);
        assert!(!deliveries.is_empty());
        assert!(
            deliveries
                .iter()
                .all(|d| *d == ah_notification_routing::DeliveryState::Superseded),
            "the inbox item is withdrawn with the request: {deliveries:?}"
        );
        // A request after the run ended is refused.
        let late = broker.on_host_request(
            json!(8),
            HOST_REQUEST_HUMAN_ATTENTION,
            params(json!({ "handoffId": "hra-2" })),
        );
        assert!(late.is_some());
    }

    /// A row in the store addressed as a handoff is: to the `operator` role,
    /// with `extras` as given.
    async fn insert_row(
        store: &NotificationStore,
        kind: ah_notification_routing::NotificationKind,
        extras: Value,
    ) -> ah_notification_routing::Notification {
        store
            .create_notification(
                "org-test",
                &ah_notification_routing::NewNotification {
                    recipient: handoff_recipient("org-test"),
                    kind,
                    urgency: Urgency::High,
                    source: ah_notification_routing::NotificationSource::Infrastructure {
                        component: "tests".to_string(),
                    },
                    trust: ah_notification_routing::Trust::Substrate,
                    payload: ah_notification_routing::NotificationPayload {
                        title: "row".to_string(),
                        body: None,
                        body_format: ContentFormat::Text,
                        attachments: vec![],
                        extras,
                    },
                    expect_response: true,
                    response_schema: None,
                    expires_at: None,
                    correlation_id: None,
                    idempotency_key: None,
                },
            )
            .await
            .expect("insert")
    }

    fn stored_record(handoff_id: &str, site: &str) -> Value {
        let mut record = record_at(Utc::now());
        record.handoff_id = handoff_id.to_string();
        record.site = site.to_string();
        json!({ HANDOFF_EXTRAS_KEY: record.to_json() })
    }

    /// Regression: `ah browser handoffs list` read `limit` rows of the role
    /// and only then kept the handoff kinds and the `--site`, so newer
    /// notifications of other kinds, or other sites' handoffs, hid the ones
    /// asked for.
    #[test]
    fn handoff_listing_applies_its_limit_after_the_kind_and_site_filters() {
        let tmp = tempfile::tempdir().unwrap();
        let database = tmp.path().join("daemon.sqlite");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let store = open_store(&database).await.unwrap();
            insert_row(
                &store,
                ah_notification_routing::NotificationKind::AutomationCaptcha,
                stored_record("hra-a", "a.localhost"),
            )
            .await;
            for n in 0..3 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                insert_row(
                    &store,
                    ah_notification_routing::NotificationKind::AutomationCaptcha,
                    stored_record(&format!("hra-b{n}"), "b.localhost"),
                )
                .await;
            }
            for _ in 0..5 {
                tokio::time::sleep(Duration::from_millis(2)).await;
                insert_row(
                    &store,
                    ah_notification_routing::NotificationKind::TaskCompletion,
                    json!({}),
                )
                .await;
            }
        });
        let list = |site: Option<&str>, limit: u32| {
            rt.block_on(load_handoffs(
                &database,
                "org-test",
                &HandoffQuery {
                    site: site.map(str::to_string),
                    since: None,
                    limit,
                },
            ))
            .expect("load")
            .into_iter()
            .map(|record| record.handoff_id)
            .collect::<Vec<_>>()
        };
        assert_eq!(list(None, 2), vec!["hra-b2", "hra-b1"]);
        assert_eq!(list(Some("a.localhost"), 1), vec!["hra-a"]);
        assert_eq!(list(Some("b.localhost"), 2), vec!["hra-b2", "hra-b1"]);
    }

    /// A session cannot flood the person's inbox: past its bound of open
    /// handoffs the broker raises nothing, the script's call rejects with
    /// `HANDOFF_RATE_LIMITED` and a message naming the bound, and the run
    /// records the refused handoff as failed.
    #[test]
    #[serial_test::serial(env)]
    fn a_sessions_handoffs_past_its_bound_are_refused_and_not_raised() {
        let _env = crate::test_env::EnvSnapshot::take();
        // The broker pauses the browser instance's idle reaper in the
        // per-user browser registry (`%LOCALAPPDATA%\agent-harbor\browser-entities`
        // on Windows): this test's own.
        let _profile = crate::test_env::TestUserProfile::enter();
        use ah_notification_routing::session_handoff::{
            MAX_OPEN_HANDOFFS_PER_SESSION, RAISED_BY_SESSION_EXTRAS_KEY,
        };
        let tmp = tempfile::tempdir().unwrap();
        let database = tmp.path().join("daemon.sqlite");
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let store = open_store(&database).await.unwrap();
            for n in 0..MAX_OPEN_HANDOFFS_PER_SESSION {
                let mut extras = stored_record(&format!("old-{n}"), "a.localhost");
                extras[RAISED_BY_SESSION_EXTRAS_KEY] = json!("session-1");
                insert_row(
                    &store,
                    ah_notification_routing::NotificationKind::AutomationCaptcha,
                    extras,
                )
                .await;
            }
        });
        let count_rows = || {
            rt.block_on(async {
                let store = open_store(&database).await.unwrap();
                store
                    .list_notifications(
                        "org-test",
                        &handoff_recipient("org-test"),
                        &ah_notification_routing::ListNotificationsFilters::default(),
                    )
                    .await
                    .unwrap()
                    .len()
            })
        };
        assert_eq!(count_rows(), MAX_OPEN_HANDOFFS_PER_SESSION);

        let mut session_context = context(&tmp);
        session_context.agent_session_id = Some("session-1".to_string());
        session_context.raised_for_session = Some("session-1".to_string());
        let broker = HandoffBroker::new(session_context);
        assert!(
            broker
                .on_host_request(json!(9), HOST_REQUEST_HUMAN_ATTENTION, params(json!({})))
                .is_none()
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let replies = loop {
            let replies = broker.take_responses();
            if !replies.is_empty() {
                break replies;
            }
            assert!(std::time::Instant::now() < deadline, "no reply");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(replies[0]["id"], 9);
        assert_eq!(
            replies[0]["error"]["data"]["code"], "HANDOFF_RATE_LIMITED",
            "{}",
            replies[0]
        );
        let message = replies[0]["error"]["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("not raised") && message.contains("open handoff requests"),
            "{message}"
        );
        assert_eq!(
            count_rows(),
            MAX_OPEN_HANDOFFS_PER_SESSION,
            "a refused handoff must not reach the inbox"
        );
        let records = broker.finalize(true);
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, HandoffOutcome::Failed);
        assert_eq!(records[0].completed, Some(false));

        // Another session of the same daemon is not bounded by this one's.
        let mut other = context(&tmp);
        other.agent_session_id = Some("session-2".to_string());
        other.raised_for_session = Some("session-2".to_string());
        let broker = HandoffBroker::new(other);
        assert!(
            broker
                .on_host_request(json!(10), HOST_REQUEST_HUMAN_ATTENTION, params(json!({})))
                .is_none()
        );
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while broker.lock().handoffs[0].notification_id.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "session-2's handoff was not raised"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let records = broker.finalize(true);
        assert_eq!(records[0].outcome, HandoffOutcome::Cancelled);
    }
}
