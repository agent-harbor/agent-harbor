// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah cloud preflight`: the per-account checks before a batch
//! (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "`ah cloud preflight`
//! (CLD-AREQ5)").
//!
//! The checks run in a fixed order, each under a stable name
//! ([`LOGIN`], [`GITHUB`], [`REPO_ACCESS`], [`CANARY`], [`HEADROOM`]). The
//! first failure ends the account's preflight: the checks after it are
//! `skipped`, and the record names the failed check.
//!
//! [`run_preflight`] runs them over a [`PreflightEnv`], which supplies the
//! account's login, the API client, the canary (launched through the
//! launcher by the caller, because it needs the host gate and the
//! registry) and the account's usage reading. The evaluation of each answer
//! is a pure function here, so it is tested on its own.

use std::future::Future;

use ah_domain_types::cloud_account::{
    CloudAccountUsageRecord, CloudCheckStatus, CloudPreflightCheck, CloudPreflightRecord,
    MAX_CHECK_DETAIL_CHARS,
};
use serde_json::Value;

use crate::api::Event;
use crate::client::{CloudClient, GithubConnection, RepoAccess};
use crate::error::CloudError;
use crate::login::{AccountLogin, LoginError};
use crate::repo_url::repo_identity;
use crate::state::CloudState;
use crate::usage::{SessionShare, staleness, window_has_headroom};

/// The login check.
pub const LOGIN: &str = "login";
/// The GitHub-connection check.
pub const GITHUB: &str = "github";
/// The repository-access check.
pub const REPO_ACCESS: &str = "repo-access";
/// The canary check: the session pushes, the launch host deletes.
pub const CANARY: &str = "canary";
/// The usage-headroom check.
pub const HEADROOM: &str = "headroom";
/// Every check, in the order it runs.
pub const CHECKS: [&str; 5] = [LOGIN, GITHUB, REPO_ACCESS, CANARY, HEADROOM];

/// What one check found: `Ok(detail)` passes, `Err(detail)` fails.
pub type CheckOutcome = Result<String, String>;

/// The branch the canary of `account` pushes (and the launch host deletes).
pub fn canary_branch(account: &str) -> String {
    format!("claude/canary-{account}")
}

/// The canary session's task (spec § `ah cloud preflight`, `canary`). The
/// session only pushes: cloud sessions cannot delete branches or push tags
/// (their GitHub proxy refuses both; measured in the November 2026 manual
/// run), so the launch host deletes the branch afterwards.
pub fn canary_prompt(account: &str) -> String {
    let branch = canary_branch(account);
    format!(
        "This is an Agent Harbor preflight canary; change no file. Run exactly these steps \
         and nothing else: (1) `git fetch origin` and find the remote's default branch; \
         (2) `git push origin refs/remotes/origin/<default branch>:refs/heads/{branch}` to \
         push that branch's tip under the name {branch}; (3) reply with one line: CANARY \
         DONE, or CANARY FAILED and the reason. Do not delete the branch: Agent Harbor \
         deletes it."
    )
}

/// The probe session's task (spec § Depletion policy, "The probe").
pub const PROBE_PROMPT: &str = "This is an Agent Harbor usage probe. Change nothing and run no command; reply with the single word OK.";

/// `login`: the material, then one page of sessions read with it.
pub fn evaluate_login(
    login: Result<&AccountLogin, &LoginError>,
    list: Option<&Result<(), CloudError>>,
    now_ms: i64,
) -> CheckOutcome {
    let login = login.map_err(ToString::to_string)?;
    let missing = login.missing_scopes();
    if !missing.is_empty() {
        return Err(format!(
            "the login lacks the scope {} (a full claude.ai login is needed, not a setup-token)",
            missing.join(", ")
        ));
    }
    if login.is_expired(now_ms) {
        return Err("the login has expired".to_owned());
    }
    if login.organization_uuid.is_none() {
        return Err("the account's .claude.json names no organizationUuid".to_owned());
    }
    match list {
        Some(Ok(())) => Ok("full login; the session list answers".to_owned()),
        Some(Err(e)) => Err(format!("the session list failed: {e}")),
        None => Err("the session list was not read".to_owned()),
    }
}

/// `github`: the account's GitHub connection.
pub fn evaluate_github(answer: &Result<GithubConnection, CloudError>) -> CheckOutcome {
    match answer {
        Ok(c) if c.is_authenticated => Ok(format!(
            "GitHub connected ({})",
            c.auth_source.as_deref().unwrap_or("source not given")
        )),
        Ok(_) => Err(
            "the claude.ai account has no GitHub connection (connect it at https://claude.ai/code/onboarding)"
                .to_owned(),
        ),
        Err(e) => Err(format!("the GitHub connection could not be read: {e}")),
    }
}

