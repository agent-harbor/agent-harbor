// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah acp agent claude-web`: Claude Code for web sessions as an ACP agent
//! (CLD-AREQ20; `specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design: cloud
//! sessions as an ACP agent (CLD-M13)").
//!
//! The adapter is an ACP agent on stdin/stdout. Every ACP client (`ah acp
//! client`, an access point's `--acp-agent-cmd`, an editor) drives a cloud
//! session through it the way it drives a local agent:
//!
//! * `session/new` chooses the account (a label, or `auto` through the
//!   depletion policy) and checks its preflight gate for the repositories;
//! * the first `session/prompt` launches the cloud session with that text
//!   through this host's launcher ([`super::launch::Launcher`]); a later one
//!   posts one user event;
//! * each turn follows the session's events and maps them to
//!   `session/update`s ([`ah_provider_acp::claude_web`]); a pending
//!   `can_use_tool` request becomes `session/request_permission`, answered
//!   under the `[cloud.approval]` policy as `ah cloud approve` answers
//!   ([`super::watch::answer_approval`]);
//! * `session/load` attaches to a cloud session by id and replays it;
//! * `session/cancel` asks the worker to stop; `_ah/cloud/archive` archives.
//!
//! It reuses `ah-claude-cloud`'s client, the registry, the launcher and the
//! approval policy; it holds no second client.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use agent_client_protocol::{
    SessionUpdate, ToolCallId, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use ah_claude_cloud::api::{Event, Session};
use ah_claude_cloud::client::validate_session_id;
use ah_claude_cloud::state::{CloudState, DerivedState, EventFacts, PendingAction};
use ah_claude_cloud::{CloudClient, CloudError, derive_state};
use ah_domain_types::cloud_account::is_account_label;
use ah_provider_acp::claude_web::{
    self, ApprovalAsk, Choice, CloudInfo, EventMapper, approval_ask, choice_of, info_update,
    permission_request, rate_limit_meta, turn_result,
};
use ah_provider_acp::{
    AgentDescription, CreatedSession, ErrorKind, LoadSessionInput, NewSessionInput,
    ProviderBackend, ProviderError, Turn, TurnEnd, harbor_meta,
};
use clap::Args;
use serde_json::{Value, json};

use super::commands::{Ctx, record_of};
use super::launch::{LaunchFailure, LaunchSpec, Launcher};
use super::watch::{Answer, allow_rule, answer_approval, host_name};

/// The default time between two reads of a running turn.
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 2_000;
/// How often an account's usage probe is read while `session/new` chooses
/// an account (as `ah cloud launch`'s default).
const PROBE_POLL: Duration = Duration::from_secs(10);
/// The queue depth a banked-reset claim is decided with when no account
/// is usable: the adapter launches one session, the one its prompt waits on.
const LAUNCH_QUEUE_DEPTH: u32 = 1;
/// A turn without a `result` event ends once the worker has been idle for
/// this many consecutive reads after it showed activity.
const IDLE_READS_TO_END: u32 = 2;
/// The extension method that archives a session.
pub const METHOD_ARCHIVE: &str = "_ah/cloud/archive";

/// `ah acp agent claude-web`.
#[derive(Args, Clone, Debug)]
pub struct ClaudeWebArgs {
    /// The account of a new session when its `session/new` names none: a
    /// label, or `auto` for the depletion policy's choice
    #[arg(long, value_name = "LABEL|auto", default_value = "auto")]
    pub account: String,
    /// The repositories of a new session when its `session/new` names none
    /// (repeatable; the first is the session's). Default: the `origin`
    /// remote of the session's working directory
    #[arg(long = "repo", value_name = "REPO")]
    pub repos: Vec<String>,
    /// The revision a new session starts from (default: the remote's
    /// default branch)
    #[arg(long, value_name = "REF")]
    pub revision: Option<String>,
    /// The batch id recorded on the sessions (default: `acp-<host>`)
    #[arg(long, value_name = "ID")]
    pub batch: Option<String>,
    /// Who the permission answers of this adapter's client are recorded as
    /// (default: `$USER@<host>`)
    #[arg(long, value_name = "NAME")]
    pub approver: Option<String>,
    /// How often a running turn reads the session, in milliseconds
    #[arg(long, value_name = "MS", default_value_t = DEFAULT_POLL_INTERVAL_MS,
          value_parser = clap::value_parser!(u64).range(50..))]
    pub poll_interval_ms: u64,
    /// A file whose text goes in front of a new session's first message and
    /// of every message posted to a loaded session (campaign rules, such as
    /// the git rules CLD-AREQ11 names); the base prompt of Agent Harbor's
    /// own agents is not sent to a cloud session
    #[arg(long, value_name = "PATH")]
    pub preamble_file: Option<std::path::PathBuf>,
}

