// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud … --service cursor`: Cursor cloud agents and Grok Build
//! (`specs/Cloud-Environments.md` § Commands, § Per-service routes;
//! milestone CENV-M5), over [`CursorService`].
//!
//! * `launch`: `POST /v1/agents` in the environment `--environment` names
//!   (its binding from `ah cloud env apply`), else on `--repo`; without
//!   `CURSOR_API_KEY`, `grok cloud send` in the current checkout. The launch
//!   facts are recorded in the registry under service `cursor`.
//! * `status`, `log [--follow]`, `watch`: the agent's newest run, mapped onto
//!   the fixed states; each read is recorded.
//! * `send`: a follow-up run, or a steer while a run is active.
//! * `land`: the branch the agent pushed (its pull request's head), landed by
//!   the same git routine as every other service ([`super::land`]).
//! * `list`: the account's newest agents.
//!
//! `approve`, `preflight` and `resets` are Claude Code's and are refused
//! with `unsupported`, naming why. The API key is read from the environment
//! and never printed or recorded.

use std::io::Read as _;
use std::path::PathBuf;
use std::time::Duration;

use ah_claude_cloud::api::timestamp_ms;
use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::cloud_service::TaskResult;
use ah_cloud_sessions::cloud_service::{
    Account, Binding, CloudService, Cursor as PollCursor, ServiceError, SessionRef, TaskSpec,
    UserMessage,
};
use ah_cloud_sessions::cursor_cloud::client::is_cursor_id;
use ah_cloud_sessions::cursor_cloud::{
    ApiAgent, ApiRun, CursorService, agent_state, pushed_branches, result_of,
};
use ah_domain_types::cloud_session::{
    CloudSessionFilter, CloudSessionRecord, CloudSessionState, MAX_BRANCHES, MAX_FACT_CHARS,
    MAX_STATE_DETAIL_CHARS, MAX_TEXT_CHARS, MAX_URL_CHARS, is_service_session_id,
};
use serde_json::{Value, json};

use super::commands::{
    CloudCommandFailed, CloudCommands, CmdResult, Ctx, DEFAULT_ACCOUNT, LandArgs, ListArgs,
    LogArgs, SendArgs, StatusArgs, UNSUPPORTED, fit_text, one_line, warn_unshared,
};
use super::launch::LaunchArgs;
use super::registry::{Registry, Sharing};
use super::watch::WatchArgs;

/// The registry's name of the service.
const SERVICE: &str = "cursor";
/// The states in which an agent's run no longer moves.
const STOPPED: [CloudSessionState; 4] = [
    CloudSessionState::Finished,
    CloudSessionState::Failed,
    CloudSessionState::Idle,
    CloudSessionState::Archived,
];

/// Whether `command` runs through this module under `--service cursor`
/// (`env` and `list --registry` are service-neutral and run as they are).
pub(super) fn routes(command: &CloudCommands) -> bool {
    match command {
        CloudCommands::Env { .. } => false,
        CloudCommands::List(args) => !args.registry,
        _ => true,
    }
}

/// The refusal of a command Cursor has no route for; `None` when it has one.
pub(super) fn refusal(command: &CloudCommands, json: bool) -> Option<CloudCommandFailed> {
    let reason = match command {
        CloudCommands::Approve(_) => {
            "Cursor's Cloud Agents API has no approvals; answer in the agent's page on cursor.com"
        }
        CloudCommands::Preflight(_) => {
            "preflight checks Claude Code's accounts; a Cursor launch needs only CURSOR_API_KEY"
        }
        CloudCommands::Resets { .. } => "banked resets are Claude Code's",
        CloudCommands::Aws { .. } | CloudCommands::Codex { .. } => {
            return Some(CloudCommandFailed::new(
                "usage",
                "`--service cursor` does not apply to this command",
                json,
            ));
        }
        _ => return None,
    };
    Some(CloudCommandFailed::new(
        UNSUPPORTED,
        format!("cursor: {reason}"),
        json,
    ))
}