/// `repo-access` for one repository (`host/owner/name`). `token_synced` is
/// the `github` check's answer: the CLI accepts a synced token where the app
/// is not installed.
pub fn evaluate_repo_access(
    repo: &str,
    answer: &Result<RepoAccess, CloudError>,
    token_synced: bool,
) -> CheckOutcome {
    match answer {
        Ok(RepoAccess::AppInstalled) => Ok(format!("{repo}: app installed")),
        Ok(RepoAccess::AppNotInstalled) if token_synced => {
            Ok(format!("{repo}: app not installed; GitHub token synced"))
        }
        Ok(RepoAccess::AppNotInstalled) => Err(format!(
            "{repo}: the Claude GitHub app is not installed and no GitHub token is synced"
        )),
        Ok(RepoAccess::Undetermined) => Err(format!(
            "{repo}: the app's install state is undetermined (failing closed; retry later)"
        )),
        Ok(RepoAccess::GithubNotConnected) => Err(format!(
            "{repo}: the claude.ai account has no GitHub connection"
        )),
        Ok(RepoAccess::RepoNotFound) => Err(format!(
            "{repo}: GitHub shows no such repository to the account"
        )),
        Ok(RepoAccess::Refused { status, message }) => {
            Err(format!("{repo}: HTTP {status}: {message}"))
        }
        Err(e) => Err(format!("{repo}: {e}")),
    }
}

/// What the canary session ended as (the half the session reports).
#[derive(Debug, Clone, PartialEq)]
pub struct CanarySession {
    /// The session id, when one was created.
    pub session_id: Option<String>,
    /// The state it stopped in, `None` when it did not stop in time.
    pub state: Option<CloudState>,
    /// `current_branches` names the canary branch.
    pub branch_recorded: bool,
    /// Its events show a successful push of the canary branch.
    pub push_seen: bool,
}

/// What the canary found: the session's half and the launch host's.
#[derive(Debug, Clone, PartialEq)]
pub struct CanaryRun {
    /// The session id, when one was created.
    pub session_id: Option<String>,
    /// The state it stopped in, `None` when it did not stop in time.
    pub state: Option<CloudState>,
    /// `current_branches` names the canary branch.
    pub branch_recorded: bool,
    /// Its events show a successful push of the canary branch.
    pub push_seen: bool,
    /// `git ls-remote` listed the canary branch after the session stopped.
    pub branch_listed: bool,
    /// The launch host's deletion of the branch: `None` when it was not
    /// attempted (the branch was not listed), `Err` names why it failed.
    pub host_delete: Option<Result<(), String>>,
    /// `git ls-remote` still lists the branch after the host's deletion.
    pub branch_still_listed: bool,
}

/// The canary repository as the launch host reaches it, with the host's own
/// git credentials (never a session's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanaryRemote {
    url: String,
}

impl CanaryRemote {
    /// The remote at `url` (`https://github.com/<owner>/<name>`, or a path
    /// in tests). A URL that git would read as an option is refused.
    pub fn new(url: impl Into<String>) -> Result<Self, String> {
        let url = url.into();
        if url.trim().is_empty() || url.starts_with('-') {
            return Err(format!("{url:?} is not a canary repository URL"));
        }
        Ok(Self { url })
    }

    /// Whether `git ls-remote --heads <url> refs/heads/<branch>` lists the
    /// branch.
    pub fn listed(&self, branch: &str) -> Result<bool, String> {
        let output = host_git(
            None,
            &[
                "ls-remote",
                "--heads",
                "--",
                &self.url,
                &format!("refs/heads/{branch}"),
            ],
        )?;
        Ok(!output.trim().is_empty())
    }

    /// Deletes `refs/heads/<branch>` from the remote (`git push <url>
    /// :refs/heads/<branch>`). `git push` needs a repository to run in, so
    /// it runs in an empty scratch repository that is removed afterwards.
    pub fn delete(&self, branch: &str) -> Result<(), String> {
        let scratch = tempfile::Builder::new()
            .prefix("ah-canary-")
            .tempdir()
            .map_err(|e| format!("cannot create a scratch repository: {}", e.kind()))?;
        host_git(Some(scratch.path()), &["init", "-q", "--bare"])?;
        host_git(
            Some(scratch.path()),
            &[
                "push",
                "--quiet",
                &self.url,
                &format!(":refs/heads/{branch}"),
            ],
        )
        .map(|_| ())
    }
}

/// Runs `git <args>` (in `dir` when given) with no terminal prompt; answers
/// stdout, or the last three lines of stderr with URLs redacted (a refused
/// push ends with "failed to push some refs"; the server's reason, such as
/// `! [remote rejected]` and its `remote:` lines, comes before it).
fn host_git(dir: Option<&std::path::Path>, args: &[&str]) -> Result<String, String> {
    use ah_process_output::ReliableOutput as _;
    let mut command = std::process::Command::new("git");
    if let Some(dir) = dir {
        command.arg("-C").arg(dir);
    }
    let output = command
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .reliable_output()
        .map_err(|e| format!("git could not be run: {e}"))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(3)..].join("; ");
    Err(format!(
        "git {} failed: {}",
        args.first().copied().unwrap_or(""),
        crate::repo_url::redact_urls_in(&tail)
    ))
}