/// The preamble of `--preamble-file`, read once at start: a file that
/// cannot be read, or holds no text, stops the adapter before it serves.
pub(crate) fn read_preamble(path: Option<&std::path::Path>) -> anyhow::Result<Option<String>> {
    let Some(path) = path else { return Ok(None) };
    let text = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("--preamble-file {}: {e}", path.display()))?;
    let text = text.trim();
    if text.is_empty() {
        anyhow::bail!("--preamble-file {} holds no text", path.display());
    }
    Ok(Some(text.to_owned()))
}

/// `text` behind `preamble`, separated by a blank line.
pub(crate) fn with_preamble(preamble: Option<&str>, text: String) -> String {
    match preamble {
        Some(preamble) => format!("{preamble}\n\n{text}"),
        None => text,
    }
}

/// Runs the adapter on stdin/stdout with `config`'s `[cloud]` settings
/// until the client closes its end.
pub async fn run_with_config(
    args: ClaudeWebArgs,
    config: &crate::config::Config,
) -> anyhow::Result<()> {
    let ctx = Ctx {
        json: false,
        service: None,
        env: ah_claude_cloud::CloudEnv::from_process(),
        access: crate::server_access::ServerAccessContext::for_config(config),
    };
    run(args, ctx).await
}

/// Runs the adapter on stdin/stdout until the client closes its end.
pub(super) async fn run(args: ClaudeWebArgs, ctx: Ctx) -> anyhow::Result<()> {
    let launcher = Launcher::open(&ctx)
        .await
        .map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?;
    let preamble = read_preamble(args.preamble_file.as_deref())?;
    let mut backend = ClaudeWeb::new(args, ctx, launcher);
    backend.preamble = preamble;
    ah_provider_acp::serve_stdio(backend).await.map_err(|e| anyhow::anyhow!(e))
}

/// One ACP session of the adapter.
struct CloudSession {
    account: String,
    repos: Vec<String>,
    revision: Option<String>,
    batch_id: String,
    task_key: String,
    issue: Option<String>,
    /// Set once the first prompt launched it, or `session/load` attached.
    cloud_id: Option<String>,
    /// The highest event sequence read, and the cursor to read on from.
    last_seq: Option<u64>,
    cursor: Option<String>,
    mapper: EventMapper,
    /// The rate-limit and control events read so far (what the state
    /// mapping reads from events; small).
    facts_events: Vec<Event>,
    /// The `can_use_tool` requests read and not yet answered.
    open_asks: Vec<ApprovalAsk>,
    /// Request ids answered (by the client, a rule, or seen answered).
    answered: HashSet<String>,
    /// The info last sent, so only changes are sent.
    last_info: Option<CloudInfo>,
    rate_limit: Option<Value>,
    /// Attached by `session/load`: every message posted to it carries the
    /// preamble.
    loaded: bool,
}

struct ClaudeWeb {
    args: ClaudeWebArgs,
    preamble: Option<String>,
    ctx: Ctx,
    launcher: Launcher,
    sessions: RefCell<HashMap<String, Rc<tokio::sync::Mutex<CloudSession>>>>,
    /// ACP id → (cloud id, account), readable while a turn holds the
    /// session (`session/cancel`, `_ah/cloud/archive`).
    cloud_ids: RefCell<HashMap<String, (String, String)>>,
}

fn cloud_error(error: &CloudError) -> ProviderError {
    let kind = match error.code() {
        "login_missing" | "login_expired" => ErrorKind::AuthRequired,
        "not_found" => ErrorKind::NotFound,
        "invalid_session_id" => ErrorKind::InvalidParams,
        _ => ErrorKind::Provider,
    };
    ProviderError::new(kind, error.code(), error.to_string())
}

fn launch_error(failure: LaunchFailure) -> ProviderError {
    let kind = match failure.code {
        "invalid_account" | "invalid_launch" => ErrorKind::InvalidParams,
        _ => ErrorKind::Provider,
    };
    ProviderError::new(kind, failure.code, failure.message)
}

