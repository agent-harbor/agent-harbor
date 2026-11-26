// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah review` — argument parsing and dispatch.
//!
//! The reviewer-driving loop is **not** here. `ah review changes` and
//! `ah review codebase` hand the run to the ah-lib loop
//! `ah-lib/loops/review-fan-out.ts` through the workflow engine (`ah exec
//! review`), exactly as `ah implement`, `ah research`, `ah spec` and `ah plan`
//! hand theirs to `ah-lib/workflows/*.ts`. That loop decides everything a
//! review run decides — how many reviewers run at once and in which working
//! copy, when a reviewer is nudged, when its branch is collected, how the
//! coordinator merge and its conflicts are handled, what is kept for a human
//! and what the run's outcome is — and a project overrides it with its own
//! `loops/review-fan-out.mjs` in an ah-lib overlay the operator trusts
//! (`specs/CLI/review.md` § "THE LOOP IS AN AH-LIB WORKFLOW", and
//! [`CommandLineAhLib`] for why a repository cannot substitute it unasked).
//!
//! The loop is an orchestration-SDK consumer, like `ah implement`'s: every
//! reviewer is a session the daemon launches (`sdk.spawnSession` with a
//! `workspace` and the launch slot of the operator's launch envelope), nudged
//! by continuing that session, and watched with `ah session watch` /
//! `ah session logs`. What remains in Rust is the command surface and the
//! machinery a loop reaches through public commands:
//!
//! - [`dispatch`] — normalising the flags, the trust decision for a project
//!   loop, the foreground/detached decision, the launch envelope, and the
//!   hand-off to the workflow engine as a daemon-backed task
//!   (`ExecArgs::for_workflow`); a dry run alone runs daemonless;
//! - `run` — the run's record: its session rows (`<run>.<reviewer>` children,
//!   under which the loop parents each reviewer's session), its report, its
//!   slow notification, and the private channel through which the loop reports
//!   progress and verdicts (`RunChannel`);
//! - [`merge`] and [`conflict`] — `ah review merge`: the coordinator merge,
//!   the completion policy, the submodule publication guard, and the
//!   `--loop smart` resolver, itself an SDK session (`resolver`);
//! - [`cleanup`] — `ah review cleanup` and `cleanup-orphans`: the teardown and
//!   the orphan sweep;
//! - [`invocation`], [`subject`], [`record`] — shared argument resolution, the
//!   reviewed subject, and the run's progress record;
//! - `milestone` — `ah review milestone`.
//!
//! `crates/ah-cli/tests/review_is_a_workflow.rs` guards that neither the loop
//! body nor a side channel around the SDK (such as the former
//! `ah review step`) comes back.

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

use std::path::PathBuf;

use ah_domain_types::AgentSoftware;
use ah_fs_snapshots::WorkingCopyMode;
use ah_lib_loader::AhLib;
use clap::{Args, Subcommand, ValueEnum};

use crate::agent::start::HomeIsolationMode;
use crate::implement::LoopMode;

pub mod cleanup;
pub mod conflict;
mod dispatch;
// The reviewers' launch envelope, for the launcher's tests that follow a
// planned account from the envelope to a reviewer's bind
// (`agent::account_resolution`, SEL-T-136).
#[cfg(test)]
pub(crate) use dispatch::{launch_envelope_with_accounts, reparse};
pub mod invocation;
pub mod merge;
mod milestone;
pub mod record;
mod resolver;
mod run;
pub mod subject;
#[cfg(test)]
mod test_support;

pub use cleanup::{
    ReviewRunLifetime, ReviewTeardownDecision, ReviewWorkspaceCleanupTarget,
    ReviewerBranchToCollect, ReviewerSessionControl, ReviewerSessions, ReviewerSessionsNotStopped,
    ReviewerSubSession, cleanup_review_run_resources, review_run_lifetime,
    review_teardown_decision, stop_reviewer_sessions,
};
pub use dispatch::{LoopExit, TRUST_PROJECT_LOOP_ENV};
pub use invocation::IN_AGENT_SHELL_ENV;
pub use merge::{
    CoordinatorBranchMode, ReviewMergeBranch, ReviewMergeOutcome, merge_review_branches,
    review_conflict_side, review_merge_failure_message,
};
pub use record::{
    ReviewDisposition, ReviewNudgeAttempt, ReviewPhase, ReviewPhaseState, ReviewRunProgress,
    review_phase_description,
};
pub(crate) use subject::ReviewSubjectKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReviewMergePolicy {
    /// Leave successful coordinator branches for the caller to merge.
    Manual,
    /// Merge the successful coordinator branch back into the invoking branch.
    OnPass,
}

