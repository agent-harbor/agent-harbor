// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud --service copilot launch|status|land`: the GitHub Copilot
//! cloud agent (`specs/Cloud-Environments.md` § The Copilot cloud agent
//! route; milestone CENV-M6).
//!
//! The commands are thin: [`CopilotService`] (`ah-cloud-sessions`) runs
//! `gh`; this module turns its answers into registry records (`service =
//! copilot`) and, for `land`, hands the pull request's head branch to
//! CLD-AREQ9's lander ([`super::land`]), which applies the same refusals and
//! gates as for a Claude Code session. `gh` is the one on `PATH`, signed in
//! with `gh auth login`.

use ah_cloud_sessions::CloudService as _;
use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::cloud_service::{Account, Binding, ServiceError, SessionRef, TaskSpec};
use ah_cloud_sessions::copilot::gh::GhCli;
use ah_cloud_sessions::copilot::{
    AgentTask, CopilotService, EnvSecretSource, map_state, repo_slug,
};
use ah_domain_types::cloud_session::{
    CloudSessionRecord, CloudSessionState, MAX_FACT_CHARS, MAX_STATE_DETAIL_CHARS, MAX_TEXT_CHARS,
    MAX_URL_CHARS, is_service_session_id,
};
use serde_json::json;

use super::commands::{
    CloudCommandFailed, CloudCommands, CmdResult, Ctx, LandArgs, StatusArgs, fit_text,
    land_and_report, landable, refuse_not_stopped, warn_unshared,
};
use super::land::{LandRequest, LandSource};
use super::launch::LaunchArgs;
use super::registry::{Registry, Sharing};

/// The account a Copilot session is recorded under when none is given:
/// the `gh` login is the account.
const DEFAULT_ACCOUNT: &str = "default";

/// Run a Copilot command (`refuse_service` has let only these through).
pub(super) async fn run(ctx: &Ctx, command: CloudCommands) -> CmdResult<()> {
    let service = CopilotService::new(Box::new(GhCli::default()), Box::new(EnvSecretSource));
    match command {
        CloudCommands::Launch(args) => launch(ctx, &service, &args).await,
        CloudCommands::Status(args) => status(ctx, &service, &args).await,
        CloudCommands::Land(args) => land(ctx, &service, &args).await,
        _ => Err(CloudCommandFailed::new(
            super::commands::UNSUPPORTED,
            "this command has no Copilot route",
            ctx.json,
        )),
    }
}

fn fail(ctx: &Ctx, error: &ServiceError) -> CloudCommandFailed {
    CloudCommandFailed::new(error.code(), error.to_string(), ctx.json)
}

fn usage(ctx: &Ctx, message: impl Into<String>) -> CloudCommandFailed {
    CloudCommandFailed::new("usage", message, ctx.json)
}

