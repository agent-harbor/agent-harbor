// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Landing a cloud session's work: its `claude/*` branch, or a patch bundle
//! it left beside its issue (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "`ah cloud land` (CLD-AREQ9)" and § "Patch bundles (CLD-AREQ8)";
//! milestone CLD-M5).
//!
//! [`land`] runs the spec's steps in a checkout on the executor, in place,
//! so the repository's own hooks run as they do for any push from that
//! checkout:
//!
//! 1. `checkout`: a clean work tree, the remote (never a mirror) and the
//!    landing branch (never a pull-request-gated mainline);
//! 2. `fetch`: the landing branch's tip, and the session's branch or bundle;
//! 3. `integrate`: a work branch at the landing tip, then a fast-forward or a
//!    merge commit of the session's branch, or `git am --3way` of the bundle;
//! 4. `gates` and `push`: one `git push --porcelain <remote>
//!    <commit>:refs/heads/<landing>`, in which git runs the `pre-push` hook
//!    (the repository's pre-push gates) before it sends anything;
//! 5. `done`: the checkout is switched back to where it was.
//!
//! **Never force, never bypass a hook** (CLD-AREQ9). Every git command is
//! built here from fixed arguments: no push has `--force`, `-f`,
//! `--force-with-lease`, `--mirror`, `--no-verify` or a `+` refspec, and no
//! command disables hooks (`--no-verify`, `core.hooksPath`). A remote whose
//! configuration pushes as a mirror is refused, because a mirror push
//! forces. When the landing branch moved under the push, the remote refuses
//! it and the refusal is reported (`non_fast_forward`); `land` is run again.
//!
//! Each step is recorded through a [`LandRecorder`] as it starts, and the
//! outcome when it ends, as a [`CloudSessionLand`] entry of the session's
//! registry record (spec § "What `land` records"). Refusals are part of the
//! [`LandReport`], not errors; [`LandError`] is reserved for a recorder that
//! fails.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_claude_cloud::bundle::{BundleName, MAX_BUNDLE_BYTES, is_relative_repo_path, parse_bundle};
use ah_claude_cloud::repo_url::{
    is_fetchable_url, redact_url, redact_urls_in, repo_identity, repo_name,
};
use ah_domain_types::cloud_session::{
    CloudLandStatus, CloudLandStep, CloudSessionLand, MAX_FACT_CHARS, MAX_STATE_DETAIL_CHARS,
};
use serde::Serialize;

/// The branches the branching policy lands only through a pull request
/// (metacraft-dev-guidelines, "Branches and Landing Changes": `dev`,
/// `stable` and `live` are PR-gated mainlines). `land` never pushes to them.
pub const PR_ONLY_BRANCHES: [&str; 3] = ["dev", "stable", "live"];

/// The landing branch when `--to` is not given and the remote has it.
pub const DEFAULT_LANDING_BRANCH: &str = "agents";

/// The prefix of the local work branch `land` integrates on.
pub const WORK_BRANCH_PREFIX: &str = "ah-cloud-land/";

/// How many of the landing branch's newest commits a bundle's patches are
/// looked for in, to refuse a bundle that already landed.
const PATCH_ID_HISTORY: usize = 1000;

/// How many lines of git's error output a step's detail keeps.
const DETAIL_TAIL_LINES: usize = 6;

/// What is landed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandSource {
    /// The session's branch: the given name, else its one pushed branch.
    Branch(Option<String>),
    /// A patch bundle in a file on this host.
    BundleFile(PathBuf),
    /// A patch bundle at this path on the session's branch, in the session's
    /// repository.
    BundleInSession(String),
}

/// One landing to run.
#[derive(Debug, Clone)]
pub struct LandRequest {
    /// The session (an id `ah_claude_cloud::client::validate_session_id`, or
    /// another service's id `is_service_session_id` accepted).
    pub session_id: String,
    /// A checkout of the repository to land in.
    pub checkout: PathBuf,
    /// The remote of that checkout to land on.
    pub remote: String,
    /// The landing branch; `None` takes [`DEFAULT_LANDING_BRANCH`] when the
    /// remote has it.
    pub to: Option<String>,
    /// What is landed.
    pub source: LandSource,
    /// The session's repository (its first `config.sources` URL).
    pub session_repo: Option<String>,
    /// The branches the session pushed.
    pub session_branches: Vec<String>,
    /// This host's name, recorded on every step.
    pub host: String,
    /// Copy the push's error output (the pre-push gates' progress) to this
    /// process's stderr as it arrives.
    pub echo_push_output: bool,
}

/// Why `land` did not push. Serialized as the spec's refusal codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Refusal {
    /// The directory is not a git work tree.
    NotACheckout,
    /// Uncommitted changes, or a merge, rebase, cherry-pick, revert or bisect
    /// in progress, or the checkout is on a land work branch.
    CheckoutDirty,
    /// The checkout has no such remote.
    NoRemote,
    /// The remote is configured as a mirror (a mirror push forces).
    MirrorRemote,
    /// No `--to` and the remote has no `agents` branch, or the landing
    /// branch does not exist on the remote.
    NoLandingBranch,
    /// The landing branch is a pull-request-gated mainline.
    PrOnlyBranch,
    /// The checkout's remote is not the session's repository.
    RepoMismatch,
    /// The session names no repository to read its branch from.
    NoSessionRepository,
    /// The session pushed no branch (or not the one named).
    NoBranch,
    /// The session pushed several branches and none was named.
    AmbiguousBranch,
    /// The bundle file is missing or cannot be read.
    NoBundle,
    /// The bundle is not `format-patch` output, too large, or misnamed.
    InvalidBundle,
    /// The bundle's name targets another repository.
    BundleRepoMismatch,
    /// The landing branch already contains the change.
    NothingToLand,
    /// The session's branch does not merge cleanly onto the landing tip.
    MergeConflict,
    /// The bundle does not apply onto the landing tip.
    PatchDoesNotApply,
    /// A repository hook refused (a commit hook while integrating, or the
    /// pre-push gates).
    HookFailed,
    /// The landing branch moved after it was fetched.
    NonFastForward,
    /// The remote refused the push (a server-side hook or protection).
    PushRejected,
}

impl Refusal {
    /// The spec's code.
    pub fn code(self) -> &'static str {
        match self {
            Self::NotACheckout => "not_a_checkout",
            Self::CheckoutDirty => "checkout_dirty",
            Self::NoRemote => "no_remote",
            Self::MirrorRemote => "mirror_remote",
            Self::NoLandingBranch => "no_landing_branch",
            Self::PrOnlyBranch => "pr_only_branch",
            Self::RepoMismatch => "repo_mismatch",
            Self::NoSessionRepository => "no_session_repository",
            Self::NoBranch => "no_branch",
            Self::AmbiguousBranch => "ambiguous_branch",
            Self::NoBundle => "no_bundle",
            Self::InvalidBundle => "invalid_bundle",
            Self::BundleRepoMismatch => "bundle_repo_mismatch",
            Self::NothingToLand => "nothing_to_land",
            Self::MergeConflict => "merge_conflict",
            Self::PatchDoesNotApply => "patch_does_not_apply",
            Self::HookFailed => "hook_failed",
            Self::NonFastForward => "non_fast_forward",
            Self::PushRejected => "push_rejected",
        }
    }
}