impl ReviewMergePolicy {
    /// The flag spelling.
    pub fn as_str(self) -> &'static str {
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
    /// The flag spelling.
    pub fn as_str(self) -> &'static str {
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
    pub(crate) fn to_core_type(&self) -> Option<ah_domain_types::MultiplexerType> {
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
    /// `:status:` to `completed` and records `:review: passed <date> by
    /// <who>`; on failure it reports and leaves both unchanged. This lets the agentic outer loop stay to just implement →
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

    /// Who reviewed, as the milestone's `:review: passed <date> by <who>`
    /// records it. Defaults to the running session's id (`AH_SESSION_ID`),
    /// else the operating-system user.
    #[arg(long, value_name = "WHO")]
    pub reviewer: Option<String>,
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

    /// Who settles a conflict between two reviewers' fixes.
    ///
    /// `rigid` (the default for this command) stops and hands the conflict to
    /// you. `smart`/`agentic` launch a resolver agent in the coordinator
    /// worktree, verify what it produced, and land it — only under a review
    /// run's workflow task, whose daemon launches the resolver as one of its
    /// sessions; `ah review changes|codebase` passes its own `--loop` here.
    #[arg(long = "loop", value_enum, default_value = "rigid")]
    pub loop_mode: LoopMode,

    /// The command that proves a `--loop smart` resolution is safe to land
    /// (see `ah review codebase --resolution-check`).
    #[arg(long = "resolution-check", value_name = "COMMAND")]
    pub resolution_check: Option<String>,

    /// The agent a `--loop smart` resolver runs.
    #[arg(long, env = "AH_AGENT", hide_env = true, default_value = "claude")]
    pub agent: AgentSoftware,

    /// The model a `--loop smart` resolver runs.
    #[arg(long)]
    pub model: Option<String>,

    /// How long a `--loop smart` resolver session may run (`90s`, `45m`, `2h`,
    /// or seconds) before it is cancelled and the conflict is handed to you as
    /// `--loop rigid` would. Default: one hour.
    #[arg(
        long = "resolver-timeout",
        value_name = "DURATION",
        env = "AH_REVIEW_RESOLVER_TIMEOUT",
        hide_env = true,
        value_parser = resolver::parse_resolver_timeout
    )]
    pub resolver_timeout: Option<std::time::Duration>,

    /// `on-pass` lands the coordinator branch on the invoking branch after a
    /// successful merge (see `ah review codebase --merge-policy`).
    #[arg(long = "merge-policy", value_enum, default_value_t = ReviewMergePolicy::Manual)]
    pub merge_policy: ReviewMergePolicy,

    /// `on-pass` pushes the invoking branch after `--merge-policy on-pass`
    /// lands something.
    #[arg(long = "push-policy", value_enum, default_value_t = ReviewPushPolicy::Never)]
    pub push_policy: ReviewPushPolicy,

    /// The invoking branch's HEAD when the review started, so a push after a
    /// no-branch remote patch hand-off knows whether anything moved.
    #[arg(long = "start-head", value_name = "COMMIT")]
    pub start_head: Option<String>,

    /// Print the outcome as one JSON object on the last line of stdout — what
    /// the review loop reads — instead of failing on a conflict.
    #[arg(long)]
    pub json: bool,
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

/// The ah-lib roots the operator named on this command line (`--ah-lib`,
/// `--ah-lib-overlay`), as opposed to the ones configuration contributed.
///
/// `ah review` runs JavaScript — its loop, and a project's replacement for it —
/// and a repository is untrusted input (`specs/Configuration.md` §
/// "Security-critical keys and the monotonic policy floor"): its `.ah/ah-lib-overlay`, and an `[ah-lib]` section in its
/// `.agents/config.toml`, are the repository's to write. Prompts may come from
/// there, as they always have, because a prompt is text a sandboxed reviewer
/// reads; code that runs on the host, outside any sandbox, with the operator's
/// credentials, may not. So the dispatcher is told which roots the operator
/// named here, and those — with the packaged ah-lib and this build's own
/// checkout — are the only places it runs loop code from
/// (`dispatch::project_review_loop`).
#[derive(Clone, Debug, Default)]
pub struct CommandLineAhLib {
    /// `--ah-lib`, when given.
    pub base: Option<PathBuf>,
    /// `--ah-lib-overlay`, when given.
    pub overlay: Option<PathBuf>,
}

impl ReviewArgs {
    /// Run the parsed `ah review` command.
    ///
    /// `changes` and `codebase` are dispatched to the ah-lib loop; `merge`,
    /// `cleanup`, `cleanup-orphans` and `milestone` are self-contained commands
    /// with contracts of their own, `merge` and `cleanup` being also how the
    /// loop reaches the coordinator merge and the teardown.
    ///
    /// `command_line` is what the operator named with `--ah-lib` /
    /// `--ah-lib-overlay` on this command line; see [`CommandLineAhLib`].
    pub async fn run(
        self,
        ah_lib: &AhLib,
        config: &crate::config::Config,
        command_line: &CommandLineAhLib,
    ) -> anyhow::Result<()> {
        match self.command {
            ReviewCommand::Cleanup(args) => cleanup::cleanup_review_run(args, config).await,
            ReviewCommand::CleanupOrphans(args) => {
                cleanup::cleanup_review_orphans(args, config).await
            }
            ReviewCommand::Merge(args) => merge::merge_review_run(args, ah_lib).await,
            ReviewCommand::Milestone(args) => {
                milestone::review_milestone(args, config, ah_lib).await
            }
            ReviewCommand::Changes(args) => {
                dispatch::run(
                    dispatch::ReviewRequest {
                        mode: ReviewSubjectKind::Changes,
                        target: args.target,
                        paths: args.paths,
                        common: args.common,
                    },
                    ah_lib,
                    config,
                    command_line,
                )
                .await
            }
            ReviewCommand::Codebase(args) => {
                dispatch::run(
                    dispatch::ReviewRequest {
                        mode: ReviewSubjectKind::Codebase,
                        target: None,
                        paths: args.paths,
                        common: args.common,
                    },
                    ah_lib,
                    config,
                    command_line,
                )
                .await
            }
        }
    }
}