/// `_meta["agent.harbor"].cloud` of a request.
fn cloud_params(meta: Option<&Value>) -> Value {
    meta.and_then(|m| m.get(ah_provider_acp::HARBOR_META_KEY))
        .and_then(|h| h.get("cloud"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn string_param(params: &Value, key: &str) -> Option<String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The `origin` remote of `cwd`, when it is a git checkout.
fn origin_of(cwd: &Path) -> Option<String> {
    use ah_process_output::ReliableOutput as _;
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["remote", "get-url", "origin"])
        .reliable_output()
        .ok()?;
    let url = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !url.is_empty()).then_some(url)
}

impl ClaudeWeb {
    fn new(args: ClaudeWebArgs, ctx: Ctx, launcher: Launcher) -> Self {
        Self {
            args,
            preamble: None,
            ctx,
            launcher,
            sessions: RefCell::new(HashMap::new()),
            cloud_ids: RefCell::new(HashMap::new()),
        }
    }

    fn poll(&self) -> Duration {
        Duration::from_millis(self.args.poll_interval_ms)
    }

    fn approver(&self) -> String {
        self.args.approver.clone().filter(|a| !a.trim().is_empty()).unwrap_or_else(|| {
            let user = std::env::var("USER").unwrap_or_else(|_| "unknown".to_owned());
            format!("{user}@{}", host_name())
        })
    }

    fn session(&self, id: &str) -> Result<Rc<tokio::sync::Mutex<CloudSession>>, ProviderError> {
        self.sessions
            .borrow()
            .get(id)
            .cloned()
            .ok_or_else(|| ProviderError::not_found("unknown_session", format!("no session {id}")))
    }

    /// The account's client; its held login is materialized (refreshed when
    /// it is near expiry) on every call, so a long session never outlives
    /// its access token.
    async fn client(&self, account: &str) -> Result<CloudClient, ProviderError> {
        self.launcher.client(&self.ctx, account).await.map_err(|e| cloud_error(&e))
    }

    /// Records a read of `session` in the registry, as `ah cloud status`
    /// does. A registry failure is logged, never the turn's failure.
    async fn record(
        &self,
        session: &Session,
        derived: &DerivedState,
        account: &str,
        seq: Option<u64>,
    ) {
        let registry = self.launcher.registry();
        let local = registry.get_local(&session.id).await.ok().flatten();
        let record = record_of(session, derived, account, seq, local.as_ref());
        if let Err(error) = registry.record(&record).await {
            tracing::warn!(session = %session.id, %error, "acp agent: the registry write failed");
        }
    }

    /// Reads the events after the session's cursor, sends their updates,
    /// and returns the turn result an event gave after `floor`, if any.
    async fn read_events(
        &self,
        st: &mut CloudSession,
        client: &CloudClient,
        cloud_id: &str,
        floor: Option<u64>,
        turn: &Turn,
    ) -> Result<(Option<claude_web::TurnResult>, bool), ProviderError> {
        let walk = match client.events_walk(cloud_id, st.last_seq, st.cursor.as_deref()).await {
            Ok(walk) => walk,
            Err(error) if error.is_retryable() => {
                tracing::warn!(session = cloud_id, %error, "acp agent: events read failed; retrying");
                return Ok((None, false));
            }
            Err(error) => return Err(cloud_error(&error)),
        };
        st.cursor = walk.resume_cursor.clone().or(st.cursor.take());
        let mut result = None;
        let mut activity = false;
        for event in &walk.events {
            if let Some(seq) = event.sequence_num {
                st.last_seq = st.last_seq.max(Some(seq));
                // The worker's own events: the echo of a posted user message
                // (and any user message) says nothing about the worker
                // having picked the turn up, which a still-idle worker right
                // after the post must not be mistaken for.
                activity |= floor.is_none_or(|f| seq > f) && event.kind() != Some("user");
            }
            for update in st.mapper.map(event) {
                turn.update(update).await;
            }
            match event.kind() {
                Some("rate_limit_event") => {
                    st.rate_limit = event.payload.get("rate_limit_info").map(rate_limit_meta);
                    st.facts_events.push(event.clone());
                }
                Some("control_request") => {
                    if let Some(ask) = approval_ask(event) {
                        if !st.answered.contains(&ask.request_id) {
                            st.open_asks.push(ask);
                        }
                    }
                    st.facts_events.push(event.clone());
                }
                Some("control_response" | "control_cancel_request") => {
                    let answered = event
                        .payload
                        .pointer("/response/request_id")
                        .or_else(|| event.payload.get("request_id"))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if let Some(id) = answered {
                        st.open_asks.retain(|a| a.request_id != id);
                        st.answered.insert(id);
                    }
                    st.facts_events.push(event.clone());
                }
                _ => {}
            }
            if let Some(end) = turn_result(event) {
                if floor.is_none_or(|f| event.sequence_num.is_some_and(|s| s > f)) {
                    result = Some(end);
                }
            }
        }
        Ok((result, activity))
    }

    /// Reads the session, derives its state, records it, and sends an info
    /// update when what it reports changed.
    async fn observe(
        &self,
        st: &mut CloudSession,
        client: &CloudClient,
        cloud_id: &str,
        turn: &Turn,
    ) -> Result<Option<(Session, DerivedState)>, ProviderError> {
        let session = match client.get_session(cloud_id).await {
            Ok(session) => session,
            Err(error) if error.is_retryable() => {
                tracing::warn!(session = cloud_id, %error, "acp agent: session read failed; retrying");
                return Ok(None);
            }
            Err(error) => return Err(cloud_error(&error)),
        };
        let derived = derive_state(&session, &EventFacts::from_events(&st.facts_events));
        self.record(&session, &derived, &st.account, st.last_seq).await;
        let info = CloudInfo {
            session_id: session.id.clone(),
            url: session.session_url.clone(),
            account: Some(st.account.clone()),
            state: Some(derived.state.as_str().to_owned()),
            state_detail: Some(super::commands::state_detail(&derived)),
            status_line: session.status_line.clone(),
            branches: session.external_metadata.branches(),
            title: session.title.clone(),
            updated_at: session.last_event_at.clone(),
            rate_limit: st.rate_limit.clone(),
        };
        // `updated_at` moves with every event; only a change of anything
        // else is news.
        let changed = st.last_info.as_ref().is_none_or(|last| {
            CloudInfo {
                updated_at: None,
                ..last.clone()
            } != CloudInfo {
                updated_at: None,
                ..info.clone()
            }
        });
        if changed {
            turn.update(info_update(&info)).await;
            st.last_info = Some(info);
        }
        Ok(Some((session, derived)))
    }

    /// Answers the open `can_use_tool` requests: an `auto` rule answers
    /// itself; otherwise the client is asked, offered an allow only when a
    /// rule permits it. Returns `false` when the turn was cancelled.
    async fn answer_open_asks(
        &self,
        st: &mut CloudSession,
        client: &CloudClient,
        session: &Session,
        turn: &Turn,
    ) -> Result<bool, ProviderError> {
        while let Some(ask) = st.open_asks.first().cloned() {
            let pending = PendingAction {
                tool_name: Some(ask.tool_name.clone()),
                request_id: Some(ask.request_id.clone()),
                command: ask.command.clone(),
                request_text: String::new(),
                input: Some(ask.input.clone()).filter(|i| !i.is_null()),
            };
            let rules = self.launcher.approval_rules();
            let rule = allow_rule(rules, session, &pending).ok();
            let (answer, approver) = match &rule {
                Some((_, true)) => (Answer::Allow, format!("ah-acp@{}", host_name())),
                _ => {
                    let (call, options, meta) =
                        permission_request(&ask, rule.as_ref().map(|(label, _)| label.as_str()));
                    let outcome = turn.ask(call, options, Some(meta)).await.map_err(|e| {
                        ProviderError::provider(
                            "permission_request_failed",
                            format!(
                                "the client did not answer the permission request: {}",
                                e.message
                            ),
                        )
                    })?;
                    match choice_of(&outcome, rule.is_some()) {
                        Choice::Allow => (Answer::Allow, self.approver()),
                        Choice::Deny => (Answer::Deny { message: None }, self.approver()),
                        Choice::Cancelled => return Ok(false),
                    }
                }
            };
            let automatic = matches!(rule, Some((_, true)));
            let answered = answer_approval(
                client,
                self.launcher.registry(),
                session,
                &pending,
                &ask.request_id,
                answer,
                &approver,
                rules,
                automatic,
            )
            .await
            .map_err(|f| ProviderError::provider(f.code, f.message))?;
            st.open_asks.retain(|a| a.request_id != ask.request_id);
            st.answered.insert(ask.request_id.clone());
            let tool_id = ask
                .tool_use_id
                .clone()
                .unwrap_or_else(|| format!("permission-{}", ask.request_id));
            turn.update(SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                id: ToolCallId(tool_id.into()),
                fields: ToolCallUpdateFields {
                    status: Some(if answered.decision == "allow" {
                        ToolCallStatus::InProgress
                    } else {
                        ToolCallStatus::Failed
                    }),
                    ..ToolCallUpdateFields::default()
                },
                meta: Some(harbor_meta(
                    "cloud",
                    json!({"approval": {"decision": answered.decision, "rule": answered.rule,
                                        "approver": approver, "auto": automatic,
                                        "requestId": ask.request_id}}),
                )),
            }))
            .await;
        }
        Ok(true)
    }

    /// Follows the session until its turn ends (spec § "Following a turn").
    async fn follow(
        &self,
        st: &mut CloudSession,
        cloud_id: &str,
        floor: Option<u64>,
        turn: &Turn,
    ) -> Result<TurnEnd, ProviderError> {
        let client = self.client(&st.account).await?;
        let mut active = false;
        let mut idle_reads = 0u32;
        loop {
            let (result, activity) = self.read_events(st, &client, cloud_id, floor, turn).await?;
            active |= activity;
            let observed = self.observe(st, &client, cloud_id, turn).await?;
            if let Some((session, _)) = &observed {
                if !st.open_asks.is_empty() {
                    if !self.answer_open_asks(st, &client, session, turn).await? {
                        return Ok(TurnEnd::cancelled());
                    }
                    idle_reads = 0;
                    continue;
                }
            }
            let state_meta = |extra: Value| {
                let mut cloud = st
                    .last_info
                    .as_ref()
                    .map(CloudInfo::to_meta)
                    .unwrap_or_else(|| harbor_meta("cloud", json!({"sessionId": cloud_id})));
                if let (Some(obj), Some(extra)) = (
                    cloud[ah_provider_acp::HARBOR_META_KEY]["cloud"].as_object_mut(),
                    extra.as_object(),
                ) {
                    obj.extend(extra.clone());
                }
                Some(cloud)
            };
            if let Some(result) = result {
                return Ok(TurnEnd {
                    stop_reason: result.stop_reason,
                    meta: state_meta(json!({"result": result.subtype, "isError": result.is_error})),
                });
            }
            if let Some((_, derived)) = &observed {
                match derived.state {
                    CloudState::Failed => {
                        return Err(ProviderError::provider(
                            "cloud_session_failed",
                            format!("cloud session {cloud_id} failed"),
                        ));
                    }
                    CloudState::Archived | CloudState::WaitingLimit => {
                        return Ok(TurnEnd::end_turn(state_meta(json!({}))));
                    }
                    CloudState::Idle | CloudState::Finished if active => {
                        idle_reads += 1;
                        if idle_reads >= IDLE_READS_TO_END {
                            return Ok(TurnEnd::end_turn(state_meta(json!({}))));
                        }
                    }
                    _ => idle_reads = 0,
                }
            }
            if turn.sleep(self.poll()).await {
                return Ok(TurnEnd::cancelled());
            }
        }
    }
}