/// A Copilot session id (`gh`'s agent session id) is refused before `gh`
/// is run when it is not one plain word.
fn validate_id(ctx: &Ctx, id: &str) -> CmdResult<()> {
    if is_service_session_id(id) && !id.starts_with('-') {
        Ok(())
    } else {
        Err(CloudCommandFailed::new(
            "invalid_session_id",
            format!("{id:?} is not a Copilot session id"),
            ctx.json,
        ))
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn rfc3339_ms(text: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(text?).ok().map(|t| t.timestamp_millis())
}

/// The registry state of a Copilot task state.
fn registry_state(task: &AgentTask) -> CloudSessionState {
    CloudSessionState::parse(map_state(&task.state).as_str()).unwrap_or(CloudSessionState::Unknown)
}

/// The record of one read of `task`: its observed facts, under `account`.
fn record_of(task: &AgentTask, account: &str) -> CloudSessionRecord {
    let detail = match &task.pull_request_state {
        Some(pr) => format!("{}, pull request {}", task.state, pr.to_ascii_lowercase()),
        None => task.state.clone(),
    };
    CloudSessionRecord {
        session_id: task.id.clone(),
        service: ServiceId::Copilot.as_str().to_owned(),
        url: fit_text(
            task.pull_request_url.as_deref().unwrap_or_default(),
            MAX_URL_CHARS,
        ),
        account: fit_text(account, MAX_FACT_CHARS),
        state: registry_state(task),
        state_detail: fit_text(&detail, MAX_STATE_DETAIL_CHARS),
        worker_status: fit_text(&task.state, MAX_FACT_CHARS),
        title: fit_text(task.name.as_deref().unwrap_or_default(), MAX_TEXT_CHARS),
        created_at_ms: rfc3339_ms(task.created_at.as_deref()),
        last_event_at_ms: rfc3339_ms(task.updated_at.as_deref()),
        observed_at_ms: now_ms(),
        ..CloudSessionRecord::default()
    }
}

/// The account a read records: `--account`, else the one the local record
/// holds, else [`DEFAULT_ACCOUNT`].
async fn account_of(
    ctx: &Ctx,
    registry: &Registry,
    explicit: Option<&str>,
    id: &str,
) -> CmdResult<String> {
    if let Some(label) = explicit.filter(|a| !a.trim().is_empty()) {
        return Ok(label.to_owned());
    }
    let local = registry.get_local(id).await.map_err(|e| ctx.fail_registry(&e))?;
    Ok(local
        .map(|l| l.account)
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| DEFAULT_ACCOUNT.to_owned()))
}

/// Read the task and record the read; answers the task, its registry state
/// and how the record was shared.
async fn read_and_record(
    ctx: &Ctx,
    service: &CopilotService,
    registry: &Registry,
    id: &str,
    account: Option<&str>,
) -> CmdResult<(AgentTask, CloudSessionState, Sharing)> {
    let mut task = service.view(id).await.map_err(|e| fail(ctx, &e))?;
    if task.id.is_empty() {
        task.id = id.to_owned();
    }
    let account = account_of(ctx, registry, account, id).await?;
    let record = record_of(&task, &account);
    let state = record.state;
    let written = registry.record(&record).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    Ok((task, state, written.sharing))
}

/// `ah cloud --service copilot launch`.
async fn launch(ctx: &Ctx, service: &CopilotService, args: &LaunchArgs) -> CmdResult<()> {
    let prompt = if args.prompt == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .map_err(|e| usage(ctx, format!("the prompt could not be read from stdin: {e}")))?;
        text
    } else {
        args.prompt.clone()
    };
    let [repo] = args.repos.as_slice() else {
        return Err(usage(
            ctx,
            "a Copilot task has one repository; give one --repo",
        ));
    };
    let Some(slug) = repo_slug(repo) else {
        return Err(usage(
            ctx,
            format!("{repo:?} is not an owner/name GitHub repository"),
        ));
    };
    if args.issue.is_some() {
        return Err(usage(
            ctx,
            "--issue is for patch bundles of a Claude Code session; a Copilot task opens a pull request",
        ));
    }
    for (name, value) in [("--batch", &args.batch), ("--task-key", &args.task_key)] {
        if value.trim().is_empty()
            || value.chars().any(char::is_control)
            || value.chars().count() > MAX_FACT_CHARS
        {
            return Err(usage(
                ctx,
                format!("{name} must be one line of 1 to {MAX_FACT_CHARS} characters"),
            ));
        }
    }
    let account = if args.account == "auto" || args.account.trim().is_empty() {
        DEFAULT_ACCOUNT.to_owned()
    } else {
        args.account.clone()
    };
    let binding = Binding {
        service: ServiceId::Copilot,
        account: account.clone(),
        environment: String::new(),
        environment_id: slug.clone(),
        digest: String::new(),
        applied_at_ms: 0,
        allow_unfit: false,
    };
    let task = TaskSpec {
        prompt,
        repos: vec![slug.clone()],
        batch_id: args.batch.clone(),
        task_key: args.task_key.clone(),
        revision: args.revision.clone(),
    };
    let session: SessionRef = service
        .launch(&Account(account.clone()), &binding, &task)
        .await
        .map_err(|e| fail(ctx, &e))?;

    let registry = ctx.registry().await?;
    let record = CloudSessionRecord {
        session_id: session.session_id.clone(),
        service: ServiceId::Copilot.as_str().to_owned(),
        account: fit_text(&account, MAX_FACT_CHARS),
        repo: fit_text(&format!("https://github.com/{slug}"), MAX_URL_CHARS),
        revision: fit_text(args.revision.as_deref().unwrap_or_default(), MAX_FACT_CHARS),
        batch_id: args.batch.clone(),
        task_key: args.task_key.clone(),
        launch_host: fit_text(
            gethostname::gethostname().to_string_lossy().trim(),
            MAX_FACT_CHARS,
        ),
        state: CloudSessionState::Running,
        state_detail: "launched".to_owned(),
        observed_at_ms: now_ms(),
        ..CloudSessionRecord::default()
    };
    let written = registry.record(&record).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    if ctx.json {
        return ctx.print_json(&json!({
            "session_id": session.session_id,
            "service": ServiceId::Copilot,
            "account": account,
            "repo": slug,
            "state": CloudSessionState::Running,
            "registry": written.sharing,
        }));
    }
    ctx.print_line(format!(
        "launched {} on copilot in {slug}",
        session.session_id
    ))
}