/// The canary of `branch` in `remote` (spec § `ah cloud preflight`,
/// `canary`): the launch host deletes a leftover branch of that name first
/// (so a listing afterwards can only be the session's push), `session`
/// launches the session and follows it to its end, then the host lists the
/// branch and, when it is there, deletes it and lists it again. `Err` when
/// the canary could not run: the leftover could not be deleted, the session
/// could not be launched, or a listing failed.
pub async fn run_canary<F, Fut>(
    remote: &CanaryRemote,
    branch: &str,
    session: F,
) -> Result<CanaryRun, String>
where
    F: FnOnce() -> Fut,
    Fut: Future<Output = Result<CanarySession, String>>,
{
    if remote.listed(branch)? {
        remote
            .delete(branch)
            .map_err(|why| format!("the leftover {branch} could not be deleted: {why}"))?;
    }
    let session = session().await?;
    let branch_listed = remote.listed(branch)?;
    let (host_delete, branch_still_listed) = if branch_listed {
        let deleted = remote.delete(branch);
        let still = remote.listed(branch)?;
        (Some(deleted), still)
    } else {
        (None, false)
    };
    Ok(CanaryRun {
        session_id: session.session_id,
        state: session.state,
        branch_recorded: session.branch_recorded,
        push_seen: session.push_seen,
        branch_listed,
        host_delete,
        branch_still_listed,
    })
}

/// `canary`: `run` is what [`run_canary`] found (`Err` names why the canary
/// could not run). It passes when the session stopped `finished` or `idle`,
/// recorded or showed the push, the remote listed the branch, and the
/// launch host deleted it.
pub fn evaluate_canary(account: &str, run: Result<&CanaryRun, &str>) -> CheckOutcome {
    let branch = canary_branch(account);
    let run = run.map_err(|why| format!("the canary could not run: {why}"))?;
    let id = run.session_id.as_deref().unwrap_or("(no session)");
    match run.state {
        None => return Err(format!("the canary session {id} did not stop in time")),
        Some(CloudState::Finished | CloudState::Idle) => {}
        Some(CloudState::WaitingGithub) => {
            return Err(format!(
                "the canary session {id} cannot push: it waits on the repository-attach approval"
            ));
        }
        Some(other) => {
            return Err(format!("the canary session {id} ended {}", other.as_str()));
        }
    }
    if !run.branch_listed {
        return Err(format!(
            "the canary session {id} did not push {branch} (git ls-remote does not list it)"
        ));
    }
    if !(run.branch_recorded || run.push_seen) {
        return Err(format!(
            "{branch} is listed, but the canary session {id} records no push of it"
        ));
    }
    match &run.host_delete {
        Some(Ok(())) if !run.branch_still_listed => {}
        Some(Err(why)) => {
            return Err(format!(
                "the canary session {id} pushed {branch}, but the launch host could not delete \
                 it: {why}"
            ));
        }
        _ => {
            return Err(format!(
                "the canary session {id} pushed {branch}, but it is still listed after the \
                 launch host deleted it"
            ));
        }
    }
    Ok(format!(
        "session {id} pushed {branch}; the launch host deleted it"
    ))
}

/// Whether `events` show a successful push of `branch`: a tool call whose
/// command holds `push` and the branch (and is not a deletion), answered by
/// a tool result that is not an error.
pub fn canary_push_seen(events: &[Event], branch: &str) -> bool {
    let mut pushes: Vec<String> = Vec::new();
    for event in events {
        let Some(Value::Array(blocks)) = event.payload.pointer("/message/content") else {
            continue;
        };
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("tool_use") => {
                    let command = block.pointer("/input/command").and_then(Value::as_str);
                    let id = block.get("id").and_then(Value::as_str);
                    if let (Some(command), Some(id)) = (command, id) {
                        let deletes = command.contains("--delete") || command.contains(" :refs/");
                        if command.contains("push") && command.contains(branch) && !deletes {
                            pushes.push(id.to_owned());
                        }
                    }
                }
                Some("tool_result") => {
                    let id = block.get("tool_use_id").and_then(Value::as_str);
                    let error = block.get("is_error").and_then(Value::as_bool) == Some(true);
                    if !error && id.is_some_and(|id| pushes.iter().any(|p| p == id)) {
                        return true;
                    }
                }
                _ => {}
            }
        }
    }
    false
}

/// The newest `rate_limit_event` of `events` with its `created_at` in epoch
/// ms (the reading's observation time).
pub fn newest_rate_limit(events: &[Event]) -> Option<(&Value, Option<i64>)> {
    events
        .iter()
        .filter(|e| e.kind() == Some("rate_limit_event"))
        .max_by_key(|e| e.sequence_num)
        .map(|e| {
            (
                e.payload.get("rate_limit_info").unwrap_or(&Value::Null),
                e.created_at.as_deref().and_then(crate::api::timestamp_ms),
            )
        })
}