#[async_trait::async_trait(?Send)]
impl ProviderBackend for ClaudeWeb {
    fn describe(&self) -> AgentDescription {
        AgentDescription {
            provider: claude_web::PROVIDER.to_owned(),
            load_session: true,
        }
    }

    async fn new_session(
        &self,
        input: NewSessionInput,
        _turn: &Turn,
    ) -> Result<CreatedSession, ProviderError> {
        let params = cloud_params(input.meta.as_ref());
        let account = string_param(&params, "account").unwrap_or_else(|| self.args.account.clone());
        let repos: Vec<String> = match params.get("repos").and_then(Value::as_array) {
            Some(list) => list.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            None if !self.args.repos.is_empty() => self.args.repos.clone(),
            None => origin_of(&input.cwd).into_iter().collect(),
        };
        if repos.is_empty() {
            return Err(ProviderError::invalid(
                "no_repository",
                "no repository: pass _meta[\"agent.harbor\"].cloud.repos, --repo, or a cwd with an origin remote",
            ));
        }
        if account != "auto" && !is_account_label(&account) {
            return Err(ProviderError::invalid(
                "invalid_account",
                format!("{account:?} is not an account label (or `auto`)"),
            ));
        }
        let account = self
            .launcher
            .select_account(&self.ctx, &account, PROBE_POLL, LAUNCH_QUEUE_DEPTH)
            .await
            .map_err(launch_error)?;
        let id = input
            .offered_id
            .filter(|id| !id.is_empty() && !self.sessions.borrow().contains_key(id))
            .unwrap_or_else(|| format!("acp-{}", uuid::Uuid::new_v4()));
        let batch_id = string_param(&params, "batchId")
            .or_else(|| self.args.batch.clone())
            .unwrap_or_else(|| format!("acp-{}", self.launcher.host()));
        let task_key = string_param(&params, "taskKey").unwrap_or_else(|| id.clone());
        let meta = harbor_meta(
            "cloud",
            json!({"account": account, "repos": repos, "batchId": batch_id,
                   "taskKey": task_key, "state": "not-launched"}),
        );
        let session = CloudSession {
            account,
            repos,
            revision: string_param(&params, "revision").or_else(|| self.args.revision.clone()),
            batch_id,
            task_key,
            issue: string_param(&params, "issue"),
            cloud_id: None,
            last_seq: None,
            cursor: None,
            mapper: EventMapper::live(),
            facts_events: Vec::new(),
            open_asks: Vec::new(),
            answered: HashSet::new(),
            last_info: None,
            rate_limit: None,
            loaded: false,
        };
        self.sessions
            .borrow_mut()
            .insert(id.clone(), Rc::new(tokio::sync::Mutex::new(session)));
        Ok(CreatedSession {
            session_id: id,
            meta: Some(meta),
        })
    }