/// How a landing ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LandStatus {
    /// Pushed.
    Landed,
    /// Refused (see [`LandReport::refusal`]); nothing was pushed.
    Refused,
    /// A git command failed in a way no refusal names (`git_failed`).
    Failed,
}

/// One step of the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepReport {
    /// The step.
    pub step: CloudLandStep,
    /// How it went.
    pub status: CloudLandStatus,
    /// What it did or why it stopped, one line.
    pub detail: String,
}

/// Where the landing goes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LandTarget {
    /// The remote's name.
    pub remote: String,
    /// The remote's URL, without user information.
    pub url: String,
    /// The landing branch.
    pub branch: String,
}

/// What was landed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LandedSource {
    /// `branch` or `bundle`.
    pub kind: &'static str,
    /// The branch name or the bundle's file name.
    pub name: String,
}

/// The answer of [`land`] (spec: the JSON answer of `ah cloud land`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LandReport {
    /// The session.
    pub session_id: String,
    /// Where it lands.
    pub target: LandTarget,
    /// What lands.
    pub source: LandedSource,
    /// How it ended.
    pub status: LandStatus,
    /// The refusal, when refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<Refusal>,
    /// Every step, in order.
    pub steps: Vec<StepReport>,
    /// The commit pushed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landed_commit: Option<String>,
    /// The work branch kept for inspection after a refusal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work_branch: Option<String>,
}

/// Where each step is recorded (the session registry, in `ah cloud land`).
#[async_trait::async_trait]
pub trait LandRecorder: Send {
    /// Record `land` (the session's entry for this target and source).
    async fn record(&mut self, land: &CloudSessionLand) -> Result<(), String>;
}

/// A recorder that failed: the landing stops at the step it could not
/// record (a step the registry does not hold did not happen as far as the
/// fleet can see).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("recording the {step} step: {reason}")]
pub struct LandError {
    /// The step being recorded.
    pub step: &'static str,
    /// Why.
    pub reason: String,
}

/// A usage error found before any step: an option that can never work.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LandUsage(pub String);

/// Checks the request's names before anything runs: the remote, `--to`,
/// `--branch` and the bundle path. A name git would read as an option, or a
/// branch name git would refuse, is a usage error.
pub fn validate_request(request: &LandRequest) -> Result<(), LandUsage> {
    let plain = |what: &str, value: &str| {
        if value.is_empty()
            || value.starts_with('-')
            || value.starts_with('+')
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            Err(LandUsage(format!("{what} {value:?} is not a usable name")))
        } else {
            Ok(())
        }
    };
    plain("the remote", &request.remote)?;
    if let Some(to) = &request.to {
        plain("the landing branch", to)?;
        check_branch_name(to)
            .map_err(|_| LandUsage(format!("the landing branch {to:?} is not a branch name")))?;
    }
    match &request.source {
        LandSource::Branch(Some(branch)) => {
            plain("the branch", branch)?;
            check_branch_name(branch)
                .map_err(|_| LandUsage(format!("{branch:?} is not a branch name")))?;
        }
        LandSource::BundleInSession(path) if !is_relative_repo_path(path) => {
            return Err(LandUsage(format!(
                "the bundle path {path:?} is not a relative path inside the repository"
            )));
        }
        _ => {}
    }
    Ok(())
}

/// `git check-ref-format --branch`, without running git: the rules of
/// <https://git-scm.com/docs/git-check-ref-format> that a branch name can
/// break.
fn check_branch_name(name: &str) -> Result<(), ()> {
    let bad = name.is_empty()
        || name.starts_with('/')
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("@{")
        || name.contains("//")
        || name == "@"
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, ' ' | '~' | '^' | ':' | '?' | '*' | '[' | '\\'))
        || name.split('/').any(|part| part.starts_with('.'));
    if bad { Err(()) } else { Ok(()) }
}

/// Run the landing (module docs). Returns the report whatever the outcome;
/// fails only when a step cannot be recorded.
pub async fn land(
    request: &LandRequest,
    recorder: &mut dyn LandRecorder,
) -> Result<LandReport, LandError> {
    let mut run = Run::new(request);
    let outcome = run.steps(recorder).await;
    // Whatever happened, put the checkout back where it was.
    let restore = run.restore().await;
    match outcome {
        Ok(Ended::Landed(commit)) => {
            if let Err(detail) = restore {
                run.note(CloudLandStep::Done, CloudLandStatus::Ok, detail);
            }
            run.delete_work_branch().await;
            run.finish(
                recorder,
                CloudLandStep::Done,
                CloudLandStatus::Ok,
                format!("landed {commit}"),
                Some(commit),
            )
            .await?;
        }
        Ok(Ended::Refused {
            step,
            refusal,
            detail,
        }) => {
            let detail = with_restore(format!("{}: {detail}", refusal.code()), &restore);
            run.refusal = Some(refusal);
            run.finish(recorder, step, CloudLandStatus::Refused, detail, None).await?;
        }
        Ok(Ended::Failed { step, detail }) => {
            let detail = with_restore(format!("git_failed: {detail}"), &restore);
            run.finish(recorder, step, CloudLandStatus::Failed, detail, None).await?;
        }
        Err(error) => return Err(error),
    }
    Ok(run.report())
}

fn with_restore(detail: String, restore: &Result<(), String>) -> String {
    match restore {
        Ok(()) => detail,
        Err(problem) => format!("{detail}; {problem}"),
    }
}

/// How the steps ended.
enum Ended {
    Landed(String),
    Refused {
        step: CloudLandStep,
        refusal: Refusal,
        detail: String,
    },
    Failed {
        step: CloudLandStep,
        detail: String,
    },
}

/// Where the checkout was before `land` switched it.
#[derive(Debug, Clone)]
enum Origin {
    Branch(String),
    Detached(String),
}

/// What a step that stops returns.
type StepResult<T> = Result<T, Ended>;

/// The state of one landing.
struct Run<'a> {
    request: &'a LandRequest,
    git: Git,
    target: LandTarget,
    source: LandedSource,
    steps: Vec<StepReport>,
    refusal: Option<Refusal>,
    landed_commit: Option<String>,
    origin: Option<Origin>,
    on_work_branch: bool,
    keep_work_branch: bool,
}

impl<'a> Run<'a> {
    fn new(request: &'a LandRequest) -> Self {
        let source = match &request.source {
            // The session's one branch is named up front, so every step is
            // recorded under the same key.
            LandSource::Branch(name) => LandedSource {
                kind: "branch",
                name: name.clone().unwrap_or_else(|| match request.session_branches.as_slice() {
                    [one] => one.clone(),
                    _ => String::new(),
                }),
            },
            LandSource::BundleFile(path) => LandedSource {
                kind: "bundle",
                name: file_name_of(&path.to_string_lossy()),
            },
            LandSource::BundleInSession(path) => LandedSource {
                kind: "bundle",
                name: file_name_of(path),
            },
        };
        Self {
            request,
            git: Git {
                dir: request.checkout.clone(),
            },
            target: LandTarget {
                remote: request.remote.clone(),
                ..LandTarget::default()
            },
            source,
            steps: Vec::new(),
            refusal: None,
            landed_commit: None,
            origin: None,
            on_work_branch: false,
            keep_work_branch: false,
        }
    }

    fn work_branch(&self) -> String {
        format!("{WORK_BRANCH_PREFIX}{}", self.request.session_id)
    }