/// `headroom` (spec § `ah cloud preflight`): the `seven_day` window keeps
/// the floor after the batch, the `five_hour` window has headroom above it.
pub fn evaluate_headroom(
    reading: Option<&CloudAccountUsageRecord>,
    batch_size: u32,
    floor: f64,
    share: &SessionShare,
    now_ms: i64,
) -> CheckOutcome {
    if let Some(stale) = staleness(reading, now_ms) {
        return Err(stale.describe());
    }
    let reading = reading.ok_or_else(|| "no usage reading".to_owned())?;
    let Some(seven) = &reading.seven_day else {
        return Err("the usage reading lacks the seven_day window".to_owned());
    };
    // No five_hour window: the account has no five-hour cap.
    let five = reading.five_hour.as_ref();
    if let Some(five) = five.filter(|five| !window_has_headroom(five, floor)) {
        return Err(format!(
            "five_hour at {:.1}% ({}) leaves no headroom above the floor {:.1}%",
            five.utilization * 100.0,
            if five.status.is_empty() {
                "no status"
            } else {
                &five.status
            },
            floor * 100.0
        ));
    }
    let after = seven.utilization + f64::from(batch_size) * share.value;
    if seven.status == crate::usage::REJECTED || !crate::usage::above_floor(after, floor) {
        return Err(format!(
            "seven_day at {:.1}% plus {batch_size} sessions × {:.2}% ({}) leaves no headroom above the floor {:.1}%",
            seven.utilization * 100.0,
            share.value * 100.0,
            share.source,
            floor * 100.0
        ));
    }
    Ok(format!(
        "five_hour {}, seven_day {:.1}% → {:.1}% after {batch_size} sessions × {:.2}% ({}); floor {:.1}%",
        five.map_or_else(
            || "none (no five-hour cap)".to_owned(),
            |five| format!("{:.1}%", five.utilization * 100.0)
        ),
        seven.utilization * 100.0,
        after * 100.0,
        share.value * 100.0,
        share.source,
        floor * 100.0
    ))
}

/// What a preflight runs with (module docs).
pub trait PreflightEnv {
    /// The current time, epoch ms.
    fn now_ms(&self) -> i64;
    /// The account's login.
    fn login(&self, account: &str) -> Result<AccountLogin, LoginError>;
    /// An API client reading the token of `login`'s config dir.
    fn client(&self, login: &AccountLogin) -> Result<CloudClient, CloudError>;
    /// Launch the canary of `login`'s account and follow it to its end.
    fn canary(&self, login: &AccountLogin) -> impl Future<Output = Result<CanaryRun, String>>;
    /// The account's usage reading (the newest of every source), read after
    /// the canary.
    fn reading(&self, account: &str) -> impl Future<Output = Option<CloudAccountUsageRecord>>;
}

/// The input of one account's preflight.
#[derive(Debug, Clone, PartialEq)]
pub struct PreflightRequest {
    /// The account label.
    pub account: String,
    /// The host running it.
    pub host: String,
    /// The batch's repository URLs.
    pub repos: Vec<String>,
    /// The batch size.
    pub batch_size: u32,
    /// The account's headroom floor.
    pub floor: f64,
    /// The account's session share.
    pub share: SessionShare,
}

/// `text` fitted to a check's detail: one line, bounded, and dropped when it
/// looks like it holds a secret.
pub fn fit_detail(text: &str) -> String {
    let one_line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_CHECK_DETAIL_CHARS)
        .collect();
    if ah_domain_types::secret_patterns::contains_secret(&one_line) {
        "(detail withheld: it looked like it held a secret)".to_owned()
    } else {
        one_line
    }
}

/// The GitHub owner and name of `repo` (`github.com/owner/name`).
fn github_owner_name(identity: &str) -> Option<(&str, &str)> {
    let rest = identity.strip_prefix("github.com/")?;
    let (owner, name) = rest.split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/')).then_some((owner, name))
}

/// The `repo-access` check over `repos` (identities, `github.com/owner/name`)
/// with `client` in the organization `org`: each must pass
/// [`evaluate_repo_access`]; the first failure ends it. `token_synced` is the
/// `github` check's finding. Used by the preflight, and by a launch that
/// adds a repository the account's preflight did not check.
pub async fn check_repo_access(
    client: &CloudClient,
    org: &str,
    repos: &[String],
    token_synced: bool,
) -> CheckOutcome {
    let mut passed = Vec::new();
    for repo in repos {
        let answer = match github_owner_name(repo) {
            Some((owner, name)) => client.repo_access(org, owner, name).await,
            None => return Err(format!("{repo}: not a github.com repository")),
        };
        passed.push(evaluate_repo_access(repo, &answer, token_synced)?);
    }
    Ok(passed.join("; "))
}

