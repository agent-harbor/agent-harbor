// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah review` — Run automated review agents.
//!
//! Review execution uses the same foreground launcher path as `ah codex`,
//! `ah claude`, and the other direct agent commands. In-place reviews run in
//! the current checkout by default. Local reviews that use an isolated workspace
//! first prepare a workspace, then launch the reviewer with `--working-copy
//! in-place` inside that prepared workspace so cleanup is explicit and
//! auditable. Remote VM/devcontainer reviews preserve the requested working-copy
//! mode because workspace preparation happens inside the guest.

use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::io::IsTerminal;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use ah_domain_types::WorkspacePrepareOutput;
use ah_domain_types::starting_point::{
    StartingPointArtifactKind, StartingPointExecutionEnvironmentKind, StartingPointMode,
};
use anyhow::Context as _;
use clap::{Args, Subcommand, ValueEnum};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::process::Command;
use tokio::task::JoinHandle;

use ah_domain_types::AgentSoftware;
use ah_fs_snapshots::WorkingCopyMode;
use ah_lib_loader::{AhLib, AhLibError};
use ah_local_db::starting_point_selection::{
    StartingPointImageSelectionMode, StartingPointRuntimeSelector,
};
use ah_local_db::{Database, StartingPointRecord, StartingPointStore, TenantContext};
use ah_mux_core::{CommandOptions, Multiplexer, SplitDirection, WindowOptions};
use ah_rest_api_contract::{FilterQuery, Session, SessionStatus};
use ah_rest_client::{RestClient, auth::AuthConfig};

use crate::agent::account_resolution::{
    AccountResolutionConfig, ResolvedCredentials, resolve_account,
};
use crate::agent::start::{AgentStartArgs, CREDENTIALS_STORAGE_OVERRIDE_ENV, HomeIsolationMode};
use crate::agent_launchers::REVIEW_ACCEPTED_REPORT_FILE_ENV;
use crate::implement::LoopMode;
use crate::review_loop::{
    REVIEW_CONFLICT_TEMPLATE_PATH, ReviewConflictLoop, ReviewConflictRequest,
    ReviewConflictResolution, ReviewConflictResolverAgent, ReviewConflictSide,
    resolve_review_conflict, review_loop_resolves_conflicts, validate_review_loop_mode,
};
use crate::review_session::ReviewRunSessions;
use crate::session_progress::{ProgressChannel, slow_threshold_for, with_slow_detector};
use crate::session_report::{
    finish_report_with_loop, harvest_narrative, reports_dir, start_report,
};
use ah_notification_routing::{
    FanOutParent, FinishedRun, RunStep, RunTally, TerminalOutcome, WorkerVerdict,
    spawn_announcement,
};

const DEFAULT_REVIEWERS: &[&str] = &[
    "goal-adherence",
    "test-integrity",
    "security",
    "dependency-hygiene",
    "architecture",
    "duplication",
    "idioms",
    "compatibility",
    "corner-cases",
];

const SECURITY_SUITE_REVIEWERS: &[&str] = &[
    "security-access-control",
    "security-auth",
    "security-execution-boundaries",
    "security-injection",
    "security-secrets",
    "security-lifecycle",
];

const FILE_LIST_PROMPT_LIMIT: usize = 20_000;
// Only referenced by the `#[cfg(unix)]` process-group termination path
// (SIGTERM → grace → SIGKILL); Windows relies on JobObject teardown.
#[cfg(unix)]
const REVIEWER_PROCESS_TERM_GRACE_SECONDS: u64 = 5;
const REVIEW_RECORDING_DAEMON_PUBLICATION_GRACE: Duration = Duration::from_secs(2);
const REVIEW_RECORDING_DAEMON_TERM_GRACE: Duration = Duration::from_secs(5);
const REVIEW_RECORDING_AH_BIN_ENV: &str = "AH_BIN";
#[cfg(windows)]
const REVIEW_RECORDING_AH_BINARY_NAME: &str = "ah.exe";
#[cfg(not(windows))]
const REVIEW_RECORDING_AH_BINARY_NAME: &str = "ah";
const REVIEW_CREDENTIAL_ENV_VARS: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "CODEX_API_KEY",
    "COPILOT_GITHUB_TOKEN",
    "CURSOR_API_KEY",
    "CURSOR_AUTH_TOKEN",
    "GEMINI_API_KEY",
    "GITHUB_COPILOT_TOKEN",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GOOGLE_API_KEY",
    "GOOSE_ANTHROPIC_API_KEY",
    "GOOSE_GEMINI_API_KEY",
    "GOOSE_GOOGLE_API_KEY",
    "GOOSE_OPENAI_API_KEY",
    "GOOSE_OPENROUTER_API_KEY",
    "GOOSE_PROVIDER__API_KEY",
    "OPENCODE_API_KEY",
    "OPENAI_API_KEY",
    "OPENAI_API_KEY_FILE",
    "QWEN_API_KEY",
    "GROK_CODE_XAI_API_KEY",
    "XAI_API_KEY",
    CREDENTIALS_STORAGE_OVERRIDE_ENV,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReviewMergePolicy {
    /// Leave successful coordinator branches for the caller to merge.
    Manual,
    /// Merge the successful coordinator branch back into the invoking branch.
    OnPass,
}

impl ReviewMergePolicy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::OnPass => "on-pass",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReviewPushPolicy {
    /// Never push review-produced changes.
    Never,
    /// Push the invoking branch after a successful automatic merge.
    OnPass,
}

impl ReviewPushPolicy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Never => "never",
            Self::OnPass => "on-pass",
        }
    }
}

/// Multiplexer backends that can launch parallel review panes.
///
/// The general TUI multiplexer enum also includes the native AH multiplexer,
/// but review execution currently needs external backends with window/split
/// APIs.
#[derive(Clone, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReviewMultiplexer {
    /// Auto-detect the best available pane-capable multiplexer.
    Auto,
    /// tmux terminal multiplexer.
    Tmux,
    /// zellij terminal multiplexer.
    Zellij,
    /// GNU screen.
    Screen,
}

impl ReviewMultiplexer {
    fn to_core_type(&self) -> Option<ah_domain_types::MultiplexerType> {
        match self {
            Self::Auto => None,
            Self::Tmux => Some(ah_domain_types::MultiplexerType::Tmux),
            Self::Zellij => Some(ah_domain_types::MultiplexerType::Zellij),
            Self::Screen => Some(ah_domain_types::MultiplexerType::Screen),
        }
    }
}

/// Review code changes or a full codebase using automated review agents.
#[derive(Args, Clone, Debug)]
pub struct ReviewArgs {
    #[command(subcommand)]
    pub command: ReviewCommand,
}

#[derive(Subcommand, Clone, Debug)]
pub enum ReviewCommand {
    /// Review a git diff, commit, branch, or revision range.
    Changes(ReviewChangesArgs),
    /// Review the current tracked codebase without assuming a diff.
    Codebase(ReviewCodebaseArgs),
    /// Clean up reviewer workspaces recorded in a review run manifest.
    Cleanup(ReviewCleanupArgs),
    /// Sweep abandoned reviewer worktrees and branches from previous runs.
    CleanupOrphans(ReviewCleanupOrphansArgs),
    /// Merge reviewer branches from a review run into `ah-review/<run-id>`.
    Merge(ReviewMergeArgs),
    /// Review a milestone's changes and, on pass, close it through the gate.
    ///
    /// Runs the integrity + completion gate (`ah lint` + the `ah milestone
    /// complete` check-then-close logic). On pass it flips the milestone's
    /// `:status:` to `completed`; on failure it reports and leaves status
    /// unchanged. This lets the agentic outer loop stay to just implement →
    /// review without a separate close step.
    Milestone(ReviewMilestoneArgs),
}

/// Review a milestone's changes and close it on pass.
#[derive(Args, Clone, Debug)]
pub struct ReviewMilestoneArgs {
    /// Milestone ID to review and close (e.g. `M2`).
    #[arg(value_name = "ID")]
    pub id: String,

    /// Milestone file (auto-discovers if omitted).
    #[arg(value_name = "FILE")]
    pub file: Option<PathBuf>,

    /// Also run referenced tests before closing.
    #[arg(long)]
    pub run_tests: bool,
}

/// Review a git diff, commit, branch, or revision range.
#[derive(Args, Clone, Debug)]
pub struct ReviewChangesArgs {
    /// Native git diff target to review.
    ///
    /// Examples: `HEAD~3..HEAD`, `main..feature`, `HEAD`, or a branch name.
    /// When omitted, reviews staged changes, then unstaged changes, then the
    /// last commit.
    #[arg(value_name = "COMMIT|BRANCH|RANGE")]
    pub target: Option<String>,

    /// Pathspecs to constrain the reviewed diff.
    #[arg(long = "path", value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    #[command(flatten)]
    pub common: ReviewCommonArgs,
}

/// Review the current tracked codebase without assuming a diff.
#[derive(Args, Clone, Debug)]
pub struct ReviewCodebaseArgs {
    /// Pathspecs to constrain the tracked file inventory and review focus.
    #[arg(long = "path", value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    #[command(flatten)]
    pub common: ReviewCommonArgs,
}

/// Clean up reviewer workspaces recorded by a previous review run.
#[derive(Args, Clone, Debug)]
pub struct ReviewCleanupArgs {
    /// Review run directory containing `parallel-reviewers.json`.
    #[arg(value_name = "RUN_DIR")]
    pub run_dir: PathBuf,

    /// Print cleanup actions without running them.
    #[arg(long)]
    pub dry_run: bool,
}

/// Merge reviewer branches from a review run into `ah-review/<run-id>`.
///
/// Re-runs the same coordinator merge step that `ah review codebase` /
/// `ah review changes` runs at the end of a normal run. Useful when the
/// previous run aborted before the merge ran, or when you want to retry
/// the merge after fixing conflicts by hand.
#[derive(Args, Clone, Debug)]
pub struct ReviewMergeArgs {
    /// Review run directory containing `parallel-reviewers.json`.
    #[arg(value_name = "RUN_DIR")]
    pub run_dir: PathBuf,
}

/// Sweep abandoned reviewer worktrees and branches from previous review runs.
#[derive(Args, Clone, Debug)]
pub struct ReviewCleanupOrphansArgs {
    /// Directory containing review run manifests to sweep.
    ///
    /// Defaults to `<repo-root>/target/ah-review/`. Each direct child that
    /// contains a `parallel-reviewers.json` manifest is treated as a candidate
    /// review run and its recorded workspaces are cleaned up using the same
    /// path as `ah review cleanup`.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,

    /// Print cleanup actions without running them.
    #[arg(long)]
    pub dry_run: bool,
}

/// Flags shared by `ah review changes` and `ah review codebase`.
#[derive(Args, Clone, Debug)]
pub struct ReviewCommonArgs {
    /// Comma-separated list of reviewer types to run.
    ///
    /// Available reviewers: goal-adherence, test-integrity, security,
    /// security-access-control, security-auth, security-execution-boundaries,
    /// security-injection, security-secrets, security-lifecycle,
    /// dependency-hygiene, architecture, duplication, performance, concurrency,
    /// idioms, compatibility, corner-cases, accessibility.
    ///
    /// Default: all non-conditional reviewers.
    #[arg(long, value_delimiter = ',')]
    pub reviewers: Option<Vec<String>>,

    /// Free-form review focus instructions.
    ///
    /// Repeat this flag to provide multiple focus areas, such as a subsystem,
    /// authorization boundary, workflow, or attack class.
    #[arg(long = "focus", value_name = "TEXT")]
    pub focus: Vec<String>,

    /// Run only the security reviewer unless combined with --reviewers or
    /// other reviewer shortcut flags.
    #[arg(long)]
    pub security: bool,

    /// Run the full focused security reviewer suite.
    #[arg(long = "security-suite")]
    pub security_suite: bool,

    /// Run the focused authentication/session security reviewer.
    #[arg(long = "security-auth")]
    pub security_auth: bool,

    /// Run the focused access-control and IDOR security reviewer.
    #[arg(long = "security-access-control")]
    pub security_access_control: bool,

    /// Run the focused execution, extension, automation, and sandbox boundary
    /// reviewer.
    #[arg(long = "security-execution-boundaries")]
    pub security_execution_boundaries: bool,

    /// Run the focused injection and unsafe parsing security reviewer.
    #[arg(long = "security-injection")]
    pub security_injection: bool,

    /// Run the focused secrets, data exposure, and auditability reviewer.
    #[arg(long = "security-secrets")]
    pub security_secrets: bool,

    /// Run the focused lifecycle, race, and stale-capability security reviewer.
    #[arg(long = "security-lifecycle")]
    pub security_lifecycle: bool,

    /// Run the test-integrity reviewer.
    #[arg(long = "test-integrity")]
    pub test_integrity: bool,

    /// Run the goal-adherence reviewer.
    #[arg(long = "goal-adherence")]
    pub goal_adherence: bool,

    /// Run the dependency-hygiene reviewer.
    #[arg(long = "dependency-hygiene")]
    pub dependency_hygiene: bool,

    /// Run the architecture/layering reviewer.
    #[arg(long)]
    pub architecture: bool,

    /// Run the duplication/DRY reviewer.
    #[arg(long)]
    pub duplication: bool,

    /// Run the performance reviewer.
    #[arg(long)]
    pub performance: bool,

    /// Run the concurrency reviewer.
    #[arg(long)]
    pub concurrency: bool,

    /// Run the idioms/conventions reviewer.
    #[arg(long)]
    pub idioms: bool,

    /// Run the compatibility-policy reviewer.
    #[arg(long)]
    pub compatibility: bool,

    /// Run the corner-cases reviewer.
    #[arg(long = "corner-cases")]
    pub corner_cases: bool,

    /// Run the accessibility reviewer.
    #[arg(long)]
    pub accessibility: bool,

    /// Agent software to use for review agents.
    ///
    /// Defaults from the hidden `AH_AGENT` env var when set (an explicit `--agent`
    /// still wins), so an agentic campaign that pins one agent has its reviewers
    /// use that agent instead of the full default reviewer fan-out.
    #[arg(long, env = "AH_AGENT", hide_env = true, default_value = "claude")]
    pub agent: AgentSoftware,

    /// Model override passed to the selected direct agent launcher.
    #[arg(long)]
    pub model: Option<String>,

    /// Credential account to use for the selected direct agent launcher.
    /// When set, every reviewer in the campaign launches with this single
    /// account (back-compat). To fan out N reviewers across multiple
    /// accounts, leave `--account` unset and pass
    /// `--accounts-strategy auto` (or configure `accounts.toml`).
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// Strategy for assigning accounts to reviewer slots when `--account`
    /// is not given. One of: `default` | `round-robin` | `highest-limit`
    /// | `auto`. Overrides `accounts.toml` for this invocation. `auto`
    /// runs the scored policy (see
    /// `specs/Credentials-Management.md`); with 2+ active
    /// accounts for the agent it fans out reviewers across accounts.
    #[arg(long = "accounts-strategy", value_name = "STRATEGY")]
    pub accounts_strategy: Option<ah_credentials::SelectionStrategy>,

    /// Disable the launcher sandbox for review agents.
    #[arg(long)]
    pub no_sandbox: bool,

    /// Sandbox type for review agents when the launcher sandbox is enabled.
    #[arg(long, default_value = "local")]
    pub sandbox_type: String,

    /// Allow or deny network access in the launcher sandbox.
    ///
    /// Defaults to `true` for sandboxed review agents so the selected LLM
    /// launcher can reach its provider API. Pass `--allow-network false` to
    /// force an offline review sandbox.
    #[arg(long, value_parser = crate::agent::start::parse_bool)]
    pub allow_network: Option<bool>,

    /// Allow or deny container access in the launcher sandbox.
    #[arg(long, value_parser = crate::agent::start::parse_bool)]
    pub allow_containers: Option<bool>,

    /// Allow or deny VM workloads in the launcher sandbox.
    #[arg(long = "allow-vms", value_parser = crate::agent::start::parse_bool)]
    pub allow_vms: Option<bool>,

    /// Allow or deny KVM access in the launcher sandbox.
    #[arg(long, value_parser = crate::agent::start::parse_bool)]
    pub allow_kvm: Option<bool>,

    /// VM orchestrator backend for VM review agents.
    #[arg(long, default_value = "auto")]
    pub vm_orchestrator: String,

    /// Guest OS to target when choosing a VM orchestrator.
    #[arg(long, default_value = "auto")]
    pub vm_guest_os: String,

    /// Name of an existing VM to use for VM review agents.
    ///
    /// Only the VM executor reads this (`ah agent start`'s devcontainer path
    /// never looks at `--vm-name`; the devcontainer launcher's `vm_name` spec
    /// field carries the OCI image reference instead), so passing it without
    /// `--sandbox-type vm` is refused rather than silently ignored.
    #[arg(long)]
    pub vm_name: Option<String>,

    /// Starting point mode or ID for workspace provisioning in review agents.
    #[arg(long = "starting-point", value_name = "MODE|ID")]
    pub starting_point: Option<ah_domain_types::starting_point::StartingPointMode>,

    /// Enable web search capabilities for agents that support it.
    #[arg(long)]
    pub web: bool,

    /// Maximum number of reviewer sessions to run concurrently.
    ///
    /// Defaults to all reviewers when `--working-copy` selects isolation, and
    /// to 1 for in-place review. Values above the reviewer count are capped.
    #[arg(long, short = 'j', value_name = "N")]
    pub jobs: Option<usize>,

    /// What to do with the coordinator branch after all reviewers pass.
    ///
    /// `manual` keeps the current behavior: `ah review` creates
    /// `ah-review/<run-id>` and prints the merge command for the caller.
    /// `on-pass` automatically merges a produced coordinator branch into the
    /// invoking branch after reviewer verification succeeds. If reviewers
    /// produce no branches, automatic merging is a successful no-op. Automatic
    /// merging requires an isolated reviewer working copy.
    #[arg(long = "merge-policy", value_enum, default_value_t = ReviewMergePolicy::Manual)]
    pub merge_policy: ReviewMergePolicy,

    /// What to do after a successful automatic review merge.
    ///
    /// `on-pass` pushes the invoking branch after `--merge-policy on-pass`
    /// lands a coordinator branch, or after a no-branch remote patch handoff
    /// advances the invoking branch. Clean reviews with no new commits do not
    /// push. Pushes require the invoking branch to have an upstream configured.
    #[arg(long = "push-policy", value_enum, default_value_t = ReviewPushPolicy::Never)]
    pub push_policy: ReviewPushPolicy,

    /// Multiplexer to use for concurrent review panes.
    #[arg(long, value_enum)]
    pub multiplexer: Option<ReviewMultiplexer>,

    /// Working copy mode for reviewer execution.
    ///
    /// Defaults to in-place.
    #[arg(long = "working-copy", value_enum)]
    pub working_copy: Option<WorkingCopyMode>,

    /// Filesystem snapshot provider for isolated reviewer workspaces.
    #[arg(long = "fs-snapshots", value_enum, default_value = "auto")]
    pub fs_snapshots: crate::tui::FsSnapshotsType,

    /// Controls whether review agents run with an Agent Harbor managed HOME.
    ///
    /// Use `host` when reviewers must use the caller's existing agent login.
    #[arg(long = "home-isolation", value_enum, default_value = "isolated")]
    pub home_isolation: HomeIsolationMode,

    /// Directory for review prompts and JSON output files.
    #[arg(long = "output-dir")]
    pub output_dir: Option<PathBuf>,

    /// Directory where generated reviewer prompts should be written.
    #[arg(long = "prompt-dir")]
    pub prompt_dir: Option<PathBuf>,

    /// Leave prepared reviewer workspaces and temporary review branches behind.
    ///
    /// By default, workspaces prepared by `ah review` are cleaned after reviewer
    /// completion. Use this for debugging a failed reviewer workspace.
    #[arg(long = "keep-workspaces")]
    pub keep_workspaces: bool,

    /// Print generated reviewer prompts to stdout.
    #[arg(long = "print-prompts")]
    pub print_prompts: bool,

    /// Generate prompts and command lines without launching agents.
    #[arg(long)]
    pub dry_run: bool,

    /// Also print the run's artifact paths.
    ///
    /// The advertised interface is `ah session report <run-id>`; these paths are
    /// for debugging (`specs/Agent-Notification-Channel.md` § "What the start
    /// command says"). They used to be printed unconditionally, as five
    /// coordinates a reader was expected to learn — and two of the five were
    /// wrong.
    #[arg(long, short = 'v')]
    pub verbose: bool,

    /// Where this review's outer loop sits on the rigid-to-dynamic spectrum
    /// (`specs/Long-Horizon-Task-Execution.md` section "Axis A").
    ///
    /// `rigid` stops on a conflict between two reviewers' fixes and hands it to
    /// you. `smart` launches an agent at that one decision point, verifies what
    /// it produced, and lands it -- falling back to `rigid`'s outcome when the
    /// resolution cannot be verified. `agentic` currently behaves as `smart` for
    /// this decision point; the session-driven review loop is a later milestone.
    /// `program` is refused with a reason.
    ///
    /// This is **not** `--merge-policy`, which decides whether the coordinator
    /// branch lands on your branch. This decides who resolves a conflict between
    /// reviewers.
    ///
    /// The same enum as `ah implement --loop`: one axis, one vocabulary.
    #[arg(long = "loop", value_enum, default_value = "smart")]
    pub loop_mode: LoopMode,

    /// The command that proves a `--loop smart` conflict resolution is safe to
    /// land, replacing the derived one.
    ///
    /// Run in the coordinator worktree via `sh -c`. Without it the check is
    /// derived for a Cargo workspace (`cargo check --workspace --all-targets`,
    /// then `cargo test -p` for the packages owning the conflicting files), and
    /// a project where none can be derived refuses to land a resolution rather
    /// than landing an unverified one. Set it to this project's fast gate when
    /// the derived one is too slow to be worth enabling.
    #[arg(long = "resolution-check", value_name = "COMMAND")]
    pub resolution_check: Option<String>,

    /// Raise the soft threshold after which this run reports itself as
    /// `session.slow` on the agent notification channel, e.g. `2h`.
    ///
    /// Declared as `Option<String>` with no clap `default_value` because it
    /// participates in the configuration precedence chain: a clap-supplied
    /// default is indistinguishable from an explicit override and would stomp on
    /// `notifications.slow-threshold` in a repo or user config
    /// (`specs/Configuration.md`). It may be raised for a slow-by-design run; it
    /// may not be zero, because silence on that channel only means healthy while
    /// the detector runs.
    #[arg(long = "slow-threshold", value_name = "DURATION")]
    pub slow_threshold: Option<String>,

    /// `--detach` / `--no-detach`, defined once for every launching command.
    ///
    /// The spelling, the environment variable (`AH_DETACH_AGENTS`) and the
    /// configuration key (`agents.detach = auto | always | never`) are
    /// `specs/Auto-Daemonization.md` § "Choosing foreground or detached"; this
    /// is that section's implementation-gap item 3, and the flags are
    /// `crate::common_agent_flags::DetachFlags` rather than two bools of
    /// `ah review`'s own, because item 3's whole point is that these cannot
    /// drift apart between commands.
    ///
    /// `auto` for `ah review` is `IN_AGENT_SHELL` only — declared, with its
    /// argument, as `crate::common_agent_flags::DETACH_REVIEW`. Unlike the
    /// spec's generic `auto` it does **not** detach merely because stdout is
    /// not a terminal: `ah review`'s exit code is the review verdict, and every
    /// piped or CI caller relies on that.
    ///
    /// A detached run's id is a session id: `ah session report`,
    /// `ah session show|timeline|files|logs` all take it.
    ///
    /// This is **not** `--keep-workspaces`: detachment decides who waits for
    /// the run, not what survives it.
    #[command(flatten)]
    pub detach: crate::common_agent_flags::DetachFlags,
}

impl ReviewArgs {
    pub async fn run(self, ah_lib: &AhLib) -> anyhow::Result<()> {
        match self.command {
            ReviewCommand::Cleanup(args) => cleanup_review_run(args).await,
            ReviewCommand::CleanupOrphans(args) => cleanup_review_orphans(args).await,
            ReviewCommand::Merge(args) => merge_review_run(args).await,
            ReviewCommand::Milestone(args) => review_milestone(args).await,
            command => {
                let invocation = ReviewInvocation::from(command);
                invocation.run(ah_lib).await
            }
        }
    }
}

#[derive(Clone, Debug)]
struct ReviewInvocation {
    mode: ReviewSubjectKind,
    target: Option<String>,
    paths: Vec<PathBuf>,
    common: ReviewCommonArgs,
}

struct PreparedReviewPlanRequest<'a> {
    ah_lib: &'a AhLib,
    subject: &'a ReviewSubject,
    reviewers: &'a [String],
    run_dir: &'a Path,
    repo_root: &'a Path,
    working_copy: WorkingCopyMode,
}

impl ReviewInvocation {
    async fn run(self, ah_lib: &AhLib) -> anyhow::Result<()> {
        let repo_root = git_repo_root()?;
        let subject = self.review_subject()?;
        if subject.is_empty_changeset() {
            println!("No changes to review.");
            return Ok(());
        }

        let reviewers = resolve_reviewers(&self.common);
        validate_reviewers(&reviewers)?;
        let execution = resolve_review_execution(&self.common, reviewers.len())?;
        validate_review_configuration(&self.common, execution)?;
        // Resolved here, before a run directory, a recording daemon or a
        // workspace exists: a refused mode must cost nothing, and `program` is
        // refused.
        let loop_mode = validate_review_loop_mode(self.common.loop_mode)?;
        let review_ah_lib = review_ah_lib_for_repo(ah_lib, &repo_root);
        let run_started = Instant::now();
        let run_dir = review_run_dir(&self.common, &repo_root);
        fs::create_dir_all(&run_dir)
            .with_context(|| format!("failed to create review output dir {}", run_dir.display()))?;
        // The run's identity, and a **session id**: the run registers a session
        // of its own whose children are its reviewers (M8, `review_session`), so
        // this one id is what `ah session report`, `show`, `timeline`, `files`
        // and `logs` all resolve. It used to be a run-directory name and
        // nothing else, which is why `session report` had to accept a second id
        // namespace and every other command answered it with a 404.
        let run_id = review_run_id(&run_dir).to_string();
        let run_id = run_id.as_str();

        // Registered before anything is launched, and — on the detached path —
        // before this process returns, so the id printed below resolves from
        // the moment it is printed. `None` only when the session database
        // cannot be opened, which `ReviewRunSessions::open` reports on stderr.
        let run_sessions = if self.common.dry_run {
            None
        } else {
            let sessions = crate::review_session::ReviewRunSessions::open(run_id).await;
            if let Some(sessions) = sessions.as_ref() {
                sessions
                    .register_run(&subject.summary, &repo_root, self.common.agent, &reviewers)
                    .await;
                // The run's children, registered HERE — before the execution
                // shape is branched on, before the detach decision, before any
                // workspace exists — so no execution path can omit them
                // (milestone M2). This used to live inside
                // `run_prepared_reviewers`, which an `--working-copy in-place`
                // single-reviewer run never reaches: such a run registered
                // itself and no children, and a `children` query over that
                // state reports "no children" for a run that fanned out to
                // one. `register_reviewers` records the caller's checkout as
                // each child's workspace, which is where an in-place reviewer
                // really runs; the prepared path re-registers each child with
                // its clone and console log before launching it.
                sessions.register_reviewers(&reviewers, &repo_root, self.common.agent).await;
            }
            sessions
        };

        // Detached launch. Decided here — after every refusal that must cost
        // nothing, and after the run directory and the session exist, but
        // before the recording daemon, any workspace or any reviewer — so the
        // child owns every resource the run allocates and this process owns
        // none of them.
        if !self.common.dry_run
            && crate::review_detach::detach_requested(
                &crate::common_agent_flags::DETACH_REVIEW,
                self.common.detach,
                Some(&repo_root),
            )
        {
            return self
                .launch_detached(
                    &run_dir,
                    run_id,
                    &reviewers,
                    execution,
                    run_sessions.as_ref(),
                )
                .await;
        }

        // Declared empty and filled INSIDE the block below, which is the last
        // early return between registering this run's children and finishing
        // them.
        //
        // It used to be `Some(ReviewRecordingDaemonGuard::new(..)?)` right
        // here. A recording daemon that would not start therefore returned
        // from `run` before `finish_unreported_run` and before the
        // `finish_run` at the bottom, so the parent AND every child it had
        // just registered were left reading `running` for ever — with no
        // terminal parent to hint that the run was over, and nothing for a
        // reader to wait on. Not an ordering violation, because the parent
        // never went terminal; just a run that silently never ended, which
        // for a detached caller is indistinguishable from one still working.
        //
        // Moving the construction inside the block routes that failure through
        // the same tail as every other setup failure. The structural point is
        // that there is now exactly ONE `return` between registration and
        // settlement, and it is the detach handoff above — every other
        // failure in this function falls through to `finish_unreported_run`
        // and `finish_run`.
        //
        // What that does NOT close, and a detach helper must: the handoff
        // itself can fail (`current_exe`, `launch_detached_review_run`, the
        // early-death check), and on those paths neither this process nor a
        // child settles the children this process has already registered.
        // That failure site is M4's, not this one's, and it is recorded in
        // `milestones/2026-10-01-agentic-ux-improvements.milestones.org` M3
        // rather than silently left here.
        let mut recording_daemon_guard: Option<ReviewRecordingDaemonGuard> = None;

        // What the reviewers' schema gates spend, declared out here so that
        // every reporting site below — the fan-out's own report, and the
        // backstop for a run that never reached it — reads the same ledger.
        // One ledger, two readers, rather than each surface counting for
        // itself: M7's third deliverable is that the report and `show` agree,
        // and two counts cannot.
        let attempt_ledger = ReviewAttemptLedger::default();

        let review_result = async {
            if !self.common.dry_run {
                recording_daemon_guard = Some(ReviewRecordingDaemonGuard::new(
                    &run_dir,
                    self.common.agent,
                )?);
                prepare_review_starting_point_provenance(&self.common, &repo_root, &run_dir)
                    .await?;
                validate_live_review_launch(&self.common, execution, &run_dir).await?;
                recording_daemon_guard
                    .as_mut()
                    .expect("live reviews create a recording-daemon guard")
                    .capture_daemon_pid()?;
            }

            println!("Review scope: {}", subject.scope_label());
            println!("Review target:\n{}\n", subject.summary);
            println!(
                "Running {} reviewer(s) with concurrency {} via ah {}: {}",
                reviewers.len(),
                execution.concurrent_sessions,
                launcher_for_agent(self.common.agent)?.subcommand,
                reviewers.join(", ")
            );
            println!(
                "Completion policy: merge={}, push={}",
                self.common.merge_policy.as_str(),
                self.common.push_policy.as_str()
            );
            // Printed next to the completion policy and never merged into it:
            // they are different decisions (who resolves a conflict between
            // reviewers, versus whether the coordinator branch lands), and
            // conflating them is the defect `--loop` exists to remove.
            println!(
                "Loop mode: {} ({})",
                loop_mode.as_str(),
                review_loop_summary(loop_mode)
            );

            // What a supervising reader is told, per
            // `specs/Agent-Notification-Channel.md` § "What the start command
            // says": the id, the one command that turns the run into an answer,
            // and — conditionally — the notification.
            //
            // This block used to print five artifact coordinates instead, on the
            // reasoning that a reviewer that dies leaves its window and processes
            // alive so liveness reads as health. That problem is real; a list of
            // paths was the wrong answer to it. Two of the five were wrong (the
            // reports glob named a directory one level above where reports are
            // archived, and the log advertised as "reviewer output" stays empty
            // until the worker exits because agents in non-interactive mode
            // buffer), and a reader cannot tell a wrong coordinate from an empty
            // one. `ah session report <run-id>` resolves an id instead, and
            // `session.finished` names exactly it.
            println!();
            println!(
                "{}",
                spawn_announcement(
                    "review",
                    run_id,
                    &format!("{} reviewer(s)", reviewers.len()),
                    &review_artifact_coordinates(&run_dir, execution),
                    self.common.verbose,
                )
            );

            // The run's report exists from here — BEFORE the execution shape is
            // branched on — for the same reason M2 moved the reviewer
            // registration to this point: so that no execution path can omit
            // it. One did. `start_report` was reached only from
            // `run_prepared_reviewers` and from the detached launcher, so a
            // FOREGROUND in-place single-reviewer run — which is
            // `ah review`'s default shape
            // (`default_review_execution_runs_in_place_sequentially`) — stored
            // no report at all, and `finish_unreported_run` then returned
            // early because its gate is "is the existing report still
            // running". So `ah session report <run-id>`, which
            // `specs/Agent-Notification-Channel.md` § "The final report" makes
            // the *single* advertised interface and which the run's own banner
            // advertises three lines above this, answered "no report for
            // <id>" for the default invocation. Discovered by M7's in-place
            // cell, whose subject is the retry counts that report has to
            // carry.
            //
            // `run_prepared_reviewers` still calls it again, with each
            // reviewer's workspace filled in; this one knows only the
            // reviewers' names, which is what makes the command answer at all.
            if !self.common.dry_run {
                if let Err(error) = reports_dir().and_then(|dir| {
                    start_report(
                        &dir,
                        run_id,
                        "review",
                        "reviewers",
                        &reviewers,
                        &std::collections::BTreeMap::new(),
                        &review_artifact_coordinate_paths(&run_dir),
                    )
                    .map(|_| ())
                }) {
                    // Never fatal: a run that cannot write its report must
                    // still run.
                    tracing::warn!("could not start the run's session report: {error:#}");
                }
                // And the phase it is in, so a reader polling the longest phase
                // of the run is told what is happening rather than only that
                // something is.
                self.announce_phase(run_id, &ReviewRunProgress::new(), &attempt_ledger);
            }

            if execution.uses_prepared_workspaces() && !self.common.dry_run {
                return self
                    .run_prepared_reviewers(
                        &review_ah_lib,
                        &subject,
                        &reviewers,
                        &run_dir,
                        &repo_root,
                        execution,
                        loop_mode,
                        run_sessions.as_ref(),
                        &attempt_ledger,
                    )
                    .await;
            }

            let prompt_package = build_prompt_package(
                &review_ah_lib,
                &subject,
                &self.common,
                &self.paths,
                &run_dir,
                &reviewers,
            )?;
            let reviewer_runs = write_prompt_files(&self.common, &run_dir, &prompt_package)?;

            if self.common.print_prompts {
                for prompt in &prompt_package {
                    println!("\n--- BEGIN {} PROMPT ---\n", prompt.reviewer);
                    println!("{}", prompt.body);
                    println!("\n--- END {} PROMPT ---\n", prompt.reviewer);
                }
            }

            if self.common.dry_run {
                let per_reviewer_accounts = resolve_per_reviewer_accounts(
                    subject.kind,
                    &self.common,
                    &reviewers,
                    chrono::Utc::now(),
                )
                .await?;
                println!("\n--- Dry Run ---");
                for (reviewer_index, run) in reviewer_runs.iter().enumerate() {
                    let dry_run_working_copy = if execution.uses_prepared_workspaces() {
                        WorkingCopyMode::InPlace
                    } else {
                        execution.working_copy
                    };
                    let dry_run_repo_root = if execution.uses_prepared_workspaces() {
                        Path::new("<prepared-workspace>")
                    } else {
                        &repo_root
                    };
                    if execution.uses_prepared_workspaces() {
                        println!(
                            "{} workspace: ah branch create --json --cwd {} --working-copy {}",
                            run.reviewer,
                            repo_root.display(),
                            execution.working_copy.as_str()
                        );
                    }
                    let account_override =
                        per_reviewer_accounts.get(reviewer_index).and_then(|opt| opt.as_deref());
                    let args = build_launcher_args_with_account(
                        &self.common,
                        &run.prompt_file,
                        dry_run_repo_root,
                        dry_run_working_copy,
                        &[],
                        account_override,
                    )?;
                    println!("{}: {}", run.reviewer, format_command_for_display(&args));
                    println!("  prompt: {}", run.prompt_file.display());
                    println!("  report: {}", run.output_file.display());
                }
                return Ok(());
            }

            // The in-place path's children reach a terminal state one by one,
            // here, because this is where their work ends.
            //
            // Registering them (above) without finishing them would be a
            // regression, not a half-fix: the parent's terminal state is
            // decided after this block returns, and a child still claiming to
            // run under a finished parent is the ordering
            // `specs/Task-Resource-Management.md` §6 forbids and the exact
            // thing `ReviewRunSessions::finish_reviewer` exists to prevent on
            // the fan-out path. A reviewer that never ran because an earlier
            // one failed is `cancelled` — true, and terminal — rather than
            // left `running` forever.
            let mut reviewer_failure = None;
            for (index, run) in reviewer_runs.iter().enumerate() {
                let result = self
                    .run_single_reviewer(run, &repo_root, execution.working_copy, &attempt_ledger)
                    .await;
                let outcome = if result.is_ok() {
                    TerminalOutcome::Succeeded
                } else {
                    TerminalOutcome::Failed
                };
                if let Some(sessions) = run_sessions.as_ref() {
                    sessions.finish_reviewer(&run.reviewer, outcome).await;
                }
                if let Err(error) = result {
                    if let Some(sessions) = run_sessions.as_ref() {
                        for skipped in &reviewer_runs[index + 1..] {
                            sessions
                                .finish_reviewer(&skipped.reviewer, TerminalOutcome::Cancelled)
                                .await;
                        }
                    }
                    reviewer_failure = Some(error);
                    break;
                }
            }
            if let Some(error) = reviewer_failure {
                return Err(error);
            }

            println!("All review agents completed with pass verdicts.");
            Ok(())
        }
        .await;

        let review_result = match recording_daemon_guard.as_mut() {
            Some(guard) => finish_review_invocation(review_result, guard.cleanup()),
            None => review_result,
        };

        // The backstop against the one failure a detached launch turns from an
        // error into indefinite silence: a run that died BEFORE it reached its
        // own reporting step — a recording daemon that would not start, a
        // starting point that would not resolve, a workspace provider that
        // refused. In the foreground that failure is simply this command's
        // stderr and its exit code, and the caller is standing there reading
        // them. Detached, this process is gone and the only things the caller
        // has are the run's report and the notification channel, so a report
        // still saying `running` and an event that never arrives is a
        // supervising agent waiting forever.
        //
        // Keyed on the report still being `running` rather than on the failure
        // or on the detach decision, so it cannot clobber the detailed report a
        // fan-out already assembled, and so it is one predicate rather than a
        // list of failure sites to keep in step.
        self.finish_unreported_run(
            run_id,
            &run_dir,
            run_started,
            review_result.as_ref().err(),
            run_sessions.as_ref(),
            &attempt_ledger,
        )
        .await;

        // The fan-out path (`run_prepared_reviewers`) decides the parent's
        // terminal state itself, because only it knows whether every child's
        // resources were released — including leaving the parent non-terminal
        // when one did not. Every other path ends here: an in-place review,
        // which allocates no per-reviewer resources, and a run that failed
        // during setup, which never got as far as allocating any. Asking
        // whether the decision has already been made is what keeps this from
        // overwriting it, and from leaving it unmade.
        if let Some(sessions) = run_sessions.as_ref() {
            if !sessions.parent_is_decided() {
                let outcome = if review_result.is_ok() {
                    TerminalOutcome::Succeeded
                } else {
                    TerminalOutcome::Failed
                };
                sessions.finish_run(outcome, true).await;
            }
        }

        review_result
    }

    /// Put the phase a live run is in, and what it has retried so far, on the
    /// report a caller reads.
    ///
    /// Best-effort and never fatal, like every other write to the report store:
    /// a run that cannot write its report must still run (see
    /// `crate::session_report`'s module header). A `--dry-run` has no report at
    /// all and this is a no-op for it.
    ///
    /// Called at every phase boundary rather than on a timer, because a phase
    /// boundary is the only moment the answer changes and a timer would be a
    /// second mechanism to keep in step with the first.
    fn announce_phase(
        &self,
        run_id: &str,
        progress: &ReviewRunProgress,
        attempts: &ReviewAttemptLedger,
    ) {
        if self.common.dry_run {
            return;
        }
        let recorded = attempts.report_attempts();
        if let Err(error) = reports_dir().and_then(|dir| {
            crate::session_report::record_report_progress(
                &dir,
                run_id,
                &crate::session_report::ReportProgress {
                    phase: progress.phase_name(),
                    disposition: progress.disposition().map(ReviewDisposition::as_str),
                    attempts: &recorded,
                    failure: None,
                },
            )
            .map(|_| ())
        }) {
            tracing::debug!("could not record the run's phase on its report: {error:#}");
        }
    }

    /// If this run's report is still `running`, finish it and publish the one
    /// `session.finished` nothing else is going to publish.
    ///
    /// A no-op — and the ordinary case — when the run reached its own reporting
    /// step, which assembles a report with every worker's verdict and narrative
    /// in it; overwriting that with a bare "failed" would be a regression, which
    /// is why this asks about the report rather than about the error.
    async fn finish_unreported_run(
        &self,
        run_id: &str,
        run_dir: &Path,
        started: Instant,
        error: Option<&anyhow::Error>,
        run_sessions: Option<&crate::review_session::ReviewRunSessions>,
        attempts: &ReviewAttemptLedger,
    ) {
        if self.common.dry_run {
            return;
        }
        let Ok(dir) = reports_dir() else {
            return;
        };
        match crate::session_report::load_report(&dir, run_id) {
            Ok(report) if report.is_running() => {}
            // No report at all, or one that already reached a terminal state.
            _ => return,
        }
        let mut finished = FinishedRun::session(
            run_id,
            "review",
            if error.is_some() {
                TerminalOutcome::Failed
            } else {
                // A run whose report is still `running` while the invocation
                // succeeded should not happen; report it as succeeded rather
                // than inventing a failure, and let the missing detail speak.
                TerminalOutcome::Succeeded
            },
            started.elapsed(),
        );
        if error.is_some() {
            finished = finished.with_run_steps(vec![RunStep::failed("review setup")]);
        }
        // The retry accounting survives this path too, which is the one that
        // matters most for it: a run that died before reaching its own
        // reporting step is a run whose caller has nothing but this report, and
        // "it was retried three times and the budget is gone" is the single
        // most useful thing such a report can carry.
        let recorded = attempts.report_attempts();
        if let Err(report_error) = crate::session_report::finish_report_with_progress(
            &dir,
            &finished,
            &std::collections::BTreeMap::new(),
            &review_artifact_coordinate_paths(run_dir),
            None,
            None,
            &crate::session_report::ReportProgress {
                phase: None,
                disposition: None,
                attempts: &recorded,
                failure: None,
            },
        ) {
            tracing::warn!(
                "could not finish the report of a run that never reported: {report_error:#}"
            );
        }
        // The run's own registration is the recipient when nothing encloses
        // this process — which is the detached case, where this backstop is the
        // only thing that will ever report the failure.
        if let Some(channel) =
            ProgressChannel::attach(run_sessions.map(ReviewRunSessions::run_id)).await
        {
            channel.publish_finished(&finished).await;
        }
    }

    /// Spawn the run in a detached child and print its coordinates.
    ///
    /// Everything this does before returning is what makes the id it prints
    /// usable: the session is already registered (by the caller), the stored
    /// report already answers `ah session report <id>`, and the run directory
    /// is already claimed for the child so no sweeper can release its
    /// workspaces. See `crate::review_detach` for the owner/lifetime argument.
    async fn launch_detached(
        &self,
        run_dir: &Path,
        run_id: &str,
        reviewers: &[String],
        execution: ReviewExecution,
        run_sessions: Option<&crate::review_session::ReviewRunSessions>,
    ) -> anyhow::Result<()> {
        // Written before the child is spawned, so the command the announcement
        // is about to advertise answers immediately rather than for the first
        // time an hour later — and, if the child dies on its first instruction,
        // answers at all.
        let artifacts = review_artifact_coordinate_paths(run_dir);
        if let Err(error) = reports_dir().and_then(|dir| {
            start_report(
                &dir,
                run_id,
                "review",
                "reviewers",
                reviewers,
                &std::collections::BTreeMap::new(),
                &artifacts,
            )
            .map(|_| ())
        }) {
            tracing::warn!("could not start the detached run's session report: {error:#}");
        }

        // Settling this run, used by every path below that does not hand it to
        // a live child. ONE implementation, because there are two such paths —
        // a handoff that fails and a child that dies inside the liveness grace
        // — and they must leave the same state.
        //
        // The children WERE registered, before the detach decision, so that no
        // execution path could omit them; and on these paths none of them ever
        // ran, because the process that was to run them never got going.
        // `finish_run` settles them as `cancelled` before it marks the parent,
        // which is the only reason this is entitled to assert a terminal
        // parent at all.
        let settle_failed_launch = |outcome: TerminalOutcome| {
            let artifacts = artifacts.clone();
            async move {
                let finished = FinishedRun::session(run_id, "review", outcome, Duration::ZERO)
                    .with_run_steps(vec![RunStep::failed("detached launch")]);
                if let Err(error) = reports_dir().and_then(|dir| {
                    finish_report_with_loop(
                        &dir,
                        &finished,
                        &std::collections::BTreeMap::new(),
                        &artifacts,
                        None,
                        None,
                    )
                    .map(|_| ())
                }) {
                    tracing::warn!("could not finish the failed detached run's report: {error:#}");
                }
                if let Some(channel) =
                    ProgressChannel::attach(run_sessions.map(ReviewRunSessions::run_id)).await
                {
                    channel.publish_finished(&finished).await;
                }
                if let Some(sessions) = run_sessions {
                    sessions.finish_run(outcome, true).await;
                }
            }
        };

        // The handoff, and the ONE early return between registering this run's
        // children and settling them.
        //
        // M3 moved `ReviewRecordingDaemonGuard::new` inside the review's
        // `async` block so that every setup failure fell through to
        // `finish_unreported_run` and `finish_run`, and recorded what it did
        // not close: this handoff can itself fail — `current_exe`, the spawn,
        // the early-death check — and on those paths neither this process nor
        // a child would settle the children this process has already
        // registered. The parent never goes terminal, so it is not an ordering
        // violation; it is a run that silently never ends, which for a
        // detached caller is indistinguishable from one still working.
        //
        // `hand_off_to_a_detached_child` takes the settler and runs it on
        // every failing path of its own, so the residual is closed where every
        // launching command's handoff goes through rather than by this call
        // site remembering to. The `?` below is therefore an early return that
        // HAS settled.
        let outcome = crate::review_detach::hand_off_to_a_detached_child(
            crate::review_detach::DetachHandoff {
                run_dir,
                child_env: vec![(
                    OsString::from(crate::review_detach::DETACHED_RUN_DIR_ENV),
                    run_dir.as_os_str().to_os_string(),
                )],
                grace: crate::review_detach::DETACHED_CHILD_GRACE,
            },
            &settle_failed_launch,
        )
        .await?;

        match outcome {
            crate::review_detach::DetachedRunOutcome::Running(launch) => {
                if let Some(sessions) = run_sessions {
                    sessions.record_owner_pid(launch.child_pid).await;
                }
                println!(
                    "{}",
                    spawn_announcement(
                        "review",
                        run_id,
                        &format!("{} reviewer(s)", reviewers.len()),
                        &review_artifact_coordinates(run_dir, execution),
                        self.common.verbose,
                    )
                );
                // Not part of the advertised interface — `ah session report` is
                // — but a detached run's own output has to be findable, because
                // it is where an infrastructure failure says why. Printed by
                // the shared mechanism, so every command's detached launch is
                // recognisable by the same line.
                println!("{}", launch.diagnostic_line());
                Ok(())
            }
            crate::review_detach::DetachedRunOutcome::DiedImmediately {
                launch,
                status,
                log_tail,
            } => {
                // The one orphan this launch could otherwise create: a child
                // that never ran, an id that was printed, and a supervising
                // agent waiting for a `session.finished` that nothing will
                // publish. Publish it here instead, and fail.
                settle_failed_launch(TerminalOutcome::Failed).await;
                anyhow::bail!(
                    "the detached review run exited immediately with status {} before it could \
                     start; its output is in {}{}",
                    status
                        .code()
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "signal".to_string()),
                    launch.log_path.display(),
                    if log_tail.is_empty() {
                        String::new()
                    } else {
                        format!(":\n{log_tail}")
                    }
                )
            }
        }
    }

    fn review_subject(&self) -> anyhow::Result<ReviewSubject> {
        match self.mode {
            ReviewSubjectKind::Changes => self.changes_subject(),
            ReviewSubjectKind::Codebase => self.codebase_subject(),
        }
    }

    fn changes_subject(&self) -> anyhow::Result<ReviewSubject> {
        let diff = get_diff(self.target.as_deref(), &self.paths)?;
        let diff_stat = get_diff_stat(self.target.as_deref(), &self.paths)?;
        let changed_files = changed_files(self.target.as_deref(), &self.paths)?;
        let summary = build_changes_summary(
            self.target.as_deref(),
            &diff_stat,
            &changed_files,
            &self.paths,
        );
        Ok(ReviewSubject {
            kind: ReviewSubjectKind::Changes,
            summary,
            file_list: changed_files,
            diff: Some(diff),
        })
    }

    fn codebase_subject(&self) -> anyhow::Result<ReviewSubject> {
        let tracked_files = tracked_files(&self.paths)?;
        if tracked_files.is_empty() {
            anyhow::bail!("no tracked files matched the requested codebase review target");
        }

        let path_filter = if self.paths.is_empty() {
            "all tracked files".to_string()
        } else {
            format_path_filter(&self.paths)
        };
        let summary = format!(
            "Codebase review over {path_filter}\nTracked files: {}",
            tracked_files.len()
        );

        Ok(ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary,
            file_list: tracked_files,
            diff: None,
        })
    }

    async fn run_single_reviewer(
        &self,
        run: &ReviewerRun,
        repo_root: &Path,
        working_copy: WorkingCopyMode,
        attempts: &ReviewAttemptLedger,
    ) -> anyhow::Result<()> {
        let args = build_launcher_args(&self.common, &run.prompt_file, repo_root, working_copy)?;
        println!("\n--- {} reviewer ---", run.reviewer);
        println!("{}", format_command_for_display(&args));

        let workspace_provider = review_recording_workspace_provider(&self.common, working_copy);
        let credential_projection = prepare_review_credential_projection(
            self.mode,
            &self.common,
            self.common.account.as_deref(),
        )
        .await
        .with_context(|| format!("preparing credentials for {} reviewer", run.reviewer))?;
        let mut recording_env =
            review_recording_daemon_reviewer_env_for_output_with_workspace_provider(
                &run.output_file,
                &run.reviewer,
                workspace_provider.as_deref(),
            )
            .with_context(|| {
                format!(
                    "building review recording daemon environment for {}",
                    run.output_file.display()
                )
            })?;
        if let Some(projection) = credential_projection.as_ref() {
            projection.append_to_env(&mut recording_env);
        }
        let executable = review_launcher_executable(&recording_env)
            .context("failed to resolve review launcher ah binary")?;
        let mut command = Command::from(crate::agent_launchers::owned_ah_command(&executable));
        command
            .args(&args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        apply_review_recording_daemon_reviewer_env(&mut command, self.common.agent, &recording_env);
        let status = run_reviewer_process(&mut command, &run.reviewer, &recording_env).await?;

        if !status.success() {
            anyhow::bail!(
                "{} reviewer exited with status {}",
                run.reviewer,
                status.display_code()
            );
        }

        // Gate-then-nudge for schema validation: relaunch the reviewer with
        // a follow-up prompt up to REVIEWER_NUDGE_BUDGET times when the
        // report fails to read or fails the schema validator. After the
        // budget is exhausted, surface an infrastructure-failure error.
        //
        // `run_single_reviewer` runs in the caller's checkout (no isolated
        // workspace), so we do not enforce the fix-without-commit guard
        // here — see `run_prepared_reviewers_directly` /
        // `wait_for_parallel_reviewers` for the workspace-isolated paths
        // that do.
        let mut driver = LocalReviewerGateDriver::new(LocalReviewerGateDriverParams {
            reviewer: run.reviewer.clone(),
            output_file: run.output_file.clone(),
            original_prompt_file: run.prompt_file.clone(),
            launcher_args: args.clone(),
            cwd: repo_root.to_path_buf(),
            base_commit: None,
            remote_patch_file: None,
            agent: self.common.agent,
            recording_env,
        });
        let gate = run_reviewer_schema_gate_recording(
            &run.output_file,
            &mut driver,
            Some((run.reviewer.as_str(), attempts)),
        )
        .await?;
        if let ReviewerGateOutcome::InfrastructureFailure { last_error } = gate.outcome {
            anyhow::bail!(
                "{} reviewer exhausted nudge budget ({} retries) without producing a valid report: {last_error}",
                run.reviewer,
                REVIEWER_NUDGE_BUDGET
            );
        }
        let report = read_review_report(&run.output_file)
            .with_context(|| format!("{} reviewer did not produce a valid report", run.reviewer))?;
        validate_review_report(&run.reviewer, &report)?;
        println!(
            "{} reviewer verdict: {} ({})",
            run.reviewer,
            report.verdict.as_deref().unwrap_or("missing"),
            run.output_file.display()
        );

        if !report.is_passing() {
            anyhow::bail!(
                "{} reviewer failed: {} blocking issue(s), report {}",
                run.reviewer,
                report.blocking_issues.len(),
                run.output_file.display()
            );
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_prepared_reviewers(
        &self,
        ah_lib: &AhLib,
        subject: &ReviewSubject,
        reviewers: &[String],
        run_dir: &Path,
        repo_root: &Path,
        execution: ReviewExecution,
        loop_mode: LoopMode,
        run_sessions: Option<&crate::review_session::ReviewRunSessions>,
        attempt_ledger: &ReviewAttemptLedger,
    ) -> anyhow::Result<()> {
        let mut plans = Vec::new();
        let build_result = self
            .build_prepared_review_plans(
                PreparedReviewPlanRequest {
                    ah_lib,
                    subject,
                    reviewers,
                    run_dir,
                    repo_root,
                    working_copy: execution.working_copy,
                },
                &mut plans,
            )
            .await;
        if let Err(error) = build_result {
            // No reviewer has been launched yet, so no sub-session can be using
            // these workspaces: the lifetime rule is satisfied and releasing the
            // ones already prepared is what keeps a failed preparation from
            // leaking clones.
            if let Err(cleanup_error) = cleanup_review_workspaces(
                &review_cleanup_targets_from_plans(&plans),
                repo_root,
                run_dir,
                self.common.keep_workspaces,
                false,
            )
            .await
            {
                tracing::warn!(
                    "failed to clean partially prepared review workspaces after build error: {cleanup_error:#}"
                );
            }
            return Err(error);
        }

        // Attached once, before anything is launched, so the whole run — its
        // slow detector included — publishes into one queue. Which one is
        // `session_progress::resolve_recipient_session`'s decision: the
        // *enclosing* session when something launched this run inside one,
        // because that is the agent a monitor is reading for; otherwise the run
        // registered its own session and publishes to that. `None` only when
        // neither holds, in which case there is nobody to notify.
        let progress_channel =
            ProgressChannel::attach(run_sessions.map(ReviewRunSessions::run_id)).await;
        let run_id = review_run_id(run_dir).to_string();
        let review_started = Instant::now();

        // The run's children (M8). Registered before the first reviewer is
        // launched, so a reader that asks the moment the run starts sees the
        // whole fan-out rather than a parent with no children — and so the
        // parent's terminal state is derived from a set that was complete
        // before any verdict arrived, rather than from whatever happened to
        // have reported by the end.
        //
        // The ledger's child ids are the reviewers' role names, which is what
        // the report, the workspace map and the worker verdicts are all keyed
        // by. The child *session* ids are derived from the run id as well; see
        // `review_session::reviewer_child_session_id`.
        let mut fan_out = FanOutParent::new(&run_id, "review", "reviewers");
        for plan in &plans {
            fan_out.child_started(&plan.reviewer);
            if let Some(sessions) = run_sessions {
                sessions
                    .register_reviewer(
                        &plan.reviewer,
                        &plan.workspace.exec_path,
                        Some(&reviewer_console_log_path(plan)),
                        self.common.agent,
                    )
                    .await;
            }
        }

        let setup_result = (|| -> anyhow::Result<()> {
            write_parallel_manifest(run_dir, &plans, loop_mode)?;
            // Claim the run directory before the first reviewer is launched, so
            // that anything else pointed at it — `ah review cleanup`, the
            // `cleanup-orphans` sweep — can tell a running review from its
            // leftovers and leave its reviewers' workspaces alone.
            write_review_run_owner_marker(run_dir)?;
            // The report exists from the run's first moment, so the command the
            // banner just advertised answers immediately rather than for the
            // first time an hour later. Stored beside the daemon database, not
            // in a reviewer workspace: workspaces are torn down by design, and a
            // report that lives only inside one is a report that is sometimes
            // gone.
            if let Err(error) = reports_dir().and_then(|dir| {
                start_report(
                    &dir,
                    &run_id,
                    "review",
                    "reviewers",
                    &plans.iter().map(|plan| plan.reviewer.clone()).collect::<Vec<_>>(),
                    &review_workspaces(&plans),
                    &review_artifact_coordinate_paths(run_dir),
                )
                .map(|_| ())
            }) {
                // Never fatal: a run that cannot write its report must still
                // run, and the failure is diagnosable from the log.
                tracing::warn!("could not start the run's session report: {error:#}");
            }
            if self.common.print_prompts {
                for plan in &plans {
                    let prompt = fs::read_to_string(&plan.prompt_file).with_context(|| {
                        format!("failed to read prompt {}", plan.prompt_file.display())
                    })?;
                    println!("\n--- BEGIN {} PROMPT ---\n", plan.reviewer);
                    println!("{prompt}");
                    println!("\n--- END {} PROMPT ---\n", plan.reviewer);
                }
            }
            Ok(())
        })();

        // Compute run_result via an async block so any early-exit (`?` from
        // `build_review_multiplexer`, propagated reviewer errors, or the final
        // `Err(...)` arm below) stops the *block*, not the enclosing function.
        // Letting those errors escape the function would skip the archive and
        // cleanup steps that follow and leave every reviewer's report stranded
        // in its disposable workspace while polluting `~/.cache/ah/git-worktrees`
        // with branches and worktrees nobody can find again.
        let review_start_head = read_workspace_head(repo_root);
        // The run's phase ledger, declared and announced BEFORE the reviewers
        // start. Announcing it only once the reviewer phase ended would leave
        // the LONGEST phase of the run with no phase recorded — measured: a
        // 27-second scripted run spent 13.5 seconds with its report saying
        // `running` and naming nothing, which is the "is it stuck or is it
        // working" question M7's fourth deliverable exists to answer.
        let mut progress = ReviewRunProgress::new();
        self.announce_phase(&run_id, &progress, attempt_ledger);
        // Carried into every reviewer runner so each child's row moves the
        // moment its own agent exits. See `ReviewerExitObserver`.
        let exits = ReviewerExitObserver::new(run_sessions, Some(attempt_ledger));
        let run_result = async {
            if let Err(error) = setup_result {
                return Err(error);
            }
            if execution.concurrent_sessions <= 1 {
                return run_prepared_reviewers_directly(&plans, exits).await;
            }
            if !review_uses_multiplexer(std::io::stdout().is_terminal()) {
                return run_parallel_review_phase_until_done_or_interrupted(
                    run_prepared_reviewers_concurrently(
                        &plans,
                        execution.concurrent_sessions,
                        exits,
                    ),
                )
                .await;
            }
            run_parallel_review_phase_until_done_or_interrupted(async {
                let mux = build_review_multiplexer(self.common.multiplexer.as_ref())?;
                let mut failures = Vec::new();
                for chunk in plans.chunks(execution.concurrent_sessions) {
                    if let Err(error) =
                        launch_parallel_review_panes(mux.as_ref(), run_dir, repo_root, chunk)
                    {
                        failures.push(format!("{error:#}"));
                        continue;
                    }
                    if let Err(error) = wait_for_parallel_reviewers(chunk, exits).await {
                        failures.push(format!("{error:#}"));
                    }
                }
                if failures.is_empty() {
                    Ok(())
                } else {
                    Err(anyhow::anyhow!("{}", failures.join("\n")))
                }
            })
            .await
        };
        // `session.slow` is published while the phase above is still running: a
        // soft timeout, not a diagnosis. It is what makes the silence of a
        // healthy run trustworthy, because a run that stopped making progress
        // keeps its panes, its process tree and its workspaces, so every cheap
        // external signal stays green.
        let run_result = with_slow_detector(
            progress_channel.as_ref(),
            "review",
            &run_id,
            slow_threshold_for(
                "review",
                Some(repo_root),
                self.common.slow_threshold.as_deref(),
            ),
            run_result,
        )
        .await;
        let review_interrupted = run_result
            .as_ref()
            .err()
            .is_some_and(|error| error.is::<ParallelReviewInterrupted>());

        // Collect every reviewer's commits into the caller's repository. This
        // is the FIRST thing that happens once the reviewers have stopped:
        // before the coordinator merge (which needs the branches to exist) and
        // before any teardown path (which would otherwise destroy the only copy
        // of them). `archive_review_reports` already has to precede teardown for
        // the same reason; the commits need the stronger guarantee, because a
        // report can be regenerated from a re-run and a fix cannot.
        //
        // It runs even when the run failed or was interrupted: reviewer commits
        // made before the failure are exactly the work a user wants after
        // diagnosing it, and an interrupted run tears its workspaces down
        // without forcing `--keep-workspaces`.
        //
        // The run's phase ledger starts here, with the one phase that has
        // ended. Everything below is a *post-reviewer* phase, and the whole of
        // M7's first deliverable is that none of them may be terminal by
        // omission: a reader told "finished" while the coordinator merge is
        // still resolving a conflict has been told something false for the
        // length of the resolution.
        progress.resolve_failed(ReviewPhase::Reviewers, run_result.is_err());
        self.announce_phase(&run_id, &progress, attempt_ledger);
        let collection =
            collect_reviewer_branches(repo_root, &collection_targets_from_plans(&plans));
        progress.resolve_failed(ReviewPhase::Collection, collection.failed());
        self.announce_phase(&run_id, &progress, attempt_ledger);
        for failure in &collection.failures {
            // Printed as well as folded into the run's outcome: the path is the
            // only thing that makes the commits recoverable by hand, and it
            // stops being valid the moment the workspace is released.
            eprintln!(
                "could not collect {}'s branch from {}: {}",
                failure.reviewer,
                failure.exec_path.display(),
                failure.detail
            );
        }

        // Coordinator merge step (spec
        // `specs/Long-Horizon-Task-Execution.md:1072`): for every
        // reviewer plan with a `task_branch`, merge that branch into a
        // single coordinator branch `ah-review/<run-id>` on the parent
        // repo. A conflict stops the merge and leaves the branch in the
        // MERGING state so the user can resolve it. Print the next steps
        // either way.
        //
        // The merge runs even when `run_result` is `Err` because reviewer
        // branches may still contain useful committed fixes the user wants
        // to merge after diagnosing the failure. The merge result is
        // surfaced as a *warning* on a failed run and as a *hard error*
        // only when nothing else has failed.
        let review_original_head = capture_original_head(repo_root);
        // Assembled, not launched. `--loop smart` pays for an agent only if the
        // merge below actually stops on a conflict; everything here is reading a
        // template out of `ah-lib` and a handful of small report files, and a
        // clean merge never touches `resolver_agent` at all. Constructing it
        // eagerly is what keeps the *decision* about whether to resolve in one
        // place (the conflict arm of the merge) instead of spread across a
        // pipeline that always starts something.
        let resolver_agent = ReviewLauncherConflictResolver {
            common: &self.common,
        };
        let resolver_loop = if review_loop_resolves_conflicts(loop_mode) {
            match ah_lib.load_path(REVIEW_CONFLICT_TEMPLATE_PATH) {
                Ok(template) => Some(ReviewConflictLoop {
                    mode: loop_mode,
                    agent: &resolver_agent,
                    template,
                    artifact_dir: run_dir.to_path_buf(),
                    check_override: self.common.resolution_check.clone(),
                    sides: review_conflict_sides(&plans),
                }),
                Err(error) => {
                    // Degrading to `rigid` rather than failing the run: the
                    // reviewers have finished and their commits are already
                    // collected, and a missing template is a broken `--ah-lib`
                    // base, not a reason to throw that away. Said out loud,
                    // because a mode that silently stopped being the mode the
                    // caller asked for is the defect this whole axis exists to
                    // make visible.
                    eprintln!(
                        "--loop {} could not load {REVIEW_CONFLICT_TEMPLATE_PATH} from ah-lib                          ({error}); this run behaves as --loop rigid and a reviewer conflict will                          be handed to you.",
                        loop_mode.as_str()
                    );
                    None
                }
            }
        } else {
            None
        };
        let merge_result = if review_interrupted {
            Ok(ReviewMergeOutcome::NothingToMerge)
        } else {
            // The `merge` phase is already on the run's report: the announce
            // after the collection phase resolved made `merge` the live one,
            // which is deliberate rather than incidental. `--loop smart`
            // resolves a conflict *inside* this call, and on the run that
            // motivated this milestone that resolution was the longest thing
            // the run did. A phase recorded only once the merge returned would
            // say nothing for the whole of the window where saying something
            // matters.
            merge_review_branches_from_plans(
                repo_root,
                run_dir,
                &plans,
                self.common.merge_policy,
                resolver_loop.as_ref(),
            )
            .await
        };

        let post_completion_result = if run_result.is_ok() {
            apply_review_completion_policy(
                repo_root,
                &merge_result,
                review_original_head.as_ref(),
                review_start_head.as_deref(),
                self.common.merge_policy,
                self.common.push_policy,
            )
            .await
        } else {
            Ok(())
        };

        // When the merge hit a conflict (or any merge failure), do NOT delete
        // reviewer branches: the user needs them to resolve the conflict by
        // hand. We force `keep_workspaces` for the cleanup call in that case so
        // the per-reviewer worktrees + branches survive the failure.
        //
        // This no longer carries the load it used to. The comment here used to
        // read "the unmerged reviewer commits would otherwise be unrecoverable",
        // and on a ZFS cow-overlay run that was false twice over: the commits
        // were unrecoverable because nothing had collected them, and
        // `--keep-workspaces` could not in fact keep a provider-allocated
        // workspace, because `prepare_review_workspace` creates it with
        // `AH_BRANCH_EPHEMERAL_OWNER=1` — a session-owned ZFS intent whose
        // detached owner-liveness worker destroyed it seconds after this process
        // exited, whatever this flag said. The flag now *acts*: teardown
        // promotes every workspace it keeps to a persistent resource intent
        // (`preserve_review_workspace_past_this_process`), which is what makes
        // "keep" survive this process. Collection above is still what makes the
        // commits safe; this keeps the *branches* and worktrees around for a
        // hand-resolved merge.
        //
        // A collection failure is the one case where a workspace still holds the
        // only copy, so it forces the flag too — and `cleanup_review_workspaces`
        // refuses to release such a workspace even when it is not set.
        let merge_failed = merge_result.is_err()
            || matches!(&merge_result, Ok(ReviewMergeOutcome::Conflict { .. }));
        let post_completion_failed = post_completion_result.is_err();
        progress.resolve_failed(ReviewPhase::Merge, merge_failed);
        progress.resolve_failed(ReviewPhase::PostCompletion, post_completion_failed);
        self.announce_phase(&run_id, &progress, attempt_ledger);
        let cleanup_keep_workspaces = self.common.keep_workspaces
            || collection.failed()
            || merge_failed
            || post_completion_failed;

        // Harvest each reviewer's verdict and its own words out of its
        // workspace, **before** `cleanup_review_run_resources` tears those
        // workspaces down. Ordering this after the teardown is the defect that
        // made a real session's reports appear missing: an isolated workspace is
        // ephemeral by construction, so anything still living inside one at that
        // point is gone.
        //
        // The run's outcome is the conjunction of its reviewers' verdicts and of
        // the steps the run itself owns. Rolling it up from verdicts alone is
        // what let a run that lost a reviewer's fix publish `succeeded`.
        // Read once: each verdict costs a status file and a report file off a
        // workspace that is about to stop existing, and two reads could differ.
        let verdicts = review_worker_verdicts(&plans);
        let reviewer_tally = RunTally::of(&verdicts);
        for verdict in verdicts {
            fan_out.child_finished(verdict.id, verdict.outcome, verdict.narrative);
        }

        // The reviewer phase failing for a reason **no verdict carries** is the
        // filed defect of this milestone, and it is what decides whether the
        // reviewer phase earns a `RunStep` of its own. The run that reported
        // `succeeded: 3 reviewers, 3 passed, 0 failed` while its last printed
        // line was `Error: security-injection: failed to deliver
        // schema-validation nudge …` is exactly this shape: every reviewer had
        // a passing report on disk, so the roll-up from verdicts was honest and
        // complete, and the error the process was about to exit with reached
        // neither the stored report nor the published `session.finished`.
        //
        // `RunStep`'s own documentation is the rule being applied: it exists for
        // "a fan-out [that] has parts that can fail with every worker reporting
        // success". The reviewer phase is such a part — nudge delivery, the
        // multiplexer, an interrupt — and it was the one part that had no step.
        let unexplained_reviewer_failure =
            run_result.is_err() && reviewer_tally.failed == 0 && reviewer_tally.cancelled == 0;

        // Children before parents, on the *state* axis: every child session is
        // terminal before the parent's single `session.finished` is published,
        // so a reader that follows the event to the session graph never finds a
        // finished parent over a child still claiming to run.
        //
        // ## What changed here, and what did not
        //
        // This used to be the batch: one `finish_reviewer` per child, each
        // writing that child's OUTCOME, all in this loop, because there was no
        // status that could say "exited, clone still held" and this was the
        // last moment before the parent published. The invariant it held is
        // unchanged and is still held here; what changed is that it is no
        // longer the first time any child goes terminal. Each one already said
        // `finished` as its own agent exited
        // (`ReviewerExitObserver::work_ended`), so by now this loop is a
        // BACKSTOP: it catches a child the run never launched — a reviewer
        // whose workspace preparation failed, a chunk abandoned by an
        // interrupt — and says the one true thing about it, that its work has
        // ended.
        //
        // Deliberately NOT the outcome. The reviewer workspaces are released
        // below, by `cleanup_review_run_resources`, and writing `completed`
        // here would claim a clone had been let go while it is still on disk
        // — which is precisely the lie the batch existed to avoid telling.
        // The outcome is written after the teardown, per child, keyed on that
        // child's own release.
        //
        // `reviewer_work_ended` only moves a non-terminal row, so calling it
        // for every child cannot demote one that already has a verdict.
        if let Some(sessions) = run_sessions {
            for child in fan_out.children().keys().cloned().collect::<Vec<_>>() {
                sessions.reviewer_work_ended(&child).await;
            }
        }
        // What the loop settled, for the report. One clause per decision point,
        // substrate-authored: a reader must be able to tell that a conflict
        // happened and which mode resolved it, and the reviewers' own prose can
        // never carry that fact because no reviewer could have known about it.
        let loop_resolution = match &merge_result {
            Ok(ReviewMergeOutcome::Success { resolutions, .. }) if !resolutions.is_empty() => {
                Some(resolutions.join("; "))
            }
            _ => None,
        };
        // The run's roll-up from its workers. Every child has a verdict by now,
        // so the parent has a terminal state and may publish: `finished_run`
        // answering `None` until then is the structural form of "the parent
        // publishes nothing until every child is terminal", and a fan-out with
        // no children at all is not terminal either, which is why this has a
        // fallback rather than an `expect`.
        let run_so_far = fan_out.finished_run(review_started.elapsed()).unwrap_or_else(|| {
            FinishedRun::session(
                &run_id,
                "review",
                TerminalOutcome::Failed,
                review_started.elapsed(),
            )
        });
        let workspaces = review_workspaces(&plans);
        let artifact_paths = review_artifact_coordinate_paths(run_dir);

        // ONE `finished` write per run, and it happens below, after the
        // teardown has answered. This is the half of M7's first deliverable
        // that changes behaviour rather than guarding it: a `finish_report_*`
        // call used to sit HERE, with the archive and the teardown still to
        // come and the run still able to fail on either — so
        // `ah session report`, which `specs/Agent-Notification-Channel.md`
        // § "The final report" makes the single advertised interface, answered
        // "succeeded … next: nothing" for a run that was about to exit
        // non-zero.
        //
        // Nothing is lost by moving it. The reason the write had to precede the
        // teardown was each worker's narrative, and `review_worker_verdicts`
        // above has already copied those out of the workspaces and into
        // `run_so_far`; the write below reads memory, not disk. What the move
        // buys is that a `finished` report cannot exist before the run's
        // resource disposition does — which is why the finished report always
        // carries one, and why a disposition-less finished report is the
        // signature of this ordering having been undone.
        let archive_result = archive_review_reports(&plans);
        progress.resolve_failed(ReviewPhase::Archive, archive_result.is_err());
        self.announce_phase(&run_id, &progress, attempt_ledger);
        // The run's own teardown, and the only place entitled to assert
        // `Finished` rather than ask: the reviewer phase above has returned, so
        // this run is over — and `cleanup_review_run_resources` stops any
        // reviewer still sitting in a pane before it releases anything.
        let cleanup_result = cleanup_review_run_resources(
            &review_cleanup_targets_from_plans(&plans),
            repo_root,
            run_dir,
            &ReviewRunLifetime::Finished,
            cleanup_keep_workspaces,
            false,
        )
        .await;
        // Children before parents on the *resource* axis
        // (`specs/Task-Resource-Management.md` §6). The reviewers' workspaces
        // are released as one batch above, because a ZFS clone's origin
        // snapshot is shared between them and releasing one at a time is not a
        // thing the provider can honestly do; what is recorded here is the
        // per-child outcome of that batch, in child order, before the parent is
        // marked terminal at all.
        //
        // `--keep-workspaces` counts as released: the workspaces were promoted
        // to persistent resource intents on purpose
        // (`preserve_review_workspaces_past_this_process`), so they are no
        // longer this run's to reclaim and the parent is not orphaning them.
        let children_released = cleanup_result.is_ok() || cleanup_keep_workspaces;
        let reaping = fan_out.release_children(|child| {
            if children_released {
                Ok(())
            } else {
                Err(format!("{child}'s workspace could not be released"))
            }
        });
        // The last phase, and the one the filed issue is about. Three answers,
        // not two: a run that let everything go, a run that was *asked* to keep
        // its workspaces, and a run that could not release them. The third
        // leaves the parent non-terminal and is now said in the report as well,
        // which is the gap — `specs/Task-Resource-Management.md` § "Summary"
        // promises anything unresolved is surfaced to a human, and a `stopping`
        // row an operator would have to know to query is not that.
        progress.dispose(if !reaping.all_released() {
            ReviewDisposition::Held
        } else if cleanup_keep_workspaces {
            ReviewDisposition::Kept
        } else {
            ReviewDisposition::Released
        });
        if let Some(sessions) = run_sessions {
            // NOW each child may carry its outcome, because now it is true of
            // its resources as well as of its agent. One write per child, from
            // that child's own pair of axes — `Child::session_status` in
            // `fan_out_parent.rs` is the single derivation, so the row's
            // meaning is not decided again here:
            //
            //   * released + a verdict  → the verdict (`completed`/`failed`/
            //                             `cancelled`), which now also asserts
            //                             that nothing of this child's is held;
            //   * still held            → `finished` stands. Its workspace was
            //                             kept (`--keep-workspaces`) or refused
            //                             to release, and saying `completed`
            //                             over it would orphan a clone the row
            //                             no longer names as live.
            for (child, state) in fan_out
                .children()
                .iter()
                .map(|(id, child)| (id.clone(), child.session_status()))
                .collect::<Vec<_>>()
            {
                sessions.set_reviewer_state(&child, state).await;
            }
        }

        // NOW the run is finished: every phase has resolved, so it has an
        // outcome to state. The three things a caller reads — this process's
        // exit status, the published `session.finished` and the stored report —
        // are all derived from `progress` from here on, which is what makes
        // them agree. `with_run_steps` folds every failed phase onto the
        // workers' roll-up, so a reviewer phase that errored with every verdict
        // passing fails the run instead of publishing `succeeded`.
        let finished_run = run_so_far
            .clone()
            .with_run_steps(progress.run_steps(unexplained_reviewer_failure));
        let disposition = progress.disposition().map(ReviewDisposition::as_str);
        let attempts = attempt_ledger.report_attempts();
        match reports_dir().and_then(|dir| {
            crate::session_report::finish_report_with_progress(
                &dir,
                &finished_run,
                &workspaces,
                &artifact_paths,
                Some(loop_mode.as_str()),
                loop_resolution.as_deref(),
                &crate::session_report::ReportProgress {
                    phase: None,
                    disposition,
                    attempts: &attempts,
                    failure: None,
                },
            )
        }) {
            Ok(report) => {
                println!("\n{}", report.verdict());
                if let Some(retries) = report.attempt_summary() {
                    println!("{retries}");
                }
                println!("{}", report.next_action());
            }
            Err(error) => tracing::warn!("could not assemble the run's session report: {error:#}"),
        }
        // One event for the run, never one per reviewer: a fan-out of six is one
        // unit of work the caller asked for, and six lines would be precisely
        // the spam the channel's high-bar rule forbids. Published after the
        // teardown, because `session.finished` is the announcement that the run
        // is over and it was being sent while the run still had two phases to
        // go.
        if let Some(channel) = progress_channel.as_ref() {
            channel.publish_finished(&finished_run).await;
        }
        if let Some(sessions) = run_sessions {
            // A child that failed to release leaves the parent NON-terminal
            // rather than orphaning it: the parent row is the only thing that
            // names the closure a reconciler would have to reach. And a run
            // with a phase still pending leaves it non-terminal for the same
            // class of reason — see `finish_run_with_phases`.
            sessions
                .finish_run_with_phases(
                    finished_run.outcome,
                    reaping.all_released(),
                    &progress.pending_phases(),
                )
                .await;
        }
        if !reaping.all_released() {
            tracing::warn!(
                "the review run stays non-terminal because {} child workspace(s) were not \
                 released: {}",
                reaping.failures.len(),
                fan_out.children_not_released().join(", ")
            );
        }

        // Written before the first reviewer launched; dropped here, once the run
        // has finished with its resources, so a later `ah review cleanup` sees a
        // finished run rather than waiting on a process that has gone.
        remove_review_run_owner_marker(run_dir);

        let mut final_error = run_result.err();
        // Ahead of the merge in the chain because a failed collection is the
        // *cause* of the `fatal: bad revision` the merge then reports, and the
        // one the operator has to act on while the workspace still exists.
        if let Some(detail) = collection.failure_detail() {
            let msg = format!(
                "reviewer work was not collected into {}: {detail}",
                repo_root.display()
            );
            if final_error.is_none() {
                final_error = Some(anyhow::anyhow!("{msg}"));
            } else {
                tracing::warn!("{msg}");
            }
        }
        match &merge_result {
            Ok(outcome) => {
                if let Some(conflict_msg) = review_merge_failure_message(outcome, repo_root) {
                    if final_error.is_none() {
                        final_error = Some(anyhow::anyhow!("{conflict_msg}"));
                    } else {
                        tracing::warn!("{conflict_msg}");
                    }
                }
            }
            Err(error) => {
                let msg = format!("coordinator merge into ah-review/<run-id> failed: {error:#}");
                if final_error.is_none() {
                    final_error = Some(anyhow::anyhow!("{msg}"));
                } else {
                    tracing::warn!("{msg}");
                }
            }
        }
        if let Err(error) = archive_result {
            if final_error.is_none() {
                final_error = Some(error);
            } else {
                tracing::warn!("failed to archive review reports after review failure: {error:#}");
            }
        }
        if let Err(error) = post_completion_result {
            if final_error.is_none() {
                final_error = Some(error);
            } else {
                tracing::warn!("failed to apply review completion policy: {error:#}");
            }
        }
        if let Err(error) = cleanup_result {
            if final_error.is_none() {
                final_error = Some(error);
            } else {
                tracing::warn!(
                    "failed to clean reviewer workspaces after review failure: {error:#}"
                );
            }
        }
        if let Some(error) = final_error {
            return Err(error);
        }

        println!("All prepared review agents completed with pass verdicts.");
        Ok(())
    }

    async fn build_prepared_review_plans(
        &self,
        request: PreparedReviewPlanRequest<'_>,
        plans: &mut Vec<ParallelReviewerRun>,
    ) -> anyhow::Result<()> {
        let PreparedReviewPlanRequest {
            ah_lib,
            subject,
            reviewers,
            run_dir,
            repo_root,
            working_copy,
        } = request;
        let run_id = run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("review");
        let archive_prompt_dir = run_dir.join("prompts");
        let archive_report_dir = run_dir.join("reports");
        fs::create_dir_all(&archive_prompt_dir).with_context(|| {
            format!(
                "failed to create review prompt archive {}",
                archive_prompt_dir.display()
            )
        })?;
        fs::create_dir_all(&archive_report_dir).with_context(|| {
            format!(
                "failed to create review report archive {}",
                archive_report_dir.display()
            )
        })?;

        // Compute per-reviewer account assignments up-front. With
        // `--account NAME` every reviewer pins to NAME. Without it AND
        // with the effective strategy = Auto AND 2+ active accounts for
        // the agent, `select_assignments` fans the reviewers out across
        // accounts (this is the multi-slot win that motivates the whole
        // selection module). For every other strategy this returns a
        // vector of `None` so each per-reviewer launcher resolves its
        // own account via the existing M9 single-account path.
        let per_reviewer_accounts = resolve_per_reviewer_accounts(
            subject.kind,
            &self.common,
            reviewers,
            chrono::Utc::now(),
        )
        .await?;
        for (reviewer_index, reviewer) in reviewers.iter().enumerate() {
            let account_override =
                per_reviewer_accounts.get(reviewer_index).and_then(|opt| opt.as_deref());
            let credential_projection = prepare_review_credential_projection(
                subject.kind,
                &self.common,
                account_override.or(self.common.account.as_deref()),
            )
            .await
            .with_context(|| format!("preparing credentials for {reviewer} reviewer"))?;
            let workspace =
                prepare_review_workspace(&self.common, repo_root, run_dir, reviewer, working_copy)
                    .await?;
            let workspace_run_dir = if matches!(working_copy, WorkingCopyMode::InPlace) {
                run_dir.to_path_buf()
            } else {
                workspace.exec_path.join("target").join("ah-review").join(run_id)
            };
            fs::create_dir_all(workspace_run_dir.join("prompts")).with_context(|| {
                format!(
                    "failed to create review dir {}",
                    workspace_run_dir.display()
                )
            })?;

            let output_file = workspace_run_dir.join(format!("ah-review-{reviewer}.json"));
            let prompt_output_file = output_file
                .strip_prefix(&workspace.exec_path)
                .unwrap_or(&output_file)
                .to_path_buf();
            let mut prompt = build_reviewer_prompt_with_report_path(
                ah_lib,
                subject,
                &self.common,
                &self.paths,
                reviewer,
                &output_file,
                &prompt_output_file,
            )?;
            let remote_patch_file = if uses_remote_review_sandbox(&self.common) {
                let patch_file = workspace_run_dir.join(format!("ah-review-{reviewer}.patch"));
                if let Some(base_commit) = workspace.base_commit.as_deref() {
                    let prompt_patch_file = patch_file
                        .strip_prefix(&workspace.exec_path)
                        .unwrap_or(&patch_file)
                        .to_path_buf();
                    append_remote_patch_handoff_instructions(
                        &mut prompt.body,
                        base_commit,
                        &prompt_patch_file,
                    );
                }
                Some(patch_file)
            } else {
                None
            };
            let prompt_file =
                workspace_run_dir.join("prompts").join(format!("{reviewer}.prompt.md"));
            write_owner_only_file(&prompt_file, &prompt.body)
                .with_context(|| format!("failed to write prompt {}", prompt_file.display()))?;

            let archived_prompt_file = archive_prompt_dir.join(format!("{reviewer}.prompt.md"));
            if archived_prompt_file != prompt_file {
                write_owner_only_file(&archived_prompt_file, &prompt.body).with_context(|| {
                    format!(
                        "failed to archive prompt {}",
                        archived_prompt_file.display()
                    )
                })?;
            }

            let archived_output_file =
                archive_report_dir.join(format!("ah-review-{reviewer}.json"));
            let status_file = run_dir.join(format!("ah-review-{reviewer}.status"));
            if let Some(name) = account_override {
                tracing::info!(
                    reviewer = %reviewer,
                    account = %name,
                    "Multi-slot fan-out: assigned account to reviewer"
                );
            }
            let mut collect_output_files = Vec::new();
            if uses_remote_review_sandbox(&self.common) {
                collect_output_files.push(prompt_output_file.clone());
                if let Some(patch_file) = &remote_patch_file {
                    collect_output_files.push(
                        patch_file
                            .strip_prefix(&workspace.exec_path)
                            .unwrap_or(patch_file)
                            .to_path_buf(),
                    );
                }
            }
            let args = build_launcher_args_with_account(
                &self.common,
                &prompt_file,
                &workspace.exec_path,
                reviewer_launcher_working_copy(&self.common, working_copy),
                &collect_output_files,
                account_override,
            )?;
            let mut recording_env =
                review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
                    run_dir,
                    reviewer,
                    Some(workspace.provider.as_str()),
                )?;
            if let Some(projection) = credential_projection.as_ref() {
                projection.append_to_env(&mut recording_env);
            }
            let command = build_review_shell_command(
                &args,
                self.common.agent,
                &workspace.exec_path,
                &output_file,
                &status_file,
                repo_root,
                &recording_env,
            )?;
            plans.push(ParallelReviewerRun {
                reviewer: reviewer.clone(),
                workspace,
                prompt_file,
                archived_prompt_file,
                output_file,
                archived_output_file,
                remote_patch_file,
                status_file,
                agent: self.common.agent,
                args,
                command,
                recording_env: recording_env.clone(),
                _credential_projection: credential_projection,
            });
        }

        Ok(())
    }
}

fn review_ah_lib_for_repo(ah_lib: &AhLib, repo_root: &Path) -> AhLib {
    ah_lib.with_default_overlay_if_exists(repo_root.join(".ah/ah-lib-overlay"))
}

impl From<ReviewCommand> for ReviewInvocation {
    fn from(command: ReviewCommand) -> Self {
        match command {
            ReviewCommand::Changes(args) => Self {
                mode: ReviewSubjectKind::Changes,
                target: args.target,
                paths: args.paths,
                common: args.common,
            },
            ReviewCommand::Codebase(args) => Self {
                mode: ReviewSubjectKind::Codebase,
                target: None,
                paths: args.paths,
                common: args.common,
            },
            ReviewCommand::Cleanup(_) => unreachable!("cleanup is handled before ReviewInvocation"),
            ReviewCommand::CleanupOrphans(_) => {
                unreachable!("cleanup-orphans is handled before ReviewInvocation")
            }
            ReviewCommand::Merge(_) => {
                unreachable!("merge is handled before ReviewInvocation")
            }
            ReviewCommand::Milestone(_) => {
                unreachable!("milestone is handled before ReviewInvocation")
            }
        }
    }
}

fn build_prompt_package(
    ah_lib: &AhLib,
    subject: &ReviewSubject,
    common: &ReviewCommonArgs,
    paths: &[PathBuf],
    run_dir: &Path,
    reviewers: &[String],
) -> anyhow::Result<Vec<ReviewerPrompt>> {
    reviewers
        .iter()
        .map(|reviewer| {
            let output_file = run_dir.join(format!("ah-review-{reviewer}.json"));
            build_reviewer_prompt(ah_lib, subject, common, paths, reviewer, &output_file)
        })
        .collect()
}

fn build_reviewer_prompt(
    ah_lib: &AhLib,
    subject: &ReviewSubject,
    common: &ReviewCommonArgs,
    paths: &[PathBuf],
    reviewer: &str,
    output_file: &Path,
) -> anyhow::Result<ReviewerPrompt> {
    build_reviewer_prompt_with_report_path(
        ah_lib,
        subject,
        common,
        paths,
        reviewer,
        output_file,
        output_file,
    )
}

fn build_reviewer_prompt_with_report_path(
    ah_lib: &AhLib,
    subject: &ReviewSubject,
    common: &ReviewCommonArgs,
    paths: &[PathBuf],
    reviewer: &str,
    output_file: &Path,
    output_file_for_prompt: &Path,
) -> anyhow::Result<ReviewerPrompt> {
    let harness = ah_lib
        .review_harness()
        .context("failed to load shared review harness from ah-lib")?;
    let dynamic_context = dynamic_prompt_context(subject, common, paths);
    let project_context = review_project_instructions(ah_lib)?;
    build_reviewer_prompt_with_context(
        ah_lib,
        &harness,
        &dynamic_context,
        project_context.as_deref(),
        reviewer,
        output_file,
        output_file_for_prompt,
    )
}

fn build_reviewer_prompt_with_context(
    ah_lib: &AhLib,
    harness: &str,
    dynamic_context: &str,
    project_context: Option<&str>,
    reviewer: &str,
    output_file: &Path,
    output_file_for_prompt: &Path,
) -> anyhow::Result<ReviewerPrompt> {
    let prompt_names = reviewer_prompt_names(reviewer).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown built-in reviewer '{reviewer}'. Use --reviewers with one of: {}",
            all_reviewer_names().join(", ")
        )
    })?;
    let role_prompts = prompt_names
        .iter()
        .map(|prompt_name| {
            ah_lib
                .review_agent(prompt_name)
                .with_context(|| format!("failed to load reviewer prompt '{prompt_name}'"))
        })
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut parts = vec![
        harness.replace(
            "${output_file}",
            &output_file_for_prompt.display().to_string(),
        ),
        dynamic_context.to_string(),
    ];
    if let Some(project_context) = project_context {
        parts.push(project_context.to_string());
    }
    parts.extend(role_prompts);
    Ok(ReviewerPrompt {
        reviewer: reviewer.to_string(),
        body: parts.join("\n\n"),
        output_file: output_file.to_path_buf(),
    })
}

fn append_remote_patch_handoff_instructions(
    prompt: &mut String,
    base_commit: &str,
    patch_file_for_prompt: &Path,
) {
    use std::fmt::Write as _;

    let _ = write!(
        prompt,
        "\n\n## Remote Reviewer Patch Handoff\n\
         This review is running in a VM/devcontainer workspace. The coordinator can only merge \
         your fix if it receives a git patch bundle from that remote workspace.\n\
         - Treat any dirty files that existed when the remote workspace started as baseline context. \
           Do not sweep inherited dirty changes into your fix commit with `git add -A` or broad path staging; \
           stage only hunks you intentionally changed for this review.\n\
         - After you create a fix commit and before writing the JSON report, run:\n\
         `git format-patch --stdout {base_commit}..HEAD > {patch_file}`\n\
         - Use that exact base commit and output path.\n\
         - For every security fix, `fixes_applied[].verification` must cite the exact \
           automated regression test or concrete `just ...` command you ran. \
           Do not rely on phrases like \"verified manually\" or \"tests pass\" without \
           naming the automated command.\n\
         - When a follow-up prompt asks you to correct only report metadata, preserve \
           any real committed fix and non-empty patch handoff; do not replace it with \
           an empty patch or a clean-pass/fail report unless you have disproven the fix.\n\
         - If you made no changes and `fixes_applied` is empty, no patch file is required.\n\
         - If the patch command fails, report a blocking infrastructure issue instead of \
         claiming the fix was applied.\n",
        base_commit = base_commit,
        patch_file = patch_file_for_prompt.display(),
    );
}

fn review_project_instructions(ah_lib: &AhLib) -> anyhow::Result<Option<String>> {
    match ah_lib.review_fragment("Project-Instructions") {
        Ok(content) if content.trim().is_empty() => Ok(None),
        Ok(content) => Ok(Some(format!(
            "# PROJECT-SPECIFIC REVIEW INSTRUCTIONS\n\n{}",
            content.trim()
        ))),
        Err(AhLibError::NotFound { .. }) => Ok(None),
        Err(err) => {
            Err(err).context("failed to load review project instructions fragment from ah-lib")
        }
    }
}

fn dynamic_prompt_context(
    subject: &ReviewSubject,
    common: &ReviewCommonArgs,
    paths: &[PathBuf],
) -> String {
    let mut context = String::new();
    context.push_str("# REVIEW INVOCATION CONTEXT\n\n");
    context.push_str("## Review Mode\n");
    context.push_str(subject.scope_label());
    context.push('\n');
    context.push('\n');
    context.push_str("## Target Summary\n");
    context.push_str(&subject.summary);
    context.push('\n');

    context.push('\n');
    context.push_str("## Review Authorization and Safety\n");
    context.push_str(
        "This is an authorized defensive review of the local repository/workspace described above. \
         Keep validation inside that workspace using unit tests, integration tests, mock services, \
         fixtures, or local harnesses. Do not attempt or provide operational steps for unauthorized \
         access, credential theft, persistence, evasion, or activity against third-party systems.\n",
    );

    if !paths.is_empty() {
        context.push('\n');
        context.push_str("## Path Filter\n");
        context.push_str(&format_path_filter(paths));
        context.push('\n');
        context.push_str(
            "\nTreat the path filter as the authoritative review target. Keep findings, \
             fixes, and report entries inside these paths unless a file outside the \
             filter is a direct caller, callee, test, generated contract, or \
             configuration boundary needed to prove or fix a scoped issue. Do not \
             expand into unrelated subsystems just because they match a generic \
             checklist item.\n",
        );
    }

    if !common.focus.is_empty() {
        context.push('\n');
        context.push_str("## Free-Form Review Focus\n");
        for item in &common.focus {
            context.push_str("- ");
            context.push_str(item);
            context.push('\n');
        }
    }

    context.push('\n');
    context.push_str("## Completion Policy\n");
    context.push_str("- Merge policy: ");
    context.push_str(common.merge_policy.as_str());
    context.push('\n');
    context.push_str("- Push policy: ");
    context.push_str(common.push_policy.as_str());
    context.push('\n');
    match common.merge_policy {
        ReviewMergePolicy::Manual => context.push_str(
            "The coordinator will leave any successful review coordinator branch for the caller \
             to merge after the run. Do not push changes yourself.\n",
        ),
        ReviewMergePolicy::OnPass => context.push_str(
            "After every reviewer passes, the coordinator will automatically merge the \
             successful review coordinator branch into the invoking branch when reviewers \
             produce fixes. Clean reviews with no reviewer branches are a successful no-op. \
             Keep fixes focused, committed, and ready for mechanical merge. Do not push \
             changes yourself.\n",
        ),
    }
    if common.push_policy == ReviewPushPolicy::OnPass {
        context.push_str(
            "After the automatic merge lands a coordinator branch, or after a no-branch remote \
             patch handoff advances the invoking branch, the coordinator will push the invoking \
             branch. Clean reviews with no new commits do not push. Reviewer commits therefore \
             must not contain secrets, machine-local paths, or unrelated work.\n",
        );
    }

    context.push('\n');
    context.push_str("## Files\n");
    context.push_str(&format_file_list(
        &subject.file_list,
        FILE_LIST_PROMPT_LIMIT,
    ));
    context.push('\n');

    match subject.kind {
        ReviewSubjectKind::Changes => {
            context.push('\n');
            context.push_str("## Changed-Code Review Instructions\n");
            context.push_str(
                "A diff is provided as the starting point. Do not limit validation to \
                 visible changed lines when adjacent code, tests, configuration, or data \
                 flow is needed to confirm or rule out an issue.\n\n",
            );
            context.push_str("## Diff Content\n");
            if let Some(diff) = &subject.diff {
                context.push_str("```diff\n");
                context.push_str(diff);
                if !diff.ends_with('\n') {
                    context.push('\n');
                }
                context.push_str("```\n");
            }
        }
        ReviewSubjectKind::Codebase => {
            context.push('\n');
            context.push_str("## Codebase Review Instructions\n");
            context.push_str(
                "No diff is provided. Use repository navigation, search, tests, and \
                 static/dynamic analysis tools to inspect the requested scope. Start \
                 from the focus instructions and tracked file inventory, then expand \
                 to adjacent code needed to validate the relevant model and behavior.\n",
            );
        }
    }

    context
}

fn write_prompt_files(
    common: &ReviewCommonArgs,
    run_dir: &Path,
    prompts: &[ReviewerPrompt],
) -> anyhow::Result<Vec<ReviewerRun>> {
    let prompt_dir = common.prompt_dir.clone().unwrap_or_else(|| run_dir.join("prompts"));
    fs::create_dir_all(&prompt_dir)
        .with_context(|| format!("failed to create prompt dir {}", prompt_dir.display()))?;

    prompts
        .iter()
        .map(|prompt| {
            let prompt_file = prompt_dir.join(format!("{}.prompt.md", prompt.reviewer));
            write_owner_only_file(&prompt_file, &prompt.body)
                .with_context(|| format!("failed to write prompt {}", prompt_file.display()))?;
            Ok(ReviewerRun {
                reviewer: prompt.reviewer.clone(),
                prompt_file,
                output_file: prompt.output_file.clone(),
            })
        })
        .collect()
}

fn resolve_reviewers(common: &ReviewCommonArgs) -> Vec<String> {
    let mut selected = BTreeSet::new();

    if let Some(ref list) = common.reviewers {
        for name in list {
            add_reviewer_selection(&mut selected, &normalize_reviewer_name(name));
        }
    }

    add_shortcut_reviewers(common, &mut selected);

    if selected.is_empty() {
        return DEFAULT_REVIEWERS.iter().map(|name| (*name).to_string()).collect();
    }

    selected.into_iter().collect()
}

fn add_reviewer_selection(selected: &mut BTreeSet<String>, reviewer: &str) {
    if reviewer == "security-suite" {
        selected.extend(SECURITY_SUITE_REVIEWERS.iter().map(|name| (*name).to_string()));
    } else {
        selected.insert(reviewer.to_string());
    }
}

fn add_shortcut_reviewers(common: &ReviewCommonArgs, selected: &mut BTreeSet<String>) {
    let shortcuts = [
        (common.goal_adherence, "goal-adherence"),
        (common.test_integrity, "test-integrity"),
        (common.security, "security"),
        (common.security_access_control, "security-access-control"),
        (common.security_auth, "security-auth"),
        (
            common.security_execution_boundaries,
            "security-execution-boundaries",
        ),
        (common.security_injection, "security-injection"),
        (common.security_secrets, "security-secrets"),
        (common.security_lifecycle, "security-lifecycle"),
        (common.dependency_hygiene, "dependency-hygiene"),
        (common.architecture, "architecture"),
        (common.duplication, "duplication"),
        (common.performance, "performance"),
        (common.concurrency, "concurrency"),
        (common.idioms, "idioms"),
        (common.compatibility, "compatibility"),
        (common.corner_cases, "corner-cases"),
        (common.accessibility, "accessibility"),
    ];
    for (enabled, reviewer) in shortcuts {
        if enabled {
            selected.insert(reviewer.to_string());
        }
    }
    if common.security_suite {
        selected.extend(SECURITY_SUITE_REVIEWERS.iter().map(|name| (*name).to_string()));
    }
}

fn validate_reviewers(reviewers: &[String]) -> anyhow::Result<()> {
    for reviewer in reviewers {
        if reviewer_prompt_names(reviewer).is_none() {
            anyhow::bail!(
                "unknown built-in reviewer '{reviewer}'. Use --reviewers with one of: {}",
                all_reviewer_names().join(", ")
            );
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ReviewExecution {
    working_copy: WorkingCopyMode,
    concurrent_sessions: usize,
}

impl ReviewExecution {
    fn uses_prepared_workspaces(&self) -> bool {
        self.concurrent_sessions > 1 || !matches!(self.working_copy, WorkingCopyMode::InPlace)
    }
}

fn uses_remote_review_sandbox(common: &ReviewCommonArgs) -> bool {
    !common.no_sandbox && matches!(review_launcher_sandbox_type(common), "vm" | "devcontainer")
}

fn review_launcher_sandbox_type(common: &ReviewCommonArgs) -> &str {
    match common.sandbox_type.as_str() {
        "remote-vm" => "vm",
        "remote-devcontainer" => "devcontainer",
        other => other,
    }
}

fn review_recording_workspace_provider(
    common: &ReviewCommonArgs,
    working_copy: WorkingCopyMode,
) -> Option<String> {
    if uses_remote_review_sandbox(common) {
        Some(format!("remote-{}", review_launcher_sandbox_type(common)))
    } else if !matches!(working_copy, WorkingCopyMode::InPlace) {
        Some(working_copy.as_str().to_string())
    } else {
        None
    }
}

fn reviewer_launcher_working_copy(
    common: &ReviewCommonArgs,
    requested: WorkingCopyMode,
) -> WorkingCopyMode {
    if uses_remote_review_sandbox(common) {
        requested
    } else {
        WorkingCopyMode::InPlace
    }
}

fn resolve_review_execution(
    common: &ReviewCommonArgs,
    reviewer_count: usize,
) -> anyhow::Result<ReviewExecution> {
    let working_copy = common.working_copy.unwrap_or(WorkingCopyMode::InPlace);

    let reviewer_count = reviewer_count.max(1);
    let concurrent_sessions = if let Some(jobs) = common.jobs {
        if jobs == 0 {
            anyhow::bail!("--jobs must be at least 1");
        }
        jobs.min(reviewer_count)
    } else if !matches!(working_copy, WorkingCopyMode::InPlace) {
        let agent_cap = launcher_for_agent(common.agent)
            .ok()
            .and_then(|l| l.max_default_concurrent)
            .unwrap_or(reviewer_count);
        reviewer_count.min(agent_cap).max(1)
    } else {
        1
    };

    Ok(ReviewExecution {
        working_copy,
        concurrent_sessions,
    })
}

fn validate_review_configuration(
    common: &ReviewCommonArgs,
    execution: ReviewExecution,
) -> anyhow::Result<()> {
    validate_review_execution_target(common)?;
    validate_review_completion_policy(common, execution)?;
    Ok(())
}

/// Refuse a review campaign whose execution-target selectors the reviewer
/// launchers would silently drop.
///
/// `build_reviewer_args` forwards `--vm-orchestrator`, `--vm-guest-os`,
/// `--vm-name` and `--starting-point` to every reviewer regardless of
/// `review_launcher_sandbox_type`, which defaults to `local`. Without this
/// check a campaign asking for VM-isolated reviewers gets N reviewers running
/// on the host instead, with nothing reported. This runs from
/// `validate_review_configuration`, which `ReviewInvocation::run` calls before
/// it creates the run directory, starts the recording daemon, prepares any
/// worktree, or spawns a single reviewer — so the operator gets one clear
/// error instead of N failing agents.
fn validate_review_execution_target(common: &ReviewCommonArgs) -> anyhow::Result<()> {
    crate::agent::start::ensure_execution_target_honors_selectors(
        !common.no_sandbox,
        review_launcher_sandbox_type(common),
        crate::agent::start::ExecutionTargetSelectors {
            vm_orchestrator: common.vm_orchestrator.as_str(),
            vm_guest_os: common.vm_guest_os.as_str(),
            vm_name: common.vm_name.as_deref(),
            starting_point: common.starting_point.as_ref(),
        },
    )
}

fn validate_review_completion_policy(
    common: &ReviewCommonArgs,
    execution: ReviewExecution,
) -> anyhow::Result<()> {
    if common.push_policy == ReviewPushPolicy::OnPass
        && common.merge_policy != ReviewMergePolicy::OnPass
    {
        anyhow::bail!("--push-policy on-pass requires --merge-policy on-pass");
    }

    if common.merge_policy == ReviewMergePolicy::OnPass
        && matches!(execution.working_copy, WorkingCopyMode::InPlace)
    {
        anyhow::bail!(
            "--merge-policy on-pass requires an isolated reviewer working copy; \
             pass --working-copy isolated, --working-copy worktree, or --working-copy cow-overlay"
        );
    }

    Ok(())
}

/// Seed the review-owned daemon with only the Layer-4 image provenance that
/// the nested launcher can select from the caller's store.
///
/// The daemon database remains private to the review run. Cache misses and
/// dirty starting points are intentionally not copied: the nested launcher
/// materializes them directly into this same private database through
/// `AH_STARTING_POINT_DB_URL`, after which the REST server can validate the
/// newly written canonical record normally.
async fn prepare_review_starting_point_provenance(
    common: &ReviewCommonArgs,
    repo_root: &Path,
    run_dir: &Path,
) -> anyhow::Result<()> {
    if !uses_remote_review_sandbox(common) {
        return Ok(());
    }

    let source_db = crate::vm::recipe::open_starting_point_database()
        .await
        .context("opening caller starting-point store for review provenance projection")?;
    prepare_review_starting_point_provenance_from_database(common, repo_root, run_dir, &source_db)
        .await
}

async fn prepare_review_starting_point_provenance_from_database(
    common: &ReviewCommonArgs,
    repo_root: &Path,
    run_dir: &Path,
    source_db: &Database,
) -> anyhow::Result<()> {
    let Some(record) =
        review_starting_point_record_for_projection(common, repo_root, source_db).await?
    else {
        return Ok(());
    };

    let database_path = review_recording_daemon_database_path(run_dir);
    let database_home = database_path.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "review starting-point database path {} has no parent",
            database_path.display()
        )
    })?;
    let daemon_state_dir = database_home.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "review starting-point database home {} has no parent",
            database_home.display()
        )
    })?;
    ensure_private_review_directory(daemon_state_dir, "recording-daemon state directory")?;
    ensure_private_review_directory(database_home, "starting-point store")?;

    let target_db = Database::open(
        &review_recording_daemon_database_url(run_dir),
        &Default::default(),
    )
    .await
    .context("opening private review starting-point store")?;

    let tenant = TenantContext::default();
    let target_store = StartingPointStore::for_database(&target_db, &tenant);
    let projected =
        target_store.project_layer4_image_provenance(&record).await.with_context(|| {
            format!(
                "projecting starting point '{}' into private review store",
                record.id
            )
        })?;
    tracing::info!(
        starting_point_id = %projected.id,
        artifact_identity = ?projected.artifact_identity,
        database = %database_path.display(),
        "projected selected starting-point provenance into private review daemon"
    );
    Ok(())
}

fn ensure_private_review_directory(path: &Path, label: &str) -> anyhow::Result<()> {
    match fs::create_dir(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("creating private review {label} {}", path.display()));
        }
    }

    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspecting private review {label} {}", path.display()))?;
    anyhow::ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink(),
        "private review {label} {} is not a non-symlink directory",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("restricting private review {label} {}", path.display()))?;
    }
    Ok(())
}

async fn review_starting_point_record_for_projection(
    common: &ReviewCommonArgs,
    repo_root: &Path,
    source_db: &Database,
) -> anyhow::Result<Option<StartingPointRecord>> {
    let sandbox_type = review_launcher_sandbox_type(common);
    let (runtime, accepted_providers) = match sandbox_type {
        "devcontainer" => (
            StartingPointRuntimeSelector::new(
                StartingPointArtifactKind::OciImage,
                StartingPointExecutionEnvironmentKind::Devcontainer,
            ),
            &["oci"][..],
        ),
        "vm" => {
            if common.vm_name.is_some()
                || !crate::agent::start::supports_legacy_linux_vm_starting_points(
                    &common.vm_orchestrator,
                    &common.vm_guest_os,
                )
            {
                return Ok(None);
            }
            let providers = crate::agent::start::legacy_linux_vm_starting_point_providers(
                &common.vm_orchestrator,
            );
            anyhow::ensure!(
                !providers.is_empty(),
                "no production starting-point provider is configured for VM orchestrator '{}'",
                common.vm_orchestrator
            );
            (
                StartingPointRuntimeSelector::new(
                    StartingPointArtifactKind::LocalVmImage,
                    StartingPointExecutionEnvironmentKind::LocalVm,
                ),
                providers,
            )
        }
        _ => return Ok(None),
    };

    match common.starting_point.as_ref() {
        Some(StartingPointMode::Dirty) => Ok(None),
        Some(StartingPointMode::Specific(id)) => {
            crate::agent::start::select_exact_remote_starting_point_record_from_database(
                source_db,
                id.as_str(),
                runtime,
                accepted_providers,
            )
            .await
            .map(Some)
        }
        mode => {
            let selection_mode = if matches!(mode, Some(StartingPointMode::Clean)) {
                StartingPointImageSelectionMode::Clean
            } else {
                StartingPointImageSelectionMode::Auto
            };
            crate::agent::start::select_remote_starting_point_record_from_database(
                source_db,
                repo_root,
                selection_mode,
                runtime,
                accepted_providers,
            )
            .await
        }
    }
}

async fn validate_live_review_launch(
    common: &ReviewCommonArgs,
    execution: ReviewExecution,
    run_dir: &Path,
) -> anyhow::Result<()> {
    if execution.concurrent_sessions > 1 {
        validate_review_multiplexer_for_live_launch(common.multiplexer.as_ref())?;
    }
    ensure_review_recording_daemon(run_dir).await
}

fn effective_review_launcher_agent(agent: AgentSoftware) -> AgentSoftware {
    match agent {
        // `ah cursor` is intentionally the Cursor CLI compatibility alias;
        // `ah cursor-gui` is the separate GUI launcher.
        AgentSoftware::Cursor => AgentSoftware::CursorCli,
        other => other,
    }
}

#[derive(Debug)]
struct ReviewRecordingDaemonGuard {
    run_dir: ReviewCleanupRoot,
    runtime_root: ReviewCleanupRoot,
    pid_file_path: PathBuf,
    pid_file_relative_path: PathBuf,
    control_sock_relative_path: PathBuf,
    daemon_home_relative_path: PathBuf,
    agent: AgentSoftware,
    daemon_pid: Option<u32>,
    pid_file_precedes_reviewers: bool,
    cleanup_attempted: bool,
}

impl ReviewRecordingDaemonGuard {
    fn new(run_dir: &Path, agent: AgentSoftware) -> anyhow::Result<Self> {
        let paths = review_recording_daemon_paths(run_dir);
        let daemon_home_path = review_recording_daemon_home_path(&paths.pid_file_path);
        let runtime_root_path = review_recording_daemon_runtime_root();
        // macOS exposes `/tmp` as a symlink to `/private/tmp`. Resolve that
        // trusted operating-system alias before opening the cleanup anchor;
        // reviewer-controlled descendants are still traversed with NOFOLLOW.
        let runtime_cleanup_root_path =
            fs::canonicalize(&runtime_root_path).with_context(|| {
                format!(
                    "resolving review runtime root {} for cleanup",
                    runtime_root_path.display()
                )
            })?;
        let pid_file_relative_path = paths
            .pid_file_path
            .strip_prefix(run_dir)
            .with_context(|| {
                format!(
                    "review daemon PID file {} is outside run directory {}",
                    paths.pid_file_path.display(),
                    run_dir.display()
                )
            })?
            .to_path_buf();
        let daemon_home_relative_path = daemon_home_path
            .strip_prefix(run_dir)
            .with_context(|| {
                format!(
                    "review daemon HOME {} is outside run directory {}",
                    daemon_home_path.display(),
                    run_dir.display()
                )
            })?
            .to_path_buf();
        let control_sock_relative_path = paths
            .control_sock_path
            .strip_prefix(&runtime_root_path)
            .with_context(|| {
                format!(
                    "review daemon control socket {} is outside runtime root {}",
                    paths.control_sock_path.display(),
                    runtime_root_path.display()
                )
            })?
            .to_path_buf();

        Ok(Self {
            run_dir: ReviewCleanupRoot::open(run_dir).with_context(|| {
                format!(
                    "opening review run directory {} for cleanup",
                    run_dir.display()
                )
            })?,
            runtime_root: ReviewCleanupRoot::open(&runtime_cleanup_root_path).with_context(
                || {
                    format!(
                        "opening review runtime root {} for cleanup",
                        runtime_cleanup_root_path.display()
                    )
                },
            )?,
            pid_file_path: paths.pid_file_path,
            pid_file_relative_path,
            control_sock_relative_path,
            daemon_home_relative_path,
            agent: effective_review_launcher_agent(agent),
            daemon_pid: None,
            pid_file_precedes_reviewers: true,
            cleanup_attempted: false,
        })
    }

    /// Pin the daemon PID before any untrusted reviewer runs. Teardown must
    /// never re-read a reviewer-writable PID file and signal an injected PID.
    fn capture_daemon_pid(&mut self) -> anyhow::Result<()> {
        self.daemon_pid =
            review_recording_daemon_pid_for_shutdown(&self.pid_file_path, std::process::id())?;
        if self.daemon_pid.is_none() {
            anyhow::bail!(
                "private review recording daemon did not publish a live owned PID in {}",
                self.pid_file_path.display()
            );
        }
        self.pid_file_precedes_reviewers = false;
        Ok(())
    }

    fn cleanup(&mut self) -> anyhow::Result<()> {
        if self.cleanup_attempted {
            return Ok(());
        }
        self.cleanup_attempted = true;

        let mut failures = Vec::new();
        let daemon_pid = match self.daemon_pid.take() {
            Some(pid) => Some(pid),
            None if self.pid_file_precedes_reviewers => {
                match review_recording_daemon_pid_for_shutdown(
                    &self.pid_file_path,
                    std::process::id(),
                ) {
                    Ok(pid) => pid,
                    Err(error) => {
                        failures.push(format!(
                            "reading pre-review daemon PID file {}: {error:#}",
                            self.pid_file_path.display()
                        ));
                        None
                    }
                }
            }
            None => None,
        };
        if let Some(pid) = daemon_pid {
            if let Err(error) = terminate_review_recording_daemon_process_for_cleanup(pid) {
                failures.push(format!(
                    "terminating private review recording daemon pid {pid}: {error:#}"
                ));
            }
        }

        if let Err(error) = scrub_review_recording_daemon_projected_credentials(
            &self.run_dir,
            &self.daemon_home_relative_path,
            self.agent,
        ) {
            failures.push(format!(
                "scrubbing projected {} credentials from {}: {error:#}",
                self.agent,
                self.run_dir.path().join(&self.daemon_home_relative_path).display()
            ));
        }

        for (root, relative_path) in [
            (
                &self.runtime_root,
                self.control_sock_relative_path.as_path(),
            ),
            (&self.run_dir, self.pid_file_relative_path.as_path()),
        ] {
            if let Err(error) = root.remove_file_if_present(relative_path) {
                failures.push(format!(
                    "removing review daemon runtime file {}: {error}",
                    root.path().join(relative_path).display()
                ));
            }
        }
        let pid_lock_relative_path = self.pid_file_relative_path.with_extension("pid.lock");
        if let Err(error) = self.run_dir.remove_file_if_present(&pid_lock_relative_path) {
            failures.push(format!(
                "removing review daemon PID lock {}: {error}",
                self.run_dir.path().join(pid_lock_relative_path).display()
            ));
        }

        if failures.is_empty() {
            Ok(())
        } else {
            anyhow::bail!(failures.join("; "))
        }
    }
}

impl Drop for ReviewRecordingDaemonGuard {
    fn drop(&mut self) {
        if let Err(error) = self.cleanup() {
            tracing::warn!(
                daemon_home = %self.run_dir.path().join(&self.daemon_home_relative_path).display(),
                agent = %self.agent,
                error = %error,
                "failed to clean up private review recording daemon"
            );
        }
    }
}

fn finish_review_invocation(
    review_result: anyhow::Result<()>,
    cleanup_result: anyhow::Result<()>,
) -> anyhow::Result<()> {
    match (review_result, cleanup_result) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(review_error), Ok(())) => Err(review_error),
        (Ok(()), Err(cleanup_error)) => Err(cleanup_error)
            .context("review completed but private recording-daemon cleanup failed"),
        (Err(review_error), Err(cleanup_error)) => Err(review_error).context(format!(
            "private recording-daemon cleanup also failed: {cleanup_error:#}"
        )),
    }
}

#[derive(Debug)]
struct ReviewCleanupRoot {
    path: PathBuf,
    #[cfg(unix)]
    directory: std::os::fd::OwnedFd,
}

impl ReviewCleanupRoot {
    fn open(path: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        let directory = {
            use nix::fcntl::{OFlag, open};
            use nix::sys::stat::Mode;

            open(
                path,
                OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                Mode::empty(),
            )
            .map_err(nix_error_to_io)?
        };

        #[cfg(not(unix))]
        {
            let metadata = fs::symlink_metadata(path)?;
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                return Err(std::io::Error::other(format!(
                    "cleanup root {} is not a non-symlink directory",
                    path.display()
                )));
            }
        }

        Ok(Self {
            path: path.to_path_buf(),
            #[cfg(unix)]
            directory,
        })
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn remove_file_if_present(&self, relative_path: &Path) -> std::io::Result<()> {
        self.remove_file_if_present_with_before_unlink(relative_path, || {})
    }

    /// Resolve every parent below the already-opened cleanup root without
    /// following symlinks, then unlink relative to the pinned parent handle.
    /// The callback exists so tests can deterministically replace the pathname
    /// after resolution and prove that unlink remains bound to the opened tree.
    fn remove_file_if_present_with_before_unlink<F>(
        &self,
        relative_path: &Path,
        before_unlink: F,
    ) -> std::io::Result<()>
    where
        F: FnOnce(),
    {
        let components = normalized_cleanup_components(relative_path)?;
        let (file_name, parent_components) = components.split_last().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "cleanup path must name a file below the review cleanup root",
            )
        })?;

        #[cfg(unix)]
        {
            use nix::errno::Errno;
            use nix::fcntl::{OFlag, openat};
            use nix::sys::stat::Mode;
            use nix::unistd::{UnlinkatFlags, unlinkat};

            let mut parent = None;
            for component in parent_components {
                let opened = match parent.as_ref() {
                    Some(parent) => openat(
                        parent,
                        *component,
                        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                        Mode::empty(),
                    ),
                    None => openat(
                        &self.directory,
                        *component,
                        OFlag::O_RDONLY | OFlag::O_DIRECTORY | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
                        Mode::empty(),
                    ),
                };
                match opened {
                    Ok(opened) => parent = Some(opened),
                    Err(Errno::ENOENT) => return Ok(()),
                    Err(error) => return Err(nix_error_to_io(error)),
                }
            }

            before_unlink();
            let result = match parent.as_ref() {
                Some(parent) => unlinkat(parent, *file_name, UnlinkatFlags::NoRemoveDir),
                None => unlinkat(&self.directory, *file_name, UnlinkatFlags::NoRemoveDir),
            };
            match result {
                Ok(()) | Err(Errno::ENOENT) => Ok(()),
                Err(error) => Err(nix_error_to_io(error)),
            }
        }

        #[cfg(not(unix))]
        {
            let mut current = self.path.clone();
            for component in parent_components {
                current.push(component);
                match fs::symlink_metadata(&current) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        return Err(std::io::Error::other(format!(
                            "cleanup parent {} is a symlink",
                            current.display()
                        )));
                    }
                    Ok(metadata) if !metadata.is_dir() => {
                        return Err(std::io::Error::other(format!(
                            "cleanup parent {} is not a directory",
                            current.display()
                        )));
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                    Err(error) => return Err(error),
                }
            }

            before_unlink();
            let path = current.join(file_name);
            match fs::symlink_metadata(&path) {
                Ok(metadata) if metadata.is_dir() => Err(std::io::Error::other(format!(
                    "credential cleanup target {} is a directory",
                    path.display()
                ))),
                Ok(_) => fs::remove_file(path),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        }
    }
}

fn normalized_cleanup_components(path: &Path) -> std::io::Result<Vec<&OsStr>> {
    path.components()
        .map(|component| match component {
            std::path::Component::Normal(name) => Ok(name),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "cleanup path {} is not a normalized relative path",
                    path.display()
                ),
            )),
        })
        .collect()
}

#[cfg(unix)]
fn nix_error_to_io(error: nix::errno::Errno) -> std::io::Error {
    std::io::Error::from_raw_os_error(error as i32)
}

/// Remove only the credentials projected into the selected review agent's
/// isolated HOME. Recordings, the daemon database, and unrelated agent state
/// deliberately remain available for postmortem inspection.
fn scrub_review_recording_daemon_projected_credentials(
    run_dir: &ReviewCleanupRoot,
    daemon_home_relative_path: &Path,
    agent: AgentSoftware,
) -> anyhow::Result<()> {
    let agent_home = AgentStartArgs::managed_agent_home_path(daemon_home_relative_path, agent);
    let marker_path = AgentStartArgs::agent_home_projection_marker_path(&agent_home);
    let mut cleanup_paths = AgentStartArgs::agent_home_projected_secret_relative_paths(agent)
        .into_iter()
        .map(|path| agent_home.join(path))
        .collect::<Vec<_>>();
    cleanup_paths.push(marker_path);
    let mut failures = Vec::new();

    // Try every path even if one removal fails. The guard runs on error paths,
    // where preserving the original reviewer/coordinator result is more useful
    // than abandoning later targets; the aggregate is returned to the
    // invocation and also logged by the Drop fallback during unwinding.
    for path in cleanup_paths {
        if let Err(error) = run_dir.remove_file_if_present(&path) {
            failures.push(format!("{}: {error}", run_dir.path().join(&path).display()));
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!(failures.join("; "))
    }
}

fn review_recording_daemon_pid_for_shutdown(
    pid_file_path: &Path,
    current_pid: u32,
) -> anyhow::Result<Option<u32>> {
    let Some(pid_file) = crate::daemon::read_pid_file_opt(pid_file_path)
        .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
    else {
        return Ok(None);
    };
    let pid = pid_file.pid;
    if pid == 0 {
        return Ok(None);
    }
    #[cfg(unix)]
    if pid > libc::pid_t::MAX as u32 {
        return Ok(None);
    }
    if pid == current_pid {
        tracing::warn!(
            pid,
            pid_file = %pid_file_path.display(),
            "refusing to terminate private review recording daemon because PID file points at the current process"
        );
        return Ok(None);
    }
    if !crate::daemon::is_pid_alive(pid) {
        return Ok(None);
    }
    Ok(Some(pid))
}

fn validate_review_multiplexer_for_live_launch(
    multiplexer: Option<&ReviewMultiplexer>,
) -> anyhow::Result<()> {
    if multiplexer.is_some() {
        let _ = build_review_multiplexer(multiplexer)?;
    }
    Ok(())
}

async fn ensure_review_recording_daemon(run_dir: &Path) -> anyhow::Result<()> {
    let opts = review_recording_daemon_options(run_dir)
        .context("building daemon launch options for review session recording")?;
    match ensure_review_recording_daemon_once(opts.clone()).await {
        Ok(()) => Ok(()),
        Err(first_error) => {
            tracing::warn!(
                error = %first_error,
                "local Agent Harbor daemon is incompatible with review session recording; restarting once"
            );
            restart_review_recording_daemon_from_pid_file(
                &opts.pid_file_path,
                &opts.control_sock_path,
            )
            .await
            .context("restarting incompatible local Agent Harbor daemon")?;
            ensure_review_recording_daemon_once(opts).await.with_context(|| {
                format!(
                    "local Agent Harbor daemon remained incompatible after restart; \
                     first validation failure: {first_error:#}"
                )
            })
        }
    }
}

async fn ensure_review_recording_daemon_once(
    opts: ah_server::client::EnsureDaemonOptions,
) -> anyhow::Result<()> {
    let pid_file_path = opts.pid_file_path.clone();
    let validation_timeout = opts.overall_timeout;
    let stream = ah_server::client::ensure_daemon_running(opts)
        .await
        .context("ensuring local Agent Harbor daemon is running for review session recording")?;
    drop(stream);

    wait_for_review_recording_daemon_pid_file(&pid_file_path, validation_timeout).await
}

async fn restart_review_recording_daemon_from_pid_file(
    pid_file_path: &Path,
    control_sock_path: &Path,
) -> anyhow::Result<()> {
    if let Some(pid_file) = crate::daemon::read_pid_file_opt(pid_file_path)
        .with_context(|| format!("reading daemon PID file {}", pid_file_path.display()))?
    {
        if pid_file.pid == std::process::id() {
            anyhow::bail!(
                "refusing to restart local daemon recorded in {} because it points at the current process",
                pid_file_path.display()
            );
        }
        if ah_server::pidfile::daemon_is_running(pid_file_path, pid_file.pid) {
            terminate_review_recording_daemon_process(pid_file.pid)
                .with_context(|| format!("sending SIGTERM to local daemon pid {}", pid_file.pid))?;
            wait_for_review_recording_daemon_to_exit(pid_file.pid).await;
            // Deleting a still-running daemon's coordinates leaves it running,
            // unreachable, beside its replacement.
            if ah_server::pidfile::daemon_is_running(pid_file_path, pid_file.pid) {
                anyhow::bail!(
                    "local daemon pid {} did not exit after SIGTERM; not starting a second daemon beside it",
                    pid_file.pid
                );
            }
        }
    }

    let _ = tokio::fs::remove_file(control_sock_path).await;
    let _ = tokio::fs::remove_file(pid_file_path).await;
    Ok(())
}

fn terminate_review_recording_daemon_process(pid: u32) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error()).context("kill(SIGTERM) failed")
        }
    }
    // Windows has no SIGTERM, but leaving this unimplemented is not a neutral
    // choice: the review recording daemon is spawned detached, so a `bail!`
    // here means EVERY review run leaks its daemon permanently. Those daemons
    // hold `\\.\pipe\agent-harbor-task-manager`, and Windows rejects a second
    // first-instance bind of a live name — so the next run's daemon dies with
    // `Access is denied` and the test reports "daemon exited during
    // initialisation before signalling readiness". This host had accumulated
    // three such daemons over nine days, one from a different worktree.
    //
    // `TerminateProcess` is the documented equivalent for a bare pid. It is
    // abrupt (no unwinding), which is correct here: the caller is discarding an
    // *incompatible* daemon, and the recording it owns is already unusable.
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_TERMINATE, TerminateProcess,
        };

        // SAFETY: `OpenProcess` takes no pointers; a failed open returns null,
        // which is checked before use.
        #[allow(unsafe_code)]
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            // The daemon is already gone. That is the desired end state, so
            // report success rather than failing a teardown that has nothing
            // left to do — `ERROR_INVALID_PARAMETER` here means "no such pid".
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(87) {
                return Ok(());
            }
            return Err(error)
                .with_context(|| format!("OpenProcess(PROCESS_TERMINATE) for pid {pid}"));
        }

        // SAFETY: `handle` is a live handle opened with PROCESS_TERMINATE
        // immediately above, and is closed on both paths below.
        #[allow(unsafe_code)]
        let terminated = unsafe { TerminateProcess(handle, 1) };
        let result = if terminated == 0 {
            Err(std::io::Error::last_os_error())
                .with_context(|| format!("TerminateProcess for pid {pid}"))
        } else {
            Ok(())
        };
        // SAFETY: `handle` is live and not used after this point.
        #[allow(unsafe_code)]
        unsafe {
            CloseHandle(handle);
        }
        result
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        anyhow::bail!(
            "restarting incompatible review recording daemons is not supported on this platform"
        )
    }
}

fn terminate_review_recording_daemon_process_for_cleanup(pid: u32) -> anyhow::Result<()> {
    terminate_review_recording_daemon_process(pid)?;
    wait_for_review_recording_daemon_to_exit_blocking(pid, REVIEW_RECORDING_DAEMON_TERM_GRACE);

    #[cfg(unix)]
    if crate::daemon::is_pid_alive(pid) {
        let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            if !matches!(error.raw_os_error(), Some(libc::ESRCH)) {
                return Err(error).context("kill(SIGKILL) failed");
            }
        }
        wait_for_review_recording_daemon_to_exit_blocking(pid, REVIEW_RECORDING_DAEMON_TERM_GRACE);
    }

    Ok(())
}

fn wait_for_review_recording_daemon_to_exit_blocking(pid: u32, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if !crate::daemon::is_pid_alive(pid) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

async fn wait_for_review_recording_daemon_to_exit(pid: u32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if !crate::daemon::is_pid_alive(pid) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tracing::warn!(
        pid,
        "local Agent Harbor daemon still appears alive after SIGTERM; continuing restart and letting socket bind fail if it retained resources"
    );
}

async fn wait_for_review_recording_daemon_pid_file(
    pid_file_path: &Path,
    timeout: Duration,
) -> anyhow::Result<()> {
    wait_for_review_recording_daemon_pid_file_with_grace(
        pid_file_path,
        timeout,
        REVIEW_RECORDING_DAEMON_PUBLICATION_GRACE,
    )
    .await
}

async fn wait_for_review_recording_daemon_pid_file_with_grace(
    pid_file_path: &Path,
    timeout: Duration,
    publication_grace: Duration,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut last_error = format!("PID file {} is not present", pid_file_path.display());
    let mut incompatible_pid_since: Option<(u32, Instant)> = None;

    loop {
        if Instant::now() >= deadline {
            anyhow::bail!(
                "local Agent Harbor daemon did not publish REST, fleet, and task-manager endpoints in {} within {:?}: {}",
                pid_file_path.display(),
                timeout,
                last_error
            );
        }

        match crate::daemon::read_pid_file_opt(pid_file_path) {
            Ok(Some(pid_file)) => {
                match validate_review_recording_daemon_pid_file(&pid_file, pid_file_path) {
                    Ok(()) => return Ok(()),
                    Err(err) => {
                        last_error = format!("{err:#}");
                        let now = Instant::now();
                        match incompatible_pid_since {
                            Some((pid, since)) if pid == pid_file.pid => {
                                if now.saturating_duration_since(since) >= publication_grace {
                                    anyhow::bail!(
                                        "local Agent Harbor daemon PID file {} remained incompatible with review session recording for {:?}: {}",
                                        pid_file_path.display(),
                                        publication_grace,
                                        last_error
                                    );
                                }
                            }
                            _ => {
                                incompatible_pid_since = Some((pid_file.pid, now));
                            }
                        }
                    }
                }
            }
            Ok(None) => {
                last_error = format!("PID file {} is not present", pid_file_path.display());
                incompatible_pid_since = None;
            }
            Err(err) => {
                last_error = format!(
                    "failed to read daemon PID file {}: {err:#}",
                    pid_file_path.display()
                );
                incompatible_pid_since = None;
            }
        }

        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[derive(Clone, Debug)]
struct ReviewRecordingDaemonPaths {
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    acp_sock_path: PathBuf,
    task_manager_sock_path: PathBuf,
}

fn review_recording_daemon_paths(run_dir: &Path) -> ReviewRecordingDaemonPaths {
    let state_dir = run_dir.join("recording-daemon");
    let runtime_dir = review_recording_daemon_runtime_dir(run_dir);
    ReviewRecordingDaemonPaths {
        pid_file_path: state_dir.join("server.pid"),
        control_sock_path: runtime_dir.join("daemon.sock"),
        acp_sock_path: runtime_dir.join("acp.sock"),
        task_manager_sock_path: runtime_dir.join("task-manager.sock"),
    }
}

/// The environment every reviewer this run launches is given.
///
/// ## Why the supervisor's queue has to be named here, of all places
///
/// The two entries below that repoint `AH_HOME` and `AH_DAEMON_DB_PATH` at the
/// run's **own** `daemon.sqlite` are deliberate: the run owns a private
/// recording daemon, and a reviewer must not reconcile against the machine's.
/// They are also the reason a reviewer could not reach the agent that launched
/// the run. `Database::default_daemon_path` honours `AH_DAEMON_DB_PATH` first,
/// so a reviewer's `issue.confirmed` was appended to a file the supervisor's
/// `ah agent monitor` has never opened — and an event nobody can read is the
/// same silence as no event
/// (`issues/2026-10-03-a-launched-sub-sessions-notifications-cannot-reach-its-supervisor.md`).
///
/// This process's view of the daemon database is still the supervisor's, and
/// after these two entries no descendant's is, so this is the only place that
/// can answer the question.
/// [`crate::session_progress::supervisor_channel_env_for_children`] captures
/// the pair — the supervising session and the database holding its queue —
/// before the redirection goes in.
fn review_recording_daemon_reviewer_env(run_dir: &Path) -> Vec<(OsString, OsString)> {
    let paths = review_recording_daemon_paths(run_dir);
    let daemon_home_path = review_recording_daemon_home_path(&paths.pid_file_path);
    let daemon_db_path = daemon_home_path.join("daemon.sqlite");
    let supervisor_channel: Vec<(OsString, OsString)> =
        crate::session_progress::supervisor_channel_env_for_children()
            .into_iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value)))
            .collect();
    let mut env = vec![
        (
            OsString::from(REVIEW_RECORDING_AH_BIN_ENV),
            review_recording_ah_binary_path(run_dir).into_os_string(),
        ),
        (
            OsString::from("AH_DAEMON_PID_FILE"),
            paths.pid_file_path.into_os_string(),
        ),
        (
            OsString::from("AH_DAEMON_CONTROL_SOCK"),
            paths.control_sock_path.clone().into_os_string(),
        ),
        (
            OsString::from("AH_TASK_MANAGER_SOCKET"),
            paths.task_manager_sock_path.into_os_string(),
        ),
        (OsString::from("AH_HOME"), daemon_home_path.into_os_string()),
        (
            OsString::from("AH_DAEMON_DB_PATH"),
            daemon_db_path.into_os_string(),
        ),
    ];
    if let Some(socket_dir) = paths.control_sock_path.parent() {
        env.push((
            OsString::from("AH_SOCKET_DIR"),
            socket_dir.as_os_str().to_os_string(),
        ));
    }
    env.extend(supervisor_channel);
    env
}

fn review_recording_task_prompt(reviewer: &str) -> String {
    format!("ah review {reviewer} reviewer")
}

fn review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
    run_dir: &Path,
    reviewer: &str,
    workspace_provider: Option<&str>,
) -> anyhow::Result<Vec<(OsString, OsString)>> {
    let paths = review_recording_daemon_paths(run_dir);
    let mut env = review_recording_daemon_reviewer_env(run_dir);
    env.push((
        OsString::from("AH_RECORD_TASK_PROMPT"),
        OsString::from(review_recording_task_prompt(reviewer)),
    ));
    // Mark the shell as agent-occupied, the way Nix marks a dev shell with
    // `IN_NIX_SHELL`. A reviewer that shells out to `ah` again inherits this and
    // can drop affordances that only a watching human benefits from — notably
    // the multiplexer layout, which a nested run has no one to display to.
    env.push((OsString::from(IN_AGENT_SHELL_ENV), OsString::from("review")));
    if let Some(workspace_provider) =
        workspace_provider.map(str::trim).filter(|value| !value.is_empty())
    {
        env.push((
            OsString::from("AH_RECORD_WORKSPACE_PROVIDER"),
            OsString::from(workspace_provider),
        ));
        if review_workspace_provider_requires_vm_launch_urls(workspace_provider) {
            env.extend(review_recording_vm_launch_env(&paths.pid_file_path)?);
        }
    }
    Ok(env)
}

fn review_recording_daemon_reviewer_env_for_output_with_workspace_provider(
    output_file: &Path,
    reviewer: &str,
    workspace_provider: Option<&str>,
) -> anyhow::Result<Vec<(OsString, OsString)>> {
    let run_dir = output_file.parent().ok_or_else(|| {
        anyhow::anyhow!(
            "review output path {} has no parent directory",
            output_file.display()
        )
    })?;
    review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
        run_dir,
        reviewer,
        workspace_provider,
    )
}

fn review_workspace_provider_requires_vm_launch_urls(workspace_provider: &str) -> bool {
    matches!(
        workspace_provider.trim(),
        "remote-vm" | "remote-devcontainer"
    )
}

fn review_recording_vm_launch_env(
    pid_file_path: &Path,
) -> anyhow::Result<Vec<(OsString, OsString)>> {
    let pid_file = crate::daemon::read_pid_file(pid_file_path).with_context(|| {
        format!(
            "reading review recording daemon PID file {}",
            pid_file_path.display()
        )
    })?;
    validate_review_recording_daemon_pid_file(&pid_file, pid_file_path)?;

    let rest = pid_file.rest.as_ref().expect("validated review recording daemon REST endpoint");
    let fleet = pid_file
        .fleet
        .as_ref()
        .expect("validated review recording daemon fleet endpoint");

    Ok(vec![
        (
            OsString::from("AH_VM_SESSION_LAUNCH_URL"),
            OsString::from(local_review_endpoint_url("http", pid_file_path, rest)?),
        ),
        (
            OsString::from("AH_FLEET_URL"),
            OsString::from(local_review_endpoint_url("https", pid_file_path, fleet)?),
        ),
        (
            OsString::from(crate::vm::recipe::STARTING_POINT_DB_URL_ENV),
            OsString::from(review_recording_daemon_database_url_for_pid_file(
                pid_file_path,
            )),
        ),
    ])
}

fn local_review_endpoint_url(
    scheme: &str,
    pid_file_path: &Path,
    endpoint: &crate::daemon::RestEndpoint,
) -> anyhow::Result<String> {
    if endpoint.port == 0 {
        anyhow::bail!(
            "local daemon PID file {} advertises an invalid endpoint: host='{}' port={}",
            pid_file_path.display(),
            endpoint.host,
            endpoint.port
        );
    }

    let host = endpoint.host.as_str();
    if host.trim() != host || host.is_empty() {
        anyhow::bail!(
            "local daemon PID file {} advertises an invalid endpoint host '{}'",
            pid_file_path.display(),
            endpoint.host
        );
    }

    let ip: IpAddr = host.parse().map_err(|_| {
        anyhow::anyhow!(
            "local daemon PID file {} advertises an invalid endpoint host '{}'; expected an IP address",
            pid_file_path.display(),
            endpoint.host
        )
    })?;
    if !(ip.is_loopback() || ip.is_unspecified()) {
        anyhow::bail!(
            "local daemon PID file {} advertises non-local endpoint host '{}'; expected a loopback or unspecified IP address",
            pid_file_path.display(),
            endpoint.host
        );
    }

    let host_for_url = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    Ok(format!("{scheme}://{host_for_url}:{}", endpoint.port))
}

fn apply_review_recording_daemon_reviewer_env(
    command: &mut Command,
    agent: AgentSoftware,
    env: &[(OsString, OsString)],
) {
    for key in REVIEW_CREDENTIAL_ENV_VARS {
        if !review_preserved_credential_env_vars(agent).contains(key) {
            command.env_remove(key);
        }
    }
    for (key, value) in env {
        command.env(key, value);
    }
}

fn review_recording_daemon_runtime_dir(run_dir: &Path) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    run_dir.hash(&mut hasher);
    let hash = hasher.finish();
    let name = format!("ahr-{hash:016x}");
    review_recording_daemon_runtime_root().join(name)
}

fn review_recording_daemon_runtime_root() -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from("/tmp")
    }
    #[cfg(not(unix))]
    {
        std::env::temp_dir()
    }
}

fn review_recording_ah_binary_path(run_dir: &Path) -> PathBuf {
    run_dir.join("recording-daemon").join(REVIEW_RECORDING_AH_BINARY_NAME)
}

fn review_run_ah_command(run_dir: &Path) -> anyhow::Result<Command> {
    let private_executable = review_recording_ah_binary_path(run_dir);
    let executable = match fs::symlink_metadata(&private_executable) {
        Ok(metadata) if metadata.file_type().is_file() => private_executable,
        Ok(_) => {
            anyhow::bail!(
                "private review ah executable is not a regular file: {}",
                private_executable.display()
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Cleanup commands must remain usable for runs created before the
            // private executable was introduced. Active reviews always take
            // the regular-file branch because their daemon guard publishes
            // the executable before workspace preparation starts.
            std::env::current_exe().context("locating current ah executable")?
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspecting private review ah executable {}",
                    private_executable.display()
                )
            });
        }
    };
    Ok(Command::from(crate::agent_launchers::owned_ah_command(
        &executable,
    )))
}

fn prepare_review_recording_ah_binary(run_dir: &Path) -> anyhow::Result<PathBuf> {
    // `AH_BIN` is a child-launch contract, not an authority for identifying
    // this process. It can legitimately name an installed activation wrapper
    // inherited by a developer running `target/debug/ah`, and may therefore
    // select a different Agent Harbor version. Anchor the private review copy
    // to the payload that is actually executing this review. Every recursive
    // reviewer, retry, and recording-daemon launch receives that private copy
    // as its own `AH_BIN` below, so the version stays fixed for the full run.
    let source = std::env::current_exe().context("locating current ah executable")?;
    prepare_review_recording_ah_binary_from_source(&source, run_dir)
}

fn prepare_review_recording_ah_binary_from_source(
    source: &Path,
    run_dir: &Path,
) -> anyhow::Result<PathBuf> {
    let dest = review_recording_ah_binary_path(run_dir);
    if source == dest {
        return Ok(dest);
    }

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating review ah binary directory {}", parent.display()))?;
    }

    let temp = dest.with_file_name(format!(
        ".{}.tmp-{}",
        REVIEW_RECORDING_AH_BINARY_NAME,
        uuid::Uuid::new_v4()
    ));
    fs::copy(source, &temp).with_context(|| {
        format!(
            "copying review ah binary from {} to {}",
            source.display(),
            temp.display()
        )
    })?;
    let metadata = fs::metadata(source)
        .with_context(|| format!("reading review ah binary metadata {}", source.display()))?;
    fs::set_permissions(&temp, metadata.permissions())
        .with_context(|| format!("setting review ah binary permissions on {}", temp.display()))?;
    match fs::symlink_metadata(&dest) {
        Ok(metadata) if metadata.file_type().is_file() || metadata.file_type().is_symlink() => {
            fs::remove_file(&dest).with_context(|| {
                format!(
                    "removing previous private review ah binary {}",
                    dest.display()
                )
            })?;
        }
        Ok(_) => {
            anyhow::bail!(
                "private review ah binary destination is not a file: {}",
                dest.display()
            );
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "inspecting private review ah binary destination {}",
                    dest.display()
                )
            });
        }
    }
    fs::rename(&temp, &dest)
        .with_context(|| format!("publishing private review ah binary at {}", dest.display()))?;
    Ok(dest)
}

fn review_recording_daemon_options(
    run_dir: &Path,
) -> anyhow::Result<ah_server::client::EnsureDaemonOptions> {
    let executable = prepare_review_recording_ah_binary(run_dir)?;
    let log_file = ah_logging::get_standard_log_path_for_component("daemon");
    if let Some(parent) = log_file.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating daemon log directory {}", parent.display()))?;
    }
    let paths = review_recording_daemon_paths(run_dir);

    Ok(review_recording_daemon_options_for(
        executable,
        log_file,
        paths.pid_file_path,
        paths.control_sock_path,
        paths.acp_sock_path,
        paths.task_manager_sock_path,
        scrub_review_daemon_spawn_env(std::env::vars_os().collect()),
    ))
}

fn scrub_review_daemon_spawn_env(mut env: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
    env.retain(|(key, _)| {
        !REVIEW_CREDENTIAL_ENV_VARS
            .iter()
            .any(|credential| key == OsStr::new(credential))
    });
    env
}

fn review_recording_daemon_options_for(
    executable: PathBuf,
    log_file: PathBuf,
    pid_file_path: PathBuf,
    control_sock_path: PathBuf,
    acp_sock_path: PathBuf,
    task_manager_sock_path: PathBuf,
    spawn_env: Vec<(OsString, OsString)>,
) -> ah_server::client::EnsureDaemonOptions {
    let mut spawn_env = spawn_env;
    set_spawn_env_override(
        &mut spawn_env,
        REVIEW_RECORDING_AH_BIN_ENV,
        executable.as_os_str(),
    );
    set_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_PID_FILE",
        pid_file_path.as_os_str(),
    );
    set_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_CONTROL_SOCK",
        control_sock_path.as_os_str(),
    );
    if let Some(socket_dir) = task_manager_sock_path.parent() {
        set_spawn_env_override(&mut spawn_env, "AH_SOCKET_DIR", socket_dir.as_os_str());
    }
    let daemon_home_path = review_recording_daemon_home_path(&pid_file_path);
    set_spawn_env_override(&mut spawn_env, "AH_HOME", daemon_home_path.as_os_str());
    let daemon_db_path = daemon_home_path.join("daemon.sqlite");
    set_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_DB_PATH",
        daemon_db_path.as_os_str(),
    );
    let starting_point_db_url = review_recording_daemon_database_url_for_pid_file(&pid_file_path);
    set_spawn_env_override(
        &mut spawn_env,
        crate::vm::recipe::STARTING_POINT_DB_URL_ENV,
        OsStr::new(&starting_point_db_url),
    );
    let payload_version = crate::daemon::payload_version_for_executable(&executable);
    set_spawn_env_override(
        &mut spawn_env,
        "AH_DAEMON_PAYLOAD_VERSION",
        OsStr::new(&payload_version),
    );

    ah_server::client::EnsureDaemonOptions {
        pid_file_path: pid_file_path.clone(),
        control_sock_path: control_sock_path.clone(),
        spawn_args: vec![
            executable.into_os_string(),
            "--log-file".into(),
            log_file.into_os_string(),
            "server".into(),
            "start".into(),
            "--no-access-point-loop".into(),
            "--acp-uds".into(),
            acp_sock_path.into_os_string(),
            "--fleet-listen".into(),
            "127.0.0.1:0".into(),
            "--rest-port".into(),
            "0".into(),
        ],
        spawn_env,
        expected_version: Some(payload_version),
        version_match: ah_server::client::PayloadVersionMatch::Exact,
        overall_timeout: ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT,
    }
}

fn set_spawn_env_override(env: &mut Vec<(OsString, OsString)>, key: &str, value: &OsStr) {
    env.retain(|(existing, _)| existing != OsStr::new(key));
    env.push((OsString::from(key), value.to_os_string()));
}

fn review_launcher_executable(env: &[(OsString, OsString)]) -> anyhow::Result<PathBuf> {
    if let Some((_, value)) =
        env.iter().find(|(key, _)| key == OsStr::new(REVIEW_RECORDING_AH_BIN_ENV))
    {
        if !value.as_os_str().is_empty() {
            return Ok(PathBuf::from(value));
        }
    }
    std::env::current_exe().context("locating current ah executable")
}

fn review_recording_daemon_home_path(pid_file_path: &Path) -> PathBuf {
    let parent = pid_file_path.parent().unwrap_or_else(|| Path::new("."));
    parent.join("review-recording-daemon")
}

fn review_recording_daemon_database_path_for_pid_file(pid_file_path: &Path) -> PathBuf {
    review_recording_daemon_home_path(pid_file_path).join("daemon.sqlite")
}

fn review_recording_daemon_database_path(run_dir: &Path) -> PathBuf {
    let paths = review_recording_daemon_paths(run_dir);
    review_recording_daemon_database_path_for_pid_file(&paths.pid_file_path)
}

fn review_recording_daemon_database_url_for_pid_file(pid_file_path: &Path) -> String {
    format!(
        "sqlite:{}",
        review_recording_daemon_database_path_for_pid_file(pid_file_path).display()
    )
}

fn review_recording_daemon_database_url(run_dir: &Path) -> String {
    let paths = review_recording_daemon_paths(run_dir);
    review_recording_daemon_database_url_for_pid_file(&paths.pid_file_path)
}

fn validate_review_recording_daemon_pid_file(
    pid_file: &crate::daemon::DaemonPidFile,
    pid_file_path: &Path,
) -> anyhow::Result<()> {
    let Some(rest) = pid_file.rest.as_ref() else {
        anyhow::bail!(
            "local daemon PID file {} does not advertise a REST endpoint; \
             review session monitoring requires a recording daemon started with REST enabled",
            pid_file_path.display()
        );
    };
    if rest.host.trim().is_empty() || rest.port == 0 {
        anyhow::bail!(
            "local daemon PID file {} advertises an invalid REST endpoint: host='{}' port={}",
            pid_file_path.display(),
            rest.host,
            rest.port
        );
    }
    let Some(fleet) = pid_file.fleet.as_ref() else {
        anyhow::bail!(
            "local daemon PID file {} does not advertise a fleet QUIC endpoint; \
             VM/devcontainer review session monitoring requires a daemon started with --fleet-listen",
            pid_file_path.display()
        );
    };
    if fleet.host.trim().is_empty() || fleet.port == 0 {
        anyhow::bail!(
            "local daemon PID file {} advertises an invalid fleet QUIC endpoint: host='{}' port={}",
            pid_file_path.display(),
            fleet.host,
            fleet.port
        );
    }
    let Some(task_manager_sock) = pid_file.task_manager_sock.as_ref() else {
        anyhow::bail!(
            "local daemon PID file {} does not advertise task_manager_sock; \
             review session recording requires a daemon started with --task-manager-sock",
            pid_file_path.display()
        );
    };
    if task_manager_sock.as_os_str().is_empty() {
        anyhow::bail!(
            "local daemon PID file {} advertises an empty task_manager_sock",
            pid_file_path.display()
        );
    }
    Ok(())
}

fn write_owner_only_file(path: &Path, contents: impl AsRef<[u8]>) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        match fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(e).with_context(|| format!("failed to restrict {}", path.display()));
            }
        }
    }

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options
        .open(path)
        .with_context(|| format!("failed to open {}", path.display()))?;
    file.write_all(contents.as_ref())
        .with_context(|| format!("failed to write {}", path.display()))?;
    file.flush().with_context(|| format!("failed to flush {}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to restrict {}", path.display()))?;
    }

    Ok(())
}

fn build_launcher_args(
    common: &ReviewCommonArgs,
    prompt_file: &Path,
    repo_root: &Path,
    working_copy: WorkingCopyMode,
) -> anyhow::Result<Vec<String>> {
    build_launcher_args_with_account(common, prompt_file, repo_root, working_copy, &[], None)
}

/// Compute the per-reviewer account assignment for the campaign.
///
/// Returns a vector of length `reviewers.len()`. Each entry is either:
/// - `Some(name)` — this reviewer should launch with `--account NAME`;
/// - `None` — this reviewer doesn't get a pre-resolved account; the
///   per-launcher (M9) resolver will pick one when the reviewer runs.
///
/// Resolution order:
/// 1. `--account NAME` (explicit single account) → every reviewer pinned
///    to NAME, regardless of how many active accounts the registry has.
///    Back-compat with the pre-`Auto` behaviour.
/// 2. Effective strategy = `Auto` (from `--accounts-strategy`,
///    configured credentials strategy, or the `review codebase` default)
///    AND the registry has 2+ active accounts for `common.agent` → call
///    `select_assignments` with
///    `slots_needed = reviewers.len()`. The policy fans the reviewers
///    out across accounts in score order (which, with no telemetry
///    adapter wired, reduces to round-robin + concurrency cap).
/// 3. Otherwise → return all `None`s. The per-launcher resolver handles
///    single-account selection for each reviewer independently.
///
/// Registry load failures are logged but do not fail the campaign;
/// the function returns all `None`s and per-launcher resolution takes
/// over. This keeps the registry from becoming a hard dependency of
/// every review run.
async fn resolve_per_reviewer_accounts(
    mode: ReviewSubjectKind,
    common: &ReviewCommonArgs,
    reviewers: &[String],
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<Vec<Option<String>>> {
    // Rule 1: explicit --account pins every reviewer.
    if let Some(account) = common.account.as_ref() {
        return Ok(vec![Some(account.clone()); reviewers.len()]);
    }

    // Determine the effective strategy.
    let mut credentials_config = match load_credentials_config() {
        Ok(cfg) => cfg,
        Err(err) => {
            tracing::debug!(
                "credentials config unavailable for review fan-out ({err:#}); \
                 deferring to per-launcher resolution"
            );
            return Ok(vec![None; reviewers.len()]);
        }
    };
    credentials_config.selection_strategy =
        effective_review_account_strategy(mode, common, credentials_config.selection_strategy);

    // Rule 3a: only Auto triggers the multi-slot fan-out path. Other
    // strategies (Default / RoundRobin / HighestLimit) are designed
    // around single-account selection and are deferred to the
    // per-launcher resolver, which will rotate / pick per reviewer
    // exactly as it does today.
    if credentials_config.selection_strategy != ah_credentials::SelectionStrategy::Auto {
        return Ok(vec![None; reviewers.len()]);
    }

    // Load the registry. Failure here is non-fatal — defer to the
    // per-launcher path so the campaign isn't blocked on a missing
    // registry directory in dev environments.
    let registry = ah_credentials::AccountRegistry::new(credentials_config.clone());
    if let Err(err) = registry.load().await {
        // The cause is withheld (`3d48bd312`): `ah_credentials::Error` renders
        // its source, and `Error::Toml` quotes the offending line of
        // `accounts.toml` verbatim — a line that can itself be a secret. Only
        // the variant-derived classification is logged.
        tracing::debug!(
            error_kind = err.public_classification(),
            "credentials registry load failed for review fan-out; \
             deferring to per-launcher resolution"
        );
        return Ok(vec![None; reviewers.len()]);
    }

    let active_accounts = registry.active_accounts_for_agent(&common.agent).await;
    let rotation = match ah_credentials::load_rotation_state(&credentials_config).await {
        Ok(state) => state,
        Err(err) => {
            // Classification only, never the rendered error: `Error::Toml`
            // quotes the offending line of `rotation-state.toml` verbatim. That
            // file holds agent names and rotation indices rather than secrets,
            // so this is lower severity than the `accounts.toml` sites, but the
            // rule is the same one and there is no reason to spell it
            // differently here.
            tracing::debug!(
                error_kind = err.public_classification(),
                "rotation state load failed; using fresh RotationState for this run"
            );
            ah_credentials::RotationState::new()
        }
    };
    let weights = ah_credentials::PolicyWeights::default();
    let result = fan_out_accounts_via_policy(
        &common.agent,
        reviewers,
        &active_accounts,
        &rotation,
        &weights,
        now,
    );
    tracing::info!(
        reviewers = reviewers.len(),
        active_accounts = active_accounts.len(),
        assigned = result.iter().filter(|x| x.is_some()).count(),
        "Resolved per-reviewer accounts via SelectionStrategy::Auto fan-out"
    );
    Ok(result)
}

fn effective_review_account_strategy(
    mode: ReviewSubjectKind,
    common: &ReviewCommonArgs,
    configured_strategy: ah_credentials::SelectionStrategy,
) -> ah_credentials::SelectionStrategy {
    if let Some(strategy_override) = common.accounts_strategy {
        return strategy_override;
    }

    if matches!(mode, ReviewSubjectKind::Codebase)
        && configured_strategy == ah_credentials::SelectionStrategy::Default
    {
        return ah_credentials::SelectionStrategy::Auto;
    }

    configured_strategy
}

/// Pure helper: given the agent and the *already-loaded* active accounts,
/// fan reviewers out across accounts via the scored selection policy and
/// return a per-reviewer assignment vector. Extracted so the policy
/// branch is unit-testable without setting up an AccountRegistry on disk.
fn fan_out_accounts_via_policy(
    agent: &ah_credentials::AgentSoftware,
    reviewers: &[String],
    active_accounts: &[ah_credentials::Account],
    rotation: &ah_credentials::RotationState,
    weights: &ah_credentials::PolicyWeights,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<Option<String>> {
    // With 0 or 1 active accounts there's nothing to fan out; single-
    // account semantics are simpler to reason about via the per-launcher
    // resolver.
    if active_accounts.len() < 2 {
        return vec![None; reviewers.len()];
    }
    let candidates: Vec<ah_credentials::AccountCandidate> = active_accounts
        .iter()
        .map(|account| ah_credentials::AccountCandidate {
            account: account.clone(),
            concurrent_sessions: 0,
        })
        .collect();
    let assignments = ah_credentials::select_assignments(
        &candidates,
        reviewers.len(),
        weights,
        rotation,
        agent,
        now,
    );
    let mut result = vec![None; reviewers.len()];
    for assignment in assignments {
        if assignment.slot < result.len() {
            result[assignment.slot] = Some(assignment.account_name);
        }
    }
    result
}

/// Load `CredentialsConfig` for the running process.
///
/// The base-directory RULE is no longer duplicated here: it lives in
/// `ah_core::ah_base_config_dir`. This wrapper stays local only so the review
/// path does not have to depend on `agent/start.rs` internals — previously it
/// also carried its own copy of the resolution, which is how the four copies
/// drifted onto a `/tmp` fallback that is not a real location on Windows.
fn load_credentials_config() -> anyhow::Result<ah_credentials::CredentialsConfig> {
    let base_config_dir = ah_core::ah_base_config_dir()
        .context("could not determine the Agent Harbor configuration directory")?;
    Ok(ah_credentials::CredentialsConfig::default().with_base_config_dir(base_config_dir))
}

/// Owner-only, single-account credential registry retained for one reviewer.
///
/// Review sessions replace `AH_HOME` so their recording daemon and database do
/// not mutate the caller's state. Keeping this `TempDir` alive lets the nested
/// `ah <agent>` process resolve the selected host account without exposing the
/// rest of the host registry. Dropping it removes the projection independently
/// of reviewer workspace retention.
#[derive(Debug)]
struct ReviewCredentialProjection {
    _temp_dir: tempfile::TempDir,
    storage_path: PathBuf,
}

impl ReviewCredentialProjection {
    fn append_to_env(&self, env: &mut Vec<(OsString, OsString)>) {
        env.push((
            OsString::from(CREDENTIALS_STORAGE_OVERRIDE_ENV),
            self.storage_path.clone().into_os_string(),
        ));
    }
}

/// Resolve the account in the caller's credential registry, then copy only its
/// metadata and raw credential payload into a temporary registry.
///
/// Raw bytes are preserved so encrypted and future credential formats remain
/// opaque to the review runner. The normal agent-start path remains responsible
/// for parsing or decrypting the selected credential after it resolves the
/// projected account.
async fn prepare_review_credential_projection(
    mode: ReviewSubjectKind,
    common: &ReviewCommonArgs,
    account_override: Option<&str>,
) -> anyhow::Result<Option<ReviewCredentialProjection>> {
    let mut source_config = load_credentials_config()?;
    source_config.selection_strategy =
        effective_review_account_strategy(mode, common, source_config.selection_strategy);

    let requested_account = account_override.map(ToOwned::to_owned);
    let resolution = resolve_account(
        &source_config,
        &AccountResolutionConfig {
            explicit_account: requested_account.clone(),
            agent: common.agent,
            allow_interactive: false,
            task_account_hint: None,
        },
    )
    .await
    .context("resolving review credential account in the caller registry")?;

    let account = match resolution {
        ResolvedCredentials::Account(account) => account,
        ResolvedCredentials::EnvironmentFallback if requested_account.is_none() => return Ok(None),
        ResolvedCredentials::EnvironmentFallback => {
            anyhow::bail!(
                "selected review account '{}' could not be resolved in the caller credential registry",
                requested_account.as_deref().unwrap_or_default()
            );
        }
    };

    let source_path = ah_credentials::storage::credential_file_path(
        &source_config,
        &account.name,
        &account.agent,
        account.encrypted,
    )
    .context("resolving selected review credential path")?;
    let credential_bytes = tokio::fs::read(&source_path).await.with_context(|| {
        format!(
            "reading selected review credential account '{}' from {}",
            account.name,
            source_path.display()
        )
    })?;

    let temp_dir = tempfile::Builder::new()
        .prefix("ah-review-credentials-")
        .tempdir()
        .context("creating temporary review credential projection")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(temp_dir.path(), fs::Permissions::from_mode(0o700)).with_context(
            || {
                format!(
                    "restricting temporary review credential directory {}",
                    temp_dir.path().display()
                )
            },
        )?;
    }

    let storage_path = temp_dir.path().join("credentials");
    let mut projected_config =
        ah_credentials::CredentialsConfig::default().with_base_config_dir(temp_dir.path().into());
    projected_config.storage_path = Some(storage_path.clone());
    projected_config.selection_strategy = source_config.selection_strategy;

    let mut projected_registry = ah_credentials::types::AccountRegistry::new();
    projected_registry.add_account((*account).clone());
    ah_credentials::storage::save_registry(&projected_config, &projected_registry)
        .await
        .context("writing projected review account registry")?;
    ah_credentials::storage::write_credential_file(
        &projected_config,
        &account.name,
        &account.agent,
        account.encrypted,
        &credential_bytes,
    )
    .await
    .context("writing projected review credential payload")?;

    Ok(Some(ReviewCredentialProjection {
        _temp_dir: temp_dir,
        storage_path,
    }))
}

/// Variant of [`build_launcher_args`] that lets the caller supply a
/// per-reviewer account override (e.g. from `select_assignments`'s
/// multi-slot fan-out). When `account_override` is `Some`, it wins over
/// `common.account`; when both are `None`, no `--account` is forwarded
/// and the per-launcher resolver picks the account itself.
fn build_launcher_args_with_account(
    common: &ReviewCommonArgs,
    prompt_file: &Path,
    repo_root: &Path,
    working_copy: WorkingCopyMode,
    collect_output_files: &[PathBuf],
    account_override: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    let launcher = launcher_for_agent(common.agent)?;
    let mut args = Vec::new();
    args.push(launcher.subcommand.to_string());
    args.extend(launcher.extra_args.iter().map(|arg| (*arg).to_string()));
    args.extend([
        "--non-interactive".to_string(),
        "--no-viewer".to_string(),
        "--working-copy".to_string(),
        working_copy.as_str().to_string(),
        "--cwd".to_string(),
        repo_root.display().to_string(),
        "--prompt-file".to_string(),
        prompt_file.display().to_string(),
        "--home-isolation".to_string(),
        home_isolation_arg(common.home_isolation).to_string(),
    ]);

    if let Some(model) = &common.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }
    // Account precedence: explicit per-reviewer override (multi-slot
    // fan-out) > common.account (explicit single-account flag) > None
    // (let the per-launcher resolver pick).
    let chosen_account = account_override.map(|s| s.to_string()).or_else(|| common.account.clone());
    if let Some(account) = chosen_account {
        args.push("--account".to_string());
        args.push(account);
    }
    if common.no_sandbox {
        args.push("--no-sandbox".to_string());
    }
    let launcher_sandbox_type = review_launcher_sandbox_type(common);
    if launcher_sandbox_type != "local" {
        args.push("--sandbox-type".to_string());
        args.push(launcher_sandbox_type.to_string());
    }
    if let Some(allow_network) = effective_review_allow_network(common) {
        args.push("--allow-network".to_string());
        args.push(allow_network.to_string());
    }
    if let Some(allow_containers) = common.allow_containers {
        args.push("--allow-containers".to_string());
        args.push(allow_containers.to_string());
    }
    if let Some(allow_vms) = common.allow_vms {
        args.push("--allow-vms".to_string());
        args.push(allow_vms.to_string());
    }
    if let Some(allow_kvm) = common.allow_kvm {
        args.push("--allow-kvm".to_string());
        args.push(allow_kvm.to_string());
    }
    if common.vm_orchestrator != "auto" {
        args.push("--vm-orchestrator".to_string());
        args.push(common.vm_orchestrator.clone());
    }
    if common.vm_guest_os != "auto" {
        args.push("--vm-guest-os".to_string());
        args.push(common.vm_guest_os.clone());
    }
    if let Some(vm_name) = &common.vm_name {
        args.push("--vm-name".to_string());
        args.push(vm_name.clone());
    }
    if let Some(starting_point) = &common.starting_point {
        args.push("--starting-point".to_string());
        args.push(starting_point_arg(starting_point));
    }
    for output_file in collect_output_files {
        args.push("--collect-output-file".to_string());
        args.push(output_file.display().to_string());
    }
    if common.web {
        args.push("--web".to_string());
    }
    if common.fs_snapshots != crate::tui::FsSnapshotsType::Auto {
        args.push("--fs-snapshots".to_string());
        args.push(common.fs_snapshots.as_config_str().to_string());
    }

    Ok(args)
}

fn effective_review_allow_network(common: &ReviewCommonArgs) -> Option<bool> {
    common.allow_network.or_else(|| (!common.no_sandbox).then_some(true))
}

fn home_isolation_arg(mode: HomeIsolationMode) -> &'static str {
    match mode {
        HomeIsolationMode::Isolated => "isolated",
        HomeIsolationMode::Host => "host",
    }
}

fn starting_point_arg(mode: &ah_domain_types::starting_point::StartingPointMode) -> String {
    use ah_domain_types::starting_point::StartingPointMode;

    match mode {
        StartingPointMode::Auto => "auto".to_string(),
        StartingPointMode::Clean => "clean".to_string(),
        StartingPointMode::Dirty => "dirty".to_string(),
        StartingPointMode::Specific(id) => id.as_str().to_owned(),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LauncherCommand {
    subcommand: &'static str,
    extra_args: &'static [&'static str],
    // Cap applied to the default `--jobs` when `--working-copy` selects
    // isolation. `None` means "no agent-imposed cap" (use reviewer count).
    // Claude is capped because the bundled Node binary's API client tends
    // to wrap upstream 429s as "ConnectionRefused" once a host runs too
    // many sessions at once (observed during the 2026-05-30 platform
    // security campaign — see review-system-findings.md Bug F).
    max_default_concurrent: Option<usize>,
}

fn launcher_for_agent(agent: AgentSoftware) -> anyhow::Result<LauncherCommand> {
    let launcher = match agent {
        AgentSoftware::Codex => LauncherCommand {
            subcommand: "codex",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Claude => LauncherCommand {
            subcommand: "claude",
            extra_args: &[],
            max_default_concurrent: Some(2),
        },
        AgentSoftware::Copilot => LauncherCommand {
            subcommand: "copilot",
            // Pin Copilot to the catalog-provisioned version: it otherwise
            // self-updates into a user dir and runs that (observed live:
            // a 1.0.83 pin running 1.0.85). Unlike Claude Code, Copilot has
            // no environment-variable disable — `COPILOT_NO_AUTO_UPDATE` is
            // ignored — so the launcher passes the CLI flag it does honour.
            extra_args: &["--no-auto-update"],
            max_default_concurrent: None,
        },
        AgentSoftware::Gemini => LauncherCommand {
            subcommand: "gemini",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Opencode => LauncherCommand {
            subcommand: "opencode",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Qwen => LauncherCommand {
            subcommand: "qwen",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::CursorCli => LauncherCommand {
            subcommand: "cursor",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Cursor => LauncherCommand {
            subcommand: "cursor",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Goose => LauncherCommand {
            subcommand: "goose",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Grok => LauncherCommand {
            subcommand: "grok",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::AntiGravity => LauncherCommand {
            subcommand: "agy",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Antigravity => LauncherCommand {
            subcommand: "antigravity",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::Amp => LauncherCommand {
            subcommand: "amp",
            extra_args: &[],
            max_default_concurrent: None,
        },
        AgentSoftware::CloudCodex => LauncherCommand {
            subcommand: "codex",
            extra_args: &["--cloud"],
            max_default_concurrent: None,
        },
        AgentSoftware::CloudCopilot => LauncherCommand {
            subcommand: "copilot",
            // See the local Copilot entry: pin to the provisioned version.
            extra_args: &["--cloud", "--no-auto-update"],
            max_default_concurrent: None,
        },
        AgentSoftware::CloudCursor => LauncherCommand {
            subcommand: "cursor",
            extra_args: &["--cloud"],
            max_default_concurrent: None,
        },
        AgentSoftware::CloudJules => LauncherCommand {
            subcommand: "gemini",
            extra_args: &["--cloud"],
            max_default_concurrent: None,
        },
        AgentSoftware::Acp => {
            anyhow::bail!(
                "ah review launches direct foreground agents; --agent acp is not supported here"
            );
        }
    };
    Ok(launcher)
}

/// A review run's id: its run directory's name.
///
/// Every site that needs the id derives it here, so the banner, the report
/// store, the coordinator branch and the notification cannot disagree about what
/// a run is called.
fn review_run_id(run_dir: &Path) -> &str {
    run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("review")
}

/// The run's artifact coordinates as paths.
///
/// One list, used by both the `--verbose` banner and the stored report, so the
/// two cannot drift.
fn review_artifact_coordinate_paths(run_dir: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("run directory", run_dir.to_path_buf()),
        ("plan", run_dir.join("parallel-reviewers.json")),
        ("archived reports", run_dir.join("reports")),
        ("agent activity", run_dir.join("recording-daemon")),
    ]
}

/// Each reviewer's workspace, by reviewer name.
fn review_workspaces(plans: &[ParallelReviewerRun]) -> std::collections::BTreeMap<String, PathBuf> {
    plans
        .iter()
        .map(|plan| (plan.reviewer.clone(), plan.workspace.exec_path.clone()))
        .collect()
}

/// Agent Harbor's **own** verdict for each reviewer, plus that reviewer's own
/// words for the report.
///
/// The outcome is derived from two structured facts — the wrapper's exit code
/// and the machine-readable report's `verdict` / `blocking_issues` — and never
/// from the reviewer's prose. That is what makes the counts in
/// `session.finished` honestly `Trust::Substrate`.
///
/// A reviewer with no status file did not run to completion (the phase was
/// interrupted, or a pane never launched), which is `Cancelled` rather than
/// `Failed`: reporting a failure for work that never happened is the stale
/// information this channel exists to remove.
fn review_worker_verdicts(plans: &[ParallelReviewerRun]) -> Vec<WorkerVerdict> {
    plans
        .iter()
        .map(|plan| {
            let exit_code = fs::read_to_string(&plan.status_file)
                .ok()
                .and_then(|raw| raw.trim().parse::<i32>().ok());
            let report = read_review_report(&plan.output_file).ok();
            let outcome = match (exit_code, report.as_ref()) {
                (None, _) => TerminalOutcome::Cancelled,
                (Some(0), Some(report)) if report.is_passing() => TerminalOutcome::Succeeded,
                _ => TerminalOutcome::Failed,
            };
            let mut verdict = WorkerVerdict::new(plan.reviewer.clone(), outcome);
            // Harvested from inside the workspace, while it still exists. After
            // teardown this file is gone and only the copy in the report store
            // remains — which is the whole reason it is copied here rather than
            // referenced by path.
            verdict.narrative = harvest_narrative(&plan.output_file);
            verdict
        })
        .collect()
}

/// The artifact paths `--verbose` prints, and that `ah session report
/// --artifacts` records.
///
/// These are debugging coordinates, not the advertised interface. Each one is
/// the directory or file that *is* the thing, never a glob: a glob is where the
/// previous banner went wrong, because `ah-review-*.json` was correct only for
/// the in-place working-copy mode and silently empty in every other.
fn review_artifact_coordinates(
    run_dir: &Path,
    execution: ReviewExecution,
) -> Vec<(&'static str, String)> {
    let mut coordinates: Vec<(&'static str, String)> = review_artifact_coordinate_paths(run_dir)
        .into_iter()
        .map(|(label, path)| (label, path.display().to_string()))
        .collect();
    if execution.concurrent_sessions > 1 && review_uses_multiplexer(std::io::stdout().is_terminal())
    {
        coordinates.push((
            "live panes",
            format!(
                "tmux{} capture-pane -p -t ah-review-{}",
                std::env::var("AH_TMUX_SOCKET")
                    .map(|socket| format!(" -L {socket}"))
                    .unwrap_or_default(),
                review_run_id(run_dir),
            ),
        ));
    }
    coordinates
}

fn review_run_dir(common: &ReviewCommonArgs, repo_root: &Path) -> PathBuf {
    // A detached child is pinned to the directory its launcher already created,
    // registered a session for, and printed the id of. Minting a fresh UUID here
    // would make that id name nothing, which for a detached run — reachable only
    // by its id — is the worst outcome available.
    if let Some(pinned) = crate::review_detach::detached_child_run_dir() {
        return pinned;
    }
    match &common.output_dir {
        Some(path) if path.is_absolute() => path.clone(),
        Some(path) => repo_root.join(path),
        None => repo_root
            .join("target")
            .join("ah-review")
            .join(uuid::Uuid::new_v4().to_string()),
    }
}

fn read_review_report(path: &Path) -> anyhow::Result<ReviewReport> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("failed to read review report {}", path.display()))?;
    serde_json::from_str(&content)
        .with_context(|| format!("failed to parse review report {}", path.display()))
}

fn format_command_for_display(args: &[String]) -> String {
    let mut rendered = String::from("ah");
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&display_arg(arg));
    }
    rendered
}

fn display_arg(arg: &str) -> String {
    if arg
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | '=' | ':'))
    {
        arg.to_string()
    } else {
        format!("{arg:?}")
    }
}

async fn prepare_review_workspace(
    common: &ReviewCommonArgs,
    repo_root: &Path,
    run_dir: &Path,
    reviewer: &str,
    working_copy: WorkingCopyMode,
) -> anyhow::Result<PreparedReviewWorkspace> {
    if matches!(working_copy, WorkingCopyMode::InPlace) {
        let base_commit = read_workspace_head(repo_root);
        return Ok(PreparedReviewWorkspace {
            exec_path: repo_root.to_path_buf(),
            cleanup_token: None,
            working_copy: WorkingCopyMode::InPlace.as_str().to_string(),
            provider: "none".to_string(),
            task_branch: None,
            base_commit,
        });
    }

    if uses_remote_review_sandbox(common) {
        let base_commit = read_workspace_head(repo_root);
        return Ok(PreparedReviewWorkspace {
            exec_path: repo_root.to_path_buf(),
            cleanup_token: None,
            working_copy: working_copy.as_str().to_string(),
            provider: format!("remote-{}", review_launcher_sandbox_type(common)),
            task_branch: None,
            base_commit,
        });
    }

    let task_id = format!(
        "ah-review-{}-{}",
        reviewer,
        uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect::<String>()
    );
    let mut command = review_run_ah_command(run_dir)?;
    command
        .args(["branch", "create", "--json"])
        .env("AH_BRANCH_EPHEMERAL_OWNER", "1")
        .arg("--cwd")
        .arg(repo_root)
        .arg("--working-copy")
        .arg(working_copy.as_str())
        .arg("--task-id")
        .arg(&task_id);
    if common.fs_snapshots != crate::tui::FsSnapshotsType::Auto {
        command.arg("--fs-snapshots").arg(common.fs_snapshots.as_config_str());
    }

    let output = command
        .output()
        .await
        .with_context(|| format!("failed to prepare isolated workspace for {reviewer}"))?;
    if !output.status.success() {
        anyhow::bail!(
            "failed to prepare isolated workspace for {reviewer}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let stdout = String::from_utf8(output.stdout)
        .with_context(|| format!("workspace prepare output for {reviewer} was not UTF-8"))?;
    let prepared: WorkspacePrepareOutput = serde_json::from_str(&stdout)
        .with_context(|| format!("workspace prepare output for {reviewer} was not valid JSON"))?;
    // Issue E: a freshly-prepared isolated workspace must match its base
    // commit's tree exactly. Previously this path also called
    // `sync_dirty_worktree_into_prepared_workspace` to mirror the parent's
    // tracked working-copy diff into the reviewer worktree, but that
    // contradicted the workspace-isolation contract from
    // `docs/contributors/Designing-Automated-Tests.md` §"Workspace Isolation
    // Tests" — every reviewer's `git diff HEAD` would silently include the
    // parent's pending edits, making reviewer-authored changes impossible to
    // attribute. The sync helper has been removed entirely.
    let base_commit = read_workspace_head(&prepared.exec_path);
    Ok(PreparedReviewWorkspace {
        exec_path: prepared.exec_path,
        cleanup_token: prepared.cleanup_token,
        working_copy: prepared.working_copy,
        provider: prepared.provider,
        task_branch: prepared.task_branch,
        base_commit,
    })
}

/// Read `git rev-parse HEAD` from a workspace, returning `None` if the call
/// fails (not a git checkout, missing binary, etc.). Used to record the base
/// commit a reviewer's branch will be diffed against.
fn read_workspace_head(workspace: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if head.is_empty() { None } else { Some(head) }
}

fn build_review_multiplexer(
    multiplexer: Option<&ReviewMultiplexer>,
) -> anyhow::Result<Box<dyn Multiplexer + Send + Sync>> {
    let mux_type = if let Some(mux_type) = multiplexer.and_then(ReviewMultiplexer::to_core_type) {
        mux_type
    } else {
        let terminal_envs = ah_mux::detection::detect_terminal_environments();
        match ah_tui_multiplexer::determine_multiplexer_choice(&terminal_envs) {
            ah_tui_multiplexer::MultiplexerChoice::InSupportedMultiplexer(mux_type) => mux_type,
            ah_tui_multiplexer::MultiplexerChoice::InSupportedTerminal
            | ah_tui_multiplexer::MultiplexerChoice::UnsupportedEnvironment => {
                ah_domain_types::MultiplexerType::Tmux
            }
        }
    };
    ah_tui_multiplexer::build_multiplexer(mux_type)
        .map_err(|error| anyhow::anyhow!("failed to create review multiplexer: {error}"))
}

fn launch_parallel_review_panes(
    mux: &(dyn Multiplexer + Send + Sync),
    run_dir: &Path,
    repo_root: &Path,
    plans: &[ParallelReviewerRun],
) -> anyhow::Result<()> {
    let Some(first) = plans.first() else {
        return Ok(());
    };
    let title = review_window_title(run_dir);
    let window_id = mux
        .open_window(&WindowOptions {
            title: Some(&title),
            cwd: Some(repo_root),
            profile: None,
            init_command: Some(&first.command),
            focus: true,
            env: None,
        })
        .with_context(|| format!("failed to open review multiplexer window via {}", mux.id()))?;
    let mut split_source = mux
        .list_panes(&window_id)
        .ok()
        .and_then(|panes| panes.into_iter().next())
        .unwrap_or_else(|| window_id.clone());

    println!(
        "Launched {} reviewer in {} window {}: {}",
        first.reviewer,
        mux.id(),
        window_id,
        first.workspace.exec_path.display()
    );

    for plan in plans.iter().skip(1) {
        let pane = mux
            .split_pane(
                Some(&window_id),
                Some(&split_source),
                SplitDirection::Auto,
                Some(50),
                &CommandOptions {
                    cwd: Some(repo_root),
                    env: None,
                },
                Some(&plan.command),
            )
            .with_context(|| format!("failed to launch {} reviewer pane", plan.reviewer))?;
        println!(
            "Launched {} reviewer in {} pane {}: {}",
            plan.reviewer,
            mux.id(),
            pane,
            plan.workspace.exec_path.display()
        );
        split_source = pane;

        // Rebalance after EVERY split, not just once at the end.
        //
        // Each split halves the pane it splits, and the new pane becomes the
        // next split's source, so the available space halves geometrically:
        // with a plain 80x24 tmux window the *fifth* pane already fails with
        // "no space for new pane", and even a 400x300 window runs out at the
        // ninth. A nine-reviewer run therefore aborted before any reviewer
        // started. Rebalancing between splits keeps every pane the same size,
        // which is what makes the reviewer count independent of the window
        // geometry — measured on tmux 3.6a, split-then-rebalance reaches 13
        // panes even in an 80x24 window, where split-only manages 4.
        //
        // A failure here is not fatal: the panes exist and the reviewer is
        // already running, so a cramped layout beats aborting the run.
        if let Err(err) = mux.balance_panes(&window_id) {
            tracing::warn!(
                "failed to rebalance reviewer panes in {} window {} after \
                 launching {}: {err}",
                mux.id(),
                window_id,
                plan.reviewer
            );
        }
    }
    // Final rebalance, kept so that backends whose `balance_panes` is a no-op
    // during incremental layout still get one pass, and so the window is tidy
    // if the loop above skipped a rebalance after a warning.
    // For backends that already lay panes out automatically this is a no-op.
    if plans.len() > 1 {
        if let Err(err) = mux.balance_panes(&window_id) {
            tracing::warn!(
                "failed to rebalance reviewer panes in {} window {}: {err}",
                mux.id(),
                window_id
            );
        }
    }
    println!(
        "Parallel review manifest: {}",
        run_dir.join("parallel-reviewers.json").display()
    );
    Ok(())
}

/// Told, per reviewer, the instant that reviewer's agent process exits.
///
/// ## Why this exists rather than a batch at the end
///
/// A reviewer's child session row used to go terminal only when the whole run
/// did — one batched write for every child, immediately before the parent
/// published. That was not laziness: the vocabulary had no value for "this
/// agent has exited and its workspace clone is still on disk", so a per-exit
/// write would have had to say either `running` (false about the agent) or
/// `completed` (false about the clone). Milestone M3 added
/// `SessionStatus::Finished` for exactly that cell, and this is what carries
/// it from the three places a reviewer can finish to the one place that writes
/// the row.
///
/// `ah review` runs its reviewers three different ways — sequentially into
/// this process's stdio, concurrently into per-reviewer log files, and in
/// multiplexer panes polled through their status files — and "as soon as its
/// agent exits" has to hold on all three. A `Copy` handle passed down is what
/// makes adding a fourth runner a thing that cannot silently skip the
/// transition: the parameter has to be threaded, and an unused one is a
/// warning.
///
/// A `None` registrar (a dry run, or a database that would not open) makes
/// every call a no-op, so the runners do not branch on it.
#[derive(Clone, Copy, Default)]
struct ReviewerExitObserver<'a> {
    sessions: Option<&'a crate::review_session::ReviewRunSessions>,
    /// Where the schema gate's retries are recorded, so the run's report can
    /// state them.
    ///
    /// Carried here rather than threaded separately for the reason the session
    /// handle is: there are three reviewer runners and a fourth would otherwise
    /// be able to silently skip the accounting, which is the failure M3 built
    /// this observer to prevent for the exit transition.
    attempts: Option<&'a ReviewAttemptLedger>,
}

impl<'a> ReviewerExitObserver<'a> {
    fn new(
        sessions: Option<&'a crate::review_session::ReviewRunSessions>,
        attempts: Option<&'a ReviewAttemptLedger>,
    ) -> Self {
        Self { sessions, attempts }
    }

    /// One reviewer's agent has exited. Its work has ended; its resources have
    /// not been released, and will not be until the run tears down.
    async fn work_ended(&self, reviewer: &str) {
        if let Some(sessions) = self.sessions {
            sessions.reviewer_work_ended(reviewer).await;
        }
    }

    /// The accounting argument [`run_reviewer_schema_gate_recording`] takes for
    /// one child.
    fn accounting_for<'b>(&self, reviewer: &'b str) -> Option<(&'b str, &'a ReviewAttemptLedger)> {
        self.attempts.map(|ledger| (reviewer, ledger))
    }
}

async fn wait_for_parallel_reviewers(
    plans: &[ParallelReviewerRun],
    exits: ReviewerExitObserver<'_>,
) -> anyhow::Result<()> {
    let mut completed = BTreeSet::new();
    let mut failures = Vec::new();
    while completed.len() < plans.len() {
        for plan in plans {
            if completed.contains(&plan.reviewer) || !plan.status_file.exists() {
                continue;
            }
            let status_text = match fs::read_to_string(&plan.status_file) {
                Ok(status_text) => status_text,
                Err(error) => {
                    failures.push(format!(
                        "{} reviewer status could not be read from {}: {error}",
                        plan.reviewer,
                        plan.status_file.display()
                    ));
                    completed.insert(plan.reviewer.clone());
                    // The file exists (checked above) and could not be read.
                    // The reviewer has still stopped, so its row must say so
                    // rather than claim to be running for the rest of time.
                    exits.work_ended(&plan.reviewer).await;
                    continue;
                }
            };
            let status_code = status_text.trim().parse::<i32>().unwrap_or(1);
            completed.insert(plan.reviewer.clone());
            // The status file exists and has been read, so this reviewer's
            // agent is gone. Its row says so now, without waiting for the
            // siblings this loop is still polling.
            exits.work_ended(&plan.reviewer).await;

            if status_code != 0 {
                failures.push(format!(
                    "{} reviewer exited with status {} (workspace {}, status {})",
                    plan.reviewer,
                    status_code,
                    plan.workspace.exec_path.display(),
                    plan.status_file.display()
                ));
                continue;
            }

            // Gate-then-nudge for the parallel/tmux path. The recorded
            // launcher exits once its review-specific child wrapper accepts a
            // stable report and cleans up the no-record agent descendants.
            // The driver below re-launches `ah <agent>` against the same
            // workspace + prompt-file with the nudge text appended, which is
            // the simpler scope-C strategy preferred over converting the
            // reviewer to a long-lived ACP session.
            let mut driver = LocalReviewerGateDriver::new(LocalReviewerGateDriverParams {
                reviewer: plan.reviewer.clone(),
                output_file: plan.output_file.clone(),
                original_prompt_file: plan.prompt_file.clone(),
                launcher_args: plan.args.clone(),
                cwd: plan.workspace.exec_path.clone(),
                base_commit: plan.workspace.base_commit.clone(),
                remote_patch_file: plan.remote_patch_file.clone(),
                agent: plan.agent,
                recording_env: plan.recording_env.clone(),
            });
            let gate = match run_reviewer_schema_gate_recording(
                &plan.output_file,
                &mut driver,
                exits.accounting_for(&plan.reviewer),
            )
            .await
            {
                Ok(gate) => gate,
                Err(error) => {
                    failures.push(format!(
                        "{} reviewer gate driver failed: {error:#}",
                        plan.reviewer
                    ));
                    continue;
                }
            };
            if let ReviewerGateOutcome::InfrastructureFailure { last_error } = gate.outcome {
                failures.push(format!(
                    "{} reviewer exhausted nudge budget ({} retries) without producing a valid report at {}: {last_error}",
                    plan.reviewer,
                    REVIEWER_NUDGE_BUDGET,
                    plan.output_file.display()
                ));
                continue;
            }
            let report = match read_review_report(&plan.output_file) {
                Ok(report) => report,
                Err(error) => {
                    failures.push(format!(
                        "{} reviewer did not produce a valid report at {}: {error:#}",
                        plan.reviewer,
                        plan.output_file.display()
                    ));
                    continue;
                }
            };
            if let Err(error) = validate_review_report(&plan.reviewer, &report) {
                failures.push(format!(
                    "{} reviewer report rejected: {error}",
                    plan.reviewer
                ));
                continue;
            }
            if let Err(error) = validate_or_apply_reviewer_fix_artifacts(
                &plan.reviewer,
                &plan.workspace.exec_path,
                plan.workspace.base_commit.as_deref(),
                plan.remote_patch_file.as_deref(),
                &report,
            ) {
                failures.push(format!(
                    "{} reviewer report rejected: {error}",
                    plan.reviewer
                ));
                continue;
            }
            println!(
                "{} reviewer verdict: {} ({})",
                plan.reviewer,
                report.verdict.as_deref().unwrap_or("missing"),
                plan.output_file.display()
            );
            if !report.is_passing() {
                failures.push(format!(
                    "{} reviewer failed: {} blocking issue(s), report {}",
                    plan.reviewer,
                    report.blocking_issues.len(),
                    plan.output_file.display()
                ));
            }
        }
        if completed.len() < plans.len() {
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", failures.join("\n"));
    }
}

async fn run_parallel_review_phase_until_done_or_interrupted<F>(phase: F) -> anyhow::Result<()>
where
    F: Future<Output = anyhow::Result<()>>,
{
    let mut shutdown_signals = ReviewerShutdownSignals::new()
        .context("failed to listen for parallel reviewer shutdown signals")?;
    tokio::pin!(phase);
    tokio::select! {
        result = &mut phase => result,
        interrupt = shutdown_signals.wait() => {
            let signal_name = match interrupt {
                Ok(signal_name) => signal_name,
                Err(err) => {
                    tracing::debug!(error = %err, "failed to listen for parallel reviewer interrupt");
                    "unknown shutdown signal"
                }
            };
            Err(ParallelReviewInterrupted { signal_name }.into())
        }
    }
}

#[derive(Debug)]
struct ParallelReviewInterrupted {
    signal_name: &'static str,
}

impl std::fmt::Display for ParallelReviewInterrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "parallel reviewers interrupted by {}", self.signal_name)
    }
}

impl std::error::Error for ParallelReviewInterrupted {}

/// Where a directly-launched reviewer's console output goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReviewerConsole {
    /// Inherit this process's stdio, so the reviewer streams to the terminal.
    Inherit,
    /// Redirect to `<run_dir>/ah-review-<reviewer>.log`.
    ///
    /// Used when reviewers run without a multiplexer: several at once inheriting
    /// one stdout interleave into an unreadable transcript, and a supervising
    /// agent wants the coordinator's own output to stay short.
    LogFile,
}

/// Run one prepared reviewer as a child of this process.
///
/// Shared by the sequential and concurrent drivers so the failure handling,
/// gate-then-nudge relaunch, and report validation cannot drift apart.
async fn run_one_reviewer_directly(
    plan: &ParallelReviewerRun,
    console: ReviewerConsole,
    exits: ReviewerExitObserver<'_>,
) -> anyhow::Result<()> {
    println!("\n--- {} reviewer ---", plan.reviewer);
    println!("{}", format_command_for_display(&plan.args));

    let executable = review_launcher_executable(&plan.recording_env)
        .context("failed to resolve review launcher ah binary")?;
    let mut command = Command::from(crate::agent_launchers::owned_ah_command(&executable));
    command.args(&plan.args).current_dir(&plan.workspace.exec_path);
    match console {
        ReviewerConsole::Inherit => {
            command
                .stdin(Stdio::inherit())
                .stdout(Stdio::inherit())
                .stderr(Stdio::inherit());
        }
        ReviewerConsole::LogFile => {
            // Several reviewers inheriting one stdout interleave into an
            // unreadable transcript, so give each its own file next to its
            // status file. stdin is closed rather than inherited: nothing is
            // there to answer a prompt, and inheriting it lets a reviewer that
            // asks block forever.
            let log_path = reviewer_console_log_path(plan);
            let log = std::fs::File::create(&log_path)
                .with_context(|| format!("failed to create reviewer log {}", log_path.display()))?;
            let errors = log.try_clone().with_context(|| {
                format!(
                    "failed to duplicate reviewer log handle {}",
                    log_path.display()
                )
            })?;
            command
                .stdin(Stdio::null())
                .stdout(Stdio::from(log))
                .stderr(Stdio::from(errors));
        }
    }
    apply_review_recording_daemon_reviewer_env(&mut command, plan.agent, &plan.recording_env);
    let status = run_reviewer_process_with_cancellation_policy(
        &mut command,
        &plan.reviewer,
        &plan.recording_env,
        reviewer_cancellation_policy_for_plan(plan),
    )
    .await?;
    let status_code = status.status_code();
    fs::write(&plan.status_file, format!("{status_code}\n"))
        .with_context(|| format!("failed to write status file {}", plan.status_file.display()))?;

    if !status.success() {
        let can_validate_stopped_remote_report =
            status.session_termination_status().is_some() && plan.output_file.exists();
        if !can_validate_stopped_remote_report {
            anyhow::bail!(
                "{} reviewer exited with status {}",
                plan.reviewer,
                status.display_code()
            );
        }
        tracing::warn!(
            reviewer = %plan.reviewer,
            status = %status.display_code(),
            report = %plan.output_file.display(),
            "remote reviewer launcher exited non-zero after session termination; validating collected report without nudging"
        );
    }

    // Gate-then-nudge: relaunch the reviewer with a follow-up prompt
    // up to REVIEWER_NUDGE_BUDGET times when (a) the report fails to
    // read, (b) the report fails the schema validator, or (c) the
    // reviewer reported fixes but never committed them. The driver
    // reuses `plan.args` (the same `ah <agent>` invocation) so the
    // relaunch sees the same sandbox, VM/devcontainer, home-isolation,
    // and filesystem snapshot settings as the initial launch.
    if status.session_termination_status().is_none() {
        let mut driver = LocalReviewerGateDriver::new(LocalReviewerGateDriverParams {
            reviewer: plan.reviewer.clone(),
            output_file: plan.output_file.clone(),
            original_prompt_file: plan.prompt_file.clone(),
            launcher_args: plan.args.clone(),
            cwd: plan.workspace.exec_path.clone(),
            base_commit: plan.workspace.base_commit.clone(),
            remote_patch_file: plan.remote_patch_file.clone(),
            agent: plan.agent,
            recording_env: plan.recording_env.clone(),
        });
        let gate = run_reviewer_schema_gate_recording(
            &plan.output_file,
            &mut driver,
            exits.accounting_for(&plan.reviewer),
        )
        .await?;
        if let ReviewerGateOutcome::InfrastructureFailure { last_error } = gate.outcome {
            anyhow::bail!(
                "{} reviewer exhausted nudge budget ({} retries) without producing a valid report at {}: {last_error}",
                plan.reviewer,
                REVIEWER_NUDGE_BUDGET,
                plan.output_file.display()
            );
        }
    }
    let report = read_review_report(&plan.output_file).with_context(|| {
        format!(
            "{} reviewer did not produce a valid report at {}",
            plan.reviewer,
            plan.output_file.display()
        )
    })?;
    validate_review_report(&plan.reviewer, &report)?;
    validate_or_apply_reviewer_fix_artifacts(
        &plan.reviewer,
        &plan.workspace.exec_path,
        plan.workspace.base_commit.as_deref(),
        plan.remote_patch_file.as_deref(),
        &report,
    )?;
    println!(
        "{} reviewer verdict: {} ({})",
        plan.reviewer,
        report.verdict.as_deref().unwrap_or("missing"),
        plan.output_file.display()
    );
    if !report.is_passing() {
        anyhow::bail!(
            "{} reviewer failed: {} blocking issue(s), report {}",
            plan.reviewer,
            report.blocking_issues.len(),
            plan.output_file.display()
        );
    }
    Ok(())
}

/// Environment variable Agent Harbor exports into the shells it spawns for
/// agents, modelled on Nix's `IN_NIX_SHELL`.
///
/// Its presence means "an agent, not a person, is at this shell", so commands
/// can drop interface affordances that only a watching human benefits from.
pub(crate) const IN_AGENT_SHELL_ENV: &str = "IN_AGENT_SHELL";

/// Explicit override for the reviewer multiplexer decision. Truthy skips the
/// multiplexer, falsy forces it, unset falls through to detection.
pub(crate) const AH_REVIEW_NO_MUX_ENV: &str = "AH_REVIEW_NO_MUX";

/// Whether reviewer panes should be laid out in a terminal multiplexer.
///
/// Panes exist to be watched. With nothing attached to a terminal they cost a
/// tmux server, a geometry that must accommodate every reviewer, and — worst for
/// a supervising agent — they keep a dead reviewer looking alive, because the
/// pane and its process tree outlive the work.
///
/// Precedence, most specific first:
///
/// 1. `AH_REVIEW_NO_MUX` — explicit, and can force panes back on.
/// 2. `IN_AGENT_SHELL` — an AH-spawned agent shell; no human is watching.
/// 3. stdout being a terminal.
///
/// `stdout` rather than stdin: a run launched with redirected input but a live
/// terminal is still being watched, while one whose stdout is a pipe or a file
/// is not.
pub(crate) fn review_uses_multiplexer(stdout_is_terminal: bool) -> bool {
    if let Some(raw) = std::env::var_os(AH_REVIEW_NO_MUX_ENV) {
        return !env_flag_is_truthy(&raw.to_string_lossy());
    }
    if std::env::var_os(IN_AGENT_SHELL_ENV).is_some() {
        return false;
    }
    stdout_is_terminal
}

/// Truthiness for the override, accepting the spellings an operator or a script
/// is likely to use. An unrecognised value is treated as truthy, since setting
/// the variable at all expresses intent — except for the explicit negatives.
fn env_flag_is_truthy(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "" | "0" | "false" | "no" | "off"
    )
}

/// Where a reviewer's console output lands when it is not inherited.
///
/// Next to the status file the coordinator already advertises, so one directory
/// holds the plan, the logs, the statuses and the reports.
fn reviewer_console_log_path(plan: &ParallelReviewerRun) -> PathBuf {
    plan.status_file.with_extension("log")
}

/// Reviewers, up to `concurrency` at a time, as direct children with their
/// output in per-reviewer log files.
///
/// This is the no-multiplexer path. Panes exist to be watched; when nothing is
/// attached to a terminal they are overhead that also makes the run harder to
/// supervise, because a pane keeps a dead reviewer looking alive.
async fn run_prepared_reviewers_concurrently(
    plans: &[ParallelReviewerRun],
    concurrency: usize,
    exits: ReviewerExitObserver<'_>,
) -> anyhow::Result<()> {
    let concurrency = concurrency.max(1);
    let mut failures = Vec::new();

    // Chunked, matching the multiplexer path's semantics so switching drivers
    // does not change how many reviewers run at once.
    for chunk in plans.chunks(concurrency) {
        let mut running = Vec::new();
        for plan in chunk {
            println!(
                "  {} -> {}",
                plan.reviewer,
                reviewer_console_log_path(plan).display()
            );
            running.push(async move {
                (
                    plan.reviewer.clone(),
                    run_one_reviewer_directly(plan, ReviewerConsole::LogFile, exits).await,
                )
            });
        }
        // Every reviewer in the chunk is awaited even if an earlier one failed:
        // abandoning the rest would leave their children running with nothing
        // collecting their status files.
        for (reviewer, result) in futures_util::future::join_all(running).await {
            // Per reviewer, as each one's process is reaped, and before the
            // chunk's other results are even inspected.
            exits.work_ended(&reviewer).await;
            if let Err(error) = result {
                failures.push(format!("{reviewer}: {error:#}"));
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", failures.join("\n"))
    }
}

/// Reviewers, sequentially, streaming to this process's stdio.
async fn run_prepared_reviewers_directly(
    plans: &[ParallelReviewerRun],
    exits: ReviewerExitObserver<'_>,
) -> anyhow::Result<()> {
    for plan in plans {
        let result = run_one_reviewer_directly(plan, ReviewerConsole::Inherit, exits).await;
        // Before the `?`, so a reviewer that FAILED still reports that its
        // work ended. The error is what stops the loop; it is not a reason to
        // leave the row claiming to run, and this is the arm a sequential run
        // takes when the first of three reviewers dies.
        exits.work_ended(&plan.reviewer).await;
        result?;
    }
    Ok(())
}

#[derive(Debug)]
enum ReviewerProcessStatus {
    Exited(ExitStatus),
    ExitedAfterSessionTermination {
        exit_status: ExitStatus,
        session_status: SessionStatus,
    },
}

impl ReviewerProcessStatus {
    fn success(&self) -> bool {
        match self {
            Self::Exited(status) => status.success(),
            Self::ExitedAfterSessionTermination { exit_status, .. } => exit_status.success(),
        }
    }

    fn status_code(&self) -> i32 {
        match self {
            Self::Exited(status) => status.code().unwrap_or(1),
            Self::ExitedAfterSessionTermination { exit_status, .. } => {
                exit_status.code().unwrap_or(1)
            }
        }
    }

    fn display_code(&self) -> String {
        match self {
            Self::Exited(status) => {
                status.code().map_or_else(|| "signal".to_string(), |code| code.to_string())
            }
            Self::ExitedAfterSessionTermination { exit_status, .. } => {
                exit_status.code().map_or_else(|| "signal".to_string(), |code| code.to_string())
            }
        }
    }

    fn session_termination_status(&self) -> Option<&SessionStatus> {
        match self {
            Self::Exited(_) => None,
            Self::ExitedAfterSessionTermination { session_status, .. } => Some(session_status),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewerCancellationPolicy {
    TerminateProcessTree,
    AwaitProcessExit,
}

async fn run_reviewer_process(
    command: &mut Command,
    reviewer: &str,
    recording_env: &[(OsString, OsString)],
) -> anyhow::Result<ReviewerProcessStatus> {
    run_reviewer_process_with_cancellation_policy(
        command,
        reviewer,
        recording_env,
        ReviewerCancellationPolicy::TerminateProcessTree,
    )
    .await
}

async fn run_reviewer_process_with_cancellation_policy(
    command: &mut Command,
    reviewer: &str,
    recording_env: &[(OsString, OsString)],
    cancellation_policy: ReviewerCancellationPolicy,
) -> anyhow::Result<ReviewerProcessStatus> {
    let mut shutdown_signals = ReviewerShutdownSignals::new()
        .with_context(|| format!("failed to listen for {reviewer} reviewer shutdown signals"))?;
    configure_reviewer_process_group(command);
    configure_reviewer_stdio(command);
    let mut child = command
        .spawn()
        .with_context(|| format!("failed to launch {reviewer} reviewer"))?;
    #[cfg(unix)]
    let process_group_id = child.id().map(|pid| pid as libc::pid_t);
    let output_tasks = pipe_reviewer_output(&mut child, reviewer);
    let mut cancellation_monitor = ReviewCancellationMonitor::from_recording_env(
        reviewer.to_string(),
        recording_env,
        Duration::from_secs(1),
    );

    let status = tokio::select! {
        status = child.wait() => {
            status.with_context(|| format!("failed to wait for {reviewer} reviewer"))?
        }
        status = cancellation_monitor.wait_for_cancelled() => {
            match cancellation_policy {
                ReviewerCancellationPolicy::TerminateProcessTree => {
                    #[cfg(unix)]
                    terminate_reviewer_child(&mut child, process_group_id).await;
                    #[cfg(not(unix))]
                    terminate_reviewer_child(&mut child).await;
                    await_reviewer_output(output_tasks).await;
                    anyhow::bail!(
                        "{reviewer} reviewer cancelled through review session status {}",
                        status
                    );
                }
                ReviewerCancellationPolicy::AwaitProcessExit => {
                    let exit_status = child.wait()
                        .await
                        .with_context(|| format!("failed to wait for {reviewer} reviewer after session status {status}"))?;
                    await_reviewer_output(output_tasks).await;
                    #[cfg(unix)]
                    cleanup_reviewer_process_group_after_exit(process_group_id).await;
                    return Ok(ReviewerProcessStatus::ExitedAfterSessionTermination {
                        exit_status,
                        session_status: status,
                    });
                }
            }
        }
        interrupt = shutdown_signals.wait() => {
            let signal_name = match interrupt {
                Ok(signal_name) => signal_name,
                Err(err) => {
                    tracing::debug!(reviewer, error = %err, "failed to listen for reviewer interrupt");
                    "unknown shutdown signal"
                }
            };
            #[cfg(unix)]
            cleanup_reviewer_process_group_after_exit(process_group_id).await;
            await_reviewer_output(output_tasks).await;
            anyhow::bail!("{reviewer} reviewer interrupted by {signal_name}");
        }
    };
    await_reviewer_output(output_tasks).await;
    #[cfg(unix)]
    cleanup_reviewer_process_group_after_exit(process_group_id).await;
    Ok(ReviewerProcessStatus::Exited(status))
}

#[derive(Debug)]
struct ReviewCancellationMonitor {
    reviewer: String,
    rest_base_url: Option<String>,
    poll_interval: Duration,
}

impl ReviewCancellationMonitor {
    fn from_recording_env(
        reviewer: String,
        recording_env: &[(OsString, OsString)],
        poll_interval: Duration,
    ) -> Self {
        Self {
            reviewer,
            rest_base_url: review_recording_rest_base_url(recording_env),
            poll_interval,
        }
    }

    async fn wait_for_cancelled(&mut self) -> SessionStatus {
        let Some(rest_base_url) = self.rest_base_url.clone() else {
            std::future::pending::<()>().await;
            unreachable!("pending future returned");
        };
        let client = match RestClient::from_url(&rest_base_url, AuthConfig::default()) {
            Ok(client) => client,
            Err(err) => {
                tracing::debug!(
                    reviewer = %self.reviewer,
                    rest_base_url,
                    error = %err,
                    "review cancellation monitor disabled: invalid REST base URL"
                );
                std::future::pending::<()>().await;
                unreachable!("pending future returned");
            }
        };
        let prompt = review_recording_task_prompt(&self.reviewer);
        loop {
            match review_session_status_for_prompt(&client, &prompt).await {
                Ok(Some(status)) if review_status_requests_process_termination(&status) => {
                    return status;
                }
                Ok(_) => {}
                Err(err) => {
                    tracing::debug!(
                        reviewer = %self.reviewer,
                        error = %err,
                        "review cancellation monitor poll failed"
                    );
                }
            }
            tokio::time::sleep(self.poll_interval).await;
        }
    }
}

fn review_recording_rest_base_url(recording_env: &[(OsString, OsString)]) -> Option<String> {
    let pid_file_path = recording_env
        .iter()
        .find(|(key, _)| key == OsStr::new("AH_DAEMON_PID_FILE"))
        .map(|(_, value)| PathBuf::from(value))?;
    let pid_file = crate::daemon::read_pid_file_opt(&pid_file_path).ok().flatten()?;
    let rest = pid_file.rest?;
    if rest.host.trim().is_empty() || rest.port == 0 {
        return None;
    }
    Some(format!("http://{}:{}", rest.host, rest.port))
}

async fn review_session_status_for_prompt(
    client: &RestClient,
    prompt: &str,
) -> anyhow::Result<Option<SessionStatus>> {
    let filters = FilterQuery {
        per_page: Some(100),
        ..FilterQuery::default()
    };
    let sessions = client
        .list_sessions(Some(&filters))
        .await
        .with_context(|| format!("list review sessions from {}", client.base_url()))?;
    Ok(review_session_status_for_prompt_from_sessions(
        sessions.items.iter(),
        prompt,
    ))
}

fn review_session_status_for_prompt_from_sessions<'a>(
    sessions: impl IntoIterator<Item = &'a Session>,
    prompt: &str,
) -> Option<SessionStatus> {
    sessions
        .into_iter()
        .filter(|session| session.task.prompt == prompt)
        .max_by_key(|session| session.started_at)
        .map(|session| session.status.clone())
}

fn review_status_requests_process_termination(status: &SessionStatus) -> bool {
    matches!(status, SessionStatus::Cancelled | SessionStatus::Stopped)
}

async fn terminate_reviewer_child(
    child: &mut tokio::process::Child,
    #[cfg(unix)] process_group_id: Option<libc::pid_t>,
) {
    #[cfg(unix)]
    {
        terminate_reviewer_process_group_members(process_group_id.unwrap_or_default()).await;
    }

    #[cfg(not(unix))]
    {
        let _ = child.kill().await;
    }

    let _ = child.wait().await;
}

#[cfg(unix)]
struct ReviewerShutdownSignals {
    sigint: tokio::signal::unix::Signal,
    sigterm: tokio::signal::unix::Signal,
    sighup: tokio::signal::unix::Signal,
}

#[cfg(unix)]
impl ReviewerShutdownSignals {
    fn new() -> std::io::Result<Self> {
        Ok(Self {
            sigint: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
            sigterm: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
            sighup: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?,
        })
    }

    async fn wait(&mut self) -> std::io::Result<&'static str> {
        tokio::select! {
            _ = self.sigint.recv() => Ok("SIGINT"),
            _ = self.sigterm.recv() => Ok("SIGTERM"),
            _ = self.sighup.recv() => Ok("SIGHUP"),
        }
    }
}

#[cfg(not(unix))]
struct ReviewerShutdownSignals;

#[cfg(not(unix))]
impl ReviewerShutdownSignals {
    fn new() -> std::io::Result<Self> {
        Ok(Self)
    }

    async fn wait(&mut self) -> std::io::Result<&'static str> {
        tokio::signal::ctrl_c().await?;
        Ok("SIGINT")
    }
}

fn configure_reviewer_stdio(command: &mut Command) {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
}

fn pipe_reviewer_output(child: &mut tokio::process::Child, reviewer: &str) -> Vec<JoinHandle<()>> {
    let mut tasks = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        tasks.push(spawn_reviewer_output_copy(
            stdout,
            reviewer.to_string(),
            ReviewerOutputStream::Stdout,
        ));
    }
    if let Some(stderr) = child.stderr.take() {
        tasks.push(spawn_reviewer_output_copy(
            stderr,
            reviewer.to_string(),
            ReviewerOutputStream::Stderr,
        ));
    }
    tasks
}

enum ReviewerOutputStream {
    Stdout,
    Stderr,
}

fn spawn_reviewer_output_copy<R>(
    mut reader: R,
    reviewer: String,
    stream: ReviewerOutputStream,
) -> JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let result = match stream {
            ReviewerOutputStream::Stdout => {
                let mut stdout = tokio::io::stdout();
                let copy = tokio::io::copy(&mut reader, &mut stdout).await;
                let flush = stdout.flush().await;
                copy.and(flush)
            }
            ReviewerOutputStream::Stderr => {
                let mut stderr = tokio::io::stderr();
                let copy = tokio::io::copy(&mut reader, &mut stderr).await;
                let flush = stderr.flush().await;
                copy.and(flush)
            }
        };
        if let Err(err) = result {
            tracing::debug!(reviewer, error = %err, "failed to forward reviewer output");
        }
    })
}

async fn await_reviewer_output(tasks: Vec<JoinHandle<()>>) {
    for task in tasks {
        if let Err(err) = task.await {
            tracing::debug!(error = %err, "reviewer output forwarding task failed");
        }
    }
}

#[cfg(unix)]
fn configure_reviewer_process_group(command: &mut Command) {
    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_reviewer_process_group(_command: &mut Command) {}

#[cfg(unix)]
async fn cleanup_reviewer_process_group_after_exit(process_group_id: Option<libc::pid_t>) {
    let Some(pgid) = process_group_id else {
        return;
    };
    terminate_reviewer_process_group_members(pgid).await;
}

#[cfg(unix)]
async fn terminate_reviewer_process_group_members(pgid: libc::pid_t) {
    if pgid <= 0 || !reviewer_process_group_exists(pgid) {
        return;
    }

    signal_reviewer_process_group(pgid, libc::SIGTERM);
    wait_for_reviewer_process_group_exit(
        pgid,
        Duration::from_secs(REVIEWER_PROCESS_TERM_GRACE_SECONDS),
    )
    .await;

    if reviewer_process_group_exists(pgid) {
        signal_reviewer_process_group(pgid, libc::SIGKILL);
        wait_for_reviewer_process_group_exit(
            pgid,
            Duration::from_secs(REVIEWER_PROCESS_TERM_GRACE_SECONDS),
        )
        .await;
    }
}

#[cfg(unix)]
async fn wait_for_reviewer_process_group_exit(pgid: libc::pid_t, grace: Duration) {
    let deadline = Instant::now() + grace;
    while reviewer_process_group_exists(pgid) {
        if Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(unix)]
fn signal_reviewer_process_group(pgid: libc::pid_t, signal: libc::c_int) {
    if pgid <= 0 {
        return;
    }
    let rc = unsafe { libc::kill(-pgid, signal) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if !matches!(err.raw_os_error(), Some(libc::ESRCH)) {
            tracing::debug!(
                pgid,
                signal,
                "failed to signal timed-out reviewer process group: {err}"
            );
        }
    }
}

#[cfg(unix)]
fn reviewer_process_group_exists(pgid: libc::pid_t) -> bool {
    if pgid <= 0 {
        return false;
    }
    let rc = unsafe { libc::kill(-pgid, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    !matches!(err.raw_os_error(), Some(libc::ESRCH))
}

fn archive_review_reports(plans: &[ParallelReviewerRun]) -> anyhow::Result<()> {
    for plan in plans {
        if plan.output_file == plan.archived_output_file || !plan.output_file.exists() {
            continue;
        }
        if let Some(parent) = plan.archived_output_file.parent() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create report archive dir {}", parent.display())
            })?;
        }
        let report = fs::read(&plan.output_file).with_context(|| {
            format!(
                "failed to read review report {}",
                plan.output_file.display()
            )
        })?;
        let archived_report = enrich_archived_review_report(&report, plan)?;
        write_owner_only_file(&plan.archived_output_file, &archived_report).with_context(|| {
            format!(
                "failed to archive review report {} to {}",
                plan.output_file.display(),
                plan.archived_output_file.display()
            )
        })?;
    }
    Ok(())
}

fn enrich_archived_review_report(
    report: &[u8],
    plan: &ParallelReviewerRun,
) -> anyhow::Result<Vec<u8>> {
    let Ok(mut value) = serde_json::from_slice::<Value>(report) else {
        return Ok(report.to_vec());
    };
    let Some(object) = value.as_object_mut() else {
        return Ok(report.to_vec());
    };

    let mut changed = false;
    if let Some(task_branch) = non_empty(plan.workspace.task_branch.as_deref()) {
        changed |= set_json_string_if_missing_or_null(object, "branch", task_branch);
    }
    if json_field_missing_or_null(object, "commit") {
        if let Some(head_commit) = read_workspace_head(&plan.workspace.exec_path) {
            changed |= set_json_string_if_missing_or_null(object, "commit", &head_commit);
        }
    }
    if let Some(base_commit) = non_empty(plan.workspace.base_commit.as_deref()) {
        changed |= set_json_string_if_missing_or_null(object, "baseCommit", base_commit);
    }

    if changed {
        serde_json::to_vec_pretty(&value).context("failed to serialize enriched review report")
    } else {
        Ok(report.to_vec())
    }
}

fn set_json_string_if_missing_or_null(
    object: &mut serde_json::Map<String, Value>,
    key: &str,
    value: &str,
) -> bool {
    if !json_field_missing_or_null(object, key) {
        return false;
    }
    object.insert(key.to_string(), Value::String(value.to_string()));
    true
}

fn json_field_missing_or_null(object: &serde_json::Map<String, Value>, key: &str) -> bool {
    object.get(key).is_none_or(Value::is_null)
}

fn non_empty(value: Option<&str>) -> Option<&str> {
    value.and_then(|value| {
        let value = value.trim();
        if value.is_empty() { None } else { Some(value) }
    })
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewWorkspaceCleanupTarget {
    /// The reviewer the workspace was allocated for.
    pub reviewer: String,
    /// Where the workspace was prepared.
    #[serde(alias = "workspace")]
    pub exec_path: PathBuf,
    /// The provider token that releases it, when a provider allocated it.
    pub cleanup_token: Option<String>,
    /// The git branch the reviewer works on inside it.
    pub task_branch: Option<String>,
    /// Snapshot HEAD recorded at workspace-prepare time. Optional for
    /// backward compatibility with manifests written before Issue C.
    #[serde(default)]
    pub base_commit: Option<String>,
    /// Where this reviewer's launcher records its exit status. Its existence is
    /// the run's own statement that this sub-session has stopped, which is what
    /// [`review_run_lifetime`] reads. Optional because manifests written before
    /// the lifetime rule do not carry it; the path is then derived from the run
    /// directory, which is where every run has always put it.
    #[serde(default)]
    pub status_file: Option<PathBuf>,
}

// ---------------------------------------------------------------------------
// Reviewer branch collection
// (`issues/2026-09-28-ah-review-never-collects-reviewer-branches-from-isolated-workspaces.org`)
//
// An isolated reviewer workspace may be a materialised COPY of the repository
// with its OWN `.git` — a ZFS/btrfs clone or an AgentHarborFS branch — and
// `prepare_task_branch_in_workspace` creates the reviewer's task branch *there*.
// The caller's repository has never seen those commits, so the coordinator
// merge below fails with `fatal: bad revision` and teardown then destroys the
// clone with the fixes inside it. That is not hypothetical: a real security fix
// was lost this way and survived only because it was extracted by hand with
// `git format-patch` before the clone was destroyed.
//
// In `worktree` mode the omission is invisible, because a `git worktree` shares
// the parent's object store and the branch is simply already present. Cow
// overlays present the same interface over a separate object store, so the same
// code silently stops working.
//
// `ah-lib/loops/review-isolation.ts` -> `collectReviewerBranches` is the
// reference implementation; this is the same step for the Rust loop body, with
// the same two deliberate properties (see `collect_reviewer_branches`).
// ---------------------------------------------------------------------------

/// One reviewer's collectable work: the workspace it ran in, and the branch its
/// commits have to arrive on in the caller's repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerBranchToCollect {
    /// The reviewer's role name, for the failure an operator reads.
    pub reviewer: String,
    /// Where the reviewer actually worked. May be a separate git object store.
    pub exec_path: PathBuf,
    /// The branch the reviewer committed on, or `None` for an execution mode
    /// that never had one of its own (in-place, remote sandbox).
    pub task_branch: Option<String>,
}

impl ReviewerBranchToCollect {
    /// The branch to collect onto, or `None` when this reviewer has nothing
    /// branch-shaped to collect.
    fn collectable_branch(&self) -> Option<&str> {
        self.task_branch.as_deref().map(str::trim).filter(|branch| !branch.is_empty())
    }
}

/// Why one reviewer's work could not be brought into the caller's repository.
///
/// Carries `exec_path` because it is the only thing that makes the failure
/// recoverable by hand: the commits are still in that workspace until something
/// destroys it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewCollectionFailure {
    /// Which reviewer's work is still only in its workspace.
    pub reviewer: String,
    /// The workspace holding the only copy.
    pub exec_path: PathBuf,
    /// What git said.
    pub detail: String,
}

/// What collection achieved, per reviewer.
///
/// A failure for one reviewer must not abort the others — five reviewers'
/// fixes are not worth discarding over the sixth's unreachable workspace — but
/// it must be *recorded*, because a warning in a log nobody reads is how the
/// original loss stayed quiet. [`ReviewCollectionReport::failure_detail`] is
/// what the run's error and its `session.finished` event are built from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReviewCollectionReport {
    /// Reviewers whose branch is now in the caller's repository.
    pub collected: Vec<String>,
    /// Reviewers whose work is still only in their workspace.
    pub failures: Vec<ReviewCollectionFailure>,
}

impl ReviewCollectionReport {
    /// Whether any reviewer's work was left behind.
    #[must_use]
    pub fn failed(&self) -> bool {
        !self.failures.is_empty()
    }

    /// One operator-facing message naming every reviewer that was left behind
    /// and the workspace its commits are still in.
    #[must_use]
    pub fn failure_detail(&self) -> Option<String> {
        if self.failures.is_empty() {
            return None;
        }
        Some(
            self.failures
                .iter()
                .map(|failure| {
                    format!(
                        "{}'s branch was not collected from {}: {}",
                        failure.reviewer,
                        failure.exec_path.display(),
                        failure.detail
                    )
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }
}

/// Bring every reviewer's commits into the caller's repository as its task
/// branch, before anything can destroy the workspace holding them.
///
/// The narrowest git call that can do it: it creates `refs/heads/<task_branch>`
/// at the reviewer's HEAD and merges nothing. The coordinator merge still owns
/// merging.
///
/// Two deliberate properties, both inherited from `collectReviewerBranches`:
///
/// * A reviewer that committed **nothing** is still collected — it fetches its
///   own base commit, so its branch exists and merges as a no-op. Omitting it
///   would make "this reviewer found nothing to fix" and "this reviewer's fetch
///   failed" the same observation.
/// * A failure for one reviewer does not abort the others. It is recorded in
///   the returned report, which the run folds into its terminal state, so a
///   lost fix fails the run instead of being warned about in a log.
///
/// A reviewer whose workspace shares the caller's object store (`worktree`
/// mode) is already collected the moment it commits, so the fetch is skipped
/// when the caller's branch already points at the workspace's HEAD. That skip
/// is an identity check, never a "did it commit anything?" check — the latter is
/// the property above.
pub fn collect_reviewer_branches(
    repo_root: &Path,
    reviewers: &[ReviewerBranchToCollect],
) -> ReviewCollectionReport {
    let mut report = ReviewCollectionReport::default();
    for reviewer in reviewers {
        let Some(branch) = reviewer.collectable_branch() else {
            continue;
        };
        match collect_one_reviewer_branch(repo_root, &reviewer.exec_path, branch) {
            Ok(()) => report.collected.push(reviewer.reviewer.clone()),
            Err(detail) => report.failures.push(ReviewCollectionFailure {
                reviewer: reviewer.reviewer.clone(),
                exec_path: reviewer.exec_path.clone(),
                detail,
            }),
        }
    }
    report
}

/// Collect one reviewer's branch. `Err` carries what to tell the operator.
fn collect_one_reviewer_branch(
    repo_root: &Path,
    exec_path: &Path,
    branch: &str,
) -> Result<(), String> {
    if same_git_checkout(repo_root, exec_path) {
        // In-place review: the reviewer committed into the caller's own
        // checkout, so there is nothing to move and a fetch from oneself into a
        // checked-out branch would be refused.
        return Ok(());
    }
    let workspace_head = read_workspace_head(exec_path).ok_or_else(|| {
        format!(
            "could not read HEAD in {}; the workspace is gone or is not a git checkout, so \
             anything it committed cannot be recovered from here",
            exec_path.display()
        )
    })?;
    if collected_branch_tip(repo_root, branch).as_deref() == Some(workspace_head.as_str()) {
        // Shared object store (a `git worktree`): the branch in the caller's
        // repository *is* the reviewer's HEAD already.
        return Ok(());
    }

    let fetch = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["fetch", "--no-tags", "--force"])
        .arg(exec_path)
        .arg(format!("HEAD:refs/heads/{branch}"))
        .output()
        .map_err(|error| {
            format!(
                "failed to run git fetch {} HEAD:refs/heads/{branch}: {error}",
                exec_path.display()
            )
        })?;
    if !fetch.status.success() {
        return Err(format!(
            "git fetch {} HEAD:refs/heads/{branch} failed: {}",
            exec_path.display(),
            String::from_utf8_lossy(&fetch.stderr).trim()
        ));
    }
    Ok(())
}

/// The commit `refs/heads/<branch>` names in `repo_root`, or `None` when the
/// caller's repository has no such branch.
fn collected_branch_tip(repo_root: &Path, branch: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}^{{commit}}"))
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let tip = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if tip.is_empty() { None } else { Some(tip) }
}

/// Whether two paths are the same checkout. Compared through `canonicalize` so
/// a symlinked or `..`-bearing path is not mistaken for a separate workspace,
/// falling back to path equality when either path cannot be resolved.
fn same_git_checkout(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => left == right,
    }
}

impl From<&ReviewWorkspaceCleanupTarget> for ReviewerBranchToCollect {
    fn from(target: &ReviewWorkspaceCleanupTarget) -> Self {
        Self {
            reviewer: target.reviewer.clone(),
            exec_path: target.exec_path.clone(),
            task_branch: target.task_branch.clone(),
        }
    }
}

/// The reviewers whose branches a run has to collect, from its plans.
fn collection_targets_from_plans(plans: &[ParallelReviewerRun]) -> Vec<ReviewerBranchToCollect> {
    plans
        .iter()
        .map(|plan| ReviewerBranchToCollect {
            reviewer: plan.reviewer.clone(),
            exec_path: plan.workspace.exec_path.clone(),
            task_branch: plan.workspace.task_branch.clone(),
        })
        .collect()
}

/// The step that brings each reviewer's commits into the caller's repository.
pub const REVIEW_STEP_COLLECTION: &str = "collection";
/// The coordinator merge onto `ah-review/<run-id>`.
pub const REVIEW_STEP_MERGE: &str = "merge";
/// `--merge-policy`/`--push-policy` work that happens after the merge.
pub const REVIEW_STEP_POST_COMPLETION: &str = "post-completion";

/// The outcomes a review run owns itself, for
/// [`FinishedRun::with_run_steps`](ah_notification_routing::FinishedRun::with_run_steps).
///
/// Reviewer verdicts cannot see any of these. A reviewer that found a defect,
/// fixed it, ran its tests and committed reports `pass` honestly even when its
/// commit never left its workspace, which is how a run that lost its output
/// published `"succeeded: 2 reviewers, 2 passed, 0 failed"`
/// (`issues/2026-09-28-session-finished-reports-success-when-the-coordinator-merge-failed.org`).
/// Succeeding steps are recorded as well as failing ones, so the stored report
/// lists the whole set; only the ones that did not succeed reach the summary.
///
/// ## One derivation, reached two ways
///
/// This is now a **thin spelling** of [`ReviewRunProgress::run_steps`] rather
/// than a second implementation of it. `ah review` builds the ledger as it
/// goes, phase by phase, and the run's report is assembled from it; this
/// function is the three-boolean spelling for a caller that has the three
/// predicates and nothing else, and it fills the phases those predicates do not
/// name with their successful values. Keeping it as its own `vec![..]` would be
/// exactly the drift `specs/Auto-Daemonization.md` § "Implementation gap" item 3
/// is about: two implementations of one thing, which do not disagree on the
/// commit that adds the second one.
#[must_use]
pub fn review_run_owned_steps(
    collection_failed: bool,
    merge_failed: bool,
    post_completion_failed: bool,
) -> Vec<RunStep> {
    let mut progress = ReviewRunProgress::new();
    progress.resolve(ReviewPhase::Reviewers, ReviewPhaseState::Succeeded);
    progress.resolve_failed(ReviewPhase::Collection, collection_failed);
    progress.resolve_failed(ReviewPhase::Merge, merge_failed);
    progress.resolve_failed(ReviewPhase::PostCompletion, post_completion_failed);
    progress.resolve(ReviewPhase::Archive, ReviewPhaseState::Succeeded);
    progress.dispose(ReviewDisposition::Released);
    // `false`: a caller with three booleans has no way to say that the reviewer
    // phase failed for a reason no verdict carries, which is the only condition
    // under which that phase earns a step.
    progress.run_steps(false)
}

/// The reviewer phase: every reviewer launched, driven and adjudicated.
pub const REVIEW_STEP_REVIEWERS: &str = "reviewers";
/// Archiving each reviewer's report out of its workspace.
pub const REVIEW_STEP_ARCHIVE: &str = "archive";
/// The teardown: releasing every resource the run allocated.
pub const REVIEW_STEP_DISPOSITION: &str = "disposition";

// ---------------------------------------------------------------------------
// A run's phases, and the record a caller reads them from
// ---------------------------------------------------------------------------

/// Every phase of a review run, in the order a run passes through them.
///
/// ## Why this exists as a set rather than as three booleans
///
/// It existed as three booleans ([`review_run_owned_steps`]), and the
/// consequence was the defect
/// `milestones/2026-10-01-agentic-ux-improvements.milestones.org` M7 calls the
/// *status inversion*: a supervising agent read its run as finished while
/// `--loop smart` was resolving a reviewer conflict, and the report of
/// "finished" was wrong by the length of the resolution. A phase that nobody
/// wrote a boolean for was terminal **by omission** — the run's terminal state
/// was derived from the phases someone remembered, and the ones they did not
/// remember were silently treated as done.
///
/// A set fixes that structurally: a phase starts [`ReviewPhaseState::Pending`]
/// and the run is not finished while any phase is pending, so adding a phase
/// makes the run *less* finished rather than invisibly more.
///
/// The ordering of the variants is the run's own order, and
/// [`ReviewRunProgress::live_phase`] reports the first pending one, which is
/// what a reader is told while the run is going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ReviewPhase {
    /// Launching, driving and adjudicating every reviewer.
    Reviewers,
    /// Bringing each reviewer's commits into the caller's repository.
    Collection,
    /// The coordinator merge onto `ah-review/<run-id>` — including, on a
    /// `--loop smart` run, the agent resolution of a conflict between
    /// reviewers. This is the phase the measured inversion happened in.
    Merge,
    /// `--merge-policy` / `--push-policy` work after the merge.
    PostCompletion,
    /// Copying each reviewer's report out of its workspace before the
    /// workspace stops existing.
    Archive,
    /// Releasing every resource the run allocated.
    Disposition,
}

impl ReviewPhase {
    /// How many phases there are. The ledger is an array of this length indexed
    /// by [`Self::index`], so a variant added without extending [`Self::all`]
    /// stops compiling.
    pub const COUNT: usize = 6;

    /// Every phase, in run order.
    #[must_use]
    pub const fn all() -> [Self; Self::COUNT] {
        [
            Self::Reviewers,
            Self::Collection,
            Self::Merge,
            Self::PostCompletion,
            Self::Archive,
            Self::Disposition,
        ]
    }

    /// The phase's substrate-chosen name, which is what the report, the
    /// `session.finished` summary and `ah session show` all print.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reviewers => REVIEW_STEP_REVIEWERS,
            Self::Collection => REVIEW_STEP_COLLECTION,
            Self::Merge => REVIEW_STEP_MERGE,
            Self::PostCompletion => REVIEW_STEP_POST_COMPLETION,
            Self::Archive => REVIEW_STEP_ARCHIVE,
            Self::Disposition => REVIEW_STEP_DISPOSITION,
        }
    }

    /// What a reader is told while this phase is the live one.
    ///
    /// Phrased from the reader's position rather than the implementation's:
    /// "reviewers done, resolving conflicts" is the sentence M7's deliverable
    /// asks to be distinguishable from "finished", and a reader who is told
    /// only `merge` has to know what a coordinator merge is to get there.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Reviewers => "reviewers working",
            Self::Collection => "reviewers done, collecting their commits",
            Self::Merge => "reviewers done, resolving conflicts",
            Self::PostCompletion => "merged, applying the completion policy",
            Self::Archive => "archiving the reviewers' reports",
            Self::Disposition => "releasing the run's resources",
        }
    }

    /// This phase's slot in the ledger.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Reviewers => 0,
            Self::Collection => 1,
            Self::Merge => 2,
            Self::PostCompletion => 3,
            Self::Archive => 4,
            Self::Disposition => 5,
        }
    }
}

/// The reader-facing prose for a phase named by its string, for
/// [`crate::session_report`], which renders a phase it did not choose.
///
/// `None` for a phase this vocabulary does not know, so a report written by
/// some other unit renders its own phase name rather than being mislabelled.
#[must_use]
pub fn review_phase_description(phase: &str) -> Option<&'static str> {
    ReviewPhase::all()
        .into_iter()
        .find(|known| known.as_str() == phase)
        .map(ReviewPhase::description)
}

/// How one phase ended, or that it has not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewPhaseState {
    /// Not reached yet, or still going. The run is **not** finished.
    #[default]
    Pending,
    /// Did what it was asked.
    Succeeded,
    /// Ended without doing it. The run failed, whatever its workers said.
    Failed,
}

/// What became of the resources a run allocated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewDisposition {
    /// Everything went back.
    Released,
    /// Kept on purpose (`--keep-workspaces`), so they were promoted to
    /// persistent resource intents and are no longer this run's to reclaim.
    /// The parent is not orphaning them.
    Kept,
    /// Not released, and nobody asked for that. The parent session stays
    /// **non-terminal**, because its row is the only thing that names the
    /// closure a reconciler would have to reach.
    Held,
}

impl ReviewDisposition {
    /// The word the report carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Released => "released",
            Self::Kept => "kept",
            Self::Held => "held",
        }
    }
}

/// One validation turn the run spent on one child.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewNudgeAttempt {
    /// Which child the attempts targeted.
    pub child: String,
    /// Reads-and-validates, including the first one.
    pub attempts: usize,
    /// Nudges delivered: `attempts - 1`.
    pub nudges_sent: usize,
    /// The budget they were spent against.
    pub budget: usize,
}

impl ReviewNudgeAttempt {
    /// What is left of the budget. Saturating, because a budget that was
    /// somehow overspent must report `0` rather than panic in a report writer.
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.budget.saturating_sub(self.nudges_sent)
    }

    /// The projection both `ah session report` and `ah session show` read.
    #[must_use]
    pub fn to_report(&self) -> crate::session_report::ReportAttempts {
        crate::session_report::ReportAttempts {
            child: self.child.clone(),
            attempts: self.attempts,
            nudges_sent: self.nudges_sent,
            budget: self.budget,
            remaining: self.remaining(),
        }
    }
}

/// Where the reviewer runners record what the schema gate cost, so the run's
/// report can state it.
///
/// ## Why a shared ledger rather than a return value
///
/// The gate runs in three different runners — sequential, concurrent and
/// multiplexer panes — two of which are free functions that return
/// `anyhow::Result<()>` and whose error is the *only* thing the run sees today.
/// Threading a count back out of each would mean three different return types
/// and three call sites deciding how to merge them. A ledger passed down beside
/// [`ReviewerExitObserver`] (and carried *by* it) means one place records and
/// one place reads, which is the same argument M1 made for one parentage path.
///
/// Interior mutability because the observer is `Copy` and handed to each runner
/// by value.
#[derive(Default)]
pub struct ReviewAttemptLedger {
    attempts: std::sync::Mutex<Vec<ReviewNudgeAttempt>>,
}

impl ReviewAttemptLedger {
    /// Record what one child's schema gate cost.
    ///
    /// Replaces an earlier entry for the same child rather than appending, so a
    /// re-entered chunk reports what the gate last spent rather than a sum of
    /// two runs that never both happened.
    pub fn record(&self, child: &str, attempts: usize, nudges_sent: usize, budget: usize) {
        let Ok(mut known) = self.attempts.lock() else {
            return;
        };
        let entry = ReviewNudgeAttempt {
            child: child.to_string(),
            attempts,
            nudges_sent,
            budget,
        };
        match known.iter_mut().find(|existing| existing.child == child) {
            Some(existing) => *existing = entry,
            None => known.push(entry),
        }
    }

    /// Everything recorded so far, in the order the children were gated.
    #[must_use]
    pub fn snapshot(&self) -> Vec<ReviewNudgeAttempt> {
        self.attempts.lock().map(|known| known.clone()).unwrap_or_default()
    }

    /// The report projection of [`Self::snapshot`].
    #[must_use]
    pub fn report_attempts(&self) -> Vec<crate::session_report::ReportAttempts> {
        self.snapshot().iter().map(ReviewNudgeAttempt::to_report).collect()
    }
}

/// What a review run has resolved about itself: one state per
/// [`ReviewPhase`], plus the disposition of its resources.
///
/// ## The one derivation of "is this run finished"
///
/// [`Self::is_complete`] and [`Self::outcome`] are the only answers, and both
/// read the whole phase set. The run's session may not reach a terminal state
/// while [`Self::is_complete`] is false — enforced in
/// [`crate::review_session::ReviewRunSessions::finish_run_with_phases`], which
/// is the one method that writes the parent's status, for the same reason the
/// children ordering is enforced there rather than asked of each caller.
#[derive(Debug, Clone)]
pub struct ReviewRunProgress {
    states: [ReviewPhaseState; ReviewPhase::COUNT],
    disposition: Option<ReviewDisposition>,
}

impl Default for ReviewRunProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl ReviewRunProgress {
    /// A run that has resolved nothing: every phase pending.
    #[must_use]
    pub fn new() -> Self {
        Self {
            states: [ReviewPhaseState::Pending; ReviewPhase::COUNT],
            disposition: None,
        }
    }

    /// One phase's state.
    #[must_use]
    pub fn state(&self, phase: ReviewPhase) -> ReviewPhaseState {
        self.states[phase.index()]
    }

    /// Record how a phase ended.
    pub fn resolve(&mut self, phase: ReviewPhase, state: ReviewPhaseState) {
        self.states[phase.index()] = state;
    }

    /// Record a phase as succeeded or failed from the predicate the run already
    /// has.
    pub fn resolve_failed(&mut self, phase: ReviewPhase, failed: bool) {
        self.resolve(
            phase,
            if failed {
                ReviewPhaseState::Failed
            } else {
                ReviewPhaseState::Succeeded
            },
        );
    }

    /// What became of the run's resources, once the teardown has answered.
    pub fn dispose(&mut self, disposition: ReviewDisposition) {
        self.disposition = Some(disposition);
        // A teardown that could not release what it allocated is a phase that
        // failed, and the exit status already says so; `Held` is recorded
        // beside it rather than instead of it, so the report can state the
        // resource fact without the verdict having to carry it.
        self.resolve(
            ReviewPhase::Disposition,
            match disposition {
                ReviewDisposition::Released | ReviewDisposition::Kept => {
                    ReviewPhaseState::Succeeded
                }
                ReviewDisposition::Held => ReviewPhaseState::Failed,
            },
        );
    }

    /// The disposition, or `None` while the teardown has not answered.
    #[must_use]
    pub fn disposition(&self) -> Option<ReviewDisposition> {
        self.disposition
    }

    /// The first phase that has not resolved, which is the one a reader is told
    /// about while the run is going. `None` once every phase has.
    #[must_use]
    pub fn live_phase(&self) -> Option<ReviewPhase> {
        ReviewPhase::all()
            .into_iter()
            .find(|phase| self.state(*phase) == ReviewPhaseState::Pending)
    }

    /// Every phase that has not resolved, for the refusal message when a run
    /// tries to go terminal too early.
    #[must_use]
    pub fn pending_phases(&self) -> Vec<&'static str> {
        ReviewPhase::all()
            .into_iter()
            .filter(|phase| self.state(*phase) == ReviewPhaseState::Pending)
            .map(ReviewPhase::as_str)
            .collect()
    }

    /// Whether every phase has resolved. A run that is not complete is not
    /// finished, however its reviewers ended.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.live_phase().is_none()
    }

    /// The run's own outcome, from the whole phase set.
    ///
    /// A pending phase answers `None` rather than a verdict, because the
    /// question "how did this end" has no answer yet — returning `Succeeded`
    /// for a run that has not finished is precisely the inversion.
    #[must_use]
    pub fn outcome(&self) -> Option<TerminalOutcome> {
        if !self.is_complete() {
            return None;
        }
        Some(
            if ReviewPhase::all()
                .into_iter()
                .any(|phase| self.state(phase) == ReviewPhaseState::Failed)
            {
                TerminalOutcome::Failed
            } else {
                TerminalOutcome::Succeeded
            },
        )
    }

    /// The run-owned steps for
    /// [`FinishedRun::with_run_steps`](ah_notification_routing::FinishedRun::with_run_steps).
    ///
    /// The reviewer phase is emitted **only when its failure is not already in
    /// the workers' verdicts**, which `unexplained_reviewer_failure` decides.
    /// A reviewer that failed is already counted in
    /// `"3 reviewers, 2 passed, 1 failed"`, and naming the phase again would
    /// tell the reader nothing; a reviewer *phase* that failed with every
    /// verdict passing is the filed defect — a run that errored and published
    /// `succeeded` — and is exactly what [`RunStep`] exists for.
    ///
    /// A phase still pending contributes **no** step: see the arm below.
    #[must_use]
    pub fn run_steps(&self, unexplained_reviewer_failure: bool) -> Vec<RunStep> {
        ReviewPhase::all()
            .into_iter()
            .filter_map(|phase| {
                let state = self.state(phase);
                // The reviewer phase is the workers' own column of the
                // summary. It earns a step of its own only when it resolved in
                // a way no verdict explains, or when it has not resolved at
                // all.
                if phase == ReviewPhase::Reviewers
                    && state != ReviewPhaseState::Pending
                    && !unexplained_reviewer_failure
                {
                    return None;
                }
                match state {
                    ReviewPhaseState::Succeeded => Some(RunStep::succeeded(phase.as_str())),
                    ReviewPhaseState::Failed => Some(RunStep::failed(phase.as_str())),
                    // A phase that has not resolved is not a step that failed;
                    // it is a step with nothing to say yet, and `cancelled`
                    // would claim it was abandoned. What carries the
                    // non-terminality is [`Self::is_complete`] and
                    // [`Self::outcome`] answering `None`, which is the gate the
                    // parent's status is written behind.
                    ReviewPhaseState::Pending => None,
                }
            })
            .collect()
    }

    /// The progress a report carries, for
    /// [`crate::session_report::ReportProgress`].
    #[must_use]
    pub fn phase_name(&self) -> Option<&'static str> {
        self.live_phase().map(ReviewPhase::as_str)
    }
}

/// What teardown may do with one reviewer workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewTeardownDecision {
    /// The caller's repository already has everything this workspace holds, so
    /// releasing it loses nothing.
    Release,
    /// Releasing it now would destroy commits that exist nowhere else.
    Preserve {
        /// What would be lost, and how to collect it by hand.
        reason: String,
    },
}

/// Decide whether one reviewer's workspace may be destroyed.
///
/// Stated as an **invariant on the workspace** rather than as a flag set when
/// some other step failed. `run_prepared_reviewers` already forced
/// `--keep-workspaces` when the coordinator merge failed, commented "the
/// unmerged reviewer commits would otherwise be unrecoverable"; the ZFS clones
/// were destroyed anyway, and keying teardown on "did a later step fail?" is
/// why. The only question that decides whether releasing a workspace loses work
/// is whether the caller's repository already holds what that workspace holds.
///
/// Phrased this way it also pins the ordering [`collect_reviewer_branches`]
/// depends on: if collection were ever moved after teardown, every reviewer
/// that committed would take the `Preserve` branch and the run would say so,
/// instead of quietly destroying the commits.
#[must_use]
pub fn review_teardown_decision(
    repo_root: &Path,
    reviewer: &ReviewerBranchToCollect,
) -> ReviewTeardownDecision {
    let Some(branch) = reviewer.collectable_branch() else {
        // No branch of its own: in-place or a remote sandbox. Nothing here is
        // this workspace's only copy.
        return ReviewTeardownDecision::Release;
    };
    if same_git_checkout(repo_root, &reviewer.exec_path) {
        return ReviewTeardownDecision::Release;
    }
    let Some(workspace_head) = read_workspace_head(&reviewer.exec_path) else {
        // Unreadable: either already released or never a checkout. There is
        // nothing left to preserve, and refusing forever would leak the
        // substrate resources this path exists to reclaim.
        return ReviewTeardownDecision::Release;
    };
    // The question is whether this repository would lose a commit, so it is
    // asked of the commit and not of the ref. A workspace that was prepared and
    // never committed in — a run that failed during preparation, or was
    // interrupted before any reviewer wrote anything — sits at the base commit
    // the caller already has, and refusing to reclaim it would leak a ZFS clone
    // and its origin snapshot for no work at all.
    if repository_has_commit(repo_root, &workspace_head) {
        return ReviewTeardownDecision::Release;
    }
    ReviewTeardownDecision::Preserve {
        reason: format!(
            "{workspace_head} in {} is not in this repository, so releasing the workspace would \
             destroy it; collect it with \
             `git fetch --no-tags --force {} HEAD:refs/heads/{branch}` before cleaning up",
            reviewer.exec_path.display(),
            reviewer.exec_path.display(),
        ),
    }
}

/// Whether `repo_root`'s object store holds `commit`.
///
/// `git rev-parse --verify` is not enough: handed a full 40-hex id it echoes it
/// back without checking that the repository has the object, so the peeled
/// `^{commit}` form is what actually answers the question.
fn repository_has_commit(repo_root: &Path, commit: &str) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["cat-file", "-e"])
        .arg(format!("{commit}^{{commit}}"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// The lifetime rule: a sub-session's resources belong to the run
//
// `review_teardown_decision` above is an invariant keyed on CONTENT — "do not
// destroy a commit this repository does not have". It is a backstop, and it can
// only see work a reviewer has already committed. The rule below is keyed on
// TIME instead: a reviewer workspace is allocated by the run, for the run, and
// nothing may release it while the run is still going. A reviewer that has been
// working for forty minutes and has not committed yet is protected by this rule
// and by nothing else, because its workspace HEAD is still the base commit the
// caller already has — which the invariant reads, correctly, as "releasing this
// loses nothing".
//
// The two are therefore complementary and both hold. See the module tests and
// `crates/ah-cli/tests/review_workspace_lifetime.rs`.
// ---------------------------------------------------------------------------

/// The marker a live review run leaves in its run directory so that anything
/// else looking at that directory can tell the run apart from its leftovers.
///
/// A file in the run directory rather than a session row even though a review
/// run now **is** a session (`crate::review_session`): the question this answers
/// is "is the OS process that owns these workspaces still alive", which is not
/// what a session row records. A row says `running` for as long as nobody
/// updated it, including after the process holding the workspaces was killed —
/// and answering "live" for a dead owner is how a workspace becomes something
/// nothing ever reclaims.
///
/// The file holds `<pid>` optionally followed by the owner's process start time,
/// whitespace-separated. See [`write_review_run_owner_marker_for`].
///
/// The marker, its writer and its reader are [`crate::review_detach`]'s since
/// M4: the orphan protection is one implementation shared by every launching
/// command's detached launch rather than something each re-derives. These are
/// the review-side spellings of them, kept because the specification, the
/// cleanup commands and the workspace-lifetime cells all name them.
#[must_use]
pub fn review_run_owner_marker_path(run_dir: &Path) -> PathBuf {
    crate::review_detach::owner_marker_path(run_dir)
}

/// Record this process as the owner of `run_dir` for as long as it lives.
///
/// Written once, beside the manifest, before any reviewer is launched.
fn write_review_run_owner_marker(run_dir: &Path) -> anyhow::Result<()> {
    write_review_run_owner_marker_for_process(run_dir, std::process::id())
}

/// Record `pid` as the owner of `run_dir` for as long as that process lives.
///
/// The process start time is looked up and recorded with the pid so a recycled
/// pid cannot make a finished run look live forever — which would turn a safety
/// rule into a leak.
///
/// Taking a pid rather than always meaning "this process" is what makes a
/// **detached** run safe: the launcher exits immediately, so the owner is its
/// child, and `crate::review_detach` claims the run directory for that child
/// before it prints the run's id. See that module's docs for why the claim
/// happens there and not only in the child.
pub(crate) fn write_review_run_owner_marker_for_process(
    run_dir: &Path,
    pid: u32,
) -> anyhow::Result<()> {
    crate::review_detach::write_owner_marker_for_process(run_dir, pid)
}

/// Write the owner marker for an arbitrary process. Exposed so a test can build
/// the run directory of a live run, or of one whose pid has been recycled,
/// through the same writer production uses instead of a hand-rolled format.
///
/// A `None` start time still names the pid, and
/// [`review_run_lifetime`] then falls back to a liveness check alone.
pub fn write_review_run_owner_marker_for(
    run_dir: &Path,
    pid: u32,
    start_time: Option<u64>,
) -> anyhow::Result<()> {
    crate::review_detach::write_owner_marker_for(run_dir, pid, start_time)
}

/// Drop the owner marker once the run has finished with its resources. Purely
/// hygiene: a marker naming a dead process already reads as "not live", so a
/// run that is killed before it gets here does not strand anything.
pub(crate) fn remove_review_run_owner_marker(run_dir: &Path) {
    crate::review_detach::remove_owner_marker(run_dir)
}

/// Whether the process that owns `run_dir` is still running.
///
/// False for a run directory with no marker (every run written before the
/// lifetime rule, and every run that has finished), and false for a marker whose
/// pid is gone or has been recycled into a different process. Both defaults are
/// "not live" on purpose: the failure mode of guessing "live" is a workspace
/// nothing ever reclaims.
fn review_run_owner_is_alive(run_dir: &Path) -> bool {
    crate::review_detach::owner_marker_names_a_live_process(run_dir)
}

/// One reviewer's sub-session, as far as the lifetime rule is concerned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReviewerSubSession {
    /// The reviewer's role name, for the message an operator reads.
    pub reviewer: String,
    /// The file the reviewer's launcher writes its exit status into. Its
    /// presence means the sub-session has stopped.
    pub status_file: PathBuf,
}

/// Whether a review run's resources are still the reviewers' or already the
/// run's to release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewRunLifetime {
    /// The run is over. Nothing in it can still be writing to a workspace, so
    /// the workspaces may be released — subject to
    /// [`review_teardown_decision`], which is a separate question.
    Finished,
    /// The run is still going, so every workspace in it is in use. Releasing
    /// *any* of them is refused, including one whose own reviewer stopped an
    /// hour ago: the run still owns them, and a reviewer that has not committed
    /// yet has no other copy of its work.
    Running {
        /// The reviewers that have not recorded an exit status yet. May be empty
        /// when every reviewer has stopped but the run has not finished its own
        /// steps (collection, the coordinator merge) — the workspaces are the
        /// run's until it does.
        reviewers_still_going: Vec<String>,
    },
}

impl ReviewRunLifetime {
    /// What to tell an operator whose cleanup was refused.
    fn refusal(&self, run_dir: &Path) -> String {
        let Self::Running {
            reviewers_still_going,
        } = self
        else {
            return String::new();
        };
        let waiting = if reviewers_still_going.is_empty() {
            "its reviewers have all stopped but the run has not finished".to_string()
        } else {
            format!("still running: {}", reviewers_still_going.join(", "))
        };
        format!(
            "review run {} is still going ({waiting}); its reviewers' workspaces belong to that \
             run until it finishes. Let it finish, or interrupt it, and it will release them \
             itself; `ah review cleanup {}` reclaims whatever is left afterwards",
            run_dir.display(),
            run_dir.display(),
        )
    }
}

/// Decide whether `run_dir`'s reviewer workspaces may be released yet.
///
/// Asked of the run, never of one reviewer, because the resource being protected
/// is not only the workspace of the reviewer that is still going: releasing a
/// finished reviewer's clone tears down substrate its live peers may share (a
/// ZFS clone's origin snapshot) and deletes the branch the coordinator merge has
/// not run yet. So one live reviewer holds the whole run's resources.
///
/// The owner marker is the authority and the status files only refine the
/// message, which is what keeps this rule from becoming a leak: a run whose
/// process is gone is finished, whatever its reviewers managed to record.
#[must_use]
pub fn review_run_lifetime(run_dir: &Path, reviewers: &[ReviewerSubSession]) -> ReviewRunLifetime {
    if !review_run_owner_is_alive(run_dir) {
        return ReviewRunLifetime::Finished;
    }
    ReviewRunLifetime::Running {
        reviewers_still_going: reviewers
            .iter()
            .filter(|reviewer| !reviewer.status_file.exists())
            .map(|reviewer| reviewer.reviewer.clone())
            .collect(),
    }
}

/// Where a run records one reviewer's exit status. Mirrors
/// `build_prepared_review_plans`, so a manifest that predates `statusFile` still
/// resolves to the file its run has been writing all along.
fn review_reviewer_status_file(run_dir: &Path, reviewer: &str) -> PathBuf {
    run_dir.join(format!("ah-review-{reviewer}.status"))
}

fn review_sub_sessions(
    run_dir: &Path,
    targets: &[ReviewWorkspaceCleanupTarget],
) -> Vec<ReviewerSubSession> {
    targets
        .iter()
        .map(|target| ReviewerSubSession {
            reviewer: target.reviewer.clone(),
            status_file: target
                .status_file
                .clone()
                .unwrap_or_else(|| review_reviewer_status_file(run_dir, &target.reviewer)),
        })
        .collect()
}

fn review_cleanup_targets_from_plans(
    plans: &[ParallelReviewerRun],
) -> Vec<ReviewWorkspaceCleanupTarget> {
    plans
        .iter()
        .map(|plan| ReviewWorkspaceCleanupTarget {
            reviewer: plan.reviewer.clone(),
            exec_path: plan.workspace.exec_path.clone(),
            cleanup_token: plan.workspace.cleanup_token.clone(),
            task_branch: plan.workspace.task_branch.clone(),
            base_commit: plan.workspace.base_commit.clone(),
            status_file: Some(plan.status_file.clone()),
        })
        .collect()
}

/// Implementation of `ah review merge <RUN_DIR>` — runs the same coordinator
/// merge step as the end of `ah review codebase` / `ah review changes`, but
/// against an existing run directory. Useful when the previous run aborted
/// before the merge ran, or to retry after resolving conflicts.
/// `ah review milestone <ID> [FILE]`: run the integrity + completion gate for a
/// milestone and, on pass, close it (flip `:status:` to `completed`).
///
/// This delegates to the same `ah milestone complete` check-then-close logic so
/// the gate lives in exactly one place; `ah review` is the outer loop's single
/// close step (implement → review), never a hand-edit of `:status:`.
async fn review_milestone(args: ReviewMilestoneArgs) -> anyhow::Result<()> {
    let repo_root = git_repo_root()
        .unwrap_or_else(|_| std::env::current_dir().expect("cannot determine current directory"));
    println!(
        "Reviewing milestone {} (integrity + completion gate)...\n",
        args.id
    );
    crate::milestone::complete_milestone(
        &args.id,
        args.file.as_deref(),
        &repo_root,
        args.run_tests,
    )
    .await
    .map_err(|e| {
        // Make the "review did not pass, status unchanged" contract explicit.
        anyhow::anyhow!(
            "review of milestone {} did not pass; status left unchanged: {e}",
            args.id
        )
    })?;
    println!(
        "\nReview passed: milestone {} closed via the completion gate.",
        args.id
    );
    Ok(())
}

async fn merge_review_run(args: ReviewMergeArgs) -> anyhow::Result<()> {
    let repo_root = git_repo_root()?;
    let outcome = merge_review_branches_from_manifest(&repo_root, &args.run_dir).await?;
    match outcome {
        ReviewMergeOutcome::Success {
            branch,
            head_commit,
            merged,
            ..
        } => {
            println!(
                "Merged {} reviewer branch(es) into {branch}{}.",
                merged.len(),
                head_commit.as_deref().map(|c| format!(" (HEAD {c})")).unwrap_or_default()
            );
            Ok(())
        }
        ReviewMergeOutcome::NothingToMerge => {
            println!(
                "No reviewer branches recorded in {}; nothing to merge.",
                args.run_dir.display()
            );
            Ok(())
        }
        ReviewMergeOutcome::Conflict {
            branch,
            worktree,
            merged,
            conflicted_with,
            conflicts,
        } => {
            anyhow::bail!(
                "coordinator merge into {branch} stopped on conflict while merging {conflicted_with}: \
                 {} file(s) conflicting, {} branch(es) already merged. \
                 Resolve manually with `git -C {} status` then `git -C {} commit` to finish.",
                conflicts.len(),
                merged.len(),
                worktree.display(),
                worktree.display()
            );
        }
    }
}

async fn cleanup_review_run(args: ReviewCleanupArgs) -> anyhow::Result<()> {
    let repo_root = git_repo_root()?;
    let manifest_path = args.run_dir.join("parallel-reviewers.json");
    let content = fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read review manifest {}", manifest_path.display()))?;
    let targets: Vec<ReviewWorkspaceCleanupTarget> =
        serde_json::from_str(&content).with_context(|| {
            format!(
                "failed to parse review manifest {}",
                manifest_path.display()
            )
        })?;

    let lifetime =
        review_run_lifetime(&args.run_dir, &review_sub_sessions(&args.run_dir, &targets));
    cleanup_review_run_resources(
        &targets,
        &repo_root,
        &args.run_dir,
        &lifetime,
        false,
        args.dry_run,
    )
    .await
}

/// Sweep abandoned reviewer worktrees and branches from previous review runs.
///
/// This runs a two-phase sweep:
///
/// 1. For every direct child of `--root` that holds a `parallel-reviewers.json`
///    manifest, call the same cleanup path as `ah review cleanup <RUN_DIR>`.
///    Errors from individual manifests are collected and reported but do not
///    abort the sweep — a single broken manifest must not block cleanup of
///    every other orphan.
/// 2. Re-scan `git worktree list` for any worktree whose branch is prefixed
///    with `ah-review-` and is NOT referenced by any manifest we just
///    processed. These are runs whose manifest is missing, was never written,
///    or whose `ah agent workspace cleanup` failed in phase 1 (for example
///    because the original snapshot daemon is no longer reachable). For each
///    such worktree we force-remove the worktree and delete the branch.
///
/// The two-phase design exists because the manifest-driven path is the
/// canonical cleanup contract (it knows the snapshot provider, cleanup token,
/// and the exact filesystem layout), but historically — and any time an
/// `ah review` run is killed before it writes `parallel-reviewers.json` —
/// worktrees and branches survive on disk without a manifest. Phase 2 is the
/// belt-and-braces sweep for those orphans; it intentionally only touches
/// worktrees whose branch starts with `ah-review-` so it never disturbs
/// unrelated checkouts.
async fn cleanup_review_orphans(args: ReviewCleanupOrphansArgs) -> anyhow::Result<()> {
    let repo_root = git_repo_root()?;
    let root = args.root.unwrap_or_else(|| repo_root.join("target").join("ah-review"));
    cleanup_review_orphans_with_root(&root, &repo_root, args.dry_run).await
}

async fn cleanup_review_orphans_with_root(
    root: &Path,
    repo_root: &Path,
    dry_run: bool,
) -> anyhow::Result<()> {
    if !root.exists() {
        println!(
            "No review root to sweep: {} does not exist.",
            root.display()
        );
        return Ok(());
    }

    println!(
        "Sweeping orphan reviewer workspaces under {}{}",
        root.display(),
        if dry_run { " (dry-run)" } else { "" }
    );

    // Phase 1: process every manifest under `root`.
    //
    // `manifest_errors` collects hard manifest-level failures (unreadable
    // file, invalid JSON). Those are always surfaced because the user needs
    // to know their manifest is corrupted — phase 2 cannot recover the
    // information that was lost.
    //
    // `cleanup_errors` collects downstream failures from
    // `cleanup_review_run_resources` (e.g. `git branch -D` rejecting a
    // checked-out branch). These are commonly recovered by phase 2, so we
    // do not bail on them when the post-sweep state ends up clean.
    let mut manifest_errors: Vec<String> = Vec::new();
    let mut cleanup_errors: Vec<String> = Vec::new();
    // Run directories whose run is still going, collected so phase 2 can be
    // skipped: it force-deletes every `ah-review-*` worktree and branch it can
    // see, and it cannot tell which run they belong to.
    let mut live_runs: Vec<PathBuf> = Vec::new();

    let entries = fs::read_dir(root)
        .with_context(|| format!("failed to list review root {}", root.display()))?;
    let mut run_dirs: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_dir() && path.join("parallel-reviewers.json").is_file() {
                Some(path)
            } else {
                None
            }
        })
        .collect();
    run_dirs.sort();

    for run_dir in &run_dirs {
        let manifest_path = run_dir.join("parallel-reviewers.json");
        let content = match fs::read_to_string(&manifest_path) {
            Ok(content) => content,
            Err(err) => {
                manifest_errors.push(format!("failed to read {}: {err}", manifest_path.display()));
                continue;
            }
        };
        let targets: Vec<ReviewWorkspaceCleanupTarget> = match serde_json::from_str(&content) {
            Ok(targets) => targets,
            Err(err) => {
                manifest_errors.push(format!(
                    "failed to parse {}: {err}",
                    manifest_path.display()
                ));
                continue;
            }
        };

        // A run that is still going is not an orphan. Skipping it is not an
        // error, and it is not optional either: this sweep used to tear down the
        // ZFS clones of a review that was still running, because a live run's
        // manifest looks exactly like a dead one's.
        let lifetime = review_run_lifetime(run_dir, &review_sub_sessions(run_dir, &targets));
        if matches!(lifetime, ReviewRunLifetime::Running { .. }) {
            println!(
                "Skipping {}: {}",
                manifest_path.display(),
                lifetime.refusal(run_dir)
            );
            live_runs.push(run_dir.clone());
            continue;
        }

        println!(
            "Cleaning manifest {} ({} target(s))",
            manifest_path.display(),
            targets.len()
        );
        if let Err(err) =
            cleanup_review_run_resources(&targets, repo_root, run_dir, &lifetime, false, dry_run)
                .await
        {
            cleanup_errors.push(format!("{}: {err:#}", manifest_path.display()));
        }
    }

    // Phase 2: belt-and-braces sweep of every `ah-review-*` worktree AND
    // bare branch still on disk. After phase 1 ran the manifest-driven
    // cleanup for every manifest under `root`, anything still bearing the
    // `ah-review-` prefix is either: (a) a manifest target whose phase-1
    // teardown failed (e.g. snapshot daemon unreachable), (b) a worktree
    // whose manifest was never written or has since been deleted, or (c)
    // a branch left dangling by a prior cleanup that removed the worktree
    // but failed to delete the branch. All three are orphans for our
    // purposes; the sweep removes them with `git worktree remove --force`
    // followed by `git branch -D`. See the comment above
    // `cleanup_review_orphans` for the rationale.
    //
    // It is skipped entirely while any run under `root` is still going. Phase 2
    // matches on the `ah-review-` prefix alone, so it cannot tell a dead run's
    // leftovers from the worktree a live reviewer is working in, nor from the
    // branch a live run has just collected — and it removes both with
    // `--force`. A sweep that cannot distinguish them must not run.
    let worktrees = if live_runs.is_empty() {
        list_review_orphan_worktrees(repo_root).await?
    } else {
        println!(
            "Skipping the phase-2 `ah-review-*` sweep: {} run(s) under {} are still going, and \
             the sweep cannot tell their worktrees and branches from an orphan's.",
            live_runs.len(),
            root.display()
        );
        Vec::new()
    };

    let mut phase2_errors: Vec<String> = Vec::new();
    for entry in &worktrees {
        if dry_run {
            println!(
                "Would remove orphan reviewer worktree {} (branch {})",
                entry.path.display(),
                entry.branch
            );
            continue;
        }
        println!(
            "Removing orphan reviewer worktree {} (branch {})",
            entry.path.display(),
            entry.branch
        );
        if let Err(err) = remove_review_worktree_and_branch(repo_root, entry).await {
            phase2_errors.push(format!("{}: {err:#}", entry.path.display()));
        }
    }

    // Bare-branch sweep: branches with the `ah-review-` prefix whose worktree
    // is already gone (or never existed). These accumulate when a prior run's
    // worktree-remove succeeded but the branch-delete failed, or when a phase
    // 1 cleanup left behind a stranded branch.
    let bare_branches = if live_runs.is_empty() {
        list_review_orphan_bare_branches(repo_root).await?
    } else {
        Vec::new()
    };
    for branch in &bare_branches {
        if dry_run {
            println!("Would delete bare orphan review branch {branch}");
            continue;
        }
        println!("Deleting bare orphan review branch {branch}");
        if let Err(err) = delete_review_branch(repo_root, branch).await {
            phase2_errors.push(format!("branch {branch}: {err:#}"));
        }
    }

    if dry_run {
        // No actual mutations to verify; phase-1/phase-2 errors at this
        // point would all be "would-fail" projections that haven't been
        // re-validated. Surface unreadable/unparsable manifests but stay
        // quiet about would-be cleanup errors.
        if !manifest_errors.is_empty() {
            anyhow::bail!(
                "review orphan dry-run surfaced {} manifest issue(s):\n{}",
                manifest_errors.len(),
                manifest_errors.join("\n")
            );
        }
        println!(
            "Orphan sweep dry-run finished. Saw {} manifest(s); {} phase-2 worktree(s).",
            run_dirs.len(),
            worktrees.len()
        );
        return Ok(());
    }

    // Recompute the post-sweep state. Cleanup errors in phase 1 commonly
    // resolve themselves once phase 2 runs (e.g. `git branch -D` rejecting a
    // branch that is still checked out in a worktree that phase 2 removes).
    // We always surface manifest-level errors (unreadable/unparsable JSON)
    // because no later phase can recover them.
    let (residual_worktrees, residual_branches) = if live_runs.is_empty() {
        (
            list_review_orphan_worktrees(repo_root).await?,
            list_review_branches(repo_root).await?,
        )
    } else {
        // Nothing was swept, so nothing is residue: the worktrees and branches
        // still on disk belong to a run that is using them.
        (Vec::new(), Vec::new())
    };

    let has_residue = !residual_worktrees.is_empty() || !residual_branches.is_empty();
    if !manifest_errors.is_empty() || has_residue {
        let mut combined = manifest_errors;
        if has_residue {
            combined.extend(cleanup_errors);
            combined.extend(phase2_errors);
            for entry in &residual_worktrees {
                combined.push(format!(
                    "residual worktree: {} (branch {})",
                    entry.path.display(),
                    entry.branch
                ));
            }
            for branch in &residual_branches {
                combined.push(format!("residual branch: {branch}"));
            }
        }
        anyhow::bail!(
            "review orphan cleanup completed with {} issue(s):\n{}",
            combined.len(),
            combined.join("\n")
        );
    }

    println!(
        "Orphan sweep finished. Processed {} manifest(s); removed {} worktree(s) in phase 2.",
        run_dirs.len(),
        worktrees.len()
    );
    if !cleanup_errors.is_empty() || !phase2_errors.is_empty() {
        println!(
            "Note: {} non-fatal cleanup error(s) and {} phase-2 error(s) were recovered.",
            cleanup_errors.len(),
            phase2_errors.len()
        );
    }
    Ok(())
}

/// List branches prefixed with `ah-review-` that are NOT currently checked
/// out in any worktree. After phase 2 has removed the orphan worktrees, any
/// such surviving branches are bare leftovers from an earlier failed cleanup.
async fn list_review_orphan_bare_branches(repo_root: &Path) -> anyhow::Result<Vec<String>> {
    let worktree_output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .await
        .context("failed to run git worktree list --porcelain")?;
    if !worktree_output.status.success() {
        anyhow::bail!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&worktree_output.stderr).trim()
        );
    }
    let mut active_branches: BTreeSet<String> = BTreeSet::new();
    for line in String::from_utf8_lossy(&worktree_output.stdout).lines() {
        if let Some(rest) = line.strip_prefix("branch ") {
            active_branches.insert(rest.trim_start_matches("refs/heads/").to_string());
        }
    }

    let branches = list_review_branches(repo_root).await?;
    Ok(branches
        .into_iter()
        .filter(|branch| !active_branches.contains(branch))
        .collect())
}

async fn delete_review_branch(repo_root: &Path, branch: &str) -> anyhow::Result<()> {
    let exists = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["show-ref", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .status()
        .await
        .with_context(|| format!("failed to check review branch {branch}"))?;
    if !exists.success() {
        return Ok(());
    }
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "-D", branch])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("failed to delete review branch {branch}"))?;
    if !output.status.success() {
        anyhow::bail!(
            "git branch -D failed for {branch}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

async fn list_review_branches(repo_root: &Path) -> anyhow::Result<Vec<String>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "--format=%(refname:short)"])
        .output()
        .await
        .context("failed to list git branches")?;
    if !output.status.success() {
        anyhow::bail!(
            "git branch failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|line| line.starts_with("ah-review-"))
        .collect())
}

#[derive(Clone, Debug)]
struct ReviewOrphanWorktree {
    path: PathBuf,
    branch: String,
}

/// List every git worktree whose branch starts with `ah-review-`. Used by
/// phase 2 of the orphan sweep — after phase 1 has driven the per-manifest
/// cleanup, anything still listed here is an orphan to be torn down. The
/// function intentionally has no filter parameter: phase 2 must catch
/// worktrees whose manifest is missing as well as worktrees whose manifest
/// just failed phase-1 teardown.
async fn list_review_orphan_worktrees(
    repo_root: &Path,
) -> anyhow::Result<Vec<ReviewOrphanWorktree>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "list", "--porcelain"])
        .output()
        .await
        .context("failed to run git worktree list --porcelain")?;
    if !output.status.success() {
        anyhow::bail!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut current_path: Option<PathBuf> = None;
    let mut current_branch: Option<String> = None;
    let mut orphans = Vec::new();

    let mut commit_entry = |path: &mut Option<PathBuf>, branch: &mut Option<String>| {
        if let (Some(path), Some(branch)) = (path.take(), branch.take()) {
            if branch.starts_with("ah-review-") {
                orphans.push(ReviewOrphanWorktree { path, branch });
            }
        } else {
            // Entries without a branch (detached HEAD) are ignored.
            *path = None;
            *branch = None;
        }
    };

    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("worktree ") {
            commit_entry(&mut current_path, &mut current_branch);
            current_path = Some(PathBuf::from(rest));
        } else if let Some(rest) = line.strip_prefix("branch ") {
            current_branch = Some(rest.trim_start_matches("refs/heads/").to_string());
        } else if line.is_empty() {
            commit_entry(&mut current_path, &mut current_branch);
        }
    }
    commit_entry(&mut current_path, &mut current_branch);

    Ok(orphans)
}

async fn remove_review_worktree_and_branch(
    repo_root: &Path,
    entry: &ReviewOrphanWorktree,
) -> anyhow::Result<()> {
    let remove = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(&entry.path)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| {
            format!(
                "failed to run git worktree remove for {}",
                entry.path.display()
            )
        })?;
    if !remove.status.success() {
        let stderr = String::from_utf8_lossy(&remove.stderr);
        // If git no longer recognises the worktree, fall through to branch
        // deletion — the worktree directory may already be gone.
        if !stderr.contains("is not a working tree") && !stderr.contains("No such file") {
            anyhow::bail!(
                "git worktree remove failed for {}: {}",
                entry.path.display(),
                stderr.trim()
            );
        }
    }

    let exists = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["show-ref", "--verify", "--quiet"])
        .arg(format!("refs/heads/{}", entry.branch))
        .status()
        .await
        .with_context(|| format!("failed to check review branch {}", entry.branch))?;
    if !exists.success() {
        return Ok(());
    }

    let delete = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["branch", "-D", &entry.branch])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .with_context(|| format!("failed to delete review branch {}", entry.branch))?;
    if !delete.status.success() {
        anyhow::bail!(
            "git branch -D failed for {}: {}",
            entry.branch,
            String::from_utf8_lossy(&delete.stderr).trim()
        );
    }
    Ok(())
}

/// Release one review run's resources: the reviewers' panes and then their
/// workspaces, in that order.
///
/// `lifetime` is how the caller knows it is allowed to do this at all. The run
/// itself passes [`ReviewRunLifetime::Finished`] because its reviewer phase has
/// returned; `ah review cleanup` and `ah review cleanup-orphans` have to *ask*
/// with [`review_run_lifetime`], because the run they are pointed at may still
/// be going — and until this gate existed, `cleanup-orphans` would happily
/// destroy a live run's ZFS clones out from under its reviewers.
pub async fn cleanup_review_run_resources(
    targets: &[ReviewWorkspaceCleanupTarget],
    repo_root: &Path,
    run_dir: &Path,
    lifetime: &ReviewRunLifetime,
    keep_workspaces: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    if keep_workspaces {
        println!(
            "Keeping reviewer workspaces and multiplexer windows because --keep-workspaces is set."
        );
        // Not returning early is the whole point: "keep" has to be *done*, not
        // merely not-undone. A provider-allocated workspace is kept alive by a
        // detached owner-liveness worker that this process is the owner of, and
        // that worker destroys the workspace seconds after this process exits —
        // it never sees this flag. Declining to tear the workspaces down here
        // and then exiting is exactly the sequence that destroyed a reviewer's
        // security fix on a real ZFS run.
        preserve_review_workspaces_past_this_process(targets, dry_run).await;
        return Ok(());
    }

    // The lifetime rule, checked before anything is touched: a sub-session's
    // resources belong to the run, so a run that is still going keeps all of
    // them. Refused rather than skipped, because the caller asked for a
    // teardown and did not get one.
    if matches!(lifetime, ReviewRunLifetime::Running { .. }) {
        let refusal = lifetime.refusal(run_dir);
        if dry_run {
            println!(
                "Would KEEP every workspace of {}: {refusal}",
                run_dir.display()
            );
            return Ok(());
        }
        anyhow::bail!("{refusal}");
    }

    // Stopping the reviewers comes FIRST, and is not cosmetics: on an
    // interrupted run the reviewer agents are still alive in their panes, and
    // releasing a workspace under a live agent destroys whatever it had not
    // committed. Releasing the workspaces then frees the real substrate
    // resources (ZFS clones and their origin snapshots).
    //
    // A `?` here used to skip workspace cleanup entirely whenever the tmux step
    // failed, trading a leaked window for leaked disk. Run both, and report the
    // window failure only if the workspaces released cleanly.
    let windows = stop_review_reviewers(run_dir, dry_run).await;
    let workspaces = cleanup_review_workspaces(targets, repo_root, run_dir, false, dry_run).await;
    match (windows, workspaces) {
        (Ok(()), workspaces) => workspaces,
        (Err(window_error), Ok(())) => Err(window_error),
        (Err(window_error), Err(workspace_error)) => {
            tracing::warn!("failed to close review multiplexer windows: {window_error:#}");
            Err(workspace_error)
        }
    }
}

fn review_window_title(run_dir: &Path) -> String {
    format!(
        "ah-review-{}",
        run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("security")
    )
}

/// Stop every reviewer sub-session of this run by closing the multiplexer
/// windows its panes live in, so that nothing is still writing to a workspace
/// when the next step releases it.
async fn stop_review_reviewers(run_dir: &Path, dry_run: bool) -> anyhow::Result<()> {
    let title = review_window_title(run_dir);
    let tmux = match ah_mux::tmux::TmuxMultiplexer::new() {
        Ok(tmux) => tmux,
        Err(error) => {
            tracing::debug!("tmux unavailable while cleaning review windows: {error}");
            return Ok(());
        }
    };
    let windows = match tmux.list_windows(Some(&title)) {
        Ok(windows) => windows,
        Err(error) => {
            tracing::debug!("failed to list tmux review windows for cleanup: {error}");
            return Ok(());
        }
    };

    let mut failures = Vec::new();
    for window in windows {
        if dry_run {
            println!("Would close review tmux window: {window}");
            continue;
        }
        let output = ah_mux::tmux::tmux_command()
            .args(["kill-window", "-t", &window])
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .with_context(|| format!("failed to close review tmux window {window}"))?;
        if !output.status.success() {
            failures.push(format!(
                "failed to close review tmux window {window}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", failures.join("\n"));
    }
}

/// Make every workspace of this run outlive this process.
async fn preserve_review_workspaces_past_this_process(
    targets: &[ReviewWorkspaceCleanupTarget],
    dry_run: bool,
) {
    for target in targets {
        preserve_review_workspace_past_this_process(target, dry_run).await;
    }
}

/// Make one kept workspace outlive this process.
///
/// A reviewer workspace is allocated by `ah branch create` with
/// `AH_BRANCH_EPHEMERAL_OWNER=1`, which is right for the common case: the run
/// collects the reviewer's work and the clone should die with the run rather
/// than accumulate. The mechanism that implements it is a detached
/// owner-liveness worker bound to *this* process, and on owner death it runs
/// `ah agent workspace cleanup` unconditionally — it consults neither
/// `--keep-workspaces` nor [`review_teardown_decision`]. So a workspace this
/// function is not called for is destroyed seconds after `ah review` returns,
/// however loudly the run said it was keeping it.
///
/// `preserve_workspace_past_owner` promotes the workspace's durable resource
/// intent from session-owned to persistent, which is the same class
/// `ah branch create` gives a user-created branch: the worker stops treating
/// owner death as authority to destroy it, the reconciler stops reclaiming it on
/// a salvage window, and it is removed only by an explicit `ah branch rm`. It
/// stays listed by `ah branch resources` and flagged there once idle, so this
/// converts a lost fix into a branch someone has to clean up — not into an
/// invisible leak.
///
/// Best-effort by construction, and warns rather than fails: the caller is
/// already in the business of *keeping* this workspace, and turning a failure to
/// upgrade its lifetime into a hard error would replace a workspace that may
/// still be destroyed with one that certainly is not reported at all. The
/// failure is loud enough to act on while the workspace still exists.
async fn preserve_review_workspace_past_this_process(
    target: &ReviewWorkspaceCleanupTarget,
    dry_run: bool,
) {
    let Some(token) = target.cleanup_token.as_deref().filter(|token| !token.is_empty()) else {
        return;
    };
    if dry_run {
        println!(
            "Would preserve {}'s workspace past this process: ah agent workspace preserve --cleanup-token {} --exec-path {}",
            target.reviewer,
            display_arg(token),
            target.exec_path.display()
        );
        return;
    }
    match crate::agent::workspace::preserve_workspace_past_owner(token, &target.exec_path).await {
        Ok(Some(intent)) => println!(
            "{}'s workspace will survive this process: branch {} is now {}; remove it with `ah branch rm {}`.",
            target.reviewer, intent.branch_id, intent.resource_kind, intent.branch_id
        ),
        Ok(None) => {}
        Err(error) => tracing::warn!(
            "could not make {}'s workspace {} outlive this process; it may be released when this \
             process exits, so collect anything it holds now: {error:#}",
            target.reviewer,
            target.exec_path.display()
        ),
    }
}

async fn cleanup_review_workspaces(
    targets: &[ReviewWorkspaceCleanupTarget],
    repo_root: &Path,
    run_dir: &Path,
    keep_workspaces: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    if keep_workspaces {
        println!("Keeping reviewer workspaces because --keep-workspaces is set.");
        // Kept means kept after this process is gone, too — see
        // `preserve_review_workspace_past_this_process`.
        preserve_review_workspaces_past_this_process(targets, dry_run).await;
        return Ok(());
    }

    // Every target gets an attempt. A failure to even *launch* a cleanup —
    // `spawn` returning ENOMEM under memory pressure, a missing run binary, a
    // git invocation that cannot start — used to propagate with `?` from inside
    // this loop, which abandoned cleanup for every reviewer after the failing
    // one and left their snapshots and clones on the substrate. Observed on
    // 2026-09-24: a nine-reviewer ZFS run was interrupted, cleaned three
    // workspaces, hit a spawn failure, and left six clones plus six origin
    // snapshots behind with their intents stuck in `terminating`.
    //
    // So: record each target's error and keep going. The aggregated error is
    // still returned at the end, so nothing is silently swallowed — the caller
    // reports it — but one unlucky target can no longer strand the others.
    let mut failures = Vec::new();
    for target in targets {
        // Nothing is released until its commits are in the caller's repository.
        // `review_teardown_decision` states that as a property of the workspace
        // instead of trusting an earlier step to have set a flag, which is what
        // failed on the ZFS run this guard was written for.
        if let ReviewTeardownDecision::Preserve { reason } =
            review_teardown_decision(repo_root, &ReviewerBranchToCollect::from(target))
        {
            if dry_run {
                println!(
                    "Would KEEP {}'s workspace {}: {reason}",
                    target.reviewer,
                    target.exec_path.display()
                );
            } else {
                println!(
                    "Keeping {}'s workspace {} — it holds commits this repository does not have.",
                    target.reviewer,
                    target.exec_path.display()
                );
                // Refusing to release it is only half of keeping it: see
                // `preserve_review_workspace_past_this_process`.
                preserve_review_workspace_past_this_process(target, dry_run).await;
                failures.push(format!(
                    "refused to release {}'s workspace: {reason}",
                    target.reviewer
                ));
            }
            continue;
        }
        if let Some(token) = target.cleanup_token.as_deref().filter(|token| !token.is_empty()) {
            if dry_run {
                println!(
                    "Would clean {} workspace: ah agent workspace cleanup --cleanup-token {} --exec-path {}",
                    target.reviewer,
                    display_arg(token),
                    target.exec_path.display()
                );
            } else {
                match review_run_ah_command(run_dir) {
                    Ok(mut command) => {
                        let spawned = command
                            .args([
                                "agent",
                                "workspace",
                                "cleanup",
                                "--cleanup-token",
                                token,
                                "--exec-path",
                            ])
                            .arg(&target.exec_path)
                            .stdout(Stdio::piped())
                            .stderr(Stdio::piped())
                            .output()
                            .await;
                        match spawned {
                            Ok(output) if output.status.success() => {}
                            Ok(output) => failures.push(format!(
                                "{} workspace cleanup failed: {}",
                                target.reviewer,
                                String::from_utf8_lossy(&output.stderr).trim()
                            )),
                            Err(error) => failures.push(format!(
                                "failed to run workspace cleanup for {}: {error}",
                                target.reviewer
                            )),
                        }
                    }
                    Err(error) => failures.push(format!(
                        "failed to build workspace cleanup command for {}: {error:#}",
                        target.reviewer
                    )),
                }
            }
        }

        if let Some(branch) =
            target.task_branch.as_deref().filter(|branch| branch.starts_with("ah-review-"))
        {
            if dry_run {
                println!("Would delete temporary review branch: {branch}");
            } else {
                let exists = Command::new("git")
                    .arg("-C")
                    .arg(repo_root)
                    .args(["show-ref", "--verify", "--quiet"])
                    .arg(format!("refs/heads/{branch}"))
                    .status()
                    .await;
                match exists {
                    // Already gone: nothing to delete.
                    Ok(status) if !status.success() => continue,
                    Ok(_) => {}
                    Err(error) => {
                        failures.push(format!("failed to check review branch {branch}: {error}"));
                        continue;
                    }
                }
                let output = Command::new("git")
                    .arg("-C")
                    .arg(repo_root)
                    .args(["branch", "-D", branch])
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .output()
                    .await;
                match output {
                    Ok(output) if output.status.success() => {}
                    Ok(output) => failures.push(format!(
                        "failed to delete review branch {branch}: {}",
                        String::from_utf8_lossy(&output.stderr).trim()
                    )),
                    Err(error) => {
                        failures.push(format!("failed to delete review branch {branch}: {error}"))
                    }
                }
            }
        }
    }

    if failures.is_empty() {
        Ok(())
    } else {
        anyhow::bail!("{}", failures.join("\n"));
    }
}

// ---------------------------------------------------------------------------
// Coordinator merge step
// (`specs/Long-Horizon-Task-Execution.md:1072` — "the supervisor merges
// fixes from review agents (resolving conflicts)").
//
// After every reviewer commits its work into its isolated workspace, the
// coordinator creates a single merge branch `ah-review/<run-id>` on the
// parent repo and merges each reviewer's branch into it with `git merge
// --no-ff`. A conflict stops the merge and leaves the branch in the MERGING
// state so the user can resolve it by hand; the rest of the reviewer
// branches are NOT merged in that case.
// ---------------------------------------------------------------------------

/// Per-plan target consumed by the coordinator merge step.
#[derive(Clone, Debug)]
pub struct ReviewMergeBranch {
    pub reviewer: String,
    pub task_branch: String,
}

#[derive(Clone, Debug)]
pub enum ReviewMergeOutcome {
    /// Every reviewer branch was merged cleanly. The coordinator branch is
    /// `branch` and its HEAD commit (if printed by `git rev-parse HEAD`) is
    /// `head_commit`.
    Success {
        branch: String,
        head_commit: Option<String>,
        merged: Vec<String>,
        /// One substrate-authored clause per decision point the loop settled on
        /// the way here, e.g. a reviewer conflict an agent resolved. Empty for
        /// `--loop rigid`, and empty for a `smart` run that never conflicted --
        /// which is what makes "this outcome was reached without a decision
        /// point" and "an agent settled one" distinguishable in the report.
        resolutions: Vec<String>,
    },
    /// No reviewer plan contributed a `task_branch` to merge (e.g. an
    /// in-place review). The coordinator branch is not created.
    NothingToMerge,
    /// A `git merge --no-ff` stopped on a conflict. `branch` is the
    /// coordinator branch, which is left in the MERGING state pointing at
    /// the conflicting reviewer's tentative merge. The previously-merged
    /// reviewers are listed in `merged`; the one that conflicted is in
    /// `conflicted_with`.
    Conflict {
        branch: String,
        worktree: PathBuf,
        merged: Vec<String>,
        conflicted_with: String,
        conflicts: Vec<String>,
    },
}

/// The run-level error a coordinator-merge outcome produces, or `None` when the
/// merge is not what failed.
///
/// One function rather than a `format!` at the call site because it is the
/// baseline `--loop rigid` is defined against: `ah review --loop rigid` must
/// produce *this* sentence, and a test that asserts it has to be able to reach
/// it. It is also what makes a conflict a non-zero exit -- `Some` becomes the
/// run's error -- so the message and the exit code cannot drift apart.
#[must_use]
pub fn review_merge_failure_message(
    outcome: &ReviewMergeOutcome,
    repo_root: &Path,
) -> Option<String> {
    match outcome {
        ReviewMergeOutcome::Success { .. } | ReviewMergeOutcome::NothingToMerge => None,
        ReviewMergeOutcome::Conflict {
            branch, conflicts, ..
        } => Some(format!(
            "coordinator merge into {branch} stopped on conflict ({} file(s)). \
             Resolve manually with `git -C {} status` and finish the merge.",
            conflicts.len(),
            repo_root.display()
        )),
    }
}

/// Compute the coordinator branch name for a run dir.
fn coordinator_branch_for_run(run_dir: &Path) -> String {
    let id = run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("review");
    format!("ah-review/{id}")
}

fn merge_targets_from_plans(plans: &[ParallelReviewerRun]) -> Vec<ReviewMergeBranch> {
    plans
        .iter()
        .filter_map(|plan| {
            plan.workspace.task_branch.clone().map(|branch| ReviewMergeBranch {
                reviewer: plan.reviewer.clone(),
                task_branch: branch,
            })
        })
        .collect()
}

fn pick_merge_base_commit(plans: &[ParallelReviewerRun]) -> Option<String> {
    plans.iter().find_map(|plan| plan.workspace.base_commit.clone())
}

fn coordinator_worktree_path(repo_root: &Path, branch: &str) -> PathBuf {
    let safe_branch: String = branch
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    repo_root
        .join("target")
        .join("ah-review")
        .join("coordinator-worktrees")
        .join(safe_branch)
}

fn remove_coordinator_worktree(repo_root: &Path, worktree: &Path) -> anyhow::Result<()> {
    if !worktree.exists() {
        return Ok(());
    }
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "remove", "--force"])
        .arg(worktree)
        .output()
        .with_context(|| {
            format!(
                "failed to remove stale coordinator worktree {}",
                worktree.display()
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    anyhow::bail!(
        "git worktree remove --force {} failed: {}",
        worktree.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
}

async fn merge_review_branches_from_plans(
    repo_root: &Path,
    run_dir: &Path,
    plans: &[ParallelReviewerRun],
    merge_policy: ReviewMergePolicy,
    loop_: Option<&ReviewConflictLoop<'_>>,
) -> anyhow::Result<ReviewMergeOutcome> {
    let targets = merge_targets_from_plans(plans);
    if targets.is_empty() {
        return Ok(ReviewMergeOutcome::NothingToMerge);
    }
    let branch = coordinator_branch_for_run(run_dir);
    let base = pick_merge_base_commit(plans).context(
        "coordinator merge requires at least one reviewer plan to record a base commit; \
         none was found in the manifest",
    )?;
    merge_review_branches(
        repo_root,
        &branch,
        &base,
        &targets,
        CoordinatorBranchMode::from_merge_policy(merge_policy),
        loop_,
    )
    .await
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordinatorBranchMode {
    /// `--merge-policy manual`: create the coordinator branch and print the
    /// merge command for the caller.
    ManualHandoff,
    /// `--merge-policy on-pass`: land the coordinator branch automatically.
    AutoLanding,
}

impl CoordinatorBranchMode {
    /// Which coordinator behaviour a `--merge-policy` selects.
    #[must_use]
    pub fn from_merge_policy(policy: ReviewMergePolicy) -> Self {
        match policy {
            ReviewMergePolicy::Manual => Self::ManualHandoff,
            ReviewMergePolicy::OnPass => Self::AutoLanding,
        }
    }
}

/// Drive the per-branch merge. `branch` is the coordinator merge branch
/// (`ah-review/<run-id>`); `base` is the snapshot HEAD all reviewers
/// branched from. Each branch in `targets` is merged in order with
/// `git merge --no-ff`. On the first conflict, returns
/// `ReviewMergeOutcome::Conflict` with the partial state preserved.
///
/// On success the user's original branch (or detached HEAD commit) is
/// restored so the coordinator's `git switch -C` doesn't silently take
/// over the user's checkout. On conflict we leave the user on the
/// coordinator branch in `MERGING` state — they need it to resolve.
pub async fn merge_review_branches(
    repo_root: &Path,
    branch: &str,
    base: &str,
    targets: &[ReviewMergeBranch],
    mode: CoordinatorBranchMode,
    loop_: Option<&ReviewConflictLoop<'_>>,
) -> anyhow::Result<ReviewMergeOutcome> {
    // Refuse before touching the repository when a reviewer branch would land a
    // submodule pointer that only exists inside that reviewer's workspace. This
    // runs first so nothing is created, switched, or merged on a refusal.
    ensure_reviewer_gitlinks_published(repo_root, base, targets)?;

    // Capture where the user was BEFORE we move HEAD. We need this to
    // restore them on success (Bug G in the 2026-05-30 platform security
    // campaign findings).
    let original_head = capture_original_head(repo_root);

    // Build the coordinator merge in a dedicated worktree. This keeps the
    // caller's checkout untouched, which matters when the review runner is
    // invoked from a reviewer workspace that just committed fixes or when the
    // user has unrelated local edits in the original checkout.
    let coordinator_worktree = coordinator_worktree_path(repo_root, branch);
    if let Some(parent) = coordinator_worktree.parent() {
        fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create coordinator worktree parent {}",
                parent.display()
            )
        })?;
    }
    remove_coordinator_worktree(repo_root, &coordinator_worktree)?;

    let add_worktree = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["worktree", "add", "--force", "-B", branch])
        .arg(&coordinator_worktree)
        .arg(base)
        .output()
        .with_context(|| {
            format!(
                "failed to create coordinator worktree {} at {base}",
                coordinator_worktree.display()
            )
        })?;
    if !add_worktree.status.success() {
        anyhow::bail!(
            "git worktree add -B {branch} {} {base} failed: {}",
            coordinator_worktree.display(),
            String::from_utf8_lossy(&add_worktree.stderr).trim()
        );
    }

    let mut merged: Vec<String> = Vec::new();
    let mut resolutions: Vec<String> = Vec::new();
    for target in targets {
        // Captured before the merge moves HEAD, and used for exactly one thing:
        // rewinding to the conflicted merge when a `--loop smart` resolution is
        // refused, so the fallback leaves the state `--loop rigid` would have
        // left. Unused on the rigid path, which is why rigid cannot be
        // perturbed by it.
        let pre_merge_head = loop_
            .filter(|loop_| review_loop_resolves_conflicts(loop_.mode))
            .and_then(|_| coordinator_head(&coordinator_worktree));
        // `git merge --no-ff` records a merge commit even when fast-forward
        // would be possible; we want every reviewer's contribution visible
        // as a distinct merge in `git log` so the user can audit it.
        let merge = std::process::Command::new("git")
            .arg("-C")
            .arg(&coordinator_worktree)
            .args([
                "merge",
                "--no-ff",
                "-m",
                &format!("review: merge {} into coordinator", target.reviewer),
                &target.task_branch,
            ])
            .output()
            .with_context(|| {
                format!(
                    "failed to run git merge --no-ff {} into {branch}",
                    target.task_branch
                )
            })?;
        if merge.status.success() {
            merged.push(target.task_branch.clone());
            continue;
        }

        // Merge failed. The dominant failure mode is a conflict; detect
        // that by checking for unmerged paths via `git diff --name-only
        // --diff-filter=U`. If we don't see conflicts the merge failed
        // for some other reason (e.g. branch missing), abort the merge
        // and surface the error.
        let unmerged_output = std::process::Command::new("git")
            .arg("-C")
            .arg(&coordinator_worktree)
            .args(["diff", "--name-only", "--diff-filter=U"])
            .output()
            .with_context(|| {
                format!(
                    "failed to detect conflicts after git merge {} failed",
                    target.task_branch
                )
            })?;
        let conflicts: Vec<String> = String::from_utf8_lossy(&unmerged_output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        if conflicts.is_empty() {
            // Not a conflict — surface the underlying error.
            let stderr = String::from_utf8_lossy(&merge.stderr);
            // Abort whatever partial merge state git left behind so the
            // repo is usable again.
            let _ = std::process::Command::new("git")
                .arg("-C")
                .arg(&coordinator_worktree)
                .args(["merge", "--abort"])
                .output();
            let _ = remove_coordinator_worktree(repo_root, &coordinator_worktree);
            anyhow::bail!(
                "git merge --no-ff {} into {branch} failed (not a conflict): {}",
                target.task_branch,
                stderr.trim()
            );
        }

        // The decision point. `specs/Long-Horizon-Task-Execution.md` § "STEP 4"
        // and the Manager agent's "Merge Fixes" step assign this conflict to an
        // agent; § Axis A says `smart` is the mode that injects one at a
        // decision point. `None` here is `--loop rigid`, and it falls straight
        // through to the block below — which is today's behaviour, byte for
        // byte, because nothing above this point has run.
        if let Some(loop_) = loop_ {
            if review_loop_resolves_conflicts(loop_.mode) {
                let request = ReviewConflictRequest {
                    coordinator_branch: branch.to_string(),
                    worktree: coordinator_worktree.clone(),
                    conflicted_reviewer: target.reviewer.clone(),
                    conflicted_branch: target.task_branch.clone(),
                    conflicts: conflicts.clone(),
                    merged: merged.clone(),
                };
                match resolve_review_conflict(loop_, &request).await {
                    ReviewConflictResolution::Landed { commit, note } => {
                        println!(
                            "\nCoordinator merge conflict resolved by --loop {}{}: {note}.",
                            loop_.mode.as_str(),
                            commit.as_deref().map(|c| format!(" (commit {c})")).unwrap_or_default(),
                        );
                        merged.push(target.task_branch.clone());
                        resolutions.push(note);
                        continue;
                    }
                    ReviewConflictResolution::Refused { reason } => {
                        println!(
                            "\n--- Reviewer conflict NOT resolved by --loop {} ---\n{reason}\n\
                             Falling back to --loop rigid's outcome: nothing was landed, every \
                             reviewer branch is preserved, and the conflict is yours to finish.",
                            loop_.mode.as_str()
                        );
                        // Put the worktree back into the conflicted merge the
                        // resolver was handed, so the instructions printed below
                        // describe the state the reader will actually find.
                        restore_conflicted_merge(
                            &coordinator_worktree,
                            pre_merge_head.as_deref(),
                            target,
                        );
                    }
                }
            }
        }

        // Make the conflict actionable. Per the user's request we do NOT
        // run `git merge --abort` here — the merge stays in the MERGING
        // state so the user can resolve it.
        println!(
            "\n--- Coordinator merge conflict ---\n\
             Branch: {branch}\n\
             Reviewer: {} (branch {})\n\
             Conflicting paths ({}):",
            target.reviewer,
            target.task_branch,
            conflicts.len()
        );
        for path in &conflicts {
            println!("  {path}");
        }
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&coordinator_worktree)
            .args(["status"])
            .output();
        if let Ok(status) = status {
            println!(
                "\n--- git -C {} status ---\n{}",
                coordinator_worktree.display(),
                String::from_utf8_lossy(&status.stdout)
            );
        }
        println!(
            "\nResolve the conflict in {}, then `git -C {} commit` to finish the merge. \
             The coordinator branch {branch} can then be merged from your original checkout.",
            coordinator_worktree.display(),
            coordinator_worktree.display(),
        );

        return Ok(ReviewMergeOutcome::Conflict {
            branch: branch.to_string(),
            worktree: coordinator_worktree,
            merged,
            conflicted_with: target.task_branch.clone(),
            conflicts,
        });
    }

    let head_commit = std::process::Command::new("git")
        .arg("-C")
        .arg(&coordinator_worktree)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .and_then(|out| {
            if out.status.success() {
                Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
            } else {
                None
            }
        });
    remove_coordinator_worktree(repo_root, &coordinator_worktree)?;

    // The dedicated coordinator worktree leaves the user's checkout untouched.
    let restored = original_head
        .as_ref()
        .map(original_head_label)
        .map(RestoreOutcome::Restored)
        .unwrap_or(RestoreOutcome::NoOriginalCaptured);
    let display = repo_root.display();
    match (head_commit.as_deref(), &restored) {
        (Some(commit), RestoreOutcome::Restored(target)) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} now at {commit}; restored your checkout to {target}. \
                         Next step: `git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} now at {commit}; restored your checkout to {target}. \
                         Auto-merge policy will land it after reviewer verification."
                );
            }
        },
        (None, RestoreOutcome::Restored(target)) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} created; restored your checkout to {target}. \
                         Next step: `git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} created; restored your checkout to {target}. \
                         Auto-merge policy will land it after reviewer verification."
                );
            }
        },
        (Some(commit), _) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} now at {commit}. \
                         Next step: `git -C {display} switch <your-branch> && git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} now at {commit}, but ah could not restore the original checkout. \
                         Auto-merge policy will retry the restore before landing."
                );
            }
        },
        (None, _) => match mode {
            CoordinatorBranchMode::ManualHandoff => {
                println!(
                    "Coordinator branch {branch} created. \
                         Next step: `git -C {display} switch <your-branch> && git -C {display} merge {branch}`."
                );
            }
            CoordinatorBranchMode::AutoLanding => {
                println!(
                    "Coordinator branch {branch} created, but ah could not restore the original checkout. \
                         Auto-merge policy will retry the restore before landing."
                );
            }
        },
    }

    Ok(ReviewMergeOutcome::Success {
        branch: branch.to_string(),
        head_commit,
        merged,
        resolutions,
    })
}

/// The `smart` loop's resolver, launched **exactly** the way a reviewer is.
///
/// What is reused, rather than reinvented:
///
/// * [`build_launcher_args`] — the same agent selection, model, account,
///   sandbox type, network/container/VM permissions and HOME isolation the
///   reviewers of this run were launched with. A second set of launcher flags
///   for the resolver would drift from the reviewers' within one milestone, and
///   an agent that resolves a conflict needs exactly the permissions an agent
///   that wrote the fix needed.
/// * [`review_launcher_executable`] and `owned_ah_command` — the same `ah`
///   binary and the same `AH_BIN` pinning, so a recursive launch cannot pick up
///   a different build.
/// * [`run_reviewer_process`] — the same process-group handling, output piping
///   and shutdown-signal handling. A Ctrl-C during a resolution must behave the
///   way a Ctrl-C during a review does.
///
/// The one difference is deliberate: `--working-copy in-place` with `--cwd` set
/// to the coordinator worktree. The resolution *is* the edit to that worktree's
/// conflicted files, so isolating it would put the resolution somewhere the
/// merge cannot see.
struct ReviewLauncherConflictResolver<'a> {
    common: &'a ReviewCommonArgs,
}

#[async_trait::async_trait]
impl ReviewConflictResolverAgent for ReviewLauncherConflictResolver<'_> {
    async fn launch(
        &self,
        request: &ReviewConflictRequest,
        prompt_file: &Path,
    ) -> anyhow::Result<()> {
        let args = build_launcher_args(
            self.common,
            prompt_file,
            &request.worktree,
            WorkingCopyMode::InPlace,
        )?;
        let executable = review_launcher_executable(&[])
            .context("failed to resolve the ah binary for the conflict resolver")?;
        let mut command = Command::from(crate::agent_launchers::owned_ah_command(&executable));
        command
            .args(&args)
            .current_dir(&request.worktree)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let status = run_reviewer_process(&mut command, "conflict-resolver", &[]).await?;
        if !status.success() {
            anyhow::bail!(
                "the conflict resolver exited with status {}",
                status.display_code()
            );
        }
        Ok(())
    }

    fn describe(&self) -> String {
        let subcommand = launcher_for_agent(self.common.agent)
            .map(|launcher| launcher.subcommand.to_string())
            .unwrap_or_else(|_| format!("{:?}", self.common.agent).to_lowercase());
        format!("ah {subcommand} --non-interactive in the coordinator worktree")
    }
}

/// One line describing what a mode does, for the run banner.
fn review_loop_summary(mode: LoopMode) -> &'static str {
    match mode {
        LoopMode::Rigid => "a conflict between reviewers stops the run and is handed to you",
        LoopMode::Smart => {
            "a conflict between reviewers is resolved by an agent, verified, and landed;              an unverifiable resolution falls back to rigid"
        }
        LoopMode::Agentic => {
            "as smart for the reviewer-conflict decision point; the session-driven review loop              is not implemented yet"
        }
        // Refused by `validate_review_loop_mode` before this is ever reached.
        LoopMode::Program => "not available for ah review",
    }
}

/// Both sides of every conflict this run could hit, harvested once.
///
/// Read from the reviewers' machine-readable reports before the merge starts, so
/// the decision point has them without going back to workspaces that teardown
/// may already have taken. Cheap enough to do unconditionally (a handful of
/// small JSON files) and it launches nothing: on a clean merge this is the only
/// cost `smart` adds over `rigid`.
///
/// The two fields come from opposite sides of a trust boundary and are kept
/// apart: the verdict is derived the same way `review_worker_verdicts` derives
/// it -- from the wrapper's exit code and the report's `verdict` field, never
/// from prose -- while the narrative is the reviewer's own words and is
/// `Trust::External`.
fn review_conflict_sides(plans: &[ParallelReviewerRun]) -> Vec<ReviewConflictSide> {
    plans
        .iter()
        .map(|plan| {
            review_conflict_side(
                &plan.reviewer,
                plan.workspace.task_branch.as_deref(),
                &plan.status_file,
                &plan.output_file,
            )
        })
        .collect()
}

/// One reviewer's side of a conflict, from the two files that hold its outcome.
///
/// Split out from [`review_conflict_sides`] so the trust split can be pinned
/// without a live fan-out. The two fields come from different places on purpose,
/// and it is the same split `review_worker_verdicts` makes for the notification
/// channel:
///
/// * the **verdict** comes from the wrapper's exit code plus the *structured*
///   `verdict` / `blocking_issues` fields of the machine-readable report, which
///   is what makes it `Trust::Substrate`;
/// * the **narrative** is the report's `summary` prose, which quotes the
///   repository under review and is therefore `Trust::External`.
///
/// Deriving the verdict from the prose would collapse the two, and the resolver
/// would be taking a reviewer's word for whether that reviewer passed.
#[must_use]
pub fn review_conflict_side(
    reviewer: &str,
    branch: Option<&str>,
    status_file: &Path,
    report_file: &Path,
) -> ReviewConflictSide {
    let exit_code = fs::read_to_string(status_file)
        .ok()
        .and_then(|raw| raw.trim().parse::<i32>().ok());
    let report = read_review_report(report_file).ok();
    let verdict = match (exit_code, report.as_ref()) {
        // No status file: this reviewer never ran to completion, which is
        // `cancelled` rather than `failed`. Telling the resolver a reviewer
        // failed when it never ran would have it resolve against a verdict
        // nobody reached.
        (None, _) => TerminalOutcome::Cancelled,
        (Some(0), Some(report)) if report.is_passing() => TerminalOutcome::Succeeded,
        _ => TerminalOutcome::Failed,
    };
    ReviewConflictSide {
        reviewer: reviewer.to_string(),
        branch: branch.map(ToOwned::to_owned),
        verdict: verdict.as_str().to_string(),
        report: harvest_narrative(report_file),
    }
}

/// The coordinator worktree's current HEAD, or `None` when it has none.
fn coordinator_head(worktree: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!head.is_empty()).then_some(head)
}

/// Rewind `worktree` to `pre_merge_head` and re-run the conflicting merge.
///
/// Called only when a `--loop smart` resolution was refused. Recreating the
/// conflict is how the fallback becomes *today's* outcome rather than a third
/// state: the resolver may have staged files, edited them, or committed, and the
/// message printed next tells the reader to resolve a merge and commit it. A
/// reader who finds a clean worktree instead has been handed an instruction that
/// does not apply.
///
/// Best-effort and deliberately non-fatal: the reviewer branches are the work
/// that must survive, and they are untouched by anything here. A failure is
/// warned about rather than returned, because turning a preserved-branches
/// outcome into an error would lose the conflict report the caller is about to
/// print.
fn restore_conflicted_merge(
    worktree: &Path,
    pre_merge_head: Option<&str>,
    target: &ReviewMergeBranch,
) {
    let Some(pre_merge_head) = pre_merge_head else {
        tracing::warn!(
            "could not rewind {} after a refused conflict resolution: the coordinator HEAD before              the merge was not recorded",
            worktree.display()
        );
        return;
    };
    let reset = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(["reset", "--hard", pre_merge_head])
        .output();
    match reset {
        Ok(output) if output.status.success() => {}
        Ok(output) => {
            tracing::warn!(
                "git reset --hard {pre_merge_head} in {} failed after a refused conflict                  resolution: {}",
                worktree.display(),
                String::from_utf8_lossy(&output.stderr).trim()
            );
            return;
        }
        Err(error) => {
            tracing::warn!(
                "could not rewind {} after a refused conflict resolution: {error}",
                worktree.display()
            );
            return;
        }
    }
    let remerge = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args([
            "merge",
            "--no-ff",
            "-m",
            &format!("review: merge {} into coordinator", target.reviewer),
            &target.task_branch,
        ])
        .output();
    match remerge {
        // The whole point is that this *fails* with the same conflict. A
        // success means the tree changed under us; say so rather than let the
        // instructions below describe a state that is no longer there.
        Ok(output) if output.status.success() => tracing::warn!(
            "re-merging {} into {} after a refused conflict resolution succeeded, which it should              not have; the printed resolution steps may not match the worktree",
            target.task_branch,
            worktree.display()
        ),
        Ok(_) => {}
        Err(error) => tracing::warn!(
            "could not re-create the conflicted merge in {} after a refused resolution: {error}",
            worktree.display()
        ),
    }
}

/// Snapshot the user's HEAD before the coordinator merge moves it. We
/// prefer the branch name (so `git switch` lands the user back on the
/// same logical branch); fall back to the raw commit hash when HEAD is
/// detached.
#[derive(Debug, Clone)]
enum OriginalHead {
    Branch(String),
    DetachedCommit(String),
}

fn capture_original_head(repo_root: &Path) -> Option<OriginalHead> {
    let sym = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .ok()?;
    if sym.status.success() {
        let name = String::from_utf8_lossy(&sym.stdout).trim().to_string();
        if !name.is_empty() {
            return Some(OriginalHead::Branch(name));
        }
    }
    // Detached HEAD: record the commit so we can `git switch --detach <sha>`.
    let rev = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !rev.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(OriginalHead::DetachedCommit(sha))
    }
}

fn original_head_label(original: &OriginalHead) -> String {
    match original {
        OriginalHead::Branch(name) => name.clone(),
        OriginalHead::DetachedCommit(sha) => format!("detached @ {sha}"),
    }
}

enum RestoreOutcome {
    Restored(String),
    NoOriginalCaptured,
    Failed(String),
}

fn restore_original_head(repo_root: &Path, original: Option<&OriginalHead>) -> RestoreOutcome {
    let Some(original) = original else {
        return RestoreOutcome::NoOriginalCaptured;
    };
    let (args, label): (Vec<&str>, String) = match original {
        OriginalHead::Branch(name) => (vec!["switch", name.as_str()], name.clone()),
        OriginalHead::DetachedCommit(sha) => (
            vec!["switch", "--detach", sha.as_str()],
            format!("detached @ {sha}"),
        ),
    };
    match std::process::Command::new("git").arg("-C").arg(repo_root).args(&args).output() {
        Ok(out) if out.status.success() => RestoreOutcome::Restored(label),
        Ok(out) => RestoreOutcome::Failed(String::from_utf8_lossy(&out.stderr).trim().to_string()),
        Err(err) => RestoreOutcome::Failed(err.to_string()),
    }
}

/// Manifest-driven merge: read `parallel-reviewers.json` under `run_dir` and
/// merge every reviewer's `task_branch` into `ah-review/<run-id>`. Used by
/// `ah review merge <RUN_DIR>` and the standalone re-run path.
async fn merge_review_branches_from_manifest(
    repo_root: &Path,
    run_dir: &Path,
) -> anyhow::Result<ReviewMergeOutcome> {
    let manifest_path = run_dir.join("parallel-reviewers.json");
    let content = fs::read_to_string(&manifest_path)
        .with_context(|| format!("failed to read review manifest {}", manifest_path.display()))?;
    let targets: Vec<ReviewWorkspaceCleanupTarget> =
        serde_json::from_str(&content).with_context(|| {
            format!(
                "failed to parse review manifest {}",
                manifest_path.display()
            )
        })?;
    let merge_targets: Vec<ReviewMergeBranch> = targets
        .iter()
        .filter_map(|target| {
            target.task_branch.clone().map(|branch| ReviewMergeBranch {
                reviewer: target.reviewer.clone(),
                task_branch: branch,
            })
        })
        .collect();
    if merge_targets.is_empty() {
        return Ok(ReviewMergeOutcome::NothingToMerge);
    }
    let base = targets.iter().find_map(|target| target.base_commit.clone()).context(
        "coordinator merge requires at least one manifest entry to record a base commit",
    )?;
    let branch = coordinator_branch_for_run(run_dir);
    // `ah review merge <RUN_DIR>` is a retry of the merge step, not a review
    // run: it has no `--loop`, so it stays at `rigid`. Giving a bare retry the
    // power to launch a paid agent would make `--loop` unopt-out-able from the
    // one command an operator reaches for *after* a conflict.
    merge_review_branches(
        repo_root,
        &branch,
        &base,
        &merge_targets,
        CoordinatorBranchMode::ManualHandoff,
        None,
    )
    .await
}

async fn apply_review_completion_policy(
    repo_root: &Path,
    merge_result: &anyhow::Result<ReviewMergeOutcome>,
    original_head: Option<&OriginalHead>,
    review_start_head: Option<&str>,
    merge_policy: ReviewMergePolicy,
    push_policy: ReviewPushPolicy,
) -> anyhow::Result<()> {
    if merge_policy == ReviewMergePolicy::Manual {
        return Ok(());
    }

    let outcome = merge_result.as_ref().map_err(|error| {
        anyhow::anyhow!("cannot auto-merge because coordinator merge failed: {error:#}")
    })?;
    let ReviewMergeOutcome::Success { branch, .. } = outcome else {
        if matches!(outcome, ReviewMergeOutcome::NothingToMerge) {
            println!(
                "Auto-merge policy: no reviewer branches were produced; \
                 remote patch handoffs, if any, were applied during reviewer validation."
            );
            if push_policy == ReviewPushPolicy::OnPass
                && current_head_changed_since(repo_root, review_start_head)?
            {
                push_current_branch(repo_root).await?;
            }
        }
        return Ok(());
    };

    land_coordinator_branch(repo_root, branch, original_head)?;
    if push_policy == ReviewPushPolicy::OnPass {
        push_current_branch(repo_root).await?;
    }
    Ok(())
}

fn current_head_changed_since(
    repo_root: &Path,
    previous_head: Option<&str>,
) -> anyhow::Result<bool> {
    let Some(previous) = previous_head else {
        return Ok(false);
    };
    let current = read_workspace_head(repo_root)
        .with_context(|| format!("failed to inspect current HEAD in {}", repo_root.display()))?;
    Ok(current != previous)
}

fn land_coordinator_branch(
    repo_root: &Path,
    coordinator_branch: &str,
    original_head: Option<&OriginalHead>,
) -> anyhow::Result<()> {
    match restore_original_head(repo_root, original_head) {
        RestoreOutcome::Restored(target) => {
            println!(
                "Auto-merge policy: landing coordinator branch {coordinator_branch} into {target}."
            );
        }
        RestoreOutcome::NoOriginalCaptured => {
            anyhow::bail!(
                "cannot auto-merge coordinator branch {coordinator_branch}: original checkout was not captured"
            );
        }
        RestoreOutcome::Failed(error) => {
            anyhow::bail!(
                "cannot auto-merge coordinator branch {coordinator_branch}: failed to restore original checkout: {error}"
            );
        }
    }

    let current_branch = current_branch_name(repo_root).unwrap_or_else(|| "detached HEAD".into());
    if current_branch == coordinator_branch {
        anyhow::bail!(
            "refusing to auto-merge {coordinator_branch} while the coordinator branch is checked out"
        );
    }

    let merge = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args([
            "merge",
            "--no-ff",
            "-m",
            &format!("review: land {coordinator_branch}"),
            coordinator_branch,
        ])
        .output()
        .with_context(|| {
            format!(
                "failed to run git merge --no-ff {coordinator_branch} in {}",
                repo_root.display()
            )
        })?;
    if merge.status.success() {
        println!("Auto-merge policy: landed {coordinator_branch}.");
        return Ok(());
    }

    let conflicts = unmerged_paths(repo_root)?;
    if !conflicts.is_empty() {
        println!(
            "\n--- Auto-merge conflict ---\n\
             Coordinator branch: {coordinator_branch}\n\
             Conflicting paths ({}):",
            conflicts.len()
        );
        for path in &conflicts {
            println!("  {path}");
        }
        anyhow::bail!(
            "auto-merge of {coordinator_branch} stopped on conflict. \
             Resolve manually with `git -C {} status` and finish the merge.",
            repo_root.display()
        );
    }

    anyhow::bail!(
        "git merge --no-ff {coordinator_branch} failed: {}",
        String::from_utf8_lossy(&merge.stderr).trim()
    );
}

async fn push_current_branch(repo_root: &Path) -> anyhow::Result<()> {
    let branch = current_branch_name(repo_root).with_context(|| {
        format!(
            "cannot push review result from {} because HEAD is detached",
            repo_root.display()
        )
    })?;
    let upstream = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"])
        .output()
        .with_context(|| format!("failed to inspect upstream for branch {branch}"))?;
    if !upstream.status.success() {
        anyhow::bail!(
            "cannot push review result for branch {branch}: no upstream is configured. \
             Configure one with `git -C {} push --set-upstream <remote> {branch}`.",
            repo_root.display()
        );
    }

    // Defence in depth: whatever route a submodule pointer bump took to this
    // branch, a submodule commit that only exists locally must not be published.
    ensure_pushed_gitlinks_published(repo_root)?;

    let push = Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .arg("push")
        .output()
        .await
        .with_context(|| format!("failed to push branch {branch}"))?;
    if !push.status.success() {
        anyhow::bail!(
            "git push failed for branch {branch}: {}",
            String::from_utf8_lossy(&push.stderr).trim()
        );
    }
    println!("Push policy: pushed branch {branch}.");
    Ok(())
}

fn current_branch_name(repo_root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if branch.is_empty() {
        None
    } else {
        Some(branch)
    }
}

fn unmerged_paths(repo_root: &Path) -> anyhow::Result<Vec<String>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo_root)
        .args(["diff", "--name-only", "--diff-filter=U"])
        .output()
        .with_context(|| format!("failed to detect conflicts in {}", repo_root.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "git diff --diff-filter=U failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

// ---------------------------------------------------------------------------
// Submodule publication guard
//
// A reviewer that runs inside a VM or a devcontainer owns a private clone of
// the superproject *and* of every submodule. When such a reviewer fixes
// something inside a submodule it commits there and bumps the superproject
// gitlink (tree entry mode 160000) to a commit that exists ONLY inside that
// reviewer's workspace. Merging that branch records a superproject pointer
// nobody else can fetch: `git submodule update` then fails for every consumer,
// and the fix itself is lost with the reviewer's workspace. Observed twice on
// this repository (`review(idioms)` landing gitlink `b70e3afbc6` and
// `review(test-integrity)` landing `627c7d2d36cc`, both unreachable); only a
// simultaneous reviewer failure kept `--push-policy on-pass` from publishing
// the broken superproject.
//
// The guard therefore runs on both completion paths:
//   * before the coordinator merge builds `ah-review/<run-id>` (so nothing is
//     merged and every reviewer branch survives for a retry), and
//   * before a policy-driven push, as defence in depth: a submodule commit
//     that exists only on this machine must never leave it, no matter how the
//     gitlink reached the branch.
//
// Reachability formulation: a gitlink target counts as published when its
// object exists in the submodule clone AND
// `git -C <sub> rev-list --count <sha> --not --remotes` reports 0 — i.e. every
// commit reachable from the target is also reachable from some `refs/remotes/*`
// ref. That plumbing form is preferred over
// `git -C <sub> branch -r --contains <sha>` because:
//   * it is plumbing with a machine-readable count, so it does not depend on
//     `git branch` porcelain (`column.ui`, `branch.sort`, i18n, pager);
//   * `--remotes` covers every ref under `refs/remotes/`, including refs that a
//     non-default fetch refspec created and that `git branch -r` would not list;
//   * `git branch -r --contains <local-only-sha>` exits ZERO with empty stdout,
//     so any caller that inspects the exit status instead of the output would
//     silently pass exactly the dangerous case, whereas a count is unambiguous;
//   * it walks only the target's own ancestry instead of every remote tip.
// A missing object makes `rev-list` fail with `fatal: bad object`, so the
// cheaper `git cat-file -e <sha>^{commit}` existence probe runs first and the
// two failure modes are reported distinctly. Every unverifiable case (submodule
// not initialized, git failure, unparsable output) refuses as well: the guard
// fails closed.
// ---------------------------------------------------------------------------

/// Tree entry mode git uses for a submodule pointer (gitlink).
const GITLINK_TREE_MODE: &str = "160000";

/// One gitlink value that a set of commits would introduce into the
/// superproject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GitlinkBump {
    /// Submodule directory exactly as recorded in the superproject tree.
    pub submodule_path: String,
    /// Commit the superproject tree would point at.
    pub target_sha: String,
}

/// Publication verdict for a single gitlink target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GitlinkPublication {
    /// The object exists in the submodule clone and is reachable from at least
    /// one remote-tracking ref, so every consumer can fetch it.
    Published,
    /// The object is not in the submodule clone at all — the classic
    /// "the reviewer's VM is gone" case.
    MissingObject,
    /// The object exists locally but no remote-tracking ref contains it.
    LocalOnly,
    /// Publication could not be determined (submodule not initialized, git
    /// failure). Treated as a refusal so the guard fails closed.
    Unverifiable(String),
}

impl GitlinkPublication {
    fn is_published(&self) -> bool {
        matches!(self, Self::Published)
    }

    /// Operator-facing explanation naming the submodule clone that was probed.
    fn explain(&self, submodule_dir: &Path, sha: &str) -> String {
        let dir = submodule_dir.display();
        match self {
            Self::Published => "reachable from a remote-tracking ref".to_string(),
            Self::MissingObject => format!(
                "the commit object does not exist in the submodule clone at {dir}; \
                 it only ever existed in the workspace that created it"
            ),
            Self::LocalOnly => format!(
                "the commit exists in {dir} but is not reachable from any remote-tracking ref \
                 (`git -C {dir} rev-list --count {sha} --not --remotes` is non-zero)"
            ),
            Self::Unverifiable(reason) => {
                format!("publication could not be verified for {dir}: {reason}")
            }
        }
    }
}

/// A refused gitlink together with the context it came from (which reviewer
/// branch, or which not-yet-published commit).
struct GitlinkRefusal {
    origin: String,
    bump: GitlinkBump,
    verdict: GitlinkPublication,
}

/// Run a read-only git command in `repo` and return stdout, failing with the
/// command's stderr. `GIT_TERMINAL_PROMPT=0` keeps a partial/promisor clone
/// from blocking the coordinator on a credential prompt.
fn run_git_read(repo: &Path, args: &[&str], what: &str) -> anyhow::Result<Vec<u8>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("failed to run `git {what}` in {}", repo.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "`git {what}` failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

/// Parse `--raw -z` diff records and return the gitlink values their
/// *destination* side introduces.
///
/// The `-z` record layout is `:<src-mode> <dst-mode> <src-sha> <dst-sha>
/// <status>\0<path>\0`, with a second path field for rename/copy statuses. NUL
/// separation is used instead of the newline form so a submodule path
/// containing a space, a quote, or a non-ASCII byte cannot be mis-parsed.
fn parse_raw_gitlink_bumps(raw: &[u8], what: &str) -> anyhow::Result<Vec<GitlinkBump>> {
    let text = String::from_utf8_lossy(raw);
    let mut fields = text.split('\0').filter(|field| !field.is_empty());
    let mut bumps = Vec::new();
    while let Some(info) = fields.next() {
        anyhow::ensure!(
            info.starts_with(':'),
            "unexpected `git {what}` raw record {info:?}: expected a metadata field starting with ':'"
        );
        anyhow::ensure!(
            !info.starts_with("::"),
            "unexpected combined-diff record {info:?} from `git {what}`: \
             the submodule guard needs per-parent records to attribute a gitlink change"
        );
        let meta: Vec<&str> = info[1..].split(' ').filter(|field| !field.is_empty()).collect();
        anyhow::ensure!(
            meta.len() >= 5,
            "unexpected `git {what}` raw record {info:?}: expected at least 5 metadata fields"
        );
        let (dst_mode, src_sha, dst_sha, status) = (meta[1], meta[2], meta[3], meta[4]);
        let path = fields.next().with_context(|| {
            format!("truncated `git {what}` raw record {info:?}: missing path field")
        })?;
        // Rename/copy records carry `<src-path>\0<dst-path>`; the destination
        // path is the one the resulting tree uses.
        let dst_path = if status.starts_with('R') || status.starts_with('C') {
            fields.next().with_context(|| {
                format!("truncated `git {what}` raw record {info:?}: missing destination path")
            })?
        } else {
            path
        };
        // Only a gitlink the destination tree actually carries can poison the
        // superproject: a removed submodule (all-zero destination) or an
        // unchanged pointer needs no publication check.
        if dst_mode != GITLINK_TREE_MODE || dst_sha == src_sha {
            continue;
        }
        if dst_sha.bytes().all(|byte| byte == b'0') {
            continue;
        }
        bumps.push(GitlinkBump {
            submodule_path: dst_path.to_string(),
            target_sha: dst_sha.to_string(),
        });
    }
    Ok(bumps)
}

fn git_merge_base(repo: &Path, first: &str, second: &str) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["merge-base", first, second])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.is_empty() { None } else { Some(sha) }
}

/// Gitlink values `branch` introduces relative to `base`.
///
/// The comparison point is `git merge-base <base> <branch>` (falling back to
/// `base`) so a pointer that moved on the *base* side is never misattributed to
/// the reviewer; the push guard is what catches an unpublished gitlink that was
/// already sitting on the invoking branch.
fn gitlink_bumps_introduced_by_branch(
    repo: &Path,
    base: &str,
    branch: &str,
) -> anyhow::Result<Vec<GitlinkBump>> {
    let comparison_base = git_merge_base(repo, base, branch).unwrap_or_else(|| base.to_string());
    let what = format!("diff --raw {comparison_base} {branch}");
    let raw = run_git_read(
        repo,
        &[
            "diff",
            "--raw",
            "-z",
            "--no-abbrev",
            "--no-renames",
            &comparison_base,
            branch,
            "--",
        ],
        &what,
    )?;
    parse_raw_gitlink_bumps(&raw, &what)
}

/// Gitlink values `commit` introduces relative to its parents (or the empty
/// tree for a root commit). `-m` splits merge commits into per-parent diffs so
/// a pointer that arrived through either side is inspected.
fn gitlink_bumps_introduced_by_commit(
    repo: &Path,
    commit: &str,
) -> anyhow::Result<Vec<GitlinkBump>> {
    let what = format!("diff-tree --raw {commit}");
    let raw = run_git_read(
        repo,
        &[
            "diff-tree",
            "--raw",
            "-z",
            "-r",
            "-m",
            "--root",
            "--no-abbrev",
            "--no-renames",
            "--no-commit-id",
            commit,
            "--",
        ],
        &what,
    )?;
    parse_raw_gitlink_bumps(&raw, &what)
}

/// Commits a push would publish: everything reachable from `HEAD` that no
/// remote-tracking ref already contains.
///
/// This is deliberately not `@{u}..HEAD`: it stays correct when the upstream
/// ref has never been fetched, it covers the case where the branch is pushed to
/// a remote other than the configured upstream, and it asks the same "not on
/// any remote" question the per-submodule check asks.
fn commits_pending_publication(repo: &Path) -> anyhow::Result<Vec<String>> {
    let raw = run_git_read(
        repo,
        ["rev-list", "--reverse", "HEAD", "--not", "--remotes", "--"].as_slice(),
        "rev-list --reverse HEAD --not --remotes",
    )?;
    Ok(String::from_utf8_lossy(&raw)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

/// Decide whether the submodule commit a gitlink points at is fetchable by
/// anyone else. See the module-section comment above for why reachability is
/// expressed as `rev-list --count <sha> --not --remotes`.
fn verify_gitlink_publication(repo_root: &Path, bump: &GitlinkBump) -> GitlinkPublication {
    let submodule_dir = repo_root.join(&bump.submodule_path);
    // The submodule must be a repository in its own right. `rev-parse
    // --show-toplevel` is the discriminating probe: for an uninitialized
    // submodule (an empty placeholder directory inside the superproject
    // worktree) git walks UP and answers with the *superproject*, so a bare
    // `--git-dir` success would silently make every later probe inspect the
    // wrong object store. Comparing the answer with the submodule directory
    // catches that, and it still works for submodules whose real git dir lives
    // in `.git/modules/<name>` because `--show-toplevel` reports the worktree.
    match std::process::Command::new("git")
        .arg("-C")
        .arg(&submodule_dir)
        .args(["rev-parse", "--show-toplevel"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
    {
        Ok(output) if output.status.success() => {
            let toplevel = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
            let same_repo = match (toplevel.canonicalize(), submodule_dir.canonicalize()) {
                (Ok(found), Ok(expected)) => found == expected,
                // Fall back to a textual comparison when canonicalization fails
                // (e.g. a path we may not stat); a mismatch still refuses.
                _ => toplevel == submodule_dir,
            };
            if !same_repo {
                return GitlinkPublication::Unverifiable(format!(
                    "{} is not an initialized submodule clone (git resolves it to the repository \
                     at {}); run `git -C {} submodule update --init {}` and retry",
                    submodule_dir.display(),
                    toplevel.display(),
                    repo_root.display(),
                    bump.submodule_path
                ));
            }
        }
        Ok(_) => {
            return GitlinkPublication::Unverifiable(format!(
                "no initialized submodule clone at {}; run \
                 `git -C {} submodule update --init {}` and retry",
                submodule_dir.display(),
                repo_root.display(),
                bump.submodule_path
            ));
        }
        Err(error) => {
            return GitlinkPublication::Unverifiable(format!("failed to run git: {error}"));
        }
    }

    // Existence first, so a vanished object is reported as such instead of as
    // `fatal: bad object` from the reachability walk below.
    let commitish = format!("{}^{{commit}}", bump.target_sha);
    match std::process::Command::new("git")
        .arg("-C")
        .arg(&submodule_dir)
        .args(["cat-file", "-e", &commitish])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
    {
        Ok(output) if output.status.success() => {}
        Ok(_) => return GitlinkPublication::MissingObject,
        Err(error) => {
            return GitlinkPublication::Unverifiable(format!(
                "failed to run git cat-file: {error}"
            ));
        }
    }

    let count = match std::process::Command::new("git")
        .arg("-C")
        .arg(&submodule_dir)
        .args([
            "rev-list",
            "--count",
            &bump.target_sha,
            "--not",
            "--remotes",
            "--",
        ])
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
    {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        Ok(output) => {
            return GitlinkPublication::Unverifiable(format!(
                "`git rev-list --count {} --not --remotes` failed: {}",
                bump.target_sha,
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Err(error) => {
            return GitlinkPublication::Unverifiable(format!(
                "failed to run git rev-list: {error}"
            ));
        }
    };
    match count.parse::<u64>() {
        Ok(0) => GitlinkPublication::Published,
        Ok(_) => GitlinkPublication::LocalOnly,
        Err(error) => GitlinkPublication::Unverifiable(format!(
            "could not parse `git rev-list --count` output {count:?}: {error}"
        )),
    }
}

fn format_gitlink_refusals(repo_root: &Path, refusals: &[GitlinkRefusal]) -> String {
    refusals
        .iter()
        .map(|refusal| {
            let submodule_dir = repo_root.join(&refusal.bump.submodule_path);
            format!(
                "  - {}: submodule {} -> {}: {}",
                refusal.origin,
                refusal.bump.submodule_path,
                refusal.bump.target_sha,
                refusal.verdict.explain(&submodule_dir, &refusal.bump.target_sha)
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Merge-path guard: refuse the coordinator merge when any reviewer branch
/// would land a submodule pointer that no submodule remote can serve.
///
/// Refusal is per-run rather than per-reviewer on purpose. `merge_review_branches`
/// merges the reviewer branches sequentially into one coordinator branch and has
/// no "skip this reviewer and keep going" outcome — its only partial outcome is
/// `ReviewMergeOutcome::Conflict`, which stops the run and hands the half-built
/// merge to the operator. Dropping just the offending reviewer would produce a
/// coordinator branch that silently lacks that reviewer's fixes while the run
/// still reports success, and merging "everything but the gitlink" would land a
/// superproject whose submodule state contradicts the code that was merged.
/// Refusing before the coordinator worktree exists leaves every reviewer branch
/// (and its workspace, because the coordinator treats a merge failure as a
/// reason to keep workspaces) intact, so the operator can publish the submodule
/// commit and re-run `ah review merge <RUN_DIR>`.
fn ensure_reviewer_gitlinks_published(
    repo_root: &Path,
    base: &str,
    targets: &[ReviewMergeBranch],
) -> anyhow::Result<()> {
    let mut refusals: Vec<GitlinkRefusal> = Vec::new();
    for target in targets {
        for bump in gitlink_bumps_introduced_by_branch(repo_root, base, &target.task_branch)? {
            let verdict = verify_gitlink_publication(repo_root, &bump);
            if verdict.is_published() {
                continue;
            }
            refusals.push(GitlinkRefusal {
                origin: format!(
                    "reviewer {} (branch {})",
                    target.reviewer, target.task_branch
                ),
                bump,
                verdict,
            });
        }
    }
    if refusals.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "refusing the coordinator merge: {count} submodule pointer bump(s) on reviewer branches \
         target a commit that is not published on any submodule remote:\n{details}\n\
         Merging them would record a superproject that points at a submodule commit nobody can \
         fetch, breaking `git submodule update` for every consumer. No reviewer branch was merged \
         and no coordinator branch was created; every reviewer branch is left intact.\n\
         Fix it either by (a) publishing the submodule commit from the workspace that created it \
         (`git -C <that-workspace>/<submodule> push <remote> <sha>:refs/heads/<branch>`, then \
         `git -C {repo}/<submodule> fetch <remote>`) and re-running `ah review merge <RUN_DIR>`, \
         or (b) dropping the gitlink change from the reviewer branch \
         (`git -C {repo} switch <reviewer-branch>`, `git checkout {base} -- <submodule>`, commit) \
         so the reviewer's fix stays inside the superproject.",
        count = refusals.len(),
        details = format_gitlink_refusals(repo_root, &refusals),
        repo = repo_root.display(),
    );
}

/// Push-path guard: refuse to publish the current branch while any commit it
/// would add to a remote bumps a submodule pointer to a commit that is not on a
/// submodule remote. This repeats the merge-path check by design — the gitlink
/// can also arrive through a manual merge, a pre-existing local commit, or the
/// no-branch patch-handoff path that pushes without a coordinator merge.
fn ensure_pushed_gitlinks_published(repo_root: &Path) -> anyhow::Result<()> {
    let pending = commits_pending_publication(repo_root)?;
    let mut inspected: BTreeSet<(String, String)> = BTreeSet::new();
    let mut refusals: Vec<GitlinkRefusal> = Vec::new();
    for commit in &pending {
        for bump in gitlink_bumps_introduced_by_commit(repo_root, commit)? {
            // The same pointer can appear in several pending commits; report it
            // once, attributed to the earliest commit that introduced it.
            if !inspected.insert((bump.submodule_path.clone(), bump.target_sha.clone())) {
                continue;
            }
            let verdict = verify_gitlink_publication(repo_root, &bump);
            if verdict.is_published() {
                continue;
            }
            refusals.push(GitlinkRefusal {
                origin: format!("commit {commit}"),
                bump,
                verdict,
            });
        }
    }
    if refusals.is_empty() {
        return Ok(());
    }
    anyhow::bail!(
        "refusing to push: {count} submodule pointer bump(s) in the commits this push would \
         publish target a commit that is not published on any submodule remote:\n{details}\n\
         A submodule commit that exists only on this machine must never leave it: the pushed \
         superproject would break `git submodule update` for every consumer. Publish the \
         submodule commit first (`git -C {repo}/<submodule> push <remote> <sha>:refs/heads/<branch>`), \
         or remove the gitlink change from the commits being pushed, then retry the push.",
        count = refusals.len(),
        details = format_gitlink_refusals(repo_root, &refusals),
        repo = repo_root.display(),
    );
}

fn build_review_shell_command(
    args: &[String],
    agent: AgentSoftware,
    cwd: &Path,
    output_file: &Path,
    status_file: &Path,
    return_cwd: &Path,
    recording_env: &[(OsString, OsString)],
) -> anyhow::Result<String> {
    let executable = review_launcher_executable(recording_env)
        .context("failed to resolve review shell ah binary")?;
    let command = format_executable_command(&executable, args)?;
    let mut recording_env = recording_env.to_vec();
    set_spawn_env_override(
        &mut recording_env,
        REVIEW_RECORDING_AH_BIN_ENV,
        executable.as_os_str(),
    );
    let env_prelude = review_shell_env_prelude(agent, &recording_env)?;
    let script = build_review_shell_script(
        &command,
        cwd,
        output_file,
        status_file,
        return_cwd,
        &env_prelude,
    )?;
    Ok(format!("sh -lc {}", shell_escape(&script)))
}

fn build_review_shell_script(
    command: &str,
    cwd: &Path,
    output_file: &Path,
    status_file: &Path,
    return_cwd: &Path,
    env_prelude: &str,
) -> anyhow::Result<String> {
    let status_tmp = status_file.with_extension("status.tmp");
    Ok(format!(
        r#"cd {cwd}
{env_prelude}export {report_env}={output_file}
{command} &
review_pid=$!
status=
while kill -0 "$review_pid" 2>/dev/null; do
  if [ -s {output_file} ]; then
    report_size_before=$(wc -c < {output_file} 2>/dev/null || printf '0')
    sleep 5
    report_size_after=$(wc -c < {output_file} 2>/dev/null || printf '0')
    if [ "$report_size_before" = "$report_size_after" ] && [ "$report_size_after" -gt 0 ]; then
      wait "$review_pid"
      status=$?
      break
    fi
  else
    sleep 2
  fi
done
if [ -z "$status" ]; then
  wait "$review_pid"
  status=$?
fi
printf '%s\n' "$status" > {status_tmp}
mv {status_tmp} {status_file}
unset {report_env}
cd {return_cwd}
echo 'ah review finished with status' "$status"
exec ${{SHELL:-sh}}"#,
        cwd = shell_escape(review_shell_path(cwd, "review workspace")?),
        env_prelude = env_prelude,
        report_env = REVIEW_ACCEPTED_REPORT_FILE_ENV,
        command = command,
        output_file = shell_escape(review_shell_path(output_file, "review report")?),
        status_tmp = shell_escape(review_shell_path(
            &status_tmp,
            "review status temporary file"
        )?),
        status_file = shell_escape(review_shell_path(status_file, "review status file")?),
        return_cwd = shell_escape(review_shell_path(return_cwd, "review return directory")?),
    ))
}

fn review_shell_env_unset_prelude(agent: AgentSoftware) -> String {
    review_shell_env_unset_prelude_for(
        REVIEW_CREDENTIAL_ENV_VARS,
        review_preserved_credential_env_vars(agent),
        |key| std::env::var_os(key).is_some(),
    )
}

fn review_shell_env_prelude(
    agent: AgentSoftware,
    recording_env: &[(OsString, OsString)],
) -> anyhow::Result<String> {
    let mut prelude = review_shell_env_unset_prelude(agent);
    prelude.push_str(&review_shell_env_export_prelude(recording_env)?);
    Ok(prelude)
}

fn review_shell_env_export_prelude(
    recording_env: &[(OsString, OsString)],
) -> anyhow::Result<String> {
    let mut prelude = String::new();
    for (key, value) in recording_env {
        let key = key.to_str().ok_or_else(|| {
            anyhow::anyhow!(
                "review environment name is not valid UTF-8 for the multiplexer command boundary: {:?}",
                key.as_os_str()
            )
        })?;
        if !is_shell_environment_name(key) {
            anyhow::bail!("review environment name is not a valid shell identifier: {key:?}");
        }
        let value = value.to_str().ok_or_else(|| {
            anyhow::anyhow!(
                "review environment value for {key} is not valid UTF-8 for the multiplexer command boundary"
            )
        })?;
        prelude.push_str("export ");
        prelude.push_str(key);
        prelude.push('=');
        prelude.push_str(&shell_escape(value));
        prelude.push('\n');
    }
    Ok(prelude)
}

fn is_shell_environment_name(value: &str) -> bool {
    let mut bytes = value.bytes();
    bytes.next().is_some_and(|first| first == b'_' || first.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

fn review_shell_path<'a>(path: &'a Path, description: &str) -> anyhow::Result<&'a str> {
    path.to_str().with_context(|| {
        format!(
            "{description} path is not valid UTF-8 for the multiplexer command boundary: {:?}",
            path.as_os_str()
        )
    })
}

fn review_shell_env_unset_prelude_for(
    keys: &[&str],
    preserved_keys: &[&str],
    is_present: impl Fn(&str) -> bool,
) -> String {
    let mut prelude = String::new();
    for key in keys {
        if !preserved_keys.contains(key) || !is_present(key) {
            prelude.push_str("unset ");
            prelude.push_str(key);
            prelude.push('\n');
        }
    }
    prelude
}

fn review_preserved_credential_env_vars(agent: AgentSoftware) -> &'static [&'static str] {
    match agent {
        AgentSoftware::Claude => &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"],
        AgentSoftware::Codex => &["OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_API_KEY_FILE"],
        AgentSoftware::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        AgentSoftware::Qwen => &["QWEN_API_KEY", "OPENAI_API_KEY"],
        AgentSoftware::Goose => &[
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GOOGLE_API_KEY",
            "GEMINI_API_KEY",
            "GOOSE_OPENAI_API_KEY",
            "GOOSE_ANTHROPIC_API_KEY",
            "GOOSE_GOOGLE_API_KEY",
            "GOOSE_GEMINI_API_KEY",
            "GOOSE_OPENROUTER_API_KEY",
            "GOOSE_PROVIDER__API_KEY",
        ],
        AgentSoftware::Opencode => &[
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "GOOGLE_API_KEY",
            "GEMINI_API_KEY",
            "OPENCODE_API_KEY",
        ],
        AgentSoftware::Copilot => &[
            "GITHUB_TOKEN",
            "GITHUB_COPILOT_TOKEN",
            "COPILOT_GITHUB_TOKEN",
        ],
        AgentSoftware::CursorCli => &["CURSOR_API_KEY", "CURSOR_AUTH_TOKEN"],
        AgentSoftware::Grok => &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY"],
        _ => &[],
    }
}

fn format_executable_command(executable: &Path, args: &[String]) -> anyhow::Result<String> {
    // Direct `Command` launches preserve an arbitrary platform path as an
    // `OsStr`. Multiplexer backends currently accept a UTF-8 shell command,
    // however, so fail closed here rather than use `Path::display()` and risk
    // executing a lossy, different path (or falling through to ambient PATH).
    let executable = executable.to_str().with_context(|| {
        format!(
            "review launcher executable path is not valid UTF-8 for the multiplexer command boundary: {:?}",
            executable.as_os_str()
        )
    })?;
    let mut rendered = shell_escape(executable);
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_escape(arg));
    }
    Ok(rendered)
}

fn shell_escape(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// One entry of `parallel-reviewers.json`.
///
/// Typed rather than assembled with `serde_json::json!` because the document has
/// grown a run-level fact -- the resolved `--loop` mode -- and a hand-built map
/// is where a field silently stops being written. The names are the ones the
/// consumers (`ah review cleanup`, `ah review merge`, the orphan sweep) already
/// read, so the shape is unchanged apart from the addition.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewManifestEntry {
    /// The reviewer this entry is about.
    pub reviewer: String,
    /// Where it worked.
    pub workspace: PathBuf,
    /// The token that releases its workspace.
    pub cleanup_token: Option<String>,
    /// The working-copy mode its workspace was prepared with.
    pub working_copy: String,
    /// The snapshot provider that prepared it.
    pub provider: String,
    /// The branch its commits are on, when it has one.
    pub task_branch: Option<String>,
    /// The commit its workspace started from.
    pub base_commit: Option<String>,
    /// Its prompt, inside the run directory.
    pub prompt_file: PathBuf,
    /// The archived copy of its prompt.
    pub prompt_archive_file: PathBuf,
    /// Its machine-readable report.
    pub report_file: PathBuf,
    /// The archived copy of its report.
    pub report_archive_file: PathBuf,
    /// The patch file a remote reviewer hands back, when it is one.
    pub remote_patch_file: Option<PathBuf>,
    /// The file carrying its wrapper exit code.
    pub status_file: PathBuf,
    /// The run's resolved `--loop` mode (`specs/Long-Horizon-Task-Execution.md`
    /// section "Axis A").
    ///
    /// A run-level fact on a per-reviewer entry, because the manifest is an
    /// array and this is the document `ah review` calls its run manifest. It is
    /// written so an outcome can be attributed to a mode after the fact, which
    /// is the whole reason the point is selectable.
    pub loop_mode: String,
}

fn write_parallel_manifest(
    run_dir: &Path,
    plans: &[ParallelReviewerRun],
    loop_mode: LoopMode,
) -> anyhow::Result<()> {
    let manifest = plans
        .iter()
        .map(|plan| ReviewManifestEntry {
            reviewer: plan.reviewer.clone(),
            workspace: plan.workspace.exec_path.clone(),
            cleanup_token: plan.workspace.cleanup_token.clone(),
            working_copy: plan.workspace.working_copy.clone(),
            provider: plan.workspace.provider.clone(),
            task_branch: plan.workspace.task_branch.clone(),
            base_commit: plan.workspace.base_commit.clone(),
            prompt_file: plan.prompt_file.clone(),
            prompt_archive_file: plan.archived_prompt_file.clone(),
            report_file: plan.output_file.clone(),
            report_archive_file: plan.archived_output_file.clone(),
            remote_patch_file: plan.remote_patch_file.clone(),
            status_file: plan.status_file.clone(),
            loop_mode: loop_mode.as_str().to_string(),
        })
        .collect::<Vec<_>>();
    let path = run_dir.join("parallel-reviewers.json");
    write_owner_only_file(&path, review_manifest_document(&manifest)?)
        .with_context(|| format!("failed to write parallel manifest {}", path.display()))
}

/// Serialize the run manifest.
///
/// Split from the write so the run-level facts the document records -- the
/// resolved `--loop` mode among them -- can be pinned without a live reviewer
/// fan-out, which needs workspaces and paid agents.
pub fn review_manifest_document(entries: &[ReviewManifestEntry]) -> anyhow::Result<String> {
    serde_json::to_string_pretty(entries).context("failed to serialize the review run manifest")
}

fn get_diff(target: Option<&str>, pathspecs: &[PathBuf]) -> anyhow::Result<String> {
    if let Some(range) = target {
        return run_git(&["diff", range], pathspecs);
    }

    let staged = run_git(&["diff", "--cached"], pathspecs)?;
    if !staged.trim().is_empty() {
        return Ok(staged);
    }

    let unstaged = run_git(&["diff"], pathspecs)?;
    if !unstaged.trim().is_empty() {
        return Ok(unstaged);
    }

    run_git(&["diff", "HEAD~1..HEAD"], pathspecs)
}

fn get_diff_stat(target: Option<&str>, pathspecs: &[PathBuf]) -> anyhow::Result<String> {
    if let Some(range) = target {
        return run_git(&["diff", "--stat", range], pathspecs);
    }

    let staged = run_git(&["diff", "--cached", "--stat"], pathspecs)?;
    if !staged.trim().is_empty() {
        return Ok(staged);
    }

    let unstaged = run_git(&["diff", "--stat"], pathspecs)?;
    if !unstaged.trim().is_empty() {
        return Ok(unstaged);
    }

    run_git(&["diff", "--stat", "HEAD~1..HEAD"], pathspecs)
}

fn changed_files(target: Option<&str>, pathspecs: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    if let Some(range) = target {
        return git_lines(&["diff", "--name-only", range], pathspecs);
    }

    let staged = git_lines(&["diff", "--cached", "--name-only"], pathspecs)?;
    if !staged.is_empty() {
        return Ok(staged);
    }

    let unstaged = git_lines(&["diff", "--name-only"], pathspecs)?;
    if !unstaged.is_empty() {
        return Ok(unstaged);
    }

    git_lines(&["diff", "--name-only", "HEAD~1..HEAD"], pathspecs)
}

/// Run a git command and capture stdout.
fn run_git(args: &[&str], pathspecs: &[PathBuf]) -> anyhow::Result<String> {
    let output = git_command(args, pathspecs).output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("git {} failed: {}", args.join(" "), stderr.trim());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn git_lines(args: &[&str], pathspecs: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    Ok(run_git(args, pathspecs)?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

fn git_command(args: &[&str], pathspecs: &[PathBuf]) -> std::process::Command {
    let mut command = std::process::Command::new("git");
    command.args(args);
    if !pathspecs.is_empty() {
        command.arg("--");
        command.args(pathspecs.iter().map(|path| path.as_os_str()));
    }
    command
}

fn git_repo_root() -> anyhow::Result<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .context("failed to run git rev-parse --show-toplevel")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!("failed to locate git repository root: {}", stderr.trim());
    }
    Ok(PathBuf::from(
        String::from_utf8_lossy(&output.stdout).trim(),
    ))
}

fn tracked_files(pathspecs: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    git_lines(&["ls-files"], pathspecs)
}

fn normalize_reviewer_name(name: &str) -> String {
    name.trim().replace('_', "-").to_ascii_lowercase()
}

fn all_reviewer_names() -> Vec<&'static str> {
    vec![
        "goal-adherence",
        "test-integrity",
        "security",
        "security-suite",
        "security-access-control",
        "security-auth",
        "security-execution-boundaries",
        "security-injection",
        "security-secrets",
        "security-lifecycle",
        "dependency-hygiene",
        "architecture",
        "duplication",
        "performance",
        "concurrency",
        "idioms",
        "compatibility",
        "corner-cases",
        "accessibility",
    ]
}

fn reviewer_prompt_names(reviewer: &str) -> Option<Vec<&'static str>> {
    match reviewer {
        "goal-adherence" => Some(vec!["Goal-Adherence-Reviewer"]),
        "test-integrity" => Some(vec!["Test-Integrity-Reviewer"]),
        "security" => Some(vec!["Security-Reviewer"]),
        "security-access-control" => Some(vec![
            "Security-Reviewer",
            "Security-Access-Control-Reviewer",
        ]),
        "security-auth" => Some(vec!["Security-Reviewer", "Security-Auth-Reviewer"]),
        "security-execution-boundaries" => Some(vec![
            "Security-Reviewer",
            "Security-Execution-Boundaries-Reviewer",
        ]),
        "security-injection" => Some(vec!["Security-Reviewer", "Security-Injection-Reviewer"]),
        "security-secrets" => Some(vec!["Security-Reviewer", "Security-Secrets-Reviewer"]),
        "security-lifecycle" => Some(vec!["Security-Reviewer", "Security-Lifecycle-Reviewer"]),
        "dependency-hygiene" => Some(vec!["Dependency-Hygiene-Reviewer"]),
        "architecture" => Some(vec!["Architecture-Layering-Reviewer"]),
        "duplication" => Some(vec!["Duplication-DRY-Reviewer"]),
        "performance" => Some(vec!["Performance-Reviewer"]),
        "concurrency" => Some(vec!["Concurrency-Reviewer"]),
        "idioms" => Some(vec!["Idioms-Conventions-Reviewer"]),
        "compatibility" => Some(vec!["Compatibility-Policy-Reviewer"]),
        "corner-cases" => Some(vec!["Corner-Cases-Reviewer"]),
        "accessibility" => Some(vec!["Accessibility-Reviewer"]),
        _ => None,
    }
}

fn build_changes_summary(
    target: Option<&str>,
    diff_stat: &str,
    changed_files: &[String],
    pathspecs: &[PathBuf],
) -> String {
    let mut summary = String::new();
    match target {
        Some(target) => {
            summary.push_str("Git changes review for ");
            summary.push_str(target);
            summary.push('\n');
        }
        None => summary.push_str("Git changes review\n"),
    }
    if !pathspecs.is_empty() {
        summary.push_str("Path filter: ");
        summary.push_str(&format_path_filter(pathspecs));
        summary.push('\n');
    }
    if !diff_stat.trim().is_empty() {
        summary.push_str(diff_stat.trim());
        summary.push('\n');
    }
    summary.push_str(&format!("Changed files: {}", changed_files.len()));
    summary
}

fn format_path_filter(pathspecs: &[PathBuf]) -> String {
    pathspecs
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_file_list(files: &[String], byte_limit: usize) -> String {
    if files.is_empty() {
        return "(No files listed)\n".to_string();
    }

    let mut rendered = String::new();
    let mut rendered_count = 0usize;
    for file in files {
        let line = format!("- {file}\n");
        if rendered.len() + line.len() > byte_limit {
            break;
        }
        rendered.push_str(&line);
        rendered_count += 1;
    }

    if rendered_count < files.len() {
        rendered.push_str(&format!(
            "- ... {} additional file(s) omitted from prompt inventory; use repository search tools for the full list.\n",
            files.len() - rendered_count
        ));
    }

    rendered
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewSubjectKind {
    Changes,
    Codebase,
}

#[derive(Debug, Clone)]
struct ReviewSubject {
    kind: ReviewSubjectKind,
    summary: String,
    file_list: Vec<String>,
    diff: Option<String>,
}

impl ReviewSubject {
    fn scope_label(&self) -> &'static str {
        match self.kind {
            ReviewSubjectKind::Changes => "changed code",
            ReviewSubjectKind::Codebase => "codebase",
        }
    }

    fn is_empty_changeset(&self) -> bool {
        matches!(self.kind, ReviewSubjectKind::Changes)
            && self.diff.as_deref().is_none_or(|diff| diff.trim().is_empty())
    }
}

#[derive(Debug, Clone)]
struct ReviewerPrompt {
    reviewer: String,
    body: String,
    output_file: PathBuf,
}

#[derive(Debug, Clone)]
struct ReviewerRun {
    reviewer: String,
    prompt_file: PathBuf,
    output_file: PathBuf,
}

#[derive(Debug)]
struct PreparedReviewWorkspace {
    exec_path: PathBuf,
    cleanup_token: Option<String>,
    working_copy: String,
    provider: String,
    task_branch: Option<String>,
    /// The git commit at HEAD when the workspace was prepared. Used by the
    /// fix-without-commit guard (`validate_workspace_has_commit_for_fixes`)
    /// and by the coordinator merge step to know which range to consider
    /// "the reviewer's commits". Empty when no provider was available.
    base_commit: Option<String>,
}

#[derive(Debug)]
struct ParallelReviewerRun {
    reviewer: String,
    workspace: PreparedReviewWorkspace,
    prompt_file: PathBuf,
    archived_prompt_file: PathBuf,
    output_file: PathBuf,
    archived_output_file: PathBuf,
    remote_patch_file: Option<PathBuf>,
    status_file: PathBuf,
    agent: AgentSoftware,
    args: Vec<String>,
    command: String,
    recording_env: Vec<(OsString, OsString)>,
    /// Owns the temporary selected-account registry for initial execution and
    /// every schema-gate retry. It is intentionally absent from the manifest.
    _credential_projection: Option<ReviewCredentialProjection>,
}

fn reviewer_cancellation_policy_for_plan(plan: &ParallelReviewerRun) -> ReviewerCancellationPolicy {
    if plan.remote_patch_file.is_some() {
        ReviewerCancellationPolicy::AwaitProcessExit
    } else {
        ReviewerCancellationPolicy::TerminateProcessTree
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ReviewReport {
    #[allow(dead_code)]
    summary: Option<String>,
    #[serde(default)]
    #[allow(dead_code)]
    fixes_applied: Vec<Value>,
    #[serde(default)]
    blocking_issues: Vec<Value>,
    #[serde(default)]
    #[allow(dead_code)]
    warnings: Vec<Value>,
    verdict: Option<String>,
}

impl ReviewReport {
    fn is_passing(&self) -> bool {
        self.blocking_issues.is_empty()
            && self
                .verdict
                .as_deref()
                .is_some_and(|verdict| verdict.eq_ignore_ascii_case("pass"))
    }
}

fn validate_review_report(reviewer: &str, report: &ReviewReport) -> anyhow::Result<()> {
    if is_security_reviewer(reviewer) {
        validate_security_review_report(report)?;
    }
    Ok(())
}

fn workspace_has_commits_since(workspace: &Path, base: &str) -> anyhow::Result<bool> {
    let range = format!("{base}..HEAD");
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["log", "--pretty=%H", &range])
        .output()
        .with_context(|| {
            format!(
                "failed to run git log {range} in reviewer workspace {}",
                workspace.display()
            )
        })?;
    if !output.status.success() {
        anyhow::bail!(
            "reviewer workspace at {} could not be diffed against base {base}: {}",
            workspace.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line| !line.trim().is_empty()))
}

fn apply_collected_remote_patch_if_needed(
    reviewer: &str,
    workspace: &Path,
    base_commit: Option<&str>,
    remote_patch_file: Option<&Path>,
    report: &ReviewReport,
) -> anyhow::Result<()> {
    if report.fixes_applied.is_empty() {
        return Ok(());
    }
    let Some(base) = base_commit else {
        return Ok(());
    };
    let Some(patch_file) = remote_patch_file else {
        return Ok(());
    };
    if workspace_has_commits_since(workspace, base)?
        && missing_claimed_fix_paths(workspace, base, report)?.is_empty()
    {
        return Ok(());
    }

    validate_remote_patch_handoff_for_fixes(reviewer, base_commit, remote_patch_file, report)?;

    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["am", "--3way"])
        .arg(patch_file)
        .output()
        .with_context(|| {
            format!(
                "failed to run git am for collected remote reviewer patch {} in {}",
                patch_file.display(),
                workspace.display()
            )
        })?;
    if !output.status.success() {
        let _ = std::process::Command::new("git")
            .arg("-C")
            .arg(workspace)
            .args(["am", "--abort"])
            .status();
        anyhow::bail!(
            "{reviewer} reviewer produced collected patch {}, but applying it to {} failed:\nstdout:\n{}\nstderr:\n{}",
            patch_file.display(),
            workspace.display(),
            String::from_utf8_lossy(&output.stdout).trim(),
            String::from_utf8_lossy(&output.stderr).trim(),
        );
    }

    if !workspace_has_commits_since(workspace, base)? {
        anyhow::bail!(
            "{reviewer} reviewer collected patch {} applied without producing a commit beyond base {base}",
            patch_file.display(),
        );
    }

    Ok(())
}

fn validate_remote_patch_handoff_for_fixes(
    reviewer: &str,
    base_commit: Option<&str>,
    remote_patch_file: Option<&Path>,
    report: &ReviewReport,
) -> anyhow::Result<()> {
    if report.fixes_applied.is_empty() {
        return Ok(());
    }
    let Some(base) = base_commit else {
        return Ok(());
    };
    let Some(patch_file) = remote_patch_file else {
        return Ok(());
    };

    let metadata = fs::metadata(patch_file).with_context(|| {
        format!(
            "{reviewer} reviewer reported fixes from a remote VM/devcontainer, but the collected patch handoff file {} was not found",
            patch_file.display()
        )
    })?;
    if metadata.len() == 0 {
        anyhow::bail!(
            "{reviewer} reviewer reported fixes from a remote VM/devcontainer, but the collected patch handoff file {} is empty. \
             The reviewer must run `git format-patch --stdout {base}..HEAD > {}` in the remote workspace before writing the JSON report.",
            patch_file.display(),
            patch_file.display(),
        );
    }

    Ok(())
}

fn validate_or_apply_reviewer_fix_artifacts(
    reviewer: &str,
    workspace: &Path,
    base_commit: Option<&str>,
    remote_patch_file: Option<&Path>,
    report: &ReviewReport,
) -> anyhow::Result<()> {
    if remote_patch_file.is_some() {
        apply_collected_remote_patch_if_needed(
            reviewer,
            workspace,
            base_commit,
            remote_patch_file,
            report,
        )?;
    }
    validate_workspace_has_commit_for_fixes(reviewer, workspace, base_commit, report)?;
    validate_workspace_changed_paths_for_fixes(reviewer, workspace, base_commit, report)?;
    Ok(())
}

/// Fix-without-commit guard: if `fixes_applied` claims any path edits, the
/// reviewer's workspace MUST have at least one commit beyond the recorded
/// `base_commit`. Per `specs/Long-Horizon-Task-Execution.md:1072`, the
/// supervisor merges fixes from reviewer branches; if the reviewer wrote a
/// report claiming fixes but never committed them, the merge would lose every
/// edit and the user would have no idea.
///
/// `base_commit` is the snapshot HEAD recorded at workspace-prepare time
/// (see `read_workspace_head`). When it is `None` we cannot enforce the
/// guard (no git provider, or the prepare step failed to record the commit)
/// — fall back to a no-op so non-git working-copy modes (e.g. agentharborfs CoW
/// without an attached git branch) keep working.
///
/// Returns `Ok(())` when:
///   - `fixes_applied` is empty, OR
///   - `base_commit` is `None`, OR
///   - the workspace has at least one commit in `<base>..HEAD`.
///
/// Returns an error whose message names the missing commit and the
/// workspace path when the gate triggers.
fn validate_workspace_has_commit_for_fixes(
    reviewer: &str,
    workspace: &Path,
    base_commit: Option<&str>,
    report: &ReviewReport,
) -> anyhow::Result<()> {
    if report.fixes_applied.is_empty() {
        return Ok(());
    }
    let Some(base) = base_commit else {
        return Ok(());
    };
    if workspace_has_commits_since(workspace, base).with_context(|| {
        format!(
            "{reviewer} reviewer could not prove committed fixes in {}",
            workspace.display()
        )
    })? {
        return Ok(());
    }
    anyhow::bail!(
        "{reviewer} reviewer reported {} fix(es) in fixes_applied but the workspace at {} has no commits beyond base {base}. \
         The reviewer must `git add` + `git commit -m \"review({reviewer}): <summary>\"` BEFORE writing the JSON report so the supervisor can merge the fix.",
        report.fixes_applied.len(),
        workspace.display(),
    );
}

/// Build a follow-up prompt the orchestrator sends back to the reviewer when
/// `validate_workspace_has_commit_for_fixes` rejects its first report. This is
/// the spec-style nudge for the fix-without-commit case (distinct from the
/// schema-validation nudge in `format_reviewer_nudge`).
#[allow(dead_code)]
fn format_fix_without_commit_nudge(reviewer: &str, workspace: &Path) -> String {
    format!(
        "System Error: The fixes you describe in `fixes_applied` are not present as a git commit in your workspace ({}). \
         Stage them and run `git commit -m 'review({reviewer}): <summary>'` before re-writing the report.",
        workspace.display(),
    )
}

/// Hallucination guard: every `fixes_applied[].path` must correspond to a real
/// edit in the reviewer's `<base>..HEAD` diff. The 2026-05-29 platform-security
/// post-mortem (see Issue G in the platform-deployment campaign) showed a
/// `security-lifecycle` reviewer report listing five fixes whose paths were
/// NEVER touched in the workspace — either the agent fabricated the diff or
/// wrote the commit to the wrong cwd. Without this gate, hallucinated reports
/// are indistinguishable from real ones at merge time.
///
/// The validator:
/// 1. Enumerates the workspace's actual changed paths via
///    `git diff --name-only <base>..HEAD`. Submodule pointer bumps show up as
///    a single entry whose pathname is the submodule directory.
/// 2. For each `fixes_applied[].path`, checks membership in that set OR,
///    if the path lives inside a submodule whose pointer moved, recurses into
///    the submodule with `git ls-tree` (to recover the base SHA the
///    superproject recorded) and verifies the path is in the submodule's own
///    `<subbase>..<subhead>` diff.
/// 3. Returns an error listing every claimed-but-missing path so the
///    follow-up nudge can be precise.
///
/// Returns `Ok(())` when:
///   - `fixes_applied` is empty, OR
///   - `base_commit` is `None` (no-op for non-git modes, matching
///     `validate_workspace_has_commit_for_fixes`), OR
///   - every claimed path appears in the workspace's real diff.
fn validate_workspace_changed_paths_for_fixes(
    reviewer: &str,
    workspace: &Path,
    base_commit: Option<&str>,
    report: &ReviewReport,
) -> anyhow::Result<()> {
    if report.fixes_applied.is_empty() {
        return Ok(());
    }
    let Some(base) = base_commit else {
        return Ok(());
    };

    let missing = missing_claimed_fix_paths(workspace, base, report)?;
    if missing.is_empty() {
        return Ok(());
    }

    anyhow::bail!(
        "{reviewer} reviewer report lists {n} fix path(s) that are not present in the workspace's actual git diff against base {base} at {workspace}: [{paths}]. \
         Either make the edit in this turn and commit it, or remove the bogus entries from fixes_applied.",
        n = missing.len(),
        workspace = workspace.display(),
        paths = missing.join(", "),
    );
}

fn claimed_fix_paths(report: &ReviewReport) -> Vec<String> {
    let mut claimed_paths = Vec::new();
    for fix in &report.fixes_applied {
        if let Some(path) = fix.get("path").and_then(Value::as_str) {
            let trimmed = path.trim();
            if trimmed.is_empty() {
                continue;
            }
            let normalized = trimmed.trim_start_matches("./").to_string();
            claimed_paths.push(normalized);
        }
    }
    claimed_paths
}

/// Coerce a claimed fix path to the forward-slash form `git diff --name-only`
/// emits on every platform, so comparisons against the changed-paths set are
/// not tripped by a purely cosmetic separator mismatch when a report authored
/// on Windows arrives with backslash separators.
fn normalize_claimed_path_for_comparison(claimed: &str) -> String {
    claimed.replace('\\', "/")
}

fn missing_claimed_fix_paths(
    workspace: &Path,
    base: &str,
    report: &ReviewReport,
) -> anyhow::Result<Vec<String>> {
    let claimed_paths = claimed_fix_paths(report);
    if claimed_paths.is_empty() {
        return Ok(Vec::new());
    }
    let changed = collect_workspace_changed_paths(workspace, base).with_context(|| {
        format!(
            "failed to enumerate reviewer workspace diff against base {base} at {}",
            workspace.display()
        )
    })?;

    let mut missing: Vec<String> = Vec::new();
    for claimed in &claimed_paths {
        let comparison_key = normalize_claimed_path_for_comparison(claimed);
        if changed.contains(&comparison_key) {
            continue;
        }
        match claimed_path_inside_changed_submodule(workspace, base, &comparison_key, &changed)? {
            SubmodulePathStatus::PresentInSubmoduleDiff => continue,
            SubmodulePathStatus::NotASubmodulePath => {}
            SubmodulePathStatus::SubmoduleUnchanged
            | SubmodulePathStatus::MissingFromSubmoduleDiff => {}
        }
        // Preserve the reviewer's own spelling in the error message so the
        // guidance quoted back is a byte-for-byte match of what they wrote —
        // helpful when debugging a hallucination.
        missing.push(claimed.clone());
    }
    Ok(missing)
}

/// Run `git diff --name-only <base>..HEAD` and return the set of paths it
/// reports. Submodule pointer bumps surface as a single entry whose name is
/// the submodule directory.
fn collect_workspace_changed_paths(
    workspace: &Path,
    base: &str,
) -> anyhow::Result<BTreeSet<String>> {
    let range = format!("{base}..HEAD");
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["diff", "--name-only", &range])
        .output()
        .with_context(|| {
            format!(
                "failed to run `git diff --name-only {range}` in {}",
                workspace.display()
            )
        })?;
    if !output.status.success() {
        anyhow::bail!(
            "`git diff --name-only {range}` failed in {}: {}",
            workspace.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.trim_start_matches("./").to_string())
        .collect())
}

#[derive(Debug, PartialEq)]
enum SubmodulePathStatus {
    /// The claimed path lives under a submodule whose pointer moved AND the
    /// path appears in the submodule's own `<subbase>..<subhead>` diff.
    PresentInSubmoduleDiff,
    /// The claimed path is not inside any directory that appears as a
    /// (potential) submodule entry in the superproject's diff.
    NotASubmodulePath,
    /// The claimed path's prefix is a submodule, but the submodule pointer in
    /// the superproject did NOT move — i.e. nothing was committed inside.
    SubmoduleUnchanged,
    /// Submodule pointer moved but the claimed path is not part of the
    /// submodule's diff between base and head.
    MissingFromSubmoduleDiff,
}

/// If `claimed` is `<sub>/<rest>` for some `<sub>` that appears in the
/// superproject's changed-path set as a submodule pointer bump, recurse into
/// `<workspace>/<sub>` with `git ls-tree <superbase>` to recover the
/// submodule's base SHA, confirms the current superproject gitlink moved, and
/// then verifies `<rest>` shows up in the checked-out submodule's
/// `<subbase>..HEAD` diff. This is the submodule-aware branch of the
/// hallucination guard.
fn claimed_path_inside_changed_submodule(
    workspace: &Path,
    superbase: &str,
    claimed: &str,
    superproject_changed: &BTreeSet<String>,
) -> anyhow::Result<SubmodulePathStatus> {
    // Find the longest changed-path prefix of `claimed` that could be a
    // submodule directory. We iterate over the changed entries (typically
    // small) and pick the one that is a strict directory prefix of `claimed`.
    let mut sub_dir: Option<&str> = None;
    for entry in superproject_changed {
        let prefix = format!("{entry}/");
        if claimed.starts_with(&prefix) {
            // Prefer the longest match (handles nested submodules).
            if sub_dir.is_none_or(|cur| entry.len() > cur.len()) {
                sub_dir = Some(entry.as_str());
            }
        }
    }
    let Some(sub_dir) = sub_dir else {
        return Ok(SubmodulePathStatus::NotASubmodulePath);
    };

    // Confirm the changed entry is actually a submodule (gitlink, mode
    // 160000) at both ends. We use `git ls-tree` so this works without
    // relying on .gitmodules being present in the worktree.
    let subbase = match read_submodule_sha(workspace, superbase, sub_dir)? {
        Some(sha) => sha,
        None => return Ok(SubmodulePathStatus::NotASubmodulePath),
    };
    let subhead = match read_submodule_sha(workspace, "HEAD", sub_dir)? {
        Some(sha) => sha,
        None => return Ok(SubmodulePathStatus::NotASubmodulePath),
    };
    if subbase == subhead {
        return Ok(SubmodulePathStatus::SubmoduleUnchanged);
    }

    let sub_root = workspace.join(sub_dir);
    if !sub_root.exists() {
        // The submodule isn't checked out in this workspace — we can't
        // resolve the inner diff. Treat as a missing claim so the reviewer
        // is nudged.
        return Ok(SubmodulePathStatus::MissingFromSubmoduleDiff);
    }
    let checked_out_subhead = match read_git_head(&sub_root)? {
        Some(sha) => sha,
        None => return Ok(SubmodulePathStatus::MissingFromSubmoduleDiff),
    };
    if checked_out_subhead != subhead {
        // The committed superproject gitlink and the checked-out submodule
        // disagree. Keep the guard strict: validate only the exact submodule
        // commit the superproject records.
        return Ok(SubmodulePathStatus::MissingFromSubmoduleDiff);
    }

    let sub_range = format!("{subbase}..HEAD");
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(&sub_root)
        .args(["diff", "--name-only", &sub_range])
        .output()
        .with_context(|| {
            format!(
                "failed to run `git diff --name-only {sub_range}` inside submodule {}",
                sub_root.display()
            )
        })?;
    if !output.status.success() {
        // If we cannot diff inside the submodule (e.g. base SHA is unknown
        // because the submodule was shallow-cloned), be conservative and
        // treat the claim as unverified. This avoids silently green-lighting
        // a possibly hallucinated fix.
        return Ok(SubmodulePathStatus::MissingFromSubmoduleDiff);
    }
    let rest = &claimed[sub_dir.len() + 1..];
    let found = String::from_utf8_lossy(&output.stdout).lines().any(|line| line.trim() == rest);
    if found {
        Ok(SubmodulePathStatus::PresentInSubmoduleDiff)
    } else {
        Ok(SubmodulePathStatus::MissingFromSubmoduleDiff)
    }
}

fn read_git_head(repo: &Path) -> anyhow::Result<Option<String>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .with_context(|| format!("failed to run `git rev-parse HEAD` in {}", repo.display()))?;
    if !output.status.success() {
        return Ok(None);
    }
    let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if sha.is_empty() {
        Ok(None)
    } else {
        Ok(Some(sha))
    }
}

/// Read the SHA the superproject's tree at `treeish` records for the gitlink
/// at `sub_dir`. Returns `Ok(None)` when the entry exists but is not a
/// gitlink (mode 160000), and an error if the git invocation itself fails.
fn read_submodule_sha(
    workspace: &Path,
    treeish: &str,
    sub_dir: &str,
) -> anyhow::Result<Option<String>> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(workspace)
        .args(["ls-tree", treeish, "--", sub_dir])
        .output()
        .with_context(|| {
            format!(
                "failed to run `git ls-tree {treeish} -- {sub_dir}` in {}",
                workspace.display()
            )
        })?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    // Format: `<mode> <type> <sha>\t<path>`. We want mode 160000 (commit).
    for line in stdout.lines() {
        let mut parts = line.splitn(2, '\t');
        let meta = parts.next().unwrap_or("");
        let mut fields = meta.split_whitespace();
        let mode = fields.next().unwrap_or("");
        let kind = fields.next().unwrap_or("");
        let sha = fields.next().unwrap_or("");
        if mode == "160000" && kind == "commit" && !sha.is_empty() {
            return Ok(Some(sha.to_string()));
        }
    }
    Ok(None)
}

/// Build the follow-up prompt the gate sends when
/// `validate_workspace_changed_paths_for_fixes` rejects a report. It lists
/// each claimed-but-missing path verbatim and gives the reviewer the two
/// recovery paths spelled out in Issue G.
#[allow(dead_code)]
fn format_hallucination_nudge(
    reviewer: &str,
    workspace: &Path,
    missing_paths: &[String],
) -> String {
    let listed = missing_paths.iter().map(|p| format!("  - {p}")).collect::<Vec<_>>().join("\n");
    format!(
        "System Error: The `fixes_applied` entries you reported include paths that are not present in your workspace's git diff. \
         The {reviewer} reviewer workspace ({workspace}) shows no edits to the following claimed path(s):\n{listed}\n\
         Either (a) actually make the edit in this turn and `git add` + `git commit -m \"review({reviewer}): <summary>\"`, \
         or (b) remove the bogus entries from `fixes_applied` and re-write the report.",
        workspace = workspace.display(),
    )
}

fn is_security_reviewer(reviewer: &str) -> bool {
    reviewer == "security" || reviewer.starts_with("security-")
}

fn validate_security_review_report(report: &ReviewReport) -> anyhow::Result<()> {
    if !report.is_passing() {
        return Ok(());
    }

    for (index, fix) in report.fixes_applied.iter().enumerate() {
        let verification = fix.get("verification").and_then(Value::as_str).unwrap_or("").trim();
        if !security_fix_verification_is_strong(verification) {
            let path = fix.get("path").and_then(Value::as_str).unwrap_or("<unknown>");
            anyhow::bail!(
                "security fix #{index} for {path} does not cite automated verification; \
                 security fixes must be proven by a regression test or concrete test command, \
                 not manual inspection"
            );
        }
    }

    Ok(())
}

fn security_fix_verification_is_strong(verification: &str) -> bool {
    let normalized = verification.to_ascii_lowercase();
    if normalized.trim().is_empty() {
        return false;
    }

    const WEAK_MARKERS: &[&str] = &[
        "manual inspection",
        "manually inspected",
        "manual review",
        "visual inspection",
        "not run",
        "not executed",
        "could not run",
        "unable to run",
        "no test",
        "without tests",
        "n/a",
    ];
    if WEAK_MARKERS.iter().any(|marker| normalized.contains(marker)) {
        return false;
    }

    const STRONG_MARKERS: &[&str] = &[
        "automated",
        "regression test",
        "attack test",
        "negative test",
        "integration test",
        "unit test",
        "e2e test",
        "just test",
        "cargo test",
        "nextest",
        "pytest",
        "npm test",
        "yarn test",
        "pnpm test",
        "go test",
        "rspec",
    ];
    STRONG_MARKERS.iter().any(|marker| normalized.contains(marker))
}

// ---------------------------------------------------------------------------
// Gate-then-nudge retry loop for reviewer JSON schema validation.
//
// `specs/Long-Horizon-Task-Execution.md:984, 1113-1116, 1914-1920` says:
// when a reviewer ends its turn without producing a valid JSON report at
// `${output_file}`, the orchestrator MUST send an automated follow-up via ACP
// (the spec calls this a "nudge") and give the agent another turn. The retry
// budget is "configured" with an example of 3 — that is the value used here.
// After the budget is exhausted, the run is marked as an *infrastructure
// failure*, distinct from a content-failure verdict.
//
// The gate itself does not know how to wait for the next turn or how to
// deliver the prompt: it depends on a small abstraction (`ReviewerGateDriver`)
// that the production wiring (LocalTaskManager::send_prompt → ACP
// `session/prompt`, plus the wrapper-script `*.status` poller that signals
// turn-end) implements. Unit tests implement the trait with scripted
// in-memory responses so the gate's nudge-budget arithmetic can be tested
// without spawning a real agent.
// ---------------------------------------------------------------------------

/// Maximum number of nudges sent to a reviewer when its end-of-turn output
/// fails schema validation.
///
/// Cited from `specs/Long-Horizon-Task-Execution.md:1916` ("up to a
/// configured limit (e.g., 3 retries)"). Do not change this constant without
/// also updating the spec — the matching test
/// `reviewer_gate_marks_infrastructure_failure_after_three_failed_retries`
/// pins the budget at three.
///
/// The `#[allow(dead_code)]` annotation is intentional: the constant and
/// its surrounding `run_reviewer_schema_gate` / `ReviewerGateDriver` are
/// consumed today only by the gate-then-nudge unit tests in `mod tests`.
/// The production call sites (`run_single_reviewer`,
/// `run_prepared_reviewers_directly`, `wait_for_parallel_reviewers`) carry a
/// `TODO Bonus: gate-then-nudge` comment explaining why wiring is staged: it
/// needs the foreground reviewer launcher promoted to a long-lived ACP
/// session before nudges can survive the wrapper script's process kill.
#[allow(dead_code)]
pub(crate) const REVIEWER_NUDGE_BUDGET: usize = 3;

/// Exact nudge text mandated by
/// `specs/Long-Horizon-Task-Execution.md:1915`. The reviewer agent must
/// receive this verbatim (modulo `${output_file}` and `<ValidationErrors>`
/// substitution) so it can act on a predictable signal. Using `concat!` keeps
/// the source close to the spec text and makes accidental rewording fail at
/// compile time.
#[allow(dead_code)]
fn format_reviewer_nudge(output_file: &Path, validation_errors: &str) -> String {
    // NOTE: keep this string in lockstep with the spec quote. The
    // gate-then-nudge unit tests substring-match "System Error" and
    // "valid JSON" to detect regressions.
    let template = concat!(
        "System Error: The output file `{output_file}` was not found or ",
        "contains invalid JSON. Please ensure you write the final report ",
        "to this file matching the required schema. Errors: ",
        "{validation_errors}",
    );
    template
        .replace("{output_file}", &output_file.display().to_string())
        .replace("{validation_errors}", validation_errors)
}

const REVIEWER_NUDGE_CONTEXT_MAX_BYTES: usize = 16 * 1024;

fn reviewer_nudge_backup_path(path: &Path, attempt: usize) -> PathBuf {
    let file_name = path.file_name().and_then(|name| name.to_str()).unwrap_or("artifact");
    path.with_file_name(format!("{file_name}.attempt-{attempt}.before-nudge"))
}

fn backup_existing_reviewer_artifact(
    path: &Path,
    attempt: usize,
) -> anyhow::Result<Option<PathBuf>> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_file() => {
            let backup = reviewer_nudge_backup_path(path, attempt);
            fs::copy(path, &backup).with_context(|| {
                format!(
                    "failed to back up reviewer artifact {} before nudge attempt {attempt}",
                    path.display()
                )
            })?;
            Ok(Some(backup))
        }
        Ok(_) => Ok(None),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| {
            format!(
                "failed to inspect reviewer artifact {} before nudge attempt {attempt}",
                path.display()
            )
        }),
    }
}

fn read_text_artifact_excerpt(path: &Path, max_bytes: usize) -> anyhow::Result<Option<String>> {
    match fs::read(path) {
        Ok(bytes) => {
            let truncated = bytes.len() > max_bytes;
            let slice = &bytes[..bytes.len().min(max_bytes)];
            let mut text = String::from_utf8_lossy(slice).to_string();
            if truncated {
                use std::fmt::Write as _;
                let _ = write!(
                    text,
                    "\n\n[truncated after {max_bytes} bytes; original size {} bytes]",
                    bytes.len()
                );
            }
            Ok(Some(text))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => {
            Err(err).with_context(|| format!("failed to read reviewer artifact {}", path.display()))
        }
    }
}

fn format_reviewer_nudge_attempt_context(
    output_file: &Path,
    output_backup: Option<&Path>,
    previous_report: Option<&str>,
    remote_patch_file: Option<&Path>,
    patch_backup: Option<&Path>,
    patch_size: Option<u64>,
) -> String {
    use std::fmt::Write as _;

    let mut context = String::new();
    context.push_str("## Previous Attempt Context\n\n");
    let _ = writeln!(
        context,
        "- Previous report path: `{}`",
        output_file.display()
    );
    if let Some(backup) = output_backup {
        let _ = writeln!(context, "- Previous report backup: `{}`", backup.display());
    }
    if let Some(patch) = remote_patch_file {
        let _ = writeln!(
            context,
            "- Previous patch handoff path: `{}`",
            patch.display()
        );
        if let Some(size) = patch_size {
            let _ = writeln!(context, "- Previous patch handoff size: {size} bytes");
        }
        if let Some(backup) = patch_backup {
            let _ = writeln!(context, "- Previous patch backup: `{}`", backup.display());
        }
    }
    context.push_str(
        "\nIf the validator rejected only the report wording, keep the real committed fix and \
         patch handoff intact, then rewrite the report with concrete automated verification. \
         For security fixes, name the exact regression test or `just ...` command. Do not \
         replace a real fix report with empty `fixes_applied`, an empty patch, or a generic \
         failure report unless you have actually disproven the fix.\n",
    );
    if let Some(report) = previous_report {
        context.push_str("\nPrevious report content:\n\n```json\n");
        context.push_str(report);
        if !report.ends_with('\n') {
            context.push('\n');
        }
        context.push_str("```\n");
    }
    context
}

/// Outcome of running the reviewer schema gate.
#[derive(Debug, PartialEq)]
#[allow(dead_code)]
pub(crate) enum ReviewerGateOutcome {
    /// The reviewer produced a valid (schema-compliant) report — either on
    /// the initial turn or on one of the retry turns within the budget.
    Pass,
    /// The reviewer failed schema validation on every turn up to and
    /// including the final retry. Per spec this is reported as an
    /// *infrastructure failure*, not a content-level failed verdict.
    InfrastructureFailure {
        /// Validation error from the final attempt (the most recent
        /// `<ValidationErrors>` substitution that was nudged with).
        last_error: String,
    },
}

/// Pluggable driver injected into the gate so that the retry loop is unit
/// testable without spawning a real ACP session. Production wiring delivers
/// nudges via `LocalTaskManager::send_prompt` (which fans out to the agent's
/// `SendPrompt` subscriber → ACP `session/prompt`) and waits on the wrapper
/// script's `*.status` file for end-of-turn signals.
#[async_trait::async_trait]
#[allow(dead_code)]
pub(crate) trait ReviewerGateDriver: Send {
    /// Read and validate the current contents of the reviewer's output file.
    ///
    /// `Ok(report)` means the file exists and parses as a schema-compliant
    /// review report. `Err(msg)` means either the file is missing, the JSON
    /// is malformed, or the schema check rejected it; `msg` is interpolated
    /// into the `<ValidationErrors>` slot of the spec-mandated nudge.
    async fn read_and_validate(&mut self) -> Result<ReviewReport, String>;

    /// Deliver the spec-mandated nudge to the live reviewer session and
    /// block until the agent ends its *next* turn (so the gate can re-read
    /// the output file and check whether the nudge worked).
    async fn nudge_and_await_next_turn(&mut self, prompt: &str) -> anyhow::Result<()>;
}

/// What one reviewer's schema gate did, and what it cost.
///
/// The cost is returned rather than logged because M7's third deliverable is
/// that attempt counts are first-class in `ah session report` and `show`: a run
/// that took 2h21m and made four attempts against `REVIEWER_NUDGE_BUDGET` told
/// its caller neither number, so a slow reviewer and a retried one were the
/// same observation. A count that lives only in a `println!` leaves the two
/// surfaces nothing to agree on.
#[derive(Debug, PartialEq)]
pub(crate) struct ReviewerGateRun {
    /// Whether a valid report was ever produced.
    pub(crate) outcome: ReviewerGateOutcome,
    /// Reads-and-validates, including the first one. `1` is a reviewer that got
    /// it right first time; `1 + REVIEWER_NUDGE_BUDGET` is one that exhausted
    /// the budget.
    pub(crate) attempts: usize,
    /// Nudges actually delivered, which is `attempts - 1`.
    pub(crate) nudges_sent: usize,
    /// The budget they were spent against, carried with them so a reader is
    /// told how close the run came rather than being expected to know the
    /// constant.
    pub(crate) budget: usize,
}

/// Drive the gate-then-nudge retry loop for a single reviewer.
///
/// This is the function that replaces the historical `bail!`-on-first-failure
/// behavior of `run_prepared_reviewers_directly` / `wait_for_parallel_reviewers`.
/// Callers wire it up with a `ReviewerGateDriver` impl that knows how to read
/// the workspace report file and how to dispatch a `SendPrompt` over ACP.
#[allow(dead_code)]
pub(crate) async fn run_reviewer_schema_gate(
    output_file: &Path,
    driver: &mut dyn ReviewerGateDriver,
) -> anyhow::Result<ReviewerGateRun> {
    run_reviewer_schema_gate_recording(output_file, driver, None).await
}

/// [`run_reviewer_schema_gate`], writing what it spends into `accounting` as it
/// spends it.
///
/// ## Why it records as it goes rather than returning the total
///
/// Because the run that motivated the count never reached a return. The filed
/// defect's reviewer failed on nudge **delivery** — "failed to deliver
/// schema-validation nudge to reviewer session (attempt 1)" — which propagates
/// out of here with `?`, so a count carried only in the success value would be
/// zero for exactly the run whose retries a caller most needs to see. The
/// ledger is written before each nudge is awaited and again after each
/// validation, so whatever the gate did survives however it ended.
///
/// `accounting` is the child's name and the run's ledger. `None` for the unit
/// tests, which assert the arithmetic rather than the wiring.
pub(crate) async fn run_reviewer_schema_gate_recording(
    output_file: &Path,
    driver: &mut dyn ReviewerGateDriver,
    accounting: Option<(&str, &ReviewAttemptLedger)>,
) -> anyhow::Result<ReviewerGateRun> {
    let mut last_error = String::new();
    let mut nudges_sent = 0usize;
    let record = |attempts: usize, nudges_sent: usize| {
        if let Some((child, ledger)) = accounting {
            ledger.record(child, attempts, nudges_sent, REVIEWER_NUDGE_BUDGET);
        }
    };
    // Initial check + REVIEWER_NUDGE_BUDGET retries = 1 + 3 = 4 attempts max.
    for attempt in 0..=REVIEWER_NUDGE_BUDGET {
        record(attempt + 1, nudges_sent);
        match driver.read_and_validate().await {
            Ok(_report) => {
                return Ok(ReviewerGateRun {
                    outcome: ReviewerGateOutcome::Pass,
                    attempts: attempt + 1,
                    nudges_sent,
                    budget: REVIEWER_NUDGE_BUDGET,
                });
            }
            Err(err) => {
                last_error = err;
                if attempt == REVIEWER_NUDGE_BUDGET {
                    // All retries exhausted; surface an infrastructure failure.
                    break;
                }
                let nudge = format_reviewer_nudge(output_file, &last_error);
                // Counted before the delivery is awaited, because a nudge that
                // was attempted and failed to arrive is still budget spent.
                nudges_sent += 1;
                record(attempt + 1, nudges_sent);
                driver
                    .nudge_and_await_next_turn(&nudge)
                    .await
                    .with_context(|| {
                        format!(
                            "failed to deliver schema-validation nudge to reviewer session (attempt {})",
                            attempt + 1
                        )
                    })?;
            }
        }
    }
    record(REVIEWER_NUDGE_BUDGET + 1, nudges_sent);
    Ok(ReviewerGateRun {
        outcome: ReviewerGateOutcome::InfrastructureFailure { last_error },
        attempts: REVIEWER_NUDGE_BUDGET + 1,
        nudges_sent,
        budget: REVIEWER_NUDGE_BUDGET,
    })
}

/// Production `ReviewerGateDriver` that relaunches `ah <agent>` with the
/// original prompt file augmented by a follow-up nudge prompt. This is the
/// simpler-scope strategy preferred for Issue C: instead of converting the
/// reviewer launcher to a long-lived ACP session, we re-run the same
/// foreground launcher with the same args and a temp prompt file whose body
/// is `<original_prompt>\n\n---\n\n<nudge>` so the reviewer sees both the
/// original instructions and the System Error follow-up.
///
/// The driver also enforces agent-correctable fix artifact guards in
/// `read_and_validate`. Local reviewer workspaces must contain committed
/// fixes, while remote VM/devcontainer reviewers must at least provide the
/// requested patch handoff file. Applying that patch to the host checkout is a
/// coordinator step performed after the nudge gate accepts the report, because
/// host-side merge conflicts are not something the remote agent can repair by
/// being relaunched.
pub(crate) struct LocalReviewerGateDriver {
    reviewer: String,
    output_file: PathBuf,
    original_prompt_file: PathBuf,
    launcher_args: Vec<String>,
    cwd: PathBuf,
    base_commit: Option<String>,
    remote_patch_file: Option<PathBuf>,
    agent: AgentSoftware,
    recording_env: Vec<(OsString, OsString)>,
    /// Nudges sent so far; the count is used to disambiguate the temporary
    /// nudge prompt files written for each retry so we don't trample the
    /// previous turn's prompt while it is still being read.
    nudge_count: usize,
}

pub(crate) struct LocalReviewerGateDriverParams {
    reviewer: String,
    output_file: PathBuf,
    original_prompt_file: PathBuf,
    launcher_args: Vec<String>,
    cwd: PathBuf,
    base_commit: Option<String>,
    remote_patch_file: Option<PathBuf>,
    agent: AgentSoftware,
    recording_env: Vec<(OsString, OsString)>,
}

impl LocalReviewerGateDriver {
    pub(crate) fn new(params: LocalReviewerGateDriverParams) -> Self {
        Self {
            reviewer: params.reviewer,
            output_file: params.output_file,
            original_prompt_file: params.original_prompt_file,
            launcher_args: params.launcher_args,
            cwd: params.cwd,
            base_commit: params.base_commit,
            remote_patch_file: params.remote_patch_file,
            agent: params.agent,
            recording_env: params.recording_env,
            nudge_count: 0,
        }
    }

    /// Replace the `--prompt-file <path>` argument in `launcher_args` with
    /// `replacement`. Returns the rewritten args, leaving the original
    /// untouched so each retry can target a fresh nudge prompt file.
    fn args_with_prompt_file(&self, replacement: &Path) -> Vec<String> {
        let mut out = self.launcher_args.clone();
        for idx in 0..out.len() {
            if out[idx] == "--prompt-file" && idx + 1 < out.len() {
                out[idx + 1] = replacement.display().to_string();
                return out;
            }
        }
        // No `--prompt-file` was present (shouldn't happen for review
        // launches, but be defensive): append one.
        out.push("--prompt-file".to_string());
        out.push(replacement.display().to_string());
        out
    }
}

#[async_trait::async_trait]
impl ReviewerGateDriver for LocalReviewerGateDriver {
    async fn read_and_validate(&mut self) -> Result<ReviewReport, String> {
        let report = match read_review_report(&self.output_file) {
            Ok(report) => report,
            Err(err) => return Err(format!("{err:#}")),
        };
        if let Err(err) = validate_review_report(&self.reviewer, &report) {
            return Err(format!("{err:#}"));
        }
        if self.remote_patch_file.is_some() {
            if let Err(err) = validate_remote_patch_handoff_for_fixes(
                &self.reviewer,
                self.base_commit.as_deref(),
                self.remote_patch_file.as_deref(),
                &report,
            ) {
                return Err(format!("{err:#}"));
            }
            return Ok(report);
        }
        if let Err(err) = validate_workspace_has_commit_for_fixes(
            &self.reviewer,
            &self.cwd,
            self.base_commit.as_deref(),
            &report,
        ) {
            return Err(format!("{err:#}"));
        }
        // Hallucination guard (Issue G): the schema + commit-presence guards
        // both pass when the reviewer made *some* commit, even if the
        // claimed paths do not match the actual diff. Cross-check
        // `fixes_applied[].path` against `git diff --name-only <base>..HEAD`
        // (with submodule-aware recursion) and reject when a claimed path
        // is absent from the real change set.
        if let Err(err) = validate_workspace_changed_paths_for_fixes(
            &self.reviewer,
            &self.cwd,
            self.base_commit.as_deref(),
            &report,
        ) {
            return Err(format!("{err:#}"));
        }
        Ok(report)
    }

    async fn nudge_and_await_next_turn(&mut self, nudge: &str) -> anyhow::Result<()> {
        self.nudge_count += 1;
        let output_backup = backup_existing_reviewer_artifact(&self.output_file, self.nudge_count)?;
        let previous_report =
            read_text_artifact_excerpt(&self.output_file, REVIEWER_NUDGE_CONTEXT_MAX_BYTES)?;
        let patch_size = self
            .remote_patch_file
            .as_ref()
            .and_then(|path| fs::metadata(path).ok())
            .filter(|metadata| metadata.is_file())
            .map(|metadata| metadata.len());
        let patch_backup = match self.remote_patch_file.as_deref() {
            Some(path) => backup_existing_reviewer_artifact(path, self.nudge_count)?,
            None => None,
        };
        let attempt_context = format_reviewer_nudge_attempt_context(
            &self.output_file,
            output_backup.as_deref(),
            previous_report.as_deref(),
            self.remote_patch_file.as_deref(),
            patch_backup.as_deref(),
            patch_size,
        );
        // Build a follow-up prompt file alongside the original so the
        // reviewer sees the same instructions plus the System Error
        // message. We write into the prompt file's parent directory to
        // keep the file inside the workspace the agent has access to.
        let parent = self
            .original_prompt_file
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        fs::create_dir_all(&parent)
            .with_context(|| format!("failed to create nudge prompt dir {}", parent.display()))?;
        let nudge_path = parent.join(format!(
            "{}.nudge-{}.prompt.md",
            self.reviewer, self.nudge_count
        ));
        let original_body = fs::read_to_string(&self.original_prompt_file).with_context(|| {
            format!(
                "failed to re-read original prompt {} for nudge",
                self.original_prompt_file.display()
            )
        })?;
        let body = format!(
            "{original}\n\n---\n\n# SYSTEM FOLLOW-UP (attempt #{n})\n\n{nudge}\n\n{attempt_context}\n",
            original = original_body,
            n = self.nudge_count,
            attempt_context = attempt_context,
        );
        write_owner_only_file(&nudge_path, body)
            .with_context(|| format!("failed to write nudge prompt {}", nudge_path.display()))?;

        let executable = review_launcher_executable(&self.recording_env)
            .context("failed to resolve review launcher ah binary")?;
        let args = self.args_with_prompt_file(&nudge_path);
        println!(
            "\n--- {} reviewer follow-up (attempt {}) ---",
            self.reviewer, self.nudge_count
        );
        println!("{}", format_command_for_display(&args));

        let mut command = Command::from(crate::agent_launchers::owned_ah_command(&executable));
        command
            .args(&args)
            .current_dir(&self.cwd)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        apply_review_recording_daemon_reviewer_env(&mut command, self.agent, &self.recording_env);
        let cancellation_policy = if self.remote_patch_file.is_some() {
            ReviewerCancellationPolicy::AwaitProcessExit
        } else {
            ReviewerCancellationPolicy::TerminateProcessTree
        };
        let status = run_reviewer_process_with_cancellation_policy(
            &mut command,
            &self.reviewer,
            &self.recording_env,
            cancellation_policy,
        )
        .await?;
        if !status.success() {
            anyhow::bail!(
                "{} reviewer follow-up exited with status {}",
                self.reviewer,
                status.display_code()
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[cfg(unix)]
    fn mode_bits(path: &Path) -> u32 {
        fs::metadata(path).expect("metadata").permissions().mode() & 0o777
    }

    fn write_test_log(test_name: &str, contents: &str) -> PathBuf {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock should be after epoch")
            .as_nanos();
        let dir = PathBuf::from("target/test-logs/ah-cli-review");
        fs::create_dir_all(&dir).expect("create test log dir");
        let path = dir.join(format!("{test_name}-{}-{now}.log", std::process::id()));
        fs::write(&path, contents).expect("write test log");
        path
    }

    fn log_failure_hint(path: &Path) -> String {
        let size = fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("test log: {} ({size} bytes)", path.display())
    }

    struct TestEnvVarGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl TestEnvVarGuard {
        fn set_path(key: &'static str, value: &Path) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }

        fn set(key: &'static str, value: &str) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }

        fn remove(key: &'static str) -> Self {
            let original = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, original }
        }
    }

    impl Drop for TestEnvVarGuard {
        fn drop(&mut self) {
            if let Some(value) = self.original.as_ref() {
                std::env::set_var(self.key, value);
            } else {
                std::env::remove_var(self.key);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Execution-target guard for `ah review`
    //
    // `build_reviewer_args` forwards `--vm-orchestrator`, `--vm-guest-os`,
    // `--vm-name` and `--starting-point` to every reviewer while
    // `review_launcher_sandbox_type` still defaults to `local`, so a campaign
    // asking for VM-isolated reviewers used to fan out N host-side agents with
    // nothing reported. `validate_review_configuration` runs in
    // `ReviewInvocation::run` before the run directory is created, before the
    // recording daemon starts, and before any worktree or reviewer process
    // exists, so these cells pin a single refusal at that point.
    // -----------------------------------------------------------------------

    /// Create a per-test log file. Successful runs stay quiet; `ReviewFailureLog`
    /// prints the path and size when the test panics.
    fn create_review_test_log(test_name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "ah-cli-review-{test_name}-{}.log",
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&path, format!("starting {test_name}\n"))
            .expect("review test log should be created");
        path
    }

    struct ReviewFailureLog(PathBuf);

    impl Drop for ReviewFailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                use std::io::Write as _;

                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    fn append_review_test_log(path: &Path, message: &str) {
        use std::io::Write as _;

        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("review test log should remain writable");
        writeln!(file, "{message}").expect("review test log entry should be written");
    }

    /// Run the review pre-flight the way `ReviewInvocation::run` does.
    fn review_preflight(common: &ReviewCommonArgs) -> anyhow::Result<()> {
        let execution = resolve_review_execution(common, 1)?;
        validate_review_configuration(common, execution)
    }

    const REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID: &str =
        "sp-artifact-sha256-c97aba93962f6aad6afeedd30701086982c7cadd47d93e592d2b96822df337d7";

    #[test]
    fn review_refuses_vm_selectors_when_the_launcher_sandbox_is_local() {
        let log = create_review_test_log("vm-selectors-refused-on-local-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.vm_orchestrator = "qemu".to_string();
        common.vm_guest_os = "linux".to_string();
        common.vm_name = Some("ah-review-vm".to_string());
        assert_eq!(review_launcher_sandbox_type(&common), "local");

        let error = review_preflight(&common)
            .expect_err("VM selectors with a local reviewer sandbox must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(message.contains("--vm-guest-os linux"), "{message}");
        assert!(message.contains("--vm-name ah-review-vm"), "{message}");
        assert!(
            message.contains("the host-local sandbox (--sandbox-type local)"),
            "{message}"
        );
        assert!(message.contains("Pass --sandbox-type vm"), "{message}");

        append_review_test_log(&log, "local reviewer sandbox refused the VM selectors");
    }

    #[test]
    fn review_refuses_vm_selectors_when_the_reviewer_sandbox_is_disabled() {
        let log = create_review_test_log("vm-selectors-refused-with-no-sandbox");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.no_sandbox = true;
        common.vm_orchestrator = "qemu".to_string();

        let error =
            review_preflight(&common).expect_err("VM selectors with --no-sandbox must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(
            message.contains("the host itself (no sandbox is enabled)"),
            "{message}"
        );
        assert!(
            message.contains("Enable the sandbox and pass --sandbox-type vm"),
            "{message}"
        );

        append_review_test_log(&log, "--no-sandbox reviewer refused the VM selectors");
    }

    #[test]
    fn review_refuses_vm_selectors_on_a_devcontainer_launcher() {
        let log = create_review_test_log("vm-selectors-refused-on-devcontainer-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.sandbox_type = "devcontainer".to_string();
        common.vm_orchestrator = "qemu".to_string();

        let error = review_preflight(&common)
            .expect_err("VM-only selectors on a devcontainer launcher must be refused");
        let message = format!("{error:#}");
        assert!(message.contains("--vm-orchestrator qemu"), "{message}");
        assert!(
            message.contains("a devcontainer executor (--sandbox-type devcontainer)"),
            "{message}"
        );

        append_review_test_log(&log, "devcontainer launcher refused the VM-only selector");
    }

    #[test]
    fn review_accepts_vm_selectors_on_vm_and_remote_vm_launchers() {
        let log = create_review_test_log("vm-selectors-accepted-on-vm-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        // `remote-vm` is the alias `review_launcher_sandbox_type` normalizes to
        // `vm`; both spellings must be accepted.
        for sandbox_type in ["vm", "remote-vm"] {
            let mut common = common_args();
            common.sandbox_type = sandbox_type.to_string();
            common.vm_orchestrator = "qemu".to_string();
            common.vm_guest_os = "linux".to_string();
            common.vm_name = Some("ah-review-vm".to_string());
            common.starting_point = Some(StartingPointMode::Specific(
                ah_domain_types::starting_point::StartingPointId::new(
                    REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID,
                ),
            ));
            review_preflight(&common)
                .unwrap_or_else(|error| panic!("{sandbox_type} must be accepted: {error:#}"));
        }

        append_review_test_log(&log, "vm and remote-vm launchers accepted the VM selectors");
    }

    #[test]
    fn review_refuses_an_image_artifact_starting_point_on_a_local_launcher() {
        let log = create_review_test_log("image-artifact-starting-point-refused-on-local-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        let mut common = common_args();
        common.starting_point = Some(StartingPointMode::Specific(
            ah_domain_types::starting_point::StartingPointId::new(
                REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID,
            ),
        ));

        let error = review_preflight(&common).expect_err(
            "an image-artifact starting point with a local reviewer sandbox must be refused",
        );
        let message = format!("{error:#}");
        assert!(
            message.contains(&format!(
                "--starting-point {REVIEW_IMAGE_ARTIFACT_STARTING_POINT_ID}"
            )),
            "{message}"
        );
        assert!(
            message.contains("requires a VM or devcontainer execution target"),
            "{message}"
        );

        append_review_test_log(
            &log,
            "image-artifact starting point refused on local launcher",
        );
    }

    /// The over-refusal guard: MODE selectors and filesystem-snapshot ids drive
    /// host-local workspace provisioning and must survive untouched.
    #[test]
    fn review_keeps_accepting_starting_point_modes_on_a_local_launcher() {
        let log = create_review_test_log("starting-point-modes-accepted-on-local-launcher");
        let _failure_log = ReviewFailureLog(log.clone());

        for mode in [
            StartingPointMode::Auto,
            StartingPointMode::Clean,
            StartingPointMode::Dirty,
            StartingPointMode::Specific(ah_domain_types::starting_point::StartingPointId::new(
                "sp-host-19af3c-7",
            )),
        ] {
            let mut common = common_args();
            common.starting_point = Some(mode.clone());
            review_preflight(&common)
                .unwrap_or_else(|error| panic!("{mode:?} must stay accepted: {error:#}"));
        }

        append_review_test_log(&log, "MODE selectors and snapshot ids not over-refused");
    }

    fn common_args() -> ReviewCommonArgs {
        ReviewCommonArgs {
            loop_mode: LoopMode::Rigid,
            resolution_check: None,
            reviewers: None,
            focus: Vec::new(),
            security: false,
            security_suite: false,
            security_auth: false,
            security_access_control: false,
            security_execution_boundaries: false,
            security_injection: false,
            security_secrets: false,
            security_lifecycle: false,
            test_integrity: false,
            goal_adherence: false,
            dependency_hygiene: false,
            architecture: false,
            duplication: false,
            performance: false,
            concurrency: false,
            idioms: false,
            compatibility: false,
            corner_cases: false,
            accessibility: false,
            agent: AgentSoftware::Claude,
            model: None,
            account: None,
            accounts_strategy: None,
            no_sandbox: false,
            sandbox_type: "local".to_string(),
            allow_network: None,
            allow_containers: None,
            allow_vms: None,
            allow_kvm: None,
            vm_orchestrator: "auto".to_string(),
            vm_guest_os: "auto".to_string(),
            vm_name: None,
            starting_point: None,
            web: false,
            jobs: None,
            merge_policy: ReviewMergePolicy::Manual,
            push_policy: ReviewPushPolicy::Never,
            multiplexer: None,
            working_copy: None,
            fs_snapshots: crate::tui::FsSnapshotsType::Auto,
            home_isolation: HomeIsolationMode::Isolated,
            output_dir: None,
            prompt_dir: None,
            keep_workspaces: false,
            print_prompts: false,
            dry_run: false,
            verbose: false,
            slow_threshold: None,
            detach: crate::common_agent_flags::DetachFlags::default(),
        }
    }

    fn review_projection_layer4_params(
        repo_url: &str,
        commit: &str,
        suffix: &str,
        artifact_kind: StartingPointArtifactKind,
        environment_kind: StartingPointExecutionEnvironmentKind,
        provider: &str,
    ) -> ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
        use ah_domain_types::starting_point::{
            StartingPointArchitecture, StartingPointExecutionEnvironment,
        };

        ah_local_db::RecordLayer4BranchStartingPointArtifactParams {
            repo_url: repo_url.to_string(),
            resolved_source_commit: commit.to_string(),
            source_ref: Some("refs/heads/dev".to_string()),
            recipe_cache_key: format!("review-projection-{suffix}"),
            recipe_name: "review-projection-test".to_string(),
            mode: "clean".to_string(),
            parent_artifact_identity: "sp-artifact-sha256-layer3-parent".to_string(),
            artifact_kind,
            provider: provider.to_string(),
            provider_reference: format!("ah-review-projection-{suffix}"),
            provider_metadata: std::collections::BTreeMap::from([(
                "targetWorkspaceIdentity".to_string(),
                "/workspace".to_string(),
            )]),
            execution_environment: StartingPointExecutionEnvironment {
                kind: environment_kind,
                name: provider.to_string(),
            },
            architecture: StartingPointArchitecture {
                os: "linux".to_string(),
                arch: "x86_64".to_string(),
                variant: None,
            },
            size_bytes: 64 * 1024,
            actual_size_bytes: Some(48 * 1024),
            logical_size_bytes: Some(64 * 1024),
            build_duration: Duration::from_millis(750),
            created_at: chrono::DateTime::parse_from_rfc3339("2026-08-31T13:00:00Z")
                .expect("valid timestamp")
                .with_timezone(&chrono::Utc),
        }
    }

    fn review_session_for_status(
        id: &str,
        reviewer: &str,
        status: SessionStatus,
        started_at_seconds: i64,
    ) -> Session {
        Session {
            id: id.to_string(),
            org_id: Some("00000000-0000-0000-0000-000000000000".to_string()),
            project_id: Some("ah-local-default".to_string()),
            task: ah_rest_api_contract::TaskInfo {
                prompt: review_recording_task_prompt(reviewer),
                attachments: HashMap::new(),
                labels: HashMap::new(),
            },
            agent: ah_domain_types::AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: "default".to_string(),
                count: 1,
                settings: HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            },
            runtime: ah_rest_api_contract::RuntimeConfig {
                runtime_type: ah_rest_api_contract::RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: ah_rest_api_contract::WorkspaceInfo {
                snapshot_provider: "git".to_string(),
                snapshot_preference: Vec::new(),
                mount_path: "/workspace".to_string(),
                host: None,
                devcontainer_details: None,
            },
            vcs: ah_rest_api_contract::VcsInfo {
                repo_url: None,
                branch: None,
                commit: None,
            },
            sandbox: None,
            llm_provider: None,
            status,
            created_at: chrono::DateTime::<chrono::Utc>::from_timestamp(started_at_seconds, 0)
                .expect("valid test timestamp"),
            updated_at: chrono::DateTime::<chrono::Utc>::from_timestamp(started_at_seconds, 0)
                .expect("valid test timestamp"),
            started_at: Some(
                chrono::DateTime::<chrono::Utc>::from_timestamp(started_at_seconds, 0)
                    .expect("valid test timestamp"),
            ),
            ended_at: None,
            parent_session_ids: Vec::new(),
            continues_from: None,
            forked_from: None,
            agentharborfs_branch_id: None,
            base_snapshot: None,
            starting_point_selection: None,
            starting_point_fallback_reason: None,
            head_snapshot: None,
            links: ah_rest_api_contract::SessionLinks {
                self_link: format!("/api/v1/sessions/{id}"),
                events: format!("/api/v1/sessions/{id}/events"),
                logs: format!("/api/v1/sessions/{id}/logs"),
            },
        }
    }

    #[test]
    fn review_cancellation_status_matches_newest_session_for_reviewer_prompt() {
        let sessions = [
            review_session_for_status("old", "security-lifecycle", SessionStatus::Running, 10),
            review_session_for_status("other", "security-auth", SessionStatus::Cancelled, 30),
            review_session_for_status("new", "security-lifecycle", SessionStatus::Cancelled, 20),
        ];

        let status = review_session_status_for_prompt_from_sessions(
            sessions.iter(),
            &review_recording_task_prompt("security-lifecycle"),
        );

        assert_eq!(status, Some(SessionStatus::Cancelled));
    }

    #[test]
    fn review_process_termination_is_limited_to_user_cancel_statuses() {
        assert!(review_status_requests_process_termination(
            &SessionStatus::Cancelled
        ));
        assert!(review_status_requests_process_termination(
            &SessionStatus::Stopped
        ));
        assert!(!review_status_requests_process_termination(
            &SessionStatus::Completed
        ));
        assert!(!review_status_requests_process_termination(
            &SessionStatus::Failed
        ));
        assert!(!review_status_requests_process_termination(
            &SessionStatus::Running
        ));
    }

    // Only consumed by the `#[cfg(unix)]` reviewer-cancellation/remote-stop
    // integration tests below (SIGTERM/SIGINT/child-tree cleanup).
    #[cfg(unix)]
    async fn spawn_review_session_status_server(sessions: Vec<Session>) -> (u16, JoinHandle<()>) {
        spawn_review_session_status_server_after_file(sessions, None).await
    }

    /// Serve the terminal review status only after an optional process-ready
    /// marker exists. Cancellation monitoring races the command it supervises,
    /// so process-tree tests use this gate to ensure they exercise cleanup of a
    /// child that was actually launched rather than cancelling during spawn.
    /// Both callers (the sibling `spawn_review_session_status_server` helper
    /// and `reviewer_process_cancelled_session_cleans_up_child_process_tree`)
    /// are Unix-only, so gate this helper the same way.
    #[cfg(unix)]
    async fn spawn_review_session_status_server_after_file(
        sessions: Vec<Session>,
        ready_file: Option<PathBuf>,
    ) -> (u16, JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake review REST server");
        let port = listener.local_addr().expect("fake server address").port();
        let response = ah_rest_api_contract::SessionListResponse {
            items: sessions,
            next_page: None,
            total: None,
        };
        let body = serde_json::to_vec(&response).expect("serialize fake session list");
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let body = body.clone();
                let ready_file = ready_file.clone();
                tokio::spawn(async move {
                    let mut buffer = [0_u8; 4096];
                    let _ = tokio::io::AsyncReadExt::read(&mut stream, &mut buffer).await;
                    if let Some(ready_file) = ready_file {
                        let ready = tokio::time::timeout(Duration::from_secs(1), async {
                            while !ready_file.exists() {
                                tokio::time::sleep(Duration::from_millis(10)).await;
                            }
                        })
                        .await
                        .is_ok();
                        if !ready {
                            let _ = stream
                                .write_all(
                                    b"HTTP/1.1 503 Service Unavailable\r\n\
                                      content-length: 0\r\n\
                                      connection: close\r\n\r\n",
                                )
                                .await;
                            return;
                        }
                    }
                    let headers = format!(
                        "HTTP/1.1 200 OK\r\n\
                         content-type: application/json\r\n\
                         content-length: {}\r\n\
                         connection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(headers.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        (port, handle)
    }

    #[test]
    fn review_recording_daemon_options_start_recording_rest_fleet_daemon() {
        let opts = review_recording_daemon_options_for(
            PathBuf::from("/tmp/test-ah"),
            PathBuf::from("/tmp/test-ah-daemon.log"),
            PathBuf::from("/tmp/test-server.pid"),
            PathBuf::from("/tmp/test-daemon.sock"),
            PathBuf::from("/tmp/test-sockets/acp.sock"),
            PathBuf::from("/tmp/test-sockets/task-manager.sock"),
            vec![("AH_TEST_ENV".into(), "1".into())],
        );

        assert_eq!(opts.pid_file_path, PathBuf::from("/tmp/test-server.pid"));
        assert_eq!(
            opts.control_sock_path,
            PathBuf::from("/tmp/test-daemon.sock")
        );
        assert_eq!(
            opts.overall_timeout,
            ah_server::client::DEFAULT_DAEMON_DISCOVERY_TIMEOUT
        );
        assert!(opts.spawn_env.contains(&(OsString::from("AH_TEST_ENV"), OsString::from("1"))));
        assert!(opts.spawn_env.contains(&(
            OsString::from(REVIEW_RECORDING_AH_BIN_ENV),
            OsString::from("/tmp/test-ah")
        )));
        assert!(opts.spawn_env.contains(&(
            OsString::from("AH_DAEMON_PID_FILE"),
            OsString::from("/tmp/test-server.pid")
        )));
        assert!(opts.spawn_env.contains(&(
            OsString::from("AH_DAEMON_CONTROL_SOCK"),
            OsString::from("/tmp/test-daemon.sock")
        )));
        // Values derived through `Path::join` (AH_SOCKET_DIR, AH_HOME,
        // AH_DAEMON_DB_PATH) use the host's native separator. Recompute the
        // expected OS-strings via the same PathBuf::join semantics the
        // production helper uses so the assertion checks the derivation shape
        // rather than a Unix-specific separator literal.
        let expected_socket_dir = PathBuf::from("/tmp/test-sockets/task-manager.sock")
            .parent()
            .unwrap()
            .to_path_buf();
        let expected_home = PathBuf::from("/tmp/test-server.pid")
            .parent()
            .unwrap()
            .join("review-recording-daemon");
        let expected_db = expected_home.join("daemon.sqlite");
        assert!(opts.spawn_env.contains(&(
            OsString::from("AH_SOCKET_DIR"),
            expected_socket_dir.into_os_string()
        )));
        assert!(
            opts.spawn_env
                .contains(&(OsString::from("AH_HOME"), expected_home.into_os_string()))
        );
        assert!(opts.spawn_env.contains(&(
            OsString::from("AH_DAEMON_DB_PATH"),
            expected_db.clone().into_os_string()
        )));
        assert!(opts.spawn_env.contains(&(
            OsString::from(crate::vm::recipe::STARTING_POINT_DB_URL_ENV),
            OsString::from(format!("sqlite:{}", expected_db.display()))
        )));

        let args: Vec<&OsStr> = opts.spawn_args.iter().map(OsString::as_os_str).collect();
        assert_eq!(
            args,
            vec![
                OsStr::new("/tmp/test-ah"),
                OsStr::new("--log-file"),
                OsStr::new("/tmp/test-ah-daemon.log"),
                OsStr::new("server"),
                OsStr::new("start"),
                OsStr::new("--no-access-point-loop"),
                OsStr::new("--acp-uds"),
                OsStr::new("/tmp/test-sockets/acp.sock"),
                OsStr::new("--fleet-listen"),
                OsStr::new("127.0.0.1:0"),
                OsStr::new("--rest-port"),
                OsStr::new("0"),
            ],
            "review launches must start the recording daemon shape with fleet enabled"
        );
    }

    #[tokio::test]
    async fn remote_review_projects_only_selected_provenance_into_private_child_store() {
        use ah_domain_types::starting_point::StartingPointId;

        let log = write_test_log(
            "remote-review-private-starting-point-provenance",
            "starting private provenance handoff regression\n",
        );
        let temp = tempfile::tempdir().expect("create test directory");
        let source_db = Database::open_in_memory().await.expect("open parent starting-point DB");
        let tenant = TenantContext::default();
        let source_store = StartingPointStore::for_database(&source_db, &tenant);
        let repo_url = "https://example.invalid/review-projection.git";
        let fixture_nonce = uuid::Uuid::new_v4().simple().to_string();
        let (sandbox_type, orchestrator, artifact_kind, environment_kind, provider) =
            if cfg!(target_os = "linux") {
                (
                    "vm",
                    "qemu",
                    StartingPointArtifactKind::LocalVmImage,
                    StartingPointExecutionEnvironmentKind::LocalVm,
                    "qemu",
                )
            } else if cfg!(target_os = "macos") {
                (
                    "vm",
                    "tart",
                    StartingPointArtifactKind::LocalVmImage,
                    StartingPointExecutionEnvironmentKind::LocalVm,
                    "tart",
                )
            } else {
                (
                    "devcontainer",
                    "devcontainer",
                    StartingPointArtifactKind::OciImage,
                    StartingPointExecutionEnvironmentKind::Devcontainer,
                    "oci",
                )
            };
        let selected = source_store
            .record_layer4_branch_starting_point_artifact(&review_projection_layer4_params(
                repo_url,
                "commit-explicit",
                &format!("explicit-{fixture_nonce}"),
                artifact_kind,
                environment_kind,
                provider,
            ))
            .await
            .expect("record selected parent artifact");
        let unrelated = source_store
            .record_layer4_branch_starting_point_artifact(&review_projection_layer4_params(
                repo_url,
                "commit-unrelated",
                &format!("unrelated-{fixture_nonce}"),
                artifact_kind,
                environment_kind,
                provider,
            ))
            .await
            .expect("record unrelated parent artifact");

        let mut common = common_args();
        common.sandbox_type = sandbox_type.to_string();
        common.vm_orchestrator = orchestrator.to_string();
        common.vm_guest_os = "linux".to_string();
        common.starting_point = Some(StartingPointMode::Specific(StartingPointId::new(
            selected.id.clone(),
        )));
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let symlink_run_dir = temp.path().join("target/ah-review/symlinked-store");
            let external_state_dir = temp.path().join("external-recording-state");
            fs::create_dir_all(&symlink_run_dir).expect("create symlink review run directory");
            fs::create_dir_all(&external_state_dir).expect("create external state directory");
            symlink(
                &external_state_dir,
                symlink_run_dir.join("recording-daemon"),
            )
            .expect("install pre-existing recording-state symlink");
            let symlink_error = prepare_review_starting_point_provenance_from_database(
                &common,
                temp.path(),
                &symlink_run_dir,
                &source_db,
            )
            .await
            .expect_err("private provenance projection must reject a symlinked state directory");
            assert!(
                format!("{symlink_error:#}").contains("not a non-symlink directory"),
                "unexpected symlink rejection: {symlink_error:#}; {}",
                log_failure_hint(&log)
            );
            assert!(
                !external_state_dir.join("review-recording-daemon/daemon.sqlite").exists(),
                "projection followed a symlink outside the review run; {}",
                log_failure_hint(&log)
            );
        }
        let run_dir = temp.path().join("target/ah-review/explicit");
        fs::create_dir_all(&run_dir).expect("create explicit review run directory");
        let mut recording_daemon_guard =
            ReviewRecordingDaemonGuard::new(&run_dir, AgentSoftware::Claude)
                .expect("open private review daemon cleanup boundary");
        prepare_review_starting_point_provenance_from_database(
            &common,
            temp.path(),
            &run_dir,
            &source_db,
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "project explicit starting point: {error:#}; {}",
                log_failure_hint(&log)
            )
        });

        let private_db_url = review_recording_daemon_database_url(&run_dir);
        let private_db = Database::open(&private_db_url, &Default::default())
            .await
            .expect("open review-owned starting-point DB");
        let private_store = StartingPointStore::for_database(&private_db, &tenant);
        let private_records =
            private_store.list_by_repo(repo_url).await.expect("list projected records");
        assert_eq!(
            private_records.iter().map(|record| record.id.as_str()).collect::<Vec<_>>(),
            vec![selected.id.as_str()],
            "private daemon must receive only selected provenance, not {}; {}",
            unrelated.id,
            log_failure_hint(&log)
        );

        let runtime = StartingPointRuntimeSelector::new(artifact_kind, environment_kind);
        let accepted_providers: &[&str] = if provider == "oci" {
            &["oci"]
        } else {
            crate::agent::start::legacy_linux_vm_starting_point_providers(orchestrator)
        };
        let child_selected =
            crate::agent::start::select_exact_remote_starting_point_record_from_database(
                &private_db,
                &selected.id,
                runtime,
                accepted_providers,
            )
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "nested child must recognize projected parent artifact: {error:#}; {}",
                    log_failure_hint(&log)
                )
            });
        assert_eq!(child_selected.id, selected.id, "{}", log_failure_hint(&log));

        let paths = review_recording_daemon_paths(&run_dir);
        let ah_binary = std::env::var_os("AH_CLI_BINARY")
            .map(PathBuf::from)
            .expect("just test targets must publish the production ah binary as AH_CLI_BINARY");
        let private_ah = prepare_review_recording_ah_binary_from_source(&ah_binary, &run_dir)
            .expect("copy production ah binary into private review run");
        let daemon_log = log.with_extension("daemon.log");
        let daemon_options = review_recording_daemon_options_for(
            private_ah,
            daemon_log.clone(),
            paths.pid_file_path.clone(),
            paths.control_sock_path.clone(),
            paths.acp_sock_path.clone(),
            paths.task_manager_sock_path.clone(),
            scrub_review_daemon_spawn_env(std::env::vars_os().collect()),
        );
        assert!(
            daemon_options.spawn_env.contains(&(
                OsString::from(crate::vm::recipe::STARTING_POINT_DB_URL_ENV),
                OsString::from(&private_db_url),
            )),
            "private daemon and nested child must share only the review-owned DB; {}",
            log_failure_hint(&log)
        );
        ensure_review_recording_daemon_once(daemon_options)
            .await
            .unwrap_or_else(|error| {
                panic!(
                    "start production review-owned daemon: {error:#}; daemon log: {}; {}",
                    daemon_log.display(),
                    log_failure_hint(&log)
                )
            });
        recording_daemon_guard.capture_daemon_pid().unwrap_or_else(|error| {
            panic!(
                "capture production review-owned daemon: {error:#}; daemon log: {}; {}",
                daemon_log.display(),
                log_failure_hint(&log)
            )
        });

        let child_env = review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
            &run_dir,
            "security-auth",
            Some(if sandbox_type == "vm" {
                "remote-vm"
            } else {
                "remote-devcontainer"
            }),
        )
        .expect("build nested reviewer environment from live daemon");
        assert!(
            child_env.contains(&(
                OsString::from(crate::vm::recipe::STARTING_POINT_DB_URL_ENV),
                OsString::from(&private_db_url),
            )),
            "nested child must use the review-owned starting-point DB; {}",
            log_failure_hint(&log)
        );
        let launch_base_url = child_env
            .iter()
            .find(|(key, _)| key == OsStr::new("AH_VM_SESSION_LAUNCH_URL"))
            .map(|(_, value)| value.to_string_lossy().into_owned())
            .expect("live child environment publishes VM launch URL");
        let image_ref =
            ah_local_db::starting_point_selection::provider_native_artifact_ref(&selected)
                .expect("selected record has provider-native image reference")
                .reference;
        let selected_identity = selected
            .artifact_identity
            .as_deref()
            .expect("selected record has artifact identity");
        let request = |starting_point_id: &str, artifact_identity: &str, vm_name: &str| {
            serde_json::json!({
                "vm_orchestrator": orchestrator,
                "vm_name": if sandbox_type == "vm" { vm_name } else { image_ref.as_str() },
                "base_image": if sandbox_type == "vm" { Some(image_ref.as_str()) } else { None },
                "starting_point_selection": {
                    "kind": "image-backed",
                    "startingPointId": starting_point_id,
                    "selectedArtifactIdentity": artifact_identity
                },
                "agent": "claude",
                "prompt": "exercise private review provenance boundary",
                "server_url": "https://127.0.0.1:9443",
                "enrollment_timeout_ms": 100
            })
        };
        let client = reqwest::Client::new();
        for (case, body) in [
            (
                "unknown ID",
                request(
                    "sp-artifact-sha256-unknown",
                    selected_identity,
                    "review-provenance-unknown",
                ),
            ),
            (
                "unselected parent ID",
                request(
                    &unrelated.id,
                    unrelated
                        .artifact_identity
                        .as_deref()
                        .expect("unrelated record has artifact identity"),
                    "review-provenance-unselected",
                ),
            ),
            (
                "tampered identity",
                request(
                    &selected.id,
                    "sp-artifact-sha256-tampered",
                    "review-provenance-tampered",
                ),
            ),
        ] {
            let response = client
                .post(format!(
                    "{}/api/v1/vm-sessions/launch",
                    launch_base_url.trim_end_matches('/')
                ))
                .json(&body)
                .send()
                .await
                .unwrap_or_else(|error| panic!("post {case} to live review daemon: {error}"));
            assert_eq!(
                response.status(),
                reqwest::StatusCode::BAD_REQUEST,
                "{case} must fail closed in the live review daemon; {}",
                log_failure_hint(&log)
            );
            let payload: serde_json::Value = response.json().await.expect("rejection JSON");
            assert_eq!(
                payload["error"],
                "invalid_starting_point_provenance",
                "unexpected {case} rejection: {payload}; {}",
                log_failure_hint(&log)
            );
        }

        let accepted = client
            .post(format!(
                "{}/api/v1/vm-sessions/launch",
                launch_base_url.trim_end_matches('/')
            ))
            .json(&request(
                &selected.id,
                selected_identity,
                "review-provenance-selected",
            ))
            .send()
            .await
            .expect("post selected provenance to live review daemon");
        assert_eq!(
            accepted.status(),
            reqwest::StatusCode::OK,
            "selected provenance must pass live REST validation; {}",
            log_failure_hint(&log)
        );
        let accepted_payload: serde_json::Value = accepted.json().await.expect("accepted JSON");
        assert_eq!(
            accepted_payload["status"],
            "error",
            "the deliberately absent provider image must reach and fail in the launcher; payload={accepted_payload}; {}",
            log_failure_hint(&log)
        );
        let used = private_store
            .get(&selected.id)
            .await
            .expect("query selected private provenance usage")
            .expect("selected private provenance remains active");
        assert_eq!(
            (used.use_count, used.artifact_use_count),
            (1, Some(1)),
            "only the accepted launch may record usage; {}",
            log_failure_hint(&log)
        );
        recording_daemon_guard.cleanup().unwrap_or_else(|error| {
            panic!(
                "stop production review-owned daemon: {error:#}; daemon log: {}; {}",
                daemon_log.display(),
                log_failure_hint(&log)
            )
        });

        let mut unknown = common.clone();
        unknown.starting_point = Some(StartingPointMode::Specific(StartingPointId::new(
            "sp-artifact-sha256-unknown",
        )));
        let unknown_error = prepare_review_starting_point_provenance_from_database(
            &unknown,
            temp.path(),
            &run_dir,
            &source_db,
        )
        .await
        .expect_err("unknown explicit ID must fail before child launch");
        assert!(
            format!("{unknown_error:#}").contains("not found"),
            "unexpected unknown-ID error: {unknown_error:#}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            private_store
                .list_by_repo(repo_url)
                .await
                .expect("re-list private records")
                .len(),
            1,
            "unknown selection must not mutate private provenance; {}",
            log_failure_hint(&log)
        );

        sqlx::query("UPDATE starting_points SET artifact_identity = ? WHERE id = ?")
            .bind("sp-artifact-sha256-tampered")
            .bind(&selected.id)
            .execute(source_db.pool())
            .await
            .expect("tamper parent catalog fixture");
        let tamper_error = prepare_review_starting_point_provenance_from_database(
            &common,
            temp.path(),
            &run_dir,
            &source_db,
        )
        .await
        .expect_err("tampered selected record must fail before child launch");
        assert!(
            format!("{tamper_error:#}").contains("inconsistent image artifact identity"),
            "unexpected tamper error: {tamper_error:#}; {}",
            log_failure_hint(&log)
        );

        let auto_repo = temp.path().join("auto-repo");
        init_orphan_repo(&auto_repo);
        let commit_output = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&auto_repo)
            .output()
            .expect("read auto repo commit");
        assert!(commit_output.status.success(), "{}", log_failure_hint(&log));
        let auto_commit = String::from_utf8(commit_output.stdout)
            .expect("UTF-8 commit")
            .trim()
            .to_string();
        let auto_record = source_store
            .record_layer4_branch_starting_point_artifact(&review_projection_layer4_params(
                &auto_repo.display().to_string(),
                &auto_commit,
                "auto",
                artifact_kind,
                environment_kind,
                provider,
            ))
            .await
            .expect("record automatic parent artifact");
        let mut automatic = common.clone();
        automatic.starting_point = Some(StartingPointMode::Auto);
        let auto_run_dir = temp.path().join("target/ah-review/automatic");
        fs::create_dir_all(&auto_run_dir).expect("create automatic review run directory");
        prepare_review_starting_point_provenance_from_database(
            &automatic,
            &auto_repo,
            &auto_run_dir,
            &source_db,
        )
        .await
        .unwrap_or_else(|error| {
            panic!(
                "project automatic starting point: {error:#}; {}",
                log_failure_hint(&log)
            )
        });
        let auto_db = Database::open(
            &review_recording_daemon_database_url(&auto_run_dir),
            &Default::default(),
        )
        .await
        .expect("open automatic private DB");
        let auto_child = crate::agent::start::select_remote_starting_point_record_from_database(
            &auto_db,
            &auto_repo,
            StartingPointImageSelectionMode::Auto,
            runtime,
            accepted_providers,
        )
        .await
        .expect("select automatic child record")
        .expect("automatic child record projected");
        assert_eq!(auto_child.id, auto_record.id, "{}", log_failure_hint(&log));

        let mut dirty = common;
        dirty.starting_point = Some(StartingPointMode::Dirty);
        let dirty_run_dir = temp.path().join("target/ah-review/dirty");
        fs::create_dir_all(&dirty_run_dir).expect("create dirty review run directory");
        prepare_review_starting_point_provenance_from_database(
            &dirty,
            &auto_repo,
            &dirty_run_dir,
            &source_db,
        )
        .await
        .expect("prepare dirty review-owned store");
        let dirty_db = Database::open(
            &review_recording_daemon_database_url(&dirty_run_dir),
            &Default::default(),
        )
        .await
        .expect("open dirty private DB");
        assert!(
            StartingPointStore::for_database(&dirty_db, &tenant)
                .list_by_repo(&auto_repo.display().to_string())
                .await
                .expect("list dirty private records")
                .is_empty(),
            "dirty mode must materialize directly in the child-owned DB, not copy a parent row; {}",
            log_failure_hint(&log)
        );

        fs::write(
            &log,
            format!(
                "explicit={}\nautomatic={}\nprivate_db={}\nunknown=failed-closed\ntampered=failed-closed\ndirty=empty-private-store\n",
                selected.id, auto_record.id, private_db_url
            ),
        )
        .expect("write final provenance evidence log");
    }

    #[test]
    fn review_recording_daemon_paths_are_scoped_to_the_review_run() {
        let run_dir = Path::new("/workspace/repo/target/ah-review/run-123");
        let paths = review_recording_daemon_paths(run_dir);

        assert_eq!(
            paths.pid_file_path,
            run_dir.join("recording-daemon").join("server.pid")
        );
        assert_ne!(
            paths.pid_file_path,
            crate::daemon::resolve_pid_file_path(None),
            "review recording daemon must not publish to the user-facing daemon PID file"
        );
        #[cfg(unix)]
        assert!(
            paths.control_sock_path.starts_with("/tmp"),
            "review control sockets should stay under a short runtime path: {}",
            paths.control_sock_path.display()
        );
        #[cfg(not(unix))]
        assert!(
            paths.control_sock_path.starts_with(std::env::temp_dir()),
            "review control sockets should stay under a short runtime path: {}",
            paths.control_sock_path.display()
        );
        assert_eq!(
            paths.control_sock_path.parent(),
            paths.acp_sock_path.parent(),
            "review control and ACP sockets must share the private socket namespace"
        );
        assert_eq!(
            paths.control_sock_path.parent(),
            paths.task_manager_sock_path.parent(),
            "review control and task-manager sockets must share the private socket namespace"
        );
        #[cfg(unix)]
        for socket_path in [
            &paths.control_sock_path,
            &paths.acp_sock_path,
            &paths.task_manager_sock_path,
        ] {
            assert!(
                socket_path.to_string_lossy().len() <= 80,
                "review socket path should leave room below Unix sun_path limits: {}",
                socket_path.display()
            );
        }
    }

    fn write_review_recording_daemon_pid(path: &Path, pid: u32) {
        crate::daemon::write_pid_file_atomic(
            path,
            &crate::daemon::DaemonPidFile {
                pid,
                version: "test-version".to_string(),
                started_at: "2026-06-27T00:00:00Z".to_string(),
                control_sock: path.with_file_name("daemon.sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port: 3001,
                }),
                fleet: Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port: 3002,
                }),
                acp_sock: Some(path.with_file_name("acp.sock")),
                task_manager_sock: Some(path.with_file_name("task-manager.sock")),
            },
        )
        .expect("write fake review recording daemon pid");
    }

    #[test]
    fn review_recording_daemon_shutdown_ignores_missing_or_unsafe_pid_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let pid_file = dir.path().join("server.pid");
        let log = write_test_log(
            "review-recording-daemon-shutdown-decision",
            "verifies private review daemon cleanup ignores missing, current-process, and dead PID files\n",
        );

        assert_eq!(
            review_recording_daemon_pid_for_shutdown(&pid_file, std::process::id()).unwrap_or_else(
                |err| panic!(
                    "missing PID file should be ignored: {err:#}; {}",
                    log_failure_hint(&log)
                )
            ),
            None
        );

        write_review_recording_daemon_pid(&pid_file, std::process::id());
        assert_eq!(
            review_recording_daemon_pid_for_shutdown(&pid_file, std::process::id()).unwrap_or_else(
                |err| panic!(
                    "current-process PID should be ignored: {err:#}; {}",
                    log_failure_hint(&log)
                )
            ),
            None
        );

        write_review_recording_daemon_pid(&pid_file, u32::MAX);
        assert_eq!(
            review_recording_daemon_pid_for_shutdown(&pid_file, std::process::id()).unwrap_or_else(
                |err| panic!(
                    "dead PID should be ignored: {err:#}; {}",
                    log_failure_hint(&log)
                )
            ),
            None
        );
    }

    /// The daemon identity is captured before reviewer execution. Replacing
    /// the reviewer-writable PID file afterward must neither spare the owned
    /// daemon nor redirect teardown to the injected process.
    ///
    /// @tag review
    /// @tag security
    #[cfg(unix)]
    #[test]
    fn review_recording_daemon_cleanup_uses_pre_reviewer_pid_capture() {
        let log = write_test_log(
            "review-recording-daemon-pid-capture",
            "verifies reviewer PID-file replacement cannot redirect daemon teardown\n",
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let run_dir = dir.path().join("review-run");
        let paths = review_recording_daemon_paths(&run_dir);
        let mut child = std::process::Command::new("sh")
            .args(["-c", "while :; do sleep 1; done"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|error| {
                panic!("spawn daemon fixture: {error}; {}", log_failure_hint(&log))
            });
        write_review_recording_daemon_pid(&paths.pid_file_path, child.id());
        let mut guard = ReviewRecordingDaemonGuard::new(&run_dir, AgentSoftware::Claude)
            .expect("open review cleanup roots");
        guard.capture_daemon_pid().unwrap_or_else(|error| {
            let _ = child.kill();
            panic!(
                "capture owned daemon PID: {error:#}; {}",
                log_failure_hint(&log)
            )
        });

        write_review_recording_daemon_pid(&paths.pid_file_path, std::process::id());
        guard.cleanup().unwrap_or_else(|error| {
            let _ = child.kill();
            panic!(
                "cleanup must use the captured PID: {error:#}; {}",
                log_failure_hint(&log)
            )
        });
        let status = child.wait().unwrap_or_else(|error| {
            panic!(
                "wait for owned daemon fixture: {error}; {}",
                log_failure_hint(&log)
            )
        });
        assert!(
            !status.success(),
            "owned daemon fixture was not terminated after PID-file replacement; {}",
            log_failure_hint(&log)
        );
    }

    /// Projected credentials belong to the private review daemon's lifetime,
    /// while its AHR recordings and non-secret agent state remain useful for
    /// postmortem inspection after the review exits.
    ///
    /// @tag review
    /// @tag security
    #[test]
    fn review_recording_daemon_shutdown_scrubs_credentials_and_preserves_recordings() {
        let dir = tempfile::tempdir().expect("temp dir");
        let run_dir = dir.path().join("target/ah-review/security-vm-exec-test");
        let paths = review_recording_daemon_paths(&run_dir);
        let daemon_home = review_recording_daemon_home_path(&paths.pid_file_path);
        let agent_home = daemon_home.join("agents/claude");
        let credential_file = agent_home.join(".claude/.credentials.json");
        let helper_token_file = agent_home.join(".claude/agent-harbor-auth-token");
        let projection_marker = agent_home.join(".agent-harbor/credential-projection.json");
        let recording_file = daemon_home.join("recordings/session-test/events.ahr");
        let postmortem_file = agent_home.join(".claude/projects/session-test.jsonl");
        let log = write_test_log(
            "review-recording-daemon-credential-cleanup",
            "verifies shutdown removes projected credentials while preserving AHR recordings and non-secret agent state\n",
        );

        for file in [
            &credential_file,
            &helper_token_file,
            &projection_marker,
            &recording_file,
            &postmortem_file,
        ] {
            fs::create_dir_all(file.parent().expect("fixture file parent")).unwrap_or_else(
                |error| {
                    panic!(
                        "create fixture parent for {}: {error}; {}",
                        file.display(),
                        log_failure_hint(&log)
                    )
                },
            );
        }
        fs::write(&credential_file, r#"{"accessToken":"review-secret"}"#)
            .expect("write projected credential fixture");
        fs::write(&helper_token_file, b"review-secret")
            .expect("write derived credential token fixture");
        fs::write(
            &projection_marker,
            r#"{"credential_path":".claude/.credentials.json","account_name":"work"}"#,
        )
        .expect("write credential projection marker fixture");
        fs::write(&recording_file, b"durable ahr recording").expect("write recording fixture");
        fs::write(&postmortem_file, b"non-secret postmortem state")
            .expect("write postmortem fixture");

        let guard = ReviewRecordingDaemonGuard::new(&run_dir, AgentSoftware::Claude)
            .expect("open review cleanup roots");
        assert!(
            credential_file.exists() && helper_token_file.exists() && projection_marker.exists(),
            "fixture must demonstrate credential residue before shutdown; {}",
            log_failure_hint(&log)
        );
        drop(guard);

        assert!(
            !credential_file.exists(),
            "private review daemon shutdown left projected credentials at {}; {}",
            credential_file.display(),
            log_failure_hint(&log)
        );
        assert!(
            !helper_token_file.exists(),
            "private review daemon shutdown left a derived auth-helper token at {}; {}",
            helper_token_file.display(),
            log_failure_hint(&log)
        );
        assert!(
            !projection_marker.exists(),
            "private review daemon shutdown left the credential projection marker at {}; {}",
            projection_marker.display(),
            log_failure_hint(&log)
        );
        assert_eq!(
            fs::read(&recording_file).expect("recording must remain inspectable"),
            b"durable ahr recording",
            "{}",
            log_failure_hint(&log)
        );
        assert_eq!(
            fs::read(&postmortem_file).expect("postmortem state must remain inspectable"),
            b"non-secret postmortem state",
            "{}",
            log_failure_hint(&log)
        );
    }

    /// Every direct review launcher must retire the native credential location
    /// selected by the nested `ah <agent>` invocation, including Cursor's CLI
    /// alias and the cloud launcher variants.
    ///
    /// @tag review
    /// @tag security
    #[test]
    fn review_recording_cleanup_covers_every_supported_agent_home() {
        let log = write_test_log(
            "review-recording-all-agent-credential-paths",
            "verifies cleanup coverage for every supported direct review launcher\n",
        );
        let requested_agents = [
            AgentSoftware::Codex,
            AgentSoftware::Claude,
            AgentSoftware::Copilot,
            AgentSoftware::Gemini,
            AgentSoftware::Opencode,
            AgentSoftware::Qwen,
            AgentSoftware::CursorCli,
            AgentSoftware::Cursor,
            AgentSoftware::Goose,
            AgentSoftware::Grok,
            AgentSoftware::AntiGravity,
            AgentSoftware::Antigravity,
            AgentSoftware::Amp,
            AgentSoftware::CloudCodex,
            AgentSoftware::CloudCopilot,
            AgentSoftware::CloudCursor,
            AgentSoftware::CloudJules,
        ];

        for requested_agent in requested_agents {
            launcher_for_agent(requested_agent).unwrap_or_else(|error| {
                panic!(
                    "{requested_agent} must remain a supported review launcher: {error:#}; {}",
                    log_failure_hint(&log)
                )
            });
            let dir = tempfile::tempdir().expect("temp dir");
            let run_dir = dir.path().join("review-run");
            let daemon_home = run_dir.join("recording-daemon/review-recording-daemon");
            let launched_agent = effective_review_launcher_agent(requested_agent);
            let agent_home = AgentStartArgs::managed_agent_home_path(&daemon_home, launched_agent);
            let credential_files =
                AgentStartArgs::agent_home_projected_secret_relative_paths(launched_agent)
                    .into_iter()
                    .map(|path| agent_home.join(path))
                    .collect::<Vec<_>>();
            let projection_marker = AgentStartArgs::agent_home_projection_marker_path(&agent_home);
            for file in credential_files.iter().chain(std::iter::once(&projection_marker)) {
                fs::create_dir_all(file.parent().expect("credential fixture parent"))
                    .expect("create credential fixture parent");
                fs::write(file, format!("secret fixture for {requested_agent}"))
                    .expect("write projected credential fixture");
            }

            let mut guard = ReviewRecordingDaemonGuard::new(&run_dir, requested_agent)
                .expect("open review cleanup roots");
            guard.cleanup().unwrap_or_else(|error| {
                panic!(
                    "cleanup failed for requested={requested_agent}, launched={launched_agent}: {error:#}; {}",
                    log_failure_hint(&log)
                )
            });

            assert!(
                credential_files.iter().all(|path| !path.exists()) && !projection_marker.exists(),
                "cleanup missed requested={requested_agent}, launched={launched_agent}; {}",
                log_failure_hint(&log)
            );
        }
    }

    /// Cleanup must remain bound to the directory handles opened below the
    /// review run even when an untrusted reviewer swaps a validated parent for
    /// a symlink immediately before unlink.
    ///
    /// @tag review
    /// @tag security
    #[cfg(unix)]
    #[test]
    fn review_credential_unlink_resists_parent_swap_toctou() {
        use std::os::unix::fs::symlink;

        let log = write_test_log(
            "review-recording-credential-parent-swap",
            "verifies descriptor-relative unlink cannot be redirected by a parent symlink race\n",
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let run_dir = dir.path().join("review-run");
        let credential_relative = PathBuf::from(
            "recording-daemon/review-recording-daemon/agents/claude/.claude/.credentials.json",
        );
        let credential_path = run_dir.join(&credential_relative);
        let original_parent = credential_path.parent().expect("credential parent").to_path_buf();
        let moved_parent = original_parent.with_file_name(".claude-before-swap");
        let external_parent = dir.path().join("external-claude");
        let external_credential = external_parent.join(".credentials.json");
        fs::create_dir_all(&original_parent).expect("create original credential parent");
        fs::create_dir_all(&external_parent).expect("create external credential parent");
        fs::write(&credential_path, b"owned projected credential").expect("write owned credential");
        fs::write(&external_credential, b"external sentinel").expect("write external sentinel");

        let cleanup_root =
            ReviewCleanupRoot::open(&run_dir).expect("pin review cleanup root descriptor");
        cleanup_root
            .remove_file_if_present_with_before_unlink(&credential_relative, || {
                fs::rename(&original_parent, &moved_parent).expect("move opened credential parent");
                symlink(&external_parent, &original_parent)
                    .expect("replace credential parent with symlink");
            })
            .unwrap_or_else(|error| {
                panic!(
                    "descriptor-relative cleanup failed: {error}; {}",
                    log_failure_hint(&log)
                )
            });

        assert!(
            !moved_parent.join(".credentials.json").exists(),
            "cleanup did not unlink from the pinned original parent; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            fs::read(&external_credential).expect("external sentinel must survive"),
            b"external sentinel",
            "cleanup followed the replacement symlink outside the review run; {}",
            log_failure_hint(&log)
        );

        let marker_relative = PathBuf::from(
            "recording-daemon/review-recording-daemon/agents/claude/.agent-harbor/credential-projection.json",
        );
        let marker_parent =
            run_dir.join(&marker_relative).parent().expect("marker parent").to_path_buf();
        let external_marker_parent = dir.path().join("external-marker");
        let external_marker = external_marker_parent.join("credential-projection.json");
        fs::create_dir_all(marker_parent.parent().expect("agent home"))
            .expect("create marker ancestor");
        fs::create_dir_all(&external_marker_parent).expect("create external marker parent");
        fs::write(&external_marker, b"external marker sentinel")
            .expect("write external marker sentinel");
        symlink(&external_marker_parent, &marker_parent)
            .expect("install pre-existing marker-parent symlink");
        let error = cleanup_root
            .remove_file_if_present(&marker_relative)
            .expect_err("pre-existing symlink parent must fail closed");
        assert!(
            matches!(
                error.raw_os_error(),
                Some(libc::ELOOP) | Some(libc::ENOTDIR)
            ),
            "unexpected pre-existing symlink error {error}; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            fs::read(&external_marker).expect("external marker must survive"),
            b"external marker sentinel",
            "cleanup followed a pre-existing symlink outside the review run; {}",
            log_failure_hint(&log)
        );
    }

    /// Cleanup errors are part of the command result: success must never be
    /// reported when a credential path could not be retired, and an existing
    /// reviewer failure must remain visible alongside the cleanup failure.
    ///
    /// @tag review
    /// @tag security
    #[test]
    fn review_cleanup_failures_are_terminal_and_preserve_primary_error() {
        let log = write_test_log(
            "review-recording-cleanup-error-semantics",
            "verifies cleanup failure changes success to error and augments reviewer errors\n",
        );
        let dir = tempfile::tempdir().expect("temp dir");
        let run_dir = dir.path().join("review-run");
        let daemon_home = run_dir.join("recording-daemon/review-recording-daemon");
        let agent_home = daemon_home.join("agents/claude");
        let credential_path = agent_home.join(".claude/.credentials.json");
        let marker_path = agent_home.join(".agent-harbor/credential-projection.json");
        fs::create_dir_all(&credential_path).expect("create invalid credential directory");
        fs::create_dir_all(marker_path.parent().expect("marker parent"))
            .expect("create marker parent");
        fs::write(&marker_path, b"projection marker").expect("write marker");
        let mut guard = ReviewRecordingDaemonGuard::new(&run_dir, AgentSoftware::Claude)
            .expect("open review cleanup roots");
        let cleanup_only = finish_review_invocation(Ok(()), guard.cleanup())
            .expect_err("cleanup failure must fail an otherwise successful review");
        let cleanup_only_message = format!("{cleanup_only:#}");
        assert!(
            cleanup_only_message.contains("review completed")
                && cleanup_only_message.contains(".credentials.json"),
            "cleanup-only failure lost context: {cleanup_only_message}; {}",
            log_failure_hint(&log)
        );
        assert!(
            !marker_path.exists(),
            "cleanup must continue to the marker after a credential-path failure; {}",
            log_failure_hint(&log)
        );

        let combined = finish_review_invocation(
            Err(anyhow::anyhow!("reviewer exited 17")),
            Err(anyhow::anyhow!("credential target is a directory")),
        )
        .expect_err("combined review and cleanup failures must fail");
        let combined_message = format!("{combined:#}");
        assert!(
            combined_message.contains("reviewer exited 17")
                && combined_message.contains("credential target is a directory"),
            "combined failure lost primary or cleanup context: {combined_message}; {}",
            log_failure_hint(&log)
        );
    }

    #[cfg(unix)]
    #[test]
    fn review_recording_daemon_cleanup_escalates_when_sigterm_is_ignored() {
        use std::os::unix::process::ExitStatusExt as _;

        let dir = tempfile::tempdir().expect("temp dir");
        let ready_file = dir.path().join("daemon-ready");
        let log_file = write_test_log(
            "review-recording-daemon-sigkill-escalation",
            "verifies private review daemon cleanup escalates when the daemon ignores SIGTERM\n",
        );
        let mut child = std::process::Command::new("sh")
            .args([
                "-c",
                "trap '' TERM; printf ready > \"$1\"; while :; do sleep 1; done",
                "review-daemon-fixture",
            ])
            .arg(&ready_file)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap_or_else(|err| {
                panic!(
                    "spawn SIGTERM-ignoring daemon fixture: {err}; {}",
                    log_failure_hint(&log_file)
                )
            });

        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready_file.exists() {
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!(
                    "daemon fixture did not signal readiness; {}",
                    log_failure_hint(&log_file)
                );
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        terminate_review_recording_daemon_process_for_cleanup(child.id()).unwrap_or_else(|err| {
            let _ = child.kill();
            panic!(
                "cleanup should escalate to SIGKILL: {err:#}; {}",
                log_failure_hint(&log_file)
            )
        });
        let status = child.wait().unwrap_or_else(|err| {
            panic!(
                "wait for killed daemon fixture: {err}; {}",
                log_failure_hint(&log_file)
            )
        });

        assert_eq!(
            status.signal(),
            Some(libc::SIGKILL),
            "SIGTERM-ignoring private daemon must be killed; status={status:?}; {}",
            log_failure_hint(&log_file)
        );
    }

    #[tokio::test]
    async fn reviewer_process_env_points_at_review_recording_daemon() {
        let temp = tempfile::tempdir().expect("temp dir");
        let run_dir = temp.path().join("target/ah-review/run-123");
        fs::create_dir_all(&run_dir).expect("create run dir");
        let recording_env = review_recording_daemon_reviewer_env(&run_dir);

        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf '%s\n%s\n%s\n%s\n%s\n%s\n%s\n' \"$AH_BIN\" \"$AH_DAEMON_PID_FILE\" \"$AH_DAEMON_CONTROL_SOCK\" \"$AH_SOCKET_DIR\" \"$AH_TASK_MANAGER_SOCKET\" \"$AH_HOME\" \"$AH_DAEMON_DB_PATH\"",
        ]);
        apply_review_recording_daemon_reviewer_env(
            &mut command,
            AgentSoftware::Codex,
            &recording_env,
        );

        let output = command.output().await.expect("run child");
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        let lines = stdout.lines().collect::<Vec<_>>();
        let paths = review_recording_daemon_paths(&run_dir);
        let daemon_home = review_recording_daemon_home_path(&paths.pid_file_path);

        assert_eq!(
            lines[0],
            review_recording_ah_binary_path(&run_dir).display().to_string()
        );
        assert_eq!(lines[1], paths.pid_file_path.display().to_string());
        assert_eq!(lines[2], paths.control_sock_path.display().to_string());
        assert_eq!(
            lines[3],
            paths.control_sock_path.parent().expect("socket dir").display().to_string()
        );
        assert_eq!(lines[4], paths.task_manager_sock_path.display().to_string());
        assert_eq!(lines[5], daemon_home.display().to_string());
        assert_eq!(
            lines[6],
            daemon_home.join("daemon.sqlite").display().to_string()
        );
    }

    #[tokio::test]
    async fn reviewer_process_env_scrubs_unrelated_credentials() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf '%s\n%s\n%s\n%s\n' \"${GEMINI_API_KEY:-}\" \"${GOOGLE_API_KEY:-}\" \"${OPENAI_API_KEY:-}\" \"${GITHUB_TOKEN:-}\"",
        ]);
        command.env("GEMINI_API_KEY", "gemini-selected");
        command.env("GOOGLE_API_KEY", "google-selected");
        command.env("OPENAI_API_KEY", "openai-unrelated");
        command.env("GITHUB_TOKEN", "github-unrelated");
        apply_review_recording_daemon_reviewer_env(&mut command, AgentSoftware::Gemini, &[]);

        let output = command.output().await.expect("run child");
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).expect("utf8 stdout");
        let lines = stdout.lines().collect::<Vec<_>>();
        assert_eq!(lines, ["gemini-selected", "google-selected", "", ""]);
    }

    #[test]
    fn private_review_ah_binary_is_copied_under_run_directory() {
        let log = write_test_log(
            "private-review-ah-binary-copy",
            "verifies ah review pins an executable copy inside the review run directory\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source-ah");
        fs::write(&source, b"fake-ah-binary").unwrap_or_else(|err| {
            panic!(
                "source ah binary fixture should be writable: {err}; {}",
                log_failure_hint(&log)
            )
        });
        #[cfg(unix)]
        {
            let mut perms = fs::metadata(&source).expect("source metadata").permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&source, perms).expect("source permissions");
        }

        let run_dir = temp.path().join("target/ah-review/run-123");
        let copied = prepare_review_recording_ah_binary_from_source(&source, &run_dir)
            .unwrap_or_else(|err| {
                panic!(
                    "private review ah binary should be copied: {err:#}; {}",
                    log_failure_hint(&log)
                )
            });

        assert_eq!(copied, review_recording_ah_binary_path(&run_dir));
        assert_eq!(
            fs::read(&copied).expect("copied binary should be readable"),
            b"fake-ah-binary",
            "copied binary must preserve source bytes; {}",
            log_failure_hint(&log)
        );
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&copied).expect("copied metadata").permissions().mode() & 0o111,
            0o111,
            "copied binary must stay executable; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn review_run_command_pins_private_executable_for_recursive_children() {
        let log = write_test_log(
            "review-run-command-pins-private-executable",
            "verifies workspace create and cleanup inherit the run-private AH_BIN\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let run_dir = temp.path().join("review run with spaces");
        let executable = review_recording_ah_binary_path(&run_dir);
        fs::create_dir_all(executable.parent().expect("private executable parent"))
            .expect("create private executable parent");
        fs::write(&executable, b"private ah fixture").expect("write private executable fixture");

        let command = review_run_ah_command(&run_dir).unwrap_or_else(|error| {
            panic!(
                "private review command should be constructed: {error:#}; {}",
                log_failure_hint(&log)
            )
        });
        assert_eq!(
            command.as_std().get_program(),
            executable.as_os_str(),
            "{}",
            log_failure_hint(&log)
        );
        assert!(
            command.as_std().get_envs().any(|(key, value)| {
                key == OsStr::new(REVIEW_RECORDING_AH_BIN_ENV)
                    && value == Some(executable.as_os_str())
            }),
            "{}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn review_run_command_falls_back_to_current_executable_for_legacy_runs() {
        let log = write_test_log(
            "review-run-command-legacy-fallback",
            "verifies old review artifacts without a private binary remain cleanable\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let expected = std::env::current_exe().expect("locate current test executable");

        let command = review_run_ah_command(temp.path()).unwrap_or_else(|error| {
            panic!(
                "legacy review command should fall back safely: {error:#}; {}",
                log_failure_hint(&log)
            )
        });
        assert_eq!(
            command.as_std().get_program(),
            expected.as_os_str(),
            "{}",
            log_failure_hint(&log)
        );
        assert!(
            command.as_std().get_envs().any(|(key, value)| {
                key == OsStr::new(REVIEW_RECORDING_AH_BIN_ENV)
                    && value == Some(expected.as_os_str())
            }),
            "{}",
            log_failure_hint(&log)
        );
    }

    #[cfg(unix)]
    #[test]
    fn review_run_command_rejects_a_symlinked_private_executable() {
        use std::os::unix::fs::symlink;

        let log = write_test_log(
            "review-run-command-rejects-private-symlink",
            "verifies recursive launches cannot follow a substituted private executable link\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let run_dir = temp.path().join("review run");
        let executable = review_recording_ah_binary_path(&run_dir);
        let target = temp.path().join("substituted ah");
        fs::create_dir_all(executable.parent().expect("private executable parent"))
            .expect("create private executable parent");
        fs::write(&target, b"substituted executable").expect("write symlink target");
        symlink(&target, &executable).expect("plant private executable symlink");

        let error = review_run_ah_command(&run_dir)
            .expect_err("a symlinked private executable must be rejected");
        assert!(
            error.to_string().contains("not a regular file"),
            "unexpected private-symlink error: {error:#}; {}",
            log_failure_hint(&log)
        );
    }

    #[cfg(unix)]
    #[test]
    fn private_review_binary_replaces_destination_symlink_without_touching_target() {
        use std::os::unix::fs::symlink;

        let log = write_test_log(
            "private-review-binary-replaces-symlink",
            "verifies publication replaces a destination link rather than its target\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let source = temp.path().join("source ah");
        let victim = temp.path().join("unrelated-target");
        let run_dir = temp.path().join("review run");
        let destination = review_recording_ah_binary_path(&run_dir);
        fs::write(&source, b"current executable bytes").expect("write source fixture");
        fs::write(&victim, b"must remain unchanged").expect("write symlink target");
        fs::create_dir_all(destination.parent().expect("destination parent"))
            .expect("create destination parent");
        symlink(&victim, &destination).expect("plant destination symlink");

        prepare_review_recording_ah_binary_from_source(&source, &run_dir).unwrap_or_else(|error| {
            panic!(
                "private binary publication should replace the symlink: {error:#}; {}",
                log_failure_hint(&log)
            )
        });

        assert_eq!(
            fs::read(&victim).expect("read symlink target"),
            b"must remain unchanged",
            "{}",
            log_failure_hint(&log)
        );
        assert!(
            fs::symlink_metadata(&destination)
                .expect("destination metadata")
                .file_type()
                .is_file(),
            "published executable must be a regular file; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            fs::read(&destination).expect("read published executable"),
            b"current executable bytes",
            "{}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn review_launcher_executable_prefers_recording_ah_bin() {
        let log = write_test_log(
            "review-launcher-executable-ah-bin",
            "verifies reviewer launches prefer the pinned review AH_BIN\n",
        );
        let env = vec![(
            OsString::from(REVIEW_RECORDING_AH_BIN_ENV),
            OsString::from("/tmp/ah-review/run/recording-daemon/ah"),
        )];

        assert_eq!(
            review_launcher_executable(&env).unwrap_or_else(|err| {
                panic!(
                    "launcher executable should resolve from AH_BIN: {err:#}; {}",
                    log_failure_hint(&log)
                )
            }),
            PathBuf::from("/tmp/ah-review/run/recording-daemon/ah"),
            "reviewer launch path must use the run-local ah binary; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn reviewer_process_env_sets_concise_recording_task_prompt() {
        let log = write_test_log(
            "reviewer-recording-task-prompt",
            "verifies ah review supplies a concise per-reviewer session label for recorder metadata\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let run_dir = temp.path().join("target/ah-review/run-123");
        fs::create_dir_all(&run_dir).expect("create run dir");

        let recording_env =
            review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
                &run_dir,
                "security-execution-boundaries",
                None,
            )
            .unwrap_or_else(|err| {
                panic!(
                    "recording env should be built without remote daemon URLs: {err:#}; {}",
                    log_failure_hint(&log)
                )
            });
        let task_prompt = recording_env
            .iter()
            .find(|(key, _)| key == OsStr::new("AH_RECORD_TASK_PROMPT"))
            .map(|(_, value)| value.to_string_lossy().to_string())
            .unwrap_or_else(|| {
                panic!(
                    "recording env must include AH_RECORD_TASK_PROMPT; {}",
                    log_failure_hint(&log)
                )
            });

        assert_eq!(
            task_prompt,
            "ah review security-execution-boundaries reviewer",
            "task prompt should identify the reviewer without embedding the full prompt; {}",
            log_failure_hint(&log)
        );
        assert!(
            !task_prompt.contains("Full codebase review"),
            "task prompt should be a concise label, not the generated prompt body; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn reviewer_process_env_sets_workspace_provider_when_known() {
        let log = write_test_log(
            "reviewer-recording-workspace-provider",
            "verifies ah review labels VM/devcontainer reviewer sessions for recorder metadata\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let run_dir = temp.path().join("target/ah-review/run-123");
        fs::create_dir_all(&run_dir).expect("create run dir");
        let paths = review_recording_daemon_paths(&run_dir);
        write_review_recording_daemon_pid(&paths.pid_file_path, std::process::id());

        let recording_env =
            review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
                &run_dir,
                "security-execution-boundaries",
                Some(" remote-vm "),
            )
            .unwrap_or_else(|err| {
                panic!(
                    "remote recording env should resolve private daemon URLs: {err:#}; {}",
                    log_failure_hint(&log)
                )
            });
        let provider = recording_env
            .iter()
            .find(|(key, _)| key == OsStr::new("AH_RECORD_WORKSPACE_PROVIDER"))
            .map(|(_, value)| value.to_string_lossy().to_string())
            .unwrap_or_else(|| {
                panic!(
                    "recording env must include AH_RECORD_WORKSPACE_PROVIDER; {}",
                    log_failure_hint(&log)
                )
            });

        assert_eq!(
            provider,
            "remote-vm",
            "workspace provider should be trimmed and forwarded to the recorder; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn remote_review_recording_env_exports_vm_launch_urls() {
        let log = write_test_log(
            "remote-review-recording-vm-launch-env",
            "verifies VM/devcontainer reviewers launch against the private review daemon\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let run_dir = temp.path().join("target/ah-review/run-123");
        let paths = review_recording_daemon_paths(&run_dir);
        write_review_recording_daemon_pid(&paths.pid_file_path, std::process::id());

        let recording_env =
            review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
                &run_dir,
                "security-lifecycle",
                Some("remote-vm"),
            )
            .unwrap_or_else(|err| {
                panic!(
                    "remote recording env should include VM launch URLs: {err:#}; {}",
                    log_failure_hint(&log)
                )
            });

        assert!(
            recording_env.contains(&(
                OsString::from("AH_VM_SESSION_LAUNCH_URL"),
                OsString::from("http://127.0.0.1:3001")
            )),
            "remote review env must pin VM launch to the private review daemon REST endpoint; {}",
            log_failure_hint(&log)
        );
        assert!(
            recording_env.contains(&(
                OsString::from("AH_FLEET_URL"),
                OsString::from("https://127.0.0.1:3002")
            )),
            "remote review env must pin VM fleet callbacks to the private review daemon fleet endpoint; {}",
            log_failure_hint(&log)
        );
        let expected_starting_point_db_url = review_recording_daemon_database_url(&run_dir);
        assert!(
            recording_env.contains(&(
                OsString::from(crate::vm::recipe::STARTING_POINT_DB_URL_ENV),
                OsString::from(&expected_starting_point_db_url),
            )),
            "remote review env must use the private daemon's starting-point store; {}",
            log_failure_hint(&log)
        );

        let prelude = review_shell_env_export_prelude(&recording_env)
            .expect("remote review environment should render for the shell wrapper");
        assert!(
            prelude.contains("export AH_VM_SESSION_LAUNCH_URL='http://127.0.0.1:3001'\n"),
            "shell wrapper must export the VM launch URL override; {}",
            log_failure_hint(&log)
        );
        assert!(
            prelude.contains("export AH_FLEET_URL='https://127.0.0.1:3002'\n"),
            "shell wrapper must export the fleet URL override; {}",
            log_failure_hint(&log)
        );
        assert!(
            prelude.contains(&format!(
                "export {}='{}'\n",
                crate::vm::recipe::STARTING_POINT_DB_URL_ENV,
                expected_starting_point_db_url
            )),
            "shell wrapper must export the private starting-point DB URL; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn remote_review_recording_env_requires_private_daemon_pid_file() {
        let log = write_test_log(
            "remote-review-recording-requires-daemon-pid",
            "verifies remote reviewers fail early without the private recording daemon endpoint\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let run_dir = temp.path().join("target/ah-review/run-123");
        fs::create_dir_all(&run_dir).expect("create run dir");

        let err = review_recording_daemon_reviewer_env_for_reviewer_with_workspace_provider(
            &run_dir,
            "security-lifecycle",
            Some("remote-devcontainer"),
        )
        .expect_err("remote review env must require the private daemon PID file");

        assert!(
            format!("{err:#}").contains("reading review recording daemon PID file"),
            "error should identify the missing private daemon endpoint handoff: {err:#}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn review_recording_vm_launch_url_rejects_non_local_pid_endpoints() {
        let log = write_test_log(
            "remote-review-recording-rejects-nonlocal-endpoints",
            "verifies review PID-file endpoint URLs only accept local IP hints\n",
        );
        let pid_path = PathBuf::from("/tmp/test-server.pid");
        let cases = [
            (
                "non-local IP",
                crate::daemon::RestEndpoint {
                    host: "192.0.2.10".to_string(),
                    port: 3001,
                },
                "non-local endpoint host",
            ),
            (
                "hostname",
                crate::daemon::RestEndpoint {
                    host: "localhost".to_string(),
                    port: 3001,
                },
                "expected an IP address",
            ),
            (
                "whitespace host",
                crate::daemon::RestEndpoint {
                    host: " 127.0.0.1".to_string(),
                    port: 3001,
                },
                "invalid endpoint host",
            ),
            (
                "zero port",
                crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port: 0,
                },
                "invalid endpoint",
            ),
        ];

        for (label, endpoint, expected) in cases {
            let err = local_review_endpoint_url("http", &pid_path, &endpoint).unwrap_err();
            assert!(
                format!("{err:#}").contains(expected),
                "{label} should be rejected with {expected:?}: {err:#}; {}",
                log_failure_hint(&log)
            );
        }
    }

    #[test]
    fn review_recording_daemon_pid_validation_requires_rest_fleet_and_task_manager_sock() {
        let pid_path = PathBuf::from("/tmp/test-server.pid");
        let mut pid: crate::daemon::DaemonPidFile = serde_json::from_value(serde_json::json!({
            "pid": std::process::id(),
            "version": "test",
            "started_at": "2026-06-17T00:00:00Z",
            "control_sock": "/tmp/test-daemon.sock",
            "rest": {
                "host": "127.0.0.1",
                "port": 43210,
            },
            "fleet": {
                "host": "127.0.0.1",
                "port": 44331,
            },
            "task_manager_sock": "/tmp/test-task-manager.sock",
        }))
        .expect("test PID fixture should match the daemon PID schema");

        validate_review_recording_daemon_pid_file(&pid, &pid_path)
            .expect("REST plus fleet plus task_manager_sock is sufficient for review monitoring");

        pid.rest = None;
        let err = validate_review_recording_daemon_pid_file(&pid, &pid_path)
            .expect_err("missing REST endpoint must be rejected");
        assert!(
            format!("{err:#}").contains("does not advertise a REST endpoint"),
            "error should explain missing REST endpoint: {err:#}"
        );

        pid.rest = Some(crate::daemon::RestEndpoint {
            host: "127.0.0.1".to_string(),
            port: 43210,
        });
        pid.fleet = None;
        let err = validate_review_recording_daemon_pid_file(&pid, &pid_path)
            .expect_err("missing fleet endpoint must be rejected");
        assert!(
            format!("{err:#}").contains("does not advertise a fleet QUIC endpoint"),
            "error should explain missing fleet endpoint: {err:#}"
        );

        pid.fleet = Some(crate::daemon::RestEndpoint {
            host: "127.0.0.1".to_string(),
            port: 44331,
        });
        pid.task_manager_sock = None;
        let err = validate_review_recording_daemon_pid_file(&pid, &pid_path)
            .expect_err("missing task_manager_sock must be rejected");
        assert!(
            format!("{err:#}").contains("does not advertise task_manager_sock"),
            "error should explain missing task_manager_sock: {err:#}"
        );
    }

    #[tokio::test]
    async fn review_recording_daemon_pid_validation_waits_for_fleet_publication() {
        let dir = tempfile::tempdir().expect("create pid tempdir");
        let pid_path = dir.path().join("server.pid");

        let initial = serde_json::to_vec(&serde_json::json!({
            "pid": std::process::id(),
            "version": "test",
            "started_at": "2026-06-17T00:00:00Z",
            "control_sock": dir.path().join("daemon.sock"),
            "rest": {
                "host": "127.0.0.1",
                "port": 43210,
            },
            "task_manager_sock": dir.path().join("task-manager.sock"),
        }))
        .expect("serialize initial pid fixture");
        write_owner_only_file(&pid_path, initial).expect("write initial pid fixture");

        let complete_path = pid_path.clone();
        let complete = serde_json::to_vec(&serde_json::json!({
            "pid": std::process::id(),
            "version": "test",
            "started_at": "2026-06-17T00:00:00Z",
            "control_sock": dir.path().join("daemon.sock"),
            "rest": {
                "host": "127.0.0.1",
                "port": 43210,
            },
            "fleet": {
                "host": "127.0.0.1",
                "port": 44331,
            },
            "task_manager_sock": dir.path().join("task-manager.sock"),
        }))
        .expect("serialize complete pid fixture");
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            write_owner_only_file(&complete_path, complete).expect("write complete pid fixture");
        });

        wait_for_review_recording_daemon_pid_file(&pid_path, Duration::from_secs(2))
            .await
            .expect("validation should wait for delayed fleet publication");
    }

    #[tokio::test]
    async fn review_recording_daemon_pid_validation_fails_fast_for_settled_incompatible_daemon() {
        let dir = tempfile::tempdir().expect("create pid tempdir");
        let pid_path = dir.path().join("server.pid");

        let incompatible = serde_json::to_vec(&serde_json::json!({
            "pid": std::process::id(),
            "version": "test",
            "started_at": "2026-06-17T00:00:00Z",
            "control_sock": dir.path().join("daemon.sock"),
            "rest": {
                "host": "127.0.0.1",
                "port": 43210,
            },
            "task_manager_sock": dir.path().join("task-manager.sock"),
        }))
        .expect("serialize incompatible pid fixture");
        write_owner_only_file(&pid_path, incompatible).expect("write incompatible pid fixture");

        let started = Instant::now();
        let err = wait_for_review_recording_daemon_pid_file_with_grace(
            &pid_path,
            Duration::from_secs(5),
            Duration::from_millis(25),
        )
        .await
        .expect_err("settled incompatible pid file should fail before full discovery timeout");

        assert!(
            started.elapsed() < Duration::from_secs(1),
            "incompatible daemon should not consume the full discovery timeout"
        );
        assert!(
            format!("{err:#}").contains("remained incompatible with review session recording"),
            "error should explain the settled incompatible daemon: {err:#}"
        );
    }

    #[test]
    fn push_on_pass_requires_auto_merge_policy() {
        let mut args = common_args();
        args.push_policy = ReviewPushPolicy::OnPass;
        let execution = ReviewExecution {
            working_copy: WorkingCopyMode::Worktree,
            concurrent_sessions: 1,
        };

        let err = validate_review_completion_policy(&args, execution)
            .expect_err("push-on-pass without auto merge must be rejected");
        let message = format!("{err:#}");
        assert!(
            message.contains("--push-policy on-pass requires --merge-policy on-pass"),
            "error should explain the policy dependency: {message}"
        );
    }

    #[test]
    fn auto_merge_policy_requires_isolated_working_copy() {
        let mut args = common_args();
        args.merge_policy = ReviewMergePolicy::OnPass;
        let execution = ReviewExecution {
            working_copy: WorkingCopyMode::InPlace,
            concurrent_sessions: 1,
        };

        let err = validate_review_completion_policy(&args, execution)
            .expect_err("auto merge in an in-place review must be rejected");
        let message = format!("{err:#}");
        assert!(
            message.contains("--merge-policy on-pass requires an isolated reviewer working copy"),
            "error should name the unsafe in-place combination: {message}"
        );
    }

    #[test]
    fn auto_merge_and_push_policy_accepts_isolated_working_copy() {
        let mut args = common_args();
        args.merge_policy = ReviewMergePolicy::OnPass;
        args.push_policy = ReviewPushPolicy::OnPass;
        let execution = ReviewExecution {
            working_copy: WorkingCopyMode::Worktree,
            concurrent_sessions: 1,
        };

        validate_review_completion_policy(&args, execution)
            .expect("auto merge plus push is valid with isolated workspaces");
    }

    #[test]
    fn default_reviewers_match_non_conditional_set() {
        let args = common_args();
        assert_eq!(
            resolve_reviewers(&args),
            DEFAULT_REVIEWERS.iter().map(|name| (*name).to_string()).collect::<Vec<_>>()
        );
    }

    #[test]
    fn shortcut_reviewers_select_and_dedupe_reviewers() {
        let mut args = common_args();
        args.security = true;
        args.test_integrity = true;
        args.reviewers = Some(vec!["security".to_string(), "corner_cases".to_string()]);

        assert_eq!(
            resolve_reviewers(&args),
            vec![
                "corner-cases".to_string(),
                "security".to_string(),
                "test-integrity".to_string()
            ]
        );
    }

    #[test]
    fn codebase_security_prompt_contains_focus_without_diff() {
        let mut args = common_args();
        args.security = true;
        args.focus.push("Review authorization-sensitive API boundaries".to_string());

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over all tracked files\nTracked files: 2".to_string(),
            file_list: vec![
                "services/api/src/lib.rs".to_string(),
                "services/auth/src/lib.rs".to_string(),
            ],
            diff: None,
        };
        let run_dir = tempfile::tempdir().expect("temp dir");

        let prompts = build_prompt_package(
            &AhLib::embedded(),
            &subject,
            &args,
            &[],
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .expect("build prompt package");

        assert_eq!(prompts.len(), 1);
        let prompt = &prompts[0].body;
        assert!(prompt.contains("Codebase Review Instructions"));
        assert!(prompt.contains("## Review Authorization and Safety"));
        assert!(prompt.contains("authorized defensive review of the local repository/workspace"));
        assert!(prompt.contains("mock services, fixtures, or local harnesses"));
        assert!(prompt.contains("Review authorization-sensitive API boundaries"));
        assert!(prompt.contains("## Completion Policy"));
        assert!(prompt.contains("- Merge policy: manual"));
        assert!(prompt.contains("- Push policy: never"));
        assert!(prompt.contains("Detector"));
        assert!(!prompt.contains("```diff"));
    }

    #[test]
    fn prompt_describes_auto_merge_and_push_policy() {
        let mut args = common_args();
        args.security = true;
        args.merge_policy = ReviewMergePolicy::OnPass;
        args.push_policy = ReviewPushPolicy::OnPass;

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over all tracked files\nTracked files: 1".to_string(),
            file_list: vec!["src/lib.rs".to_string()],
            diff: None,
        };
        let run_dir = tempfile::tempdir().expect("temp dir");

        let prompts = build_prompt_package(
            &AhLib::embedded(),
            &subject,
            &args,
            &[],
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .expect("build prompt package");

        let prompt = &prompts[0].body;
        assert!(prompt.contains("- Merge policy: on-pass"));
        assert!(prompt.contains("- Push policy: on-pass"));
        assert!(prompt.contains("automatically merge the"));
        assert!(prompt.contains("coordinator will push the invoking branch"));
        assert!(prompt.contains("no-branch remote"));
        assert!(prompt.contains("Clean reviews with no new commits do not push"));
        assert!(prompt.contains("Do not push changes yourself"));
    }

    #[test]
    fn embedded_review_prompts_do_not_advertise_hard_timeouts() {
        let mut args = common_args();
        args.security_suite = true;

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over all tracked files\nTracked files: 1".to_string(),
            file_list: vec!["src/lib.rs".to_string()],
            diff: None,
        };
        let run_dir = tempfile::tempdir().expect("temp dir");

        let prompts = build_prompt_package(
            &AhLib::embedded(),
            &subject,
            &args,
            &[],
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .expect("build prompt package");

        assert!(
            prompts.len() > 1,
            "security suite should exercise multiple embedded review prompts"
        );
        for prompt in prompts {
            assert!(
                !prompt.body.contains("timeout = \""),
                "{} prompt must not steer reviewers toward a hard wall-clock timeout",
                prompt.reviewer
            );
            assert!(
                !prompt.body.contains("review_timeout"),
                "{} prompt must not mention the retired review_timeout setting",
                prompt.reviewer
            );
        }
    }

    #[test]
    fn embedded_review_prompts_reject_indefinite_monitor_commands() {
        let mut args = common_args();
        args.security_suite = true;

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over all tracked files\nTracked files: 1".to_string(),
            file_list: vec!["src/lib.rs".to_string()],
            diff: None,
        };
        let run_dir = tempfile::tempdir().expect("temp dir");

        let prompts = build_prompt_package(
            &AhLib::embedded(),
            &subject,
            &args,
            &[],
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .expect("build prompt package");

        assert!(
            prompts.len() > 1,
            "security suite should exercise multiple embedded review prompts"
        );
        for prompt in prompts {
            assert!(
                prompt.body.contains("Tool commands must be finite"),
                "{} prompt must keep reviewers from leaving open-ended commands behind",
                prompt.reviewer
            );
            assert!(
                prompt.body.contains("`tail -f`"),
                "{} prompt must name the stale monitor pattern that can hang review completion",
                prompt.reviewer
            );
            assert!(
                prompt.body.contains("terminate any")
                    && prompt.body.contains("background monitor children"),
                "{} prompt must require cleanup before the final report",
                prompt.reviewer
            );
        }
    }

    #[test]
    fn path_scoped_codebase_prompt_tells_reviewers_not_to_drift() {
        let mut args = common_args();
        args.security = true;

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over services/api\nTracked files: 1".to_string(),
            file_list: vec!["services/api/src/lib.rs".to_string()],
            diff: None,
        };
        let run_dir = tempfile::tempdir().expect("temp dir");
        let paths = vec![PathBuf::from("services/api")];

        let prompts = build_prompt_package(
            &AhLib::embedded(),
            &subject,
            &args,
            &paths,
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .expect("build prompt package");

        let prompt = &prompts[0].body;
        assert!(prompt.contains("## Path Filter"));
        assert!(prompt.contains("services/api"));
        assert!(prompt.contains("Treat the path filter as the authoritative review target"));
        assert!(prompt.contains("Do not expand into unrelated subsystems"));
        assert!(
            !prompt.contains("test-rust-package"),
            "built-in review prompts must stay project-agnostic"
        );
        assert!(
            !prompt.contains("test-rust-single"),
            "built-in review prompts must stay project-agnostic"
        );
    }

    #[test]
    fn codebase_prompt_includes_project_fragment_from_ah_lib_overlay() {
        let mut args = common_args();
        args.security = true;

        let dir = tempfile::tempdir().expect("temp dir");
        let overlay = dir.path();
        std::fs::create_dir_all(overlay.join("review-agents/fragments"))
            .expect("create fragment dir");
        std::fs::write(
            overlay.join("review-agents/fragments/Project-Instructions.md"),
            "Use `project-test --case scoped-auth` for focused verification.",
        )
        .expect("write project fragment");

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over services/api\nTracked files: 1".to_string(),
            file_list: vec!["services/api/src/lib.rs".to_string()],
            diff: None,
        };
        let run_dir = tempfile::tempdir().expect("temp dir");
        let paths = vec![PathBuf::from("services/api")];
        let ah_lib = AhLib::new(None, Some(overlay.to_path_buf()));

        let prompts = build_prompt_package(
            &ah_lib,
            &subject,
            &args,
            &paths,
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .expect("build prompt package");

        let prompt = &prompts[0].body;
        assert!(prompt.contains("# PROJECT-SPECIFIC REVIEW INSTRUCTIONS"));
        assert!(prompt.contains("Use `project-test --case scoped-auth`"));
    }

    #[test]
    fn codebase_prompt_uses_project_configured_partial_overlay_with_fallback() {
        use clap::Parser as _;

        let mut args = common_args();
        args.security = true;

        let log = write_test_log(
            "project-configured-partial-ah-lib-overlay",
            "starting project-configured partial ah-lib overlay regression\n",
        );
        let failure_hint = || log_failure_hint(&log);
        let repo = tempfile::tempdir()
            .unwrap_or_else(|err| panic!("create temp repo: {err}; {}", failure_hint()));
        let overlay = repo.path().join("configured-ah-lib-overlay");
        std::fs::create_dir_all(overlay.join("review-agents")).unwrap_or_else(|err| {
            panic!(
                "create configured review agent overlay: {err}; {}",
                failure_hint()
            )
        });
        std::fs::write(
            overlay.join("review-agents/Security-Reviewer.md"),
            "# PROJECT-CONFIGURED SECURITY REVIEWER OVERRIDE",
        )
        .unwrap_or_else(|err| {
            panic!(
                "write configured reviewer override: {err}; {}",
                failure_hint()
            )
        });

        let conventional_overlay = repo.path().join(".ah/ah-lib-overlay/review-agents");
        std::fs::create_dir_all(&conventional_overlay).unwrap_or_else(|err| {
            panic!(
                "create conventional review agent overlay: {err}; {}",
                failure_hint()
            )
        });
        std::fs::write(
            conventional_overlay.join("Security-Reviewer.md"),
            "# REPO-LOCAL SECURITY REVIEWER DECOY",
        )
        .unwrap_or_else(|err| panic!("write repo-local reviewer decoy: {err}; {}", failure_hint()));

        let cli = crate::Cli::try_parse_from(["ah"])
            .unwrap_or_else(|err| panic!("parse CLI: {err}; {}", failure_hint()));
        let config = crate::config::AhLibConfig {
            path: None,
            overlay_path: Some(overlay.to_string_lossy().into_owned()),
        };
        let configured_ah_lib = cli.ah_lib_with_config(Some(&config));
        let ah_lib = review_ah_lib_for_repo(&configured_ah_lib, repo.path());
        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over services/api\nTracked files: 1".to_string(),
            file_list: vec!["services/api/src/lib.rs".to_string()],
            diff: None,
        };
        let run_dir = tempfile::tempdir()
            .unwrap_or_else(|err| panic!("create temp run dir: {err}; {}", failure_hint()));
        let paths = vec![PathBuf::from("services/api")];

        let prompts = build_prompt_package(
            &ah_lib,
            &subject,
            &args,
            &paths,
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .unwrap_or_else(|err| {
            panic!(
                "project-configured partial overlay must build a prompt: {err:#}; {}",
                failure_hint()
            )
        });
        let prompt = &prompts[0].body;
        std::fs::write(&log, prompt).unwrap_or_else(|err| {
            panic!("capture generated review prompt: {err}; {}", failure_hint())
        });

        assert!(
            prompt.contains("# PROJECT-CONFIGURED SECURITY REVIEWER OVERRIDE"),
            "configured overlay must override the reviewer asset; {}",
            failure_hint()
        );
        assert!(
            !prompt.contains("# REPO-LOCAL SECURITY REVIEWER DECOY"),
            "configured overlay must take precedence over the conventional repo overlay; {}",
            failure_hint()
        );
        assert!(
            prompt.contains("Defensive security work only"),
            "missing shared harness must fall back to the built-in library; {}",
            failure_hint()
        );
    }

    #[test]
    fn codebase_prompt_uses_repo_local_ah_lib_overlay_by_convention() {
        let mut args = common_args();
        args.security = true;

        let repo = tempfile::tempdir().expect("temp repo");
        let overlay = repo.path().join(".ah/ah-lib-overlay");
        std::fs::create_dir_all(overlay.join("review-agents/fragments"))
            .expect("create fragment dir");
        std::fs::write(
            overlay.join("review-agents/fragments/Project-Instructions.md"),
            "Repo-local reviewers must run `just test-rust-single focused_case`.",
        )
        .expect("write project fragment");

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over services/api\nTracked files: 1".to_string(),
            file_list: vec!["services/api/src/lib.rs".to_string()],
            diff: None,
        };
        let run_dir = tempfile::tempdir().expect("temp run dir");
        let paths = vec![PathBuf::from("services/api")];
        let ah_lib = review_ah_lib_for_repo(&AhLib::embedded(), repo.path());

        let prompts = build_prompt_package(
            &ah_lib,
            &subject,
            &args,
            &paths,
            run_dir.path(),
            &resolve_reviewers(&args),
        )
        .expect("build prompt package");

        let prompt = &prompts[0].body;
        assert!(prompt.contains("# PROJECT-SPECIFIC REVIEW INSTRUCTIONS"));
        assert!(prompt.contains("Repo-local reviewers must run `just test-rust-single"));
    }

    #[test]
    fn agent_harbor_project_fragment_requires_just_verification_targets() {
        let fragment_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(".ah/ah-lib-overlay/review-agents/fragments/Project-Instructions.md");
        let fragment = fs::read_to_string(&fragment_path).unwrap_or_else(|err| {
            panic!(
                "read Agent Harbor project review fragment {}: {err}",
                fragment_path.display()
            )
        });

        assert!(
            fragment.contains("Do not start a nested devshell"),
            "project review fragment must prevent VM/devcontainer reviewers from nesting devshells"
        );
        assert!(
            fragment.contains("do not run `nix develop`"),
            "project review fragment must ban raw nested nix develop verification"
        );
        assert!(
            fragment.contains("raw `cargo test`"),
            "project review fragment must steer reviewers away from raw cargo test verification"
        );
        assert!(
            fragment.contains("Use the repository's\n  `just` targets")
                || fragment.contains("Use the repository's `just` targets"),
            "project review fragment must require repository just targets"
        );
        assert!(
            fragment.contains("test-rust-package-focused")
                && fragment.contains("do not spawn Agent Harbor helper binaries"),
            "project review fragment must steer pure crate reviews to the focused \
             package target that does not cold-build the helper-binary set"
        );
        assert!(
            fragment.contains("Use `just test-rust-package <crate> ...`")
                && fragment.contains("prebuilt helper binaries"),
            "project review fragment must reserve the heavier package target for \
             tests that need prebuilt helper binaries"
        );
    }

    #[test]
    fn security_suite_expands_to_focused_reviewers() {
        let mut args = common_args();
        args.security_suite = true;

        assert_eq!(
            resolve_reviewers(&args),
            vec![
                "security-access-control".to_string(),
                "security-auth".to_string(),
                "security-execution-boundaries".to_string(),
                "security-injection".to_string(),
                "security-lifecycle".to_string(),
                "security-secrets".to_string(),
            ]
        );
    }

    #[test]
    fn focused_security_prompt_layers_base_and_specialist_prompts() {
        let args = common_args();
        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over all tracked files\nTracked files: 1".to_string(),
            file_list: vec!["services/api/src/lib.rs".to_string()],
            diff: None,
        };
        let output_file = Path::new("/tmp/security-access-control.json");

        let prompt = build_reviewer_prompt(
            &AhLib::embedded(),
            &subject,
            &args,
            &[],
            "security-access-control",
            output_file,
        )
        .expect("security prompt");

        assert!(prompt.body.contains("TOPIC: SECURITY REVIEW"));
        assert!(prompt.body.contains("SPECIALIST PASS: AUTHORIZATION, ACCESS CONTROL, AND IDOR"));
        assert!(prompt.body.contains("/tmp/security-access-control.json"));
        assert!(prompt.body.contains("REQUIRED OUTPUT SCHEMA (STRICT JSON)"));
        assert!(prompt.body.contains("Do not include comments, trailing commas"));
        assert!(!prompt.body.contains("// Critical verification failures"));
    }

    #[test]
    #[cfg(unix)]
    fn prompt_files_are_owner_only_even_when_rewritten() {
        let mut args = common_args();
        args.security = true;
        let run_dir = tempfile::tempdir().expect("temp dir");
        let prompt_dir = run_dir.path().join("prompts");
        fs::create_dir_all(&prompt_dir).expect("create prompt dir");
        let prompt_file = prompt_dir.join("security.prompt.md");
        fs::write(&prompt_file, "old broad prompt").expect("seed prompt");
        fs::set_permissions(&prompt_file, fs::Permissions::from_mode(0o644))
            .expect("make prompt broad");

        let prompt = ReviewerPrompt {
            reviewer: "security".to_string(),
            body: "review prompt contains sk-proj-review-secret".to_string(),
            output_file: run_dir.path().join("ah-review-security.json"),
        };
        let runs = write_prompt_files(&args, run_dir.path(), &[prompt]).expect("write prompts");

        assert_eq!(runs[0].prompt_file, prompt_file);
        assert_eq!(
            fs::read_to_string(&runs[0].prompt_file).expect("read prompt"),
            "review prompt contains sk-proj-review-secret"
        );
        assert_eq!(
            mode_bits(&runs[0].prompt_file),
            0o600,
            "review prompts can contain diff secrets and must be owner-only"
        );
    }

    #[test]
    fn prepared_reviewer_prompt_can_use_workspace_relative_report_path() {
        let args = common_args();
        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over all tracked files\nTracked files: 1".to_string(),
            file_list: vec!["services/api/src/lib.rs".to_string()],
            diff: None,
        };
        let output_file =
            Path::new("/workspace/repo/target/ah-review/run-123/ah-review-security-auth.json");
        let prompt_output_file = Path::new("target/ah-review/run-123/ah-review-security-auth.json");

        let prompt = build_reviewer_prompt_with_report_path(
            &AhLib::embedded(),
            &subject,
            &args,
            &[],
            "security-auth",
            output_file,
            prompt_output_file,
        )
        .expect("security prompt");

        assert_eq!(prompt.output_file, output_file);
        assert!(prompt.body.contains("target/ah-review/run-123/ah-review-security-auth.json"));
        assert!(
            !prompt
                .body
                .contains("/workspace/repo/target/ah-review/run-123/ah-review-security-auth.json")
        );
    }

    #[test]
    fn launcher_args_use_direct_foreground_agent_prompt_file() {
        let mut args = common_args();
        args.agent = AgentSoftware::Codex;
        args.model = Some("gpt-5.2".to_string());
        args.allow_network = Some(false);
        args.home_isolation = HomeIsolationMode::Host;
        let prompt_file = Path::new("/tmp/review prompt.md");
        let repo_root = Path::new("/workspace/repo");

        let command_args =
            build_launcher_args(&args, prompt_file, repo_root, WorkingCopyMode::InPlace)
                .expect("args");

        assert_eq!(command_args[0], "codex");
        assert!(command_args.contains(&"--non-interactive".to_string()));
        assert!(command_args.windows(2).any(|w| w == ["--prompt-file", "/tmp/review prompt.md"]));
        assert!(command_args.windows(2).any(|w| w == ["--working-copy", "in-place"]));
        assert!(command_args.windows(2).any(|w| w == ["--model", "gpt-5.2"]));
        assert!(command_args.windows(2).any(|w| w == ["--allow-network", "false"]));
        assert!(command_args.windows(2).any(|w| w == ["--home-isolation", "host"]));
    }

    #[test]
    fn review_changes_cli_accepts_grok_agent() {
        use clap::Parser;

        let cli = crate::Cli::try_parse_from([
            "ah",
            "review",
            "changes",
            "--agent",
            "grok",
            "--security",
        ])
        .expect("ah review changes --agent grok should parse");

        let command = cli.command.expect("command");
        let crate::Commands::Review(ReviewArgs {
            command: ReviewCommand::Changes(args),
        }) = command
        else {
            panic!("expected review changes command");
        };
        assert_eq!(args.common.agent, AgentSoftware::Grok);
        assert!(args.common.security);
    }

    #[test]
    fn launcher_args_use_direct_grok_for_review_agents() {
        let mut args = common_args();
        args.agent = AgentSoftware::Grok;
        args.model = Some("grok-composer-2.5-fast".to_string());
        args.account = Some("grok-work".to_string());
        let prompt_file = Path::new("/tmp/grok-review.prompt.md");
        let repo_root = Path::new("/workspace/repo");

        let command_args =
            build_launcher_args(&args, prompt_file, repo_root, WorkingCopyMode::InPlace)
                .expect("args");

        assert_eq!(command_args[0], "grok");
        assert!(command_args.contains(&"--non-interactive".to_string()));
        assert!(
            command_args
                .windows(2)
                .any(|w| w == ["--prompt-file", "/tmp/grok-review.prompt.md"])
        );
        assert!(command_args.windows(2).any(|w| w == ["--model", "grok-composer-2.5-fast"]));
        assert!(command_args.windows(2).any(|w| w == ["--account", "grok-work"]));
    }

    #[test]
    fn launcher_args_allow_network_by_default_for_review_agents() {
        let args = common_args();
        let prompt_file = Path::new("/tmp/review.prompt.md");
        let repo_root = Path::new("/workspace/repo");

        let command_args =
            build_launcher_args(&args, prompt_file, repo_root, WorkingCopyMode::InPlace)
                .expect("args");

        assert!(command_args.windows(2).any(|w| w == ["--allow-network", "true"]));
    }

    #[test]
    fn launcher_args_preserve_explicit_network_deny_for_review_agents() {
        let mut args = common_args();
        args.allow_network = Some(false);
        let prompt_file = Path::new("/tmp/review.prompt.md");
        let repo_root = Path::new("/workspace/repo");

        let command_args =
            build_launcher_args(&args, prompt_file, repo_root, WorkingCopyMode::InPlace)
                .expect("args");

        assert!(command_args.windows(2).any(|w| w == ["--allow-network", "false"]));
    }

    #[test]
    fn default_review_execution_runs_in_place_sequentially() {
        let args = common_args();

        assert_eq!(
            resolve_review_execution(&args, 6).expect("execution"),
            ReviewExecution {
                working_copy: WorkingCopyMode::InPlace,
                concurrent_sessions: 1
            }
        );
    }

    #[test]
    fn isolated_review_defaults_to_all_reviewers_for_unrestricted_agent() {
        let mut args = common_args();
        args.agent = AgentSoftware::Codex;
        args.working_copy = Some(WorkingCopyMode::Isolated);

        assert_eq!(
            resolve_review_execution(&args, 4).expect("execution"),
            ReviewExecution {
                working_copy: WorkingCopyMode::Isolated,
                concurrent_sessions: 4
            }
        );
    }

    /// Minimal `Multiplexer` impl that records the calls
    /// `launch_parallel_review_panes` makes. We only need the calls in the
    /// happy path: `open_window`, `list_panes`, `split_pane`,
    /// `balance_panes`.
    #[derive(Default)]
    struct RecordingMux {
        windows: std::sync::Mutex<u32>,
        panes: std::sync::Mutex<u32>,
        balanced: std::sync::Mutex<Vec<String>>,
    }

    impl ah_mux_core::Multiplexer for RecordingMux {
        fn id(&self) -> &'static str {
            "recording"
        }
        fn is_available(&self) -> bool {
            true
        }
        fn version(&self) -> Option<String> {
            None
        }
        fn open_window(
            &self,
            _opts: &ah_mux_core::WindowOptions,
        ) -> Result<ah_mux_core::WindowId, ah_mux_core::MuxError> {
            let mut n = self.windows.lock().unwrap();
            *n += 1;
            Ok(format!("recording:{n}"))
        }
        fn split_pane(
            &self,
            _window: Option<&ah_mux_core::WindowId>,
            _target: Option<&ah_mux_core::PaneId>,
            _dir: ah_mux_core::SplitDirection,
            _percent: Option<u8>,
            _opts: &ah_mux_core::CommandOptions,
            _initial_cmd: Option<&str>,
        ) -> Result<ah_mux_core::PaneId, ah_mux_core::MuxError> {
            let mut n = self.panes.lock().unwrap();
            *n += 1;
            Ok(format!("recording-pane-{n}"))
        }
        fn balance_panes(
            &self,
            window: &ah_mux_core::WindowId,
        ) -> Result<(), ah_mux_core::MuxError> {
            self.balanced.lock().unwrap().push(window.clone());
            Ok(())
        }
        fn run_command(
            &self,
            _pane: &ah_mux_core::PaneId,
            _cmd: &str,
            _opts: &ah_mux_core::CommandOptions,
        ) -> Result<(), ah_mux_core::MuxError> {
            Ok(())
        }
        fn focus_window(
            &self,
            _window: &ah_mux_core::WindowId,
        ) -> Result<(), ah_mux_core::MuxError> {
            Ok(())
        }
        fn focus_pane(&self, _pane: &ah_mux_core::PaneId) -> Result<(), ah_mux_core::MuxError> {
            Ok(())
        }
        fn list_windows(
            &self,
            _title_substr: Option<&str>,
        ) -> Result<Vec<ah_mux_core::WindowId>, ah_mux_core::MuxError> {
            Ok(Vec::new())
        }
        fn list_panes(
            &self,
            window: &ah_mux_core::WindowId,
        ) -> Result<Vec<ah_mux_core::PaneId>, ah_mux_core::MuxError> {
            // Pretend the freshly-opened window starts with one pane.
            Ok(vec![format!("{window}.0")])
        }
    }

    fn make_plan(reviewer: &str, idx: usize) -> ParallelReviewerRun {
        ParallelReviewerRun {
            reviewer: reviewer.to_string(),
            workspace: PreparedReviewWorkspace {
                exec_path: PathBuf::from(format!("/tmp/ws-{idx}")),
                cleanup_token: None,
                working_copy: "in-place".to_string(),
                provider: "git".to_string(),
                task_branch: None,
                base_commit: None,
            },
            prompt_file: PathBuf::from(format!("/tmp/p-{idx}.md")),
            archived_prompt_file: PathBuf::from(format!("/tmp/arch-p-{idx}.md")),
            output_file: PathBuf::from(format!("/tmp/o-{idx}.json")),
            archived_output_file: PathBuf::from(format!("/tmp/arch-o-{idx}.json")),
            remote_patch_file: None,
            status_file: PathBuf::from(format!("/tmp/s-{idx}.status")),
            agent: AgentSoftware::Codex,
            args: Vec::new(),
            command: format!("echo {reviewer}"),
            recording_env: Vec::new(),
            _credential_projection: None,
        }
    }

    #[test]
    fn launch_parallel_review_panes_rebalances_after_every_split() {
        // Bug D: pre-fix, the recursive 50/50 splits left later panes too
        // narrow to observe (`tmux capture-pane` returned blanks for the
        // 2-col panes). After all panes are created the launcher must
        // call `balance_panes` so multiplexers like tmux can apply a
        // tiled layout.
        //
        // Rebalancing only *after* the loop was not enough, and this assertion
        // used to require exactly that single call. Each split halves the pane
        // it splits and the new pane is the next split's source, so the space
        // available halves geometrically: on tmux 3.6a a plain 80x24 window
        // runs out at the fifth pane and even 400x300 runs out at the ninth,
        // with "no space for new pane" aborting the whole run before any
        // reviewer started. Rebalancing between splits keeps the panes equal
        // and makes the reviewer count independent of the window geometry.
        let mux = RecordingMux::default();
        let run_dir = PathBuf::from("/tmp/rev-run");
        let repo_root = PathBuf::from("/tmp/rev-repo");
        let plans = [
            make_plan("security-access-control", 0),
            make_plan("security-auth", 1),
            make_plan("security-injection", 2),
        ];
        launch_parallel_review_panes(&mux, &run_dir, &repo_root, &plans).expect("launch");

        let balanced = mux.balanced.lock().unwrap().clone();
        // Two splits for three reviewers, each followed by a rebalance, plus
        // the final tidy-up pass.
        assert_eq!(
            balanced,
            vec![
                "recording:1".to_string(),
                "recording:1".to_string(),
                "recording:1".to_string(),
            ],
            "balance_panes must run after every split (not only once at the \
             end) and always on the launched window"
        );
    }

    /// The rebalance must keep pace with the splits for any reviewer count, so
    /// that no geometry can run the layout out of space.
    #[test]
    fn every_reviewer_pane_is_rebalanced_for_larger_reviewer_counts() {
        let run_dir = PathBuf::from("/tmp/rev-run");
        let repo_root = PathBuf::from("/tmp/rev-repo");

        // Nine is the real review's reviewer count, which is what exposed the
        // bug; check the neighbours too so an off-by-one cannot hide.
        for reviewers in [2usize, 5, 9, 12] {
            let mux = RecordingMux::default();
            let plans: Vec<ParallelReviewerRun> =
                (0..reviewers).map(|idx| make_plan(&format!("reviewer-{idx}"), idx)).collect();
            launch_parallel_review_panes(&mux, &run_dir, &repo_root, &plans).expect("launch");

            let splits = *mux.panes.lock().unwrap();
            let rebalances = mux.balanced.lock().unwrap().len();
            assert_eq!(
                splits as usize,
                reviewers - 1,
                "{reviewers} reviewers should mean {} splits",
                reviewers - 1
            );
            assert_eq!(
                rebalances,
                splits as usize + 1,
                "{reviewers} reviewers: expected one rebalance per split plus a \
                 final pass, got {rebalances} for {splits} splits"
            );
        }
    }

    #[test]
    fn launch_parallel_review_panes_skips_rebalance_for_single_reviewer() {
        // When there's only one reviewer there's only one pane in the
        // window and nothing to rebalance; we shouldn't waste an mux call.
        let mux = RecordingMux::default();
        let run_dir = PathBuf::from("/tmp/rev-run");
        let repo_root = PathBuf::from("/tmp/rev-repo");
        let plans = [make_plan("security-auth", 0)];
        launch_parallel_review_panes(&mux, &run_dir, &repo_root, &plans).expect("launch");

        assert!(
            mux.balanced.lock().unwrap().is_empty(),
            "balance_panes must not be called when only one reviewer pane exists"
        );
    }

    #[test]
    fn isolated_review_caps_default_concurrency_for_claude_agent() {
        // The bundled Claude Code binary, and the OAuth-quota-backed `claude`
        // launcher in general, falls over (ConnectionRefused / wrapped 429s)
        // when too many instances run on one host at once. Until a more
        // dynamic detector lands, the default `--jobs` for Claude is capped
        // even with `--working-copy isolated`. Users can override with
        // `--jobs N`.
        let mut args = common_args();
        args.agent = AgentSoftware::Claude;
        args.working_copy = Some(WorkingCopyMode::Isolated);

        let execution = resolve_review_execution(&args, 6).expect("execution");
        assert_eq!(execution.working_copy, WorkingCopyMode::Isolated);
        assert!(
            execution.concurrent_sessions <= 2,
            "expected Claude default isolated concurrency to be capped (<=2), got {}",
            execution.concurrent_sessions
        );
        assert!(execution.concurrent_sessions >= 1);
    }

    #[test]
    fn isolated_review_claude_jobs_override_bypasses_cap() {
        // Explicit `--jobs N` must be honoured even past the agent cap, so
        // users with their own quota headroom can still get full parallelism.
        let mut args = common_args();
        args.agent = AgentSoftware::Claude;
        args.working_copy = Some(WorkingCopyMode::Isolated);
        args.jobs = Some(5);

        let execution = resolve_review_execution(&args, 6).expect("execution");
        assert_eq!(execution.concurrent_sessions, 5);
    }

    #[test]
    fn jobs_override_can_run_in_place_concurrently() {
        let mut args = common_args();
        args.working_copy = Some(WorkingCopyMode::InPlace);
        args.jobs = Some(3);

        assert_eq!(
            resolve_review_execution(&args, 8).expect("execution"),
            ReviewExecution {
                working_copy: WorkingCopyMode::InPlace,
                concurrent_sessions: 3
            }
        );
    }

    #[test]
    fn jobs_zero_is_rejected() {
        let mut args = common_args();
        args.jobs = Some(0);

        let error = resolve_review_execution(&args, 2).expect_err("jobs rejected");
        assert!(
            error.to_string().contains("--jobs must be at least 1"),
            "{error:?}"
        );
    }

    #[test]
    fn launcher_args_accept_isolated_working_copy_and_snapshot_provider() {
        let mut args = common_args();
        args.fs_snapshots = crate::tui::FsSnapshotsType::Git;
        let command_args = build_launcher_args(
            &args,
            Path::new("/tmp/review.prompt.md"),
            Path::new("/workspace/repo"),
            WorkingCopyMode::Isolated,
        )
        .expect("args");

        assert!(command_args.windows(2).any(|w| w == ["--working-copy", "isolated"]));
        assert!(command_args.windows(2).any(|w| w == ["--fs-snapshots", "git"]));
    }

    #[test]
    fn launcher_args_forward_remote_sandbox_controls() {
        let mut args = common_args();
        args.sandbox_type = "devcontainer".to_string();
        args.allow_network = Some(true);
        args.allow_containers = Some(false);
        args.allow_vms = Some(true);
        args.allow_kvm = Some(false);
        args.vm_orchestrator = "devcontainer".to_string();
        args.vm_guest_os = "linux".to_string();
        args.vm_name = Some("ah-linux-nixos-24.11-agent-harbor".to_string());
        args.starting_point = Some(ah_domain_types::starting_point::StartingPointMode::Clean);

        let command_args = build_launcher_args(
            &args,
            Path::new("/tmp/review.prompt.md"),
            Path::new("/workspace/repo"),
            WorkingCopyMode::InPlace,
        )
        .expect("args");

        assert!(command_args.windows(2).any(|w| w == ["--sandbox-type", "devcontainer"]));
        assert!(command_args.windows(2).any(|w| w == ["--allow-network", "true"]));
        assert!(command_args.windows(2).any(|w| w == ["--allow-containers", "false"]));
        assert!(command_args.windows(2).any(|w| w == ["--allow-vms", "true"]));
        assert!(command_args.windows(2).any(|w| w == ["--allow-kvm", "false"]));
        assert!(command_args.windows(2).any(|w| w == ["--vm-orchestrator", "devcontainer"]));
        assert!(command_args.windows(2).any(|w| w == ["--vm-guest-os", "linux"]));
        assert!(
            command_args
                .windows(2)
                .any(|w| w == ["--vm-name", "ah-linux-nixos-24.11-agent-harbor"])
        );
        assert!(command_args.windows(2).any(|w| w == ["--starting-point", "clean"]));
    }

    #[test]
    fn launcher_args_normalize_remote_vm_sandbox_alias() {
        let mut args = common_args();
        args.sandbox_type = "remote-vm".to_string();
        args.vm_orchestrator = "qemu".to_string();
        args.vm_guest_os = "linux".to_string();
        args.starting_point = Some(ah_domain_types::starting_point::StartingPointMode::Dirty);

        let command_args = build_launcher_args(
            &args,
            Path::new("/tmp/review.prompt.md"),
            Path::new("/workspace/repo"),
            WorkingCopyMode::Isolated,
        )
        .expect("args");

        assert!(
            uses_remote_review_sandbox(&args),
            "remote-vm must be treated as a remote review sandbox"
        );
        assert_eq!(
            review_recording_workspace_provider(&args, WorkingCopyMode::Isolated).as_deref(),
            Some("remote-vm")
        );
        assert!(command_args.windows(2).any(|w| w == ["--sandbox-type", "vm"]));
        assert!(
            !command_args.windows(2).any(|w| w == ["--sandbox-type", "remote-vm"]),
            "remote-vm is a review-level alias; child launchers accept vm"
        );
        assert!(command_args.windows(2).any(|w| w == ["--vm-orchestrator", "qemu"]));
        assert!(command_args.windows(2).any(|w| w == ["--vm-guest-os", "linux"]));
        assert!(command_args.windows(2).any(|w| w == ["--starting-point", "dirty"]));
    }

    #[test]
    fn remote_review_launcher_preserves_requested_working_copy() {
        let mut args = common_args();
        args.sandbox_type = "devcontainer".to_string();
        args.vm_orchestrator = "devcontainer".to_string();

        assert_eq!(
            reviewer_launcher_working_copy(&args, WorkingCopyMode::Isolated),
            WorkingCopyMode::Isolated,
            "remote devcontainer reviews must let the guest prepare the isolated workspace"
        );

        let command_args = build_launcher_args(
            &args,
            Path::new("/tmp/review.prompt.md"),
            Path::new("/workspace/repo"),
            reviewer_launcher_working_copy(&args, WorkingCopyMode::Isolated),
        )
        .expect("args");

        assert!(
            command_args.windows(2).any(|w| w == ["--working-copy", "isolated"]),
            "remote review launcher args must not collapse isolated mode to in-place: {command_args:?}"
        );
    }

    #[test]
    fn local_prepared_review_launcher_runs_inside_prepared_workspace() {
        let args = common_args();

        assert_eq!(
            reviewer_launcher_working_copy(&args, WorkingCopyMode::Isolated),
            WorkingCopyMode::InPlace,
            "local prepared reviews launch inside the prepared workspace"
        );
    }

    #[tokio::test]
    async fn remote_review_sandbox_skips_host_workspace_snapshot_prepare() {
        let log_path = std::env::temp_dir().join(format!(
            "ah-review-remote-workspace-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(&log_path, "starting remote review workspace regression\n")
            .expect("test log should be created");

        let mut args = common_args();
        args.sandbox_type = "devcontainer".to_string();
        args.fs_snapshots = crate::tui::FsSnapshotsType::Zfs;
        let repo = tempfile::tempdir().expect("temp repo should be created");

        let workspace = prepare_review_workspace(
            &args,
            repo.path(),
            repo.path(),
            "security-execution-boundaries",
            WorkingCopyMode::Isolated,
        )
        .await
        .expect("remote review must not require host ZFS workspace preparation");

        assert_eq!(workspace.exec_path, repo.path());
        assert_eq!(workspace.cleanup_token, None);
        assert_eq!(workspace.provider, "remote-devcontainer");
        assert_eq!(workspace.working_copy, "isolated");
    }

    #[tokio::test]
    async fn remote_vm_alias_skips_host_workspace_snapshot_prepare() {
        let mut args = common_args();
        args.sandbox_type = "remote-vm".to_string();
        args.vm_orchestrator = "qemu".to_string();
        args.fs_snapshots = crate::tui::FsSnapshotsType::Zfs;
        let repo = tempfile::tempdir().expect("temp repo should be created");

        let workspace = prepare_review_workspace(
            &args,
            repo.path(),
            repo.path(),
            "security-lifecycle",
            WorkingCopyMode::Isolated,
        )
        .await
        .expect("remote-vm review alias must not require host ZFS workspace preparation");

        assert_eq!(workspace.exec_path, repo.path());
        assert_eq!(workspace.cleanup_token, None);
        assert_eq!(workspace.provider, "remote-vm");
        assert_eq!(workspace.working_copy, "isolated");
    }

    #[test]
    fn executable_command_shell_escapes_every_argument() {
        let log = write_test_log(
            "executable-command-shell-escaping",
            "verifies executable and argument text cannot inject multiplexer shell commands\n",
        );
        let args = vec![
            "claude".to_string(),
            "--prompt-file".to_string(),
            "/tmp/review's prompt; touch nope".to_string(),
        ];

        assert_eq!(
            format_executable_command(Path::new("/tmp/ah binary"), &args)
                .expect("UTF-8 executable path should render"),
            "'/tmp/ah binary' 'claude' '--prompt-file' '/tmp/review'\\''s prompt; touch nope'",
            "{}",
            log_failure_hint(&log)
        );
    }

    #[cfg(unix)]
    #[test]
    fn multiplexer_command_rejects_non_utf8_executable_without_lossy_fallback() {
        use std::os::unix::ffi::OsStringExt as _;

        let log = write_test_log(
            "multiplexer-command-rejects-non-utf8-executable",
            "verifies executable paths are never rendered lossily for a shell backend\n",
        );
        let path = PathBuf::from(OsString::from_vec(b"/tmp/ah-\xff".to_vec()));
        let error = format_executable_command(&path, &["codex".to_string()])
            .expect_err("non-UTF-8 executable must fail closed at a UTF-8 shell boundary");

        assert!(
            error.to_string().contains("not valid UTF-8"),
            "unexpected non-UTF-8 path error: {error:#}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn multiplexer_environment_rejects_shell_identifier_injection() {
        let log = write_test_log(
            "multiplexer-environment-rejects-name-injection",
            "verifies environment names cannot inject shell syntax\n",
        );
        let error = review_shell_env_export_prelude(&[(
            OsString::from("AH_OK; touch injected"),
            OsString::from("value"),
        )])
        .expect_err("a hostile environment name must not reach the shell command");

        assert!(
            error.to_string().contains("not a valid shell identifier"),
            "unexpected invalid-name error: {error:#}; {}",
            log_failure_hint(&log)
        );
    }

    #[cfg(unix)]
    #[test]
    fn multiplexer_environment_rejects_non_utf8_values_without_lossy_fallback() {
        use std::os::unix::ffi::OsStringExt as _;

        let log = write_test_log(
            "multiplexer-environment-rejects-non-utf8-value",
            "verifies shell environment rendering fails closed on native non-UTF-8 bytes\n",
        );
        let error = review_shell_env_export_prelude(&[(
            OsString::from("AH_BIN"),
            OsString::from_vec(b"/tmp/ah-\xff".to_vec()),
        )])
        .expect_err("a non-UTF-8 environment value must not be rendered lossily");

        assert!(
            error.to_string().contains("not valid UTF-8"),
            "unexpected non-UTF-8 value error: {error:#}; {}",
            log_failure_hint(&log)
        );
    }

    #[cfg(unix)]
    #[test]
    fn multiplexer_script_rejects_non_utf8_paths_without_lossy_fallback() {
        use std::os::unix::ffi::OsStringExt as _;

        let log = write_test_log(
            "multiplexer-script-rejects-non-utf8-path",
            "verifies shell path rendering fails closed on native non-UTF-8 bytes\n",
        );
        let cwd = PathBuf::from(OsString::from_vec(b"/tmp/review-\xff".to_vec()));
        let error = build_review_shell_script(
            "true",
            &cwd,
            Path::new("/tmp/report"),
            Path::new("/tmp/status"),
            Path::new("/tmp/return"),
            "",
        )
        .expect_err("a non-UTF-8 shell path must not be rendered lossily");

        assert!(
            error.to_string().contains("not valid UTF-8"),
            "unexpected non-UTF-8 path error: {error:#}; {}",
            log_failure_hint(&log)
        );
    }

    #[test]
    fn review_shell_env_prelude_preserves_only_selected_agent_credentials() {
        let prelude = review_shell_env_unset_prelude_for(
            &["GEMINI_API_KEY", "GOOGLE_API_KEY", "OPENAI_API_KEY"],
            review_preserved_credential_env_vars(AgentSoftware::Gemini),
            |key| key == "GEMINI_API_KEY" || key == "OPENAI_API_KEY",
        );

        assert!(!prelude.contains("unset GEMINI_API_KEY\n"));
        assert!(prelude.contains("unset GOOGLE_API_KEY\n"));
        assert!(prelude.contains("unset OPENAI_API_KEY\n"));
    }

    #[test]
    fn review_shell_env_prelude_preserves_grok_credentials() {
        let prelude = review_shell_env_unset_prelude_for(
            &["XAI_API_KEY", "GROK_CODE_XAI_API_KEY", "OPENAI_API_KEY"],
            review_preserved_credential_env_vars(AgentSoftware::Grok),
            |key| key == "XAI_API_KEY" || key == "GROK_CODE_XAI_API_KEY" || key == "OPENAI_API_KEY",
        );

        assert!(!prelude.contains("unset XAI_API_KEY\n"));
        assert!(!prelude.contains("unset GROK_CODE_XAI_API_KEY\n"));
        assert!(prelude.contains("unset OPENAI_API_KEY\n"));
    }

    #[test]
    fn review_recording_daemon_spawn_env_scrubs_all_credentials() {
        let scrubbed = scrub_review_daemon_spawn_env(vec![
            (
                OsString::from("OPENAI_API_KEY"),
                OsString::from("sk-openai"),
            ),
            (
                OsString::from("GEMINI_API_KEY"),
                OsString::from("AIza-gemini"),
            ),
            (OsString::from("GITHUB_TOKEN"), OsString::from("ghp-test")),
            (
                OsString::from(CREDENTIALS_STORAGE_OVERRIDE_ENV),
                OsString::from("/tmp/stale-review-credentials"),
            ),
            (OsString::from("PATH"), OsString::from("/bin:/usr/bin")),
        ]);

        assert!(
            scrubbed.iter().all(|(key, _)| key != OsStr::new("OPENAI_API_KEY")
                && key != OsStr::new("GEMINI_API_KEY")
                && key != OsStr::new("GITHUB_TOKEN")
                && key != OsStr::new(CREDENTIALS_STORAGE_OVERRIDE_ENV))
        );
        assert!(
            scrubbed
                .iter()
                .any(|(key, value)| key == OsStr::new("PATH")
                    && value == OsStr::new("/bin:/usr/bin"))
        );
    }

    #[test]
    fn review_shell_env_export_prelude_exports_recording_daemon_variables() {
        let recording_env = vec![(
            OsString::from("AH_DAEMON_PID_FILE"),
            OsString::from("/tmp/ah-review/run/recording-daemon/server.pid"),
        )];

        assert_eq!(
            review_shell_env_export_prelude(&recording_env)
                .expect("recording daemon environment should render"),
            "export AH_DAEMON_PID_FILE='/tmp/ah-review/run/recording-daemon/server.pid'\n"
        );
    }

    #[test]
    fn review_shell_command_waits_for_launcher_after_stable_report_file() {
        let recording_env = vec![
            (
                OsString::from(REVIEW_RECORDING_AH_BIN_ENV),
                OsString::from("/tmp/ah-review/run/recording-daemon/ah"),
            ),
            (
                OsString::from("AH_DAEMON_PID_FILE"),
                OsString::from("/tmp/ah-review/run/recording-daemon/server.pid"),
            ),
        ];
        let command = build_review_shell_command(
            &["gemini".to_string(), "--non-interactive".to_string()],
            AgentSoftware::Gemini,
            Path::new("/workspace/repo"),
            Path::new("/workspace/repo/target/ah-review/run/ah-review-security.json"),
            Path::new("/tmp/ah-review/run/ah-review-security.status"),
            Path::new("/workspace/original"),
            &recording_env,
        )
        .expect("shell command");

        assert!(command.contains("review_pid=$!"));
        assert!(command.contains("/tmp/ah-review/run/recording-daemon/ah"));
        assert!(command.contains("AH_DAEMON_PID_FILE"));
        assert!(command.contains("/tmp/ah-review/run/recording-daemon/server.pid"));
        assert!(!command.contains("start_time=$(date +%s)"));
        assert!(!command.contains("timeout_seconds=1800"));
        assert!(!command.contains("timed out after"));
        assert!(command.contains("report_size_before=$(wc -c <"));
        assert!(command.contains("export AH_REVIEW_ACCEPTED_REPORT_FILE="));
        assert!(command.contains("wait \"$review_pid\"\n      status=$?"));
        assert!(!command.contains("terminate_review_process_tree \"$review_pid\""));
        assert!(command.contains("ah-review-security.json"));
    }

    #[test]
    fn review_shell_command_pins_ah_bin_when_recording_environment_omits_it() {
        let log = write_test_log(
            "review-shell-command-pins-ah-bin-fallback",
            "verifies a multiplexer child cannot inherit a stale ambient AH_BIN\n",
        );
        let command = build_review_shell_command(
            &["codex".to_string(), "--no-record".to_string()],
            AgentSoftware::Codex,
            Path::new("/workspace/repo"),
            Path::new("/tmp/report.json"),
            Path::new("/tmp/report.status"),
            Path::new("/workspace/repo"),
            &[],
        )
        .unwrap_or_else(|error| {
            panic!(
                "fallback review shell command should render: {error:#}; {}",
                log_failure_hint(&log)
            )
        });

        assert!(
            command.contains("export AH_BIN="),
            "multiplexer command must override ambient AH_BIN; {}",
            log_failure_hint(&log)
        );
        let executable_name = std::env::current_exe()
            .expect("locate current test executable")
            .file_name()
            .expect("test executable filename")
            .to_str()
            .expect("current test executable filename must be UTF-8")
            .to_owned();
        assert!(
            command.contains(&executable_name),
            "multiplexer command must name the current executable; {}",
            log_failure_hint(&log)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn review_shell_script_accepts_stable_report_without_killing_recorded_launcher() {
        let dir = tempfile::tempdir().expect("temp dir");
        let output_file = dir.path().join("ah-review-security.json");
        let status_file = dir.path().join("ah-review-security.status");
        let child_pid_file = dir.path().join("reviewer-grandchild.pid");
        let log_file = dir.path().join(format!(
            "review-shell-stable-report-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(
            &log_file,
            "starting stable-report shell wrapper regression\n",
        )
        .expect("write log");

        let reviewed_child = format!(
            "sleep 30 & child=$!; printf '%s\\n' \"$child\" > {}; wait \"$child\"",
            shell_escape(&child_pid_file.display().to_string())
        );
        let reviewed_child = format!("sh -c {}", shell_escape(&reviewed_child));
        let recorded_launcher_wrapper =
            crate::agent_launchers::build_review_accepted_report_wrapper_script(
                &reviewed_child,
                &output_file,
            );
        let command = format!("sh -lc {}", shell_escape(&recorded_launcher_wrapper));
        let script = build_review_shell_script(
            &command,
            dir.path(),
            &output_file,
            &status_file,
            dir.path(),
            "",
        )
        .expect("UTF-8 review shell paths should render");

        let log = fs::OpenOptions::new().append(true).open(&log_file).expect("open log");
        let mut child = Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("SHELL", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone().expect("clone stdout log")))
            .stderr(Stdio::from(log))
            .spawn()
            .expect("run shell script");

        let child_pid_text = wait_for_text_file(&child_pid_file, Duration::from_secs(5))
            .await
            .unwrap_or_else(|| {
                panic!(
                    "reviewer child pid file was not written; {}",
                    log_failure_hint(&log_file)
                )
            });
        let child_pid: libc::pid_t = child_pid_text.trim().parse().unwrap_or_else(|err| {
            panic!(
                "reviewer child pid should parse: {err}; {}",
                log_failure_hint(&log_file)
            )
        });

        fs::write(
            &output_file,
            r#"{"reviewer":"security","verdict":"pass","blocking_issues":[]}"#,
        )
        .expect("write stable report");

        let status = tokio::time::timeout(Duration::from_secs(15), child.wait())
            .await
            .unwrap_or_else(|_| {
                let _ = child.start_kill();
                panic!(
                    "stable-report wrapper did not exit; {}",
                    log_failure_hint(&log_file)
                )
            })
            .expect("wait shell script");

        assert!(
            status.success(),
            "outer review shell should exit cleanly; {}",
            log_failure_hint(&log_file)
        );
        assert_eq!(
            fs::read_to_string(&status_file).expect("status").trim(),
            "0",
            "accepted stable report must produce status 0; {}",
            log_failure_hint(&log_file)
        );
        for _ in 0..50 {
            if !process_is_live(child_pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let _ = unsafe { libc::kill(child_pid, libc::SIGKILL) };
        panic!(
            "stable report cleanup must terminate child process {child_pid}; {}",
            log_failure_hint(&log_file)
        );
    }

    #[test]
    fn review_window_title_uses_run_directory_name() {
        assert_eq!(
            review_window_title(Path::new("/tmp/ah-review/run-123")),
            "ah-review-run-123"
        );
    }

    // The script under test is a POSIX shell snippet executed via `sh -c`.
    // Gate to Unix; the production code path that builds the script is
    // itself Linux/macOS-oriented (reviewer process runs inside a Unix
    // sandbox).
    #[cfg(unix)]
    #[tokio::test]
    async fn review_shell_script_records_process_exit_when_report_never_appears() {
        let dir = tempfile::tempdir().expect("temp dir");
        let output_file = dir.path().join("missing-report.json");
        let status_file = dir.path().join("review.status");
        let script = build_review_shell_script(
            "exit 7",
            dir.path(),
            &output_file,
            &status_file,
            dir.path(),
            "",
        )
        .expect("UTF-8 review shell paths should render");

        let status = Command::new("sh")
            .arg("-c")
            .arg(script)
            .env("SHELL", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .expect("run shell script");

        assert!(status.success());
        assert_eq!(fs::read_to_string(status_file).expect("status").trim(), "7");
    }

    #[tokio::test]
    async fn reviewer_process_reports_exit_status() {
        let mut command = Command::new("sh");
        command
            .args(["-c", "exit 7"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let status = run_reviewer_process(&mut command, "nonzero", &[])
            .await
            .expect("reviewer process status");

        assert!(!status.success());
        assert_eq!(status.status_code(), 7);
        assert_eq!(status.display_code(), "7");
    }

    #[tokio::test]
    async fn reviewer_process_drains_stdout_and_stderr_before_reporting_status() {
        let mut command = Command::new("sh");
        command.args([
            "-c",
            "printf 'reviewer stdout\\n'; printf 'reviewer stderr\\n' >&2; exit 7",
        ]);

        let status = run_reviewer_process(&mut command, "output-drain", &[])
            .await
            .expect("reviewer process status");

        assert!(!status.success());
        assert_eq!(status.status_code(), 7);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reviewer_process_success_cleans_up_child_process_tree() {
        let dir = tempfile::tempdir().expect("temp dir");
        let child_pid_file = dir.path().join("successful-reviewer-child.pid");
        let log_file = dir.path().join(format!(
            "reviewer-process-success-cleanup-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(
            &log_file,
            "starting successful reviewer subprocess cleanup regression\n",
        )
        .expect("write log");

        let script = format!(
            "sleep 30 & child=$!; printf '%s\\n' \"$child\" > {}; exit 0",
            shell_escape(&child_pid_file.display().to_string())
        );
        let mut command = Command::new("sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let status = run_reviewer_process(&mut command, "process-tree-success", &[])
            .await
            .expect("reviewer process status");
        assert!(status.success());

        let child_pid_text = fs::read_to_string(&child_pid_file).unwrap_or_else(|err| {
            let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
            panic!(
                "child pid file was not written: {err}. full log: {} ({} bytes)",
                log_file.display(),
                size
            );
        });
        let child_pid: libc::pid_t = child_pid_text.trim().parse().expect("child pid should parse");

        for _ in 0..50 {
            if !process_is_live(child_pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let _ = unsafe { libc::kill(child_pid, libc::SIGKILL) };
        let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
        panic!(
            "successful reviewer child process {child_pid} survived cleanup. full log: {} ({} bytes)",
            log_file.display(),
            size
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reviewer_process_cancelled_session_cleans_up_child_process_tree() {
        let dir = tempfile::tempdir().expect("temp dir");
        let child_pid_file = dir.path().join("cancelled-reviewer-child.pid");
        let log_file = dir.path().join(format!(
            "reviewer-process-cancelled-cleanup-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(
            &log_file,
            "starting cancelled reviewer cleanup regression\n",
        )
        .expect("write log");

        let reviewer = "security-lifecycle";
        let (port, server) = spawn_review_session_status_server_after_file(
            vec![review_session_for_status(
                "cancelled-reviewer",
                reviewer,
                SessionStatus::Cancelled,
                42,
            )],
            Some(child_pid_file.clone()),
        )
        .await;
        let pid_file = dir.path().join("daemon.pid");
        crate::daemon::write_pid_file_atomic(
            &pid_file,
            &crate::daemon::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: "2026-06-26T00:00:00Z".to_string(),
                control_sock: dir.path().join("daemon.sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port,
                }),
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
            },
        )
        .expect("write fake daemon pid file");
        let recording_env = vec![(
            OsString::from("AH_DAEMON_PID_FILE"),
            pid_file.into_os_string(),
        )];

        let script = format!(
            "sleep 30 & child=$!; printf '%s\\n' \"$child\" > {}; wait \"$child\"",
            shell_escape(&child_pid_file.display().to_string())
        );
        let mut command = Command::new("sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let err = run_reviewer_process(&mut command, reviewer, &recording_env)
            .await
            .expect_err("cancelled review session should interrupt reviewer process");
        server.abort();
        assert!(
            err.to_string().contains("cancelled through review session status cancelled"),
            "unexpected cancellation error: {err:#}"
        );

        let child_pid_text = fs::read_to_string(&child_pid_file).unwrap_or_else(|err| {
            let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
            panic!(
                "child pid file was not written: {err}. full log: {} ({} bytes)",
                log_file.display(),
                size
            );
        });
        let child_pid: libc::pid_t = child_pid_text.trim().parse().expect("child pid should parse");

        for _ in 0..50 {
            if !process_is_live(child_pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let _ = unsafe { libc::kill(child_pid, libc::SIGKILL) };
        let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
        panic!(
            "cancelled reviewer child process {child_pid} survived cleanup. full log: {} ({} bytes)",
            log_file.display(),
            size
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn remote_reviewer_process_stop_can_await_launcher_output_collection() {
        let dir = tempfile::tempdir().expect("temp dir");
        let finished_file = dir.path().join("remote-reviewer-launcher-finished");
        let log_file = dir.path().join(format!(
            "reviewer-process-stopped-awaits-launcher-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(
            &log_file,
            "starting stopped remote reviewer launcher regression\n",
        )
        .expect("write log");

        let reviewer = "security-lifecycle";
        let (port, server) = spawn_review_session_status_server(vec![review_session_for_status(
            "stopped-reviewer",
            reviewer,
            SessionStatus::Stopped,
            42,
        )])
        .await;
        let pid_file = dir.path().join("daemon.pid");
        crate::daemon::write_pid_file_atomic(
            &pid_file,
            &crate::daemon::DaemonPidFile {
                pid: std::process::id(),
                version: "test".to_string(),
                started_at: "2026-06-26T00:00:00Z".to_string(),
                control_sock: dir.path().join("daemon.sock"),
                rest: Some(crate::daemon::RestEndpoint {
                    host: "127.0.0.1".to_string(),
                    port,
                }),
                fleet: None,
                acp_sock: None,
                task_manager_sock: None,
            },
        )
        .expect("write fake daemon pid file");
        let recording_env = vec![(
            OsString::from("AH_DAEMON_PID_FILE"),
            pid_file.into_os_string(),
        )];

        let script = format!(
            "sleep 2; printf finished > {}",
            shell_escape(&finished_file.display().to_string())
        );
        let mut command = Command::new("sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let status = run_reviewer_process_with_cancellation_policy(
            &mut command,
            reviewer,
            &recording_env,
            ReviewerCancellationPolicy::AwaitProcessExit,
        )
        .await
        .expect("stopped remote launcher should be allowed to exit");
        server.abort();

        assert!(
            status.success(),
            "launcher should exit successfully after observed stop; {}",
            log_failure_hint(&log_file)
        );
        assert_eq!(
            status.session_termination_status(),
            Some(&SessionStatus::Stopped),
            "status should record that the process exit followed a REST stop"
        );
        assert_eq!(
            fs::read_to_string(&finished_file).expect("launcher finished marker"),
            "finished",
            "remote output collection launcher must not be killed before it can finish; {}",
            log_failure_hint(&log_file)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(review_process_sigint)]
    async fn reviewer_process_sigint_cleans_up_child_process_tree() {
        let dir = tempfile::tempdir().expect("temp dir");
        let child_pid_file = dir.path().join("sigint-reviewer-child.pid");
        let log_file = dir.path().join(format!(
            "reviewer-process-sigint-cleanup-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(&log_file, "starting SIGINT reviewer cleanup regression\n").expect("write log");

        let script = format!(
            "sleep 30 & child=$!; printf '%s\\n' \"$child\" > {}; kill -INT {}; wait \"$child\"",
            shell_escape(&child_pid_file.display().to_string()),
            std::process::id()
        );
        let mut command = Command::new("sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let err = run_reviewer_process(&mut command, "process-tree-sigint", &[])
            .await
            .expect_err("SIGINT should interrupt the reviewer process");
        assert!(
            err.to_string().contains("interrupted by SIGINT"),
            "unexpected interrupt error: {err:#}"
        );

        let child_pid_text = fs::read_to_string(&child_pid_file).unwrap_or_else(|err| {
            let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
            panic!(
                "child pid file was not written: {err}. full log: {} ({} bytes)",
                log_file.display(),
                size
            );
        });
        let child_pid: libc::pid_t = child_pid_text.trim().parse().expect("child pid should parse");

        for _ in 0..50 {
            if !process_is_live(child_pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let _ = unsafe { libc::kill(child_pid, libc::SIGKILL) };
        let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
        panic!(
            "SIGINT-interrupted reviewer child process {child_pid} survived cleanup. full log: {} ({} bytes)",
            log_file.display(),
            size
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(review_process_sigterm)]
    async fn reviewer_process_sigterm_cleans_up_child_process_tree() {
        let dir = tempfile::tempdir().expect("temp dir");
        let child_pid_file = dir.path().join("sigterm-reviewer-child.pid");
        let log_file = dir.path().join(format!(
            "reviewer-process-sigterm-cleanup-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(&log_file, "starting SIGTERM reviewer cleanup regression\n").expect("write log");

        let script = format!(
            "sleep 30 & child=$!; printf '%s\\n' \"$child\" > {}; kill -TERM {}; wait \"$child\"",
            shell_escape(&child_pid_file.display().to_string()),
            std::process::id()
        );
        let mut command = Command::new("sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let err = run_reviewer_process(&mut command, "process-tree-sigterm", &[])
            .await
            .expect_err("SIGTERM should interrupt the reviewer process");
        assert!(
            err.to_string().contains("interrupted by SIGTERM"),
            "unexpected interrupt error: {err:#}"
        );

        let child_pid_text = fs::read_to_string(&child_pid_file).unwrap_or_else(|err| {
            let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
            panic!(
                "child pid file was not written: {err}. full log: {} ({} bytes)",
                log_file.display(),
                size
            );
        });
        let child_pid: libc::pid_t = child_pid_text.trim().parse().expect("child pid should parse");

        for _ in 0..50 {
            if !process_is_live(child_pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let _ = unsafe { libc::kill(child_pid, libc::SIGKILL) };
        let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
        panic!(
            "SIGTERM-interrupted reviewer child process {child_pid} survived cleanup. full log: {} ({} bytes)",
            log_file.display(),
            size
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(parallel_review_sigterm)]
    async fn parallel_review_phase_sigterm_returns_error_for_cleanup_path() {
        let dir = tempfile::tempdir().expect("temp dir");
        let log_file = dir.path().join(format!(
            "parallel-review-sigterm-cleanup-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(
            &log_file,
            "starting parallel review SIGTERM cleanup regression\n",
        )
        .expect("write log");

        let signaler = tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let rc = unsafe { libc::kill(std::process::id() as libc::pid_t, libc::SIGTERM) };
            assert_eq!(rc, 0, "failed to signal current process with SIGTERM");
        });

        let err = run_parallel_review_phase_until_done_or_interrupted(async {
            std::future::pending::<anyhow::Result<()>>().await
        })
        .await
        .expect_err("SIGTERM should interrupt the parallel review phase");
        signaler.await.expect("signaler task should finish");

        assert!(
            err.to_string().contains("parallel reviewers interrupted by SIGTERM"),
            "unexpected interrupt error: {err:#}; full log: {} ({} bytes)",
            log_file.display(),
            fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0)
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::serial(review_process_sighup)]
    async fn reviewer_process_sighup_cleans_up_child_process_tree() {
        let dir = tempfile::tempdir().expect("temp dir");
        let child_pid_file = dir.path().join("sighup-reviewer-child.pid");
        let log_file = dir.path().join(format!(
            "reviewer-process-sighup-cleanup-{}.log",
            uuid::Uuid::new_v4()
        ));
        fs::write(&log_file, "starting SIGHUP reviewer cleanup regression\n").expect("write log");

        let script = format!(
            "sleep 30 & child=$!; printf '%s\\n' \"$child\" > {}; kill -HUP {}; wait \"$child\"",
            shell_escape(&child_pid_file.display().to_string()),
            std::process::id()
        );
        let mut command = Command::new("sh");
        command
            .args(["-c", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let err = run_reviewer_process(&mut command, "process-tree-sighup", &[])
            .await
            .expect_err("SIGHUP should interrupt the reviewer process");
        assert!(
            err.to_string().contains("interrupted by SIGHUP"),
            "unexpected interrupt error: {err:#}"
        );

        let child_pid_text = fs::read_to_string(&child_pid_file).unwrap_or_else(|err| {
            let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
            panic!(
                "child pid file was not written: {err}. full log: {} ({} bytes)",
                log_file.display(),
                size
            );
        });
        let child_pid: libc::pid_t = child_pid_text.trim().parse().expect("child pid should parse");

        for _ in 0..50 {
            if !process_is_live(child_pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }

        let _ = unsafe { libc::kill(child_pid, libc::SIGKILL) };
        let size = fs::metadata(&log_file).map(|m| m.len()).unwrap_or(0);
        panic!(
            "SIGHUP-interrupted reviewer child process {child_pid} survived cleanup. full log: {} ({} bytes)",
            log_file.display(),
            size
        );
    }

    #[cfg(unix)]
    async fn wait_for_text_file(path: &Path, timeout: Duration) -> Option<String> {
        let deadline = Instant::now() + timeout;
        loop {
            match fs::read_to_string(path) {
                Ok(contents) if !contents.trim().is_empty() => return Some(contents),
                Ok(_) | Err(_) => {}
            }
            if Instant::now() >= deadline {
                return None;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    #[cfg(unix)]
    fn process_is_live(pid: libc::pid_t) -> bool {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps should run");
        if !output.status.success() {
            return false;
        }
        let state = String::from_utf8_lossy(&output.stdout);
        let state = state.trim();
        !state.is_empty() && !state.starts_with('Z')
    }

    #[test]
    fn default_review_run_dir_is_under_repo_target() {
        let args = common_args();
        let run_dir = review_run_dir(&args, Path::new("/workspace/repo"));

        assert!(run_dir.starts_with("/workspace/repo/target/ah-review"));
    }

    #[test]
    fn relative_review_output_dir_resolves_under_repo_root() {
        let mut args = common_args();
        args.output_dir = Some(PathBuf::from("target/ah-review/run-123"));

        let run_dir = review_run_dir(&args, Path::new("/workspace/repo"));

        assert_eq!(
            run_dir,
            PathBuf::from("/workspace/repo/target/ah-review/run-123")
        );
    }

    #[test]
    fn absolute_review_output_dir_is_preserved() {
        let mut args = common_args();
        args.output_dir = Some(PathBuf::from("/tmp/ah-review/run-123"));

        let run_dir = review_run_dir(&args, Path::new("/workspace/repo"));

        assert_eq!(run_dir, PathBuf::from("/tmp/ah-review/run-123"));
    }

    fn init_review_archive_metadata_repo(repo: &Path) -> String {
        fs::create_dir_all(repo).expect("repo dir");
        run_git_sync(repo, &["init", "-q", "-b", "main"]);
        run_git_sync(
            repo,
            &["config", "user.email", "archive-metadata@example.invalid"],
        );
        run_git_sync(repo, &["config", "user.name", "Archive Metadata"]);
        fs::write(repo.join("tracked.txt"), "base\n").expect("write base");
        run_git_sync(repo, &["add", "tracked.txt"]);
        run_git_sync(repo, &["commit", "-qm", "initial"]);
        read_workspace_head(repo).expect("initial HEAD")
    }

    fn archive_test_plan(
        reviewer: &str,
        workspace: &Path,
        output_file: PathBuf,
        archived_output_file: PathBuf,
        task_branch: Option<&str>,
        base_commit: Option<&str>,
    ) -> ParallelReviewerRun {
        ParallelReviewerRun {
            reviewer: reviewer.to_string(),
            workspace: PreparedReviewWorkspace {
                exec_path: workspace.to_path_buf(),
                cleanup_token: None,
                working_copy: "worktree".to_string(),
                provider: "git".to_string(),
                task_branch: task_branch.map(ToOwned::to_owned),
                base_commit: base_commit.map(ToOwned::to_owned),
            },
            prompt_file: workspace.join(format!("{reviewer}.prompt.md")),
            archived_prompt_file: workspace.join(format!("{reviewer}.archived.prompt.md")),
            output_file,
            archived_output_file,
            remote_patch_file: None,
            status_file: workspace.join(format!("ah-review-{reviewer}.status")),
            agent: AgentSoftware::Codex,
            args: Vec::new(),
            command: String::new(),
            recording_env: Vec::new(),
            _credential_projection: None,
        }
    }

    /// Regression: when a campaign produces reviewer reports in disposable
    /// workspaces (the common `--working-copy isolated --multiplexer tmux`
    /// path), `archive_review_reports` must copy them into the run directory
    /// before any cleanup runs. Without this, a failed-verdict or rejected
    /// reviewer used to abort the whole call before archive/cleanup, stranding
    /// every report in a worktree the user could not easily find.
    #[test]
    fn archive_review_reports_copies_every_existing_workspace_report() {
        let run_dir = tempfile::tempdir().expect("temp dir");
        let archive_report_dir = run_dir.path().join("reports");
        fs::create_dir_all(&archive_report_dir).expect("create archive dir");

        let mut plans = Vec::new();
        let bodies = [
            ("security-access-control", "{\"verdict\":\"pass\"}"),
            ("security-secrets", "{\"verdict\":\"fail\"}"),
            ("security-injection", ""), // empty: produced status but never wrote a report
        ];
        for (reviewer, body) in &bodies {
            let workspace = run_dir.path().join(format!("workspace-{reviewer}"));
            fs::create_dir_all(&workspace).expect("create workspace");
            let workspace_run_dir = workspace.join("target/ah-review/run");
            fs::create_dir_all(&workspace_run_dir).expect("create workspace run dir");
            let output_file = workspace_run_dir.join(format!("ah-review-{reviewer}.json"));
            if !body.is_empty() {
                fs::write(&output_file, body).expect("write reviewer output");
            }
            let archived_output_file =
                archive_report_dir.join(format!("ah-review-{reviewer}.json"));
            plans.push(ParallelReviewerRun {
                reviewer: reviewer.to_string(),
                workspace: PreparedReviewWorkspace {
                    exec_path: workspace.clone(),
                    cleanup_token: None,
                    working_copy: "worktree".to_string(),
                    provider: "git".to_string(),
                    task_branch: None,
                    base_commit: None,
                },
                prompt_file: workspace_run_dir.join("prompts/x.prompt.md"),
                archived_prompt_file: run_dir.path().join("prompts/x.prompt.md"),
                output_file,
                archived_output_file,
                remote_patch_file: None,
                status_file: run_dir.path().join(format!("ah-review-{reviewer}.status")),
                agent: AgentSoftware::Codex,
                args: vec!["claude".to_string()],
                command: "true".to_string(),
                recording_env: Vec::new(),
                _credential_projection: None,
            });
        }

        archive_review_reports(&plans).expect("archive must not fail");

        // Every reviewer whose workspace report exists must end up in the
        // archive directory verbatim. Reviewers that never produced a report
        // are skipped silently, but the others must not be lost.
        for (reviewer, body) in &bodies {
            let archived = archive_report_dir.join(format!("ah-review-{reviewer}.json"));
            if body.is_empty() {
                assert!(
                    !archived.exists(),
                    "reviewers without a workspace report should not have an archive entry"
                );
            } else {
                assert!(
                    archived.exists(),
                    "{reviewer} should have been archived; existing entries: {:?}",
                    fs::read_dir(&archive_report_dir)
                        .unwrap()
                        .map(|e| e.unwrap().path())
                        .collect::<Vec<_>>()
                );
                assert_eq!(fs::read_to_string(&archived).expect("read archived"), *body);
            }
        }
    }

    #[test]
    fn archive_review_reports_enriches_null_metadata_from_task_branch_head() {
        let run_dir = tempfile::tempdir().expect("temp dir");
        let workspace = run_dir.path().join("workspace");
        let base_commit = init_review_archive_metadata_repo(&workspace);
        let task_branch = "ah-review-security-secrets-805744fe";
        run_git_sync(&workspace, &["checkout", "-qb", task_branch]);
        fs::write(workspace.join("tracked.txt"), "review fix\n").expect("write fix");
        run_git_sync(&workspace, &["add", "tracked.txt"]);
        run_git_sync(
            &workspace,
            &["commit", "-qm", "review(security-secrets): fix"],
        );
        let head_commit = read_workspace_head(&workspace).expect("review HEAD");
        assert_ne!(base_commit, head_commit);

        let workspace_run_dir = workspace.join("target/ah-review/run");
        fs::create_dir_all(&workspace_run_dir).expect("workspace run dir");
        let output_file = workspace_run_dir.join("ah-review-security-secrets.json");
        let archived_output_file = run_dir.path().join("reports/ah-review-security-secrets.json");
        fs::write(
            &output_file,
            serde_json::json!({
                "summary": "ok",
                "branch": null,
                "commit": null,
                "blocking_issues": [],
                "customReviewerField": {
                    "nested": true
                },
                "verdict": "pass"
            })
            .to_string(),
        )
        .expect("write source report");
        #[cfg(unix)]
        fs::set_permissions(&output_file, fs::Permissions::from_mode(0o644))
            .expect("make source broad");

        let plan = archive_test_plan(
            "security-secrets",
            &workspace,
            output_file,
            archived_output_file.clone(),
            Some(task_branch),
            Some(&base_commit),
        );

        archive_review_reports(&[plan]).expect("archive report");

        let archived_text = fs::read_to_string(&archived_output_file).expect("archived report");
        let log_path = write_test_log(
            "archive_review_reports_enriches_null_metadata_from_task_branch_head",
            &format!(
                "workspace={}\narchive={}\ntask_branch={task_branch}\nbase_commit={base_commit}\nhead_commit={head_commit}\narchived_report={archived_text}\n",
                workspace.display(),
                archived_output_file.display()
            ),
        );
        let archived_json: Value = serde_json::from_str(&archived_text).unwrap_or_else(|err| {
            panic!(
                "archived report should remain valid JSON: {err}; {}",
                log_failure_hint(&log_path)
            )
        });
        assert_eq!(
            archived_json["branch"],
            serde_json::json!(task_branch),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["commit"],
            serde_json::json!(head_commit),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["baseCommit"],
            serde_json::json!(base_commit),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["customReviewerField"]["nested"],
            serde_json::json!(true),
            "{}",
            log_failure_hint(&log_path)
        );
        #[cfg(unix)]
        assert_eq!(
            mode_bits(&archived_output_file),
            0o600,
            "{}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    fn archive_review_reports_enriches_commit_without_task_branch() {
        let run_dir = tempfile::tempdir().expect("temp dir");
        let workspace = run_dir.path().join("workspace");
        let base_commit = init_review_archive_metadata_repo(&workspace);
        fs::write(workspace.join("tracked.txt"), "in-place review fix\n").expect("write fix");
        run_git_sync(&workspace, &["add", "tracked.txt"]);
        run_git_sync(&workspace, &["commit", "-qm", "review(security-auth): fix"]);
        let head_commit = read_workspace_head(&workspace).expect("review HEAD");
        assert_ne!(base_commit, head_commit);

        let workspace_run_dir = workspace.join("target/ah-review/run");
        fs::create_dir_all(&workspace_run_dir).expect("workspace run dir");
        let output_file = workspace_run_dir.join("ah-review-security-auth.json");
        let archived_output_file = run_dir.path().join("reports/ah-review-security-auth.json");
        fs::write(
            &output_file,
            serde_json::json!({
                "summary": "ok",
                "branch": null,
                "commit": null,
                "customReviewerField": "retained",
                "verdict": "pass"
            })
            .to_string(),
        )
        .expect("write source report");

        let plan = archive_test_plan(
            "security-auth",
            &workspace,
            output_file,
            archived_output_file.clone(),
            None,
            Some(&base_commit),
        );

        archive_review_reports(&[plan]).expect("archive report");

        let archived_text = fs::read_to_string(&archived_output_file).expect("archived report");
        let log_path = write_test_log(
            "archive_review_reports_enriches_commit_without_task_branch",
            &format!(
                "workspace={}\narchive={}\nbase_commit={base_commit}\nhead_commit={head_commit}\narchived_report={archived_text}\n",
                workspace.display(),
                archived_output_file.display()
            ),
        );
        let archived_json: Value = serde_json::from_str(&archived_text).unwrap_or_else(|err| {
            panic!(
                "archived report should remain valid JSON: {err}; {}",
                log_failure_hint(&log_path)
            )
        });
        assert_eq!(
            archived_json["branch"],
            Value::Null,
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["commit"],
            serde_json::json!(head_commit),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["baseCommit"],
            serde_json::json!(base_commit),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["customReviewerField"],
            serde_json::json!("retained"),
            "{}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    fn archive_review_reports_preserves_existing_non_null_metadata() {
        let run_dir = tempfile::tempdir().expect("temp dir");
        let workspace = run_dir.path().join("workspace");
        let base_commit = init_review_archive_metadata_repo(&workspace);
        let task_branch = "ah-review-security-auth-12345678";
        run_git_sync(&workspace, &["checkout", "-qb", task_branch]);
        fs::write(workspace.join("tracked.txt"), "review fix\n").expect("write fix");
        run_git_sync(&workspace, &["add", "tracked.txt"]);
        run_git_sync(&workspace, &["commit", "-qm", "review(security-auth): fix"]);
        let head_commit = read_workspace_head(&workspace).expect("review HEAD");

        let workspace_run_dir = workspace.join("target/ah-review/run");
        fs::create_dir_all(&workspace_run_dir).expect("workspace run dir");
        let output_file = workspace_run_dir.join("ah-review-security-auth.json");
        let archived_output_file = run_dir.path().join("reports/ah-review-security-auth.json");
        fs::write(
            &output_file,
            serde_json::json!({
                "summary": "ok",
                "branch": "reviewer-explicit-branch",
                "commit": "reviewer-explicit-commit",
                "baseCommit": "reviewer-explicit-base",
                "customReviewerField": "retained",
                "verdict": "pass"
            })
            .to_string(),
        )
        .expect("write source report");

        let plan = archive_test_plan(
            "security-auth",
            &workspace,
            output_file,
            archived_output_file.clone(),
            Some(task_branch),
            Some(&base_commit),
        );

        archive_review_reports(&[plan]).expect("archive report");

        let archived_text = fs::read_to_string(&archived_output_file).expect("archived report");
        let log_path = write_test_log(
            "archive_review_reports_preserves_existing_non_null_metadata",
            &format!(
                "workspace={}\narchive={}\ntask_branch={task_branch}\nbase_commit={base_commit}\nhead_commit={head_commit}\narchived_report={archived_text}\n",
                workspace.display(),
                archived_output_file.display()
            ),
        );
        let archived_json: Value = serde_json::from_str(&archived_text).unwrap_or_else(|err| {
            panic!(
                "archived report should remain valid JSON: {err}; {}",
                log_failure_hint(&log_path)
            )
        });
        assert_eq!(
            archived_json["branch"],
            serde_json::json!("reviewer-explicit-branch"),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["commit"],
            serde_json::json!("reviewer-explicit-commit"),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["baseCommit"],
            serde_json::json!("reviewer-explicit-base"),
            "{}",
            log_failure_hint(&log_path)
        );
        assert_eq!(
            archived_json["customReviewerField"],
            serde_json::json!("retained"),
            "{}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    #[cfg(unix)]
    fn archive_review_reports_writes_owner_only_report_archives() {
        let run_dir = tempfile::tempdir().expect("temp dir");
        let workspace = run_dir.path().join("workspace");
        fs::create_dir_all(&workspace).expect("create workspace");
        let output_file = workspace.join("ah-review-security-secrets.json");
        fs::write(
            &output_file,
            "{\"summary\":\"contains sk-ant-api03-secret\"}",
        )
        .expect("write source report");
        fs::set_permissions(&output_file, fs::Permissions::from_mode(0o644))
            .expect("make source broad");
        let archived_output_file = run_dir.path().join("reports/ah-review-security-secrets.json");
        let plan = ParallelReviewerRun {
            reviewer: "security-secrets".to_string(),
            workspace: PreparedReviewWorkspace {
                exec_path: workspace.clone(),
                cleanup_token: None,
                working_copy: "worktree".to_string(),
                provider: "git".to_string(),
                task_branch: None,
                base_commit: None,
            },
            prompt_file: workspace.join("security-secrets.prompt.md"),
            archived_prompt_file: run_dir.path().join("prompts/security-secrets.prompt.md"),
            output_file,
            archived_output_file: archived_output_file.clone(),
            remote_patch_file: None,
            status_file: run_dir.path().join("ah-review-security-secrets.status"),
            agent: AgentSoftware::Codex,
            args: Vec::new(),
            command: String::new(),
            recording_env: Vec::new(),
            _credential_projection: None,
        };

        archive_review_reports(&[plan]).expect("archive report");

        assert_eq!(
            fs::read_to_string(&archived_output_file).expect("read archive"),
            "{\"summary\":\"contains sk-ant-api03-secret\"}"
        );
        assert_eq!(
            mode_bits(&archived_output_file),
            0o600,
            "review report archives can include secret evidence and must be owner-only"
        );
    }

    #[test]
    fn parallel_manifest_records_cleanup_and_archive_paths() {
        let run_dir = tempfile::tempdir().expect("temp dir");
        let workspace_path = run_dir.path().join("workspace");
        let plan = ParallelReviewerRun {
            reviewer: "security".to_string(),
            workspace: PreparedReviewWorkspace {
                exec_path: workspace_path.clone(),
                cleanup_token: Some("git:/tmp/workspace".to_string()),
                working_copy: "worktree".to_string(),
                provider: "git".to_string(),
                task_branch: Some("ah-review-security-12345678".to_string()),
                base_commit: Some("deadbeefcafe1234".to_string()),
            },
            prompt_file: workspace_path.join("target/ah-review/run/prompts/security.prompt.md"),
            archived_prompt_file: run_dir.path().join("prompts/security.prompt.md"),
            output_file: workspace_path.join("target/ah-review/run/ah-review-security.json"),
            archived_output_file: run_dir.path().join("reports/ah-review-security.json"),
            remote_patch_file: Some(workspace_path.join("target/ah-review/run/security.patch")),
            status_file: run_dir.path().join("ah-review-security.status"),
            agent: AgentSoftware::Codex,
            args: vec!["claude".to_string()],
            command: "true".to_string(),
            recording_env: Vec::new(),
            _credential_projection: None,
        };

        write_parallel_manifest(run_dir.path(), &[plan], LoopMode::Rigid).expect("write manifest");

        let manifest_path = run_dir.path().join("parallel-reviewers.json");
        let manifest = fs::read_to_string(&manifest_path).expect("manifest");
        assert!(manifest.contains("cleanupToken"));
        assert!(manifest.contains("promptArchiveFile"));
        assert!(manifest.contains("reportArchiveFile"));
        assert!(manifest.contains("remotePatchFile"));
        let manifest_json: serde_json::Value =
            serde_json::from_str(&manifest).expect("manifest json");
        assert_eq!(
            manifest_json[0]["remotePatchFile"],
            serde_json::json!(workspace_path.join("target/ah-review/run/security.patch"))
        );

        let targets: Vec<ReviewWorkspaceCleanupTarget> =
            serde_json::from_str(&manifest).expect("cleanup targets");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].exec_path, workspace_path);
        assert_eq!(
            targets[0].cleanup_token.as_deref(),
            Some("git:/tmp/workspace")
        );
        assert_eq!(
            targets[0].task_branch.as_deref(),
            Some("ah-review-security-12345678")
        );
    }

    #[test]
    fn format_file_list_truncates_large_inventories() {
        let files = vec![
            "a/very/long/path/one.rs".to_string(),
            "a/very/long/path/two.rs".to_string(),
        ];
        let rendered = format_file_list(&files, 28);

        assert!(rendered.contains("one.rs"));
        assert!(rendered.contains("additional file"));
    }

    #[test]
    fn git_command_appends_pathspec_after_separator() {
        let command = git_command(&["diff", "--stat"], &[Path::new("crates/ah-cli").into()]);
        let args: Vec<_> = command.get_args().map(OsStr::to_string_lossy).collect();

        assert_eq!(args, vec!["diff", "--stat", "--", "crates/ah-cli"]);
    }

    /// Issue E: when the parent repo has uncommitted tracked edits, the
    /// reviewer workspace prepared by `prepare_review_workspace` must start
    /// from a clean checkout of HEAD and MUST NOT inherit the parent's dirty
    /// state. Without this guarantee, reviewer-authored diffs are impossible
    /// to attribute: every reviewer's `git diff HEAD` would be a superset of
    /// the parent's pending edits PLUS whatever the reviewer actually changed.
    ///
    /// See `docs/contributors/Designing-Automated-Tests.md` §"Workspace
    /// Isolation Tests": "A prepared isolated workspace at `HEAD` has a clean
    /// `git status` (no spillover from the parent's uncommitted edits — see
    /// Issue E)."
    ///
    /// Reproduction (2026-05-29 platform-security campaign): an uncommitted
    /// edit to e.g. `crates/ah-mux/src/tmux.rs` in the parent repo would show
    /// up as `M` in `git status --porcelain` inside every reviewer worktree.
    ///
    /// Replaces the previous `worktree_review_workspace_receives_tracked_dirty_diff`
    /// test, which pinned the *opposite* (now-wrong) contract — that test
    /// asserted the parent's dirty diff would be mirrored into the reviewer
    /// worktree via a now-deleted `sync_dirty_worktree_into_prepared_workspace`
    /// helper. The lowest-layer regression guard lives in
    /// `tests/fs-snapshots-test-harness/tests/smoke.rs`
    /// (`git_isolated_workspace_does_not_inherit_parent_dirty_state`).
    #[test]
    fn isolated_review_workspace_does_not_inherit_parent_dirty_state() {
        fn run_git(dir: &Path, args: &[&str]) {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(dir)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {:?} failed\nstdout:\n{}\nstderr:\n{}",
                args,
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }

        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        fs::create_dir(&repo).expect("repo dir");
        run_git(&repo, &["init", "-q"]);
        run_git(
            &repo,
            &["config", "user.email", "review-test@example.invalid"],
        );
        run_git(&repo, &["config", "user.name", "Review Test"]);

        fs::write(repo.join("tracked.txt"), "committed\n").expect("write tracked file");
        run_git(&repo, &["add", "tracked.txt"]);
        run_git(&repo, &["commit", "-qm", "initial"]);

        // Stand in for the worktree that `ah agent workspace prepare` creates
        // for a reviewer. The provider-level guarantee (verified in
        // `tests/fs-snapshots-test-harness/tests/smoke.rs`) is that this
        // worktree is detached at HEAD with a clean working tree.
        let worktree = temp.path().join("review-worktree");
        let output = std::process::Command::new("git")
            .args(["worktree", "add", "--detach"])
            .arg(&worktree)
            .arg("HEAD")
            .current_dir(&repo)
            .output()
            .expect("create worktree");
        assert!(
            output.status.success(),
            "git worktree add failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        // Introduce a parent dirty edit AFTER the worktree exists. This is the
        // exact platform-security reproduction: a developer who left some
        // uncommitted edits in their checkout launches `ah review codebase
        // --working-copy isolated --fs-snapshots git ...`.
        fs::write(repo.join("tracked.txt"), "dirty\n").expect("dirty tracked file");

        // The bug used to apply this diff into the worktree via a post-prepare
        // helper. After Issue E the production code path no longer runs that
        // helper, so the worktree must remain at the committed HEAD tree.

        assert_eq!(
            fs::read_to_string(worktree.join("tracked.txt")).expect("worktree file"),
            "committed\n",
            "isolated reviewer worktree must keep the committed HEAD contents, not the parent's dirty edit"
        );

        let status = std::process::Command::new("git")
            .args(["status", "--porcelain"])
            .current_dir(&worktree)
            .output()
            .expect("worktree status");
        assert!(
            status.status.success(),
            "git status failed in reviewer worktree\nstderr:\n{}",
            String::from_utf8_lossy(&status.stderr)
        );
        let status_text = String::from_utf8_lossy(&status.stdout);
        assert!(
            status_text.trim().is_empty(),
            "isolated reviewer worktree must have a clean `git status`, but saw:\n{status_text}"
        );

        let diff = std::process::Command::new("git")
            .args(["diff", "HEAD"])
            .current_dir(&worktree)
            .output()
            .expect("worktree diff");
        assert!(
            diff.status.success(),
            "git diff HEAD failed in reviewer worktree\nstderr:\n{}",
            String::from_utf8_lossy(&diff.stderr)
        );
        let diff_text = String::from_utf8_lossy(&diff.stdout);
        assert!(
            diff_text.is_empty(),
            "isolated reviewer worktree must have an empty `git diff HEAD`, but saw:\n{diff_text}"
        );
    }

    #[tokio::test]
    async fn parallel_reviewer_wait_collects_invalid_report_and_other_failures() {
        fn plan(dir: &Path, reviewer: &str, report: &str) -> ParallelReviewerRun {
            let output_file = dir.join(format!("{reviewer}.json"));
            let status_file = dir.join(format!("{reviewer}.status"));
            fs::write(&output_file, report).expect("report");
            fs::write(&status_file, "0\n").expect("status");
            ParallelReviewerRun {
                reviewer: reviewer.to_string(),
                workspace: PreparedReviewWorkspace {
                    exec_path: dir.to_path_buf(),
                    cleanup_token: None,
                    working_copy: "worktree".to_string(),
                    provider: "git".to_string(),
                    task_branch: None,
                    base_commit: None,
                },
                prompt_file: dir.join(format!("{reviewer}.prompt.md")),
                archived_prompt_file: dir.join(format!("{reviewer}.archived.prompt.md")),
                output_file,
                archived_output_file: dir.join(format!("{reviewer}.archived.json")),
                remote_patch_file: None,
                status_file,
                agent: AgentSoftware::Codex,
                args: Vec::new(),
                command: String::new(),
                recording_env: Vec::new(),
                _credential_projection: None,
            }
        }

        let dir = tempfile::tempdir().expect("temp dir");
        let plans = vec![
            plan(
                dir.path(),
                "security-invalid",
                r#"{"summary":"bad","fixes_applied":[],"blocking_issues":[{"evidence":"std::env::var("BAD")"}],"warnings":[],"verdict":"fail"}"#,
            ),
            plan(
                dir.path(),
                "security-fail",
                r#"{"summary":"blocked","fixes_applied":[],"blocking_issues":[{"description":"confirmed"}],"warnings":[],"verdict":"fail"}"#,
            ),
        ];

        // No registrar: this case is about the waiter's aggregation, and a
        // default observer makes every per-exit transition a no-op.
        let error = wait_for_parallel_reviewers(&plans, ReviewerExitObserver::default())
            .await
            .expect_err("reviewer failures should be aggregated");
        let message = error.to_string();
        // After the gate-then-nudge wiring, an invalid JSON report goes
        // through the relaunch driver and either ends with an
        // infrastructure failure (budget exhausted) or a driver-launch
        // error (the relaunch could not spawn `ah` in the test harness).
        // Either way the message must name the reviewer so the user can
        // act on it.
        assert!(
            message.contains("security-invalid"),
            "aggregated error must mention the invalid-report reviewer: {message}"
        );
        assert!(message.contains("security-fail reviewer failed: 1 blocking issue"));
    }

    #[tokio::test]
    async fn parallel_reviewer_waits_for_delayed_status_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let status_file = dir.path().join("delayed.status");
        let plan = ParallelReviewerRun {
            reviewer: "security-delayed".to_string(),
            workspace: PreparedReviewWorkspace {
                exec_path: dir.path().to_path_buf(),
                cleanup_token: None,
                working_copy: "worktree".to_string(),
                provider: "git".to_string(),
                task_branch: None,
                base_commit: None,
            },
            prompt_file: dir.path().join("security-delayed.prompt.md"),
            archived_prompt_file: dir.path().join("security-delayed.archived.prompt.md"),
            output_file: dir.path().join("security-delayed.json"),
            archived_output_file: dir.path().join("security-delayed.archived.json"),
            remote_patch_file: None,
            status_file: status_file.clone(),
            agent: AgentSoftware::Codex,
            args: Vec::new(),
            command: String::new(),
            recording_env: Vec::new(),
            _credential_projection: None,
        };
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            fs::write(status_file, "42\n").expect("write delayed status");
        });

        let started = Instant::now();
        let error = wait_for_parallel_reviewers(&[plan], ReviewerExitObserver::default())
            .await
            .expect_err("nonzero delayed status should fail");
        let message = error.to_string();

        assert!(message.contains("security-delayed reviewer exited with status 42"));
        assert!(started.elapsed() >= Duration::from_millis(100));
    }

    #[tokio::test]
    async fn review_cleanup_ignores_already_deleted_review_branch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = ReviewWorkspaceCleanupTarget {
            reviewer: "security-auth".to_string(),
            exec_path: dir.path().join("missing-worktree"),
            cleanup_token: None,
            task_branch: Some("ah-review-security-auth-missing".to_string()),
            base_commit: None,
            status_file: None,
        };

        cleanup_review_workspaces(&[target], Path::new("."), dir.path(), false, false)
            .await
            .expect("missing review branch should be treated as already clean");
    }

    #[tokio::test]
    async fn review_cleanup_deletes_temp_review_branch_for_zfs_provider() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);
        let branch = "ah-review-security-lifecycle-zfs-cleanup";
        run_git_sync(&repo, &["branch", branch]);

        let target = ReviewWorkspaceCleanupTarget {
            reviewer: "security-lifecycle".to_string(),
            exec_path: dir.path().join("zfs-workspace"),
            cleanup_token: None,
            task_branch: Some(branch.to_string()),
            base_commit: None,
            status_file: None,
        };

        cleanup_review_workspaces(&[target], &repo, dir.path(), false, false)
            .await
            .expect("zfs review branch should be cleaned");

        assert!(
            !list_branches(&repo).iter().any(|existing| existing == branch),
            "temporary review branch {branch} should be deleted for non-git providers"
        );
    }

    /// One reviewer's cleanup failing must not strand the others' resources.
    ///
    /// The per-target loop used to propagate a *launch* failure with `?`, so the
    /// first target that could not even start its cleanup command aborted the
    /// loop and every later reviewer kept its ZFS clone and origin snapshot.
    /// Observed for real on 2026-09-24: an interrupted nine-reviewer ZFS run
    /// released three workspaces and left six clones plus six snapshots behind,
    /// their intents stuck in `terminating`.
    ///
    /// The launch failure is injected deterministically by making the run's
    /// private `ah` executable a directory, which `review_run_ah_command`
    /// rejects before it can spawn anything.
    #[tokio::test]
    async fn one_targets_cleanup_failure_does_not_strand_the_remaining_targets() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);

        // Make the private review executable a directory so building the
        // cleanup command fails for the target that has a cleanup token.
        let private_ah = review_recording_ah_binary_path(dir.path());
        fs::create_dir_all(&private_ah).expect("create bogus private ah directory");

        let doomed = ReviewWorkspaceCleanupTarget {
            reviewer: "goal-adherence".to_string(),
            exec_path: dir.path().join("workspace-doomed"),
            // A token sends this target down the spawn path that used to `?`.
            cleanup_token: Some("zfs:cow-v2:10:snapshot::clone".to_string()),
            task_branch: None,
            base_commit: None,
            status_file: None,
        };

        // These two must still be cleaned even though `doomed` failed first.
        let survivors = ["ah-review-security-survivor", "ah-review-idioms-survivor"];
        for branch in survivors {
            run_git_sync(&repo, &["branch", branch]);
        }
        let mut targets = vec![doomed];
        for (index, branch) in survivors.iter().enumerate() {
            targets.push(ReviewWorkspaceCleanupTarget {
                reviewer: format!("survivor-{index}"),
                exec_path: dir.path().join(format!("workspace-{index}")),
                cleanup_token: None,
                task_branch: Some((*branch).to_string()),
                base_commit: None,
                status_file: None,
            });
        }

        let error = cleanup_review_workspaces(&targets, &repo, dir.path(), false, false)
            .await
            .expect_err("the failing target must still be reported");
        let message = format!("{error:#}");
        assert!(
            message.contains("goal-adherence"),
            "the aggregated error must name the failing reviewer: {message}"
        );

        // The point of the fix: the later targets were still processed.
        let remaining = list_branches(&repo);
        for branch in survivors {
            assert!(
                !remaining.iter().any(|existing| existing == branch),
                "{branch} was stranded by an earlier target's failure;                  remaining branches: {remaining:?}"
            );
        }
    }

    /// Every target is attempted even when *all* of them fail, and the error
    /// names each one, so an operator can see the full cleanup backlog in one
    /// pass instead of discovering it one reviewer at a time.
    #[tokio::test]
    async fn every_failing_target_is_reported_not_just_the_first() {
        let dir = tempfile::tempdir().expect("temp dir");
        let repo = dir.path().join("repo");
        init_orphan_repo(&repo);
        let private_ah = review_recording_ah_binary_path(dir.path());
        fs::create_dir_all(&private_ah).expect("create bogus private ah directory");

        let reviewers = ["security", "architecture", "corner-cases"];
        let targets: Vec<ReviewWorkspaceCleanupTarget> = reviewers
            .iter()
            .map(|reviewer| ReviewWorkspaceCleanupTarget {
                reviewer: (*reviewer).to_string(),
                exec_path: dir.path().join(format!("workspace-{reviewer}")),
                cleanup_token: Some("zfs:cow-v2:10:snapshot::clone".to_string()),
                task_branch: None,
                base_commit: None,
                status_file: None,
            })
            .collect();

        let error = cleanup_review_workspaces(&targets, &repo, dir.path(), false, false)
            .await
            .expect_err("all targets failed");
        let message = format!("{error:#}");
        for reviewer in reviewers {
            assert!(
                message.contains(reviewer),
                "{reviewer} missing from the aggregated cleanup error: {message}"
            );
        }
    }

    /// With a terminal attached, panes are what a human came for.
    #[test]
    #[serial_test::serial(env)]
    fn a_terminal_gets_the_multiplexer() {
        let _no_mux = TestEnvVarGuard::remove(AH_REVIEW_NO_MUX_ENV);
        let _agent = TestEnvVarGuard::remove(IN_AGENT_SHELL_ENV);
        assert!(review_uses_multiplexer(true));
    }

    /// With stdout redirected there is nobody to look at a pane, and a pane keeps
    /// a dead reviewer looking alive — the failure that cost this campaign
    /// thirteen hours before the recordings were consulted.
    #[test]
    #[serial_test::serial(env)]
    fn a_redirected_stdout_skips_the_multiplexer() {
        let _no_mux = TestEnvVarGuard::remove(AH_REVIEW_NO_MUX_ENV);
        let _agent = TestEnvVarGuard::remove(IN_AGENT_SHELL_ENV);
        assert!(!review_uses_multiplexer(false));
    }

    /// An AH-spawned agent shell skips the multiplexer even on a terminal: the
    /// terminal belongs to the outer session, not to this nested run.
    #[test]
    #[serial_test::serial(env)]
    fn an_agent_shell_skips_the_multiplexer_even_on_a_terminal() {
        let _no_mux = TestEnvVarGuard::remove(AH_REVIEW_NO_MUX_ENV);
        let _agent = TestEnvVarGuard::set(IN_AGENT_SHELL_ENV, "review");
        assert!(!review_uses_multiplexer(true));
    }

    /// The explicit override wins over both, in both directions — including
    /// forcing panes back on inside an agent shell, which is how a developer
    /// watches a nested run.
    #[test]
    #[serial_test::serial(env)]
    fn the_explicit_override_beats_detection_in_both_directions() {
        let _agent = TestEnvVarGuard::set(IN_AGENT_SHELL_ENV, "review");

        let _forced_off = TestEnvVarGuard::set(AH_REVIEW_NO_MUX_ENV, "1");
        assert!(
            !review_uses_multiplexer(true),
            "truthy override must skip the mux"
        );
        drop(_forced_off);

        let _forced_on = TestEnvVarGuard::set(AH_REVIEW_NO_MUX_ENV, "0");
        assert!(
            review_uses_multiplexer(false),
            "a falsy override must force panes even with no terminal and inside an agent shell"
        );
    }

    /// The override accepts the spellings a script is likely to use, and an
    /// unrecognised value counts as intent to disable rather than being ignored.
    #[test]
    fn the_override_accepts_the_usual_spellings() {
        for falsy in ["0", "false", "no", "off", "OFF", " 0 ", ""] {
            assert!(!env_flag_is_truthy(falsy), "{falsy:?} should be falsy");
        }
        for truthy in ["1", "true", "yes", "on", "please"] {
            assert!(env_flag_is_truthy(truthy), "{truthy:?} should be truthy");
        }
    }

    /// Reviewer logs sit beside the status file the coordinator advertises.
    #[test]
    fn reviewer_log_sits_next_to_its_status_file() {
        let mut plan = make_plan("security-lifecycle", 0);
        plan.status_file = PathBuf::from("/runs/abc/ah-review-security-lifecycle.status");
        assert_eq!(
            reviewer_console_log_path(&plan),
            PathBuf::from("/runs/abc/ah-review-security-lifecycle.log")
        );
    }

    #[test]
    fn passing_report_requires_pass_verdict_and_no_blockers() {
        let report = ReviewReport {
            summary: Some("ok".to_string()),
            fixes_applied: vec![],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };
        assert!(report.is_passing());

        let blocked = ReviewReport {
            blocking_issues: vec![serde_json::json!({"description": "bug"})],
            ..report
        };
        assert!(!blocked.is_passing());
    }

    #[test]
    fn security_report_rejects_manual_fix_verification() {
        let report = ReviewReport {
            summary: Some("fixed".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "src/auth.rs",
                "description": "Tightened auth check",
                "verification": "Manual inspection of the modified file"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        let error = validate_review_report("security-auth", &report).expect_err("weak report");
        assert!(
            error.to_string().contains("does not cite automated verification"),
            "unexpected error: {error:#}"
        );
    }

    #[test]
    fn security_report_accepts_automated_fix_verification() {
        let report = ReviewReport {
            summary: Some("fixed".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "src/auth.rs",
                "description": "Tightened auth check",
                "verification": "Added regression test rejects_cross_tenant_access and ran `cargo test rejects_cross_tenant_access`; it passes"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        validate_review_report("security-access-control", &report)
            .expect("automated verification should pass");
    }

    /// Helper for cleanup-orphan tests: run a git command in `dir`, panic on
    /// failure with rich diagnostics.
    fn run_git_sync(dir: &Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {:?} in {} failed\nstdout:\n{}\nstderr:\n{}",
            args,
            dir.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_orphan_repo(repo: &Path) {
        fs::create_dir_all(repo).expect("repo dir");
        run_git_sync(repo, &["init", "-q", "-b", "main"]);
        run_git_sync(
            repo,
            &["config", "user.email", "review-orphans@example.invalid"],
        );
        run_git_sync(repo, &["config", "user.name", "Review Orphans"]);
        fs::write(repo.join("tracked.txt"), "committed\n").expect("write tracked file");
        run_git_sync(repo, &["add", "tracked.txt"]);
        run_git_sync(repo, &["commit", "-qm", "initial"]);
    }

    /// Provision a synthetic review run dir: create one worktree per reviewer
    /// with branch `ah-review-<reviewer>-<id>`, then write a
    /// `parallel-reviewers.json` manifest that points at those worktrees.
    fn provision_orphan_run(
        root: &Path,
        repo: &Path,
        run_id: &str,
        reviewers: &[&str],
    ) -> (PathBuf, Vec<PathBuf>, Vec<String>) {
        let run_dir = root.join(run_id);
        fs::create_dir_all(&run_dir).expect("run dir");

        let mut worktrees = Vec::new();
        let mut branches = Vec::new();
        let mut manifest_entries = Vec::new();
        for (idx, reviewer) in reviewers.iter().enumerate() {
            let branch = format!("ah-review-{}-{}-{}", reviewer, run_id, idx);
            let worktree = root.join(format!("worktrees/{run_id}-{reviewer}-{idx}"));
            fs::create_dir_all(worktree.parent().expect("parent")).expect("worktree parent");

            let mut cmd = std::process::Command::new("git");
            cmd.current_dir(repo)
                .args(["worktree", "add", "-b", &branch])
                .arg(&worktree)
                .arg("HEAD");
            let output = cmd.output().expect("git worktree add");
            assert!(
                output.status.success(),
                "git worktree add failed\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );

            worktrees.push(worktree.clone());
            branches.push(branch.clone());
            manifest_entries.push(serde_json::json!({
                "reviewer": reviewer,
                "workspace": worktree,
                // No cleanup_token: the agent workspace cleanup helper would
                // call a snapshot daemon that doesn't exist in this test. The
                // two-phase sweep removes the worktree in phase 2 instead.
                "cleanupToken": null,
                "workingCopy": "worktree",
                "provider": "git",
                "taskBranch": branch,
                "promptFile": run_dir.join(format!("{reviewer}.prompt.md")),
                "promptArchiveFile": run_dir.join(format!("{reviewer}.prompt.md")),
                "reportFile": run_dir.join(format!("{reviewer}.json")),
                "reportArchiveFile": run_dir.join(format!("{reviewer}.json")),
                "statusFile": run_dir.join(format!("{reviewer}.status")),
            }));
        }

        let manifest = serde_json::to_string_pretty(&manifest_entries).expect("manifest");
        fs::write(run_dir.join("parallel-reviewers.json"), manifest).expect("write manifest");

        (run_dir, worktrees, branches)
    }

    fn list_branches(repo: &Path) -> Vec<String> {
        let output = std::process::Command::new("git")
            .args(["branch", "--format=%(refname:short)"])
            .current_dir(repo)
            .output()
            .expect("git branch");
        assert!(output.status.success());
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
            .collect()
    }

    #[tokio::test]
    async fn cleanup_orphans_removes_worktrees_and_branches_for_each_manifest() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let (_run1, run1_worktrees, run1_branches) =
            provision_orphan_run(&root, &repo, "run-a", &["security", "architecture"]);
        let (_run2, run2_worktrees, run2_branches) =
            provision_orphan_run(&root, &repo, "run-b", &["goal-adherence"]);

        for path in run1_worktrees.iter().chain(run2_worktrees.iter()) {
            assert!(
                path.exists(),
                "worktree {} should exist pre-sweep",
                path.display()
            );
        }
        let branches_before = list_branches(&repo);
        for branch in run1_branches.iter().chain(run2_branches.iter()) {
            assert!(
                branches_before.contains(branch),
                "branch {branch} should exist pre-sweep; have {branches_before:?}"
            );
        }

        cleanup_review_orphans_with_root(&root, &repo, false)
            .await
            .expect("cleanup-orphans should succeed");

        for path in run1_worktrees.iter().chain(run2_worktrees.iter()) {
            assert!(
                !path.exists(),
                "worktree {} should be removed post-sweep",
                path.display()
            );
        }

        let branches_after = list_branches(&repo);
        for branch in run1_branches.iter().chain(run2_branches.iter()) {
            assert!(
                !branches_after.contains(branch),
                "branch {branch} should be deleted post-sweep; have {branches_after:?}"
            );
        }
    }

    #[tokio::test]
    async fn cleanup_orphans_dry_run_does_not_touch_anything() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let (_run, worktrees, branches) =
            provision_orphan_run(&root, &repo, "run-dry", &["security"]);

        cleanup_review_orphans_with_root(&root, &repo, true)
            .await
            .expect("cleanup-orphans --dry-run should succeed");

        for path in &worktrees {
            assert!(
                path.exists(),
                "worktree {} should be untouched in dry-run",
                path.display()
            );
        }
        let branches_after = list_branches(&repo);
        for branch in &branches {
            assert!(
                branches_after.contains(branch),
                "branch {branch} should be untouched in dry-run; have {branches_after:?}"
            );
        }
    }

    #[tokio::test]
    async fn cleanup_orphans_sweeps_worktrees_without_manifest() {
        // Phase-2 coverage: a worktree on an `ah-review-*` branch exists, but
        // no manifest under `root` references it. The sweep must still remove
        // it.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let orphan = root.join("phase2-orphan");
        run_git_sync(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "ah-review-security-no-manifest",
                orphan.to_str().expect("utf8 path"),
                "HEAD",
            ],
        );
        assert!(orphan.exists());

        cleanup_review_orphans_with_root(&root, &repo, false)
            .await
            .expect("phase-2 sweep should succeed");

        assert!(!orphan.exists(), "phase-2 orphan worktree should be gone");
        let branches_after = list_branches(&repo);
        assert!(
            !branches_after.contains(&"ah-review-security-no-manifest".to_string()),
            "phase-2 orphan branch should be deleted; have {branches_after:?}"
        );
    }

    #[tokio::test]
    async fn cleanup_orphans_phase1_failure_does_not_block_phase2() {
        // Manifest A has a worktree whose path is correct, but the manifest is
        // for a different (still-managed) worktree set; manifest B is broken
        // JSON. The sweep should still remove an unrelated phase-2 orphan.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        // Broken manifest: invalid JSON.
        let broken_dir = root.join("broken");
        fs::create_dir_all(&broken_dir).expect("broken dir");
        fs::write(broken_dir.join("parallel-reviewers.json"), "{not json}")
            .expect("write broken manifest");

        // Phase-2 orphan with no manifest.
        let orphan = root.join("orphan-worktree");
        run_git_sync(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "ah-review-architecture-stranded",
                orphan.to_str().expect("utf8 path"),
                "HEAD",
            ],
        );

        let err = cleanup_review_orphans_with_root(&root, &repo, false)
            .await
            .expect_err("broken manifest should surface as error");
        let message = err.to_string();
        // Match the manifest's logical path regardless of the host's
        // native path separator; on Windows the formatter renders it
        // with backslashes (`broken\parallel-reviewers.json`).
        assert!(
            (message.contains("broken/parallel-reviewers.json")
                || message.contains("broken\\parallel-reviewers.json")),
            "error should mention broken manifest, got: {message}"
        );

        // Phase 2 must still have run.
        assert!(
            !orphan.exists(),
            "phase-2 orphan should be removed even when phase 1 has errors"
        );
        let branches_after = list_branches(&repo);
        assert!(
            !branches_after.contains(&"ah-review-architecture-stranded".to_string()),
            "phase-2 branch should be deleted; have {branches_after:?}"
        );
    }

    #[tokio::test]
    async fn cleanup_orphans_skips_unrelated_branches() {
        // A worktree on a branch NOT prefixed with `ah-review-` must never be
        // touched, even if it lives under the review root.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        init_orphan_repo(&repo);

        let root = temp.path().join("review-root");
        fs::create_dir_all(&root).expect("review root");

        let unrelated = root.join("feature-branch-worktree");
        run_git_sync(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feature/important-work",
                unrelated.to_str().expect("utf8 path"),
                "HEAD",
            ],
        );

        cleanup_review_orphans_with_root(&root, &repo, false)
            .await
            .expect("sweep over empty root should succeed");

        assert!(unrelated.exists(), "unrelated worktree must not be removed");
        let branches_after = list_branches(&repo);
        assert!(
            branches_after.contains(&"feature/important-work".to_string()),
            "unrelated branch must not be deleted; have {branches_after:?}"
        );
    }

    // ----- Gate-then-nudge tests ---------------------------------------
    //
    // These pin the contract in `specs/Long-Horizon-Task-Execution.md`:
    //   - `:1914-1916` — nudge text + retry budget (3).
    //   - `:1920`     — after the budget the run is an *infrastructure
    //                    failure*, distinct from a content "fail" verdict.
    //
    // The tests use a tiny scripted `ReviewerGateDriver` so the gate's nudge
    // budget arithmetic can be verified without spawning an ACP session or
    // touching the wrapper script. The higher-layer parity check lives in
    // `crates/ah-rest-server/tests/acp_prompt.rs` (it asserts the
    // `SendPrompt` ends up on the prompt-subscriber socket).
    // -------------------------------------------------------------------

    /// Test double: returns scripted results from `read_and_validate` and
    /// counts how many nudges the gate dispatched.
    struct ScriptedReviewerGateDriver {
        results: std::collections::VecDeque<Result<ReviewReport, String>>,
        nudges_sent: Vec<String>,
    }

    impl ScriptedReviewerGateDriver {
        fn new(results: Vec<Result<ReviewReport, String>>) -> Self {
            Self {
                results: results.into_iter().collect(),
                nudges_sent: Vec::new(),
            }
        }
    }

    #[async_trait::async_trait]
    impl ReviewerGateDriver for ScriptedReviewerGateDriver {
        async fn read_and_validate(&mut self) -> Result<ReviewReport, String> {
            self.results
                .pop_front()
                .expect("scripted driver ran out of read_and_validate results")
        }

        async fn nudge_and_await_next_turn(&mut self, prompt: &str) -> anyhow::Result<()> {
            self.nudges_sent.push(prompt.to_string());
            Ok(())
        }
    }

    fn passing_report() -> ReviewReport {
        ReviewReport {
            summary: Some("ok".to_string()),
            fixes_applied: vec![],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        }
    }

    #[tokio::test]
    async fn reviewer_gate_passes_immediately_when_first_output_is_valid() {
        let mut driver = ScriptedReviewerGateDriver::new(vec![Ok(passing_report())]);
        let gate = run_reviewer_schema_gate(Path::new("/tmp/ah_review_result.json"), &mut driver)
            .await
            .expect("gate must not error on a passing first read");

        assert_eq!(gate.outcome, ReviewerGateOutcome::Pass);
        // The accounting M7 reports, from the same run: one read, no nudge, the
        // whole budget intact. `1` rather than `0` because the first read is an
        // attempt — a reviewer that got it right first time still cost the run
        // one validation, and a count that started at zero would make
        // "attempts" and "nudges" the same number under a different name.
        assert_eq!(gate.attempts, 1, "one read, and it passed");
        assert_eq!(gate.nudges_sent, 0, "a passing first read spends nothing");
        assert_eq!(gate.budget, REVIEWER_NUDGE_BUDGET);
        assert!(
            driver.nudges_sent.is_empty(),
            "passing first output must not trigger any nudge; sent {:?}",
            driver.nudges_sent
        );
    }

    #[tokio::test]
    async fn reviewer_gate_nudges_until_reviewer_produces_valid_output() {
        // Three invalid attempts then a valid one — should send exactly 3
        // nudges (matching REVIEWER_NUDGE_BUDGET) and end with Pass.
        let mut driver = ScriptedReviewerGateDriver::new(vec![
            Err("missing 'verdict' field".to_string()),
            Err("'blocking_issues' must be an array".to_string()),
            Err("trailing garbage after JSON object".to_string()),
            Ok(passing_report()),
        ]);
        let gate = run_reviewer_schema_gate(Path::new("/tmp/ah_review_result.json"), &mut driver)
            .await
            .expect("gate should report Pass once a valid report appears");

        assert_eq!(gate.outcome, ReviewerGateOutcome::Pass);
        // The run the filed issue measured: four attempts against a budget of
        // three, which it reported nowhere.
        assert_eq!(
            gate.attempts,
            REVIEWER_NUDGE_BUDGET + 1,
            "three failed turns plus the one that passed is four attempts"
        );
        assert_eq!(gate.nudges_sent, REVIEWER_NUDGE_BUDGET);
        assert_eq!(
            driver.nudges_sent.len(),
            REVIEWER_NUDGE_BUDGET,
            "exactly {REVIEWER_NUDGE_BUDGET} nudges should be sent across {REVIEWER_NUDGE_BUDGET} failed turns"
        );
        for (idx, nudge) in driver.nudges_sent.iter().enumerate() {
            assert!(
                nudge.contains("System Error"),
                "nudge #{idx} missing the spec-mandated 'System Error' prefix: {nudge}"
            );
            assert!(
                nudge.contains("valid JSON"),
                "nudge #{idx} missing the spec-mandated 'valid JSON' substring: {nudge}"
            );
            assert!(
                nudge.contains("/tmp/ah_review_result.json"),
                "nudge #{idx} should interpolate the output file path: {nudge}"
            );
        }
    }

    #[tokio::test]
    async fn reviewer_gate_marks_infrastructure_failure_after_three_failed_retries() {
        // Four invalid attempts (initial + 3 retries) → infrastructure
        // failure, exactly 3 nudges (NOT 4).
        let mut driver = ScriptedReviewerGateDriver::new(vec![
            Err("missing 'verdict' field".to_string()),
            Err("missing 'verdict' field".to_string()),
            Err("missing 'verdict' field".to_string()),
            Err("missing 'verdict' field".to_string()),
        ]);
        let gate = run_reviewer_schema_gate(Path::new("/tmp/ah_review_result.json"), &mut driver)
            .await
            .expect("gate must surface an InfrastructureFailure value, not bail");

        assert_eq!(gate.attempts, REVIEWER_NUDGE_BUDGET + 1);
        assert_eq!(gate.nudges_sent, REVIEWER_NUDGE_BUDGET);
        assert_eq!(
            gate.budget.saturating_sub(gate.nudges_sent),
            0,
            "a reviewer that exhausted the budget reports nothing left of it, which is the \
             fact M7 exists to surface"
        );
        match gate.outcome {
            ReviewerGateOutcome::InfrastructureFailure { last_error } => {
                assert!(
                    last_error.contains("missing 'verdict' field"),
                    "last_error should carry the final attempt's validation error: {last_error}"
                );
            }
            other => panic!("expected InfrastructureFailure, got {other:?}"),
        }
        assert_eq!(
            driver.nudges_sent.len(),
            REVIEWER_NUDGE_BUDGET,
            "nudge budget must not be exceeded; sent {}",
            driver.nudges_sent.len()
        );
    }

    #[test]
    fn format_reviewer_nudge_matches_spec_text_verbatim() {
        // Pin the exact wording from
        // `specs/Long-Horizon-Task-Execution.md:1915` so any future
        // refactor that paraphrases the prompt breaks this test loudly.
        let nudge = format_reviewer_nudge(
            Path::new("/tmp/ah_review_result.json"),
            "missing 'verdict' field",
        );
        let expected = "System Error: The output file `/tmp/ah_review_result.json` was not found \
                        or contains invalid JSON. Please ensure you write the final report to \
                        this file matching the required schema. Errors: missing 'verdict' field";
        assert_eq!(nudge, expected);
    }

    #[test]
    fn reviewer_nudge_attempt_context_preserves_previous_report_and_patch() {
        let log_path = write_test_log(
            "reviewer-nudge-attempt-context",
            "verifies remote review nudges preserve previous collected report and patch artifacts\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let report = temp.path().join("security-lifecycle.json");
        let patch = temp.path().join("security-lifecycle.patch");
        fs::write(
            &report,
            r#"{"summary":"fixed","fixes_applied":[{"path":"src/lib.rs","verification":"tests pass"}],"blocking_issues":[],"warnings":[],"verdict":"pass"}"#,
        )
        .expect("write report");
        fs::write(&patch, "From abc Mon Sep 17 00:00:00 2001\npatch body\n").expect("write patch");

        let report_backup = backup_existing_reviewer_artifact(&report, 1).expect("backup report");
        let patch_backup = backup_existing_reviewer_artifact(&patch, 1).expect("backup patch");
        let previous_report = read_text_artifact_excerpt(&report, 1024)
            .expect("read report excerpt")
            .expect("report excerpt");
        let context = format_reviewer_nudge_attempt_context(
            &report,
            report_backup.as_deref(),
            Some(&previous_report),
            Some(&patch),
            patch_backup.as_deref(),
            Some(fs::metadata(&patch).expect("patch metadata").len()),
        );

        assert!(
            report_backup.as_ref().is_some_and(|path| path.exists()),
            "report backup missing; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            patch_backup.as_ref().is_some_and(|path| path.exists()),
            "patch backup missing; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            context.contains("Previous report content"),
            "context must carry prior report excerpt; context={context}; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            context.contains("concrete automated verification"),
            "context must tell the reviewer how to repair weak security verification; context={context}; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            context.contains("Do not replace a real fix report with empty `fixes_applied`"),
            "context must prevent destructive clean/fail rewrites; context={context}; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    fn remote_patch_handoff_prompt_requires_exact_security_test_command() {
        let log_path = write_test_log(
            "remote-patch-handoff-prompt-security-verification",
            "verifies remote reviewer prompt asks for exact automated security verification commands\n",
        );
        let mut prompt = String::new();
        append_remote_patch_handoff_instructions(
            &mut prompt,
            "abc123",
            Path::new("target/ah-review/security.patch"),
        );

        assert!(
            prompt.contains("fixes_applied[].verification"),
            "handoff prompt must mention the report field; prompt={prompt}; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            prompt.contains("exact automated regression test")
                && prompt.contains("concrete `just ...` command"),
            "handoff prompt must require exact automated test commands; prompt={prompt}; {}",
            log_failure_hint(&log_path)
        );
        assert!(
            prompt.contains("do not replace it with") && prompt.contains("empty patch"),
            "handoff prompt must warn against erasing a real patch during metadata nudges; prompt={prompt}; {}",
            log_failure_hint(&log_path)
        );
    }

    #[test]
    fn non_security_report_keeps_existing_pass_verdict_behavior() {
        let report = ReviewReport {
            summary: Some("fixed".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "src/style.rs",
                "description": "Updated formatting",
                "verification": "Manual inspection"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        validate_review_report("idioms", &report).expect("non-security report");
    }

    // ----- Piece 1: fix-without-commit guard --------------------------
    //
    // `specs/Long-Horizon-Task-Execution.md:1072` says the
    // supervisor merges fixes from review agents. If a reviewer claims
    // `fixes_applied` entries but never commits them, the merge cannot
    // see those edits — they would be lost. The guard
    // `validate_workspace_has_commit_for_fixes` rejects that case so the
    // gate can nudge the reviewer to commit before re-writing the
    // report.

    /// Helper: initialize a tiny git repo with one commit and return its
    /// HEAD sha.
    fn init_one_commit_repo(repo: &Path) -> String {
        fs::create_dir_all(repo).expect("repo dir");
        run_git_sync(repo, &["init", "-q", "-b", "main"]);
        run_git_sync(
            repo,
            &["config", "user.email", "fix-without-commit@example.invalid"],
        );
        run_git_sync(repo, &["config", "user.name", "Fix Without Commit"]);
        fs::write(repo.join("tracked.txt"), "base\n").expect("write base");
        run_git_sync(repo, &["add", "tracked.txt"]);
        run_git_sync(repo, &["commit", "-qm", "initial"]);
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .expect("rev-parse");
        assert!(head.status.success());
        String::from_utf8_lossy(&head.stdout).trim().to_string()
    }

    fn init_bare_remote(remote: &Path) {
        let output = std::process::Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(remote)
            .output()
            .expect("init bare remote");
        assert!(
            output.status.success(),
            "git init --bare failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn rev_parse_sync(repo: &Path, rev: &str) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", rev])
            .output()
            .expect("rev-parse");
        assert!(
            output.status.success(),
            "git rev-parse {rev} in {} failed: {}",
            repo.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn fix_without_commit_guard_rejects_uncommitted_fixes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        // Simulate a reviewer that touched tracked.txt but did NOT
        // commit. fixes_applied claims an edit; HEAD is still `base`.
        fs::write(repo.join("tracked.txt"), "reviewer-edit\n").expect("dirty edit");
        let report = ReviewReport {
            summary: Some("fixed".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "tracked.txt",
                "description": "Tightened the guard",
                "verification": "Added regression test guard_blocks_attack and ran `cargo test`."
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        let error =
            validate_workspace_has_commit_for_fixes("security-auth", &repo, Some(&base), &report)
                .expect_err("uncommitted fix must be rejected");
        let message = error.to_string();
        assert!(
            message.contains("no commits beyond base"),
            "error must mention the missing commit: {message}"
        );
        assert!(
            message.contains("security-auth"),
            "error must name the reviewer: {message}"
        );
        assert!(
            message.contains(&base[..7]) || message.contains(&base),
            "error must cite the base sha: {message}"
        );
    }

    #[test]
    fn fix_without_commit_guard_accepts_committed_fixes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        // Reviewer commits its edit.
        fs::write(repo.join("tracked.txt"), "reviewer-edit\n").expect("edit");
        run_git_sync(&repo, &["add", "tracked.txt"]);
        run_git_sync(
            &repo,
            &["commit", "-qm", "review(security-auth): tighten the guard"],
        );

        let report = ReviewReport {
            summary: Some("fixed".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "tracked.txt",
                "description": "Tightened the guard",
                "verification": "Automated regression test"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        validate_workspace_has_commit_for_fixes("security-auth", &repo, Some(&base), &report)
            .expect("committed fix must pass the guard");
    }

    #[test]
    fn remote_patch_handoff_applies_collected_patch_before_commit_guard() {
        let temp = tempfile::tempdir().expect("temp dir");
        let workspace = temp.path().join("workspace");
        let base = init_one_commit_repo(&workspace);
        let remote_workspace = temp.path().join("remote-workspace");
        run_git_sync(
            temp.path(),
            &[
                "clone",
                "--no-hardlinks",
                workspace.to_str().expect("workspace path utf-8"),
                remote_workspace.to_str().expect("remote workspace path utf-8"),
            ],
        );
        run_git_sync(
            &remote_workspace,
            &["config", "user.email", "remote-reviewer@example.invalid"],
        );
        run_git_sync(
            &remote_workspace,
            &["config", "user.name", "Remote Reviewer"],
        );
        fs::write(
            remote_workspace.join("tracked.txt"),
            "remote reviewer fix\n",
        )
        .expect("write remote fix");
        run_git_sync(&remote_workspace, &["add", "tracked.txt"]);
        run_git_sync(
            &remote_workspace,
            &["commit", "-qm", "review(security-auth): apply remote fix"],
        );

        let patch_file = temp.path().join("security-auth.patch");
        let range = format!("{base}..HEAD");
        let patch = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote_workspace)
            .args(["format-patch", "--stdout", &range])
            .output()
            .expect("format remote patch");
        assert!(
            patch.status.success(),
            "format-patch failed: {}",
            String::from_utf8_lossy(&patch.stderr)
        );
        fs::write(&patch_file, &patch.stdout).expect("write collected patch");

        let report = ReviewReport {
            summary: Some("fixed remotely".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "tracked.txt",
                "description": "Applied a remote reviewer fix",
                "verification": "Automated regression test"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        assert!(
            !workspace_has_commits_since(&workspace, &base).expect("query host workspace"),
            "host workspace should start without the remote reviewer commit"
        );
        apply_collected_remote_patch_if_needed(
            "security-auth",
            &workspace,
            Some(&base),
            Some(&patch_file),
            &report,
        )
        .expect("collected remote patch should apply");

        assert!(
            workspace_has_commits_since(&workspace, &base).expect("query patched workspace"),
            "host workspace should have the applied remote reviewer commit"
        );
        assert_eq!(
            fs::read_to_string(workspace.join("tracked.txt")).expect("read patched file"),
            "remote reviewer fix\n"
        );
        validate_workspace_has_commit_for_fixes("security-auth", &workspace, Some(&base), &report)
            .expect("commit guard should accept the applied remote patch");
        validate_workspace_changed_paths_for_fixes(
            "security-auth",
            &workspace,
            Some(&base),
            &report,
        )
        .expect("changed-path guard should see the applied remote patch");
    }

    #[test]
    fn remote_patch_handoff_applies_when_host_has_unrelated_commit_since_base() {
        let temp = tempfile::tempdir().expect("temp dir");
        let workspace = temp.path().join("workspace");
        let base = init_one_commit_repo(&workspace);
        let remote_workspace = temp.path().join("remote-workspace");
        run_git_sync(
            temp.path(),
            &[
                "clone",
                "--no-hardlinks",
                workspace.to_str().expect("workspace path utf-8"),
                remote_workspace.to_str().expect("remote workspace path utf-8"),
            ],
        );
        run_git_sync(
            &remote_workspace,
            &["config", "user.email", "remote-reviewer@example.invalid"],
        );
        run_git_sync(
            &remote_workspace,
            &["config", "user.name", "Remote Reviewer"],
        );

        fs::write(workspace.join("host-only.txt"), "host coordinator work\n")
            .expect("write unrelated host commit");
        run_git_sync(&workspace, &["add", "host-only.txt"]);
        run_git_sync(
            &workspace,
            &["commit", "-qm", "fix(rest): unrelated host work"],
        );

        fs::write(
            remote_workspace.join("tracked.txt"),
            "remote reviewer fix\n",
        )
        .expect("write remote fix");
        run_git_sync(&remote_workspace, &["add", "tracked.txt"]);
        run_git_sync(
            &remote_workspace,
            &["commit", "-qm", "review(security-auth): apply remote fix"],
        );

        let patch_file = temp.path().join("security-auth.patch");
        let range = format!("{base}..HEAD");
        let patch = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote_workspace)
            .args(["format-patch", "--stdout", &range])
            .output()
            .expect("format remote patch");
        assert!(
            patch.status.success(),
            "format-patch failed: {}",
            String::from_utf8_lossy(&patch.stderr)
        );
        fs::write(&patch_file, &patch.stdout).expect("write collected patch");

        let report = ReviewReport {
            summary: Some("fixed remotely".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "tracked.txt",
                "description": "Applied a remote reviewer fix",
                "verification": "Automated regression test"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        assert!(
            workspace_has_commits_since(&workspace, &base).expect("query host workspace"),
            "host workspace should contain unrelated coordinator work beyond the review base"
        );
        assert_eq!(
            missing_claimed_fix_paths(&workspace, &base, &report)
                .expect("query missing claimed paths"),
            vec!["tracked.txt".to_string()],
            "the unrelated host commit must not be mistaken for the remote fix"
        );

        apply_collected_remote_patch_if_needed(
            "security-auth",
            &workspace,
            Some(&base),
            Some(&patch_file),
            &report,
        )
        .expect("collected remote patch should apply on top of unrelated host commits");

        assert_eq!(
            fs::read_to_string(workspace.join("tracked.txt")).expect("read patched file"),
            "remote reviewer fix\n"
        );
        validate_workspace_changed_paths_for_fixes(
            "security-auth",
            &workspace,
            Some(&base),
            &report,
        )
        .expect("changed-path guard should see the applied remote patch");
    }

    #[tokio::test]
    async fn remote_patch_handoff_gate_does_not_apply_patch_or_nudge_for_dirty_host_checkout() {
        let temp = tempfile::tempdir().expect("temp dir");
        let workspace = temp.path().join("workspace");
        let base = init_one_commit_repo(&workspace);

        // The host checkout has inherited dirty state, matching a dirty
        // VM/devcontainer starting point. Applying a format-patch bundle
        // directly into this checkout with `git am` is a host-side coordinator
        // concern, not something the completed remote reviewer can repair with
        // a schema nudge.
        fs::write(
            workspace.join("tracked.txt"),
            "host inherited dirty state\n",
        )
        .expect("write inherited host dirty state");

        let remote_workspace = temp.path().join("remote-workspace");
        run_git_sync(
            temp.path(),
            &[
                "clone",
                "--no-hardlinks",
                workspace.to_str().expect("workspace path utf-8"),
                remote_workspace.to_str().expect("remote workspace path utf-8"),
            ],
        );
        run_git_sync(
            &remote_workspace,
            &["config", "user.email", "remote-reviewer@example.invalid"],
        );
        run_git_sync(
            &remote_workspace,
            &["config", "user.name", "Remote Reviewer"],
        );
        fs::write(
            remote_workspace.join("tracked.txt"),
            "host inherited dirty state\nremote reviewer fix\n",
        )
        .expect("write remote fix");
        run_git_sync(&remote_workspace, &["add", "tracked.txt"]);
        run_git_sync(
            &remote_workspace,
            &["commit", "-qm", "review(security-auth): apply remote fix"],
        );

        let patch_file = temp.path().join("security-auth.patch");
        let range = format!("{base}..HEAD");
        let patch = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote_workspace)
            .args(["format-patch", "--stdout", &range])
            .output()
            .expect("format remote patch");
        assert!(
            patch.status.success(),
            "format-patch failed: {}",
            String::from_utf8_lossy(&patch.stderr)
        );
        fs::write(&patch_file, &patch.stdout).expect("write collected patch");

        let output_file = temp.path().join("report.json");
        let report = serde_json::json!({
            "summary": "fixed remotely",
            "fixes_applied": [{
                "path": "tracked.txt",
                "description": "Applied a remote reviewer fix",
                "verification": "Automated regression test"
            }],
            "blocking_issues": [],
            "warnings": [],
            "verdict": "pass"
        });
        fs::write(
            &output_file,
            serde_json::to_string_pretty(&report).expect("serialize report"),
        )
        .expect("write report");
        let prompt_file = temp.path().join("prompt.md");
        fs::write(&prompt_file, "review prompt").expect("write prompt");

        let mut driver = LocalReviewerGateDriver::new(LocalReviewerGateDriverParams {
            reviewer: "security-auth".to_string(),
            output_file,
            original_prompt_file: prompt_file,
            launcher_args: vec!["codex".to_string(), "--prompt-file".to_string()],
            cwd: workspace.clone(),
            base_commit: Some(base.clone()),
            remote_patch_file: Some(patch_file.clone()),
            agent: AgentSoftware::Codex,
            recording_env: Vec::new(),
        });

        let accepted = driver
            .read_and_validate()
            .await
            .expect("gate should accept valid report plus patch handoff without local git am");
        assert_eq!(accepted.verdict.as_deref(), Some("pass"));
        assert!(
            !workspace_has_commits_since(&workspace, &base).expect("query host workspace"),
            "gate validation must not mutate the host checkout"
        );

        let apply_error = apply_collected_remote_patch_if_needed(
            "security-auth",
            &workspace,
            Some(&base),
            Some(&patch_file),
            &accepted,
        )
        .expect_err("local patch application should remain a separate coordinator failure");
        let message = format!("{apply_error:#}");
        assert!(
            message.contains("applying it to") || message.contains("local changes"),
            "error should describe local patch application failure: {message}"
        );
    }

    #[test]
    fn remote_patch_handoff_rejects_missing_patch_when_host_has_no_remote_commit() {
        let temp = tempfile::tempdir().expect("temp dir");
        let workspace = temp.path().join("workspace");
        let base = init_one_commit_repo(&workspace);
        let missing_patch = temp.path().join("missing.patch");

        let report = ReviewReport {
            summary: Some("fixed remotely".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "tracked.txt",
                "description": "Applied a remote reviewer fix",
                "verification": "Automated regression test"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        let error = apply_collected_remote_patch_if_needed(
            "security-auth",
            &workspace,
            Some(&base),
            Some(&missing_patch),
            &report,
        )
        .expect_err("missing remote patch must reject a claimed remote fix");
        let message = format!("{error:#}");
        assert!(
            message.contains("collected patch handoff file"),
            "error must explain the missing patch handoff: {message}"
        );
        assert!(
            message.contains(&missing_patch.display().to_string()),
            "error must name the expected patch file: {message}"
        );
    }

    #[test]
    fn fix_without_commit_guard_allows_clean_pass_with_no_fixes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        let report = ReviewReport {
            summary: Some("nothing to fix".to_string()),
            fixes_applied: vec![],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        validate_workspace_has_commit_for_fixes("idioms", &repo, Some(&base), &report)
            .expect("empty fixes_applied must pass");
    }

    #[test]
    fn fix_without_commit_guard_is_skipped_when_no_base_recorded() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let _base = init_one_commit_repo(&repo);

        let report = ReviewReport {
            summary: Some("fixed".to_string()),
            fixes_applied: vec![serde_json::json!({
                "path": "tracked.txt",
                "description": "x",
                "verification": "Automated regression test"
            })],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };

        // No base => no enforcement (e.g. in-place mode or non-git
        // provider). Tests of validate_review_report cover this too but
        // this is the direct invariant.
        validate_workspace_has_commit_for_fixes("idioms", &repo, None, &report)
            .expect("None base means the guard is a no-op");
    }

    #[test]
    fn format_fix_without_commit_nudge_names_reviewer_and_workspace() {
        let nudge = format_fix_without_commit_nudge("security-injection", Path::new("/tmp/ws"));
        assert!(nudge.contains("security-injection"));
        assert!(nudge.contains("/tmp/ws"));
        assert!(nudge.contains("git commit"));
        assert!(nudge.contains("System Error"));
    }

    // ----- Piece 1.5: hallucination guard (Issue G) -------------------
    //
    // The 2026-05-29 platform-security campaign uncovered a
    // `security-lifecycle` reviewer that produced a JSON report listing
    // five fixes whose paths were never touched in the workspace. The
    // fix-without-commit guard above passes for that report as long as
    // SOME commit exists — even an unrelated one. The hallucination
    // guard closes that gap by cross-checking every
    // `fixes_applied[].path` against `git diff --name-only <base>..HEAD`.
    // See Issue G in the platform-deployment campaign tracker.

    fn make_report_with_paths(paths: &[&str]) -> ReviewReport {
        let fixes = paths
            .iter()
            .map(|p| {
                serde_json::json!({
                    "path": p,
                    "description": "Targeted fix",
                    "verification": "Added regression test and ran `cargo test`."
                })
            })
            .collect();
        ReviewReport {
            summary: Some("fixed".to_string()),
            fixes_applied: fixes,
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        }
    }

    /// Initialize a tiny git repo with one base commit AND one reviewer
    /// commit that touches `src/foo.rs`. Returns `(base_sha, head_sha)`.
    fn init_repo_with_real_fix(repo: &Path) -> (String, String) {
        fs::create_dir_all(repo.join("src")).expect("src dir");
        run_git_sync(repo, &["init", "-q", "-b", "main"]);
        run_git_sync(
            repo,
            &[
                "config",
                "user.email",
                "hallucination-guard@example.invalid",
            ],
        );
        run_git_sync(repo, &["config", "user.name", "Hallucination Guard"]);
        fs::write(repo.join("src").join("foo.rs"), "// base\n").expect("write base foo.rs");
        fs::write(repo.join("README.md"), "base\n").expect("write README");
        run_git_sync(repo, &["add", "src/foo.rs", "README.md"]);
        run_git_sync(repo, &["commit", "-qm", "initial"]);
        let base = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .expect("rev-parse base");
        let base = String::from_utf8_lossy(&base.stdout).trim().to_string();

        // One real reviewer commit that touches src/foo.rs only.
        fs::write(repo.join("src").join("foo.rs"), "// reviewer edit\n").expect("edit foo");
        run_git_sync(repo, &["add", "src/foo.rs"]);
        run_git_sync(
            repo,
            &["commit", "-qm", "review(security-lifecycle): tighten foo"],
        );
        let head = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .expect("rev-parse head");
        let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
        (base, head)
    }

    #[test]
    fn hallucination_guard_rejects_paths_not_in_diff() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let (base, _head) = init_repo_with_real_fix(&repo);

        // The reviewer committed a change to src/foo.rs but its report
        // additionally claims src/missing.rs — a fabricated edit.
        let report = make_report_with_paths(&["src/foo.rs", "src/missing.rs"]);

        let error = validate_workspace_changed_paths_for_fixes(
            "security-lifecycle",
            &repo,
            Some(&base),
            &report,
        )
        .expect_err("claim outside the diff must be rejected");
        let message = error.to_string();
        assert!(
            message.contains("src/missing.rs"),
            "error must name the missing path verbatim: {message}"
        );
        assert!(
            !message.contains("src/foo.rs"),
            "error must NOT list paths that are present in the diff: {message}"
        );
        assert!(
            message.contains("security-lifecycle"),
            "error must name the reviewer: {message}"
        );
        assert!(
            message.contains("not present in the workspace's actual git diff"),
            "error must explain the failure: {message}"
        );
    }

    #[test]
    fn hallucination_guard_accepts_paths_present_in_diff() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let (base, _head) = init_repo_with_real_fix(&repo);

        let report = make_report_with_paths(&["src/foo.rs"]);
        validate_workspace_changed_paths_for_fixes(
            "security-lifecycle",
            &repo,
            Some(&base),
            &report,
        )
        .expect("claim that matches the diff must pass");
    }

    #[test]
    fn hallucination_guard_normalizes_leading_dot_slash_in_claimed_path() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let (base, _head) = init_repo_with_real_fix(&repo);

        let report = make_report_with_paths(&["./src/foo.rs"]);
        validate_workspace_changed_paths_for_fixes(
            "security-lifecycle",
            &repo,
            Some(&base),
            &report,
        )
        .expect("leading ./ should not break the match");
    }

    #[test]
    fn hallucination_guard_is_skipped_when_fixes_applied_is_empty() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let (base, _head) = init_repo_with_real_fix(&repo);

        let report = ReviewReport {
            summary: Some("nothing to fix".to_string()),
            fixes_applied: vec![],
            blocking_issues: vec![],
            warnings: vec![],
            verdict: Some("pass".to_string()),
        };
        validate_workspace_changed_paths_for_fixes("idioms", &repo, Some(&base), &report)
            .expect("empty fixes_applied bypasses the guard");
    }

    #[test]
    fn hallucination_guard_is_skipped_when_no_base_recorded() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let _ignored = init_repo_with_real_fix(&repo);

        let report = make_report_with_paths(&["src/missing.rs"]);
        // No base => not a git-backed workspace; the guard cannot enforce.
        validate_workspace_changed_paths_for_fixes("idioms", &repo, None, &report)
            .expect("None base means the guard is a no-op");
    }

    #[test]
    fn format_hallucination_nudge_lists_missing_paths_verbatim() {
        let nudge = format_hallucination_nudge(
            "security-lifecycle",
            Path::new("/tmp/ws"),
            &[
                "platform/crates/ah-platform-api/src/auth_handlers.rs".to_string(),
                "platform/crates/ah-platform-api/src/middleware.rs".to_string(),
            ],
        );
        assert!(nudge.contains("System Error"), "nudge: {nudge}");
        assert!(nudge.contains("security-lifecycle"), "nudge: {nudge}");
        assert!(nudge.contains("/tmp/ws"), "nudge: {nudge}");
        assert!(
            nudge.contains("platform/crates/ah-platform-api/src/auth_handlers.rs"),
            "nudge must list the first missing path verbatim: {nudge}"
        );
        assert!(
            nudge.contains("platform/crates/ah-platform-api/src/middleware.rs"),
            "nudge must list the second missing path verbatim: {nudge}"
        );
        assert!(
            nudge.contains("actually make the edit"),
            "nudge must offer the make-the-edit recovery path: {nudge}"
        );
        assert!(
            nudge.contains("remove the bogus entries"),
            "nudge must offer the remove-claim recovery path: {nudge}"
        );
        assert!(
            nudge.contains("git commit"),
            "nudge must mention the commit step: {nudge}"
        );
    }

    /// Helper: prepare a parent repo with a submodule that has a real
    /// reviewer commit inside it. Returns (parent_repo, parent_base_sha,
    /// submodule_dir_relative).
    ///
    /// The setup is deliberately self-contained: a bare repo serves as the
    /// submodule's "remote" so `git submodule add <path>` works without
    /// network.
    fn init_repo_with_submodule_fix(workdir: &Path) -> (PathBuf, String, String) {
        init_repo_with_named_submodule(workdir, "sub")
    }

    fn init_repo_with_named_submodule(
        workdir: &Path,
        submodule_dir: &str,
    ) -> (PathBuf, String, String) {
        let sub_remote = workdir.join("sub-remote.git");
        fs::create_dir_all(&sub_remote).expect("sub remote dir");
        // Try to create a bare-ish source repo by initializing a regular
        // repo, committing a file, then re-using it as the submodule
        // source via file:// URL.
        let sub_source = workdir.join("sub-source");
        fs::create_dir_all(sub_source.join("src")).expect("sub source src");
        run_git_sync(&sub_source, &["init", "-q", "-b", "main"]);
        run_git_sync(
            &sub_source,
            &["config", "user.email", "sub@example.invalid"],
        );
        run_git_sync(&sub_source, &["config", "user.name", "Sub"]);
        fs::write(sub_source.join("src").join("bar.rs"), "// base bar\n").expect("write bar");
        run_git_sync(&sub_source, &["add", "src/bar.rs"]);
        run_git_sync(&sub_source, &["commit", "-qm", "sub initial"]);

        // Parent repo with sub as a submodule.
        let parent = workdir.join("parent");
        fs::create_dir_all(&parent).expect("parent dir");
        run_git_sync(&parent, &["init", "-q", "-b", "main"]);
        run_git_sync(&parent, &["config", "user.email", "parent@example.invalid"]);
        run_git_sync(&parent, &["config", "user.name", "Parent"]);
        run_git_sync(&parent, &["config", "protocol.file.allow", "always"]);
        fs::write(parent.join("README.md"), "parent base\n").expect("write parent README");
        run_git_sync(&parent, &["add", "README.md"]);
        run_git_sync(&parent, &["commit", "-qm", "parent initial"]);

        // Add the submodule. Fail loudly if this environment cannot create
        // file-backed submodules; these tests must exercise the guard instead
        // of silently skipping the submodule case.
        let sub_url = sub_source.display().to_string();
        let add = std::process::Command::new("git")
            .args(["-c", "protocol.file.allow=always"])
            .args(["submodule", "add", "--", &sub_url, submodule_dir])
            .current_dir(&parent)
            .output()
            .expect("run git submodule add");
        assert!(
            add.status.success(),
            "git submodule add for {submodule_dir} in {} failed\nstdout:\n{}\nstderr:\n{}",
            parent.display(),
            String::from_utf8_lossy(&add.stdout),
            String::from_utf8_lossy(&add.stderr)
        );
        let sub_checkout = parent.join(submodule_dir);
        run_git_sync(
            &sub_checkout,
            &["config", "user.email", "sub@example.invalid"],
        );
        run_git_sync(&sub_checkout, &["config", "user.name", "Sub"]);
        run_git_sync(&parent, &["commit", "-qm", "parent: add sub submodule"]);
        let base = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&parent)
            .output()
            .expect("rev-parse parent base");
        let base = String::from_utf8_lossy(&base.stdout).trim().to_string();

        // Drop the leftover sub-remote dir; we don't actually need it.
        drop(sub_remote);
        (parent, base, submodule_dir.to_string())
    }

    #[test]
    fn hallucination_guard_handles_submodule_pointer_changes() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (parent, base, sub) = init_repo_with_submodule_fix(temp.path());

        // Reviewer makes an edit INSIDE the submodule and commits there,
        // then bumps the parent's submodule pointer.
        let sub_root = parent.join(&sub);
        fs::write(sub_root.join("src").join("bar.rs"), "// reviewer bar\n").expect("edit bar");
        run_git_sync(&sub_root, &["add", "src/bar.rs"]);
        run_git_sync(
            &sub_root,
            &["commit", "-qm", "review(security-lifecycle): tighten bar"],
        );
        run_git_sync(&parent, &["add", &sub]);
        run_git_sync(
            &parent,
            &[
                "commit",
                "-qm",
                "review(security-lifecycle): bump sub pointer",
            ],
        );

        // The report claims a fix INSIDE the submodule via the
        // project-root-prefixed path the reviewer would write.
        let claimed = format!("{sub}/src/bar.rs");
        let report = make_report_with_paths(&[&claimed]);
        validate_workspace_changed_paths_for_fixes(
            "security-lifecycle",
            &parent,
            Some(&base),
            &report,
        )
        .expect(
            "submodule-internal claim must be accepted when the pointer moved AND the file changed",
        );
    }

    #[test]
    fn hallucination_guard_rejects_submodule_claim_when_submodule_pointer_unchanged() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (parent, base, sub) = init_repo_with_submodule_fix(temp.path());

        // Reviewer makes some other commit in the parent (no submodule
        // bump) — e.g. edits README.md. The claim that
        // `<sub>/src/bar.rs` was changed is therefore a hallucination.
        fs::write(parent.join("README.md"), "parent reviewer edit\n").expect("edit README");
        run_git_sync(&parent, &["add", "README.md"]);
        run_git_sync(
            &parent,
            &["commit", "-qm", "review(security-lifecycle): edit README"],
        );

        let claimed = format!("{sub}/src/bar.rs");
        let report = make_report_with_paths(&[&claimed]);
        let error = validate_workspace_changed_paths_for_fixes(
            "security-lifecycle",
            &parent,
            Some(&base),
            &report,
        )
        .expect_err("submodule-internal claim must be rejected when the pointer did not move");
        let message = error.to_string();
        assert!(
            message.contains(&claimed),
            "error must name the missing submodule-internal path: {message}"
        );
    }

    fn commit_platform_device_handler_fix(parent: &Path, sub: &str) -> String {
        let sub_root = parent.join(sub);
        let relative =
            Path::new("crates").join("ah-vault-sync").join("src").join("device_handlers.rs");
        let relative_parent = relative.parent().expect("nested test path has parent");
        fs::create_dir_all(sub_root.join(relative_parent))
            .expect("create nested platform crate dir");
        fs::write(sub_root.join(&relative), "// reviewed device handler\n")
            .expect("write nested platform file");
        let relative_str = relative.to_str().expect("test path is utf-8").to_string();
        run_git_sync(&sub_root, &["add", relative_str.as_str()]);
        run_git_sync(
            &sub_root,
            &[
                "commit",
                "-qm",
                "review(security-access-control): harden device handlers",
            ],
        );
        run_git_sync(parent, &["add", sub]);
        run_git_sync(
            parent,
            &[
                "commit",
                "-qm",
                "review(security-access-control): bump platform pointer",
            ],
        );
        relative_str
    }

    #[test]
    fn hallucination_guard_accepts_platform_submodule_internal_path_when_gitlink_changed() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (parent, base, sub) = init_repo_with_named_submodule(temp.path(), "platform");

        let relative_str = commit_platform_device_handler_fix(&parent, &sub);
        let claimed = format!("{sub}/{relative_str}");
        let report = make_report_with_paths(&[&claimed]);
        validate_workspace_changed_paths_for_fixes(
            "security-access-control",
            &parent,
            Some(&base),
            &report,
        )
        .expect("platform submodule-internal claim must pass when the gitlink moved and the file is in the submodule diff");
    }

    #[test]
    fn hallucination_guard_rejects_unrelated_platform_submodule_internal_path() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (parent, base, sub) = init_repo_with_named_submodule(temp.path(), "platform");

        let _changed_relative = commit_platform_device_handler_fix(&parent, &sub);

        let claimed = format!("{sub}/crates/ah-vault-sync/src/unrelated_device_handlers.rs");
        let report = make_report_with_paths(&[&claimed]);
        let error = validate_workspace_changed_paths_for_fixes(
            "security-access-control",
            &parent,
            Some(&base),
            &report,
        )
        .expect_err(
            "unrelated platform submodule-internal claim must be rejected even when the gitlink moved",
        );
        let message = error.to_string();
        assert!(
            message.contains(&claimed),
            "error must name the unrelated submodule-internal path: {message}"
        );
    }

    #[test]
    fn hallucination_guard_rejects_platform_submodule_internal_path_when_checkout_lags_gitlink() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (parent, base, sub) = init_repo_with_named_submodule(temp.path(), "platform");
        let subbase = read_submodule_sha(&parent, &base, &sub)
            .expect("read base platform gitlink")
            .expect("base platform entry is a gitlink");

        let relative_str = commit_platform_device_handler_fix(&parent, &sub);
        let sub_root = parent.join(&sub);
        run_git_sync(&sub_root, &["checkout", "-q", &subbase]);

        let claimed = format!("{sub}/{relative_str}");
        let report = make_report_with_paths(&[&claimed]);
        let error = validate_workspace_changed_paths_for_fixes(
            "security-access-control",
            &parent,
            Some(&base),
            &report,
        )
        .expect_err(
            "platform submodule-internal claim must be rejected when checkout lags the gitlink",
        );
        let message = error.to_string();
        assert!(
            message.contains(&claimed),
            "error must name the unverified submodule-internal path: {message}"
        );
    }

    // ----- Piece 1.6: gate-then-nudge end-to-end with hallucination ---
    //
    // Drive the full `run_reviewer_schema_gate` with a scripted driver
    // whose first turn returns the hallucination error and whose second
    // turn returns a corrected (passing) report. This pins the wiring:
    //   - the gate consumes the validator's error message as the nudge
    //     payload (so the reviewer sees the missing-path list verbatim),
    //   - the gate counts the hallucination nudge against the shared
    //     budget exactly like a schema-error nudge.

    #[tokio::test]
    async fn reviewer_gate_nudges_then_passes_when_reviewer_corrects_hallucination() {
        // First turn: simulate a hallucination by returning the exact
        // error string the new validator produces (`format_hallucination_nudge`
        // is the operator-facing version; here we feed the gate the
        // underlying anyhow message that `read_and_validate` would
        // return in production).
        let missing_path = "platform/crates/ah-platform-api/src/invitation_handlers.rs".to_string();
        let halluc_err = format!(
            "security-lifecycle reviewer report lists 1 fix path(s) that are not present in the workspace's actual git diff against base abc at /tmp/ws: [{missing_path}]. \
             Either make the edit in this turn and commit it, or remove the bogus entries from fixes_applied."
        );
        let mut driver =
            ScriptedReviewerGateDriver::new(vec![Err(halluc_err.clone()), Ok(passing_report())]);
        let gate = run_reviewer_schema_gate(Path::new("/tmp/ah_review_result.json"), &mut driver)
            .await
            .expect("gate must pass once the relaunched reviewer corrects the hallucination");

        assert_eq!(gate.outcome, ReviewerGateOutcome::Pass);
        assert_eq!(gate.attempts, 2);
        assert_eq!(gate.nudges_sent, 1);
        assert_eq!(
            driver.nudges_sent.len(),
            1,
            "exactly one nudge expected before the corrected turn"
        );
        let nudge = &driver.nudges_sent[0];
        assert!(
            nudge.contains(&missing_path),
            "nudge must propagate the missing path so the reviewer sees what to fix or remove: {nudge}"
        );
        assert!(
            nudge.contains("not present in the workspace's actual git diff"),
            "nudge must carry the validator's explanation: {nudge}"
        );
    }

    // ----- Piece 2: coordinator merge step ----------------------------
    //
    // `specs/Long-Horizon-Task-Execution.md:1072`: "the supervisor
    // merges fixes from review agents (resolving conflicts)". The
    // coordinator creates a single `ah-review/<run-id>` branch from the
    // snapshot HEAD and merges each reviewer's `task_branch` into it.
    // Conflicts stop the merge and leave the branch in MERGING state.

    fn create_reviewer_branch(repo: &Path, base: &str, branch: &str, path: &str, body: &str) {
        run_git_sync(repo, &["switch", "-C", branch, base]);
        fs::write(repo.join(path), body).expect("write reviewer file");
        run_git_sync(repo, &["add", path]);
        run_git_sync(
            repo,
            &["commit", "-qm", &format!("review({branch}): edit {path}")],
        );
    }

    #[tokio::test]
    async fn merge_review_branches_succeeds_for_non_overlapping_edits() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        create_reviewer_branch(&repo, &base, "ah-review-a-001", "fix-a.txt", "alpha\n");
        create_reviewer_branch(&repo, &base, "ah-review-b-002", "fix-b.txt", "beta\n");
        create_reviewer_branch(&repo, &base, "ah-review-c-003", "fix-c.txt", "gamma\n");

        // Park the repo back on main so the coordinator branch is the
        // only thing checked out post-merge.
        run_git_sync(&repo, &["switch", "main"]);

        let targets = vec![
            ReviewMergeBranch {
                reviewer: "a".to_string(),
                task_branch: "ah-review-a-001".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "b".to_string(),
                task_branch: "ah-review-b-002".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "c".to_string(),
                task_branch: "ah-review-c-003".to_string(),
            },
        ];

        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-XYZ",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("merge must succeed for non-overlapping edits");

        match outcome {
            ReviewMergeOutcome::Success {
                branch,
                head_commit,
                merged,
                ..
            } => {
                assert_eq!(branch, "ah-review/run-XYZ");
                assert!(head_commit.is_some(), "head_commit must be recorded");
                assert_eq!(merged.len(), 3);
            }
            other => panic!("expected Success, got {other:?}"),
        }

        // Every reviewer branch tip must be an ancestor of the
        // coordinator branch HEAD.
        for branch in ["ah-review-a-001", "ah-review-b-002", "ah-review-c-003"] {
            let is_ancestor = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["merge-base", "--is-ancestor", branch, "ah-review/run-XYZ"])
                .status()
                .expect("merge-base --is-ancestor");
            assert!(
                is_ancestor.success(),
                "branch {branch} must be an ancestor of ah-review/run-XYZ"
            );
        }
    }

    #[tokio::test]
    async fn merge_review_branches_stops_and_preserves_state_on_conflict() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        // Two reviewers edit the SAME file → guaranteed conflict on the
        // second merge.
        create_reviewer_branch(&repo, &base, "ah-review-x-001", "tracked.txt", "x-edit\n");
        create_reviewer_branch(&repo, &base, "ah-review-y-002", "tracked.txt", "y-edit\n");
        run_git_sync(&repo, &["switch", "main"]);

        let targets = vec![
            ReviewMergeBranch {
                reviewer: "x".to_string(),
                task_branch: "ah-review-x-001".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "y".to_string(),
                task_branch: "ah-review-y-002".to_string(),
            },
        ];

        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-CONFLICT",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("the function returns Ok(Conflict) on a real conflict");

        match outcome {
            ReviewMergeOutcome::Conflict {
                branch,
                worktree,
                merged,
                conflicted_with,
                conflicts,
            } => {
                assert_eq!(branch, "ah-review/run-CONFLICT");
                assert_eq!(merged, vec!["ah-review-x-001".to_string()]);
                assert_eq!(conflicted_with, "ah-review-y-002");
                assert!(
                    conflicts.iter().any(|p| p == "tracked.txt"),
                    "tracked.txt must appear in the conflict list: {conflicts:?}"
                );

                let merge_head_output = std::process::Command::new("git")
                    .arg("-C")
                    .arg(&worktree)
                    .args(["rev-parse", "--git-path", "MERGE_HEAD"])
                    .output()
                    .expect("rev-parse MERGE_HEAD path");
                assert!(merge_head_output.status.success());
                let merge_head = PathBuf::from(
                    String::from_utf8_lossy(&merge_head_output.stdout).trim().to_string(),
                );
                assert!(
                    merge_head.exists(),
                    ".git/MERGE_HEAD must exist in the coordinator worktree: looked at {}",
                    merge_head.display()
                );
            }
            other => panic!("expected Conflict, got {other:?}"),
        }

        // The user's checkout stays on its original branch; conflict
        // resolution happens in the dedicated coordinator worktree.
        let branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .expect("rev-parse abbrev-ref");
        assert!(branch.status.success());
        let current = String::from_utf8_lossy(&branch.stdout).trim().to_string();
        assert_eq!(current, "main");
    }

    #[tokio::test]
    async fn merge_review_branches_from_manifest_reads_run_dir() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);
        create_reviewer_branch(&repo, &base, "ah-review-m-001", "fix-m.txt", "manifest\n");
        run_git_sync(&repo, &["switch", "main"]);

        let run_dir = temp.path().join("run-MAN");
        fs::create_dir_all(&run_dir).expect("run dir");
        let manifest = serde_json::json!([
            {
                "reviewer": "m",
                "workspace": repo,
                "cleanupToken": null,
                "workingCopy": "worktree",
                "provider": "git",
                "taskBranch": "ah-review-m-001",
                "baseCommit": base,
                "promptFile": run_dir.join("m.prompt.md"),
                "promptArchiveFile": run_dir.join("m.prompt.md"),
                "reportFile": run_dir.join("m.json"),
                "reportArchiveFile": run_dir.join("m.json"),
                "statusFile": run_dir.join("m.status"),
            }
        ]);
        fs::write(
            run_dir.join("parallel-reviewers.json"),
            serde_json::to_string_pretty(&manifest).expect("manifest"),
        )
        .expect("write manifest");

        let outcome = merge_review_branches_from_manifest(&repo, &run_dir)
            .await
            .expect("manifest merge must succeed");
        match outcome {
            ReviewMergeOutcome::Success { branch, merged, .. } => {
                assert_eq!(branch, "ah-review/run-MAN");
                assert_eq!(merged, vec!["ah-review-m-001".to_string()]);
            }
            other => panic!("expected Success, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn merge_review_branches_is_noop_when_no_task_branches_recorded() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let _base = init_one_commit_repo(&repo);

        let outcome = merge_review_branches(
            &repo,
            "ah-review/empty",
            &_base,
            &[],
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("empty target list must not error");
        // The function with no targets just creates the branch — but we
        // expose the no-target signal at the manifest layer. Here we
        // verify it succeeds with merged=empty.
        match outcome {
            ReviewMergeOutcome::Success { merged, .. } => assert!(merged.is_empty()),
            other => panic!("expected Success with empty merged list, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn merge_review_branches_restores_original_branch_on_success() {
        // Bug G: pre-fix, `merge_review_branches` did `git switch -C
        // ah-review/<run-id>` and never switched back, leaving the user's
        // checkout on the coordinator branch they never asked for.
        // Observed during the 2026-05-30 platform security campaign — even
        // when all reviewers failed and produced no commits, the user's
        // checkout was on `ah-review/<run-id>` afterward.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        // The user is on a feature branch, not main.
        run_git_sync(&repo, &["switch", "-C", "feature/my-work", &base]);

        create_reviewer_branch(&repo, &base, "ah-review-r1", "fix-1.txt", "one\n");
        create_reviewer_branch(&repo, &base, "ah-review-r2", "fix-2.txt", "two\n");
        run_git_sync(&repo, &["switch", "feature/my-work"]);

        let targets = vec![
            ReviewMergeBranch {
                reviewer: "r1".to_string(),
                task_branch: "ah-review-r1".to_string(),
            },
            ReviewMergeBranch {
                reviewer: "r2".to_string(),
                task_branch: "ah-review-r2".to_string(),
            },
        ];

        let _outcome = merge_review_branches(
            &repo,
            "ah-review/run-RESTORE",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("merge must succeed");

        // After the merge, the user must be back on their original branch.
        let head_branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .expect("rev-parse --abbrev-ref HEAD");
        assert!(head_branch.status.success());
        let current = String::from_utf8_lossy(&head_branch.stdout).trim().to_string();
        assert_eq!(
            current, "feature/my-work",
            "user's branch must be restored after a successful coordinator merge"
        );

        // And the coordinator branch must still exist with its merge work.
        let coord_exists = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--verify", "ah-review/run-RESTORE"])
            .status()
            .expect("rev-parse --verify");
        assert!(
            coord_exists.success(),
            "coordinator branch must still exist for the user to merge later"
        );
    }

    #[tokio::test]
    async fn merge_review_branches_succeeds_with_dirty_caller_checkout() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);

        create_reviewer_branch(&repo, &base, "ah-review-dirty-r1", "fix.txt", "fix\n");
        run_git_sync(&repo, &["switch", "main"]);
        fs::write(repo.join("tracked.txt"), "dirty caller edit\n").expect("dirty tracked file");

        let targets = vec![ReviewMergeBranch {
            reviewer: "dirty".to_string(),
            task_branch: "ah-review-dirty-r1".to_string(),
        }];
        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-DIRTY",
            &base,
            &targets,
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("coordinator merge must not require a clean caller checkout");

        match outcome {
            ReviewMergeOutcome::Success { branch, merged, .. } => {
                assert_eq!(branch, "ah-review/run-DIRTY");
                assert_eq!(merged, vec!["ah-review-dirty-r1".to_string()]);
            }
            other => panic!("expected Success, got {other:?}"),
        }

        let current = current_branch_name(&repo).expect("current branch");
        assert_eq!(current, "main");
        assert_eq!(
            fs::read_to_string(repo.join("tracked.txt")).expect("dirty file"),
            "dirty caller edit\n",
            "coordinator merge must not overwrite caller worktree edits"
        );
        let is_ancestor = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "merge-base",
                "--is-ancestor",
                "ah-review-dirty-r1",
                "ah-review/run-DIRTY",
            ])
            .status()
            .expect("merge-base --is-ancestor");
        assert!(
            is_ancestor.success(),
            "reviewer branch must be merged into coordinator branch"
        );
    }

    #[tokio::test]
    async fn merge_review_branches_restores_original_branch_when_targets_empty() {
        // Even with no reviewer task branches (e.g. every reviewer failed
        // before producing commits), the user's checkout must not be
        // hijacked onto the coordinator branch.
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);
        run_git_sync(&repo, &["switch", "-C", "security-review", &base]);

        let _outcome = merge_review_branches(
            &repo,
            "ah-review/empty-restore",
            &base,
            &[],
            CoordinatorBranchMode::ManualHandoff,
            None,
        )
        .await
        .expect("empty target list must not error");

        let head_branch = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .output()
            .expect("rev-parse --abbrev-ref HEAD");
        let current = String::from_utf8_lossy(&head_branch.stdout).trim().to_string();
        assert_eq!(
            current, "security-review",
            "user's branch must be restored even when no reviewer commits exist"
        );
    }

    #[tokio::test]
    async fn auto_merge_policy_lands_coordinator_branch_on_original_branch() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let base = init_one_commit_repo(&repo);
        run_git_sync(&repo, &["switch", "-C", "feature/auto-land", &base]);
        let original_head = capture_original_head(&repo);

        create_reviewer_branch(
            &repo,
            &base,
            "ah-review-auto-r1",
            "auto-fix.txt",
            "landed\n",
        );
        run_git_sync(&repo, &["switch", "feature/auto-land"]);

        let targets = vec![ReviewMergeBranch {
            reviewer: "r1".to_string(),
            task_branch: "ah-review-auto-r1".to_string(),
        }];
        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-AUTO-LAND",
            &base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("coordinator merge must succeed");
        let merge_result = Ok(outcome);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            None,
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::Never,
        )
        .await
        .expect("auto merge policy must land coordinator branch");

        let current = current_branch_name(&repo).expect("current branch");
        assert_eq!(current, "feature/auto-land");
        assert_eq!(
            fs::read_to_string(repo.join("auto-fix.txt")).expect("auto fix file"),
            "landed\n"
        );
        let is_ancestor = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args([
                "merge-base",
                "--is-ancestor",
                "ah-review/run-AUTO-LAND",
                "feature/auto-land",
            ])
            .status()
            .expect("merge-base --is-ancestor");
        assert!(
            is_ancestor.success(),
            "landed branch must contain the coordinator branch"
        );
    }

    #[tokio::test]
    async fn auto_merge_policy_treats_no_reviewer_branches_as_noop() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let _base = init_one_commit_repo(&repo);
        run_git_sync(&repo, &["switch", "-C", "feature/clean-review"]);
        let original_head = capture_original_head(&repo);
        let review_start_head = read_workspace_head(&repo);
        let merge_result = Ok(ReviewMergeOutcome::NothingToMerge);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("clean review with no reviewer branches should be a successful no-op");

        let current = current_branch_name(&repo).expect("current branch");
        assert_eq!(current, "feature/clean-review");
    }

    #[tokio::test]
    async fn push_policy_pushes_no_branch_remote_patch_handoff_commit() {
        let log_path = write_test_log(
            "push-policy-no-branch-remote-patch-handoff",
            "verifies --push-policy on-pass pushes host commits created by VM/devcontainer patch handoff\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        let base = init_one_commit_repo(&repo);
        init_bare_remote(&remote);

        run_git_sync(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git_sync(&repo, &["switch", "-C", "feature/patch-handoff", &base]);
        run_git_sync(&repo, &["push", "-u", "origin", "feature/patch-handoff"]);
        let review_start_head = read_workspace_head(&repo);

        fs::write(repo.join("tracked.txt"), "remote handoff fix\n").expect("write handoff fix");
        run_git_sync(&repo, &["add", "tracked.txt"]);
        run_git_sync(
            &repo,
            &[
                "commit",
                "-qm",
                "review(security-lifecycle): apply handoff fix",
            ],
        );
        let original_head = capture_original_head(&repo);
        let merge_result = Ok(ReviewMergeOutcome::NothingToMerge);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("push policy must push no-branch patch handoff commits");

        let local_head = rev_parse_sync(&repo, "feature/patch-handoff");
        let remote_head = rev_parse_sync(&remote, "refs/heads/feature/patch-handoff");
        assert_eq!(
            local_head,
            remote_head,
            "remote branch should include the no-branch patch handoff commit; {}",
            log_failure_hint(&log_path)
        );
    }

    #[tokio::test]
    async fn push_policy_does_not_push_clean_no_branch_review_with_preexisting_ahead_commit() {
        let log_path = write_test_log(
            "push-policy-clean-no-branch-preexisting-ahead",
            "verifies a clean no-branch review does not push commits that existed before reviewers ran\n",
        );
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        let base = init_one_commit_repo(&repo);
        init_bare_remote(&remote);

        run_git_sync(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git_sync(&repo, &["switch", "-C", "feature/preexisting", &base]);
        run_git_sync(&repo, &["push", "-u", "origin", "feature/preexisting"]);
        fs::write(repo.join("preexisting.txt"), "local work before review\n")
            .expect("write preexisting local work");
        run_git_sync(&repo, &["add", "preexisting.txt"]);
        run_git_sync(
            &repo,
            &["commit", "-qm", "fix(cli): preexisting local work"],
        );

        let review_start_head = read_workspace_head(&repo);
        let original_head = capture_original_head(&repo);
        let merge_result = Ok(ReviewMergeOutcome::NothingToMerge);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("clean no-branch review should not push preexisting local commits");

        let remote_head = rev_parse_sync(&remote, "refs/heads/feature/preexisting");
        assert_eq!(
            remote_head,
            base,
            "remote branch should stay at the pre-review upstream commit; {}",
            log_failure_hint(&log_path)
        );
    }

    #[tokio::test]
    async fn push_policy_pushes_after_auto_merge_to_configured_upstream() {
        let temp = tempfile::tempdir().expect("temp dir");
        let repo = temp.path().join("repo");
        let remote = temp.path().join("remote.git");
        let base = init_one_commit_repo(&repo);
        let init_remote = std::process::Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&remote)
            .output()
            .expect("init bare remote");
        assert!(
            init_remote.status.success(),
            "git init --bare failed: {}",
            String::from_utf8_lossy(&init_remote.stderr)
        );

        run_git_sync(
            &repo,
            &["remote", "add", "origin", remote.to_str().unwrap()],
        );
        run_git_sync(&repo, &["switch", "-C", "feature/auto-push", &base]);
        run_git_sync(&repo, &["push", "-u", "origin", "feature/auto-push"]);
        let original_head = capture_original_head(&repo);

        create_reviewer_branch(
            &repo,
            &base,
            "ah-review-auto-push-r1",
            "push-fix.txt",
            "pushed\n",
        );
        run_git_sync(&repo, &["switch", "feature/auto-push"]);

        let targets = vec![ReviewMergeBranch {
            reviewer: "r1".to_string(),
            task_branch: "ah-review-auto-push-r1".to_string(),
        }];
        let outcome = merge_review_branches(
            &repo,
            "ah-review/run-AUTO-PUSH",
            &base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("coordinator merge must succeed");
        let merge_result = Ok(outcome);

        apply_review_completion_policy(
            &repo,
            &merge_result,
            original_head.as_ref(),
            None,
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("push policy must push to the configured upstream");

        let local_head = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "feature/auto-push"])
            .output()
            .expect("local rev-parse");
        assert!(local_head.status.success());
        let remote_head = std::process::Command::new("git")
            .arg("-C")
            .arg(&remote)
            .args(["rev-parse", "refs/heads/feature/auto-push"])
            .output()
            .expect("remote rev-parse");
        assert!(remote_head.status.success());
        assert_eq!(
            String::from_utf8_lossy(&local_head.stdout).trim(),
            String::from_utf8_lossy(&remote_head.stdout).trim(),
            "remote branch should match local auto-merged branch"
        );
    }

    // =========================================================================
    // Submodule publication guard: a reviewer that runs in a VM/devcontainer can
    // bump a superproject gitlink to a submodule commit that exists only inside
    // its own workspace. Merging or pushing that pointer breaks
    // `git submodule update` for every consumer and loses the reviewer's real
    // fix. These fixtures build a real superproject + submodule pair with a bare
    // submodule remote, so "reachable from a remote-tracking ref" is exercised
    // for real rather than simulated.
    // =========================================================================

    struct SubmoduleGitlinkFixture {
        /// Kept alive so the fixture's directories outlive the test body.
        _temp: tempfile::TempDir,
        /// Superproject working copy (the coordinator's repo root).
        repo: PathBuf,
        /// The submodule clone checked out inside the superproject.
        submodule: PathBuf,
        /// Bare remote backing the submodule.
        submodule_remote: PathBuf,
        /// Bare remote backing the superproject (push-path tests).
        superproject_remote: PathBuf,
        /// Superproject commit every reviewer branch starts from.
        base: String,
    }

    /// Build a superproject whose `sub` directory is a real submodule with its
    /// own bare remote. The submodule's initial commit is pushed and fetched
    /// back, so `refs/remotes/origin/main` genuinely contains it.
    ///
    /// The gitlink is recorded with `git update-index --cacheinfo` rather than
    /// `git submodule add` so the fixture does not depend on
    /// `protocol.file.allow`, which modern git refuses for `file://` submodules.
    fn init_superproject_with_submodule() -> SubmoduleGitlinkFixture {
        let temp = tempfile::tempdir().expect("temp dir");
        let root = temp.path().to_path_buf();
        let submodule_remote = root.join("sub-remote.git");
        let superproject_remote = root.join("super-remote.git");
        init_bare_remote(&submodule_remote);
        init_bare_remote(&superproject_remote);

        let repo = root.join("repo");
        init_one_commit_repo(&repo);

        let submodule = repo.join("sub");
        fs::create_dir_all(&submodule).expect("submodule dir");
        run_git_sync(&submodule, &["init", "-q", "-b", "main"]);
        run_git_sync(
            &submodule,
            &["config", "user.email", "submodule@example.invalid"],
        );
        run_git_sync(&submodule, &["config", "user.name", "Submodule Author"]);
        fs::write(submodule.join("sub.txt"), "submodule base\n").expect("write submodule base");
        run_git_sync(&submodule, &["add", "sub.txt"]);
        run_git_sync(&submodule, &["commit", "-qm", "submodule base"]);
        run_git_sync(
            &submodule,
            &[
                "remote",
                "add",
                "origin",
                submodule_remote.to_str().expect("submodule remote path"),
            ],
        );
        run_git_sync(&submodule, &["push", "-q", "-u", "origin", "main"]);
        run_git_sync(&submodule, &["fetch", "-q", "origin"]);
        let published_sub_sha = rev_parse_sync(&submodule, "HEAD");

        fs::write(
            repo.join(".gitmodules"),
            format!(
                "[submodule \"sub\"]\n\tpath = sub\n\turl = {}\n",
                submodule_remote.display()
            ),
        )
        .expect("write .gitmodules");
        run_git_sync(&repo, &["add", ".gitmodules"]);
        record_gitlink(&repo, &published_sub_sha);
        run_git_sync(&repo, &["commit", "-qm", "add sub submodule"]);
        let base = rev_parse_sync(&repo, "HEAD");
        run_git_sync(
            &repo,
            &[
                "remote",
                "add",
                "origin",
                superproject_remote.to_str().expect("superproject remote path"),
            ],
        );
        run_git_sync(&repo, &["push", "-q", "-u", "origin", "main"]);

        SubmoduleGitlinkFixture {
            _temp: temp,
            repo,
            submodule,
            submodule_remote,
            superproject_remote,
            base,
        }
    }

    /// Stage the superproject gitlink for `sub` at `sub_sha`. git deliberately
    /// does not require the object to exist locally — that is precisely the hole
    /// the guard closes.
    fn record_gitlink(repo: &Path, sub_sha: &str) {
        run_git_sync(
            repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_sha},sub"),
            ],
        );
    }

    /// Commit inside the submodule clone without pushing: the resulting commit
    /// exists only on this machine.
    fn commit_in_submodule(submodule: &Path, file: &str, body: &str) -> String {
        fs::write(submodule.join(file), body).expect("write submodule file");
        run_git_sync(submodule, &["add", file]);
        run_git_sync(
            submodule,
            &["commit", "-qm", &format!("submodule: edit {file}")],
        );
        rev_parse_sync(submodule, "HEAD")
    }

    /// Create a reviewer branch whose only change is a gitlink bump to
    /// `sub_sha`, then park the superproject back on `main`.
    fn create_gitlink_bump_branch(
        repo: &Path,
        base: &str,
        branch: &str,
        reviewer: &str,
        sub_sha: &str,
    ) {
        run_git_sync(repo, &["switch", "-q", "-C", branch, base]);
        record_gitlink(repo, sub_sha);
        run_git_sync(
            repo,
            &[
                "commit",
                "-qm",
                &format!("review({reviewer}): bump sub gitlink"),
            ],
        );
        run_git_sync(repo, &["switch", "-q", "main"]);
    }

    fn branch_exists(repo: &Path, branch: &str) -> bool {
        std::process::Command::new("git")
            .arg("-C")
            .arg(repo)
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .output()
            .expect("rev-parse --verify")
            .status
            .success()
    }

    #[tokio::test]
    async fn coordinator_merge_refuses_unpublished_submodule_gitlink() {
        let log_path = write_test_log(
            "coordinator-merge-unpublished-submodule-gitlink",
            "verifies the coordinator refuses to merge a reviewer branch whose gitlink bump \
             targets a submodule commit that no remote-tracking ref contains\n",
        );
        let fixture = init_superproject_with_submodule();
        // The reviewer's submodule fix exists only in this clone.
        let local_only_sha = commit_in_submodule(&fixture.submodule, "fix.txt", "vm-only fix\n");
        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-idioms-1",
            "idioms",
            &local_only_sha,
        );

        let targets = vec![ReviewMergeBranch {
            reviewer: "idioms".to_string(),
            task_branch: "ah-review-idioms-1".to_string(),
        }];
        let error = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-LOCAL",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect_err("coordinator merge must refuse an unpublished gitlink bump");
        let message = format!("{error:#}");

        let hint = log_failure_hint(&log_path);
        assert!(
            message.contains("refusing the coordinator merge"),
            "refusal must be explicit; got: {message}; {hint}"
        );
        assert!(
            message.contains("reviewer idioms (branch ah-review-idioms-1)"),
            "refusal must name the reviewer and its branch; got: {message}; {hint}"
        );
        assert!(
            message.contains(&format!("submodule sub -> {local_only_sha}")),
            "refusal must name the submodule and the sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("not reachable from any remote-tracking ref"),
            "refusal must state why the commit is unpublished; got: {message}; {hint}"
        );
        assert!(
            message.contains("push <remote> <sha>:refs/heads/<branch>")
                && message.contains("dropping the gitlink change"),
            "refusal must tell the operator what to do; got: {message}; {hint}"
        );

        assert_eq!(
            current_branch_name(&fixture.repo).expect("current branch"),
            "main",
            "the invoking checkout must be untouched; {hint}"
        );
        assert_eq!(
            rev_parse_sync(&fixture.repo, "main"),
            fixture.base,
            "the invoking branch must not advance on a refusal; {hint}"
        );
        assert!(
            !branch_exists(&fixture.repo, "ah-review/run-GITLINK-LOCAL"),
            "no coordinator branch may be created on a refusal; {hint}"
        );
        assert!(
            !coordinator_worktree_path(&fixture.repo, "ah-review/run-GITLINK-LOCAL").exists(),
            "no coordinator worktree may be created on a refusal; {hint}"
        );
        assert!(
            branch_exists(&fixture.repo, "ah-review-idioms-1"),
            "the reviewer branch must survive so the operator can publish and retry; {hint}"
        );
    }

    #[tokio::test]
    async fn coordinator_merge_refuses_missing_submodule_gitlink_object() {
        let log_path = write_test_log(
            "coordinator-merge-missing-submodule-gitlink-object",
            "verifies the coordinator refuses a gitlink bump whose submodule commit object is \
             absent from the superproject's submodule clone (the reviewer workspace is gone)\n",
        );
        let fixture = init_superproject_with_submodule();

        // Simulate the reviewer's VM: a separate clone of the submodule, whose
        // commit is discarded together with the workspace.
        let vm_clone = fixture.repo.parent().expect("repo parent").join("reviewer-vm-sub");
        let clone = std::process::Command::new("git")
            .args(["clone", "-q"])
            .arg(&fixture.submodule_remote)
            .arg(&vm_clone)
            .output()
            .expect("clone submodule remote");
        assert!(
            clone.status.success(),
            "clone failed: {}; {}",
            String::from_utf8_lossy(&clone.stderr),
            log_failure_hint(&log_path)
        );
        run_git_sync(&vm_clone, &["config", "user.email", "vm@example.invalid"]);
        run_git_sync(&vm_clone, &["config", "user.name", "VM Reviewer"]);
        let vanished_sha = commit_in_submodule(&vm_clone, "vm.txt", "fix made inside the VM\n");
        fs::remove_dir_all(&vm_clone).expect("discard the reviewer VM clone");

        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-test-integrity-2",
            "test-integrity",
            &vanished_sha,
        );

        let targets = vec![ReviewMergeBranch {
            reviewer: "test-integrity".to_string(),
            task_branch: "ah-review-test-integrity-2".to_string(),
        }];
        let error = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-MISSING",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect_err("coordinator merge must refuse a gitlink whose object is missing");
        let message = format!("{error:#}");
        let hint = log_failure_hint(&log_path);

        assert!(
            message.contains("refusing the coordinator merge")
                && message.contains("reviewer test-integrity (branch ah-review-test-integrity-2)")
                && message.contains(&format!("submodule sub -> {vanished_sha}")),
            "refusal must name the reviewer, submodule and sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("does not exist in the submodule clone"),
            "refusal must distinguish a missing object from an unpushed one; got: {message}; {hint}"
        );
        assert_eq!(
            rev_parse_sync(&fixture.repo, "main"),
            fixture.base,
            "the invoking branch must not advance on a refusal; {hint}"
        );
        assert!(
            !branch_exists(&fixture.repo, "ah-review/run-GITLINK-MISSING"),
            "no coordinator branch may be created on a refusal; {hint}"
        );
    }

    #[tokio::test]
    async fn coordinator_merge_refuses_submodule_gitlink_without_initialized_clone() {
        let log_path = write_test_log(
            "coordinator-merge-uninitialized-submodule-gitlink",
            "verifies the guard fails closed when the submodule is only an empty placeholder \
             directory, where `git -C <sub>` would otherwise resolve to the superproject\n",
        );
        let fixture = init_superproject_with_submodule();
        let local_only_sha = commit_in_submodule(&fixture.submodule, "fix.txt", "vm-only fix\n");
        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-idioms-5",
            "idioms",
            &local_only_sha,
        );
        // Leave the placeholder directory behind, as an uninitialized submodule
        // does: `git -C sub rev-parse --git-dir` then answers for the
        // superproject instead of failing.
        fs::remove_dir_all(&fixture.submodule).expect("remove submodule clone");
        fs::create_dir_all(&fixture.submodule).expect("recreate placeholder dir");

        let targets = vec![ReviewMergeBranch {
            reviewer: "idioms".to_string(),
            task_branch: "ah-review-idioms-5".to_string(),
        }];
        let error = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-UNINITIALIZED",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect_err("an unverifiable gitlink must refuse rather than merge");
        let message = format!("{error:#}");
        let hint = log_failure_hint(&log_path);

        assert!(
            message.contains("refusing the coordinator merge")
                && message.contains(&format!("submodule sub -> {local_only_sha}")),
            "refusal must name the submodule and the sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("not an initialized submodule clone"),
            "refusal must say the submodule could not be inspected; got: {message}; {hint}"
        );
        assert!(
            !branch_exists(&fixture.repo, "ah-review/run-GITLINK-UNINITIALIZED"),
            "no coordinator branch may be created on a refusal; {hint}"
        );
    }

    #[tokio::test]
    async fn coordinator_merge_accepts_published_submodule_gitlink() {
        let log_path = write_test_log(
            "coordinator-merge-published-submodule-gitlink",
            "verifies a gitlink bump whose submodule commit is on a remote-tracking ref merges \
             normally (control against over-refusal)\n",
        );
        let fixture = init_superproject_with_submodule();
        let published_sha = commit_in_submodule(&fixture.submodule, "shared.txt", "shared fix\n");
        // Publish the submodule commit exactly as the operator would, then fetch
        // so the superproject's submodule clone has a remote-tracking ref for it.
        run_git_sync(
            &fixture.submodule,
            &["push", "-q", "origin", "HEAD:refs/heads/main"],
        );
        run_git_sync(&fixture.submodule, &["fetch", "-q", "origin"]);
        create_gitlink_bump_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-idioms-3",
            "idioms",
            &published_sha,
        );

        let targets = vec![ReviewMergeBranch {
            reviewer: "idioms".to_string(),
            task_branch: "ah-review-idioms-3".to_string(),
        }];
        let outcome = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-PUBLISHED",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("a published gitlink bump must merge");
        let hint = log_failure_hint(&log_path);

        assert!(
            matches!(outcome, ReviewMergeOutcome::Success { .. }),
            "expected a successful coordinator merge, got {outcome:?}; {hint}"
        );
        let merged_gitlink =
            read_submodule_sha(&fixture.repo, "ah-review/run-GITLINK-PUBLISHED", "sub")
                .expect("read coordinator gitlink")
                .expect("coordinator branch must record a gitlink");
        assert_eq!(
            merged_gitlink, published_sha,
            "the coordinator branch must carry the published submodule commit; {hint}"
        );
    }

    #[tokio::test]
    async fn coordinator_merge_accepts_reviewer_branch_without_submodule_gitlink_change() {
        let log_path = write_test_log(
            "coordinator-merge-no-submodule-gitlink-change",
            "over-refusal control: a reviewer branch that touches no gitlink merges even while \
             the submodule clone holds an unpublished commit\n",
        );
        let fixture = init_superproject_with_submodule();
        // An unpublished submodule commit exists, but no branch points at it.
        let unreferenced = commit_in_submodule(&fixture.submodule, "stray.txt", "unreferenced\n");
        create_reviewer_branch(
            &fixture.repo,
            &fixture.base,
            "ah-review-corner-cases-4",
            "superproject-fix.txt",
            "fix that stays in the superproject\n",
        );
        run_git_sync(&fixture.repo, &["switch", "-q", "main"]);

        let targets = vec![ReviewMergeBranch {
            reviewer: "corner-cases".to_string(),
            task_branch: "ah-review-corner-cases-4".to_string(),
        }];
        let outcome = merge_review_branches(
            &fixture.repo,
            "ah-review/run-GITLINK-UNTOUCHED",
            &fixture.base,
            &targets,
            CoordinatorBranchMode::AutoLanding,
            None,
        )
        .await
        .expect("a reviewer branch without a gitlink change must merge");
        let hint = log_failure_hint(&log_path);

        assert!(
            matches!(outcome, ReviewMergeOutcome::Success { .. }),
            "expected a successful coordinator merge, got {outcome:?}; {hint}"
        );
        let merged_gitlink =
            read_submodule_sha(&fixture.repo, "ah-review/run-GITLINK-UNTOUCHED", "sub")
                .expect("read coordinator gitlink")
                .expect("coordinator branch must record a gitlink");
        assert_ne!(
            merged_gitlink, unreferenced,
            "the untouched gitlink must stay at its base value; {hint}"
        );
        assert_eq!(
            merged_gitlink,
            read_submodule_sha(&fixture.repo, &fixture.base, "sub")
                .expect("read base gitlink")
                .expect("base must record a gitlink"),
            "the untouched gitlink must stay at its base value; {hint}"
        );
    }

    #[tokio::test]
    async fn push_policy_refuses_unpublished_submodule_gitlink() {
        let log_path = write_test_log(
            "push-policy-unpublished-submodule-gitlink",
            "verifies --push-policy on-pass refuses to publish a branch whose commits bump a \
             gitlink to a local-only submodule commit\n",
        );
        let fixture = init_superproject_with_submodule();
        let local_only_sha =
            commit_in_submodule(&fixture.submodule, "local.txt", "local-only fix\n");
        let review_start_head = read_workspace_head(&fixture.repo);

        // The bad gitlink is already committed on the invoking branch (e.g. it
        // arrived through a manual merge), so only the push guard can stop it.
        record_gitlink(&fixture.repo, &local_only_sha);
        run_git_sync(
            &fixture.repo,
            &["commit", "-qm", "review(idioms): bump sub gitlink"],
        );
        let local_head = rev_parse_sync(&fixture.repo, "main");
        let original_head = capture_original_head(&fixture.repo);

        let error = apply_review_completion_policy(
            &fixture.repo,
            &Ok(ReviewMergeOutcome::NothingToMerge),
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect_err("push policy must refuse an unpublished gitlink");
        let message = format!("{error:#}");
        let hint = log_failure_hint(&log_path);

        assert!(
            message.contains("refusing to push"),
            "refusal must be explicit; got: {message}; {hint}"
        );
        assert!(
            message.contains(&format!("commit {local_head}")),
            "refusal must name the commit carrying the bump; got: {message}; {hint}"
        );
        assert!(
            message.contains(&format!("submodule sub -> {local_only_sha}")),
            "refusal must name the submodule and the sha; got: {message}; {hint}"
        );
        assert!(
            message.contains("not reachable from any remote-tracking ref"),
            "refusal must state why the commit is unpublished; got: {message}; {hint}"
        );

        let remote_head = rev_parse_sync(&fixture.superproject_remote, "refs/heads/main");
        assert_eq!(
            remote_head, fixture.base,
            "nothing may reach the remote when the gitlink is unpublished; {hint}"
        );
    }

    #[tokio::test]
    async fn push_policy_pushes_published_submodule_gitlink() {
        let log_path = write_test_log(
            "push-policy-published-submodule-gitlink",
            "over-refusal control for the push path: a gitlink bump whose submodule commit is on \
             a remote-tracking ref is pushed normally\n",
        );
        let fixture = init_superproject_with_submodule();
        let published_sha = commit_in_submodule(&fixture.submodule, "shared.txt", "shared fix\n");
        run_git_sync(
            &fixture.submodule,
            &["push", "-q", "origin", "HEAD:refs/heads/main"],
        );
        run_git_sync(&fixture.submodule, &["fetch", "-q", "origin"]);
        let review_start_head = read_workspace_head(&fixture.repo);

        record_gitlink(&fixture.repo, &published_sha);
        run_git_sync(
            &fixture.repo,
            &["commit", "-qm", "review(idioms): bump sub gitlink"],
        );
        let local_head = rev_parse_sync(&fixture.repo, "main");
        let original_head = capture_original_head(&fixture.repo);

        apply_review_completion_policy(
            &fixture.repo,
            &Ok(ReviewMergeOutcome::NothingToMerge),
            original_head.as_ref(),
            review_start_head.as_deref(),
            ReviewMergePolicy::OnPass,
            ReviewPushPolicy::OnPass,
        )
        .await
        .expect("a published gitlink bump must push");

        let hint = log_failure_hint(&log_path);
        let remote_head = rev_parse_sync(&fixture.superproject_remote, "refs/heads/main");
        assert_eq!(
            remote_head, local_head,
            "the published gitlink bump should reach the remote; {hint}"
        );
    }

    #[test]
    fn gitlink_raw_parser_reports_only_new_submodule_gitlink_targets() {
        let log_path = write_test_log(
            "gitlink-raw-parser-new-targets-only",
            "unit-covers the `--raw -z` parser: new and added gitlinks are reported, unchanged \
             pointers, deletions, and regular files are not\n",
        );
        let bumped = "1111111111111111111111111111111111111111";
        let added = "2222222222222222222222222222222222222222";
        let zero = "0".repeat(40);
        let raw = format!(
            ":160000 160000 {old} {bumped} M\0platform\0\
             :000000 160000 {zero} {added} A\0vendor/with space\0\
             :160000 160000 {added} {added} M\0agent-harbor-public\0\
             :160000 000000 {old} {zero} D\0removed-sub\0\
             :100644 100644 {old} {bumped} M\0src/lib.rs\0",
            old = "3333333333333333333333333333333333333333",
        );

        let bumps = parse_raw_gitlink_bumps(raw.as_bytes(), "diff --raw")
            .expect("parser must accept well-formed raw records");
        let hint = log_failure_hint(&log_path);
        assert_eq!(
            bumps,
            vec![
                GitlinkBump {
                    submodule_path: "platform".to_string(),
                    target_sha: bumped.to_string(),
                },
                GitlinkBump {
                    submodule_path: "vendor/with space".to_string(),
                    target_sha: added.to_string(),
                },
            ],
            "only newly recorded gitlink targets need a publication check; {hint}"
        );

        parse_raw_gitlink_bumps(b"platform\0", "diff --raw")
            .expect_err("a record that is not metadata must be rejected rather than ignored");
    }

    // =========================================================================
    // Multi-account fan-out across reviewers (SelectionStrategy::Auto)
    // =========================================================================

    fn make_active_account(name: &str) -> ah_credentials::Account {
        let mut account =
            ah_credentials::Account::new(name.to_string(), ah_credentials::AgentSoftware::Claude);
        account.status = ah_credentials::AccountStatus::Active;
        account
    }

    #[tokio::test]
    #[serial_test::serial(review_credential_env)]
    async fn review_credential_projection_is_minimal_private_and_ephemeral() {
        let log = write_test_log(
            "review-credential-projection",
            "verifies one-account staging, raw-byte preservation, private modes, manifest redaction, and drop cleanup\n",
        );
        let source_home = tempfile::tempdir().expect("source AH_HOME");
        let source_storage = source_home.path().join("credentials");
        let mut source_config = ah_credentials::CredentialsConfig::default()
            .with_base_config_dir(source_home.path().to_path_buf());
        source_config.storage_path = Some(source_storage);

        let mut selected = make_active_account("selected-review-account");
        selected.add_alias("selected-review-alias".to_string());
        let unrelated = make_active_account("unrelated-review-account");
        let mut registry = ah_credentials::types::AccountRegistry::new();
        registry.add_account(selected.clone());
        registry.add_account(unrelated.clone());
        ah_credentials::storage::save_registry(&source_config, &registry)
            .await
            .expect("save source registry");

        let selected_bytes = br#"{"claudeAiOauth":{"accessToken":"selected-secret-marker"}}"#;
        let unrelated_bytes = br#"{"claudeAiOauth":{"accessToken":"unrelated-secret-marker"}}"#;
        ah_credentials::storage::write_credential_file(
            &source_config,
            &selected.name,
            &selected.agent,
            selected.encrypted,
            selected_bytes,
        )
        .await
        .expect("write selected source credential");
        ah_credentials::storage::write_credential_file(
            &source_config,
            &unrelated.name,
            &unrelated.agent,
            unrelated.encrypted,
            unrelated_bytes,
        )
        .await
        .expect("write unrelated source credential");

        let private_daemon_home = tempfile::tempdir().expect("private daemon AH_HOME");
        let _ah_home = TestEnvVarGuard::set_path("AH_HOME", source_home.path());
        let _stale_override = TestEnvVarGuard::remove(CREDENTIALS_STORAGE_OVERRIDE_ENV);
        let args = common_args();
        let projection = prepare_review_credential_projection(
            ReviewSubjectKind::Codebase,
            &args,
            Some("selected-review-alias"),
        )
        .await
        .unwrap_or_else(|error| panic!("projection failed: {error:#}; {}", log_failure_hint(&log)))
        .expect("explicit account must produce a projection");

        let projection_root = projection._temp_dir.path().to_path_buf();
        let projected_config = ah_credentials::CredentialsConfig {
            storage_path: Some(projection.storage_path.clone()),
            ..ah_credentials::CredentialsConfig::default()
        };
        let projected_registry = ah_credentials::storage::load_registry(&projected_config)
            .await
            .expect("load projected registry");
        assert!(
            projected_registry.accounts == vec![selected.clone()],
            "projection must contain exactly the selected account and aliases; {}",
            log_failure_hint(&log)
        );

        let projected_selected_path = ah_credentials::storage::credential_file_path(
            &projected_config,
            &selected.name,
            &selected.agent,
            selected.encrypted,
        )
        .expect("projected selected path");
        let projected_unrelated_path = ah_credentials::storage::credential_file_path(
            &projected_config,
            &unrelated.name,
            &unrelated.agent,
            unrelated.encrypted,
        )
        .expect("projected unrelated path");
        let projected_bytes = fs::read(&projected_selected_path).expect("read projected bytes");
        assert!(
            projected_bytes == selected_bytes,
            "projection must preserve the selected credential bytes exactly; {}",
            log_failure_hint(&log)
        );
        assert!(
            !projected_unrelated_path.exists(),
            "projection must not expose unrelated credential material; {}",
            log_failure_hint(&log)
        );

        #[cfg(unix)]
        {
            assert_eq!(
                mode_bits(&projection_root),
                0o700,
                "{}",
                log_failure_hint(&log)
            );
            assert_eq!(
                mode_bits(&projection.storage_path),
                0o700,
                "{}",
                log_failure_hint(&log)
            );
            assert_eq!(
                mode_bits(&projected_config.accounts_file().expect("accounts path")),
                0o600,
                "{}",
                log_failure_hint(&log)
            );
            assert_eq!(
                mode_bits(&projected_selected_path),
                0o600,
                "{}",
                log_failure_hint(&log)
            );
        }

        let mut recording_env = review_recording_daemon_reviewer_env(private_daemon_home.path());
        projection.append_to_env(&mut recording_env);
        let shell_prelude = review_shell_env_prelude(AgentSoftware::Claude, &recording_env)
            .expect("credential projection environment should render");
        assert!(
            shell_prelude.contains(CREDENTIALS_STORAGE_OVERRIDE_ENV)
                && !shell_prelude.contains("selected-secret-marker")
                && !shell_prelude.contains("unrelated-secret-marker"),
            "review command environment may contain only the projection path, never credential bytes; {}",
            log_failure_hint(&log)
        );

        let projected_storage_display = projection.storage_path.display().to_string();
        let mut projected_child = Command::new("sh");
        projected_child.args([
            "-c",
            "printf '%s' \"${_AH_INTERNAL_CREDENTIALS_STORAGE_PATH:-}\"",
        ]);
        projected_child.env(
            CREDENTIALS_STORAGE_OVERRIDE_ENV,
            "/tmp/stale-review-credentials",
        );
        apply_review_recording_daemon_reviewer_env(
            &mut projected_child,
            AgentSoftware::Claude,
            &recording_env,
        );
        let projected_output =
            projected_child.output().await.expect("run projected reviewer child");
        assert!(
            projected_output.status.success(),
            "projected reviewer child must succeed; {}",
            log_failure_hint(&log)
        );
        assert_eq!(
            String::from_utf8(projected_output.stdout).expect("projected child stdout"),
            projected_storage_display,
            "the explicit projection must replace a stale inherited override; {}",
            log_failure_hint(&log)
        );
        let projected_stderr =
            String::from_utf8(projected_output.stderr).expect("projected child stderr");
        assert!(
            !projected_stderr.contains("selected-secret-marker")
                && !projected_stderr.contains("unrelated-secret-marker"),
            "credential bytes must not reach reviewer stderr; {}",
            log_failure_hint(&log)
        );

        let mut unprojected_child = Command::new("sh");
        unprojected_child.args([
            "-c",
            "printf '%s' \"${_AH_INTERNAL_CREDENTIALS_STORAGE_PATH:-}\"",
        ]);
        unprojected_child.env(
            CREDENTIALS_STORAGE_OVERRIDE_ENV,
            "/tmp/stale-review-credentials",
        );
        apply_review_recording_daemon_reviewer_env(
            &mut unprojected_child,
            AgentSoftware::Claude,
            &review_recording_daemon_reviewer_env(private_daemon_home.path()),
        );
        let unprojected_output =
            unprojected_child.output().await.expect("run unprojected reviewer child");
        assert!(
            unprojected_output.status.success(),
            "unprojected reviewer child must succeed; {}",
            log_failure_hint(&log)
        );
        assert!(
            unprojected_output.stdout.is_empty(),
            "a stale inherited projection must be absent when no account was selected; {}",
            log_failure_hint(&log)
        );
        assert!(
            unprojected_output.stderr.is_empty(),
            "credential scrubbing must not emit data on stderr; {}",
            log_failure_hint(&log)
        );

        let run_dir = tempfile::tempdir().expect("manifest run dir");
        let plan = ParallelReviewerRun {
            reviewer: "security-auth".to_string(),
            workspace: PreparedReviewWorkspace {
                exec_path: run_dir.path().join("workspace"),
                cleanup_token: None,
                working_copy: "isolated".to_string(),
                provider: "remote-vm".to_string(),
                task_branch: None,
                base_commit: None,
            },
            prompt_file: run_dir.path().join("security-auth.prompt.md"),
            archived_prompt_file: run_dir.path().join("prompts/security-auth.prompt.md"),
            output_file: run_dir.path().join("security-auth.json"),
            archived_output_file: run_dir.path().join("reports/security-auth.json"),
            remote_patch_file: None,
            status_file: run_dir.path().join("security-auth.status"),
            agent: AgentSoftware::Claude,
            args: vec!["claude".to_string(), "--account".to_string(), selected.name],
            command: shell_prelude,
            recording_env,
            _credential_projection: Some(projection),
        };
        let rendered_args = plan.args.join("\0");
        assert!(
            !rendered_args.contains("selected-secret-marker")
                && !rendered_args.contains("unrelated-secret-marker"),
            "credential bytes must remain absent from launcher arguments; {}",
            log_failure_hint(&log)
        );
        write_parallel_manifest(run_dir.path(), std::slice::from_ref(&plan), LoopMode::Rigid)
            .expect("write projection-safe manifest");
        let manifest = fs::read_to_string(run_dir.path().join("parallel-reviewers.json"))
            .expect("read manifest");
        assert!(
            !manifest.contains(&projection_root.display().to_string())
                && !manifest.contains("selected-secret-marker")
                && !manifest.contains("unrelated-secret-marker"),
            "credential projection details must remain absent from public review artifacts; {}",
            log_failure_hint(&log)
        );

        let log_contents = fs::read_to_string(&log).expect("read projection test log");
        assert!(
            !log_contents.contains("selected-secret-marker")
                && !log_contents.contains("unrelated-secret-marker"),
            "credential bytes must remain absent from runtime logs; {}",
            log_failure_hint(&log)
        );

        drop(plan);
        assert!(
            !projection_root.exists(),
            "dropping the reviewer plan must remove its credential projection even when workspaces could be retained; {}",
            log_failure_hint(&log)
        );
    }

    fn fan_out_now() -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339("2026-06-01T12:00:00Z").unwrap().into()
    }

    #[test]
    fn codebase_default_account_strategy_is_auto_without_override() {
        let args = common_args();
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Codebase,
                &args,
                ah_credentials::SelectionStrategy::Default,
            ),
            ah_credentials::SelectionStrategy::Auto
        );
    }

    #[test]
    fn changes_default_account_strategy_stays_default_without_override() {
        let args = common_args();
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Changes,
                &args,
                ah_credentials::SelectionStrategy::Default,
            ),
            ah_credentials::SelectionStrategy::Default
        );
    }

    #[test]
    fn explicit_account_strategy_override_wins_for_codebase() {
        let mut args = common_args();
        args.accounts_strategy = Some(ah_credentials::SelectionStrategy::Default);
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Codebase,
                &args,
                ah_credentials::SelectionStrategy::Auto,
            ),
            ah_credentials::SelectionStrategy::Default
        );
    }

    #[test]
    fn configured_non_default_strategy_wins_for_codebase() {
        let args = common_args();
        assert_eq!(
            effective_review_account_strategy(
                ReviewSubjectKind::Codebase,
                &args,
                ah_credentials::SelectionStrategy::RoundRobin,
            ),
            ah_credentials::SelectionStrategy::RoundRobin
        );
    }

    #[test]
    fn fan_out_returns_all_none_when_fewer_than_two_active_accounts() {
        let reviewers = vec!["r1".to_string(), "r2".to_string(), "r3".to_string()];
        let weights = ah_credentials::PolicyWeights::default();
        let rotation = ah_credentials::RotationState::new();

        // Empty registry → all None (per-launcher path handles single-account).
        let result = fan_out_accounts_via_policy(
            &ah_credentials::AgentSoftware::Claude,
            &reviewers,
            &[],
            &rotation,
            &weights,
            fan_out_now(),
        );
        assert_eq!(result, vec![None, None, None]);

        // Single account → still all None (the per-launcher OnlyAccount
        // fast path will pick it).
        let one = vec![make_active_account("solo")];
        let result = fan_out_accounts_via_policy(
            &ah_credentials::AgentSoftware::Claude,
            &reviewers,
            &one,
            &rotation,
            &weights,
            fan_out_now(),
        );
        assert_eq!(result, vec![None, None, None]);
    }

    #[test]
    fn fan_out_distributes_six_reviewers_across_three_accounts_two_each() {
        let reviewers: Vec<String> = (0..6).map(|i| format!("reviewer-{i}")).collect();
        let accounts = vec![
            make_active_account("a"),
            make_active_account("b"),
            make_active_account("c"),
        ];
        let weights = ah_credentials::PolicyWeights::default();
        let rotation = ah_credentials::RotationState::new();
        let result = fan_out_accounts_via_policy(
            &ah_credentials::AgentSoftware::Claude,
            &reviewers,
            &accounts,
            &rotation,
            &weights,
            fan_out_now(),
        );
        assert_eq!(result.len(), 6);
        // Each named account should receive exactly two slots (cap=2 by
        // default, three accounts, six slots → 2-2-2).
        let mut counts: std::collections::HashMap<&str, u32> = std::collections::HashMap::new();
        for entry in &result {
            let name = entry.as_deref().expect("every slot must be assigned in 6/3 case");
            *counts.entry(name).or_insert(0) += 1;
        }
        assert_eq!(counts.get("a"), Some(&2), "{counts:?}");
        assert_eq!(counts.get("b"), Some(&2), "{counts:?}");
        assert_eq!(counts.get("c"), Some(&2), "{counts:?}");
    }

    #[test]
    fn fan_out_caps_assignment_when_slots_exceed_capacity() {
        // 8 reviewers, 2 accounts at cap=2 → only 4 assignments; the
        // remaining 4 slots are None so the per-launcher path will
        // surface "no eligible account" for them.
        let reviewers: Vec<String> = (0..8).map(|i| format!("reviewer-{i}")).collect();
        let accounts = vec![make_active_account("a"), make_active_account("b")];
        let weights = ah_credentials::PolicyWeights::default();
        let rotation = ah_credentials::RotationState::new();
        let result = fan_out_accounts_via_policy(
            &ah_credentials::AgentSoftware::Claude,
            &reviewers,
            &accounts,
            &rotation,
            &weights,
            fan_out_now(),
        );
        assert_eq!(result.len(), 8);
        let assigned = result.iter().filter(|x| x.is_some()).count();
        assert_eq!(assigned, 4, "max 2 accounts * cap 2 = 4 assignments");
        let unassigned = result.iter().filter(|x| x.is_none()).count();
        assert_eq!(unassigned, 4);
    }

    #[test]
    fn build_launcher_args_with_account_override_wins_over_common_account() {
        // common.account = "pinned" but reviewer slot got "from-policy".
        // The override must win so the multi-slot fan-out actually
        // controls which account each reviewer launches with.
        let mut args = common_args();
        args.account = Some("pinned".to_string());
        let prompt_file = Path::new("/tmp/p.md");
        let repo_root = Path::new("/tmp/repo");
        let command_args = build_launcher_args_with_account(
            &args,
            prompt_file,
            repo_root,
            WorkingCopyMode::InPlace,
            &[],
            Some("from-policy"),
        )
        .expect("args");
        assert!(
            command_args.windows(2).any(|w| w == ["--account", "from-policy"]),
            "override must win: {command_args:?}"
        );
        assert!(
            !command_args.windows(2).any(|w| w == ["--account", "pinned"]),
            "common.account must be replaced by the override: {command_args:?}"
        );
    }

    #[test]
    fn build_launcher_args_with_account_falls_back_to_common_account() {
        // No per-reviewer override → use common.account (back-compat).
        let mut args = common_args();
        args.account = Some("only-one".to_string());
        let command_args = build_launcher_args_with_account(
            &args,
            Path::new("/tmp/p.md"),
            Path::new("/tmp/repo"),
            WorkingCopyMode::InPlace,
            &[],
            None,
        )
        .expect("args");
        assert!(
            command_args.windows(2).any(|w| w == ["--account", "only-one"]),
            "fallback to common.account must work: {command_args:?}"
        );
    }

    #[test]
    fn build_launcher_args_with_no_account_anywhere_omits_the_flag() {
        let args = common_args();
        // common_args() default has account: None
        let command_args = build_launcher_args_with_account(
            &args,
            Path::new("/tmp/p.md"),
            Path::new("/tmp/repo"),
            WorkingCopyMode::InPlace,
            &[],
            None,
        )
        .expect("args");
        assert!(
            !command_args.iter().any(|a| a == "--account"),
            "no account anywhere → no --account flag: {command_args:?}"
        );
    }

    #[test]
    fn build_launcher_args_forwards_collected_output_files() {
        let args = common_args();
        let output_file = PathBuf::from("target/ah-review/run/ah-review-security.json");
        let command_args = build_launcher_args_with_account(
            &args,
            Path::new("/tmp/p.md"),
            Path::new("/tmp/repo"),
            WorkingCopyMode::InPlace,
            std::slice::from_ref(&output_file),
            None,
        )
        .expect("args");

        assert!(
            command_args.windows(2).any(|w| {
                w == [
                    "--collect-output-file",
                    "target/ah-review/run/ah-review-security.json",
                ]
            }),
            "remote review report collection flag missing: {command_args:?}"
        );
    }

    // -----------------------------------------------------------------------
    // M7: a run tells the truth about its own outcome, including its retries
    // -----------------------------------------------------------------------

    /// The outcome derivation reads the **whole phase set**, so a phase that has
    /// not resolved makes the run non-terminal and a phase that errored makes it
    /// failed — whichever phase it is.
    ///
    /// ## What this is defending against, and why it is asserted over the set
    ///
    /// The measured defect
    /// (`milestones/2026-10-01-agentic-ux-improvements.milestones.org` M7,
    /// "Status inversion") is that a supervising agent read its run as finished
    /// while `--loop smart` was resolving a reviewer conflict, so "the report of
    /// 'finished' was wrong by the length of the resolution". The shape of that
    /// bug is a phase being **terminal by omission**: the run's state was
    /// derived from the parts someone had written a boolean for
    /// (`review_run_owned_steps`'s three), and the parts nobody had written one
    /// for were silently treated as done.
    ///
    /// So this asserts over `ReviewPhase::all()` rather than naming the
    /// conflict resolution: the property is "no phase is terminal by omission",
    /// and a cell that checked only the merge would pass for a seventh phase
    /// added next year. The exhaustive `match` below is the other half — a
    /// variant added to the enum without being added to `all()` stops this test
    /// compiling.
    ///
    /// @tag review
    /// @tag ah-cli
    /// @tag unit
    #[test]
    fn test_the_run_outcome_is_derived_from_every_phase_not_the_reviewer_phase() {
        // The phase set is complete and its indices are its positions, which is
        // what makes the ledger's array and `all()` the same vocabulary.
        assert_eq!(ReviewPhase::all().len(), ReviewPhase::COUNT);
        for (position, phase) in ReviewPhase::all().into_iter().enumerate() {
            assert_eq!(
                phase.index(),
                position,
                "{phase:?} must index its own slot, or the ledger reads another phase's state"
            );
            // Exhaustive on purpose: adding a variant without adding it to
            // `all()` fails to compile here rather than silently reducing the
            // set this test covers.
            match phase {
                ReviewPhase::Reviewers
                | ReviewPhase::Collection
                | ReviewPhase::Merge
                | ReviewPhase::PostCompletion
                | ReviewPhase::Archive
                | ReviewPhase::Disposition => {}
            }
            assert!(
                !phase.description().is_empty(),
                "{phase:?} must have something to tell a reader while it is live"
            );
        }

        // A run that has resolved nothing is not finished and has no outcome.
        // `None` rather than `Succeeded`: "how did this end" has no answer yet,
        // and answering it with a verdict is the inversion in one function.
        let fresh = ReviewRunProgress::new();
        assert!(
            !fresh.is_complete(),
            "a run that has done nothing is not finished"
        );
        assert_eq!(fresh.outcome(), None);
        assert_eq!(fresh.live_phase(), Some(ReviewPhase::Reviewers));
        assert_eq!(fresh.pending_phases().len(), ReviewPhase::COUNT);

        // ONE pending phase, in turn, over the whole set: the run is still not
        // finished, and it is that phase a reader is told about. This is the
        // cell that fails if a phase is terminal by omission.
        for pending in ReviewPhase::all() {
            let mut progress = ReviewRunProgress::new();
            for phase in ReviewPhase::all() {
                if phase != pending {
                    progress.resolve(phase, ReviewPhaseState::Succeeded);
                }
            }
            assert!(
                !progress.is_complete(),
                "{pending:?} is pending, so the run is not finished — which is what makes \
                 'reviewers done, resolving conflicts' different from 'finished'"
            );
            assert_eq!(
                progress.outcome(),
                None,
                "{pending:?} is pending, so the run has no outcome to publish"
            );
            assert_eq!(
                progress.live_phase(),
                Some(pending),
                "the phase a reader is told about is the one that has not resolved"
            );
            assert_eq!(progress.pending_phases(), vec![pending.as_str()]);
        }

        // ONE failed phase, in turn, over the whole set: the run IS finished
        // and it FAILED. An erroring phase fails the run whichever phase it is,
        // which is the half of the filed defect where a run errored and
        // published `succeeded`.
        for failing in ReviewPhase::all() {
            let mut progress = ReviewRunProgress::new();
            for phase in ReviewPhase::all() {
                progress.resolve(
                    phase,
                    if phase == failing {
                        ReviewPhaseState::Failed
                    } else {
                        ReviewPhaseState::Succeeded
                    },
                );
            }
            assert!(
                progress.is_complete(),
                "every phase resolved, so the run is finished"
            );
            assert_eq!(
                progress.outcome(),
                Some(TerminalOutcome::Failed),
                "{failing:?} failed, so the run failed"
            );
        }

        // And the premise of the two loops above: with every phase succeeded
        // the run is finished and succeeded, so neither loop's conclusion is
        // something that holds vacuously.
        let mut every_phase_succeeded = ReviewRunProgress::new();
        for phase in ReviewPhase::all() {
            every_phase_succeeded.resolve(phase, ReviewPhaseState::Succeeded);
        }
        assert!(every_phase_succeeded.is_complete());
        assert_eq!(
            every_phase_succeeded.outcome(),
            Some(TerminalOutcome::Succeeded)
        );
        assert_eq!(every_phase_succeeded.live_phase(), None);

        // The reviewer phase is the one phase whose failure the workers'
        // verdicts may already carry, and the steps it contributes say so.
        // Without `unexplained`, a reviewer that failed is reported once (in
        // the tally) rather than twice; with it, the phase earns a step, which
        // is the clause that makes the filed defect's run read `failed`.
        let mut reviewers_failed = ReviewRunProgress::new();
        for phase in ReviewPhase::all() {
            reviewers_failed.resolve(
                phase,
                if phase == ReviewPhase::Reviewers {
                    ReviewPhaseState::Failed
                } else {
                    ReviewPhaseState::Succeeded
                },
            );
        }
        let explained = reviewers_failed.run_steps(false);
        assert!(
            !explained.iter().any(|step| step.name == REVIEW_STEP_REVIEWERS),
            "a reviewer failure the tally already states earns no second line: {explained:?}"
        );
        let unexplained = reviewers_failed.run_steps(true);
        let reviewer_step = unexplained
            .iter()
            .find(|step| step.name == REVIEW_STEP_REVIEWERS)
            .expect("a reviewer phase that failed with every verdict passing is a run step");
        assert_eq!(reviewer_step.outcome, TerminalOutcome::Failed);
        // Folded onto a roll-up in which every worker passed, the step is what
        // turns the published outcome from `succeeded` into `failed` — the
        // filed defect, in the one function that decides it.
        let published = FinishedRun::fan_out(
            "m7-run",
            "review",
            "reviewers",
            vec![
                WorkerVerdict::new("security", TerminalOutcome::Succeeded),
                WorkerVerdict::new("idioms", TerminalOutcome::Succeeded),
            ],
            Duration::from_secs(8460),
        );
        assert_eq!(
            published.outcome,
            TerminalOutcome::Succeeded,
            "the premise: rolled up from verdicts alone, this run reads succeeded"
        );
        assert_eq!(
            published.clone().with_run_steps(unexplained.clone()).outcome,
            TerminalOutcome::Failed,
            "and with the reviewer phase folded in it reads failed, which is what the exit \
             status already said"
        );
        assert_eq!(
            published.with_run_steps(explained).outcome,
            TerminalOutcome::Succeeded,
            "while a reviewer failure the verdicts explain does not fail a run whose \
             verdicts all passed — there is no such run, and inventing one would make \
             every ordinary failure report a phantom phase"
        );

        // A pending phase contributes NO step, rather than a cancelled one: it
        // did not happen *yet*, and `cancelled` would claim it was abandoned.
        // The non-terminality is carried by `outcome()` answering `None`.
        let mut mid_run = ReviewRunProgress::new();
        mid_run.resolve(ReviewPhase::Reviewers, ReviewPhaseState::Succeeded);
        mid_run.resolve(ReviewPhase::Collection, ReviewPhaseState::Succeeded);
        let mid_steps = mid_run.run_steps(false);
        assert_eq!(
            mid_steps.iter().map(|step| step.name.as_str()).collect::<Vec<_>>(),
            vec![REVIEW_STEP_COLLECTION],
            "only the phases that resolved, and not the reviewer phase the tally covers: \
             {mid_steps:?}"
        );

        // The disposition is the last phase, and its three answers are three
        // different facts. Only one of them fails the run, and it is the one
        // the exit status already fails on.
        for (disposition, expected) in [
            (ReviewDisposition::Released, TerminalOutcome::Succeeded),
            (ReviewDisposition::Kept, TerminalOutcome::Succeeded),
            (ReviewDisposition::Held, TerminalOutcome::Failed),
        ] {
            let mut progress = ReviewRunProgress::new();
            for phase in ReviewPhase::all() {
                progress.resolve(phase, ReviewPhaseState::Succeeded);
            }
            assert_eq!(
                progress.disposition(),
                None,
                "the premise: nothing disposed yet"
            );
            progress.dispose(disposition);
            assert_eq!(progress.disposition(), Some(disposition));
            assert!(progress.is_complete());
            assert_eq!(
                progress.outcome(),
                Some(expected),
                "{disposition:?} must read as {expected:?}: a review that succeeded while its \
                 workspaces were kept on purpose did succeed, and one that could not release \
                 them exits non-zero, so the published outcome has to agree with that"
            );
        }
    }

    /// A nudge that was **attempted and did not arrive** is still budget spent,
    /// and the multiplexer-pane runner records it like the others.
    ///
    /// ## Why this is the shape the filed defect had
    ///
    /// The run in
    /// `issues/2026-09-30-a-run-reports-success-while-erroring-and-leaving-its-session-unfinished.org`
    /// did not fail its validation four times. It failed to *deliver* its first
    /// nudge:
    ///
    /// ```text
    /// Error: security-injection: failed to deliver schema-validation nudge to reviewer
    /// session (attempt 1): security-injection reviewer cancelled through review session
    /// status stopped
    /// ```
    ///
    /// That error propagates out of the gate with `?`, so a count carried only
    /// in the gate's success value would have been **zero** for exactly the run
    /// whose retries the caller most needed to see. The ledger is therefore
    /// written before each nudge is awaited, and this pins that: the waiter
    /// below reaches a reviewer whose report does not parse, the relaunch
    /// cannot be delivered in this harness, and the ledger still says one
    /// attempt was made and one nudge was spent.
    ///
    /// It is also the only layer at which `wait_for_parallel_reviewers`'s own
    /// accounting call site is reachable. That runner is chosen by
    /// `review_uses_multiplexer(std::io::stdout().is_terminal())`, and a test's
    /// stdout is never a terminal, so no end-to-end cell can take that path —
    /// with the accounting removed from it alone, every e2e cell stays green.
    ///
    /// @tag review
    /// @tag ah-cli
    /// @tag unit
    #[tokio::test]
    async fn test_a_nudge_attempted_and_not_delivered_is_still_budget_spent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let output_file = dir.path().join("security-invalid.json");
        let status_file = dir.path().join("security-invalid.status");
        // A report that does not parse, so the schema gate rejects it on its
        // first read and reaches for a nudge. Exit 0, because a reviewer whose
        // process failed is a different case the waiter reports from the status
        // file without ever gating.
        fs::write(&output_file, "{ not json").expect("write an unparseable report");
        fs::write(&status_file, "0\n").expect("write the status file");
        let plan = ParallelReviewerRun {
            reviewer: "security-invalid".to_string(),
            workspace: PreparedReviewWorkspace {
                exec_path: dir.path().to_path_buf(),
                cleanup_token: None,
                working_copy: "worktree".to_string(),
                provider: "git".to_string(),
                task_branch: None,
                base_commit: None,
            },
            prompt_file: dir.path().join("security-invalid.prompt.md"),
            archived_prompt_file: dir.path().join("security-invalid.archived.prompt.md"),
            output_file,
            archived_output_file: dir.path().join("security-invalid.archived.json"),
            remote_patch_file: None,
            status_file,
            agent: AgentSoftware::Codex,
            args: Vec::new(),
            command: String::new(),
            recording_env: Vec::new(),
            _credential_projection: None,
        };

        let ledger = ReviewAttemptLedger::default();
        assert!(
            ledger.snapshot().is_empty(),
            "the premise: nothing has been gated yet"
        );
        let error =
            wait_for_parallel_reviewers(&[plan], ReviewerExitObserver::new(None, Some(&ledger)))
                .await
                .expect_err("an unparseable report cannot be accepted");
        let message = format!("{error:#}");

        // THE PREMISE: the run reached the gate and the gate reached for a
        // nudge it could not deliver. Without this the assertion below would
        // hold for a run that never tried.
        assert!(
            message.contains("security-invalid"),
            "the failure must name the reviewer that was gated: {message}"
        );

        // THE CONCLUSION: the attempt is on the record anyway.
        let recorded = ledger.snapshot();
        assert_eq!(
            recorded.len(),
            1,
            "the waiter records what it spent on the one reviewer it gated: {recorded:?}"
        );
        let entry = &recorded[0];
        assert_eq!(entry.child, "security-invalid");
        assert!(
            entry.nudges_sent >= 1,
            "a nudge that was attempted and did not arrive is budget spent — recording only \
             DELIVERED nudges would report zero for the run the filed issue measured: \
             {entry:?}"
        );
        assert_eq!(
            entry.budget, REVIEWER_NUDGE_BUDGET,
            "against the budget, carried with the count: {entry:?}"
        );
        assert_eq!(
            entry.remaining(),
            REVIEWER_NUDGE_BUDGET - entry.nudges_sent,
            "and what is left of it is derived from the two, not stored twice: {entry:?}"
        );
        assert!(
            entry.attempts >= 1,
            "with at least the one read that failed: {entry:?}"
        );
    }

    /// The run record carries the nudges sent, the budget left and the child
    /// each attempt targeted, and **both** reader-facing projections read it.
    ///
    /// ## Why the ledger rather than the gate's return value
    ///
    /// The run that motivated this spent 2h21m and made four attempts, and the
    /// only trace of either was a line on stderr. A count that lives in a
    /// `println!` leaves `ah session report` and `ah session show` nothing to
    /// agree on, which is this entry's own failure condition. So the gate writes
    /// one ledger, the report is assembled from it, and `show` renders the same
    /// stored record — two projections of one source rather than two counts.
    ///
    /// @tag review
    /// @tag ah-cli
    /// @tag unit
    #[test]
    fn test_attempt_counts_and_the_remaining_budget_are_carried_on_the_run_record() {
        let ledger = ReviewAttemptLedger::default();
        assert!(
            ledger.snapshot().is_empty(),
            "the premise: a run that has gated nobody reports nothing"
        );

        // Three children, costing three different things: one that exhausted
        // the budget, one that needed a single nudge, and one that got it right
        // first time. The third is the one that proves the record is per-child
        // rather than a total.
        ledger.record("security-injection", 4, 3, REVIEWER_NUDGE_BUDGET);
        ledger.record("idioms", 2, 1, REVIEWER_NUDGE_BUDGET);
        ledger.record("goal-adherence", 1, 0, REVIEWER_NUDGE_BUDGET);

        let recorded = ledger.snapshot();
        assert_eq!(
            recorded.iter().map(|entry| entry.child.as_str()).collect::<Vec<_>>(),
            vec!["security-injection", "idioms", "goal-adherence"],
            "which child each attempt targeted, in gate order: {recorded:?}"
        );
        assert_eq!(recorded[0].nudges_sent, 3);
        assert_eq!(
            recorded[0].remaining(),
            0,
            "a child that spent the whole budget reports nothing left of it"
        );
        assert_eq!(recorded[1].remaining(), 2);
        assert_eq!(recorded[2].remaining(), REVIEWER_NUDGE_BUDGET);

        // Re-gating a child replaces its entry rather than adding to it: a
        // re-entered chunk must report what the gate last spent, not the sum of
        // two runs that never both happened.
        ledger.record("idioms", 3, 2, REVIEWER_NUDGE_BUDGET);
        let replaced = ledger.snapshot();
        assert_eq!(replaced.len(), 3, "still three children: {replaced:?}");
        assert_eq!(replaced[1].nudges_sent, 2);

        // PROJECTION ONE: the stored report, written by the production writer
        // into a real store and read back through the production reader, so
        // what is asserted is the document `ah session report` renders.
        let store = tempfile::tempdir().expect("tempdir");
        let run = FinishedRun::fan_out(
            "m7-attempts",
            "review",
            "reviewers",
            vec![
                WorkerVerdict::new("security-injection", TerminalOutcome::Succeeded),
                WorkerVerdict::new("idioms", TerminalOutcome::Succeeded),
                WorkerVerdict::new("goal-adherence", TerminalOutcome::Succeeded),
            ],
            Duration::from_secs(8460),
        );
        let attempts = ledger.report_attempts();
        crate::session_report::finish_report_with_progress(
            store.path(),
            &run,
            &std::collections::BTreeMap::new(),
            &[],
            Some("smart"),
            None,
            &crate::session_report::ReportProgress {
                phase: None,
                disposition: Some(ReviewDisposition::Released.as_str()),
                attempts: &attempts,
                failure: None,
            },
        )
        .expect("store the run's report");
        let loaded = crate::session_report::load_report(store.path(), "m7-attempts")
            .expect("read the report back the way `ah session report` does");
        assert_eq!(
            loaded.attempts.len(),
            3,
            "the report carries one entry per gated child: {:?}",
            loaded.attempts
        );
        let exhausted = loaded
            .attempts
            .iter()
            .find(|entry| entry.child == "security-injection")
            .expect("the child that exhausted its budget is named");
        assert_eq!(exhausted.attempts, 4);
        assert_eq!(exhausted.nudges_sent, 3);
        assert_eq!(exhausted.budget, REVIEWER_NUDGE_BUDGET);
        assert_eq!(exhausted.remaining, 0);

        // And it reaches the rendered output rather than only the JSON: a field
        // nobody prints is a field a caller does not have.
        let rendered = crate::session_report::render(&loaded, false, false);
        assert!(
            rendered.contains("retries:"),
            "the concise default names the retries, because a caller that needs a flag to \
             see them is the caller who cannot tell a slow reviewer from a retried one: \
             {rendered}"
        );
        assert!(
            rendered.contains("security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "with the child, the attempts, the nudges and what is left of the budget: \
             {rendered}"
        );
        assert!(
            !rendered.contains("goal-adherence"),
            "and NOT the children that needed no nudge — a line naming every child trains \
             a reader to skip it: {rendered}"
        );

        // PROJECTION TWO: `ah session show`, from the same stored record.
        let shown = crate::session_cmd::format_session_run_progress(&loaded);
        assert!(
            shown.contains("Retries:   security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "`show` reports the same counts from the same record: {shown}"
        );
        assert!(
            shown.contains("Resources: released"),
            "and the run's resource disposition, which is the other half of the filed \
             issue: {shown}"
        );
        assert!(
            !shown.contains("goal-adherence"),
            "and `show` filters the children that needed no nudge exactly as the report \
             does — the two surfaces are projections of one record, so a child that is \
             worth a line on one is worth a line on the other and a child that is not is \
             not: {shown}"
        );

        // A live run: the phase is legible on both surfaces, and "finished" is
        // not what either says. This is the pair of lines that distinguishes
        // "reviewers done, resolving conflicts" from "finished".
        //
        // Written the way production writes a live report — `start_report` at
        // spawn and `record_report_progress` at each phase boundary — rather
        // than through a writer of its own, so what is asserted is the document
        // `ah review` really produces. A second live-report writer existed here
        // for one revision and was removed for exactly this reason: it was
        // reachable only from this test, so the branch it exercised was not the
        // branch production took.
        let live_store = tempfile::tempdir().expect("tempdir");
        crate::session_report::start_report(
            live_store.path(),
            "m7-live",
            "review",
            "reviewers",
            &["security-injection".to_string(), "idioms".to_string()],
            &std::collections::BTreeMap::new(),
            &[],
        )
        .expect("start the live run's report");
        crate::session_report::record_report_progress(
            live_store.path(),
            "m7-live",
            &crate::session_report::ReportProgress {
                phase: Some(ReviewPhase::Merge.as_str()),
                disposition: None,
                attempts: &attempts,
                failure: None,
            },
        )
        .expect("record the live phase");
        let live = crate::session_report::load_report(live_store.path(), "m7-live")
            .expect("read the live report back");
        assert_eq!(live.state, crate::session_report::ReportState::Running);
        assert_eq!(
            live.outcome, None,
            "a run that has not finished states no outcome"
        );
        let live_verdict = live.verdict();
        assert!(
            live_verdict.contains(
                "review m7-live running (phase merge — reviewers done, resolving conflicts)"
            ),
            "the live verdict says which phase, in the reader's words: {live_verdict}"
        );
        assert!(
            !live_verdict.contains("succeeded"),
            "and never the outcome of a run that has not finished: {live_verdict}"
        );
        let live_shown = crate::session_cmd::format_session_run_progress(&live);
        assert!(
            live_shown.contains("Phase:     merge (reviewers done, resolving conflicts)"),
            "`show` says the same thing: {live_shown}"
        );
        // And the retry counts are on the LIVE report, not only on the finished
        // one. This is the window in which they are worth the most: a caller
        // deciding whether to keep waiting needs "this child has already been
        // nudged three times and the budget is gone" while the run is still
        // going, which is precisely when the finished report does not exist.
        // `record_report_progress` is the only writer that can put them there,
        // and with its `attempts` write removed every other cell in the
        // campaign stayed green.
        assert_eq!(
            live.attempts.len(),
            3,
            "the live report carries the ledger as it stands: {:?}",
            live.attempts
        );
        assert!(
            live_shown
                .contains("Retries:   security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "`show` names them while the run is live: {live_shown}"
        );
        let live_rendered = crate::session_report::render(&live, false, false);
        assert!(
            live_rendered.contains("retries: 5 nudges across 2 reviewers")
                && live_rendered
                    .contains("security-injection: 4 attempts, 3 of 3 nudges sent, 0 left"),
            "and so does `ah session report`, in its concise default, on a run that has \
             not finished: {live_rendered}"
        );
    }
}