    /// The registry entry of the current step.
    fn entry(
        &self,
        step: CloudLandStep,
        status: CloudLandStatus,
        detail: &str,
        landed_commit: Option<&str>,
    ) -> CloudSessionLand {
        // Before the remote is resolved the key falls back to the checkout's
        // path and the requested branch, so even a refusal at `checkout` is
        // recorded under a stable key.
        let target_repo = if self.target.url.is_empty() {
            self.request.checkout.to_string_lossy().into_owned()
        } else {
            self.target.url.clone()
        };
        let target_branch = if self.target.branch.is_empty() {
            self.request.to.clone().unwrap_or_else(|| DEFAULT_LANDING_BRANCH.to_owned())
        } else {
            self.target.branch.clone()
        };
        let source_name = if self.source.name.is_empty() {
            "?"
        } else {
            self.source.name.as_str()
        };
        CloudSessionLand {
            target_repo: fit(&target_repo, 2048),
            target_branch: fit(&target_branch, MAX_FACT_CHARS),
            source: fit(&format!("{}:{source_name}", self.source.kind), 500),
            step,
            status,
            detail: fit(detail, MAX_STATE_DETAIL_CHARS),
            landed_commit: landed_commit.map(|c| fit(c, MAX_FACT_CHARS)).unwrap_or_default(),
            host: fit(&self.request.host, MAX_FACT_CHARS),
            updated_at_ms: chrono::Utc::now().timestamp_millis(),
        }
    }

    /// Records that `step` starts.
    async fn start(
        &mut self,
        recorder: &mut dyn LandRecorder,
        step: CloudLandStep,
        detail: &str,
    ) -> Result<(), LandError> {
        let entry = self.entry(step, CloudLandStatus::Running, detail, None);
        recorder.record(&entry).await.map_err(|reason| LandError {
            step: step.as_str(),
            reason,
        })
    }

    /// Adds a step's outcome to the report only (the next step's start, or
    /// the final entry, records it).
    fn note(&mut self, step: CloudLandStep, status: CloudLandStatus, detail: String) {
        self.steps.push(StepReport {
            step,
            status,
            detail: fit(&detail, MAX_STATE_DETAIL_CHARS),
        });
    }

    /// Records and reports the final outcome.
    async fn finish(
        &mut self,
        recorder: &mut dyn LandRecorder,
        step: CloudLandStep,
        status: CloudLandStatus,
        detail: String,
        landed_commit: Option<String>,
    ) -> Result<(), LandError> {
        let entry = self.entry(step, status, &detail, landed_commit.as_deref());
        self.note(step, status, detail);
        self.landed_commit = landed_commit;
        recorder.record(&entry).await.map_err(|reason| LandError {
            step: step.as_str(),
            reason,
        })
    }

    fn report(self) -> LandReport {
        let status = match (&self.landed_commit, self.refusal) {
            (Some(_), _) => LandStatus::Landed,
            (None, Some(_)) => LandStatus::Refused,
            (None, None) => LandStatus::Failed,
        };
        let work_branch =
            (self.keep_work_branch && self.landed_commit.is_none()).then(|| self.work_branch());
        LandReport {
            session_id: self.request.session_id.clone(),
            target: self.target,
            source: self.source,
            status,
            refusal: self.refusal,
            steps: self.steps,
            landed_commit: self.landed_commit,
            work_branch,
        }
    }

    async fn steps(&mut self, recorder: &mut dyn LandRecorder) -> Result<Ended, LandError> {
        // The entry's key (target URL and branch) is known before the first
        // record, so every step of a run is recorded under one key; the
        // checkout step checks it again.
        if let Ok(out) = self.git.run(&["remote", "get-url", &self.request.remote]).await {
            if out.ok() {
                self.target.url = redact_url(&out.stdout_line());
            }
        }
        self.target.branch =
            self.request.to.clone().unwrap_or_else(|| DEFAULT_LANDING_BRANCH.to_owned());
        self.start(recorder, CloudLandStep::Checkout, "checking the checkout").await?;
        if let Err(ended) = self.checkout().await {
            return Ok(ended);
        }
        self.start(recorder, CloudLandStep::Fetch, "fetching").await?;
        let fetched = match self.fetch().await {
            Ok(fetched) => fetched,
            Err(ended) => return Ok(ended),
        };
        self.start(recorder, CloudLandStep::Integrate, "integrating").await?;
        let head = match self.integrate(&fetched).await {
            Ok(head) => head,
            Err(ended) => return Ok(ended),
        };
        let what = format!(
            "running the pre-push gates and pushing {} to {} {}",
            short(&head),
            self.target.url,
            self.target.branch
        );
        self.start(recorder, CloudLandStep::Gates, &what).await?;
        let target_tip = fetched.target_tip().to_owned();
        match self.push(&head, &target_tip).await {
            Ok(()) => Ok(Ended::Landed(head)),
            Err(ended) => Ok(ended),
        }
    }

    // -----------------------------------------------------------------
    // checkout

    async fn checkout(&mut self) -> StepResult<()> {
        let step = CloudLandStep::Checkout;
        let top = self.git.run(&["rev-parse", "--show-toplevel"]).await;
        let top = match top {
            Ok(out) if out.ok() => out.stdout_line(),
            _ => {
                return Err(refused(
                    step,
                    Refusal::NotACheckout,
                    format!("{} is not a git work tree", self.request.checkout.display()),
                ));
            }
        };
        self.git.dir = PathBuf::from(top);

        let status = self
            .git
            .checked(
                step,
                &[
                    "status",
                    "--porcelain=v1",
                    "--untracked-files=no",
                    "--ignore-submodules=none",
                ],
            )
            .await?;
        if let Some(first) = status.stdout_text().lines().next() {
            return Err(refused(
                step,
                Refusal::CheckoutDirty,
                format!("the checkout has uncommitted changes ({})", first.trim()),
            ));
        }
        for (marker, what) in [
            ("MERGE_HEAD", "a merge"),
            ("CHERRY_PICK_HEAD", "a cherry-pick"),
            ("REVERT_HEAD", "a revert"),
            ("rebase-merge", "a rebase"),
            ("rebase-apply", "a rebase or git am"),
            ("BISECT_LOG", "a bisect"),
        ] {
            let path = self.git.checked(step, &["rev-parse", "--git-path", marker]).await?;
            let path = PathBuf::from(path.stdout_line());
            let path = if path.is_absolute() {
                path
            } else {
                self.git.dir.join(path)
            };
            if path.exists() {
                return Err(refused(
                    step,
                    Refusal::CheckoutDirty,
                    format!("{what} is in progress in the checkout"),
                ));
            }
        }

        let remote = self.request.remote.clone();
        let url = self.git.run(&["remote", "get-url", &remote]).await;
        let url = match url {
            Ok(out) if out.ok() => out.stdout_line(),
            _ => {
                return Err(refused(
                    step,
                    Refusal::NoRemote,
                    format!("the checkout has no remote named {remote}"),
                ));
            }
        };
        self.target.url = redact_url(&url);
        let mirror_key = format!("remote.{remote}.mirror");
        let mirror = self.git.run(&["config", "--type=bool", "--get", &mirror_key]).await;
        if mirror.is_ok_and(|out| out.ok() && out.stdout_line() == "true") {
            return Err(refused(
                step,
                Refusal::MirrorRemote,
                format!("remote {remote} is configured as a mirror, which pushes with force"),
            ));
        }

        let branch = match &self.request.to {
            Some(to) => to.clone(),
            None => {
                if self.remote_has_branch(step, DEFAULT_LANDING_BRANCH).await? {
                    DEFAULT_LANDING_BRANCH.to_owned()
                } else {
                    return Err(refused(
                        step,
                        Refusal::NoLandingBranch,
                        format!(
                            "{} has no {DEFAULT_LANDING_BRANCH} branch; name the landing branch with --to",
                            self.target.url
                        ),
                    ));
                }
            }
        };
        self.target.branch = branch.clone();
        if PR_ONLY_BRANCHES.contains(&branch.as_str()) {
            return Err(refused(
                step,
                Refusal::PrOnlyBranch,
                format!("{branch} lands only through a pull request"),
            ));
        }

        if let LandSource::Branch(_) = self.request.source {
            match &self.request.session_repo {
                None => {
                    return Err(refused(
                        step,
                        Refusal::NoSessionRepository,
                        "the session names no repository".to_owned(),
                    ));
                }
                Some(repo) if repo_identity(repo) != repo_identity(&url) => {
                    return Err(refused(
                        step,
                        Refusal::RepoMismatch,
                        format!(
                            "remote {remote} is {}, the session's repository is {}",
                            self.target.url,
                            redact_url(repo)
                        ),
                    ));
                }
                Some(_) => {}
            }
        }

        let symbolic = self.git.run(&["symbolic-ref", "-q", "HEAD"]).await;
        let origin = match symbolic {
            Ok(out) if out.ok() => {
                let full = out.stdout_line();
                let name = full.strip_prefix("refs/heads/").unwrap_or(&full).to_owned();
                if name.starts_with(WORK_BRANCH_PREFIX) {
                    return Err(refused(
                        step,
                        Refusal::CheckoutDirty,
                        format!(
                            "the checkout is on the land work branch {name}; switch away first"
                        ),
                    ));
                }
                Origin::Branch(name)
            }
            _ => {
                let head = self.git.checked(step, &["rev-parse", "--verify", "HEAD"]).await?;
                Origin::Detached(head.stdout_line())
            }
        };
        self.origin = Some(origin);
        self.note(
            step,
            CloudLandStatus::Ok,
            format!("landing on {} {}", self.target.url, self.target.branch),
        );
        Ok(())
    }