/// Runs the checks of one account (module docs) and answers its record.
pub async fn run_preflight<E: PreflightEnv>(
    env: &E,
    request: &PreflightRequest,
) -> CloudPreflightRecord {
    let mut repos: Vec<String> = request.repos.iter().map(|r| repo_identity(r)).collect();
    repos.sort();
    repos.dedup();
    let mut checks: Vec<CloudPreflightCheck> = Vec::new();
    let mut failed: Option<&'static str> = None;
    let mut record =
        |name: &'static str, outcome: CheckOutcome, failed: &mut Option<&'static str>| {
            let (status, detail) = match outcome {
                Ok(detail) => (CloudCheckStatus::Passed, detail),
                Err(detail) => {
                    *failed = Some(name);
                    (CloudCheckStatus::Failed, detail)
                }
            };
            checks.push(CloudPreflightCheck {
                name: name.to_owned(),
                status,
                detail: fit_detail(&detail),
            });
        };

    // login
    let login = env.login(&request.account);
    let mut client = None;
    let list = match &login {
        Ok(l) if l.missing_scopes().is_empty() && l.organization_uuid.is_some() => {
            match env.client(l) {
                Ok(c) => {
                    let answer = c.list_sessions_page(None, &[]).await.map(|_| ());
                    client = Some(c);
                    Some(answer)
                }
                Err(e) => Some(Err(e)),
            }
        }
        _ => None,
    };
    record(
        LOGIN,
        evaluate_login(login.as_ref(), list.as_ref(), env.now_ms()),
        &mut failed,
    );

    // github
    let mut token_synced = false;
    if failed.is_none() {
        if let (Ok(login), Some(client)) = (&login, &client) {
            let org = login.organization_uuid.as_deref().unwrap_or_default();
            let answer = client.github_connection(org).await;
            token_synced = matches!(&answer, Ok(c) if c.is_authenticated);
            record(GITHUB, evaluate_github(&answer), &mut failed);
        }
    }

    // repo-access
    if failed.is_none() {
        if let (Ok(login), Some(client)) = (&login, &client) {
            let org = login.organization_uuid.as_deref().unwrap_or_default();
            let outcome = if repos.is_empty() {
                Err("no repository was given".to_owned())
            } else {
                check_repo_access(client, org, &repos, token_synced).await
            };
            record(REPO_ACCESS, outcome, &mut failed);
        }
    }

    // canary
    if failed.is_none() {
        if let Ok(login) = &login {
            let run = env.canary(login).await;
            record(
                CANARY,
                evaluate_canary(&request.account, run.as_ref().map_err(String::as_str)),
                &mut failed,
            );
        }
    }

    // headroom
    if failed.is_none() {
        let reading = env.reading(&request.account).await;
        record(
            HEADROOM,
            evaluate_headroom(
                reading.as_ref(),
                request.batch_size,
                request.floor,
                &request.share,
                env.now_ms(),
            ),
            &mut failed,
        );
    }

    let failed_name = failed;
    for name in CHECKS {
        if !checks.iter().any(|c| c.name == name) {
            checks.push(CloudPreflightCheck {
                name: name.to_owned(),
                status: CloudCheckStatus::Skipped,
                detail: format!("after {} failed", failed_name.unwrap_or("an earlier check")),
            });
        }
    }
    CloudPreflightRecord {
        account: request.account.clone(),
        host: request.host.clone(),
        checked_at_ms: env.now_ms(),
        passed: failed_name.is_none(),
        failed_check: failed_name.unwrap_or_default().to_owned(),
        repos,
        batch_size: request.batch_size,
        session_share: request.share.value,
        session_share_source: request.share.source.clone(),
        checks,
    }
}

/// Why the preflight gate refuses a launch (spec § `ah cloud launch`, step
/// 2): the stable code and one line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRefusal {
    /// `no_preflight`, `preflight_failed`, `preflight_stale` or
    /// `repo_not_preflighted`.
    pub code: &'static str,
    /// What it found.
    pub message: String,
}

/// The preflight gate: the account's newest preflight record (of any host;
/// `preflights` newest first) passed, is at most `max_age_ms` old at
/// `now_ms`, and checked every repository of `repos` (URLs).
pub fn launch_gate<'a>(
    preflights: &'a [CloudPreflightRecord],
    repos: &[String],
    now_ms: i64,
    max_age_ms: i64,
) -> Result<&'a CloudPreflightRecord, GateRefusal> {
    let newest = preflights.iter().max_by_key(|p| p.checked_at_ms).ok_or_else(|| GateRefusal {
        code: "no_preflight",
        message: "the account has no preflight; run `ah cloud preflight` first".to_owned(),
    })?;
    if !newest.passed {
        return Err(GateRefusal {
            code: "preflight_failed",
            message: format!(
                "the account's newest preflight ({} on {}) failed the {} check",
                newest.checked_at_ms, newest.host, newest.failed_check
            ),
        });
    }
    let age = now_ms - newest.checked_at_ms;
    if age > max_age_ms {
        return Err(GateRefusal {
            code: "preflight_stale",
            message: format!(
                "the account's newest passing preflight is {} minutes old (at most {})",
                age / 60_000,
                max_age_ms / 60_000
            ),
        });
    }
    for repo in repos {
        let identity = repo_identity(repo);
        if !newest.repos.contains(&identity) {
            return Err(GateRefusal {
                code: "repo_not_preflighted",
                message: format!("the account's preflight did not check {identity}"),
            });
        }
    }
    Ok(newest)
}

