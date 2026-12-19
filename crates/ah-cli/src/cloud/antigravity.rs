// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud --service antigravity launch|status|land`: Antigravity remote
//! agents (`specs/Cloud-Environments.md` § Antigravity's `CloudService`,
//! § Commands; milestone CENV-M8).
//!
//! The commands are thin: [`AntigravityService`] (`ah-cloud-sessions`)
//! drives `agy --remote-agent` in a pty; this module turns its answers into
//! registry records (`service = antigravity`) and, for `land`, hands the
//! branch the task's VM pushed to CLD-AREQ9's lander ([`super::land`]),
//! which applies the same refusals and gates as for a Claude Code session.
//!
//! * `launch` runs in the remote project of the environment `--environment`
//!   names (its binding from `ah cloud env apply --service antigravity`);
//!   the task pushes `ah/antigravity/<task key>` to its one `--repo`.
//! * `status` follows the conversation once (`poll` from an empty cursor) and
//!   records the state it maps to.
//! * `land` lands the pushed branch from the repository the service read it
//!   in (`AH_ANTIGRAVITY_GIT_BASE`, default GitHub).
//!
//! Every other session command has no Antigravity route and is refused with
//! `unsupported` (exit 18) by [`refusal`], naming the ones that run.

use ah_cloud_sessions::ServiceId;
use ah_cloud_sessions::antigravity::AntigravityService;
use ah_cloud_sessions::cloud_service::{
    Account, CloudService as _, Cursor as PollCursor, ServiceError, SessionRef, TaskResult,
    TaskSpec,
};
use ah_cloud_sessions::state::CloudState;
use ah_domain_types::cloud_session::{
    CloudSessionRecord, CloudSessionState, MAX_FACT_CHARS, MAX_STATE_DETAIL_CHARS, MAX_URL_CHARS,
    is_service_session_id,
};
use serde_json::json;

use super::commands::{
    CloudCommandFailed, CloudCommands, CmdResult, Ctx, DEFAULT_ACCOUNT, LandArgs, StatusArgs,
    UNSUPPORTED, fit_text, land_request, one_line, refuse_unstopped, run_land, warn_unshared,
};
use super::launch::LaunchArgs;
use super::registry::{Registry, Sharing};

/// The registry's name of the service.
const SERVICE: &str = "antigravity";

/// Whether `command` runs through this module under `--service antigravity`.
pub(super) fn routes(command: &CloudCommands) -> bool {
    matches!(
        command,
        CloudCommands::Launch(_) | CloudCommands::Status(_) | CloudCommands::Land(_)
    )
}

/// The refusal of a session command Antigravity has no route for; `None`
/// when it has one. (`env`, `fit` and `list --registry` are service-neutral
/// and are let through before this is asked.)
pub(super) fn refusal(command: &CloudCommands, json: bool) -> Option<CloudCommandFailed> {
    if routes(command) {
        return None;
    }
    let name = super::commands::command_name(command);
    Some(CloudCommandFailed::new(
        UNSUPPORTED,
        format!(
            "`ah cloud {name}` has no Antigravity route; on antigravity, `ah cloud` runs launch, \
             status and land"
        ),
        json,
    ))
}

/// Run an Antigravity command ([`routes`] holds for it).
pub(super) async fn run(ctx: &Ctx, command: CloudCommands) -> CmdResult<()> {
    let service = super::env::antigravity_service(ctx.json)?;
    match command {
        CloudCommands::Launch(args) => launch(ctx, &service, &args).await,
        CloudCommands::Status(args) => status(ctx, &service, &args).await,
        CloudCommands::Land(args) => land(ctx, &service, &args).await,
        other => Err(refusal(&other, ctx.json).unwrap_or_else(|| {
            CloudCommandFailed::new(
                UNSUPPORTED,
                "antigravity has no route for this command",
                ctx.json,
            )
        })),
    }
}

fn fail(ctx: &Ctx, error: &ServiceError) -> CloudCommandFailed {
    CloudCommandFailed::new(error.code(), error.to_string(), ctx.json)
}

fn usage(ctx: &Ctx, message: impl Into<String>) -> CloudCommandFailed {
    CloudCommandFailed::new("usage", message, ctx.json)
}