    async fn load_session(
        &self,
        session_id: &str,
        input: LoadSessionInput,
        turn: &Turn,
    ) -> Result<(), ProviderError> {
        validate_session_id(session_id).map_err(|e| cloud_error(&e))?;
        let params = cloud_params(input.meta.as_ref());
        let recorded = self
            .launcher
            .registry()
            .get_local(session_id)
            .await
            .ok()
            .flatten()
            .map(|r| r.account)
            .filter(|a| is_account_label(a));
        let account = string_param(&params, "account")
            .or(recorded)
            // `auto` chooses an account to launch on; it names none to read.
            .or_else(|| {
                Some(self.args.account.clone()).filter(|a| a != "auto" && is_account_label(a))
            })
            .ok_or_else(|| {
                ProviderError::invalid(
                    "account_unknown",
                    format!(
                        "no account is known for {session_id}: pass _meta[\"agent.harbor\"].cloud.account or --account"
                    ),
                )
            })?;
        let mut st = CloudSession {
            account,
            repos: Vec::new(),
            revision: None,
            batch_id: String::new(),
            task_key: String::new(),
            issue: None,
            cloud_id: Some(session_id.to_owned()),
            last_seq: None,
            cursor: None,
            mapper: EventMapper::replay(),
            facts_events: Vec::new(),
            open_asks: Vec::new(),
            answered: HashSet::new(),
            last_info: None,
            rate_limit: None,
            loaded: true,
        };
        let client = self.client(&st.account).await?;
        // 404 and a lost login fail the load before anything is replayed.
        client.get_session(session_id).await.map_err(|e| cloud_error(&e))?;
        self.read_events(&mut st, &client, session_id, None, turn).await?;
        st.mapper.go_live();
        self.observe(&mut st, &client, session_id, turn).await?;
        self.cloud_ids.borrow_mut().insert(
            session_id.to_owned(),
            (session_id.to_owned(), st.account.clone()),
        );
        self.sessions
            .borrow_mut()
            .insert(session_id.to_owned(), Rc::new(tokio::sync::Mutex::new(st)));
        Ok(())
    }