    /// Whether the remote has `refs/heads/<branch>`.
    async fn remote_has_branch(&self, step: CloudLandStep, branch: &str) -> StepResult<bool> {
        let refname = format!("refs/heads/{branch}");
        let out = self
            .git
            .checked(
                step,
                &["ls-remote", "--heads", &self.request.remote, &refname],
            )
            .await?;
        Ok(out.stdout_text().lines().any(|line| line.ends_with(&format!("\t{refname}"))))
    }

    // -----------------------------------------------------------------
    // fetch

    async fn fetch(&mut self) -> StepResult<Fetched> {
        let step = CloudLandStep::Fetch;
        let branch = self.target.branch.clone();
        if !self.remote_has_branch(step, &branch).await? {
            return Err(refused(
                step,
                Refusal::NoLandingBranch,
                format!("{} has no branch {branch}", self.target.url),
            ));
        }
        let target_tip = self.fetch_tip(step, &branch, "target").await?;
        let fetched = match self.request.source.clone() {
            LandSource::Branch(named) => {
                let source_branch = self.session_branch(named)?;
                self.source.name = source_branch.clone();
                if !self.remote_has_branch(step, &source_branch).await? {
                    return Err(refused(
                        step,
                        Refusal::NoBranch,
                        format!("{} has no branch {source_branch}", self.target.url),
                    ));
                }
                let source_tip = self.fetch_tip(step, &source_branch, "source").await?;
                self.note(
                    step,
                    CloudLandStatus::Ok,
                    format!(
                        "{branch} at {}, {source_branch} at {}",
                        short(&target_tip),
                        short(&source_tip)
                    ),
                );
                Fetched::Branch {
                    target_tip,
                    source_branch,
                    source_tip,
                }
            }
            LandSource::BundleFile(path) => {
                let bytes = read_bundle_file(&path)?;
                self.check_bundle(&path.to_string_lossy(), &bytes)?;
                Fetched::Bundle { target_tip, bytes }
            }
            LandSource::BundleInSession(path) => {
                let session_branch = self.session_branch(None)?;
                let bytes = self.read_bundle_in_session(&session_branch, &path).await?;
                self.check_bundle(&path, &bytes)?;
                Fetched::Bundle { target_tip, bytes }
            }
        };
        if let Fetched::Bundle { target_tip, bytes } = &fetched {
            let count = parse_bundle(bytes).map(|b| b.patches.len()).unwrap_or_default();
            self.note(
                step,
                CloudLandStatus::Ok,
                format!(
                    "{branch} at {}, bundle {} of {count} patch(es)",
                    short(target_tip),
                    self.source.name
                ),
            );
        }
        Ok(fetched)
    }

    /// The session branch to land or read the bundle from: the named one,
    /// else the session's one pushed branch.
    fn session_branch(&self, named: Option<String>) -> StepResult<String> {
        let step = CloudLandStep::Fetch;
        if let Some(named) = named {
            return Ok(named);
        }
        match self.request.session_branches.as_slice() {
            [] => Err(refused(
                step,
                Refusal::NoBranch,
                "the session pushed no branch".to_owned(),
            )),
            [one] => {
                check_branch_name(one).map_err(|()| {
                    refused(
                        step,
                        Refusal::NoBranch,
                        "the session's branch name is not usable".to_owned(),
                    )
                })?;
                Ok(one.clone())
            }
            many => Err(refused(
                step,
                Refusal::AmbiguousBranch,
                format!(
                    "the session pushed {} branches; name one with --branch",
                    many.len()
                ),
            )),
        }
    }

    /// This run's private refs, `refs/ah-cloud/<session>/` (spec, the
    /// `fetch` step).
    fn private_ref(&self, label: &str) -> String {
        format!("refs/ah-cloud/{}/{label}", self.request.session_id)
    }

    /// Fetches `refs/heads/<branch>` from the remote into the private ref
    /// `label` and answers its commit. No local branch moves (besides git's
    /// opportunistic remote-tracking update), and nothing is read from
    /// `FETCH_HEAD`, which another fetch in the same checkout can overwrite.
    /// The private ref is deleted first, so the fetch needs no forcing `+`
    /// refspec when the branch moved since an earlier run.
    async fn fetch_tip(
        &self,
        step: CloudLandStep,
        branch: &str,
        label: &str,
    ) -> StepResult<String> {
        let local = self.private_ref(label);
        self.git.checked(step, &["update-ref", "-d", &local]).await?;
        let refspec = format!("refs/heads/{branch}:{local}");
        self.git
            .checked(
                step,
                &[
                    "fetch",
                    "--no-tags",
                    "--quiet",
                    &self.request.remote,
                    &refspec,
                ],
            )
            .await?;
        let tip = self
            .git
            .checked(
                step,
                &["rev-parse", "--verify", &format!("{local}^{{commit}}")],
            )
            .await?;
        Ok(tip.stdout_line())
    }