/// A conversation id is refused before agy is started when it is not one
/// plain word (it becomes agy's `--conversation=<id>` argument).
fn validate_id(ctx: &Ctx, id: &str) -> CmdResult<()> {
    if is_service_session_id(id) && !id.starts_with('-') {
        Ok(())
    } else {
        Err(CloudCommandFailed::new(
            "invalid_session_id",
            format!(
                "{:?} is not an Antigravity conversation id",
                id.chars().take(80).collect::<String>()
            ),
            ctx.json,
        ))
    }
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn session(account: &str, id: &str) -> SessionRef {
    SessionRef {
        service: ServiceId::Antigravity,
        account: account.to_owned(),
        session_id: id.to_owned(),
    }
}

/// The registry state of a followed conversation's state (the two enums
/// share their spelling).
fn registry_state(state: CloudState) -> CloudSessionState {
    CloudSessionState::parse(state.as_str()).unwrap_or(CloudSessionState::Unknown)
}

/// The record of one read: the state, its detail, under `account`.
fn record_of(id: &str, state: CloudState, detail: &str, account: &str) -> CloudSessionRecord {
    CloudSessionRecord {
        session_id: id.to_owned(),
        service: SERVICE.to_owned(),
        account: fit_text(account, MAX_FACT_CHARS),
        state: registry_state(state),
        state_detail: fit_text(detail, MAX_STATE_DETAIL_CHARS),
        observed_at_ms: now_ms(),
        ..CloudSessionRecord::default()
    }
}

/// The account a read records: `--account`, else the one the launch
/// recorded, else [`DEFAULT_ACCOUNT`].
async fn account_of(
    ctx: &Ctx,
    service: &AntigravityService,
    explicit: Option<&str>,
    id: &str,
) -> CmdResult<String> {
    if let Some(label) = explicit.map(str::trim).filter(|a| !a.is_empty()) {
        return Ok(label.to_owned());
    }
    let launched = service.launched(id).map_err(|e| fail(ctx, &e))?;
    Ok(launched
        .map(|l| l.account)
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| DEFAULT_ACCOUNT.to_owned()))
}

/// Follow the conversation once and record the read; answers its state, the
/// state's detail and how the record was shared.
async fn read_and_record(
    ctx: &Ctx,
    service: &AntigravityService,
    registry: &Registry,
    id: &str,
    account: &str,
) -> CmdResult<(CloudState, String, Sharing)> {
    let (events, _) = service
        .poll(&session(account, id), PollCursor::default())
        .await
        .map_err(|e| fail(ctx, &e))?;
    // From an empty cursor a poll reports the current state; none would be
    // a service that read nothing, which is `unknown` (CENV-AREQ4).
    let (state, detail) = events
        .last()
        .map(|e| (e.state, e.detail.clone()))
        .unwrap_or((CloudState::Unknown, "agy reported no state".to_owned()));
    let record = record_of(id, state, &detail, account);
    let written = registry.record(&record).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    Ok((state, detail, written.sharing))
}

/// `ah cloud --service antigravity launch`.
async fn launch(ctx: &Ctx, service: &AntigravityService, args: &LaunchArgs) -> CmdResult<()> {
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
            "an Antigravity task pushes to one repository; give one --repo owner/name",
        ));
    };
    if args.issue.is_some() {
        return Err(usage(
            ctx,
            "--issue is for patch bundles of a Claude Code session; an Antigravity task pushes a branch",
        ));
    }
    if args.revision.is_some() {
        return Err(usage(
            ctx,
            "--revision does not apply: an Antigravity task starts on its remote project's repositories",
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
    let account = match args.account.trim() {
        "" | "auto" => DEFAULT_ACCOUNT.to_owned(),
        label => label.to_owned(),
    };
    // The remote project is the environment's binding: a launch without
    // one would run in whatever project agy has current.
    let Some(env) = &args.environment else {
        return Err(usage(
            ctx,
            "name the environment the task runs in with --environment <env> (its remote project \
             is written by `ah cloud env apply <env> --service antigravity`)",
        ));
    };
    let binding = super::env::binding_store(ctx.json)?
        .get(ServiceId::Antigravity, &account, env)
        .map_err(|e| CloudCommandFailed::new("registry", e.to_string(), ctx.json))?
        .ok_or_else(|| {
            CloudCommandFailed::new(
                "not_applied",
                format!(
                    "environment {env} is not applied to antigravity account {account}; run \
                     `ah cloud env apply {env} --service antigravity --account {account}` first"
                ),
                ctx.json,
            )
        })?;
    let task = TaskSpec {
        prompt,
        repos: vec![repo.clone()],
        batch_id: args.batch.clone(),
        task_key: args.task_key.clone(),
    };
    let launched = service
        .launch(&Account(account.clone()), &binding, &task)
        .await
        .map_err(|e| fail(ctx, &e))?;
    let branch = service
        .launched(&launched.session_id)
        .map_err(|e| fail(ctx, &e))?
        .map(|l| l.branch)
        .unwrap_or_default();

    let registry = ctx.registry().await?;
    let record = CloudSessionRecord {
        session_id: launched.session_id.clone(),
        service: SERVICE.to_owned(),
        account: fit_text(&account, MAX_FACT_CHARS),
        repo: fit_text(&service.repo_url(repo), MAX_URL_CHARS),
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
            "project": binding.environment_id,
            "repo": repo,
            "branch": branch,
            "state": CloudSessionState::Running,
            "registry": written.sharing,
        }));
    }
    ctx.print_line(format!(
        "launched {} on antigravity in project {} (pushes {branch} to {repo})",
        launched.session_id, binding.environment_id
    ))
}