/// `ah cloud --service copilot status <id>`.
async fn status(ctx: &Ctx, service: &CopilotService, args: &StatusArgs) -> CmdResult<()> {
    validate_id(ctx, &args.id)?;
    let registry = ctx.registry().await?;
    let (task, state, sharing) = read_and_record(
        ctx,
        service,
        &registry,
        &args.id,
        args.common.account.as_deref(),
    )
    .await?;
    if ctx.json {
        return ctx.print_json(&json!({
            "id": args.id,
            "service": ServiceId::Copilot,
            "state": state,
            "state_detail": task.state,
            "title": task.name,
            "repository": task.repository,
            "pull_request": task.pull_request_url,
            "pull_request_state": task.pull_request_state,
            "updated_at": task.updated_at,
            "registry": sharing,
        }));
    }
    ctx.print_line(format!(
        "{}\t{state}\t{}\t{}",
        args.id,
        task.state,
        task.pull_request_url.as_deref().unwrap_or("-")
    ))
}

/// `ah cloud --service copilot land <id>`: the task's pull request head,
/// landed by CLD-AREQ9's lander.
async fn land(ctx: &Ctx, service: &CopilotService, args: &LandArgs) -> CmdResult<()> {
    validate_id(ctx, &args.id)?;
    if args.bundle.is_some() || args.bundle_from_session.is_some() {
        return Err(usage(
            ctx,
            "a Copilot task's result is a pull request; --bundle and --bundle-from-session do not apply",
        ));
    }
    let mut request = LandRequest {
        session_id: args.id.clone(),
        checkout: args.checkout.clone(),
        remote: args.remote.clone(),
        to: args.to.clone(),
        source: LandSource::Branch(args.branch.clone()),
        session_repo: None,
        session_branches: Vec::new(),
        host: gethostname::gethostname().to_string_lossy().trim().to_owned(),
        echo_push_output: !ctx.json,
    };
    super::land::validate_request(&request).map_err(|e| usage(ctx, e.to_string()))?;

    let registry = ctx.registry().await?;
    let (task, state, sharing) = read_and_record(
        ctx,
        service,
        &registry,
        &args.id,
        args.common.account.as_deref(),
    )
    .await?;
    if !landable(state) {
        return Err(refuse_not_stopped(ctx, &args.id, state, &sharing)?);
    }
    let Some(url) = task.pull_request_url.filter(|u| !u.is_empty()) else {
        let message = format!("no_branch: Copilot task {} has no pull request", args.id);
        if ctx.json {
            ctx.print_json(&json!({
                "session_id": args.id, "status": "refused", "refusal": "no_branch",
                "state": state, "steps": [], "registry": sharing,
            }))?;
        }
        return Err(CloudCommandFailed {
            answered: true,
            ..CloudCommandFailed::new("land_refused", message, ctx.json)
        });
    };
    let head = service.pull_request(&url).await.map_err(|e| fail(ctx, &e))?;
    // The branch is a launch-independent observed fact: record it, so the
    // registry shows what will be landed.
    let observed = CloudSessionRecord {
        session_id: args.id.clone(),
        service: ServiceId::Copilot.as_str().to_owned(),
        branches: vec![fit_text(&head.branch, MAX_FACT_CHARS)],
        ..CloudSessionRecord::default()
    };
    let written = registry.record(&observed).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    request.session_repo = Some(head.repo_url);
    request.session_branches = vec![head.branch];
    land_and_report(ctx, &registry, &request, ServiceId::Copilot.as_str()).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_records_copilot_facts() {
        let task: AgentTask = serde_json::from_value(json!({
            "id": "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d",
            "name": "Fix it",
            "state": "completed",
            "repository": "o/r",
            "pullRequestUrl": "https://github.com/o/r/pull/3",
            "pullRequestState": "OPEN",
            "createdAt": "2026-12-17T10:00:00Z",
            "updatedAt": "2026-12-17T10:05:00Z",
        }))
        .unwrap();
        let r = record_of(&task, "default");
        assert_eq!(r.service, "copilot");
        assert_eq!(r.state, CloudSessionState::Finished);
        assert_eq!(r.state_detail, "completed, pull request open");
        assert_eq!(r.url, "https://github.com/o/r/pull/3");
        assert_eq!(r.created_at_ms, Some(1_797_501_600_000));
        r.validate().expect("the record is one the registry accepts");
    }
}