    /// Reads `path` from `branch` of the session's repository, fetched with
    /// depth 1 into a temporary bare repository, so the checkout's object
    /// store never holds another repository's history.
    async fn read_bundle_in_session(&self, branch: &str, path: &str) -> StepResult<Vec<u8>> {
        let step = CloudLandStep::Fetch;
        let repo = match &self.request.session_repo {
            Some(repo) if is_fetchable_url(repo) => repo.clone(),
            Some(repo) => {
                return Err(refused(
                    step,
                    Refusal::NoSessionRepository,
                    format!(
                        "the session's repository {} is not a fetchable URL",
                        redact_url(repo)
                    ),
                ));
            }
            None => {
                return Err(refused(
                    step,
                    Refusal::NoSessionRepository,
                    "the session names no repository".to_owned(),
                ));
            }
        };
        let scratch = tempfile::tempdir().map_err(|e| Ended::Failed {
            step,
            detail: format!("a temporary directory: {e}"),
        })?;
        let bare = Git {
            dir: scratch.path().to_path_buf(),
        };
        bare.checked(step, &["init", "--bare", "--quiet"]).await?;
        let refname = format!("refs/heads/{branch}");
        let listed = bare.checked(step, &["ls-remote", "--heads", &repo, &refname]).await?;
        if !listed.stdout_text().lines().any(|l| l.ends_with(&format!("\t{refname}"))) {
            return Err(refused(
                step,
                Refusal::NoBranch,
                format!("{} has no branch {branch}", redact_url(&repo)),
            ));
        }
        bare.checked(
            step,
            &[
                "fetch",
                "--no-tags",
                "--quiet",
                "--depth",
                "1",
                &repo,
                &refname,
            ],
        )
        .await?;
        let spec = format!("FETCH_HEAD:{path}");
        let blob = bare.run(&["cat-file", "blob", &spec]).await;
        match blob {
            Ok(out) if out.ok() => Ok(out.stdout),
            _ => Err(refused(
                step,
                Refusal::NoBundle,
                format!("the session's branch {branch} has no file {path}"),
            )),
        }
    }

    /// The bundle's contents and its name's repository.
    fn check_bundle(&self, path: &str, bytes: &[u8]) -> StepResult<()> {
        let step = CloudLandStep::Fetch;
        let file = file_name_of(path);
        let name = BundleName::parse(&file).ok_or_else(|| {
            refused(
                step,
                Refusal::InvalidBundle,
                format!("{file} is not named <issue>.<repo>.patch"),
            )
        })?;
        let target = repo_name(&self.target.url).unwrap_or_default();
        if name.variant_for(&target).is_none() {
            return Err(refused(
                step,
                Refusal::BundleRepoMismatch,
                format!("{file} is a bundle for {}, not for {target}", name.target),
            ));
        }
        parse_bundle(bytes)
            .map_err(|e| refused(step, Refusal::InvalidBundle, format!("{file}: {e}")))?;
        Ok(())
    }

    // -----------------------------------------------------------------
    // integrate

    async fn integrate(&mut self, fetched: &Fetched) -> StepResult<String> {
        let step = CloudLandStep::Integrate;
        let work = self.work_branch();
        let target_tip = match fetched {
            Fetched::Branch { target_tip, .. } | Fetched::Bundle { target_tip, .. } => {
                target_tip.clone()
            }
        };
        if let Fetched::Branch { source_tip, .. } = fetched {
            if source_tip == &target_tip || self.is_ancestor(source_tip, &target_tip).await? {
                return Err(refused(
                    step,
                    Refusal::NothingToLand,
                    format!(
                        "{} already contains {}",
                        self.target.branch,
                        short(source_tip)
                    ),
                ));
            }
        }
        if let Fetched::Bundle { bytes, .. } = fetched {
            if self.bundle_already_landed(bytes, &target_tip).await? {
                return Err(refused(
                    step,
                    Refusal::NothingToLand,
                    format!(
                        "every patch of {} is already on {} (by git patch-id)",
                        self.source.name, self.target.branch
                    ),
                ));
            }
        }
        let switched = self
            .git
            .run(&["switch", "--quiet", "--no-guess", "-C", &work, &target_tip])
            .await
            .map_err(|e| failed(step, &e))?;
        if !switched.ok() {
            return Err(if overwrites_untracked(&switched) {
                refused(
                    step,
                    Refusal::CheckoutDirty,
                    format!(
                        "untracked files of the checkout are in {}'s way: {}",
                        self.target.branch,
                        switched.error_tail()
                    ),
                )
            } else {
                Ended::Failed {
                    step,
                    detail: format!("git switch: {}", switched.error_tail()),
                }
            });
        }
        self.on_work_branch = true;
        self.keep_work_branch = true;

        let detail = match fetched {
            Fetched::Branch {
                source_branch,
                source_tip,
                ..
            } => {
                if self.is_ancestor(&target_tip, source_tip).await? {
                    self.git.checked(step, &["merge", "--ff-only", "--quiet", source_tip]).await?;
                    format!("fast-forward to {}", short(source_tip))
                } else {
                    let message = format!(
                        "Merge cloud session {} ({source_branch}) into {}",
                        self.request.session_id, self.target.branch
                    );
                    let merged = self
                        .git
                        .run(&["merge", "--no-ff", "--no-edit", "-m", &message, source_tip])
                        .await
                        .map_err(|e| failed(step, &e))?;
                    if !merged.ok() {
                        let conflicted = self.has_unmerged().await;
                        let _ = self.git.run(&["merge", "--abort"]).await;
                        let (refusal, what) = if conflicted {
                            (Refusal::MergeConflict, "does not merge cleanly onto")
                        } else if overwrites_untracked(&merged) {
                            (
                                Refusal::CheckoutDirty,
                                "would overwrite untracked files merging onto",
                            )
                        } else {
                            (
                                Refusal::HookFailed,
                                "was refused by a commit hook merging onto",
                            )
                        };
                        return Err(refused(
                            step,
                            refusal,
                            format!(
                                "{source_branch} {what} {}: {}",
                                self.target.branch,
                                merged.error_tail()
                            ),
                        ));
                    }
                    "merge commit".to_owned()
                }
            }
            Fetched::Bundle { bytes, .. } => {
                let mut file = tempfile::NamedTempFile::new().map_err(|e| Ended::Failed {
                    step,
                    detail: format!("a temporary file: {e}"),
                })?;
                file.write_all(bytes).map_err(|e| Ended::Failed {
                    step,
                    detail: format!("writing the bundle to a temporary file: {e}"),
                })?;
                let file_path = file.path().to_string_lossy().into_owned();
                let applied = self
                    .git
                    .run(&["am", "--3way", "--quiet", &file_path])
                    .await
                    .map_err(|e| failed(step, &e))?;
                if !applied.ok() {
                    let text = applied.stderr_text();
                    let conflicted = self.has_unmerged().await
                        || text.contains("Patch failed at")
                        || text.contains("does not apply");
                    let _ = self.git.run(&["am", "--abort"]).await;
                    let (refusal, what) = if overwrites_untracked(&applied) {
                        (
                            Refusal::CheckoutDirty,
                            "would overwrite untracked files applying onto",
                        )
                    } else if conflicted {
                        (Refusal::PatchDoesNotApply, "does not apply onto")
                    } else {
                        (
                            Refusal::HookFailed,
                            "was refused by a commit hook applying onto",
                        )
                    };
                    return Err(refused(
                        step,
                        refusal,
                        format!(
                            "{} {what} {}: {}",
                            self.source.name,
                            self.target.branch,
                            applied.error_tail()
                        ),
                    ));
                }
                format!("applied {}", self.source.name)
            }
        };
        let head = self.git.checked(step, &["rev-parse", "--verify", "HEAD"]).await?.stdout_line();
        if head == target_tip {
            return Err(refused(
                step,
                Refusal::NothingToLand,
                format!(
                    "{} already contains {}",
                    self.target.branch, self.source.name
                ),
            ));
        }
        self.note(
            step,
            CloudLandStatus::Ok,
            format!("{detail}: {}", short(&head)),
        );
        Ok(head)
    }