/// How long the structural checks of a preflight vouch for a claim
/// ([`can_start_sessions`]): 24 hours.
pub const CLAIM_LAUNCHABLE_MAX_AGE_MS: i64 = 24 * 3_600_000;

/// Whether cloud sessions can be started on the account, as a banked-reset
/// claim needs it (CLD-AREQ17: "don't reset accounts before you have the
/// ability to start sessions"; spec § Design: banked resets, the gate's
/// condition 2). Unlike [`launch_gate`], usage does not count: an account at
/// its weekly limit fails every preflight at the canary (the session answers
/// 429 `usage_limit_reached`) or at the headroom check, and that limit is
/// what the claim clears. So it holds when
///
/// * the account's newest preflight with the structural checks
///   ([`LOGIN`], [`GITHUB`], [`REPO_ACCESS`]) is at most `max_age_ms` old at
///   `now_ms` and passed all three; and
/// * some preflight of the account (of any age) passed the [`CANARY`]: a
///   session of the account has pushed through the launcher before.
pub fn can_start_sessions(
    preflights: &[CloudPreflightRecord],
    now_ms: i64,
    max_age_ms: i64,
) -> Result<(), GateRefusal> {
    let passed = |record: &CloudPreflightRecord, name: &str| {
        record
            .checks
            .iter()
            .any(|check| check.name == name && check.status == CloudCheckStatus::Passed)
    };
    let ran = |record: &CloudPreflightRecord, name: &str| {
        record
            .checks
            .iter()
            .any(|check| check.name == name && check.status != CloudCheckStatus::Skipped)
    };
    let newest = preflights
        .iter()
        .filter(|record| ran(record, LOGIN))
        .max_by_key(|record| record.checked_at_ms)
        .ok_or_else(|| GateRefusal {
            code: "no_preflight",
            message: "the account has no preflight; run `ah cloud preflight` first".to_owned(),
        })?;
    if now_ms - newest.checked_at_ms > max_age_ms {
        return Err(GateRefusal {
            code: "preflight_stale",
            message: format!(
                "the account's newest preflight is {} minutes old (at most {})",
                (now_ms - newest.checked_at_ms) / 60_000,
                max_age_ms / 60_000
            ),
        });
    }
    if let Some(name) = [LOGIN, GITHUB, REPO_ACCESS].into_iter().find(|name| !passed(newest, name))
    {
        return Err(GateRefusal {
            code: "preflight_failed",
            message: format!("the account's newest preflight did not pass the {name} check"),
        });
    }
    if !preflights.iter().any(|record| passed(record, CANARY)) {
        return Err(GateRefusal {
            code: "no_canary",
            message: "no preflight of the account has passed the canary".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::cloud_account::CloudUsageWindow;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000_000;

    fn login(scopes: &[&str]) -> AccountLogin {
        AccountLogin {
            account: "a".into(),
            config_dir: "/x".into(),
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            expires_at_ms: Some(NOW + 1),
            organization_uuid: Some("org".into()),
        }
    }

    #[test]
    fn login_needs_the_full_scope_an_unexpired_token_and_an_answer() {
        let full = login(&crate::login::REQUIRED_SCOPES);
        assert!(evaluate_login(Ok(&full), Some(&Ok(())), NOW).is_ok());
        let setup_token = login(&["user:inference"]);
        let err = evaluate_login(Ok(&setup_token), None, NOW).unwrap_err();
        assert!(
            err.contains("user:profile") && err.contains("setup-token"),
            "{err}"
        );
        assert!(
            evaluate_login(Ok(&full), Some(&Ok(())), NOW + 1)
                .unwrap_err()
                .contains("expired")
        );
        let expired = Err(CloudError::LoginExpired {
            detail: "401".into(),
        });
        assert!(evaluate_login(Ok(&full), Some(&expired), NOW).is_err());
    }

    #[test]
    fn repo_access_fails_closed() {
        let ok = Ok(RepoAccess::AppInstalled);
        assert!(evaluate_repo_access("github.com/o/r", &ok, false).is_ok());
        let not = Ok(RepoAccess::AppNotInstalled);
        assert!(evaluate_repo_access("github.com/o/r", &not, false).is_err());
        assert!(evaluate_repo_access("github.com/o/r", &not, true).is_ok());
        assert!(
            evaluate_repo_access("github.com/o/r", &Ok(RepoAccess::Undetermined), true).is_err()
        );
        assert!(
            evaluate_repo_access("github.com/o/r", &Ok(RepoAccess::GithubNotConnected), true)
                .unwrap_err()
                .contains("GitHub connection")
        );
    }

    #[test]
    fn the_canary_must_stop_and_push_and_the_host_must_delete() {
        let pushed = CanaryRun {
            session_id: Some("session_1".into()),
            state: Some(CloudState::Finished),
            branch_recorded: true,
            push_seen: false,
            branch_listed: true,
            host_delete: Some(Ok(())),
            branch_still_listed: false,
        };
        let with = |f: &dyn Fn(&mut CanaryRun)| {
            let mut run = pushed.clone();
            f(&mut run);
            evaluate_canary("a", Ok(&run))
        };
        assert!(with(&|_| {}).unwrap().contains("the launch host deleted it"));
        assert!(with(&|r| r.state = Some(CloudState::Idle)).is_ok());
        assert!(
            with(&|r| {
                r.branch_recorded = false;
                r.push_seen = true;
            })
            .is_ok()
        );
        assert!(
            with(&|r| r.state = Some(CloudState::WaitingGithub))
                .unwrap_err()
                .contains("repository-attach")
        );
        assert!(with(&|r| r.state = None).unwrap_err().contains("in time"));
        assert!(
            with(&|r| {
                r.branch_listed = false;
                r.host_delete = None;
            })
            .unwrap_err()
            .contains("did not push")
        );
        assert!(with(&|r| r.branch_recorded = false).unwrap_err().contains("records no push"));
        let failed = with(&|r| r.host_delete = Some(Err("remote rejected".into()))).unwrap_err();
        assert!(
            failed.contains("could not delete") && failed.contains("claude/canary-a"),
            "{failed}"
        );
        assert!(with(&|r| r.branch_still_listed = true).unwrap_err().contains("still listed"));
        assert!(
            evaluate_canary("a", Err("no canary repository is configured"))
                .unwrap_err()
                .contains("canary repository")
        );
    }

    #[test]
    fn a_push_is_seen_only_with_a_successful_result() {
        let branch = canary_branch("a");
        let events = |error: bool| {
            vec![
                Event {
                    payload: json!({"type": "assistant", "message": {"content": [
                        {"type": "tool_use", "id": "t1", "name": "Bash",
                         "input": {"command": format!("git push origin refs/remotes/origin/main:refs/heads/{branch}")}},
                        {"type": "tool_use", "id": "t2", "name": "Bash",
                         "input": {"command": format!("git push origin --delete {branch}")}}]}}),
                    ..Event::default()
                },
                Event {
                    payload: json!({"type": "user", "message": {"content": [
                        {"type": "tool_result", "tool_use_id": "t2", "is_error": false},
                        {"type": "tool_result", "tool_use_id": "t1", "is_error": error}]}}),
                    ..Event::default()
                },
            ]
        };
        assert!(canary_push_seen(&events(false), &branch));
        assert!(!canary_push_seen(&events(true), &branch));
    }

    #[test]
    fn the_launch_gate_needs_a_fresh_pass_covering_every_repository() {
        let record = |at: i64, passed: bool| CloudPreflightRecord {
            account: "a".into(),
            host: "h".into(),
            checked_at_ms: at,
            passed,
            failed_check: if passed { String::new() } else { GITHUB.into() },
            repos: vec!["github.com/o/a".into(), "github.com/o/b".into()],
            ..CloudPreflightRecord::default()
        };
        let repos = vec!["https://github.com/O/a.git".to_owned()];
        let hour = 3_600_000;
        assert_eq!(
            launch_gate(&[], &repos, NOW, hour).unwrap_err().code,
            "no_preflight"
        );
        assert_eq!(
            launch_gate(
                &[record(NOW - 10, true), record(NOW - 5, false)],
                &repos,
                NOW,
                hour
            )
            .unwrap_err()
            .code,
            "preflight_failed",
            "the newest record decides"
        );
        assert_eq!(
            launch_gate(&[record(NOW - hour - 1, true)], &repos, NOW, hour)
                .unwrap_err()
                .code,
            "preflight_stale"
        );
        assert!(launch_gate(&[record(NOW - hour, true)], &repos, NOW, hour).is_ok());
        let other = vec!["https://github.com/o/c".to_owned()];
        assert_eq!(
            launch_gate(&[record(NOW, true)], &other, NOW, hour).unwrap_err().code,
            "repo_not_preflighted"
        );
    }

    #[test]
    fn headroom_counts_the_batch_against_the_weekly_window() {
        let reading = CloudAccountUsageRecord {
            account: "a".into(),
            host: "h".into(),
            observed_at_ms: NOW,
            source: "session:s".into(),
            five_hour: Some(CloudUsageWindow {
                utilization: 0.5,
                resets_at_ms: Some(NOW + 1),
                status: "allowed".into(),
            }),
            seven_day: Some(CloudUsageWindow {
                utilization: 0.80,
                resets_at_ms: Some(NOW + 1),
                status: "allowed".into(),
            }),
        };
        let share = SessionShare {
            value: 0.003,
            source: "configured".into(),
        };
        // 0.80 + 40 × 0.003 = 0.92 < 0.95: passes; 60 sessions reach 0.98.
        assert!(evaluate_headroom(Some(&reading), 40, 0.05, &share, NOW).is_ok());
        let err = evaluate_headroom(Some(&reading), 60, 0.05, &share, NOW).unwrap_err();
        assert!(
            err.contains("seven_day") && err.contains("configured"),
            "{err}"
        );
        assert!(
            evaluate_headroom(None, 1, 0.05, &share, NOW)
                .unwrap_err()
                .contains("no usage reading")
        );
        assert!(evaluate_headroom(Some(&reading), 1, 0.05, &share, NOW + 16 * 60_000).is_err());

        // CLD-M6 (live, 2026-12-10): an account without a five-hour cap has
        // no five_hour window; headroom is decided on seven_day alone.
        let uncapped = CloudAccountUsageRecord {
            five_hour: None,
            ..reading.clone()
        };
        let detail = evaluate_headroom(Some(&uncapped), 1, 0.05, &share, NOW).unwrap();
        assert!(detail.contains("no five-hour cap"), "{detail}");
        assert!(evaluate_headroom(Some(&uncapped), 60, 0.05, &share, NOW).is_err());
        let no_week = CloudAccountUsageRecord {
            seven_day: None,
            ..reading.clone()
        };
        assert!(evaluate_headroom(Some(&no_week), 1, 0.05, &share, NOW).is_err());
    }

    /// Cloud-mgr's defect 3 (live, 2026-12-10): a claim's "sessions can be
    /// started" must hold for an account at its weekly limit, whose
    /// preflight fails at the canary (429 `usage_limit_reached`). The launch
    /// gate, which the claim used, refuses it; its replacement, can_start_sessions,
    /// accepts it, and still refuses a broken login, GitHub connection or
    /// repository access, a stale preflight, and an account no canary ever
    /// passed for.
    #[test]
    fn sessions_can_start_at_the_weekly_limit() {
        let check = |name: &str, status: CloudCheckStatus| CloudPreflightCheck {
            name: name.into(),
            status,
            detail: String::new(),
        };
        let record = |at: i64, canary: CloudCheckStatus, github: CloudCheckStatus| {
            let after = |status| {
                if github == CloudCheckStatus::Passed {
                    status
                } else {
                    CloudCheckStatus::Skipped
                }
            };
            CloudPreflightRecord {
                account: "a".into(),
                host: "h".into(),
                checked_at_ms: at,
                passed: canary == CloudCheckStatus::Passed && github == CloudCheckStatus::Passed,
                failed_check: String::new(),
                checks: vec![
                    check(LOGIN, CloudCheckStatus::Passed),
                    check(GITHUB, github),
                    check(REPO_ACCESS, after(CloudCheckStatus::Passed)),
                    check(CANARY, after(canary)),
                    check(HEADROOM, CloudCheckStatus::Skipped),
                ],
                ..CloudPreflightRecord::default()
            }
        };
        use CloudCheckStatus::{Failed, Passed};
        let hour = 3_600_000;
        let day = CLAIM_LAUNCHABLE_MAX_AGE_MS;
        // At the limit: today's preflight failed at the canary; yesterday's passed.
        let at_limit = [
            record(NOW - 30 * hour, Passed, Passed),
            record(NOW - hour, Failed, Passed),
        ];
        assert_eq!(
            launch_gate(&at_limit, &[], NOW, 6 * hour).unwrap_err().code,
            "preflight_failed",
            "the launch gate refuses an account at its limit (the defect)"
        );
        assert_eq!(can_start_sessions(&at_limit, NOW, day), Ok(()));
        // Still refused: a broken GitHub connection, a stale preflight, no
        // canary ever, no preflight.
        assert_eq!(
            can_start_sessions(
                &[
                    record(NOW - 30 * hour, Passed, Passed),
                    record(NOW - hour, Passed, Failed)
                ],
                NOW,
                day
            )
            .unwrap_err()
            .code,
            "preflight_failed"
        );
        assert_eq!(
            can_start_sessions(&[record(NOW - 25 * hour, Passed, Passed)], NOW, day)
                .unwrap_err()
                .code,
            "preflight_stale"
        );
        assert_eq!(
            can_start_sessions(&[record(NOW - hour, Failed, Passed)], NOW, day)
                .unwrap_err()
                .code,
            "no_canary"
        );
        assert_eq!(
            can_start_sessions(&[], NOW, day).unwrap_err().code,
            "no_preflight"
        );
    }
}