    async fn prompt(
        &self,
        session_id: &str,
        text: String,
        turn: &Turn,
    ) -> Result<TurnEnd, ProviderError> {
        let session = self.session(session_id)?;
        let mut st = session.lock().await;
        let (cloud_id, floor) = match st.cloud_id.clone() {
            None => {
                let launched = self
                    .launcher
                    .launch(
                        &self.ctx,
                        &st.account,
                        LaunchSpec {
                            repos: &st.repos,
                            prompt: with_preamble(self.preamble.as_deref(), text),
                            batch_id: st.batch_id.clone(),
                            task_key: st.task_key.clone(),
                            issue: st.issue.as_deref(),
                            revision: st.revision.as_deref(),
                            wait: true,
                        },
                    )
                    .await
                    .map_err(launch_error)?;
                st.cloud_id = Some(launched.session_id.clone());
                st.mapper.skip_launch_prompt();
                self.cloud_ids.borrow_mut().insert(
                    session_id.to_owned(),
                    (launched.session_id.clone(), st.account.clone()),
                );
                turn.update(info_update(&CloudInfo {
                    session_id: launched.session_id.clone(),
                    url: Some(launched.url.clone()),
                    account: Some(st.account.clone()),
                    state: Some(CloudState::Running.as_str().to_owned()),
                    title: Some(launched.title.clone()),
                    ..CloudInfo::default()
                }))
                .await;
                (launched.session_id, None)
            }
            Some(cloud_id) => {
                let client = self.client(&st.account).await?;
                // A pending approval wins over the new message (spec §
                // "Pending approvals and new messages"): a message posted
                // while a request waits supersedes it, and the session may
                // ask again. So the events since the last read are read,
                // and every open request is answered (the client is asked)
                // before the message is posted.
                let floor = st.last_seq;
                self.read_events(&mut st, &client, &cloud_id, floor, turn).await?;
                let Some((current, _)) = self.observe(&mut st, &client, &cloud_id, turn).await?
                else {
                    return Err(ProviderError::provider(
                        "api_unavailable",
                        format!("cloud session {cloud_id} could not be read"),
                    ));
                };
                if current.status.as_deref() == Some("archived") {
                    return Err(ProviderError::provider(
                        "session_archived",
                        format!("cloud session {cloud_id} is archived"),
                    ));
                }
                if !st.open_asks.is_empty()
                    && !self.answer_open_asks(&mut st, &client, &current, turn).await?
                {
                    return Ok(TurnEnd::cancelled());
                }
                let text = if st.loaded {
                    with_preamble(self.preamble.as_deref(), text)
                } else {
                    text
                };
                let sent = client
                    .post_user_message(&cloud_id, &text)
                    .await
                    .map_err(|e| cloud_error(&e))?;
                st.mapper.own_message(&sent.uuid.to_string());
                let floor = st.last_seq.max(sent.sequence_num.map(|s| s.saturating_sub(1)));
                (cloud_id, floor)
            }
        };
        self.follow(&mut st, &cloud_id, floor, turn).await
    }