    /// Whether every patch of the bundle is already among the landing
    /// branch's newest [`PATCH_ID_HISTORY`] non-merge commits, compared by
    /// `git patch-id --stable` (<https://git-scm.com/docs/git-patch-id>),
    /// which ignores line numbers and whitespace. `git am` cannot tell: a
    /// bundle whose later patch changes a file an earlier one creates no
    /// longer applies once it landed.
    async fn bundle_already_landed(&self, bundle: &[u8], target_tip: &str) -> StepResult<bool> {
        let step = CloudLandStep::Integrate;
        let ids = |out: GitOut| -> std::collections::BTreeSet<String> {
            out.stdout_text()
                .lines()
                .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
                .collect()
        };
        let bundle_ids = self
            .git
            .run_with_input(&["patch-id", "--stable"], bundle.to_vec())
            .await
            .map_err(|e| failed(step, &e))?;
        let bundle_ids = ids(bundle_ids);
        if bundle_ids.is_empty() {
            return Ok(false);
        }
        let limit = format!("-n{PATCH_ID_HISTORY}");
        let history = self
            .git
            .checked(
                step,
                &["log", "-p", "--no-merges", "--no-color", &limit, target_tip],
            )
            .await?;
        let history = self
            .git
            .run_with_input(&["patch-id", "--stable"], history.stdout)
            .await
            .map_err(|e| failed(step, &e))?;
        let history = ids(history);
        Ok(bundle_ids.is_subset(&history))
    }

    async fn is_ancestor(&self, ancestor: &str, of: &str) -> StepResult<bool> {
        let out = self
            .git
            .run(&["merge-base", "--is-ancestor", ancestor, of])
            .await
            .map_err(|e| failed(CloudLandStep::Integrate, &e))?;
        match out.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Ended::Failed {
                step: CloudLandStep::Integrate,
                detail: format!("git merge-base --is-ancestor: {}", out.error_tail()),
            }),
        }
    }

    async fn has_unmerged(&self) -> bool {
        self.git
            .run(&["ls-files", "--unmerged"])
            .await
            .is_ok_and(|out| out.ok() && !out.stdout.is_empty())
    }

    // -----------------------------------------------------------------
    // gates and push

    /// The one push. Git runs the `pre-push` hook first; its failure is the
    /// `gates` refusal. The arguments are fixed: no force of any kind, no
    /// `--no-verify`, and the refspec is `<commit>:refs/heads/<branch>`,
    /// never `+…`.
    async fn push(&mut self, head: &str, target_tip: &str) -> StepResult<()> {
        let refspec = format!("{head}:refs/heads/{}", self.target.branch);
        let args = ["push", "--porcelain", &self.request.remote, &refspec];
        let out = self
            .git
            .run_echoing(&args, self.request.echo_push_output)
            .await
            .map_err(|e| failed(CloudLandStep::Push, &e))?;
        let output_file = self.save_push_output(&out).await;
        let reference = output_file
            .as_deref()
            .map(|path| format!(" (gate and push output: {})", path.display()))
            .unwrap_or_default();
        let outcome = classify_push(
            out.code,
            &out.stdout_text(),
            &out.stderr_text(),
            &format!("refs/heads/{}", self.target.branch),
        );
        match outcome {
            PushOutcome::Pushed => {
                self.note(
                    CloudLandStep::Gates,
                    CloudLandStatus::Ok,
                    "the pre-push gates passed".to_owned(),
                );
                self.note(
                    CloudLandStep::Push,
                    CloudLandStatus::Ok,
                    format!("pushed {} to {}", short(head), self.target.branch),
                );
                Ok(())
            }
            PushOutcome::HookFailed => Err(refused(
                CloudLandStep::Gates,
                Refusal::HookFailed,
                format!(
                    "the pre-push gates refused the push{reference}: {}",
                    out.error_tail()
                ),
            )),
            PushOutcome::NonFastForward(summary) => {
                self.note(
                    CloudLandStep::Gates,
                    CloudLandStatus::Ok,
                    "the pre-push gates passed".to_owned(),
                );
                Err(refused(
                    CloudLandStep::Push,
                    Refusal::NonFastForward,
                    format!(
                        "{} moved after it was fetched ({summary}); run land again",
                        self.target.branch
                    ),
                ))
            }
            PushOutcome::Rejected(summary) => {
                self.note(
                    CloudLandStep::Gates,
                    CloudLandStatus::Ok,
                    "the pre-push gates passed".to_owned(),
                );
                // A branch that moved after git read the remote's refs (while
                // the gates ran) is refused by the remote's ref lock, which
                // git reports as `[remote rejected] (cannot lock ref …)`.
                // Whether the branch moved is read back, not parsed.
                if self.remote_tip().await.is_some_and(|now| now != target_tip) {
                    return Err(refused(
                        CloudLandStep::Push,
                        Refusal::NonFastForward,
                        format!(
                            "{} moved while the gates ran ({summary}); run land again",
                            self.target.branch
                        ),
                    ));
                }
                Err(refused(
                    CloudLandStep::Push,
                    Refusal::PushRejected,
                    format!(
                        "the remote refused the push ({summary}){reference}: {}",
                        out.error_tail()
                    ),
                ))
            }
            PushOutcome::Forced => Err(Ended::Failed {
                step: CloudLandStep::Push,
                detail: "the remote reports a forced update, which land never asks for".to_owned(),
            }),
            PushOutcome::Failed => Err(Ended::Failed {
                step: CloudLandStep::Push,
                detail: format!("git push{reference}: {}", out.error_tail()),
            }),
        }
    }

    /// Saves the push's whole output (the pre-push gates' output is its
    /// stderr) as `<git dir>/ah-cloud-land/<session>-<ms>.log` in the
    /// checkout, so a refusal's registry entry can name it; user information
    /// in URLs and secret-looking text are removed first. `None` when it
    /// cannot be written (the refusal is still recorded, without it).
    async fn save_push_output(&self, out: &GitOut) -> Option<PathBuf> {
        let git_dir = self.git.run(&["rev-parse", "--absolute-git-dir"]).await.ok()?;
        if !git_dir.ok() {
            return None;
        }
        let dir = PathBuf::from(git_dir.stdout_line()).join("ah-cloud-land");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join(format!(
            "{}-{}.log",
            self.request.session_id,
            chrono::Utc::now().timestamp_millis()
        ));
        let text = format!(
            "git push --porcelain {} <commit>:refs/heads/{}\nexit status: {:?}\n--- stdout\n{}--- stderr\n{}",
            self.request.remote,
            self.target.branch,
            out.code,
            out.stdout_text(),
            out.stderr_text()
        );
        let text = redact_urls_in(&text);
        let text = ah_domain_types::secret_patterns::blank_secrets(&text);
        std::fs::write(&path, text.as_bytes()).ok()?;
        Some(path)
    }

    /// The landing branch's commit on the remote now, if it can be read.
    async fn remote_tip(&self) -> Option<String> {
        let refname = format!("refs/heads/{}", self.target.branch);
        let out = self.git.run(&["ls-remote", "--heads", &self.request.remote, &refname]).await;
        let out = out.ok().filter(GitOut::ok)?;
        out.stdout_text()
            .lines()
            .find(|line| line.ends_with(&format!("\t{refname}")))
            .and_then(|line| line.split('\t').next())
            .map(str::to_owned)
    }

    // -----------------------------------------------------------------
    // done

    /// Switches the checkout back to the branch (or commit) it was on.
    async fn restore(&mut self) -> Result<(), String> {
        if !self.on_work_branch {
            return Ok(());
        }
        let Some(origin) = self.origin.clone() else {
            return Ok(());
        };
        let switched = match &origin {
            Origin::Branch(name) => self.git.run(&["switch", "--quiet", name]).await,
            Origin::Detached(commit) => {
                self.git.run(&["switch", "--quiet", "--detach", commit]).await
            }
        };
        match switched {
            Ok(out) if out.ok() => {
                self.on_work_branch = false;
                Ok(())
            }
            Ok(out) => Err(format!(
                "the checkout stays on {} (switching back failed: {})",
                self.work_branch(),
                out.error_tail()
            )),
            Err(e) => Err(format!(
                "the checkout stays on {} (switching back failed: {e})",
                self.work_branch()
            )),
        }
    }

    /// After a landing: deletes the work branch and the private refs. After
    /// a refusal both are kept for inspection; the next run replaces them.
    async fn delete_work_branch(&mut self) {
        if self.on_work_branch {
            return;
        }
        let work = self.work_branch();
        if self.git.run(&["branch", "--quiet", "-D", &work]).await.is_ok_and(|o| o.ok()) {
            self.keep_work_branch = false;
        }
        for label in ["target", "source"] {
            let _ = self.git.run(&["update-ref", "-d", &self.private_ref(label)]).await;
        }
    }
}