/// `ah cloud --service antigravity status <id>`.
async fn status(ctx: &Ctx, service: &AntigravityService, args: &StatusArgs) -> CmdResult<()> {
    validate_id(ctx, &args.id)?;
    let account = account_of(ctx, service, args.common.account.as_deref(), &args.id).await?;
    let registry = ctx.registry().await?;
    let (state, detail, sharing) =
        read_and_record(ctx, service, &registry, &args.id, &account).await?;
    let launched = service.launched(&args.id).map_err(|e| fail(ctx, &e))?;
    if ctx.json {
        return ctx.print_json(&json!({
            "id": args.id,
            "service": SERVICE,
            "state": registry_state(state),
            "state_detail": detail,
            "project": launched.as_ref().map(|l| &l.project),
            "repo": launched.as_ref().map(|l| &l.repo),
            "branch": launched.as_ref().map(|l| &l.branch),
            "registry": sharing,
        }));
    }
    ctx.print_line(format!(
        "{}\t{}\t{}",
        args.id,
        registry_state(state),
        one_line(&detail)
    ))
}

/// `ah cloud --service antigravity land <id>`: the branch the task's VM
/// pushed, landed by CLD-AREQ9's lander.
async fn land(ctx: &Ctx, service: &AntigravityService, args: &LandArgs) -> CmdResult<()> {
    validate_id(ctx, &args.id)?;
    if args.bundle.is_some() || args.bundle_from_session.is_some() {
        return Err(usage(
            ctx,
            "an Antigravity task's result is a pushed branch; --bundle and --bundle-from-session do not apply",
        ));
    }
    let mut request = land_request(ctx, args)?;
    let account = account_of(ctx, service, args.common.account.as_deref(), &args.id).await?;
    let registry = ctx.registry().await?;
    let (state, _, sharing) = read_and_record(ctx, service, &registry, &args.id, &account).await?;
    refuse_unstopped(ctx, &args.id, registry_state(state), &sharing)?;
    let result = service.result(&session(&account, &args.id)).await.map_err(|e| fail(ctx, &e))?;
    let TaskResult::Branch {
        repo: Some(repo),
        branch,
    } = result
    else {
        let message = format!(
            "no_branch: Antigravity conversation {} has pushed no branch",
            args.id
        );
        if ctx.json {
            ctx.print_json(&json!({
                "session_id": args.id, "status": "refused", "refusal": "no_branch",
                "state": registry_state(state), "steps": [], "registry": sharing,
            }))?;
        }
        return Err(CloudCommandFailed {
            answered: true,
            ..CloudCommandFailed::new("land_refused", message, ctx.json)
        });
    };
    // The branch is an observed fact: record it, so the registry shows what
    // will be landed.
    let observed = CloudSessionRecord {
        session_id: args.id.clone(),
        service: SERVICE.to_owned(),
        branches: vec![fit_text(&branch, MAX_FACT_CHARS)],
        ..CloudSessionRecord::default()
    };
    let written = registry.record(&observed).await.map_err(|e| ctx.fail_registry(&e))?;
    warn_unshared(&written.sharing);
    request.session_repo = Some(service.repo_url(&repo));
    request.session_branches = vec![branch];
    run_land(ctx, &request, &registry, SERVICE).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_records_antigravity_facts() {
        let r = record_of(
            "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d",
            CloudState::Finished,
            "branch ah/antigravity/k at abc",
            "default",
        );
        assert_eq!(r.service, "antigravity");
        assert_eq!(r.state, CloudSessionState::Finished);
        assert_eq!(r.state_detail, "branch ah/antigravity/k at abc");
        r.validate().expect("the record is one the registry accepts");
    }

    #[test]
    fn every_fixed_state_has_a_registry_state() {
        for state in CloudState::ALL {
            assert_eq!(registry_state(state).to_string(), state.as_str(), "{state}");
        }
    }
}