    async fn cancel(&self, session_id: &str) {
        let Some((cloud_id, account)) = self.cloud_ids.borrow().get(session_id).cloned() else {
            return;
        };
        match self.client(&account).await {
            Ok(client) => {
                if let Err(error) = client.post_interrupt(&cloud_id).await {
                    tracing::warn!(session = %cloud_id, %error, "acp agent: the interrupt was not posted");
                }
            }
            Err(error) => tracing::warn!(%error, "acp agent: no client for the interrupt"),
        }
    }

    async fn ext_method(&self, method: &str, params: Value) -> Result<Value, ProviderError> {
        if method != METHOD_ARCHIVE {
            return Err(ProviderError::invalid(
                "method_not_found",
                format!("{method} is not a method of this agent"),
            ));
        }
        let id = params.get("sessionId").and_then(Value::as_str).unwrap_or_default();
        let Some((cloud_id, account)) = self.cloud_ids.borrow().get(id).cloned() else {
            return Err(ProviderError::not_found(
                "unknown_session",
                format!("no launched or loaded session {id}"),
            ));
        };
        let client = self.client(&account).await?;
        client.archive_session(&cloud_id).await.map_err(|e| cloud_error(&e))?;
        if let Ok(session) = client.get_session(&cloud_id).await {
            let derived = derive_state(&session, &EventFacts::default());
            self.record(&session, &derived, &account, None).await;
        }
        Ok(json!({"sessionId": id, "cloudSessionId": cloud_id, "archived": true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_params_read_the_harbor_block() {
        let meta = json!({"agent.harbor": {"cloud": {"account": " acct-a ", "repos": ["r"]}}});
        let params = cloud_params(Some(&meta));
        assert_eq!(string_param(&params, "account").as_deref(), Some("acct-a"));
        assert!(cloud_params(None).is_null());
        assert!(string_param(&cloud_params(Some(&json!({"x": 1}))), "account").is_none());
    }

    #[test]
    fn cloud_errors_map_to_acp_kinds() {
        let e = cloud_error(&CloudError::LoginMissing {
            detail: "none".into(),
        });
        assert_eq!(e.kind, ErrorKind::AuthRequired);
        assert_eq!(e.code, "login_missing");
    }
}