/// What the fetch step brought.
enum Fetched {
    Branch {
        target_tip: String,
        source_branch: String,
        source_tip: String,
    },
    Bundle {
        target_tip: String,
        bytes: Vec<u8>,
    },
}

impl Fetched {
    fn target_tip(&self) -> &str {
        match self {
            Self::Branch { target_tip, .. } | Self::Bundle { target_tip, .. } => target_tip,
        }
    }
}

fn refused(step: CloudLandStep, refusal: Refusal, detail: String) -> Ended {
    Ended::Refused {
        step,
        refusal,
        detail,
    }
}

fn failed(step: CloudLandStep, error: &std::io::Error) -> Ended {
    Ended::Failed {
        step,
        detail: format!("running git: {error}"),
    }
}

fn read_bundle_file(path: &Path) -> StepResult<Vec<u8>> {
    let step = CloudLandStep::Fetch;
    let file = std::fs::File::open(path)
        .map_err(|e| refused(step, Refusal::NoBundle, format!("{}: {e}", path.display())))?;
    let mut bytes = Vec::new();
    file.take(MAX_BUNDLE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| refused(step, Refusal::NoBundle, format!("{}: {e}", path.display())))?;
    Ok(bytes)
}

/// How the remote answered the push (git's porcelain output,
/// <https://git-scm.com/docs/git-push#_output>: one `<flag>\t<from>:<to>\t
/// <summary>` line per ref).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PushOutcome {
    /// The ref was updated (` ` fast-forward, `*` new ref, `=` up to date).
    Pushed,
    /// No ref was reported, git exited 1 and said it failed to push: the
    /// `pre-push` hook refused (git runs it after connecting, before it
    /// sends).
    HookFailed,
    /// `!` with `[rejected]`: the landing branch moved.
    NonFastForward(String),
    /// `!` with `[remote rejected]` (a server-side hook or protection).
    Rejected(String),
    /// `+`: a forced update, which `land` never asks for.
    Forced,
    /// Anything else (a transport failure).
    Failed,
}

/// Classifies a push of `dst` (`refs/heads/<branch>`) from its exit status,
/// porcelain stdout and stderr.
///
/// A refusing `pre-push` hook and a transport failure both report no ref.
/// They are told apart by git's exit status, not by the text: git exits 1
/// with `error: failed to push some refs to …` when the hook refuses, and
/// 128 (`die()`) when it cannot reach the remote. The hook's own output is
/// the gate's to choose, and reprobuild's gate can print a `fatal:` line of
/// its own (measured with git 2.54 on 2026-11-25).
pub fn classify_push(code: Option<i32>, stdout: &str, stderr: &str, dst: &str) -> PushOutcome {
    let success = code == Some(0);
    let line = stdout.lines().find(|line| {
        line.split('\t').nth(1).is_some_and(|refs| refs.ends_with(&format!(":{dst}")))
    });
    match line {
        Some(line) => {
            let flag = line.chars().next().unwrap_or('?');
            let summary = line.split('\t').nth(2).unwrap_or_default().to_owned();
            match flag {
                '+' => PushOutcome::Forced,
                ' ' | '*' | '=' if success => PushOutcome::Pushed,
                '!' if summary.contains("remote rejected") => PushOutcome::Rejected(summary),
                '!' => PushOutcome::NonFastForward(summary),
                _ => PushOutcome::Failed,
            }
        }
        None if code == Some(1)
            && stderr.lines().any(|l| l.starts_with("error: failed to push some refs")) =>
        {
            PushOutcome::HookFailed
        }
        None => PushOutcome::Failed,
    }
}

/// Whether git refused because the operation would overwrite untracked
/// files of the work tree (`checkout`'s dirty check leaves untracked files
/// alone, so they surface here). Git's message is fixed text:
/// "The following untracked working tree files would be overwritten by …"
/// (merge, switch) or "… already exists in working directory" (`git am`).
fn overwrites_untracked(out: &GitOut) -> bool {
    let text = out.stderr_text();
    text.contains("untracked working tree files would be overwritten")
        || text.contains("already exists in working directory")
}

/// The last path component of `path`.
fn file_name_of(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_owned()
}

/// The first 12 characters of a commit id.
fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// `text` as one registry line: user information removed from URLs, control
/// characters turned into spaces, secret-looking text left out, cut to
/// `max` characters.
fn fit(text: &str, max: usize) -> String {
    let text = redact_urls_in(text);
    let text = ah_domain_types::secret_patterns::blank_secrets(&text);
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(max).collect()
}

// ---------------------------------------------------------------------------
// git

/// Runs git in one directory. Each command's stdout and stderr are read on
/// their own threads (never through `Command::output`, #681), and the
/// command runs on a blocking thread so the runtime keeps serving.
struct Git {
    dir: PathBuf,
}

/// One finished git command.
struct GitOut {
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl GitOut {
    fn ok(&self) -> bool {
        self.code == Some(0)
    }

    fn stdout_text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }

    fn stderr_text(&self) -> String {
        String::from_utf8_lossy(&self.stderr).into_owned()
    }

    fn stdout_line(&self) -> String {
        self.stdout_text().trim().to_owned()
    }

    /// The last lines of stderr (else stdout), on one line.
    fn error_tail(&self) -> String {
        let text = if self.stderr.is_empty() {
            self.stdout_text()
        } else {
            self.stderr_text()
        };
        let lines: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with("hint:"))
            .collect();
        let tail = &lines[lines.len().saturating_sub(DETAIL_TAIL_LINES)..];
        if tail.is_empty() {
            format!(
                "exit status {}",
                self.code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
            )
        } else {
            tail.join(" / ")
        }
    }
}