/// The service of this process's environment (`CURSOR_API_KEY`,
/// `AH_CURSOR_API_BASE_URL`, `AH_CURSOR_MODEL`, `AH_CURSOR_ENV_OWNER`,
/// `AH_CURSOR_GROK_BIN`); `checkout` enables the `grok cloud send` route.
pub(super) fn service(checkout: Option<PathBuf>) -> CursorService {
    CursorService::from_lookup(&|name| std::env::var(name).ok(), checkout)
}

fn fail(ctx: &Ctx, error: &ServiceError) -> CloudCommandFailed {
    CloudCommandFailed::new(error.code(), error.to_string(), ctx.json)
}

/// An id that cannot be a Cursor agent's is a usage error (exit 2), refused
/// before anything is read.
fn validate_agent_id(ctx: &Ctx, id: &str) -> CmdResult<()> {
    if is_service_session_id(id) && is_cursor_id(id) {
        return Ok(());
    }
    Err(CloudCommandFailed::new(
        "invalid_session_id",
        format!(
            "{:?} is not a Cursor agent id (bc-<uuid>)",
            id.chars().take(80).collect::<String>()
        ),
        ctx.json,
    ))
}

fn session(account: &str, id: &str) -> SessionRef {
    SessionRef {
        service: ServiceId::Cursor,
        account: account.to_owned(),
        session_id: id.to_owned(),
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// The registry state of an agent and its newest run.
fn state_of(agent: &ApiAgent, run: Option<&ApiRun>) -> CloudSessionState {
    CloudSessionState::parse(agent_state(agent, run).as_str()).unwrap_or(CloudSessionState::Unknown)
}

/// The record of one read of `agent`: its observed facts. The launch facts
/// other than `account` stay the launcher's.
fn record_of(agent: &ApiAgent, run: Option<&ApiRun>, account: &str) -> CloudSessionRecord {
    let (_, mut branches) = run.map(pushed_branches).unwrap_or_default();
    branches.retain(|b| b.chars().count() <= MAX_FACT_CHARS && !b.chars().any(char::is_control));
    branches.truncate(MAX_BRANCHES);
    let run_status = run.map_or("no run", |r| r.status.as_str());
    let detail = if agent.status == "ARCHIVED" {
        format!("ARCHIVED ({run_status})")
    } else {
        run_status.to_owned()
    };
    CloudSessionRecord {
        session_id: agent.id.clone(),
        service: SERVICE.to_owned(),
        url: fit_text(agent.url.as_deref().unwrap_or_default(), MAX_URL_CHARS),
        account: fit_text(account, MAX_FACT_CHARS),
        branches,
        state: state_of(agent, run),
        state_detail: fit_text(&detail, MAX_STATE_DETAIL_CHARS),
        worker_status: fit_text(run_status, MAX_FACT_CHARS),
        status_line: fit_text(
            run.and_then(|r| r.result.as_deref()).unwrap_or_default(),
            MAX_TEXT_CHARS,
        ),
        title: fit_text(agent.name.as_deref().unwrap_or_default(), MAX_TEXT_CHARS),
        created_at_ms: agent.created_at.as_deref().and_then(timestamp_ms),
        last_event_at_ms: run
            .and_then(|r| r.updated_at.as_deref())
            .or(agent.updated_at.as_deref())
            .and_then(timestamp_ms),
        observed_at_ms: now_ms(),
        ..CloudSessionRecord::default()
    }
}

/// The account a read records: `--account`, else the label the registry
/// already holds for the agent, else [`DEFAULT_ACCOUNT`].
async fn account_for(registry: &Registry, explicit: Option<&str>, id: &str) -> String {
    if let Some(a) = explicit.map(str::trim).filter(|a| !a.is_empty()) {
        return a.to_owned();
    }
    match registry.get_local(id).await {
        Ok(Some(local)) if !local.account.is_empty() => local.account,
        _ => DEFAULT_ACCOUNT.to_owned(),
    }
}

/// Reads the agent and its newest run, and records the read.
async fn read_and_record(
    ctx: &Ctx,
    svc: &CursorService,
    registry: &Registry,
    explicit_account: Option<&str>,
    id: &str,
) -> CmdResult<(ApiAgent, Option<ApiRun>, Sharing)> {
    let (agent, run) = svc.agent_and_run(id).await.map_err(|e| fail(ctx, &e))?;
    let account = account_for(registry, explicit_account, id).await;
    let record = record_of(&agent, run.as_ref(), &account);
    let written = registry.record(&record).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    Ok((agent, run, written.sharing))
}

/// `ah cloud <command> --service cursor`.
pub(super) async fn run(ctx: &Ctx, command: CloudCommands) -> CmdResult<()> {
    match command {
        CloudCommands::Launch(args) => launch(ctx, &args).await,
        CloudCommands::Status(args) => status(ctx, &args).await,
        CloudCommands::Log(args) => log(ctx, &args).await,
        CloudCommands::Watch(args) => watch(ctx, &args).await,
        CloudCommands::Send(args) => send(ctx, &args).await,
        CloudCommands::Land(args) => land(ctx, &args).await,
        CloudCommands::List(args) => list(ctx, &args).await,
        other => Err(refusal(&other, ctx.json).unwrap_or_else(|| {
            CloudCommandFailed::new(
                UNSUPPORTED,
                "cursor has no route for this command",
                ctx.json,
            )
        })),
    }
}

fn read_text(ctx: &Ctx, text: &str, what: &str) -> CmdResult<String> {
    let text = if text == "-" {
        let mut read = String::new();
        std::io::stdin().read_to_string(&mut read).map_err(|e| {
            CloudCommandFailed::new(
                "usage",
                format!("cannot read the {what} from stdin: {e}"),
                ctx.json,
            )
        })?;
        read
    } else {
        text.to_owned()
    };
    if text.trim().is_empty() {
        return Err(CloudCommandFailed::new(
            "usage",
            format!("the {what} is empty"),
            ctx.json,
        ));
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// launch

async fn launch(ctx: &Ctx, args: &LaunchArgs) -> CmdResult<()> {
    let prompt = read_text(ctx, &args.prompt, "prompt")?;
    let account = match args.account.trim() {
        "" | "auto" => DEFAULT_ACCOUNT.to_owned(),
        label => label.to_owned(),
    };
    let binding = match &args.environment {
        Some(env) => super::env::binding_store(ctx.json)?
            .get(ServiceId::Cursor, &account, env)
            .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), ctx.json))?
            .ok_or_else(|| {
                CloudCommandFailed::new(
                    "not_applied",
                    format!(
                        "environment {env} is not applied to cursor account {account}; run \
                         `ah cloud env apply {env} --service cursor --account {account}` first"
                    ),
                    ctx.json,
                )
            })?,
        None => Binding {
            service: ServiceId::Cursor,
            account: account.clone(),
            environment: String::new(),
            environment_id: String::new(),
            digest: String::new(),
            applied_at_ms: 0,
            allow_unfit: false,
        },
    };
    // The revision applies to the first repository, the one the agent
    // starts on.
    let mut repos = args.repos.clone();
    if let (Some(rev), Some(first)) = (&args.revision, repos.first_mut()) {
        *first = format!("{first}@{rev}");
    }
    let task = TaskSpec {
        prompt,
        repos,
        batch_id: args.batch.clone(),
        task_key: args.task_key.clone(),
    };
    let checkout = std::env::current_dir().ok();
    let svc = service(checkout);
    let launched = svc
        .launch(&Account(account.clone()), &binding, &task)
        .await
        .map_err(|e| fail(ctx, &e))?;

    let registry = ctx.registry().await?;
    let record = CloudSessionRecord {
        session_id: launched.session_id.clone(),
        service: SERVICE.to_owned(),
        account: fit_text(&account, MAX_FACT_CHARS),
        repo: fit_text(
            args.repos.first().map(String::as_str).unwrap_or_default(),
            MAX_FACT_CHARS,
        ),
        revision: fit_text(args.revision.as_deref().unwrap_or_default(), MAX_FACT_CHARS),
        batch_id: fit_text(&args.batch, MAX_FACT_CHARS),
        task_key: fit_text(&args.task_key, MAX_FACT_CHARS),
        launch_host: fit_text(&super::watch::host_name(), MAX_FACT_CHARS),
        state: CloudSessionState::Running,
        state_detail: "launched".to_owned(),
        observed_at_ms: now_ms(),
        ..CloudSessionRecord::default()
    };
    let written = registry.record(&record).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    if ctx.json {
        return ctx.print_json(&json!({
            "session_id": launched.session_id,
            "service": SERVICE,
            "account": account,
            "environment": binding.environment,
            "environment_id": binding.environment_id,
            "registry": written.sharing,
        }));
    }
    ctx.print_line(format!(
        "launched {} (cursor, account {account})",
        launched.session_id
    ))
}

// ---------------------------------------------------------------------------
// status

fn pull_request(run: Option<&ApiRun>) -> Option<String> {
    match run.map(result_of) {
        Some(TaskResult::PullRequest { url }) => Some(url),
        _ => None,
    }
}

async fn status(ctx: &Ctx, args: &StatusArgs) -> CmdResult<()> {
    validate_agent_id(ctx, &args.id)?;
    let svc = service(None);
    let registry = ctx.registry().await?;
    let (agent, run, sharing) = read_and_record(
        ctx,
        &svc,
        &registry,
        args.common.account.as_deref(),
        &args.id,
    )
    .await?;
    let state = state_of(&agent, run.as_ref());
    let (repo, branches) = run.as_ref().map(pushed_branches).unwrap_or_default();
    let pr = pull_request(run.as_ref());
    if ctx.json {
        return ctx.print_json(&json!({
            "id": agent.id,
            "service": SERVICE,
            "state": state,
            "agent_status": agent.status,
            "run_id": run.as_ref().map(|r| r.id.clone()),
            "run_status": run.as_ref().map(|r| r.status.clone()),
            "title": agent.name,
            "url": agent.url,
            "repository": repo,
            "branches": branches,
            "pull_request": pr,
            "result": run.as_ref().and_then(|r| r.result.clone()),
            "registry": sharing,
        }));
    }
    ctx.print_line(format!("session:     {}", agent.id))?;
    ctx.print_line(format!("service:     {SERVICE}"))?;
    ctx.print_line(format!("state:       {state}"))?;
    ctx.print_line(format!(
        "run:         {} {}",
        run.as_ref().map_or("-", |r| r.id.as_str()),
        run.as_ref().map_or("-", |r| r.status.as_str())
    ))?;
    if let Some(title) = &agent.name {
        ctx.print_line(format!("title:       {}", one_line(title)))?;
    }
    ctx.print_line(format!(
        "branches:    {}",
        if branches.is_empty() {
            "-".to_owned()
        } else {
            branches.join(", ")
        }
    ))?;
    ctx.print_line(format!("pull req:    {}", pr.as_deref().unwrap_or("-")))?;
    ctx.print_line(format!(
        "url:         {}",
        agent.url.as_deref().unwrap_or("-")
    ))?;
    if let Some(result) = run.as_ref().and_then(|r| r.result.as_deref()) {
        ctx.print_line(format!("result:      {}", one_line(result)))?;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// log

fn run_row(run: &ApiRun) -> Value {
    json!({
        "id": run.id,
        "status": run.status,
        "state": ah_cloud_sessions::cursor_cloud::run_state(&run.status),
        "created_at": run.created_at,
        "updated_at": run.updated_at,
        "result": run.result,
    })
}

async fn log(ctx: &Ctx, args: &LogArgs) -> CmdResult<()> {
    validate_agent_id(ctx, &args.id)?;
    let svc = service(None);
    let registry = ctx.registry().await?;
    let api = svc.api().map_err(|e| fail(ctx, &e))?;
    let mut runs = api
        .list_runs(&args.id, 100)
        .await
        .map_err(|e| CloudCommandFailed::new(e.code(), e.to_string(), ctx.json))?;
    runs.reverse(); // oldest first
    if ctx.json && !args.follow {
        return ctx.print_json(&json!({
            "id": args.id,
            "runs": runs.iter().map(run_row).collect::<Vec<_>>(),
        }));
    }
    for run in &runs {
        if ctx.json {
            ctx.print_line(run_row(run).to_string())?;
        } else {
            ctx.print_line(format!(
                "{}\t{}\t{}\t{}",
                run.id,
                run.status,
                run.created_at.as_deref().unwrap_or("-"),
                one_line(run.result.as_deref().unwrap_or("-"))
            ))?;
        }
    }
    if !args.follow {
        return Ok(());
    }
    // Follow the newest run until the agent stops, one line per change.
    let interval = Duration::from_secs(args.interval.max(1));
    let s = session("", &args.id);
    let mut cursor = PollCursor::default();
    loop {
        let (events, next) = svc.poll(&s, cursor).await.map_err(|e| fail(ctx, &e))?;
        cursor = next;
        let mut stopped = false;
        for event in &events {
            if ctx.json {
                ctx.print_line(
                    json!({"state": event.state, "detail": event.detail, "at_ms": event.at_ms})
                        .to_string(),
                )?;
            } else {
                ctx.print_line(format!("state {} ({})", event.state, event.detail))?;
            }
            let state = CloudSessionState::parse(event.state.as_str())
                .unwrap_or(CloudSessionState::Unknown);
            stopped = STOPPED.contains(&state);
        }
        if !events.is_empty() {
            read_and_record(
                ctx,
                &svc,
                &registry,
                args.common.account.as_deref(),
                &args.id,
            )
            .await?;
        }
        if stopped {
            return Ok(());
        }
        tokio::time::sleep(interval).await;
    }
}

// ---------------------------------------------------------------------------
// watch

async fn watch(ctx: &Ctx, args: &WatchArgs) -> CmdResult<()> {
    let svc = service(None);
    let registry = ctx.registry().await?;
    let filter = CloudSessionFilter {
        account: args.common.account.clone(),
        batch_id: args.batch.clone(),
        state: None,
        service: Some(SERVICE.to_owned()),
    };
    let interval = Duration::from_secs(args.interval.max(1));
    let mut last: std::collections::BTreeMap<String, CloudSessionState> = Default::default();
    loop {
        let listing = registry.list_registry(&filter).await.map_err(|e| ctx.fail_registry(&e))?;
        let mut open = 0usize;
        for record in &listing.records {
            if STOPPED.contains(&record.state) && last.contains_key(&record.session_id) {
                continue;
            }
            let (agent, run, _) = read_and_record(
                ctx,
                &svc,
                &registry,
                Some(record.account.as_str()).filter(|a| !a.is_empty()),
                &record.session_id,
            )
            .await?;
            let state = state_of(&agent, run.as_ref());
            if last.get(&agent.id) != Some(&state) {
                let detail = run.as_ref().map_or("no run", |r| r.status.as_str());
                if ctx.json {
                    ctx.print_line(
                        json!({"session_id": agent.id, "state": state, "detail": detail})
                            .to_string(),
                    )?;
                } else {
                    ctx.print_line(format!("{}\t{state}\t{detail}", agent.id))?;
                }
                last.insert(agent.id.clone(), state);
            }
            if !STOPPED.contains(&state) {
                open += 1;
            }
        }
        if open == 0 || args.once {
            if !ctx.json {
                ctx.print_line(format!(
                    "{} cursor sessions, {open} still running",
                    last.len()
                ))?;
            }
            return Ok(());
        }
        tokio::time::sleep(interval).await;
    }
}

// ---------------------------------------------------------------------------
// send

async fn send(ctx: &Ctx, args: &SendArgs) -> CmdResult<()> {
    validate_agent_id(ctx, &args.id)?;
    let text = read_text(ctx, &args.text, "message")?;
    let svc = service(None);
    let registry = ctx.registry().await?;
    let account = account_for(&registry, args.common.account.as_deref(), &args.id).await;
    svc.send(&session(&account, &args.id), &UserMessage(text))
        .await
        .map_err(|e| fail(ctx, &e))?;
    read_and_record(ctx, &svc, &registry, Some(&account), &args.id).await?;
    if ctx.json {
        return ctx.print_json(&json!({"session_id": args.id, "service": SERVICE, "sent": true}));
    }
    ctx.print_line(format!("sent to {}", args.id))
}

// ---------------------------------------------------------------------------
// land

async fn land(ctx: &Ctx, args: &LandArgs) -> CmdResult<()> {
    validate_agent_id(ctx, &args.id)?;
    let mut request = super::commands::land_request(ctx, args)?;
    let svc = service(None);
    let registry = ctx.registry().await?;
    let (agent, run, sharing) = read_and_record(
        ctx,
        &svc,
        &registry,
        args.common.account.as_deref(),
        &args.id,
    )
    .await?;
    super::commands::refuse_unstopped(ctx, &args.id, state_of(&agent, run.as_ref()), &sharing)?;
    // The branch the agent pushed (its pull request's head when Cursor
    // opened one) in the repository it pushed to.
    let (repo, branches) = run.as_ref().map(pushed_branches).unwrap_or_default();
    request.session_repo = repo;
    request.session_branches = branches;
    if let Some(branch) = &args.branch {
        if !matches!(request.source, super::land::LandSource::Branch(_)) {
            request.session_branches = vec![branch.clone()];
        }
    }
    super::commands::run_land(ctx, &request, &registry, SERVICE).await
}

// ---------------------------------------------------------------------------
// list

async fn list(ctx: &Ctx, _args: &ListArgs) -> CmdResult<()> {
    let svc = service(None);
    let api = svc.api().map_err(|e| fail(ctx, &e))?;
    let agents = api
        .list_agents(100)
        .await
        .map_err(|e| CloudCommandFailed::new(e.code(), e.to_string(), ctx.json))?;
    if ctx.json {
        let rows: Vec<Value> = agents
            .iter()
            .map(|a| json!({"id": a.id, "status": a.status, "title": a.name, "url": a.url, "updated_at": a.updated_at}))
            .collect();
        return ctx.print_json(&json!({"service": SERVICE, "sessions": rows}));
    }
    for a in &agents {
        ctx.print_line(format!(
            "{}\t{}\t{}\t{}",
            a.id,
            a.status,
            one_line(a.name.as_deref().unwrap_or("-")),
            a.updated_at.as_deref().unwrap_or("-")
        ))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_cloud_sessions::cursor_cloud::client::{ApiRunBranch, ApiRunGit};

    #[test]
    fn a_read_records_the_observed_facts_under_service_cursor() {
        let agent = ApiAgent {
            id: "bc-00000000-0000-4000-8000-000000000001".into(),
            name: Some("issue-42".into()),
            status: "ACTIVE".into(),
            url: Some("https://cursor.com/agents/bc-00000000-0000-4000-8000-000000000001".into()),
            created_at: Some("2026-12-17T10:00:00Z".into()),
            ..ApiAgent::default()
        };
        let run = ApiRun {
            id: "run-1".into(),
            status: "FINISHED".into(),
            updated_at: Some("2026-12-17T10:05:00Z".into()),
            result: Some("Done.\nwith details".into()),
            git: Some(ApiRunGit {
                branches: vec![ApiRunBranch {
                    repo_url: "github.com/o/r".into(),
                    branch: Some("cursor/x".into()),
                    pr_url: None,
                }],
            }),
            ..ApiRun::default()
        };
        let record = record_of(&agent, Some(&run), "work");
        assert_eq!(record.service, "cursor");
        assert_eq!(record.state, CloudSessionState::Finished);
        assert_eq!(record.branches, ["cursor/x"]);
        assert_eq!(record.worker_status, "FINISHED");
        assert_eq!(record.title, "issue-42");
        assert!(record.created_at_ms.is_some() && record.last_event_at_ms.is_some());
        assert!(record.repo.is_empty(), "the repository is a launch fact");
        record.validate().expect("a valid record");
    }

    #[test]
    fn only_claude_codes_commands_are_refused() {
        use super::super::commands::CloudCommands as C;
        let status = C::Status(StatusArgs {
            common: Default::default(),
            id: "bc-1".into(),
        });
        assert!(refusal(&status, false).is_none());
        assert!(routes(&status));
    }
}