impl Git {
    async fn run(&self, args: &[&str]) -> std::io::Result<GitOut> {
        self.run_echoing(args, false).await
    }

    /// Runs git and fails the step on a non-zero exit.
    async fn checked(&self, step: CloudLandStep, args: &[&str]) -> StepResult<GitOut> {
        let out = self.run(args).await.map_err(|e| failed(step, &e))?;
        if out.ok() {
            Ok(out)
        } else {
            Err(Ended::Failed {
                step,
                detail: format!("git {}: {}", args.first().unwrap_or(&""), out.error_tail()),
            })
        }
    }

    async fn run_echoing(&self, args: &[&str], echo: bool) -> std::io::Result<GitOut> {
        self.spawn(args, echo, None).await
    }

    /// Runs git with `input` as its stdin.
    async fn run_with_input(&self, args: &[&str], input: Vec<u8>) -> std::io::Result<GitOut> {
        self.spawn(args, false, Some(input)).await
    }

    async fn spawn(
        &self,
        args: &[&str],
        echo: bool,
        input: Option<Vec<u8>>,
    ) -> std::io::Result<GitOut> {
        let dir = self.dir.clone();
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        tokio::task::spawn_blocking(move || run_git_blocking(&dir, &args, echo, input))
            .await
            .map_err(std::io::Error::other)?
    }
}

fn run_git_blocking(
    dir: &Path,
    args: &[String],
    echo: bool,
    input: Option<Vec<u8>>,
) -> std::io::Result<GitOut> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Never wait on a credential prompt nobody can answer.
        .env("GIT_TERMINAL_PROMPT", "0")
        // Git's messages are translated, and the outcomes of push, merge,
        // am and switch are read from them; `C.UTF-8` keeps them in
        // English without taking UTF-8 away from the hooks (glibc falls
        // back to `C` where the locale is missing, still English).
        .env("LC_ALL", "C.UTF-8")
        .env_remove("LANGUAGE")
        // The checkout's own repository, not one an outer environment names.
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE");
    let mut child = command.spawn()?;
    // stdin is written on its own thread, so a child that writes much
    // before it reads all of its input cannot deadlock against us.
    let in_thread = match (input, child.stdin.take()) {
        (Some(input), Some(mut stdin)) => Some(std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        })),
        _ => None,
    };
    let mut stdout = child.stdout.take().ok_or_else(|| std::io::Error::other("no stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| std::io::Error::other("no stderr"))?;
    let out_thread = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let _ = stdout.read_to_end(&mut buffer);
        buffer
    });
    let err_thread = std::thread::spawn(move || {
        let mut buffer = Vec::new();
        let mut reader = BufReader::new(stderr);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            if echo {
                let mut err = std::io::stderr().lock();
                let _ = err.write_all(&line);
                let _ = err.flush();
            }
            buffer.extend_from_slice(&line);
            line.clear();
        }
        buffer
    });
    let status = child.wait()?;
    if let Some(in_thread) = in_thread {
        let _ = in_thread.join();
    }
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    Ok(GitOut {
        code: status.code(),
        stdout,
        stderr,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_outcomes_from_porcelain_output() {
        let dst = "refs/heads/agents";
        let ok = "To /tmp/r.git\n \tabc:refs/heads/agents\t1111..2222\nDone\n";
        assert_eq!(classify_push(Some(0), ok, "", dst), PushOutcome::Pushed);
        let new = "To /tmp/r.git\n*\tabc:refs/heads/agents\t[new branch]\nDone\n";
        assert_eq!(classify_push(Some(0), new, "", dst), PushOutcome::Pushed);
        let behind = "To /tmp/r.git\n!\tabc:refs/heads/agents\t[rejected] (fetch first)\nDone\n";
        assert_eq!(
            classify_push(Some(1), behind, "error: failed to push some refs", dst),
            PushOutcome::NonFastForward("[rejected] (fetch first)".to_owned())
        );
        let declined = "To /tmp/r.git\n!\tabc:refs/heads/agents\t[remote rejected] (pre-receive hook declined)\nDone\n";
        assert!(matches!(
            classify_push(Some(1), declined, "", dst),
            PushOutcome::Rejected(_)
        ));
        let forced = "To /tmp/r.git\n+\tabc:refs/heads/agents\t1111...2222 (forced update)\n";
        assert_eq!(classify_push(Some(0), forced, "", dst), PushOutcome::Forced);
        assert_eq!(
            classify_push(
                Some(1),
                "",
                "gate says no\nerror: failed to push some refs to 'x'\n",
                dst
            ),
            PushOutcome::HookFailed,
            "the pre-push hook refused: no ref reported, exit 1"
        );
        assert_eq!(
            classify_push(
                Some(1),
                "",
                "fatal: the gate's own words\nerror: failed to push some refs to 'x'\n",
                dst
            ),
            PushOutcome::HookFailed,
            "a gate that prints a fatal: line is still the gate refusing"
        );
        assert_eq!(
            classify_push(
                Some(128),
                "",
                "fatal: could not read from remote repository.\n",
                dst
            ),
            PushOutcome::Failed
        );
        let other_ref = "To /tmp/r.git\n \tabc:refs/heads/other\t1111..2222\nDone\n";
        assert_eq!(
            classify_push(Some(0), other_ref, "", dst),
            PushOutcome::Failed
        );
    }

    #[test]
    fn branch_names_follow_check_ref_format() {
        for ok in ["agents", "claude/fix-x-AbC123", "a.b/c_d-e"] {
            assert_eq!(check_branch_name(ok), Ok(()), "{ok}");
        }
        for bad in [
            "", "a..b", "a b", "a:b", "-x/../y", "x.lock", "x/", "/x", "a/.b", "x@{1}", "@",
        ] {
            assert_eq!(check_branch_name(bad), Err(()), "{bad}");
        }
    }

    #[test]
    fn requests_with_unusable_names_are_usage_errors() {
        let base = LandRequest {
            session_id: "session_x".to_owned(),
            checkout: PathBuf::from("/tmp/x"),
            remote: "origin".to_owned(),
            to: None,
            source: LandSource::Branch(None),
            session_repo: None,
            session_branches: vec![],
            host: "h".to_owned(),
            echo_push_output: false,
        };
        assert_eq!(validate_request(&base), Ok(()));
        let bad = |change: &dyn Fn(&mut LandRequest)| {
            let mut request = base.clone();
            change(&mut request);
            validate_request(&request).is_err()
        };
        assert!(bad(&|r| r.remote = "--upload-pack=x".to_owned()));
        assert!(bad(&|r| r.to = Some("+agents".to_owned())));
        assert!(bad(&|r| r.to = Some("a b".to_owned())));
        assert!(bad(
            &|r| r.source = LandSource::Branch(Some("--force".to_owned()))
        ));
        assert!(bad(
            &|r| r.source = LandSource::BundleInSession("../x.r.patch".to_owned())
        ));
    }

    #[test]
    fn registry_text_is_one_line_without_credentials() {
        assert_eq!(
            fit("failed to push to 'https://u:tok@h/o/r'\nhint: x", 2000),
            "failed to push to 'https://h/o/r' hint: x"
        );
        assert!(!fit("key sk-ant-api03-AAAAAAAAAAAAAAAAAAAAAAAA", 2000).contains("sk-ant-api03"));
        assert_eq!(fit("abcdef", 3), "abc");
    }
}
