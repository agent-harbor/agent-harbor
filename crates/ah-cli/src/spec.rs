// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah spec` -- Specification lifecycle for new projects.
//!
//! Given a project description (and optionally a feature catalog from `ah research`),
//! this command generates a suite of specification documents:
//! PRD, Architecture, and API contracts.
//!
//! Lifecycle commands:
//! - `ah spec new` (or bare `ah spec <description>`) generates a spec suite.
//! - `ah spec refine` starts or resumes the refinement ledger/campaign.
//! - `ah spec bootstrap-index` generates the deterministic Workspace Index
//!   ([`bootstrap_index`]).

// This is a user-facing CLI command module: it prints progress/results to
// stdout/stderr (allowed per Logging-Guidelines) and its generation entrypoints
// thread many pipeline parameters.
#![allow(clippy::disallowed_methods, clippy::too_many_arguments)]

use crate::cloud_coding::ChatService;
use crate::cloud_coding::ProviderResult;
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig};
use crate::provider_discovery::{self, SelectionMode};
use ah_config_types::ask::ThinkingLevel;
use ah_config_types::bundles::BundlesConfig;
use ah_process_output::ReliableOutput;
// The convergence floors have ONE home. This module is the gate that WRITES
// `:status: completed` into the git-tracked ledger `ah plan`'s admission gate
// reads, so a floor restated here — as a literal `2`, or as a streak rule with
// no per-round floor at all — is a durable stamp on a rule the in-memory gate
// would refuse. See `crates/ah-domain-types/src/convergence.rs`.
use ah_domain_types::convergence::{
    MIN_CLEAN_INDEPENDENT_REVIEWERS, meets_findings_history_floor, meets_reviewer_floor,
    meets_survived_re_review_floor, round_counts_as_survived_re_review, round_recorded_a_finding,
};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

pub mod bootstrap_index;

/// Arguments for the `ah spec` lifecycle command.
#[derive(Args, Clone)]
#[command(
    about = "Specification lifecycle commands",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    after_help = r#"EXAMPLES:
    # Generate a spec suite from a project idea (shortcut for `ah spec new`)
    ah spec "Build me a clone of product P with features X, Y, Z"

    # Explicit generation subcommand
    ah spec new --deep "Build me a clone of product P with features X, Y, Z"

    # Refine an existing suite
    ah spec refine --project-name my-project

    # Generate or refresh the Manager's Workspace Index
    ah spec bootstrap-index

BARE FORM:
    `ah spec <description>` remains a shortcut for `ah spec new <description>`.
"#
)]
pub struct SpecArgs {
    #[command(subcommand)]
    pub command: Option<SpecCommand>,

    #[command(flatten)]
    pub bare_new: SpecNewArgs,
}

#[derive(Subcommand, Clone)]
pub enum SpecCommand {
    /// Generate a specification suite for a project.
    New(SpecNewArgs),
    /// Start or resume the spec refinement campaign.
    Refine(SpecRefineArgs),
    /// Run a standalone consolidation pass (remove redundancy, resolve contradictions).
    Consolidate(SpecConsolidateArgs),
    /// Render the spec refinement ledger status dashboard.
    Status(SpecStatusArgs),
    /// Resolve and write the refinement bundles for a project (loop sub-tool).
    Bundle(SpecBundleArgs),
    /// Record one refinement round in the durable ledger (loop sub-tool).
    RecordRound(SpecRecordRoundArgs),
    /// Commit one round's applied edits per the delivery mode (loop sub-tool).
    Checkpoint(SpecCheckpointArgs),
    /// Generate or refresh the deterministic Workspace Index and initialize
    /// the Manager Journal standing state.
    BootstrapIndex(SpecBootstrapIndexArgs),
}

impl SpecArgs {
    /// Carry the top-level `ah --repo` into the refinement subcommand, which
    /// repeats it on the review sub-tool command it hands its supervisor.
    pub fn with_repo_flag(mut self, repo: Option<String>) -> Self {
        match &mut self.command {
            Some(SpecCommand::Refine(args)) => args.repo_flag = repo,
            // `bootstrap-index` defaults its workspace to the effective
            // `--repo` (`specs/Spec-Index-Agent.md` § "ah spec bootstrap-index").
            Some(SpecCommand::BootstrapIndex(args)) => args.repo_flag = repo,
            _ => {}
        }
        self
    }

    /// Execute the `ah spec` command.
    pub async fn run(self, config: &Config, ah_lib: &AhLib, json: bool) -> Result<()> {
        match self.command {
            // `json` reaches `new` only: it is the detaching subcommand, and a
            // detached launch is the one path on which `--json` was being
            // dropped. The others neither detach nor emit a payload.
            Some(SpecCommand::New(args)) => args.run(config, ah_lib, json).await,
            Some(SpecCommand::Refine(args)) => args.run(config, ah_lib).await,
            Some(SpecCommand::Consolidate(args)) => args.run(config, ah_lib).await,
            Some(SpecCommand::Status(args)) => args.run(config, ah_lib).await,
            Some(SpecCommand::Bundle(args)) => args.run(config),
            Some(SpecCommand::RecordRound(args)) => args.run(),
            Some(SpecCommand::Checkpoint(args)) => args.run(),
            Some(SpecCommand::BootstrapIndex(args)) => args.run(config, ah_lib),
            None => self.bare_new.run(config, ah_lib, json).await,
        }
    }
}

/// Arguments for `ah spec new`.
#[derive(Args, Clone)]
#[command(
    about = "Generate a specification suite for a project",
    after_help = r#"EXAMPLES:
    # Quick spec from a project idea (default)
    ah spec new "Build me a clone of product P with features X, Y, Z"

    # Deep spec with refinement handoff
    ah spec new --deep "Build me a clone of product P with features X, Y, Z"

    # Use features from ah research output
    ah spec new --from-features specs/features/ "Build me a clone of product P with features X, Y, Z"

    # Specify output directory and project name
    ah spec new --project-name my-project --output-dir ./specs/ \
        "Build me a clone of product P with features X, Y, Z"

    # Use a specific AI provider
    ah spec new --service gemini "Build a task management app"

OUTPUT:
    Quick mode produces a single combined spec:
      specs/my-project/
      └── Spec.md

    Deep mode produces individual documents:
      specs/my-project/
      ├── Spec-Index.md
      ├── PRD.md
      ├── Architecture.md
      └── API.md
"#
)]
pub struct SpecNewArgs {
    /// Project description or idea.
    #[arg(value_name = "PROJECT_DESCRIPTION")]
    pub description: Option<String>,

    /// Quick specification -- single combined document (default).
    #[arg(long)]
    pub quick: bool,

    /// Deep specification -- individual documents with coherence refinement.
    #[arg(long, conflicts_with = "quick")]
    pub deep: bool,

    /// Projects root the suite is written under.
    ///
    /// The suite lands in `<output-dir>/<project-name>/`, so the default
    /// produces `specs/<Project>/` — the layout `specs/CLI.md`
    /// and `ah-lib/specs/Feature-Catalog.md` both describe and which this
    /// command did not produce until M31.
    #[arg(long, default_value = "specs")]
    pub output_dir: PathBuf,

    /// Project name (auto-generated from description if omitted).
    #[arg(long)]
    pub project_name: Option<String>,

    /// Use a specific chat service, skipping auto-selection.
    #[arg(long, value_name = "SERVICE")]
    pub service: Option<crate::cloud_coding::ChatService>,

    /// Fan out to ALL online chat services with configured browser profiles.
    #[arg(long)]
    pub all: bool,

    /// Also query local agents with active credentials.
    #[arg(long)]
    pub with_agents: bool,

    /// Only query local agents (no browser-automated services).
    #[arg(long, conflicts_with = "all", conflicts_with = "service")]
    pub only_agents: bool,

    /// Restrict to named services/agents (comma-separated).
    #[arg(long, value_delimiter = ',', value_name = "SERVICES")]
    pub include: Option<Vec<String>>,

    /// Skip named services/agents (comma-separated).
    #[arg(long, value_delimiter = ',', value_name = "SERVICES")]
    pub exclude: Option<Vec<String>>,

    /// Allow using services without an authenticated browser profile.
    #[arg(long)]
    pub allow_login: bool,

    /// Browser profile for authentication.
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Per-service timeout in seconds (default: 3600 — 1 hour).
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Enable streaming output.
    #[arg(long)]
    pub stream: bool,

    /// Disable streaming output.
    #[arg(long, conflicts_with = "stream")]
    pub no_stream: bool,

    /// Deprecated and ignored. Browser automation always uses the Electron app browser.
    #[arg(long, value_name = "PATH", hide = true)]
    pub browser_executable: Option<std::path::PathBuf>,

    /// Input feature catalog directory (uses `ah research` output for context).
    #[arg(long, value_name = "DIR")]
    pub from_features: Option<PathBuf>,

    /// The agent `--deep`'s refinement campaign runs as.
    ///
    /// Required by `--deep` and ignored by `--quick`, which generates and stops.
    /// The loop refuses to pick one for itself (`resolveCampaignAgent`), and
    /// its refusal message names this flag first — so the flag has to exist, or
    /// the CLI tells the operator to pass an argument clap then rejects. That
    /// is exactly the state the M24 audit found: `ah spec new --deep` said
    /// "Name one with `--agent <name>`" and `--agent codex` came back
    /// `unexpected argument`. Only the `--only-agents --include <one>` route
    /// worked, which the message mentions second.
    #[arg(long, value_name = "NAME")]
    pub agent: Option<String>,

    /// `--detach` / `--no-detach`, defined once for every launching command
    /// (`specs/Auto-Daemonization.md` § "Implementation gap" item 3).
    ///
    /// `auto` is `IN_AGENT_SHELL` only, declared with its argument as
    /// `crate::common_agent_flags::DETACH_SPEC`: a generation round outlives
    /// any caller's turn, so an agent caller should get coordinates — and the
    /// exit code is the round's outcome, which `just` recipes and CI read
    /// through a pipe, so the spec's "stdout is not a terminal" clause is
    /// deliberately not adopted.
    #[command(flatten)]
    pub detach: crate::common_agent_flags::DetachFlags,
}

/// Arguments for `ah spec refine`.
#[derive(Args, Clone)]
#[command(about = "Start or resume the spec refinement campaign")]
pub struct SpecRefineArgs {
    /// Optional subsystem bundle selector (reserved for future rounds).
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Refinement loop mode (default `agentic`: a supervising agent drives the
    /// campaign, calling rigid sub-tools for mechanical steps).
    #[arg(long = "loop", value_enum, default_value_t = SpecRefineLoopMode::Agentic)]
    pub loop_mode: SpecRefineLoopMode,

    /// Campaign agent for the agentic supervisor (and inner review sub-rounds).
    #[arg(long, env = "AH_AGENT", default_value = "claude")]
    pub agent: String,

    /// Pin the campaign agent as a HARD restriction (exports `AH_FORCE_AGENT`).
    #[arg(long)]
    pub pin_agent: bool,

    /// Optional model override for the agentic supervisor.
    #[arg(long)]
    pub model: Option<String>,

    /// Working-copy isolation mode for the agentic supervisor campaign.
    /// Accepted values: `auto|cow-overlay|worktree|in-place`.
    #[arg(long, value_enum, default_value = "in-place")]
    pub working_copy: ah_fs_snapshots::WorkingCopyMode,

    /// Delivery policy for the findings each round applies. Orthogonal to
    /// `--working-copy` (which governs *where the campaign runs*): `--delivery`
    /// governs *how applied edits reach you*.
    ///   `commit` (default) commits each round to the current branch;
    ///   `no-commit` applies the edits but leaves them uncommitted for review;
    ///   `branch` commits each round on a dedicated `spec-refine/<project>` branch;
    ///   `pr` does `branch` then prepares a pull request (best-effort `gh`).
    #[arg(long, value_enum, default_value_t = DeliveryMode::Commit)]
    pub delivery: DeliveryMode,

    /// Optional suffix appended to the auto-generated refinement branch name for
    /// `--delivery branch|pr` (branch becomes `spec-refine/<project>-<suffix>`).
    /// Lets callers disambiguate concurrent campaigns deterministically without
    /// relying on a wall-clock timestamp.
    #[arg(long, value_name = "SUFFIX")]
    pub delivery_branch_suffix: Option<String>,

    /// Remote/campaign REST server URL (skips auto-start of a local one).
    #[arg(long)]
    pub remote_server: Option<String>,

    /// Render the agentic driver prompt and exit without launching a supervisor.
    #[arg(long)]
    pub dry_run: bool,

    /// Output directory where spec suites live.
    #[arg(long, default_value = "specs")]
    pub output_dir: PathBuf,

    /// Project name whose refinement ledger should be started or resumed.
    #[arg(long)]
    pub project_name: Option<String>,

    /// Drive a REAL system Chromium (via Playwright) for browser reviewers instead
    /// of the default Electron-hosted automated browser — mirrors `ah ask --browser`.
    /// VALUE is a known browser name (`chromium`, `chrome`, `google-chrome`, `brave`,
    /// `edge`) resolved on PATH, or an absolute path to a browser executable. Use this
    /// when a reviewer service's automation is unreliable in the Electron browser
    /// (e.g. Gemini's large-prompt file upload, or ChatGPT's Cloudflare challenge).
    /// Set `AH_BROWSER_HEADED=1` to run it headed. Absent keeps the Electron default.
    #[arg(long, value_name = "NAME_OR_PATH")]
    pub browser: Option<String>,

    /// Browser profile the browser reviewers run in (overrides `[ask]
    /// browser-profile`). Mirrors `ah ask --browser-profile`: the profile decides
    /// which subscription a reviewer gets, and a deep-think review needs one
    /// that carries it.
    #[arg(long, value_name = "NAME")]
    pub browser_profile: Option<String>,

    /// Per-review timeout in seconds (default: `[research] timeout`, else 3600).
    /// A deep-think review of a large bundle routinely takes 15-40 minutes, so
    /// the `ah ask` default of 120 seconds would cut every one of them off.
    #[arg(long, value_name = "SECONDS")]
    pub timeout: Option<u64>,

    /// Optional operator steering guidance interpolated into the campaign.
    ///
    /// Agentic mode threads it into the driver prompt (as `${guidance}` or an
    /// appended "## Operator steering guidance" section); rigid mode appends it
    /// to each reviewer's prompt framing as an "## Additional reviewer guidance"
    /// section so it steers every review. Empty/absent leaves behavior unchanged.
    /// Mirrors [`crate::implement::ImplementArgs::guidance`].
    #[arg(long, value_name = "TEXT")]
    pub guidance: Option<String>,

    /// Browser/remote reviewers to run, optionally with a persona lens.
    #[arg(long, value_delimiter = ',', value_name = "SPEC")]
    pub reviewers: Option<Vec<String>>,

    /// Also consider local agents as reviewer candidates.
    #[arg(long)]
    pub with_agents: bool,

    /// Only use local agents as reviewers.
    #[arg(long, conflicts_with = "with_agents")]
    pub only_agents: bool,

    /// Use deep-research mode for all review dispatches.
    #[arg(long, conflicts_with_all = ["deep_think", "instant"])]
    pub deep_research: bool,

    /// Use deep-think mode for all review dispatches (default).
    #[arg(long, conflicts_with_all = ["deep_research", "instant"])]
    pub deep_think: bool,

    /// Use instant mode for all review dispatches.
    #[arg(long, conflicts_with_all = ["deep_research", "deep_think"])]
    pub instant: bool,

    /// Continue refining until every selected subsystem satisfies the convergence gate.
    #[arg(
        long,
        default_value_t = true,
        num_args = 0..=1,
        default_missing_value = "true",
        action = clap::ArgAction::Set
    )]
    pub until_converged: bool,

    /// Maximum number of campaign rounds to run before stopping.
    #[arg(long, value_name = "N")]
    pub rounds: Option<usize>,

    /// Review-only: run the reviewers, aggregate their findings into a typed
    /// org-mode findings document (`findings/<bundle>.round-<n>.findings.org`
    /// beside the ledger; raw answers under `reviews/<bundle>/round-<n>/`),
    /// record the review in the ledger, and STOP before apply.
    /// This is the first half of the primed-evaluator flow: the supervising
    /// agent (which has read ALL specs) then judges the findings and writes
    /// verdicts back, and a follow-up `--apply-findings` applies only the
    /// accepted ones. A sub-tool: it runs the same way under every `--loop`.
    #[arg(long, conflicts_with = "apply_findings")]
    pub review_only: bool,

    /// With `--review-only`: reuse the raw reviewer answers (and the
    /// frame-challenge answer) already on disk for the round being recorded,
    /// instead of dispatching the reviewers again. This resumes a round whose
    /// reviews finished but whose triage or recording failed, so a parse
    /// error after an hour of deep-think reviews does not cost that hour
    /// twice. Only answers that pass the same substance and on-topic checks a
    /// fresh answer must pass are reused; anything else is dispatched anew.
    #[arg(long, requires = "review_only")]
    pub reuse_reviews: bool,

    /// Apply-only: skip review/triage and apply ONLY the `:verdict: accept`
    /// findings from a primed-evaluation org document (as produced by
    /// `--review-only` then judged by the supervisor). Runs the same guarded
    /// agent-apply (voice-repair + gutting-floor), consolidation, commit, and
    /// ledger recording as a normal round. A sub-tool: it runs the same way under
    /// every `--loop`.
    #[arg(long, value_name = "EVALUATION_ORG")]
    pub apply_findings: Option<PathBuf>,

    /// Manager consent boundary for the agentic campaign — the categories the
    /// Manager may auto-answer instead of escalating to a human
    /// (`questions,permissions,feedback,product-decisions | all | none`, plus
    /// `safety-prompts`, which `all` does not cover and so must be named).
    /// Bridged to the supervisor (and every inner `ah implement` it spawns) via
    /// `AH_AUTO_ANSWER` so the boundary governs the whole campaign. Only the
    /// explicit set is propagated; unset lets each inner command resolve through
    /// its own precedence chain. See [`crate::auto_answer`].
    #[arg(long, value_delimiter = ',', value_name = "SET")]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,

    /// Which refinement domain the shared runtime is driving. Not a CLI flag —
    /// `ah spec refine` leaves it `Spec`; `ah research refine` sets it `Research`
    /// so the same round/gate/ledger machinery writes the `.feature-discovery`
    /// ledger and dispatches completeness (facet) reviews. See
    /// [`RefinementDomain`].
    #[arg(skip)]
    pub(crate) domain: RefinementDomain,

    /// The top-level `ah --repo <path>` the operator ran this command with.
    ///
    /// Repository-scope configuration — where `[bundles.*]` normally lives — is
    /// merged only when `--repo` names the repository, so a sub-command that
    /// must resolve the SAME bundles has to be given the same flag. Not a flag of
    /// this subcommand; set by [`SpecArgs::with_repo_flag`].
    #[arg(skip)]
    pub(crate) repo_flag: Option<String>,
}

impl SpecRefineArgs {
    /// The execution engine that governs the auto-answer default (agent-harbor,
    /// so the campaign defaults to `all` unless the user narrows it).
    pub fn effective_engine(&self) -> ah_domain_types::TaskExecutorEngine {
        crate::auto_answer::TASK_COMMAND_DEFAULT_ENGINE
    }

    /// The effective auto-answer set after applying the engine-derived default.
    pub fn resolved_auto_answer(&self) -> Vec<ah_domain_types::AutoAnswerCategory> {
        crate::auto_answer::resolve_auto_answer(self.auto_answer.clone(), self.effective_engine())
    }

    /// The per-review timeout: `--timeout`, else `[research] timeout`, else the
    /// spec default. The `ah ask` default (120s) is never the answer here — it
    /// cuts a deep-think review of a real bundle off long before it finishes.
    fn review_timeout_secs(
        &self,
        research_config: &ah_config_types::research::ResearchConfig,
    ) -> u64 {
        self.timeout.or(research_config.timeout).unwrap_or(SpecNewArgs::SPEC_TIMEOUT)
    }

    /// The browser profile browser reviewers run in: `--browser-profile`, else
    /// `[ask] browser-profile`.
    fn review_browser_profile<'a>(
        &'a self,
        ask_config: &'a ah_config_types::ask::AskConfig,
    ) -> Option<&'a str> {
        self.browser_profile.as_deref().or(ask_config.browser_profile.as_deref())
    }

    /// The provider knobs a routed fixed-loop campaign's reviews run under.
    ///
    /// The timeout is ALWAYS forwarded: left unset, every review the loop
    /// dispatches runs under the `ah ask` default of 120 seconds, which no
    /// deep-think review of a real bundle finishes inside.
    fn review_dispatch_args(
        &self,
        ask_config: &ah_config_types::ask::AskConfig,
        research_config: &ah_config_types::research::ResearchConfig,
    ) -> Vec<String> {
        let mut args = vec![format!(
            "--timeout={}",
            self.review_timeout_secs(research_config)
        )];
        if let Some(profile) = self.review_browser_profile(ask_config) {
            args.push(format!("--browser-profile={profile}"));
        }
        args
    }

    /// The exact `ah spec refine --review-only` invocation the supervising agent
    /// runs for one review round, carrying every reviewer knob the operator set.
    ///
    /// The supervisor used to be shown `ah spec refine <project> --review-only`,
    /// which passes the project name where the BUNDLE selector goes and omits
    /// `--project-name` and `--output-dir`, so the first round it dispatched
    /// failed, and the operator's `--reviewers`, modality, profile and timeout
    /// never reached any review. The command is spelled here, from the parsed
    /// arguments, so it cannot drift from the flags it has to repeat.
    ///
    /// Paths are resolved with `dunce::canonicalize`, as every path this module
    /// hands an agent is: on Windows `std::fs::canonicalize` spells them
    /// `\\?\C:\…`, a form the agent would copy into its own commands.
    fn review_only_command(&self, project_name: &str) -> String {
        let output_dir =
            dunce::canonicalize(&self.output_dir).unwrap_or_else(|_| self.output_dir.clone());
        let mut parts = vec!["ah".to_string()];
        if let Some(repo) = &self.repo_flag {
            let repo = dunce::canonicalize(repo).unwrap_or_else(|_| PathBuf::from(repo));
            parts.push(format!(
                "--repo {}",
                shell_words::quote(&repo.to_string_lossy())
            ));
        }
        parts.push("spec refine".to_string());
        if let Some(glob) = &self.bundle_glob {
            parts.push(shell_words::quote(glob).into_owned());
        }
        parts.push(format!(
            "--project-name {}",
            shell_words::quote(project_name)
        ));
        parts.push(format!(
            "--output-dir {}",
            shell_words::quote(&output_dir.to_string_lossy())
        ));
        parts.push("--review-only".to_string());
        if let Some(reviewers) = self.reviewers.as_ref().filter(|r| !r.is_empty()) {
            parts.push(format!(
                "--reviewers {}",
                shell_words::quote(&reviewers.join(","))
            ));
        } else {
            parts.push("--reviewers <lens>,<lens>".to_string());
        }
        let modality = self.resolve_review_modality();
        parts.push(modality.ask_flag().to_string());
        if self.with_agents {
            parts.push("--with-agents".to_string());
        }
        if self.only_agents {
            parts.push("--only-agents".to_string());
        }
        if let Some(browser) = &self.browser {
            parts.push(format!("--browser {}", shell_words::quote(browser)));
        }
        if let Some(profile) = &self.browser_profile {
            parts.push(format!("--browser-profile {}", shell_words::quote(profile)));
        }
        if let Some(timeout) = self.timeout {
            parts.push(format!("--timeout {timeout}"));
        }
        parts.join(" ")
    }

    /// The `ah spec status` invocation that reads this campaign's ledger. Its
    /// `--output-dir` defaults to `specs`, so without it a campaign whose specs
    /// live elsewhere reads "ledger not found".
    fn status_command(&self, project_name: &str) -> String {
        let output_dir =
            dunce::canonicalize(&self.output_dir).unwrap_or_else(|_| self.output_dir.clone());
        format!(
            "ah spec status --project-name {} --output-dir {}",
            shell_words::quote(project_name),
            shell_words::quote(&output_dir.to_string_lossy())
        )
    }

    /// The operator's campaign parameters, rendered for the supervising agent.
    ///
    /// The agentic hand-off forwards launch knobs (agent, isolation, ledger) as
    /// flags, but the REVIEW knobs — roster, modality, round cap, delivery — are
    /// things the supervisor must act on in its own commands, so they reach it
    /// as instructions. Without this section `ah spec refine --reviewers chatgpt
    /// --rounds 3 --delivery no-commit` launched a supervisor that knew none of
    /// the three.
    fn supervisor_campaign_brief(&self, project_name: &str) -> String {
        let mut brief = String::from("## Campaign parameters (set by the operator)\n\n");
        brief.push_str(&format!(
            "- Dispatch every review round with exactly this command (add `--guidance \"<brief>\"` \
             to steer a round):\n\n  ```sh\n  {}\n  ```\n",
            self.review_only_command(project_name)
        ));
        brief.push_str(&format!(
            "- Read the ledger dashboard with `{}`.\n",
            self.status_command(project_name)
        ));
        match self.reviewers.as_ref().filter(|r| !r.is_empty()) {
            Some(reviewers) => brief.push_str(&format!(
                "- Reviewer roster: `{}`. Use these lenses; change them only if one is \
                 unavailable, and say so in your report.\n",
                reviewers.join(",")
            )),
            None => brief.push_str(
                "- Reviewer roster: not fixed by the operator. Choose at least two distinct \
                 lenses per round and replace `<lens>,<lens>` above.\n",
            ),
        }
        match self.rounds {
            Some(rounds) => brief.push_str(&format!(
                "- Round cap: at most {rounds} review round(s) per subsystem in this campaign, \
                 counting the rounds already in the ledger. When the cap is reached, stop and \
                 report the subsystem as not converged if the evidence does not support it.\n"
            )),
            None => brief.push_str(
                "- Round cap: none. Stop on the evidence described under STOPPING (step 5 of the workflow).\n",
            ),
        }
        let delivery = match self.delivery {
            DeliveryMode::Commit => "commit each round's applied edits on the current branch as \
                 ONE commit (spec edits, the ledger and that round's judged findings document) \
                 before dispatching the next round"
                .to_string(),
            DeliveryMode::NoCommit => "leave every edit UNCOMMITTED in the working copy for the \
                 operator to review; do not run `git commit`"
                .to_string(),
            DeliveryMode::Branch | DeliveryMode::Pr => format!(
                "commit each round's applied edits as ONE commit on branch `{}` (create it from \
                 the current HEAD if absent){}",
                self.delivery_branch_name(),
                if matches!(self.delivery, DeliveryMode::Pr) {
                    "; prepare a pull request at the end"
                } else {
                    ""
                }
            ),
        };
        brief.push_str(&format!(
            "- Delivery (`--delivery {}`): {delivery}.\n",
            self.delivery.label()
        ));
        brief
    }

    /// The guidance the supervising agent receives: the campaign parameters,
    /// then the operator's own steering text.
    fn supervisor_guidance(&self, project_name: &str) -> String {
        let mut guidance = self.supervisor_campaign_brief(project_name);
        if let Some(operator) = self.guidance.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            guidance.push_str(&format!("\n### Operator steering\n\n{operator}\n"));
        }
        guidance
    }

    /// The dedicated refinement branch name used by `--delivery branch|pr`.
    /// Deterministic: `spec-refine/<project>` plus the optional
    /// `--delivery-branch-suffix` (no wall-clock timestamp), so tests and
    /// concurrent campaigns can name branches predictably.
    fn delivery_branch_name(&self) -> String {
        let project = self.project_name.as_deref().unwrap_or("project");
        match self.delivery_branch_suffix.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(suffix) => format!("spec-refine/{project}-{suffix}"),
            None => format!("spec-refine/{project}"),
        }
    }
}

/// Arguments for `ah spec consolidate`.
///
/// Runs a single removal/simplification/contradiction-resolution pass over the
/// selected subsystem(s): collapse duplicated authority to one source of truth
/// and resolve any internal contradiction. This is the standalone form of the
/// consolidation step the refine loop runs every N rounds and before
/// convergence. `--loop smart` is the (reserved) intelligent driver; the
/// mechanical pass here is what it calls.
#[derive(Args, Clone)]
#[command(about = "Run a consolidation pass (remove redundancy, resolve contradictions)")]
pub struct SpecConsolidateArgs {
    /// Optional subsystem bundle selector.
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Consolidation loop mode (`smart` is the reserved intelligent driver;
    /// `rigid` runs the mechanical pass directly).
    #[arg(long = "loop", value_enum, default_value_t = SpecRefineLoopMode::Smart)]
    pub loop_mode: SpecRefineLoopMode,

    /// Output directory where spec suites live.
    #[arg(long, default_value = "specs")]
    pub output_dir: PathBuf,

    /// Project name whose subsystem(s) should be consolidated.
    #[arg(long)]
    pub project_name: Option<String>,

    /// Consolidation model/agent candidates (defaults to the discovered set).
    #[arg(long, value_delimiter = ',', value_name = "SPEC")]
    pub reviewers: Option<Vec<String>>,

    /// Also consider local agents.
    #[arg(long)]
    pub with_agents: bool,

    /// Only use local agents.
    #[arg(long, conflicts_with = "with_agents")]
    pub only_agents: bool,

    /// Refinement domain (see [`RefinementDomain`]). `ah spec consolidate` leaves
    /// it `Spec`; `ah research consolidate` sets it `Research`.
    #[arg(skip)]
    pub(crate) domain: RefinementDomain,
}

impl SpecConsolidateArgs {
    /// Execute `ah spec consolidate`.
    ///
    /// The pass runs as the ah-lib `spec-consolidate` loop in EVERY domain.
    /// It is a full campaign step, not a side effect: it records a
    /// dedicated round in the durable ledger (the `consolidation_passes` counter
    /// is what tells the convergence gate a subsystem has been consolidated), it
    /// holds every rewritten document to the design-as-planned voice lint and
    /// the gutting floor, and it commits per the delivery mode — the three
    /// things `runConsolidationPass` in `ah-lib/loops/refinement.ts` does and the
    /// earlier TypeScript pass did not. All three are held by
    /// `ah-lib/tests/consolidate-is-not-a-review.test.ts`, which drives the real
    /// pass with only the model session and the native seams doubled.
    ///
    /// The domain no longer decides WHETHER to route, only which router:
    /// `self.domain.workflow()` picks `spec`, `research` or `plan`, and all
    /// three hand the same loop the same flags with a different `--domain`.
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        self.run_via_engine(config, ah_lib).await
    }

    async fn run_via_engine(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let command = format!("`ah {} consolidate`", self.domain.workflow());
        let project_name = self.project_name.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "{command} requires --project-name so it can locate the documents \
                 and refinement ledger."
            )
        })?;
        let project_dir = self.output_dir.join(&project_name);
        if !project_dir.exists() {
            anyhow::bail!("Directory does not exist: {}", project_dir.display());
        }
        let refine_args = self.to_refine_args(&project_name);
        let roster = refine_args.resolve_forwarded_reviewer_roster(&command, config).await?;
        let ledger_path = refine_args.bootstrap_refinement(&project_dir, None).await?;
        let ledger_abs = dunce::canonicalize(&ledger_path).unwrap_or_else(|_| ledger_path.clone());
        let ledger_root = ledger_abs.parent().ok_or_else(|| {
            anyhow::anyhow!("invalid refinement ledger path: {}", ledger_abs.display())
        })?;
        let project_abs = dunce::canonicalize(&project_dir).unwrap_or_else(|_| project_dir.clone());
        let repo_root = infer_refinement_repo_root(&project_dir)?;

        let mut args = vec!["consolidate".to_string()];
        args.push(format!("--project-name={project_name}"));
        args.push(format!(
            "--output-dir={}",
            self.output_dir.to_string_lossy()
        ));
        args.push(format!("--project-dir={}", project_abs.to_string_lossy()));
        args.push(format!("--ledger-root={}", ledger_root.to_string_lossy()));
        // A standalone consolidation commits its collapse, exactly as the
        // in-loop cadence does.
        args.push(format!("--delivery={}", DeliveryMode::Commit.label()));
        // A consolidation pass is mechanical collapse, not open-ended design
        // thought, so it runs instant — matching the native pass.
        args.push("--instant".to_string());
        // The roster travels so the pass runs against the models the operator
        // chose, and so `resolve_forwarded_reviewer_roster` refuses a campaign
        // with no usable provider before any work starts. It does NOT reach the
        // ledger: the round the pass records carries an EMPTY `:reviewers:`,
        // because a provider that rewrote a document did not review it, and
        // `:reviewers:` is the gate's "≥2 clean independent reviewers" signal.
        // Recording the roster there let two consolidation passes over two
        // providers stamp `:status: completed` with no review having happened.
        args.push(format!("--reviewers={}", roster.join(",")));
        if self.with_agents {
            args.push("--with-agents".to_string());
        }
        if self.only_agents {
            args.push("--only-agents".to_string());
        }
        if let Some(glob) = &self.bundle_glob {
            args.push(glob.clone());
        }

        crate::exec_cmd::ExecArgs::for_workflow(self.domain.workflow(), args)
            .run(&repo_root, config, ah_lib)
            .await
    }

    /// The shared [`SpecRefineArgs`] this command's bootstrap and native pass
    /// run through, so the standalone command records into the same ledger and
    /// picks reviewers the same way as a refine round.
    fn to_refine_args(&self, project_name: &str) -> SpecRefineArgs {
        SpecRefineArgs {
            bundle_glob: self.bundle_glob.clone(),
            loop_mode: self.loop_mode,
            agent: "claude".to_string(),
            pin_agent: false,
            model: None,
            working_copy: ah_fs_snapshots::WorkingCopyMode::InPlace,
            delivery: DeliveryMode::Commit,
            delivery_branch_suffix: None,
            remote_server: None,
            dry_run: false,
            output_dir: self.output_dir.clone(),
            project_name: Some(project_name.to_string()),
            browser: None,
            browser_profile: None,
            timeout: None,
            guidance: None,
            reviewers: self.reviewers.clone(),
            with_agents: self.with_agents,
            only_agents: self.only_agents,
            deep_research: false,
            deep_think: false,
            instant: true,
            until_converged: false,
            rounds: Some(1),
            review_only: false,
            reuse_reviews: false,
            apply_findings: None,
            auto_answer: None,
            domain: self.domain,
            repo_flag: None,
        }
    }
}

/// Arguments for `ah spec status`.
#[derive(Args, Clone)]
#[command(about = "Render the spec refinement ledger status dashboard")]
pub struct SpecStatusArgs {
    /// Optional subsystem bundle selector.
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Output directory where spec suites live.
    #[arg(long, default_value = "specs")]
    pub output_dir: PathBuf,

    /// Project name whose refinement ledger should be rendered.
    #[arg(long)]
    pub project_name: Option<String>,

    /// Refinement domain (see [`RefinementDomain`]). `ah spec status` leaves it
    /// `Spec`; `ah research status` sets it `Research` to locate the
    /// `.feature-discovery` coverage ledger.
    #[arg(skip)]
    pub(crate) domain: RefinementDomain,
}

/// Arguments for `ah spec bootstrap-index`.
///
/// A thin wrapper over [`bootstrap_index::bootstrap_index`]: it resolves the
/// workspace (`--workspace`, else the effective `--repo`, else the current
/// directory), the effective `[manager_agent.context]` paths and the runtime
/// manager-journal schema (through the ah-lib chain, so `--ah-lib-overlay`
/// applies) and the user's Git global excludes file, and reports the outcome.
/// The contract is
/// `specs/Spec-Index-Agent.md` § "ah spec bootstrap-index".
#[derive(Args, Clone)]
#[command(
    about = "Generate or refresh the deterministic Workspace Index and initialize the Manager Journal standing state",
    after_help = r#"EXAMPLES:
    # Index the current workspace into manager_agent.context.workspace-index-path
    ah spec bootstrap-index

    # Index another workspace into an explicit file
    ah spec bootstrap-index --workspace ../my-workspace --output /tmp/index.md
"#
)]
pub struct SpecBootstrapIndexArgs {
    /// Workspace root to scan (default: the effective --repo directory,
    /// otherwise the current working directory).
    #[arg(long, value_name = "PATH")]
    pub workspace: Option<PathBuf>,

    /// Index output file; a relative path resolves from the workspace root
    /// (default: manager_agent.context.workspace-index-path).
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// The top-level `ah --repo`, carried in by [`SpecArgs::with_repo_flag`].
    #[arg(skip)]
    pub repo_flag: Option<String>,
}

impl SpecBootstrapIndexArgs {
    /// Run the generator and print a one-line summary per output.
    pub fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        use ah_domain_types::manager_journal::{SCHEMA_ASSET, load_schema};
        use bootstrap_index::{IndexWrite, StandingStateWrite};

        let workspace = match (self.workspace, self.repo_flag) {
            (Some(workspace), _) => workspace,
            (None, Some(repo)) => PathBuf::from(repo),
            (None, None) => {
                std::env::current_dir().context("cannot determine the current directory")?
            }
        };
        let context = config.manager_agent().map(|agent| agent.context.clone()).unwrap_or_default();
        let journal_schema = || -> std::result::Result<oq_core::Schema, String> {
            let text = ah_lib
                .load_path(SCHEMA_ASSET)
                .map_err(|error| format!("resolving ah-lib {SCHEMA_ASSET}: {error}"))?;
            load_schema(&text).map_err(|error| format!("invalid ah-lib {SCHEMA_ASSET}: {error}"))
        };
        let outcome = bootstrap_index::bootstrap_index(&bootstrap_index::BootstrapIndexRequest {
            workspace,
            output: self.output,
            context: &context,
            journal_schema: &journal_schema,
            // The user's Git global excludes, as `git status` would apply them.
            global_excludes: bootstrap_index::global_excludes_path(),
        })?;

        let index = match outcome.index {
            IndexWrite::Created => "created",
            IndexWrite::Replaced => "refreshed",
        };
        println!(
            "Workspace Index {index}: {} ({} repositories, {} specifications)",
            outcome.index_path.display(),
            outcome.repositories,
            outcome.specifications
        );
        let standing = match outcome.standing_state {
            StandingStateWrite::Created => "created",
            StandingStateWrite::Retained => "retained",
        };
        println!(
            "Standing state {standing}: {}",
            outcome.standing_state_path.display()
        );
        Ok(())
    }
}

/// Arguments for `ah spec bundle` — the refinement loop's bundle-resolution
/// sub-tool.
///
/// Which units a project refines is a project-configuration question, not a loop
/// question: a repository with configured bundles refines those (packed by
/// `ah bundle`, selected by the glob), and a repository without them refines a
/// single synthesized `full-spec` pack over the project's documents. Both halves
/// are [`resolve_refinement_bundles`], so a campaign started from the CLI and a
/// campaign resumed by a loop work on the same units under the same names — and
/// the ledger they both write is keyed by those names.
#[derive(Args, Clone)]
#[command(
    hide = true,
    about = "Resolve and write the refinement bundles for a project"
)]
pub struct SpecBundleArgs {
    /// Directory the project's specification documents live in.
    #[arg(long, value_name = "DIR")]
    pub project_dir: PathBuf,

    /// Directory each resolved bundle is written to as `<name>.md`.
    #[arg(long, value_name = "DIR")]
    pub out_dir: PathBuf,

    /// Optional bundle selector.
    #[arg(value_name = "BUNDLE_GLOB")]
    pub bundle_glob: Option<String>,
}

impl SpecBundleArgs {
    pub fn run(self, config: &Config) -> Result<()> {
        let bundles = config.bundles().cloned().unwrap_or_default();
        let selected =
            resolve_refinement_bundles(self.bundle_glob.as_deref(), &bundles, &self.project_dir)?;
        std::fs::create_dir_all(&self.out_dir).with_context(|| {
            format!(
                "Failed to create bundle directory {}",
                self.out_dir.display()
            )
        })?;
        let mut names = Vec::new();
        for (name, content) in &selected {
            let path = self.out_dir.join(format!("{name}.md"));
            std::fs::write(&path, content)
                .with_context(|| format!("Failed to write {}", path.display()))?;
            names.push(name.clone());
        }
        // The names travel as JSON on the last stdout line: a loop needs the
        // resolved set, and a bundle name is free-form enough that a plain
        // newline list would be ambiguous.
        println!("{}", serde_json::to_string(&names)?);
        Ok(())
    }
}

/// Arguments for `ah spec record-round` — the refinement loop's ledger-write
/// sub-tool.
///
/// The durable ledger's on-disk shape is the convergence gate's substrate: the
/// round block, the subsystem's re-derived `:convergence_verdict:`/`:status:`,
/// and the progress rollups are all written by one function
/// ([`record_round_in_ledger`]). A loop that emitted the org text itself would
/// be a second writer for a format the native reader, `ah spec status` and the
/// gate all depend on, so the write stays here and the loop calls it. Everything
/// ABOVE the write — which reviewers ran, how many findings survived triage,
/// whether a consolidation pass ran — is the loop's to decide and arrives as
/// arguments.
#[derive(Args, Clone)]
#[command(
    hide = true,
    about = "Record one refinement round in the durable ledger"
)]
pub struct SpecRecordRoundArgs {
    /// Path to the refinement ledger to append to.
    #[arg(long, value_name = "PATH")]
    pub ledger: PathBuf,

    /// Subsystem bundle the round covered.
    #[arg(long, value_name = "NAME")]
    pub bundle: String,

    /// Packed bundle content, used to seed the subsystem milestone the first
    /// time a bundle is recorded. Absent is fine for a resumed subsystem.
    #[arg(long, value_name = "PATH")]
    pub bundle_file: Option<PathBuf>,

    /// Distinct reviewer perspective keys that produced the round.
    #[arg(long, value_delimiter = ',', value_name = "KEYS")]
    pub reviewers: Vec<String>,

    /// Findings the un-primed triage accepted as genuinely new.
    #[arg(long, default_value_t = 0, value_name = "N")]
    pub new_must_fix: usize,

    /// Single-source-of-truth keys this round made contradictory.
    #[arg(long, default_value_t = 0, value_name = "N")]
    pub contradictions_introduced: usize,

    /// Open frame challenges the round's frame-challenge lens left standing.
    #[arg(long, default_value_t = 0, value_name = "N")]
    pub frame_challenges: usize,

    /// Consolidation passes folded into the round.
    #[arg(long, default_value_t = 0, value_name = "N")]
    pub consolidation_passes: usize,

    /// Commit the round checkpointed at, if any.
    #[arg(long, value_name = "SHA")]
    pub checkpoint_commit: Option<String>,

    /// Summary line for one accepted finding (repeatable).
    #[arg(long = "accepted", value_name = "SUMMARY")]
    pub accepted: Vec<String>,
}

impl SpecRecordRoundArgs {
    pub fn run(self) -> Result<()> {
        let bundle_content = match &self.bundle_file {
            Some(path) => std::fs::read_to_string(path)
                .with_context(|| format!("Failed to read bundle file {}", path.display()))?,
            None => String::new(),
        };
        // The verdict written here is a placeholder: `refresh_subsystem_progress`
        // re-derives it from the four-signal gate over the whole subsystem
        // section, so a loop cannot record a convergence the ledger does not
        // support.
        record_round_in_ledger(
            &self.ledger,
            &self.bundle,
            &bundle_content,
            &LedgerRoundRecord {
                reviewers: self.reviewers.clone(),
                new_must_fix_count: self.new_must_fix,
                contradictions_introduced: self.contradictions_introduced,
                frame_challenge_open_count: self.frame_challenges,
                consolidation_passes: self.consolidation_passes,
                convergence_verdict: "needs_changes".to_string(),
                checkpoint_commit: self.checkpoint_commit.clone(),
                accepted_summaries: self.accepted.clone(),
            },
        )?;
        // Report the gate's own reading back, so the loop never has to guess
        // whether the round it just recorded closed the subsystem.
        let converged = subsystem_is_converged(&self.ledger, &self.bundle)?;
        println!(
            "{}",
            if converged {
                "converged"
            } else {
                "needs_changes"
            }
        );
        Ok(())
    }
}

/// Arguments for `ah spec checkpoint` — the refinement loop's delivery-aware
/// commit sub-tool.
///
/// `--delivery` governs *how applied edits reach the operator*, and the campaign
/// front-end has already prepared the working copy for it (creating/switching to
/// the dedicated branch for `branch`/`pr`). What is left per round is the commit
/// itself, which stays native because it is the same git contract every other
/// campaign surface uses and because `no-commit` must record the
/// [`NO_COMMIT_CHECKPOINT_SENTINEL`] rather than a sha.
#[derive(Args, Clone)]
#[command(
    hide = true,
    about = "Commit one refinement round's applied edits per the delivery mode"
)]
pub struct SpecCheckpointArgs {
    /// Repository/working directory the commit is made in.
    #[arg(long, value_name = "DIR")]
    pub project_dir: PathBuf,

    /// Commit message.
    #[arg(long, value_name = "TEXT")]
    pub message: String,

    /// Delivery policy for the applied edits.
    #[arg(long, value_enum, default_value_t = DeliveryMode::Commit)]
    pub delivery: DeliveryMode,

    /// Files the round touched.
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,
}

impl SpecCheckpointArgs {
    /// The token this checkpoint records in the round's `checkpoint_commit`
    /// ledger field: a real sha for the committing modes, the
    /// [`NO_COMMIT_CHECKPOINT_SENTINEL`] for `no-commit`.
    ///
    /// Split out from [`Self::run`] because THIS is the delivery policy, and the
    /// policy is the reason the sub-tool stayed native when M26 retired the rest
    /// of the round. `run` does nothing but print what this returns, which is
    /// exactly the string `checkpoint()` in `ah-lib/loops/refinement.ts` reads
    /// back off stdout — so a test that asserts on the token asserts on the
    /// value the shipped loop records, without capturing a process's output.
    fn checkpoint_token(&self) -> Result<String> {
        if self.delivery == DeliveryMode::NoCommit {
            return Ok(NO_COMMIT_CHECKPOINT_SENTINEL.to_string());
        }
        if self.paths.is_empty() {
            anyhow::bail!("`ah spec checkpoint` needs at least one path to commit");
        }
        let refs: Vec<&Path> = self.paths.iter().map(PathBuf::as_path).collect();
        default_git_commit(&self.project_dir, &self.message, &refs)
    }

    pub fn run(self) -> Result<()> {
        println!("{}", self.checkpoint_token()?);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum SpecRefineLoopMode {
    Rigid,
    Agentic,
    Smart,
}

impl SpecRefineLoopMode {
    /// Human-readable label for `--dry-run` output and reporting.
    fn label(self) -> &'static str {
        match self {
            SpecRefineLoopMode::Rigid => "rigid",
            SpecRefineLoopMode::Agentic => "agentic",
            SpecRefineLoopMode::Smart => "smart",
        }
    }
}

/// How a refinement campaign delivers the findings it applies to the working
/// copy. This is orthogonal to `--working-copy` (which governs where the
/// campaign *runs* — in-place vs an isolated overlay/worktree). `--delivery`
/// governs how the applied edits reach the operator once a round has edited the
/// specs: committed to the current branch, left uncommitted for review, or
/// routed to a dedicated branch / pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, ValueEnum)]
pub enum DeliveryMode {
    /// Apply, then commit each round's edits to the current branch/working copy
    /// (the historical behavior).
    #[default]
    Commit,
    /// Apply the edits to the working copy but do NOT commit — leave the changes
    /// staged for the operator to review/commit manually. The ledger still
    /// records the round; the checkpoint just skips the git commit.
    NoCommit,
    /// Create/switch to a dedicated refinement branch at campaign start and
    /// commit each round there instead of the current branch.
    Branch,
    /// Same as `branch`, and after the campaign prepare a pull request (open via
    /// `gh pr create` when available, else print the exact command / branch to
    /// push). Best-effort: a missing `gh` degrades to `branch` behavior.
    Pr,
}

impl DeliveryMode {
    /// Human-readable label for `--dry-run` output and reporting.
    fn label(self) -> &'static str {
        match self {
            DeliveryMode::Commit => "commit",
            DeliveryMode::NoCommit => "no-commit",
            DeliveryMode::Branch => "branch",
            DeliveryMode::Pr => "pr",
        }
    }

    /// Whether this mode routes commits onto a dedicated refinement branch
    /// (created/switched to at campaign start) rather than the current branch.
    fn uses_branch(self) -> bool {
        matches!(self, DeliveryMode::Branch | DeliveryMode::Pr)
    }
}

/// Sentinel `checkpoint_commit` value recorded when `--delivery no-commit`
/// applies a round's edits without creating a git commit. The ledger keeps the
/// round on the record while making clear no commit backs it.
const NO_COMMIT_CHECKPOINT_SENTINEL: &str = "(no-commit)";

/// The refinement domain the shared runtime is driving.
///
/// M7 generalizes the `ah spec refine` runtime to `ah research refine`:
/// **completeness (research) is the analogue of soundness (specs)**. The ledger
/// machinery, four-signal gate, per-round checkpoint discipline, consolidation,
/// and contradiction detection are all domain-agnostic — they operate over
/// generic "subsystems", "reviewers", "must-fix findings", and "convergence".
/// Only three things vary by domain, all captured here:
///
/// - the durable ledger root (`.spec-refinement` vs `.feature-discovery`) and
///   ledger title;
/// - the review-dispatch prompt persona/lens (an external design *reviewer*
///   probing for soundness gaps vs a *facet angle* probing for completeness /
///   feature-coverage gaps);
/// - the agentic driver workflow file (`subagent-spec-refinement.md` vs
///   `subagent-feature-discovery.md`).
///
/// The gate mapping is exact: feature-gap ↔ must-fix, facet ↔ reviewer,
/// completeness ↔ convergence. A round that surfaces a new feature/coverage gap
/// is the completeness analogue of a round that surfaces a new must-fix; a facet
/// angle going clean is the analogue of a reviewer going clean; the completeness
/// gate is the same four-signal convergence gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) enum RefinementDomain {
    /// `ah spec refine`: drive a spec suite to the soundness convergence gate.
    #[default]
    Spec,
    /// `ah research refine`: drive a feature catalog to the completeness gate.
    Research,
    /// `ah plan refine`: drive a milestone plan to its coherence gate
    /// (dependency soundness, verification coverage, priority ordering, full
    /// goal coverage). Coherence is the plan-domain analogue of soundness /
    /// completeness — the same four-signal gate over "coherence gaps".
    Plan,
}

impl RefinementDomain {
    /// Directory (relative to the spec/features parent) holding the ledger.
    pub(crate) fn ledger_dir(self) -> &'static str {
        match self {
            Self::Spec => ".spec-refinement",
            Self::Research => ".feature-discovery",
            Self::Plan => ".plan-refinement",
        }
    }

    /// Human title for a freshly-created ledger.
    fn ledger_title(self) -> &'static str {
        match self {
            Self::Spec => "Spec Refinement Ledger",
            Self::Research => "Feature Discovery Coverage Ledger",
            Self::Plan => "Plan Refinement Ledger",
        }
    }

    /// The command name printed in the ledger `:generated_by:` field.
    fn generated_by(self) -> &'static str {
        match self {
            Self::Spec => "ah spec refine",
            Self::Research => "ah research refine",
            Self::Plan => "ah plan refine",
        }
    }

    /// Default review persona/lens when the caller supplies none.
    fn default_reviewer_persona(self) -> &'static str {
        match self {
            Self::Spec => "design reviewer",
            Self::Research => "completeness facet angle",
            Self::Plan => "milestone-plan coherence reviewer",
        }
    }

    /// The agentic driver workflow file under `ah-lib/workflows/`.
    fn driver_workflow(self) -> &'static str {
        match self {
            Self::Spec => "ah-lib/workflows/subagent-spec-refinement.md",
            Self::Research => "ah-lib/workflows/subagent-feature-discovery.md",
            Self::Plan => "ah-lib/workflows/subagent-plan-refinement.md",
        }
    }

    /// The workflow this domain's campaigns run as — `ah exec <workflow> refine`.
    ///
    /// This is what REPLACED `matches!(self.domain, RefinementDomain::Spec)` as
    /// the routing condition. Routing used to be a question of *whether* a
    /// domain had somewhere to go; now every domain has a router, and all three
    /// routers hand the same three loop scripts the same flags with a different
    /// `--domain`. So the decision is no longer a predicate over one variant —
    /// it is a total function over the domain, and the `match` below is
    /// exhaustive with no wildcard arm on purpose: a fourth domain must NAME its
    /// workflow rather than inherit the spec one, and the compiler is what
    /// enforces that rather than a reviewer noticing.
    pub(crate) fn workflow(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Research => "research",
            Self::Plan => "plan",
        }
    }

    /// Every domain, for tests and for callers that must cover all of them.
    #[cfg(test)]
    pub(crate) const ALL: [Self; 3] = [Self::Spec, Self::Research, Self::Plan];
}

impl SpecNewArgs {
    /// Default per-service timeout for spec generation and review dispatches
    /// (1 hour). This is an upper bound, not a fixed wait — a deep-think review
    /// of a large spec bundle can legitimately take several minutes, and Deep
    /// Research longer, so the default is generous enough not to cut a slow
    /// reviewer off mid-answer. Override with `--timeout`.
    const SPEC_TIMEOUT: u64 = 3600;

    /// Execute `ah spec new` by handing the generation pipeline to the
    /// workflow engine.
    ///
    /// The pipeline itself lives in `ah-lib/loops/rigid/spec-new.ts`: which
    /// documents the suite contains, which template each is generated from,
    /// and where they are written are all things an operator should be able to
    /// change without rebuilding `ah`. This side only normalises the flags.
    pub async fn run(self, config: &Config, ah_lib: &AhLib, json: bool) -> Result<()> {
        // The detach decision, resolved through the one helper every launching
        // command uses, and taken BEFORE any generation work: a detached
        // launch must cost the caller a liveness grace, not a round. The child
        // re-execs this same argv with `AH_DETACHED_CHILD` set, which is what
        // stops it detaching again, and it settles the session this launcher
        // registered and printed.
        let work = crate::detach::DetachableWork {
            command: crate::common_agent_flags::DETACH_SPEC,
            flags: self.detach,
            repo_root: std::env::current_dir().ok(),
            summary: self.description.clone().unwrap_or_default(),
            agent: self
                .agent
                .as_deref()
                .and_then(ah_domain_types::AgentSoftware::from_str_flexible),
            json,
            branch: None,
            continuous_snapshots: None,
            final_message: None,
            // This command takes no `--priority`; its session starts at normal.
            priority: None,
            description: None,
            name: None,
            manager: None,
            payload_fields: serde_json::Map::new(),
        };
        crate::detach::run_detachable(work, self.run_in_this_process(config, ah_lib)).await
    }

    async fn run_in_this_process(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let mut args = vec!["new".to_string()];

        if self.quick {
            args.push("--quick".to_string());
        }
        if self.deep {
            args.push("--deep".to_string());
        }
        args.push(format!(
            "--output-dir={}",
            self.output_dir.to_string_lossy()
        ));
        if let Some(name) = &self.project_name {
            args.push(format!("--project-name={name}"));
        }
        if let Some(features) = &self.from_features {
            args.push(format!("--from-features={}", features.to_string_lossy()));
        }
        // The campaign agent. Forwarded whenever it is named — `--quick` reads
        // it as inert rather than as an error, because an operator who pins an
        // agent across a `--quick` then `--deep` pair should not have to
        // remember which of the two consumes it.
        if let Some(agent) = &self.agent {
            args.push(format!("--agent={agent}"));
        }
        if let Some(service) = &self.service {
            args.push(format!("--service={service}"));
        }
        if self.all {
            args.push("--all".to_string());
        }
        if self.with_agents {
            args.push("--with-agents".to_string());
        }
        if self.only_agents {
            args.push("--only-agents".to_string());
        }
        if let Some(include) = &self.include {
            args.push(format!("--include={}", include.join(",")));
        }
        if let Some(exclude) = &self.exclude {
            args.push(format!("--exclude={}", exclude.join(",")));
        }
        if self.allow_login {
            args.push("--allow-login".to_string());
        }
        if let Some(profile) = &self.browser_profile {
            args.push(format!("--browser-profile={profile}"));
        }
        if let Some(timeout) = self.timeout {
            args.push(format!("--timeout={timeout}"));
        }
        if self.stream {
            args.push("--stream".to_string());
        }
        if self.no_stream {
            args.push("--no-stream".to_string());
        }
        if let Some(description) = &self.description {
            args.push(description.clone());
        }

        // Generation asks providers through the SDK, so it needs the daemon.
        // `--deep`'s handoff into the refinement campaign is the loop's own
        // decision — it emits `@run-script` — so this side stays a pure flag
        // normaliser and the project name is derived in exactly one place.
        let exec = crate::exec_cmd::ExecArgs::for_workflow("spec", args);
        let repo_root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        exec.run(&repo_root, config, ah_lib).await
    }
}

impl SpecRefineArgs {
    /// Whether this `ah <domain> refine` invocation runs through the workflow
    /// engine.
    ///
    /// The DOMAIN IS NOT IN IT, and that absence is the milestone. It used to
    /// open with `matches!(self.domain, RefinementDomain::Spec)` because
    /// Research and Plan had nowhere to route TO — `research.ts` and `plan.ts`
    /// carried no `refine` action at all. They do now, and all three routers
    /// hand the same three loop scripts the same flags with a different
    /// `--domain`, so the domain no longer decides WHETHER a campaign reaches
    /// the shared engine. It survives only as `self.domain.workflow()`, which
    /// decides WHICH router, exhaustively and with no default.
    ///
    /// What stays native is narrower than a loop mode and is the same in all
    /// three domains:
    ///
    /// - `--dry-run`, whose second half is the per-reviewer × per-bundle
    ///   dispatch preview — enumerable only from native provider discovery.
    /// - `--review-only` / `--apply-findings`, the primed-evaluator sub-tools a
    ///   supervisor calls. They are single mechanical steps with their own
    ///   ledger and apply contracts, not campaigns.
    ///
    /// Spelled as one predicate rather than inline so the routing decision has a
    /// single home and can be asserted for every domain without a daemon, a node
    /// interpreter or a provider.
    /// Whether this invocation is one of the supervisor's mechanical sub-tools
    /// (`--review-only`, `--apply-findings`) rather than a campaign. A sub-tool's
    /// body does not depend on `--loop`.
    fn runs_as_sub_tool(&self) -> bool {
        self.review_only || self.apply_findings.is_some()
    }

    fn refine_routes_through_the_engine(&self) -> bool {
        !self.dry_run && !self.review_only && self.apply_findings.is_none()
    }

    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let project_name = self.project_name.clone().ok_or_else(|| {
            anyhow::anyhow!(
                "`ah spec refine` currently requires --project-name so it can create or resume \
                 the refinement ledger."
            )
        })?;
        let project_dir = self.output_dir.join(&project_name);
        let ledger_path = self.bootstrap_refinement(&project_dir, None).await?;

        if self.refine_routes_through_the_engine() {
            return match self.loop_mode {
                // The supervising-agent campaign: the loop renders the driver
                // playbook and hands the launch back through `@launch-supervisor`.
                SpecRefineLoopMode::Agentic => {
                    self.run_supervisor_campaign_via_engine(config, ah_lib, &ledger_path).await
                }
                // The two FIXED-loop modes. `smart` is the fixed loop with a
                // Manager heartbeat between rounds, per Axis A in
                // `milestones/Adaptive-Execution-Loops.milestones.org` ("fixed
                // loop + a mostly-stateless Manager injecting judgment",
                // explicitly distinct from `agentic`'s "no fixed loop"), and its
                // M4 deliverable, "run the fixed loop with Manager heartbeats
                // supervising it". Both share the same round and the same
                // guardrails; only the between-round judgement differs.
                SpecRefineLoopMode::Rigid | SpecRefineLoopMode::Smart => {
                    self.run_fixed_loop_via_engine(config, ah_lib, &project_dir, &ledger_path).await
                }
            };
        }

        // `--review-only` and `--apply-findings` are single mechanical sub-tools,
        // not campaigns, so the loop mode does not choose their body. Before this
        // arm existed a `--review-only` that did not also say `--loop rigid` fell
        // into the agentic arm below and launched a whole supervising-agent
        // campaign — from inside the supervisor that had asked for one review.
        if self.runs_as_sub_tool() {
            return self.run_rigid_round(config, &project_dir, &ledger_path).await;
        }

        match self.loop_mode {
            SpecRefineLoopMode::Rigid => {
                self.run_rigid_round(config, &project_dir, &ledger_path).await
            }
            SpecRefineLoopMode::Agentic | SpecRefineLoopMode::Smart => {
                // The NATIVE supervising-agent campaign, reached only by the
                // surfaces the block above did not route. Both modes arrive here
                // together because the native campaign is the same one for both;
                // the only difference is the relaunch watchdog's completion
                // probe, chosen per mode by `agentic_completion_probe`: Agentic
                // trusts the supervisor's natural turn-end (pure crash-resume,
                // `None`), while Smart hands it the ledger convergence gate so
                // the supervisor is relaunched until the ledger converges.
                //
                // What still reaches it, and why:
                //
                // - `--dry-run` for both modes, whose second half is the
                //   per-reviewer × per-bundle dispatch preview — enumerable only
                //   from native provider discovery.
                // - `--review-only` / `--apply-findings`, the primed-evaluator
                //   sub-tools, which are single mechanical steps rather than
                //   campaigns.
                //
                // A routed campaign in ANY domain never gets here: `agentic`
                // goes to `run_supervisor_campaign_via_engine` and `smart` —
                // which is the fixed loop with a Manager heartbeat, not a
                // supervisor-plus-relaunch campaign — goes to
                // `run_fixed_loop_via_engine`.
                let routed = matches!(self.loop_mode, SpecRefineLoopMode::Agentic) && !self.dry_run;
                if !routed {
                    return self.run_agentic(config, ah_lib, &project_dir, &ledger_path).await;
                }
                self.run_supervisor_campaign_via_engine(config, ah_lib, &ledger_path).await
            }
        }
    }

    /// Hand the supervising-agent campaign to `ah exec spec refine`.
    ///
    /// Only flag normalisation happens here. Which playbook the supervisor is
    /// given, how its variables are substituted and which completion contract
    /// the mode implies are the loop's decisions; the launch knobs are forwarded
    /// verbatim so the loop can hand them straight back through
    /// `@launch-supervisor`, and process supervision stays native.
    async fn run_supervisor_campaign_via_engine(
        &self,
        config: &Config,
        ah_lib: &AhLib,
        ledger_path: &Path,
    ) -> Result<()> {
        let (repo_root, args) = self.supervisor_campaign_exec_args(ledger_path)?;
        crate::exec_cmd::ExecArgs::for_workflow(self.domain.workflow(), args)
            .run(&repo_root, config, ah_lib)
            .await
    }

    /// Hand a FIXED-loop campaign (`--loop rigid` / `--loop smart`) to
    /// `ah exec spec refine`.
    ///
    /// Delivery brackets the run rather than travelling into it. Creating or
    /// switching to the dedicated refinement branch and preparing the pull
    /// request are campaign-level WORKING-COPY operations — they happen once,
    /// before the first round and after the last — so they stay here beside
    /// `--working-copy`, and only the per-round commit crosses the seam (as
    /// `--delivery`, which `ah spec checkpoint` honours).
    async fn run_fixed_loop_via_engine(
        &self,
        config: &Config,
        ah_lib: &AhLib,
        project_dir: &Path,
        ledger_path: &Path,
    ) -> Result<()> {
        let roster = self.resolve_forwarded_reviewer_roster("`ah spec refine`", config).await?;
        let delivery_branch = self.prepare_delivery(project_dir)?;
        let (repo_root, mut args) = self.fixed_loop_exec_args(project_dir, ledger_path, &roster)?;
        args.extend(self.review_dispatch_args(
            &config.ask().cloned().unwrap_or_default(),
            &config.research().cloned().unwrap_or_default(),
        ));
        let result = crate::exec_cmd::ExecArgs::for_workflow(self.domain.workflow(), args)
            .run(&repo_root, config, ah_lib)
            .await;
        self.finalize_delivery(project_dir, delivery_branch.as_deref());
        result
    }

    /// The reviewer roster a routed campaign is handed, resolved HERE rather
    /// than defaulted inside the loop.
    ///
    /// The roster is the round's evidence and the thing the convergence gate
    /// counts, and `specs/Spec-Writing.md` refuses a convergence claim
    /// from correlated reviewers — "different model families where possible,
    /// and, failing that, the same model run with different framings". Provider
    /// discovery is what tells the two apart, it is a server-side decision, and
    /// it already lives here as `resolve_review_providers`. A loop left to
    /// default the roster on its own has no discovery to consult, so it would
    /// fall back to two personas on one hard-coded provider — passing the gate's
    /// count while quietly being the correlated case the count exists to defeat.
    ///
    /// So the discovered roster travels as `--reviewers`, exactly as an explicit
    /// one does, and "no providers available" fails here with the same message
    /// the native round gives rather than silently becoming a weaker campaign.
    async fn resolve_forwarded_reviewer_roster(
        &self,
        command: &str,
        config: &Config,
    ) -> Result<Vec<String>> {
        if let Some(reviewers) = &self.reviewers {
            return Ok(reviewers.clone());
        }

        let ask_config = config.ask().cloned().unwrap_or_default();
        let chat_services =
            provider_discovery::discover_chat_services(self.review_browser_profile(&ask_config));
        let agents = if self.with_agents || self.only_agents {
            provider_discovery::discover_agents(
                provider_discovery::AgentAuthPolicy::RequireLocalCredentials,
            )
            .await
        } else {
            Vec::new()
        };
        let providers = self.resolve_review_providers(
            chat_services,
            agents,
            &ask_config.service_preference_or_default(),
            &ask_config.agent_preference_or_default(),
        )?;
        if providers.is_empty() {
            anyhow::bail!("No available providers found for {command}.");
        }
        Ok(providers
            .into_iter()
            .map(|reviewer| reviewer.distinct_perspective_key)
            .collect())
    }

    /// The `ah exec spec refine …` invocation a fixed-loop campaign runs as.
    ///
    /// Split out for the same reason as the supervisor's: what this forwards IS
    /// the contract between the two sides. A reviewer roster, a modality or a
    /// delivery mode silently dropped here is a campaign that quietly refines
    /// with different evidence, a different depth of thought, or a different
    /// destination for its edits than the operator asked for.
    fn fixed_loop_exec_args(
        &self,
        project_dir: &Path,
        ledger_path: &Path,
        reviewers: &[String],
    ) -> Result<(PathBuf, Vec<String>)> {
        let project_name = self
            .project_name
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing project name for the refinement campaign"))?;
        let repo_root = infer_refinement_repo_root(project_dir)?;
        let project_abs =
            dunce::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
        let ledger_abs =
            dunce::canonicalize(ledger_path).unwrap_or_else(|_| ledger_path.to_path_buf());
        // The ledger root travels explicitly rather than being re-derived from
        // `--output-dir`: this side has already created the file, and the two
        // derivations must not be allowed to disagree about which ledger the
        // campaign resumes.
        let ledger_root = ledger_abs.parent().ok_or_else(|| {
            anyhow::anyhow!("invalid refinement ledger path: {}", ledger_abs.display())
        })?;

        let mut args = vec!["refine".to_string()];
        args.push(format!("--loop={}", self.loop_mode.label()));
        args.push(format!("--project-name={project_name}"));
        args.push(format!(
            "--output-dir={}",
            self.output_dir.to_string_lossy()
        ));
        args.push(format!("--project-dir={}", project_abs.to_string_lossy()));
        args.push(format!("--ledger-root={}", ledger_root.to_string_lossy()));
        args.push(format!("--delivery={}", self.delivery.label()));
        // The agent the campaign's own SESSIONS run — apply, voice repair,
        // consolidation and (in `smart`) the Manager heartbeat.
        //
        // Forwarded for the same reason `--reviewers` is: a session that names
        // no agent falls back to the daemon's default, so a fixed-loop campaign
        // started with `--agent codex` reviewed with codex and then edited the
        // documents with Claude and said nothing about it. The reviewer roster
        // is NOT that answer — it names one provider per LENS, and an editing
        // session is not a perspective — so the campaign agent travels on its
        // own, exactly as it already does for the agentic mode
        // (`supervisor_campaign_exec_args`).
        args.push(format!("--agent={}", self.agent));

        // Always forwarded, never left to the loop's own default: see
        // `resolve_forwarded_reviewer_roster`.
        if reviewers.is_empty() {
            anyhow::bail!(
                "a refinement campaign needs a reviewer roster; none was given and none was \
                 discovered"
            );
        }
        args.push(format!("--reviewers={}", reviewers.join(",")));
        if self.with_agents {
            args.push("--with-agents".to_string());
        }
        if self.only_agents {
            args.push("--only-agents".to_string());
        }
        // The review modality is the reviewer's depth of thought, and a campaign
        // run at a different depth is a different campaign.
        if self.deep_research {
            args.push("--deep-research".to_string());
        }
        if self.deep_think {
            args.push("--deep-think".to_string());
        }
        if self.instant {
            args.push("--instant".to_string());
        }
        if let Some(rounds) = self.rounds {
            args.push(format!("--rounds={rounds}"));
        }
        if self.until_converged {
            args.push("--until-converged".to_string());
        }

        if let Some(guidance) = &self.guidance {
            args.push(format!("--guidance={guidance}"));
        }
        if let Some(glob) = &self.bundle_glob {
            args.push(glob.clone());
        }

        Ok((repo_root, args))
    }

    /// The `ah exec spec …` invocation the supervising-agent campaign runs as,
    /// plus the repository root it runs in.
    ///
    /// Split out so the hand-off can be asserted without a daemon, a node
    /// interpreter, or an agent: what this function forwards IS the contract
    /// between the two sides, and a flag silently dropped here is a campaign
    /// that quietly runs with different isolation, a different consent boundary
    /// or a different ledger than the operator asked for.
    fn supervisor_campaign_exec_args(&self, ledger_path: &Path) -> Result<(PathBuf, Vec<String>)> {
        let project_name = self
            .project_name
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing project name for the refinement campaign"))?;
        let project_dir = self.output_dir.join(&project_name);
        let repo_root = infer_refinement_repo_root(&project_dir)?;
        let workspace = dunce::canonicalize(&repo_root).unwrap_or_else(|_| repo_root.clone());
        let ledger_abs =
            dunce::canonicalize(ledger_path).unwrap_or_else(|_| ledger_path.to_path_buf());
        // The ledger root travels explicitly rather than being re-derived from
        // `--output-dir`: this side has already created the file, and the two
        // derivations must not be allowed to disagree about which ledger the
        // campaign resumes.
        let ledger_root = ledger_abs.parent().ok_or_else(|| {
            anyhow::anyhow!("invalid refinement ledger path: {}", ledger_abs.display())
        })?;

        let mut args = vec!["refine".to_string()];
        args.push(format!("--loop={}", self.loop_mode.label()));
        args.push(format!("--project-name={project_name}"));
        args.push(format!(
            "--output-dir={}",
            self.output_dir.to_string_lossy()
        ));
        args.push(format!("--ledger-root={}", ledger_root.to_string_lossy()));
        args.push(format!("--workspace={}", workspace.to_string_lossy()));
        args.push(format!("--agent={}", self.agent));
        if self.pin_agent {
            args.push("--pin-agent".to_string());
        }
        if let Some(model) = &self.model {
            args.push(format!("--model={model}"));
        }
        args.push(format!("--working-copy={}", self.working_copy.as_str()));
        args.push(format!("--max-relaunches={SPEC_REFINE_MAX_RELAUNCHES}"));
        if let Some(remote) = &self.remote_server {
            args.push(format!("--remote-server={remote}"));
        }
        // The EXPLICIT set only: an unset boundary must let every inner command
        // resolve through its own precedence chain rather than being clobbered.
        if let Some(categories) = &self.auto_answer {
            let joined = categories.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
            if !joined.is_empty() {
                args.push(format!("--auto-answer={joined}"));
            }
        }
        // The review knobs reach the supervisor as instructions, not flags: it
        // is the supervisor that dispatches the reviews (`supervisor_guidance`).
        args.push(format!(
            "--guidance={}",
            self.supervisor_guidance(&project_name)
        ));
        if let Some(glob) = &self.bundle_glob {
            args.push(glob.clone());
        }

        Ok((repo_root, args))
    }

    /// `--loop agentic` (default) AND `--loop smart`: reuse the `ah implement`
    /// agentic runtime to launch a supervising agent that drives the refinement
    /// campaign live via `ah spec` sub-tools. The supervisor reads all specs,
    /// dispatches independent reviewers (`ah spec refine --review-only`), JUDGES
    /// the findings under full cross-spec understanding, and applies the accepted
    /// ones DIRECTLY with its own edit tools.
    ///
    /// Both modes share this supervising-agent flow; they differ ONLY in the
    /// relaunch watchdog's completion probe (chosen by `agentic_completion_probe`
    /// from `self.loop_mode`):
    ///
    /// - **Agentic** — the supervisor itself decides when the critical findings
    ///   are exhausted and ENDS ITS TURN NATURALLY. A clean supervisor exit ends
    ///   the command; the campaign is NOT relaunched merely because the mechanical
    ///   convergence gate has not flipped. The probe is `None`, so the watchdog is
    ///   PURE crash-resume.
    /// - **Smart** — the mechanical CONVERGENCE GATE decides the DETERMINISTIC
    ///   stop. The probe is the ledger-convergence gate, so after an unclean exit
    ///   the watchdog relaunches the supervisor until the ledger reports
    ///   convergence (driven by the review rounds `--review-only` records).
    ///
    /// In both cases the runtime supplies a shared campaign REST server and an
    /// external relaunch watchdog that RESUMES the supervisor after a CRASH (an
    /// unclean exit), so a session killed mid-turn stays resumable.
    async fn run_agentic(
        &self,
        config: &Config,
        ah_lib: &AhLib,
        project_dir: &Path,
        ledger_path: &Path,
    ) -> Result<()> {
        let project_name = self
            .project_name
            .clone()
            .ok_or_else(|| anyhow::anyhow!("missing project name for agentic refinement"))?;
        let repo_root = infer_refinement_repo_root(project_dir)?;
        let workspace = dunce::canonicalize(&repo_root).unwrap_or_else(|_| repo_root.clone());
        let ledger_abs =
            dunce::canonicalize(ledger_path).unwrap_or_else(|_| ledger_path.to_path_buf());

        let prompt = render_spec_refinement_driver_prompt(
            ah_lib,
            &project_name,
            &ledger_abs,
            &workspace,
            &self.agent,
            self.pin_agent,
            self.domain,
            Some(&self.supervisor_guidance(&project_name)),
        )?;

        if self.dry_run {
            println!(
                "=== Dry Run: {} spec-refinement campaign ===\n",
                self.loop_mode.label()
            );
            println!("Loop mode: {}", self.loop_mode.label());
            println!("Project: {project_name}");
            println!("Ledger: {}", ledger_abs.display());
            println!("Workspace: {}", workspace.display());
            println!("Supervising agent: {}", self.agent);
            println!("Working copy mode: {}", self.working_copy.as_str());
            println!("{}", self.delivery_dry_run_line());
            println!("\n--- BEGIN SPEC-REFINEMENT DRIVER PROMPT ---\n");
            println!("{prompt}");
            println!("\n--- END SPEC-REFINEMENT DRIVER PROMPT ---");

            // Additionally render what the supervisor's inner review sub-rounds
            // would dispatch: the resolved modality, reviewer roster, bundles,
            // and — per reviewer × bundle — the conceptual `ah ask …` / real
            // local-agent command plus the full review prompt. No supervisor,
            // browser, or agent is launched.
            let ctx = self.resolve_dry_run_context(config, project_dir, ledger_path).await;
            println!(
                "\n=== Inner review sub-round dispatches (would be driven by the supervisor) ===\n"
            );
            print!("{}", self.render_dispatch_dry_run(&ctx));

            println!("\n=== End of dry run (no supervisor was launched) ===");
            return Ok(());
        }

        // Ensure a shared campaign REST server (reused from the implement runtime)
        // and drive the supervisor under the relaunch watchdog. A CLEAN supervisor
        // exit ends the command immediately (the supervisor decided its turn was
        // done), so the watchdog only acts on an UNCLEAN exit — i.e. a crash. For
        // the AGENTIC loop we deliberately DO NOT wire the ledger-convergence gate
        // as the completion probe: doing so would keep relaunching the supervisor
        // after a crash until the mechanical gate flips, which is the SMART loop's
        // relaunch-until-converged behavior, not agentic. Passing `None` keeps the
        // watchdog as PURE crash-resume — a supervisor killed mid-turn is still
        // restarted (up to `max_relaunches`) and resumes off the durable ledger —
        // while a natural turn-end (clean exit) ends the command with no forced
        // relaunch. See `agentic_completion_probe` for the per-mode decision.
        let (campaign_api_url, campaign_server) =
            crate::implement::ensure_campaign_server(self.remote_server.as_deref())?;

        let ledger_for_probe = ledger_abs.clone();
        let ledger_gate = move || refinement_ledger_fully_converged(&ledger_for_probe);
        let is_complete = agentic_completion_probe(self.loop_mode, &ledger_gate);

        let result = crate::implement::launch_agentic_supervisor(
            &crate::implement::AgenticSupervisorLaunch {
                agent: &self.agent,
                model: self.model.as_deref(),
                working_copy: self.working_copy,
                pin_agent: self.pin_agent,
                workspace: &workspace,
                campaign_label: &format!("project={project_name}"),
                campaign_api_url: &campaign_api_url,
                prompt: &prompt,
                is_campaign_complete: is_complete,
                max_relaunches: SPEC_REFINE_MAX_RELAUNCHES,
                auto_answer: self.auto_answer.as_deref(),
            },
        );

        if let Some(mut child) = campaign_server {
            let _ = child.kill();
            let _ = child.wait();
        }

        result
    }

    async fn bootstrap_refinement(
        &self,
        project_dir: &Path,
        ledger_root_override: Option<&Path>,
    ) -> Result<PathBuf> {
        // In the Plan domain the artifact under refinement is a single
        // `.milestones.org` file, not a directory of spec `.md` files. The
        // agentic supervisor is authoritative (it drives coherence rounds and
        // records them via the shared ledger), so we create the campaign
        // project directory on demand rather than requiring a pre-existing spec
        // suite. Spec/Research keep the strict pre-existing-directory contract.
        if !project_dir.exists() {
            if matches!(self.domain, RefinementDomain::Plan) {
                std::fs::create_dir_all(project_dir).with_context(|| {
                    format!(
                        "Failed to create plan-refinement project directory: {}",
                        project_dir.display()
                    )
                })?;
            } else {
                anyhow::bail!("Spec directory does not exist: {}", project_dir.display());
            }
        }

        let project_name = self.project_name.as_deref().ok_or_else(|| {
            anyhow::anyhow!("missing project name for refinement ledger bootstrap")
        })?;
        // Root the ledger at `<project_dir>/../<ledger_dir>/` — a sibling one
        // level up from the project's spec directory. Use `project_dir` (not
        // `self.output_dir`, which is the projects-*parent*), so this matches
        // where the `ah plan` gate looks (`plan.rs` passes the project dir too).
        let ledger_path =
            refinement_ledger_path(project_name, project_dir, ledger_root_override, self.domain);
        let ledger_root = ledger_path.parent().ok_or_else(|| {
            anyhow::anyhow!("invalid refinement ledger path: {}", ledger_path.display())
        })?;
        std::fs::create_dir_all(ledger_root).with_context(|| {
            format!(
                "Failed to create refinement ledger directory: {}",
                ledger_root.display()
            )
        })?;
        if !ledger_path.exists() {
            std::fs::write(
                &ledger_path,
                initial_refinement_ledger(project_name, project_dir, self.domain),
            )
            .with_context(|| format!("Failed to write {}", ledger_path.display()))?;
            eprintln!("  Created: {}", ledger_path.display());
        } else {
            eprintln!("  Reusing: {}", ledger_path.display());
        }

        eprintln!(
            "  Entered refinement campaign for project `{}`{}",
            project_name,
            self.bundle_glob
                .as_deref()
                .map(|glob| format!(" (bundle selector: {glob})"))
                .unwrap_or_default()
        );

        Ok(ledger_path)
    }

    async fn run_rigid_round(
        &self,
        config: &Config,
        project_dir: &Path,
        ledger_path: &Path,
    ) -> Result<()> {
        // Dry-run: this is the deterministically-enumerable path, so render the
        // complete per-reviewer × per-bundle dispatch preview (modality, roster,
        // bundles, conceptual `ah ask …` / real local-agent command, and the
        // full review prompt) and return WITHOUT dispatching any browser or
        // agent work. No supervisor, browser, or agent is launched.
        if self.dry_run {
            let ctx = self.resolve_dry_run_context(config, project_dir, ledger_path).await;
            println!("=== Dry Run: rigid spec-refinement round ===\n");
            println!("Loop mode: rigid");
            if let Some(project) = &self.project_name {
                println!("Project: {project}");
            }
            println!("Ledger: {}", ledger_path.display());
            println!("{}", self.delivery_dry_run_line());
            print!("{}", self.render_dispatch_dry_run(&ctx));
            println!("\n=== End of dry run (no reviewers were dispatched) ===");
            return Ok(());
        }

        // `--apply-findings <evaluation.org>`: the SECOND half of the primed-
        // evaluator flow (the OPT-IN SCALE path). Parse the typed-org evaluation
        // document the cross-spec-primed supervisor wrote back, apply ONLY the
        // `:verdict: accept` findings through the existing guarded apply agent
        // (voice-repair + gutting-floor), and commit them per `--delivery`.
        if let Some(evaluation_path) = &self.apply_findings {
            return self.run_apply_findings(project_dir, evaluation_path).await;
        }

        // Everything below this line exists for `--review-only`, and only for it.
        //
        // A rigid `ah spec refine` that is not a dry run, not an `--apply-findings`
        // replay and not a `--review-only` dispatch is exactly
        // `refine_routes_through_the_engine()` — which `run` consults BEFORE
        // calling this function and which M26 made true in every domain. Such a
        // call is routed to `ah-lib/loops/refinement.ts` and never arrives here.
        //
        // M36 deleted the native round that used to sit at the bottom of this
        // function (`run_rigid_round_with_query`) along with its test corpus: the
        // nineteen `spec::tests` that reached their assertions through it now
        // assert against the TypeScript engine that runs — M21's read-reviewers-
        // only rule, the gutting floor, the design-voice lint, the off-topic
        // filter, the review isolation, the modality passthrough, the
        // consolidation pass, the gate-driven stop and the crash-resume, all in
        // `ah-lib/tests/` and `packages/workflow-sdk/tests/`. The three DELIVERY
        // modes were re-pointed at the seams that stayed native
        // (`prepare_delivery`, `finalize_delivery` and `SpecCheckpointArgs`),
        // which the routed campaign calls and the loop shells out to. M25's
        // malformed-block rule never came through the round at all — it tests
        // `parse_triaged_findings` directly, and that helper stays production-live
        // here via `--review-only`.
        //
        // So this is a hard invariant, not a fallback: reaching it means `run`'s
        // routing predicate and this function's guards disagree. Say so rather
        // than silently doing nothing.
        if !self.review_only {
            anyhow::bail!(
                "internal error: rigid `ah spec refine` reached the native round with \
                 --dry-run, --apply-findings and --review-only all unset. That combination \
                 routes to the TypeScript refinement engine (see \
                 `refine_routes_through_the_engine`) and must never reach this function."
            );
        }

        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();
        let browser_profile = self.review_browser_profile(&ask_config);
        let chat_services = provider_discovery::discover_chat_services(browser_profile);
        let agents = if self.with_agents || self.only_agents {
            provider_discovery::discover_agents(
                provider_discovery::AgentAuthPolicy::RequireLocalCredentials,
            )
            .await
        } else {
            Vec::new()
        };
        let providers = self.resolve_review_providers(
            chat_services,
            agents,
            &ask_config.service_preference_or_default(),
            &ask_config.agent_preference_or_default(),
        )?;

        if providers.is_empty() {
            anyhow::bail!("No available providers found for `ah spec refine`.");
        }

        let modality = self.resolve_review_modality();
        let query_config = QueryConfig {
            timeout_secs: self.review_timeout_secs(&research_config),
            stream: research_config.stream_enabled(),
            deep_research: modality.deep_research(),
            thinking_level: modality.thinking_level(),
            continuation: Default::default(),
            browser_engine: self.resolve_browser_engine()?,
            incognito: true,
            non_interactive: false,
            // The interactive CLI path: the operator's own agent
            // credentials are the credentials. A deployment that pins
            // agents at its LLM proxy does so through the ask endpoint.
            agent_llm_endpoint: None,
        };

        // `--review-only`: dispatch reviewers and emit a typed-org findings
        // document per bundle for the primed evaluator, then STOP (no apply, no
        // commit, no round recorded). First half of the primed-evaluator flow,
        // and — per the invariant checked above — the only way to get here.
        self.run_review_only(config, project_dir, ledger_path, &providers, &query_config)
            .await
    }

    /// `--apply-findings <evaluation.org>`: apply ONLY the `:verdict: accept`
    /// findings from a primed-evaluator evaluation document.
    ///
    /// This is the SCALE path: instead of the supervisor editing in-context, it
    /// hands off a typed-org evaluation document (see `emit_findings_org` /
    /// `parse_evaluation_org`) and this call replays its accepted verdicts
    /// through the SAME guarded apply agent the normal rigid round uses
    /// (`apply_findings_with_agent` — voice-repair loop + gutting floor) and
    /// commits per `--delivery`. Rejected/deferred findings are skipped; an empty
    /// accepted set is a clean no-op (not an error).
    async fn run_apply_findings(&self, project_dir: &Path, evaluation_path: &Path) -> Result<()> {
        let content = std::fs::read_to_string(evaluation_path).with_context(|| {
            format!(
                "failed to read evaluation document {}",
                evaluation_path.display()
            )
        })?;
        let accepted = select_accepted_findings(&content)?;

        if accepted.is_empty() {
            println!(
                "No accepted findings in {}; nothing to apply.",
                evaluation_path.display()
            );
            return Ok(());
        }

        // Concise per-finding summary: which reviewer raised it, the section it
        // targets, and the evaluator's effective severity (its regrade, if any).
        println!(
            "Applying {} accepted finding(s) from {}:",
            accepted.len(),
            evaluation_path.display()
        );
        for finding in &accepted {
            println!(
                "  - [{}] {} — {} ({})",
                finding.effective_severity(),
                finding.reviewer,
                finding.section,
                finding.finding_id
            );
        }

        let triaged: Vec<TriagedFinding> =
            accepted.iter().map(EvaluatedFinding::to_triaged).collect();

        // Honor the delivery target exactly like the normal round: `branch`/`pr`
        // switch to the dedicated refinement branch before we commit.
        let delivery_branch = self.prepare_delivery(project_dir)?;

        let result: Result<()> = async {
            let touched = self.apply_findings_with_agent(project_dir, &triaged).await?;
            let touched_refs: Vec<&Path> = touched.iter().map(PathBuf::as_path).collect();
            let commit = self.delivery_commit_closure(&default_git_commit);
            let sha = commit(
                project_dir,
                &format!(
                    "spec-refine(apply-findings): apply {} accepted finding(s)",
                    accepted.len()
                ),
                &touched_refs,
            )?;
            if sha != NO_COMMIT_CHECKPOINT_SENTINEL {
                println!("  Committed applied edits as {sha}.");
            }
            Ok(())
        }
        .await;

        if result.is_ok() {
            self.finalize_delivery(project_dir, delivery_branch.as_deref());
        }
        result
    }

    /// `--review-only`: run every reviewer over each not-yet-converged bundle,
    /// extract their findings via the (structure-only) triage pass, write a
    /// typed-org findings document per bundle for the primed evaluator to judge,
    /// and RECORD the review round in the durable ledger.
    ///
    /// This is the FIRST half of the primed-evaluator flow: it applies nothing
    /// and commits nothing. The supervising agent — which has read ALL specs —
    /// then sets a `:verdict:` on each finding (rejecting the wrong /
    /// out-of-scope / already-covered-elsewhere ones and re-grading severity),
    /// and either applies the survivors directly (default) or via
    /// `--apply-findings` (scale path).
    ///
    /// It DOES record a per-subsystem review-round record using the SAME ledger
    /// helpers a rigid round uses (`record_round_in_ledger` /
    /// `LedgerRoundRecord`), so the mechanical convergence gate is driven by the
    /// review rounds: `new_must_fix_count` = findings this round, `reviewers` =
    /// the roster's distinct-perspective keys, and a bundle that draws ≥2 clean
    /// reviewers across ≥2 consecutive review rounds converges via
    /// `subsystem_has_converged` — that is the DETERMINISTIC stop the Smart loop
    /// relies on. The record is a pure audit signal in Agentic mode (whose stop
    /// is the supervisor's natural turn-end and ignores the gate) and the
    /// gate-driver in Smart mode.
    async fn run_review_only(
        &self,
        config: &Config,
        project_dir: &Path,
        ledger_path: &Path,
        providers: &[ResolvedReviewer],
        query_config: &QueryConfig,
    ) -> Result<()> {
        let bundles = config.bundles().cloned().unwrap_or_default();
        let query =
            |prompt: &str, providers: &[provider_discovery::Provider], cfg: &QueryConfig| {
                let prompt = prompt.to_string();
                let providers = providers.to_vec();
                let cfg = cfg.clone();
                async move { parallel_query::query_parallel(&prompt, &providers, &cfg).await }
            };
        self.run_review_only_with_query(
            project_dir,
            ledger_path,
            bundles,
            providers,
            query_config,
            &query,
        )
        .await
    }

    /// Injectable-query core of [`Self::run_review_only`] so tests can drive it
    /// with the same review/triage doubles the rigid-round tests use, and assert
    /// the recorded ledger round.
    async fn run_review_only_with_query<F, Fut>(
        &self,
        project_dir: &Path,
        ledger_path: &Path,
        bundles: BundlesConfig,
        providers: &[ResolvedReviewer],
        query_config: &QueryConfig,
        query: &F,
    ) -> Result<()>
    where
        F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
        Fut: Future<Output = Vec<ProviderResult>>,
    {
        // A named bundle with no bundle configuration would fall back to packing
        // the whole project directory UNDER THAT NAME, and the review — and the
        // ledger round it records — would be about a different set of documents
        // than the subsystem it is filed under.
        if matches!(self.domain, RefinementDomain::Spec) && bundles.is_empty() {
            if let Some(glob) = &self.bundle_glob {
                anyhow::bail!(
                    "no [bundles.*] configuration is visible, so bundle {glob:?} cannot be \
                     resolved. Repository-scope configuration is read only when the command \
                     runs as `ah --repo <path> spec refine ...`."
                );
            }
        }
        let selected_bundles =
            resolve_refinement_bundles(self.bundle_glob.as_deref(), &bundles, project_dir)?;
        let artifact_root = ledger_path.parent().unwrap_or_else(|| Path::new("."));
        let findings_dir = artifact_root.join("findings");
        std::fs::create_dir_all(&findings_dir)?;
        // The structuring triage runs at instant depth: it only turns a review's
        // prose into finding blocks, and the primed evaluator — not this pass —
        // judges them. At the review's own depth it doubled the cost of every
        // round (a second 15-40 minute deep-think answer per reviewer) for a
        // judgment the round then discards.
        let mut triage_config = query_config.clone();
        triage_config.deep_research = false;
        triage_config.thinking_level = RefineReviewModality::Instant.thinking_level();

        let mut written = Vec::new();
        for (bundle_name, bundle_content) in &selected_bundles {
            if subsystem_is_converged(ledger_path, bundle_name)? {
                continue;
            }
            // Every round keeps its own raw answers. Writing them to one fixed
            // name per reviewer meant round N+1 erased round N's reviews and
            // findings — the only record of what was rejected, and of whether a
            // finding is a repeat of one judged before.
            let round = next_round_number(ledger_path, bundle_name)?;
            let review_dir = round_artifact_dir(artifact_root, bundle_name, round);
            std::fs::create_dir_all(&review_dir)?;
            let topic = bundle_topic(bundle_name, bundle_content);
            let mut findings = Vec::new();
            let mut clean_reviewers = BTreeSet::new();
            // The reviewers whose verdicts were READ, and the ones nobody could
            // read. Only the first set reaches the ledger: a reviewer whose
            // answer could not be parsed has certified nothing, and recording it
            // would count it as having reviewed a bundle it never spoke about.
            let mut read_reviewers = Vec::new();
            let mut unreadable_reviewers: Vec<(String, String)> = Vec::new();

            // Gate signal 3, MEASURED. A review-only round records `:reviewers:`,
            // so its `frame_challenge_open_count` is read by the same gate the
            // rigid round's is; writing a literal `0` here asserted an absence
            // nobody had checked. The lens goes to the reviewer roster's own
            // providers — the round's evidence should come from the models the
            // operator picked for it.
            let lens_providers: Vec<provider_discovery::Provider> =
                providers.iter().map(|reviewer| reviewer.provider.clone()).collect();
            let frame_open_challenges = match self
                .reuse_reviews
                .then(|| reusable_frame_challenge(bundle_name, &review_dir))
                .flatten()
            {
                Some(count) => count,
                None => {
                    measure_frame_challenge(
                        bundle_name,
                        bundle_content,
                        &lens_providers,
                        query_config,
                        query,
                        &review_dir,
                    )
                    .await?
                }
            };

            let mut counter = 0usize;
            for reviewer in providers {
                let reused = if self.reuse_reviews {
                    reusable_review(
                        bundle_name,
                        bundle_content,
                        &topic,
                        reviewer,
                        &review_dir,
                        self.domain,
                        self.guidance.as_deref(),
                    )
                } else {
                    None
                };
                let outcome = match reused {
                    Some(review) => ReviewOutcome::Accepted(review),
                    None => {
                        query_reviewer_with_retry(
                            bundle_name,
                            bundle_content,
                            &topic,
                            reviewer,
                            query_config,
                            query,
                            &review_dir,
                            self.domain,
                            self.guidance.as_deref(),
                        )
                        .await?
                    }
                };
                let review = match outcome {
                    ReviewOutcome::Accepted(review) => review,
                    // A stub is not a clean review. Sent to triage it reads as
                    // "nothing to report" and becomes a vote for convergence.
                    ReviewOutcome::Unsubstantial { reason } => {
                        warn!(
                            reviewer = %reviewer.distinct_perspective_key,
                            bundle = %bundle_name,
                            "{reason}; this reviewer is recorded as unreadable"
                        );
                        unreadable_reviewers
                            .push((reviewer.distinct_perspective_key.clone(), reason));
                        continue;
                    }
                };
                // The triage pass here is used only to turn the freeform review
                // into structured findings; the accept/reject judgment is the
                // primed evaluator's job, not this unprimed pass's.
                let triage_prompt = render_unprimed_triage_prompt(bundle_content, &review.content);
                // The triage is a cheap instant query over a review that cost a
                // deep-think answer; a browser hiccup on it (a missing composer, an
                // echoed prompt) must not throw that review away. Ask again, up to
                // the attempt budget, and only then give up.
                let mut triage = None;
                let mut last_triage_error = None;
                for attempt in 1..=TRIAGE_ATTEMPTS {
                    let triage_results = query(
                        &triage_prompt,
                        std::slice::from_ref(&reviewer.provider),
                        &triage_config,
                    )
                    .await;
                    match first_successful_result(&triage_results) {
                        Ok(result)
                            if answer_echoes_prompt(&result.content, &triage_prompt)
                                && attempt < TRIAGE_ATTEMPTS =>
                        {
                            warn!(
                                reviewer = %reviewer.distinct_perspective_key,
                                attempt,
                                "the triage answer echoed the triage prompt; asking again"
                            );
                        }
                        Ok(result) => {
                            triage = Some(result.clone());
                            break;
                        }
                        Err(error) => {
                            warn!(
                                reviewer = %reviewer.distinct_perspective_key,
                                attempt,
                                error = %error,
                                "triage query failed; asking again"
                            );
                            last_triage_error = Some(error);
                        }
                    }
                }
                let triage = match triage {
                    Some(triage) => triage,
                    None => {
                        return Err(last_triage_error.unwrap_or_else(|| {
                            anyhow::anyhow!(
                                "triage produced no answer in {TRIAGE_ATTEMPTS} attempts"
                            )
                        }));
                    }
                };
                // The triage answer is the only record of how a review became
                // findings — or failed to. An unreadable triage with no artifact
                // left the operator a one-line reason and nothing to read.
                std::fs::write(
                    review_dir.join(format!(
                        "{bundle_name}--{}.triage.md",
                        reviewer.artifact_slug
                    )),
                    &triage.content,
                )?;
                let parsed = if answer_echoes_prompt(&triage.content, &triage_prompt) {
                    TriageOutcome::Unreadable {
                        reason: "the triage answer is the triage prompt echoed back — the chat \
                                 automation returned the question instead of the reply"
                            .to_string(),
                        findings: Vec::new(),
                    }
                } else {
                    parse_triaged_findings(&triage.content)
                };
                let triaged_findings = match parsed {
                    TriageOutcome::Unreadable {
                        reason,
                        findings: salvaged,
                    } => {
                        warn!(
                            reviewer = %reviewer.distinct_perspective_key,
                            bundle = %bundle_name,
                            salvaged = salvaged.len(),
                            "{reason}; this reviewer does NOT count as a clean round, and the \
                             blocks that DID parse are kept"
                        );
                        unreadable_reviewers
                            .push((reviewer.distinct_perspective_key.clone(), reason));
                        // The reviewer is not READ and not clean — but the
                        // findings it did state are real work, and dropping them
                        // is the gate-ADVANCING direction.
                        salvaged
                    }
                    TriageOutcome::Read(findings) => {
                        read_reviewers.push(reviewer.distinct_perspective_key.clone());
                        if findings.is_empty() {
                            clean_reviewers.insert(reviewer.distinct_perspective_key.clone());
                        }
                        findings
                    }
                };
                for triaged in triaged_findings {
                    counter += 1;
                    findings.push(EvaluatedFinding {
                        finding_id: format!("F{counter}"),
                        severity: triaged.severity,
                        reviewer: reviewer.distinct_perspective_key.clone(),
                        location: triaged.location,
                        section: triaged.section,
                        summary: triaged.summary,
                        problem: String::new(),
                        instruction: triaged.instruction,
                        verdict: None,
                        rationale: String::new(),
                        regraded_severity: None,
                    });
                }
            }

            // Record this review round in the durable ledger using the SAME
            // helper a rigid round uses, so the mechanical convergence gate sees
            // the review rounds. `--review-only` applies nothing, so the round
            // carries no checkpoint commit and introduces no contradictions; its
            // `new_must_fix_count` is the finding count this round. A round that
            // draws fewer than the reviewer floor of clean reviewers cannot
            // certify convergence — the shared floor, not a local literal.
            enforce_round_eligibility(
                self.domain,
                bundle_name,
                "review-only round",
                findings.len(),
                clean_reviewers.len(),
                read_reviewers.len(),
                &unreadable_reviewers,
            )?;
            let ledger_record = LedgerRoundRecord::review_round(
                // Only the reviewers whose verdicts were READ. `:reviewers:` is
                // what the durable gate counts as the round's independent
                // reviewers, so recording every reviewer DISPATCHED would count
                // an unreadable one as having certified the bundle.
                read_reviewers.clone(),
                findings.len(),
                frame_open_challenges,
                0,
                findings.iter().map(|finding| finding.summary.clone()).collect(),
            );
            record_round_in_ledger(ledger_path, bundle_name, bundle_content, &ledger_record)?;

            let doc = emit_findings_org(bundle_name, round, &findings);
            let path = findings_dir.join(format!("{bundle_name}.round-{round}.findings.org"));
            std::fs::write(&path, doc)?;
            written.push((
                path,
                findings.len(),
                review_dir.clone(),
                unreadable_reviewers,
            ));
        }

        for (path, count, review_dir, unreadable) in &written {
            println!("Wrote {count} finding(s) → {}", path.display());
            println!("  raw reviews → {}", review_dir.display());
            for (reviewer, reason) in unreadable {
                println!("  !! {reviewer}: no usable review ({reason})");
            }
        }
        println!(
            "Review-only: no edits applied. A primed evaluator (having read ALL specs) should set \
             `:verdict:` on each finding, then `ah spec refine --apply-findings <doc>` applies the \
             accepted ones."
        );
        Ok(())
    }

    /// Prepare the working copy for the selected delivery mode before any round
    /// commits. For `branch`/`pr` this creates/switches to the dedicated
    /// refinement branch (returning its name); for `commit`/`no-commit` it is a
    /// no-op returning `None`.
    fn prepare_delivery(&self, project_dir: &Path) -> Result<Option<String>> {
        if self.delivery.uses_branch() {
            let repo_root = infer_refinement_repo_root(project_dir)?;
            let branch = self.delivery_branch_name();
            ensure_delivery_branch(&repo_root, &branch)?;
            eprintln!("  Delivery: committing rounds to branch `{branch}`");
            Ok(Some(branch))
        } else {
            Ok(None)
        }
    }

    /// Post-campaign delivery step. For `pr`, prepare a pull request off the
    /// dedicated branch (best-effort). For `no-commit`, remind the operator the
    /// applied edits are uncommitted. Other modes need nothing here.
    fn finalize_delivery(&self, project_dir: &Path, delivery_branch: Option<&str>) {
        self.finalize_delivery_with_gh(project_dir, delivery_branch, "gh");
    }

    /// [`Self::finalize_delivery`] with the `gh` program named, so a test can
    /// name one that does not exist instead of emptying `PATH` — which hid
    /// `git` from every concurrently running test.
    fn finalize_delivery_with_gh(
        &self,
        project_dir: &Path,
        delivery_branch: Option<&str>,
        gh: &str,
    ) {
        match self.delivery {
            DeliveryMode::Pr => {
                if let Some(branch) = delivery_branch {
                    if let Ok(repo_root) = infer_refinement_repo_root(project_dir) {
                        prepare_pull_request(&repo_root, branch, gh);
                    }
                }
            }
            DeliveryMode::NoCommit => {
                eprintln!(
                    "  Delivery: no-commit — applied edits are left uncommitted in the working \
                     copy for you to review and commit."
                );
            }
            DeliveryMode::Commit | DeliveryMode::Branch => {}
        }
    }

    /// Build the delivery-aware commit closure that wraps `base` (normally
    /// [`default_git_commit`]). For `no-commit` it is a no-op returning the
    /// [`NO_COMMIT_CHECKPOINT_SENTINEL`] so the ledger records the round without
    /// a backing commit; for every other mode it delegates to `base` (the branch
    /// having already been switched to by [`Self::prepare_delivery`]).
    fn delivery_commit_closure<'a, C>(
        &self,
        base: &'a C,
    ) -> impl Fn(&Path, &str, &[&Path]) -> Result<String> + 'a
    where
        C: Fn(&Path, &str, &[&Path]) -> Result<String>,
    {
        let mode = self.delivery;
        move |repo: &Path, message: &str, paths: &[&Path]| {
            if mode == DeliveryMode::NoCommit {
                Ok(NO_COMMIT_CHECKPOINT_SENTINEL.to_string())
            } else {
                base(repo, message, paths)
            }
        }
    }

    /// The `Delivery: …` line shown in `--dry-run` output.
    fn delivery_dry_run_line(&self) -> String {
        if self.delivery.uses_branch() {
            format!(
                "Delivery: {} ({})",
                self.delivery.label(),
                self.delivery_branch_name()
            )
        } else {
            format!("Delivery: {}", self.delivery.label())
        }
    }

    /// Apply triaged refinement findings by launching a LOCAL CODING AGENT that
    /// edits the target spec file(s) IN PLACE, one agent invocation per targeted
    /// file. Returns the set of touched spec paths so the caller commits them.
    ///
    /// This replaces the previous chat-model whole-document regeneration flow,
    /// which was a data-loss hazard: a browser chat service cannot reliably
    /// re-emit a large document, and in a real dogfood run one returned a 2-line
    /// summary that `std::fs::write` then wrote over a 2580-line spec. Because
    /// the agent edits the file with its own tools and never re-emits it as a
    /// text blob, unrelated content is preserved verbatim.
    ///
    /// The agent is invoked exactly as the campaign's other agentic launches
    /// are (`ah <agent> --non-interactive --working-copy <mode> --prompt-file …`),
    /// but WITHOUT the relaunch watchdog or campaign REST server — a single
    /// edit-and-exit invocation in the campaign working copy is sufficient.
    async fn apply_findings_with_agent(
        &self,
        project_dir: &Path,
        findings: &[TriagedFinding],
    ) -> Result<Vec<PathBuf>> {
        // Group findings by the spec file they target so each file is edited by
        // a single agent invocation (preserving surrounding sections once).
        let mut by_location: BTreeMap<String, Vec<&TriagedFinding>> = BTreeMap::new();
        for finding in findings {
            by_location.entry(finding.location.clone()).or_default().push(finding);
        }

        let mut touched = Vec::new();
        for (location, group) in &by_location {
            let doc_path = project_dir.join(location);
            let original = std::fs::read_to_string(&doc_path)
                .with_context(|| format!("Failed to read {}", doc_path.display()))?;

            let issues = group
                .iter()
                .map(|finding| {
                    format!(
                        "- Section: {}\n  Summary: {}\n  Instruction: {}",
                        finding.section, finding.summary, finding.instruction
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            let prompt = APPLY_AGENT_PROMPT
                .replace("{{DOCUMENT_PATH}}", location)
                .replace("{{ISSUES_LIST}}", &issues);

            let agent = self.agent.clone();
            let model = self.model.clone();
            let working_copy = self.working_copy;
            let pin_agent = self.pin_agent;
            let project_dir_owned = project_dir.to_path_buf();
            tokio::task::spawn_blocking(move || {
                launch_apply_agent(
                    &agent,
                    model.as_deref(),
                    working_copy,
                    pin_agent,
                    &project_dir_owned,
                    &prompt,
                )
            })
            .await
            .context("refine apply agent task panicked")??;

            // Defensive guard against a misbehaving agent that gutted the file
            // (e.g. emptied it instead of editing in place). This is a floor, not
            // the primary protection — the primary protection is that the agent
            // edits in place rather than regenerating the whole document.
            let mut updated = std::fs::read_to_string(&doc_path)
                .with_context(|| format!("Failed to read {}", doc_path.display()))?;
            let original_len = original.trim().len();
            let gutting_floor = |updated: &str| -> Result<()> {
                if original_len > 0 && updated.trim().len() * 4 < original_len {
                    anyhow::bail!(
                        "refine apply agent collapsed {} from {} to {} bytes — refusing to \
                         accept a gutted document (the agent must edit in place, not rewrite)",
                        doc_path.display(),
                        original.len(),
                        updated.len()
                    );
                }
                Ok(())
            };
            gutting_floor(&updated)?;

            // Voice-repair loop. A single changelog-voice slip in an added line
            // must not discard an otherwise-complete apply, so instead of a fatal
            // lint we feed the flagged lines back to the agent to rephrase in
            // timeless design voice and re-lint — bounded, then fatal if it still
            // will not comply.
            for pass in 0..=MAX_VOICE_REPAIR_PASSES {
                let violations = design_voice_violations(&original, &updated);
                if violations.is_empty() {
                    break;
                }
                if pass == MAX_VOICE_REPAIR_PASSES {
                    let (banned, line) = &violations[0];
                    anyhow::bail!(
                        "design-as-planned voice violation persisted after {MAX_VOICE_REPAIR_PASSES} \
                         repair pass(es): banned history marker {banned:?} in added line {line:?}"
                    );
                }
                let flagged = violations
                    .iter()
                    .map(|(banned, line)| format!("- {line:?}  (history wording: {banned:?})"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let repair_prompt = VOICE_REPAIR_AGENT_PROMPT
                    .replace("{{DOCUMENT_PATH}}", location)
                    .replace("{{FLAGGED_LINES}}", &flagged);

                let agent = self.agent.clone();
                let model = self.model.clone();
                let working_copy = self.working_copy;
                let pin_agent = self.pin_agent;
                let project_dir_owned = project_dir.to_path_buf();
                tokio::task::spawn_blocking(move || {
                    launch_apply_agent(
                        &agent,
                        model.as_deref(),
                        working_copy,
                        pin_agent,
                        &project_dir_owned,
                        &repair_prompt,
                    )
                })
                .await
                .context("refine voice-repair agent task panicked")??;

                updated = std::fs::read_to_string(&doc_path)
                    .with_context(|| format!("Failed to read {}", doc_path.display()))?;
                // A repair pass edits in place too, so hold it to the same floor.
                gutting_floor(&updated)?;
            }
            touched.push(doc_path);
        }
        Ok(touched)
    }

    fn resolve_review_modality(&self) -> RefineReviewModality {
        // Default (no flag) is deep-think: it matches the proven manual review
        // flow (`ah ask --deep-think`), Deep Research is much slower/heavier, and
        // the Gemini Deep Research toggle is currently broken. `--deep-research`
        // and `--instant` remain explicit opt-ins.
        if self.deep_research {
            RefineReviewModality::DeepResearch
        } else if self.instant {
            RefineReviewModality::Instant
        } else {
            RefineReviewModality::DeepThink
        }
    }

    /// Resolve the browser engine for browser reviewers from `--browser`
    /// (mirrors `ah ask`): absent → the Electron-hosted default; a name/path →
    /// a real system Chromium driven via Playwright. Ignored by local agents.
    fn resolve_browser_engine(&self) -> Result<crate::browser_engine::BrowserEngine> {
        crate::browser_engine::BrowserEngine::resolve(self.browser.as_deref())
    }

    fn resolve_review_providers(
        &self,
        chat_services: Vec<(ChatService, agent_browser_profiles::DiscoveredProfile)>,
        agents: Vec<String>,
        service_preference: &[ah_config_types::research::ResearchService],
        agent_preference: &[String],
    ) -> Result<Vec<ResolvedReviewer>> {
        let available = provider_discovery::select_providers(
            chat_services,
            agents,
            service_preference,
            agent_preference,
            &if self.only_agents {
                SelectionMode::OnlyAgents
            } else {
                SelectionMode::All
            },
            self.with_agents || self.only_agents,
            None,
            None,
        );

        let mut provider_by_name = BTreeMap::new();
        let mut available_order = Vec::new();
        for provider in available {
            available_order.push(provider.name().to_string());
            provider_by_name.insert(provider.name().to_string(), provider);
        }

        let reviewer_specs = if let Some(specs) = &self.reviewers {
            let mut reviewer_specs =
                specs.iter().map(|spec| parse_reviewer_spec(spec)).collect::<Result<Vec<_>>>()?;
            // `--with-agents` ADDS the discovered local coding agents to the
            // explicit `--reviewers` list (previously they were only used when no
            // `--reviewers` were given, so `--with-agents` silently had no effect
            // alongside explicit reviewers). This lets a browser reviewer and
            // local-agent reviewers combine — e.g. to reach the >=2 independent
            // reviewers the convergence gate requires. Only Agent providers are
            // appended here; browser services stay under explicit control.
            if self.with_agents {
                for name in &available_order {
                    let is_agent = matches!(
                        provider_by_name.get(name),
                        Some(provider_discovery::Provider::Agent { .. })
                    );
                    let already = reviewer_specs.iter().any(|s| &s.provider_name == name);
                    if is_agent && !already {
                        reviewer_specs.push(ReviewerSpec {
                            provider_name: name.clone(),
                            persona: None,
                        });
                    }
                }
            }
            reviewer_specs
        } else {
            available_order
                .iter()
                .take(2)
                .cloned()
                .map(|name| ReviewerSpec {
                    provider_name: name,
                    persona: None,
                })
                .collect()
        };

        let mut resolved = Vec::new();
        for reviewer in reviewer_specs {
            let provider =
                provider_by_name.get(&reviewer.provider_name).cloned().ok_or_else(|| {
                    anyhow::anyhow!(
                        "requested reviewer '{}' is unavailable for `ah spec refine`",
                        reviewer.provider_name
                    )
                })?;
            let persona = match &reviewer.persona {
                // `chatgpt:security` names a LENS; the prompt reads "a rigorous,
                // skeptical {persona} reviewing ...", so a bare lens became
                // "a skeptical security reviewing".
                Some(lens)
                    if matches!(self.domain, RefinementDomain::Spec)
                        && !lens.ends_with("reviewer") =>
                {
                    format!("{lens} reviewer")
                }
                Some(persona) => persona.clone(),
                None => self.domain.default_reviewer_persona().to_string(),
            };
            resolved.push(ResolvedReviewer {
                distinct_perspective_key: match &reviewer.persona {
                    Some(persona) => format!("{}:{persona}", reviewer.provider_name),
                    None => reviewer.provider_name.clone(),
                },
                artifact_slug: sanitize_artifact_slug(&match &reviewer.persona {
                    Some(persona) => format!("{}-{persona}", reviewer.provider_name),
                    None => reviewer.provider_name.clone(),
                }),
                provider,
                persona,
            });
        }
        Ok(resolved)
    }

    /// Resolve the same provider/modality/query/bundle context a real rigid
    /// round uses, for the `--dry-run` dispatch preview. Runs the REAL discovery,
    /// reviewer-resolution, and bundle-resolution functions (no hardcoding), but
    /// performs NO network, browser, or agent dispatch. Discovery reads local
    /// browser profiles / agent health only; any failure to resolve is surfaced
    /// as a `note` rather than aborting the dry run, so the preview still shows
    /// what WOULD be resolved from the reviewer specs plus discovery.
    async fn resolve_dry_run_context(
        &self,
        config: &Config,
        project_dir: &Path,
        ledger_path: &Path,
    ) -> DryRunDispatchContext {
        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();
        let browser_profile = self.review_browser_profile(&ask_config);
        let chat_services = provider_discovery::discover_chat_services(browser_profile);
        let agents = if self.with_agents || self.only_agents {
            provider_discovery::discover_agents(
                provider_discovery::AgentAuthPolicy::RequireLocalCredentials,
            )
            .await
        } else {
            Vec::new()
        };

        let modality = self.resolve_review_modality();
        let query_config = QueryConfig {
            timeout_secs: self.review_timeout_secs(&research_config),
            stream: research_config.stream_enabled(),
            deep_research: modality.deep_research(),
            thinking_level: modality.thinking_level(),
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: true,
            non_interactive: false,
            // The interactive CLI path: the operator's own agent
            // credentials are the credentials. A deployment that pins
            // agents at its LLM proxy does so through the ask endpoint.
            agent_llm_endpoint: None,
        };

        let mut notes = Vec::new();
        let providers = match self.resolve_review_providers(
            chat_services,
            agents,
            &ask_config.service_preference_or_default(),
            &ask_config.agent_preference_or_default(),
        ) {
            Ok(providers) if !providers.is_empty() => providers,
            Ok(_) => {
                notes.push(
                    "No providers resolved from local discovery. A real run needs at least one \
                     authenticated browser service or local agent; dry-run reflects the current \
                     (empty) roster from `--reviewers` + discovery."
                        .to_string(),
                );
                Vec::new()
            }
            Err(err) => {
                notes.push(format!(
                    "Reviewer resolution could not complete in dry-run (would resolve from \
                     --reviewers + discovery at run time): {err}"
                ));
                Vec::new()
            }
        };

        let selected_bundles = match resolve_refinement_bundles(
            self.bundle_glob.as_deref(),
            &config.bundles().cloned().unwrap_or_default(),
            project_dir,
        ) {
            Ok(bundles) => bundles,
            Err(err) => {
                notes.push(format!(
                    "Bundle resolution could not complete in dry-run: {err}"
                ));
                Vec::new()
            }
        };

        let _ = ledger_path;
        DryRunDispatchContext {
            providers,
            modality,
            query_config,
            selected_bundles,
            notes,
        }
    }

    /// Render the comprehensive per-reviewer × per-bundle dispatch preview shown
    /// in `--dry-run`. For each reviewer this prints the command-line parameters
    /// a real dispatch uses — a CONCEPTUAL `ah ask …` line for browser services
    /// (there is no real `ah ask` subprocess; browser reviewers go through an
    /// in-process RPC, so the line documents the manual flow it reproduces) and
    /// the REAL `<agent> --print …` command for local agents — followed by the
    /// FULL review prompt (`render_review_prompt`) inside a delimited block.
    ///
    /// The embedded `{{SUBSYSTEM_BUNDLE}}` body is truncated past
    /// [`DRY_RUN_BUNDLE_PREVIEW_BYTES`] with a clear `[… N bytes elided …]`
    /// marker so the review INSTRUCTIONS (what matters for verification) always
    /// print in full even for large bundles.
    fn render_dispatch_dry_run(&self, ctx: &DryRunDispatchContext) -> String {
        use std::fmt::Write as _;
        let providers = &ctx.providers;
        let modality = ctx.modality;
        let query_config = &ctx.query_config;
        let selected_bundles = &ctx.selected_bundles;
        let mut out = String::new();

        let level = query_config.thinking_level;
        writeln!(
            out,
            "Review modality: {} (thinking_level={level:?}, deep_research={})",
            modality.label(),
            query_config.deep_research,
        )
        .ok();
        writeln!(out, "Review timeout: {}s", query_config.timeout_secs).ok();
        writeln!(
            out,
            "Browser engine: {}",
            match &self.browser {
                Some(b) => format!("real system Chromium via --browser {b}"),
                None => "Electron-hosted automated browser (default)".to_string(),
            }
        )
        .ok();

        if let Some(guidance) = self.guidance.as_deref().map(str::trim).filter(|g| !g.is_empty()) {
            writeln!(out, "Operator steering guidance: {guidance}").ok();
        }

        for note in &ctx.notes {
            writeln!(out, "NOTE: {note}").ok();
        }

        writeln!(out, "\nResolved reviewer roster ({}):", providers.len()).ok();
        for reviewer in providers {
            let kind = match &reviewer.provider {
                provider_discovery::Provider::ChatService { .. } => "browser service",
                provider_discovery::Provider::Agent { .. } => "local agent",
            };
            writeln!(
                out,
                "  - {} [{kind}]  persona: {}",
                reviewer.distinct_perspective_key, reviewer.persona,
            )
            .ok();
        }

        writeln!(out, "\nBundles selected ({}):", selected_bundles.len()).ok();
        for (bundle_name, _) in selected_bundles {
            writeln!(out, "  - {bundle_name}").ok();
        }

        for (bundle_name, bundle_content) in selected_bundles {
            for reviewer in providers {
                let review_prompt = render_review_prompt(
                    bundle_content,
                    reviewer,
                    self.domain,
                    self.guidance.as_deref(),
                );
                let bundle_path = format!("bundles/{bundle_name}.review.md");
                writeln!(
                    out,
                    "\n### dispatch: {bundle_name} × {}",
                    reviewer.distinct_perspective_key
                )
                .ok();
                match &reviewer.provider {
                    provider_discovery::Provider::ChatService { .. } => {
                        writeln!(
                            out,
                            "ah ask --service {svc} --browser chromium {flag} --non-interactive \
                             --no-stream --timeout {timeout} --prompt-file {path}   # persona: {persona}",
                            svc = reviewer.provider.name(),
                            flag = modality.ask_flag(),
                            timeout = query_config.timeout_secs,
                            path = bundle_path,
                            persona = reviewer.persona,
                        )
                        .ok();
                    }
                    provider_discovery::Provider::Agent { name } => {
                        writeln!(
                            out,
                            "{name} --print --prompt-file {path}   # persona: {persona} (real local-agent dispatch)",
                            path = bundle_path,
                            persona = reviewer.persona,
                        )
                        .ok();
                    }
                }
                writeln!(
                    out,
                    "--- BEGIN REVIEW PROMPT ({}/{}) ---",
                    reviewer.provider.name(),
                    reviewer.persona,
                )
                .ok();
                out.push_str(&elide_bundle_body(&review_prompt, bundle_content));
                writeln!(
                    out,
                    "\n--- END REVIEW PROMPT ({}/{}) ---",
                    reviewer.provider.name(),
                    reviewer.persona,
                )
                .ok();
            }
        }
        out
    }
}

/// The resolved context a `--dry-run` dispatch preview renders from: the same
/// providers, modality, query config, and bundles a real round would use, plus
/// any `notes` explaining what could not be probed locally (dry-run performs no
/// network/browser/agent side effects).
struct DryRunDispatchContext {
    providers: Vec<ResolvedReviewer>,
    modality: RefineReviewModality,
    query_config: QueryConfig,
    selected_bundles: Vec<(String, String)>,
    notes: Vec<String>,
}

/// Max bytes of the embedded subsystem-bundle body to print in a dry-run review
/// prompt before eliding. The review INSTRUCTIONS (the part that matters for
/// verifying the tool reproduces the manual flow) always print in full; only the
/// large `{{SUBSYSTEM_BUNDLE}}` body is truncated.
const DRY_RUN_BUNDLE_PREVIEW_BYTES: usize = 800;

/// Truncate the embedded bundle body inside a rendered review prompt so large
/// bundles do not swamp the dry-run output, while keeping every review
/// instruction intact. If the whole prompt (or the bundle) is small the prompt
/// is returned unchanged.
fn elide_bundle_body(review_prompt: &str, bundle_content: &str) -> String {
    if bundle_content.len() <= DRY_RUN_BUNDLE_PREVIEW_BYTES
        || !review_prompt.contains(bundle_content)
    {
        return review_prompt.to_string();
    }
    // Keep a UTF-8-safe prefix of the bundle body.
    let mut cut = DRY_RUN_BUNDLE_PREVIEW_BYTES;
    while cut < bundle_content.len() && !bundle_content.is_char_boundary(cut) {
        cut += 1;
    }
    let elided = bundle_content.len() - cut;
    let preview = format!(
        "{}\n[… bundle {elided} bytes elided … pass no truncation flag / see BUNDLE_GLOB to inspect in full …]",
        &bundle_content[..cut],
    );
    review_prompt.replacen(bundle_content, &preview, 1)
}

impl SpecStatusArgs {
    /// Render the ledger dashboard.
    ///
    /// This is the ah-lib `spec-status` loop in EVERY domain: it reads the
    /// same ledger with the same parser and gate, and an operator who has
    /// overridden the dashboard gets their version. It runs WITHOUT a daemon —
    /// the loop reads a file and never reaches the SDK, and making a
    /// sub-second dashboard wait on a daemon it never calls would be a
    /// two-minute regression.
    ///
    /// Routing by domain is gone: all three dashboards are one renderer over one
    /// parser, told apart by `--domain`, which is the only arrangement in which
    /// they cannot drift apart per-domain.
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        let project_name = self.project_name.as_deref().ok_or_else(|| {
            anyhow::anyhow!(
                "`ah {} status` requires --project-name so it can locate the refinement ledger.",
                self.domain.workflow()
            )
        })?;
        let project_dir = self.output_dir.join(project_name);
        let ledger_path = refinement_ledger_path(project_name, &project_dir, None, self.domain);
        let ledger_root = ledger_path.parent().ok_or_else(|| {
            anyhow::anyhow!("invalid refinement ledger path: {}", ledger_path.display())
        })?;

        let mut args = vec!["status".to_string()];
        args.push(format!("--project-name={project_name}"));
        args.push(format!(
            "--output-dir={}",
            self.output_dir.to_string_lossy()
        ));
        args.push(format!("--ledger-root={}", ledger_root.to_string_lossy()));
        if let Some(glob) = &self.bundle_glob {
            args.push(glob.clone());
        }

        let repo_root = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        crate::exec_cmd::ExecArgs::without_daemon(self.domain.workflow(), args)
            .run(&repo_root, config, ah_lib)
            .await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RefineReviewModality {
    DeepResearch,
    DeepThink,
    Instant,
}

impl RefineReviewModality {
    fn deep_research(self) -> bool {
        matches!(self, Self::DeepResearch)
    }

    fn thinking_level(self) -> ThinkingLevel {
        match self {
            Self::DeepResearch | Self::DeepThink => ThinkingLevel::DeepThink,
            Self::Instant => ThinkingLevel::Instant,
        }
    }

    /// Human-readable modality label used in dry-run output.
    fn label(self) -> &'static str {
        match self {
            Self::DeepResearch => "deep-research",
            Self::DeepThink => "deep-think",
            Self::Instant => "instant",
        }
    }

    /// The `ah ask` flag a manual reviewer dispatch would carry for this
    /// modality (the CONCEPTUAL command-line shape a browser reviewer maps to).
    fn ask_flag(self) -> &'static str {
        match self {
            Self::DeepResearch => "--deep-research",
            Self::DeepThink => "--deep-think",
            Self::Instant => "--instant",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReviewerSpec {
    provider_name: String,
    persona: Option<String>,
}

#[derive(Debug, Clone)]
struct ResolvedReviewer {
    distinct_perspective_key: String,
    artifact_slug: String,
    provider: provider_discovery::Provider,
    persona: String,
}

#[derive(Debug, Clone)]
struct AcceptedReview {
    content: String,
}

/// One round, as it is written into the durable ledger.
///
/// # The write-side audit
///
/// M21 audited every site that READS the convergence gate. This is the audit of
/// every site that WRITES one of its inputs, because a gate input that was
/// stated rather than measured is a gate that can be satisfied by work nobody
/// did. M36 deleted two of the five the audit originally listed — the native
/// rigid round and the native in-loop consolidation fold, both of which the
/// TypeScript engine replaced — so three remain, and each is one of MEASURED or
/// NOT-A-REVIEW-ROUND:
///
/// | write site | `:reviewers:` | `new_must_fix_count` | `frame_challenge_open_count` |
/// |---|---|---|---|
/// | `--review-only` (`run_review_only_with_query`) | READ reviewers only | triaged findings | dispatched lens |
/// | `ah spec consolidate` (`runConsolidationPass`, via `record-round`) | EMPTY — not a review | 0, inert (see below) | 0, inert (see below) |
/// | `ah spec record-round` (`SpecRecordRoundArgs`) | the loop's measurement | the loop's measurement | the loop's measurement |
///
/// `ah spec record-round` is the seam the `ah-lib` loops write through; its
/// values are measured by the caller (`ah-lib/loops/refinement.ts` dispatches
/// the lens and counts read reviewers), and the CLI cannot re-measure them. What
/// it CAN do is refuse to derive a verdict from them, which it already does:
/// `refresh_subsystem_progress` re-runs the gate over the whole section rather
/// than trusting the `convergence_verdict` the caller passed.
///
/// The audit is kept honest by the constructor below rather than by this table:
/// [`Self::review_round`] takes a [`MeasuredFrameChallenges`], which only
/// [`measure_frame_challenge`] produces. A round body added later still CAN
/// write a struct literal — this is a private type in a large module — but it
/// cannot do so while claiming to have measured anything.
///
/// The consolidation row has no native constructor any more: `ah spec
/// consolidate` runs as the `ah-lib` loop, which writes its EMPTY `:reviewers:`
/// through `ah spec record-round`. That the empty roster is what keeps the other
/// two signals inert is held by
/// `ah-lib/tests/consolidate-is-not-a-review.test.ts`, asserted through the gate
/// rather than through the argument list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LedgerRoundRecord {
    pub(crate) reviewers: Vec<String>,
    pub(crate) new_must_fix_count: usize,
    pub(crate) contradictions_introduced: usize,
    pub(crate) frame_challenge_open_count: usize,
    pub(crate) consolidation_passes: usize,
    pub(crate) convergence_verdict: String,
    pub(crate) checkpoint_commit: Option<String>,
    pub(crate) accepted_summaries: Vec<String>,
}

impl LedgerRoundRecord {
    /// A round that REVIEWED something, built from measurements.
    ///
    /// `frame_challenges` is a [`MeasuredFrameChallenges`], and the only way to
    /// obtain one outside the test module is to call [`measure_frame_challenge`]
    /// — which dispatches the lens. That is the whole point of the newtype: the
    /// pre-M25 `--review-only` round wrote a literal `0` into this field beside a
    /// populated `:reviewers:`, and nothing in the type system objected, because
    /// an unmeasured zero and a measured zero are the same `usize`. A round body
    /// added tomorrow cannot repeat that without writing
    /// `MeasuredFrameChallenges::unmeasured()`, which records ONE open challenge
    /// and says in its own name what it is doing.
    fn review_round(
        reviewers: Vec<String>,
        new_must_fix_count: usize,
        frame_challenges: MeasuredFrameChallenges,
        consolidation_passes: usize,
        accepted_summaries: Vec<String>,
    ) -> Self {
        Self {
            reviewers,
            new_must_fix_count,
            contradictions_introduced: 0,
            frame_challenge_open_count: frame_challenges.0,
            consolidation_passes,
            convergence_verdict: "needs_changes".to_string(),
            checkpoint_commit: None,
            accepted_summaries,
        }
    }
}

/// Gate signal 3, as a value only a MEASUREMENT can produce.
///
/// See [`LedgerRoundRecord::review_round`]. The inner count is deliberately
/// unnamed and the constructors deliberately few: `measure_frame_challenge`
/// dispatches the lens and returns one, and [`Self::unmeasured`] is the escape
/// hatch that costs an open challenge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MeasuredFrameChallenges(usize);

impl MeasuredFrameChallenges {
    /// The lens was not dispatched.
    ///
    /// ONE open challenge, not zero — the same rule
    /// [`frame_challenge_open_count`] applies to an answer nobody can read.
    /// Zero would make "we never asked" a vote for "the frame survives
    /// scrutiny", which is the gate-advancing direction.
    #[cfg_attr(not(test), allow(dead_code))]
    fn unmeasured() -> Self {
        Self(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefinementLedger {
    subsystems: Vec<RefinementSubsystem>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RefinementSubsystem {
    milestone_id: String,
    bundle_name: String,
    status: String,
    rounds: Vec<RecordedLedgerRound>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedLedgerRound {
    round_number: usize,
    reviewers: Vec<String>,
    new_must_fix_count: usize,
    contradictions_introduced: usize,
    frame_challenge_open_count: usize,
    rounds_since_new_must_fix: usize,
    consolidation_passes: usize,
    convergence_verdict: String,
    checkpoint_commit: Option<String>,
    accepted_summaries: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConvergenceSignals {
    clean_independent_reviewers: usize,
    contradictions_introduced: usize,
    frame_challenge_open_count: usize,
    survived_re_reviews: usize,
    /// How many rounds in the subsystem's WHOLE history recorded a new must-fix
    /// finding.
    ///
    /// The only signal here that is not a property of the latest round or of the
    /// streak behind it, and the only one an INERT campaign cannot manufacture:
    /// every other number above is at its most convergent when nothing was
    /// found. See `Spec-Writing.md` §"Convergence, defined" clause 5.
    rounds_with_findings: usize,
}

// =============================================================================
// Helpers
// =============================================================================

/// Get the first successful result from a set of provider results.
fn first_successful_result(results: &[ProviderResult]) -> Result<&ProviderResult> {
    results
        .iter()
        .find(|r| r.error.is_none() && !r.content.is_empty())
        .ok_or_else(|| {
            let errors: Vec<_> = results
                .iter()
                .filter_map(|r| r.error.as_ref().map(|e| format!("[{}] {}", r.provider, e)))
                .collect();
            anyhow::anyhow!(
                "All providers failed to generate spec.\n{}",
                errors.join("\n")
            )
        })
}

pub(crate) fn initial_refinement_ledger(
    project_name: &str,
    project_dir: &Path,
    domain: RefinementDomain,
) -> String {
    let today = chrono::Utc::now().format("%Y-%m-%d");
    format!(
        "#+TITLE: {ledger_title} — {project_name}\n\n\
* Document\n\
  :PROPERTIES:\n\
  :next_steps: Run the first refinement round and create subsystem milestones in this ledger\n\
  :last_updated: {today}\n\
  :current_milestone: M0\n\
  :status: in_progress\n\
  :project: {project_name}\n\
  :spec_dir: {spec_dir}\n\
  :generated_by: {generated_by}\n\
  :END:\n\n\
* Introduction\n\
  :PROPERTIES:\n\
  :initiative_goals: Track durable per-subsystem spec refinement rounds until convergence\n\
  :related_specs: [[file:{spec_dir}/Spec-Index.md][Spec Index]] ; [[file:{spec_dir}/Authoritative-Requirements.md][Authoritative Requirements]]\n\
  :END:\n\n\
  This ledger persists subsystem-by-subsystem refinement progress so `ah spec refine`\n\
  can resume from durable state and later surface status dashboards off the same file.\n\n\
* Milestones\n\n\
** M0: Initial refinement bootstrap\n\
   :PROPERTIES:\n\
   :status: in_progress\n\
   :depends_on:\n\
   :END:\n\
\n\
*** Deliverables\n\
    - [ ] Run the first refinement round\n\
    - [ ] Create tracked subsystem milestones in this ledger\n\
\n\
*** Verification\n\
    - test_name: refinement_ledger_bootstrap_created\n\
      description: The durable refinement ledger exists in milestone-file format.\n\
      status: pending\n\
\n\
*** Implementation Details\n\
    The generation pipeline completed and handed control to `ah spec refine`.\n\
\n\
*** Outstanding Tasks\n\
    - [ ] Start subsystem review rounds and persist them here\n",
        ledger_title = domain.ledger_title(),
        generated_by = domain.generated_by(),
        spec_dir = project_dir.display()
    )
}

pub(crate) fn refinement_ledger_path(
    project_name: &str,
    output_dir: &Path,
    ledger_root_override: Option<&Path>,
    domain: RefinementDomain,
) -> PathBuf {
    let ledger_root = ledger_root_override.map(Path::to_path_buf).unwrap_or_else(|| {
        output_dir.parent().unwrap_or_else(|| Path::new(".")).join(domain.ledger_dir())
    });
    ledger_root.join(format!("{project_name}.milestones.org"))
}

const EXTERNAL_DESIGN_REVIEW_PROMPT: &str = r#"# External Design Review

You are a rigorous, skeptical {{REVIEWER_PERSONA}} reviewing ONE subsystem of a larger system.
Review ONLY this bundle; ignore any prior conversation.

For each finding: SEVERITY, exact location, precise problem, concrete failure scenario, and a
specific recommended fix.

MANDATORY closing section — "External dependencies I could not verify".

## Subsystem under review

{{SUBSYSTEM_BUNDLE}}
"#;

const UNPRIMED_TRIAGE_PROMPT: &str = r#"# Un-primed Triage

Judge each finding against the current subsystem bundle without assuming it is already covered.

Return one item per finding in this exact format:
- STATUS: ACCEPT|ALREADY_PRESENT
  SEVERITY: critical|high|medium|low
  LOCATION: <document path>
  SECTION: <section heading or NEW SECTION>
  SUMMARY: <one-line summary>
  INSTRUCTION: <design-as-planned update instruction>

SEVERITY carries the review's severity for that finding, lower-cased
(one of critical, high, medium, low).

If NO finding survives triage, say so explicitly by returning exactly:
- STATUS: NO_FINDINGS

Do not answer with prose that names no STATUS. An answer carrying no STATUS
line is not a verdict: it is counted as a reviewer that said nothing, and it
neither advances nor blocks the convergence gate.

## Current subsystem bundle
{{SUBSYSTEM_BUNDLE}}

## Review findings
{{REVIEW_OUTPUT}}
"#;

/// The frame-challenge lens — gate signal 3, in the NATIVE loop.
///
/// Wording tracks `ah-lib/workflows/spec-refinement/frame-challenge.md` so the
/// two loops ask the same question of the same models and a scenario role can
/// serve both.
const FRAME_CHALLENGE_PROMPT: &str = r#"# Frame Challenge

Do not look for defects inside the design. Challenge the FRAME.

The other reviewers are asking "is this built correctly?". You are asking a different
question: **is this the right thing to build at all?**

- Is this the right problem, or a proxy for the real one?
- Is this the right decomposition? Would a competent architect who had never seen this
  document have drawn the boundaries here?
- Are these the right concepts, or are they artifacts of how the design happened to grow?
- What is this subsystem assuming that nobody has written down?
- Is there a simpler design that makes a whole class of these requirements unnecessary?

This lens is one of the four signals in the convergence gate, and it is the one that stays
productive long after gap-finding has gone quiet. An empty result is a real answer — but it
is only worth recording when you genuinely could not fault the framing, not when you could
not think of anything.

## Subsystem under review

{{SUBSYSTEM_BUNDLE}}

## Required output

Answer with a JSON object and nothing else. Do NOT edit any specification file:

```json
{ "openChallenges": ["<a framing question the design has not answered>", "..."] }
```

An empty array means the frame survives scrutiny.
"#;

/// Instruction handed to a LOCAL CODING AGENT (`ah <agent> --non-interactive
/// --prompt-file`) launched in the campaign working copy. The agent edits the
/// target spec file IN PLACE with its own file-editing tools, so unrelated
/// content is preserved verbatim — the whole-document regeneration data-loss
/// hazard cannot occur because the agent never re-emits the document as text.
/// How many times the apply path will ask the agent to rephrase history-voice
/// lines before giving up and failing the round. Two passes is enough for a
/// cooperative agent; more just burns tokens on a model that will not comply.
const MAX_VOICE_REPAIR_PASSES: usize = 2;

const APPLY_AGENT_PROMPT: &str = r#"# Apply Specification-Refinement Findings

You are editing an existing specification file in this repository. Apply the
findings below by making SURGICAL, in-place edits to the target file using your
file-editing tools. This is an EDIT task, not a rewrite task.

## Target File (edit this file in place)
{{DOCUMENT_PATH}}

## Absolute rules
- Preserve ALL unrelated content exactly as-is. Do NOT rewrite, reflow, or
  re-emit the whole document. Touch only the sections named by the findings.
- Do NOT delete sections, headings, or requirements that the findings do not
  ask you to change. The file must retain essentially all of its original
  length and structure after your edits.
- Write in design-as-planned voice. Do NOT use history/changelog wording such
  as previously, now, changed from, fixed, updated, removed, or "addresses
  issue". State each fact as if it were always the plan.
- Make the minimal edits that satisfy each finding, then stop. Do not add
  unrelated requirements.
- Do NOT commit; leave the edited file in the working tree. The campaign commits
  your changes.

## Findings To Apply
{{ISSUES_LIST}}
"#;

/// Prompt for a bounded voice-repair pass: the apply agent already made the
/// substantive edits, but a few added lines use history/changelog wording. Ask
/// it to rephrase ONLY those lines in timeless design voice, changing nothing
/// else — so one changelog slip does not discard an otherwise-complete round.
const VOICE_REPAIR_AGENT_PROMPT: &str = r#"# Rephrase History-Voice Lines Into Design-as-Planned Voice

The specification file below is almost complete, but a few lines you added use
history/changelog wording. Rewrite ONLY those specific lines so they read as
timeless design — describing what the system IS and DOES, not what changed.

## Target File (edit this file in place)
{{DOCUMENT_PATH}}

## Absolute rules
- Change ONLY the flagged lines below. Preserve every other line exactly.
- Do NOT delete content or drop any requirement. Keep the same meaning; only
  the framing changes from "this was changed/updated/previously X" to a plain
  present-tense statement of the design.
- Do NOT use history/changelog wording (previously, was updated, we fixed,
  changed from, addresses issue, per the review, changelog, …). State each fact
  as if it were always the plan.
- Do NOT commit; leave the edited file in the working tree.

## Flagged lines (rephrase each in place)
{{FLAGGED_LINES}}
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
struct TriagedFinding {
    location: String,
    section: String,
    summary: String,
    instruction: String,
    /// The reviewer's severity for this finding (`critical|high|medium|low`,
    /// lower-cased). Defaults to `"unset"` when a triage block omits SEVERITY
    /// (older triage output) so the mechanical apply path stays back-compatible.
    severity: String,
}

fn render_external_design_review_prompt(bundle_content: &str, persona: &str) -> String {
    EXTERNAL_DESIGN_REVIEW_PROMPT
        .replace("{{REVIEWER_PERSONA}}", persona)
        .replace("{{SUBSYSTEM_BUNDLE}}", bundle_content)
}

fn render_unprimed_triage_prompt(bundle_content: &str, review_output: &str) -> String {
    UNPRIMED_TRIAGE_PROMPT
        .replace("{{SUBSYSTEM_BUNDLE}}", bundle_content)
        .replace("{{REVIEW_OUTPUT}}", review_output)
}

fn render_frame_challenge_prompt(bundle_content: &str) -> String {
    FRAME_CHALLENGE_PROMPT.replace("{{SUBSYSTEM_BUNDLE}}", bundle_content)
}

/// How many OPEN frame challenges a lens answer reports.
///
/// An answer nobody can read is ONE open challenge, not zero. Returning zero
/// would be the same silent, directional failure as an unreadable verdict
/// counting as clean: `frame_challenge_open_count == 0` is one of the four gate
/// conditions, so a JSON parse error would be a vote for "the frame survives
/// scrutiny". The lens has to SAY the frame survives; failing to speak is not
/// saying it.
fn frame_challenge_open_count(answer: &str) -> usize {
    let Some(document) = extract_json_object(answer) else {
        return 1;
    };
    match serde_json::from_str::<serde_json::Value>(&document) {
        Ok(value) => match value.get("openChallenges").and_then(|value| value.as_array()) {
            Some(challenges) => challenges.len(),
            // Valid JSON that does not answer the question asked is not an
            // answer either.
            None => 1,
        },
        Err(_) => 1,
    }
}

/// Dispatch the frame-challenge lens over a bundle and MEASURE gate signal 3.
///
/// One helper, two round bodies. The rigid round measured it and `--review-only`
/// wrote a literal `0` beside it — an absence nobody had checked, serialized as
/// a measured zero into the durable ledger. Sharing the dispatch is what stops
/// that gap re-opening the next time a round body is added: a round that records
/// `:reviewers:` records a `frame_challenge_open_count` this function returned.
///
/// Silence is not the frame surviving scrutiny, in either direction: an
/// unreadable answer is one open challenge (see [`frame_challenge_open_count`])
/// and nobody answering at all is also one.
async fn measure_frame_challenge<F, Fut>(
    bundle_name: &str,
    bundle_content: &str,
    providers: &[provider_discovery::Provider],
    query_config: &QueryConfig,
    query: &F,
    artifact_dir: &Path,
) -> Result<MeasuredFrameChallenges>
where
    F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
    Fut: Future<Output = Vec<ProviderResult>>,
{
    let frame_prompt = render_frame_challenge_prompt(bundle_content);
    // One lens, one answer: the providers are asked IN TURN until one answers,
    // not all at once. A parallel fan-out kept only the first answer anyway, but
    // paid a deep-think answer from every reviewer and waited for the slowest —
    // a provider that hangs until its timeout held the whole round that long.
    let mut answer = None;
    for provider in providers {
        let results = query(&frame_prompt, std::slice::from_ref(provider), query_config).await;
        if let Ok(result) = first_successful_result(&results) {
            // A scraped piece of the lens's own prompt is no answer; ask the
            // next provider rather than count it.
            if answer_is_prompt_fragment(&result.content, &frame_prompt) {
                continue;
            }
            answer = Some(result.content.clone());
            break;
        }
    }
    let count = match answer {
        Some(content) => {
            std::fs::write(
                artifact_dir.join(format!("{bundle_name}--frame-challenge.txt")),
                &content,
            )?;
            frame_challenge_open_count(&content)
        }
        // Nobody answered the lens at all. Same rule: silence is not the frame
        // surviving scrutiny.
        None => 1,
    };
    if count > 0 {
        warn!(
            bundle = %bundle_name,
            open_challenges = count,
            "the frame-challenge lens left challenges open; the convergence \
             gate stays shut until they are answered"
        );
    }
    Ok(MeasuredFrameChallenges(count))
}

/// Recover a JSON object from an answer that may be wrapped in prose or fences.
fn extract_json_object(answer: &str) -> Option<String> {
    let start = answer.find('{')?;
    let end = answer.rfind('}')?;
    if end <= start {
        return None;
    }
    Some(answer[start..=end].to_string())
}

fn parse_reviewer_spec(raw: &str) -> Result<ReviewerSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        anyhow::bail!("reviewer spec cannot be empty");
    }
    let mut parts = trimmed.splitn(2, ':');
    let provider_name = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let persona = parts.next().map(|value| value.trim().to_ascii_lowercase());
    if provider_name.is_empty() {
        anyhow::bail!("reviewer spec {trimmed:?} is missing a provider name");
    }
    if persona.as_deref().is_some_and(str::is_empty) {
        anyhow::bail!("reviewer spec {trimmed:?} has an empty persona");
    }
    Ok(ReviewerSpec {
        provider_name,
        persona,
    })
}

fn sanitize_artifact_slug(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect()
}

fn bundle_topic(bundle_name: &str, bundle_content: &str) -> BundleTopic {
    // Bundle content reaches us in two header formats: `synthesize_project_bundle`
    // emits `# File: <name>`, while the native bundle packer (`pack_native`) emits
    // ``## `<repo-relative-path>` ``. Accept both and reduce each to the bare file
    // name so reviewer references — which cite the plain doc name (e.g. `API.md`),
    // not the include path — match regardless of how the bundle was assembled.
    let files = bundle_content
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let path = line
                .strip_prefix("# File: ")
                .or_else(|| line.strip_prefix("## `").and_then(|rest| rest.strip_suffix('`')))?;
            let name = std::path::Path::new(path.trim())
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or_else(|| path.trim());
            name.ends_with(".md").then(|| name.to_string())
        })
        .collect::<BTreeSet<_>>();
    // Distinctive content tokens make on-topic detection content-based rather than
    // filename-based: a thorough review of a cross-referencing spec legitimately
    // names foreign `.md` files (the mandatory "External dependencies I could not
    // verify" section), so we must recognise a review by the vocabulary of the
    // subsystem it actually engages, not by which filenames it cites.
    let mut content_tokens = collect_distinctive_tokens(bundle_content);
    // The stems of the bundle's own files are strong on-topic anchors even when the
    // reviewer paraphrases the filename (e.g. `enterprise-control-plane` for
    // `Enterprise-Control-Plane.md`).
    for file in &files {
        if let Some(stem) = file.strip_suffix(".md") {
            let stem = stem.to_ascii_lowercase();
            if stem.len() >= MIN_DISTINCTIVE_TOKEN_LEN {
                content_tokens.insert(stem);
            }
        }
    }
    BundleTopic {
        bundle_name: bundle_name.to_string(),
        files,
        content_tokens,
    }
}

/// Minimum length for a token to count as "distinctive" (short tokens are too
/// generic to tie a review to a specific subsystem).
const MIN_DISTINCTIVE_TOKEN_LEN: usize = 6;

/// Number of distinctive bundle tokens a review must share to be classed on-topic
/// on content grounds alone (when it names none of the bundle's files or name).
const ON_TOPIC_TOKEN_THRESHOLD: usize = 3;

/// Ubiquitous words that appear across essentially every spec and therefore carry
/// no signal about which subsystem a review engages.
const GENERIC_CONTENT_TOKENS: &[&str] = &[
    "should",
    "shall",
    "system",
    "design",
    "review",
    "section",
    "policy",
    "policies",
    "server",
    "client",
    "request",
    "requests",
    "response",
    "service",
    "services",
    "verify",
    "verified",
    "version",
    "example",
    "content",
    "control",
    "region",
    "regions",
    "default",
    "failure",
    "failover",
    "scenario",
    "recommended",
    "location",
    "problem",
    "severity",
    "finding",
    "findings",
    "specification",
    "document",
    "bundle",
    "external",
    "dependencies",
    "subsystem",
    "current",
    "update",
    "updated",
    "changed",
    "internal",
    "provider",
    "operation",
    "operations",
    "generation",
    "process",
    "processed",
    "support",
    "database",
    "network",
    "state",
    "states",
    "record",
    "records",
    "value",
    "values",
    "change",
    "changes",
    "column",
    "unique",
    "index",
    "table",
    "tables",
    "schema",
    "schemas",
    "identity",
    "identifier",
];

#[derive(Debug, Clone)]
struct BundleTopic {
    bundle_name: String,
    files: BTreeSet<String>,
    content_tokens: BTreeSet<String>,
}

/// Extract distinctive vocabulary from bundle content: `snake_case` identifiers,
/// and backtick-delimited identifiers. Generic words are filtered out so the set is
/// reasonably specific to this bundle. All tokens are lowercased.
fn collect_distinctive_tokens(bundle_content: &str) -> BTreeSet<String> {
    let generic: BTreeSet<&str> = GENERIC_CONTENT_TOKENS.iter().copied().collect();
    let mut tokens = BTreeSet::new();

    // snake_case identifiers anywhere in the prose (e.g. `auth_domain_policy`).
    for word in bundle_content.split(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_')) {
        let word = word.trim_matches('_');
        if word.len() < MIN_DISTINCTIVE_TOKEN_LEN {
            continue;
        }
        // Require a snake_case shape (an internal underscore joining alnum runs):
        // these are the schema/field identifiers that pin a review to a subsystem.
        if word.contains('_') && word.chars().any(|c| c.is_ascii_alphabetic()) {
            let lowered = word.to_ascii_lowercase();
            if !generic.contains(lowered.as_str()) {
                tokens.insert(lowered);
            }
        }
    }

    // Backtick-delimited identifiers, including single-word ones that are long
    // enough to be distinctive (e.g. `verified_domain`, `include_subdomains`).
    for segment in bundle_content.split('`').skip(1).step_by(2) {
        add_delimited_token(segment, &generic, &mut tokens);
    }

    tokens
}

fn add_delimited_token(segment: &str, generic: &BTreeSet<&str>, tokens: &mut BTreeSet<String>) {
    let token = segment.trim();
    // Only keep single-token identifiers (no whitespace): backticked code spans
    // that are whole clauses are not distinctive vocabulary.
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return;
    }
    let token: String = token
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || *ch == '_' || *ch == '-')
        .collect();
    let token = token.trim_matches(|ch| ch == '_' || ch == '-');
    if token.len() < MIN_DISTINCTIVE_TOKEN_LEN {
        return;
    }
    let lowered = token.to_ascii_lowercase();
    if !generic.contains(lowered.as_str()) {
        tokens.insert(lowered);
    }
}

fn review_is_on_topic(review_output: &str, topic: &BundleTopic) -> bool {
    let lowered = review_output.to_ascii_lowercase();
    let referenced_files = review_output
        .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | ';' | '(' | ')' | '[' | ']'))
        .filter_map(|token| {
            let token = token.trim_matches(|ch: char| matches!(ch, '.' | ':' | '"' | '\'' | '`'));
            token.ends_with(".md").then(|| token.to_string())
        })
        .collect::<BTreeSet<_>>();

    // Vacuous case: a review that names no `.md` files carries no filename signal to
    // adjudicate. Stay lenient — a false rejection aborts the whole campaign.
    if referenced_files.is_empty() {
        return true;
    }

    // Positive signal 1: the review names one of this bundle's files, or a file's
    // stem (the reviewer sometimes paraphrases `Foo-Bar.md` as `foo-bar`).
    let names_own_file = referenced_files.iter().any(|file| topic.files.contains(file))
        || topic.files.iter().any(|file| {
            file.strip_suffix(".md")
                .map(|stem| {
                    stem.len() >= MIN_DISTINCTIVE_TOKEN_LEN
                        && lowered.contains(&stem.to_ascii_lowercase())
                })
                .unwrap_or(false)
        });
    if names_own_file {
        return true;
    }

    // Positive signal 2: the review mentions the bundle name.
    if lowered.contains(&topic.bundle_name.to_ascii_lowercase()) {
        return true;
    }

    // Positive signal 3: the review shares enough of this bundle's distinctive
    // vocabulary — this is what recognises a thorough, on-topic review that cites
    // foreign specs only in its mandatory external-dependencies section.
    let shared_tokens = topic
        .content_tokens
        .iter()
        .filter(|token| lowered.contains(token.as_str()))
        .count();
    if shared_tokens >= ON_TOPIC_TOKEN_THRESHOLD {
        return true;
    }

    // No positive signal. Foreign `.md` mentions alone MUST NOT reject a review, so
    // classify as off-topic only when the review clearly engages a DIFFERENT
    // subsystem: it references foreign files, names none of this bundle's
    // files/stems/name, and shares essentially none of its distinctive vocabulary.
    // When the bundle has no distinctive vocabulary of its own to compare against
    // (nothing to be "different" from), default to on-topic (lenient).
    if topic.content_tokens.is_empty() {
        return true;
    }
    let references_foreign = referenced_files.iter().any(|file| !topic.files.contains(file));
    !(references_foreign && shared_tokens == 0)
}

fn render_review_prompt(
    bundle_content: &str,
    reviewer: &ResolvedReviewer,
    domain: RefinementDomain,
    guidance: Option<&str>,
) -> String {
    let mut prompt = render_external_design_review_prompt(bundle_content, &reviewer.persona);
    // In the research (completeness) domain the "review" is a facet angle probing
    // for MISSING features/coverage rather than soundness defects. Frame the angle
    // toward completeness so a clean angle means "no new feature/coverage gap".
    if matches!(domain, RefinementDomain::Research) {
        prompt.push_str(
            "\nThis is a COMPLETENESS review from the facet angle above: surface FEATURE and \
             COVERAGE GAPS the catalog is MISSING (features, edge cases, personas, market/\
             technical/competitive/user angles), not soundness defects. Report each missing \
             capability as a finding; if the catalog is complete from your facet, say so with no \
             findings.\n",
        );
    }
    if matches!(domain, RefinementDomain::Plan) {
        prompt.push_str(
            "\nThis is a COHERENCE review of a milestone PLAN: surface COHERENCE GAPS in the \
             milestone graph — dependency-soundness defects (cycles, deps that do not precede \
             their dependents), deliverables with no verification, orderings that violate stated \
             priorities, and goals with no covering milestone. Report each coherence gap as a \
             finding; if the plan is coherent from your angle, say so with no findings.\n",
        );
    }
    if matches!(
        reviewer.provider,
        provider_discovery::Provider::Agent { .. }
    ) {
        prompt.push_str(
            "\nUse web research where needed to verify external dependencies, standards, and current platform behavior.\n",
        );
    }
    // Operator steering guidance steers each reviewer via a clearly-delimited
    // section appended to the framing. Empty/absent leaves the prompt unchanged.
    if let Some(guidance) = guidance.map(str::trim).filter(|g| !g.is_empty()) {
        prompt.push_str(&format!(
            "\n## Additional reviewer guidance\n\n{guidance}\n"
        ));
    }
    prompt
}

/// The frame-challenge answer already on disk for this round, if `--reuse-reviews`
/// can stand on it: the file the lens writes, read back through the same
/// counter a fresh answer goes through.
fn reusable_frame_challenge(
    bundle_name: &str,
    review_dir: &Path,
) -> Option<MeasuredFrameChallenges> {
    let path = review_dir.join(format!("{bundle_name}--frame-challenge.txt"));
    let content = std::fs::read_to_string(&path).ok()?;
    info!(
        bundle = %bundle_name,
        path = %path.display(),
        "reusing the frame-challenge answer already on disk for this round"
    );
    Some(MeasuredFrameChallenges(frame_challenge_open_count(
        &content,
    )))
}

/// The raw review already on disk for this round and reviewer, if
/// `--reuse-reviews` can stand on it.
///
/// Reuse is held to exactly the checks a fresh answer must pass — substance and
/// on-topic — so a stub or an off-topic answer left behind by a failed round is
/// dispatched anew rather than recorded. The retries' `.attempt-N` files are
/// considered before the first attempt's, latest first: a round that died AFTER
/// a retry answered (a failed triage, a crash) left its substantive review in
/// that file, and dispatching the reviewer again is a deep-think answer paid
/// for nothing. Rejected copies (`.attempt-N.rejected.md`) are never reused.
fn reusable_review(
    bundle_name: &str,
    bundle_content: &str,
    bundle_topic: &BundleTopic,
    reviewer: &ResolvedReviewer,
    review_dir: &Path,
    domain: RefinementDomain,
    guidance: Option<&str>,
) -> Option<AcceptedReview> {
    let review_prompt = render_review_prompt(bundle_content, reviewer, domain, guidance);
    // Latest attempt first: the round died after the attempt that answered.
    let candidates = (2..=REVIEW_ATTEMPTS)
        .rev()
        .map(|attempt| {
            review_dir.join(format!(
                "{bundle_name}--{}.attempt-{attempt}.md",
                reviewer.artifact_slug
            ))
        })
        .chain(std::iter::once(
            review_dir.join(format!("{bundle_name}--{}.md", reviewer.artifact_slug)),
        ));
    for path in candidates {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        if let Some(reason) = review_substance_shortfall(&content, &review_prompt) {
            warn!(
                reviewer = %reviewer.distinct_perspective_key,
                path = %path.display(),
                "not reusing the review on disk: {reason}"
            );
            continue;
        }
        if !review_is_on_topic(&content, bundle_topic) {
            warn!(
                reviewer = %reviewer.distinct_perspective_key,
                path = %path.display(),
                "not reusing the review on disk: it reviews a different subsystem"
            );
            continue;
        }
        info!(
            reviewer = %reviewer.distinct_perspective_key,
            path = %path.display(),
            "reusing the review already on disk for this round"
        );
        return Some(AcceptedReview { content });
    }
    None
}

async fn query_reviewer_with_retry<F, Fut>(
    bundle_name: &str,
    bundle_content: &str,
    bundle_topic: &BundleTopic,
    reviewer: &ResolvedReviewer,
    query_config: &QueryConfig,
    query: &F,
    review_dir: &Path,
    domain: RefinementDomain,
    guidance: Option<&str>,
) -> Result<ReviewOutcome>
where
    F: Fn(&str, &[provider_discovery::Provider], &QueryConfig) -> Fut,
    Fut: Future<Output = Vec<ProviderResult>>,
{
    let review_prompt = render_review_prompt(bundle_content, reviewer, domain, guidance);
    let mut review_query_config = query_config.clone();
    review_query_config.incognito = true;
    let mut stub_reason = None;
    let mut last_error = None;
    for attempt in 1..=REVIEW_ATTEMPTS {
        let review_results = query(
            &review_prompt,
            std::slice::from_ref(&reviewer.provider),
            &review_query_config,
        )
        .await;
        // A transport failure (the composer never appeared, the page lost its
        // session check) is not this reviewer's verdict: ask again within the
        // attempt budget before giving up on the round.
        let review = match first_successful_result(&review_results) {
            Ok(review) => review,
            Err(error) => {
                warn!(
                    reviewer = %reviewer.distinct_perspective_key,
                    attempt,
                    error = %error,
                    "review query failed; asking again"
                );
                last_error = Some(error);
                continue;
            }
        };
        let review_path = if attempt == 1 {
            review_dir.join(format!("{bundle_name}--{}.md", reviewer.artifact_slug))
        } else {
            review_dir.join(format!(
                "{bundle_name}--{}.attempt-{attempt}.md",
                reviewer.artifact_slug
            ))
        };
        std::fs::write(&review_path, &review.content)?;
        if let Some(reason) = review_substance_shortfall(&review.content, &review_prompt) {
            stub_reason = Some(reason);
            continue;
        }
        if review_is_on_topic(&review.content, bundle_topic) {
            return Ok(ReviewOutcome::Accepted(AcceptedReview {
                content: review.content.clone(),
            }));
        }
        let rejected_path = review_dir.join(format!(
            "{bundle_name}--{}.attempt-{attempt}.rejected.md",
            reviewer.artifact_slug
        ));
        std::fs::write(&rejected_path, &review.content)?;
    }

    if let Some(reason) = stub_reason {
        return Ok(ReviewOutcome::Unsubstantial { reason });
    }
    if let Some(error) = last_error {
        return Err(error.context(format!(
            "reviewer {} could not be asked in {REVIEW_ATTEMPTS} attempts",
            reviewer.distinct_perspective_key
        )));
    }
    anyhow::bail!(
        "reviewer {} produced off-topic output for bundle {} {REVIEW_ATTEMPTS} times",
        reviewer.distinct_perspective_key,
        bundle_name
    )
}

/// The shortest answer that can be a design review.
///
/// The review prompt asks for findings with five labelled fields each plus a
/// mandatory closing section, so even a clean review is several hundred
/// characters. Chat automation has returned exit-0 answers of `(1)` (a citation
/// chip), `ZITADEL` (one inline code span) and a single truncated line; each of
/// those, sent on to triage, reads as "no findings".
const MIN_REVIEW_CHARS: usize = 400;

/// How many times a reviewer is asked before its answer is declared unusable,
/// and how many times its triage is asked. Chat automation fails in bursts
/// (a missing composer, a prompt echoed back, a stale login check): one retry
/// was not enough to ride out a burst, and every abandoned attempt after a
/// deep-think answer landed threw that answer away.
const REVIEW_ATTEMPTS: usize = 3;
const TRIAGE_ATTEMPTS: usize = 3;

/// How much of the prompt an answer must reproduce, ignoring whitespace, to be
/// the prompt echoed back rather than an answer to it.
const PROMPT_ECHO_PROBE_CHARS: usize = 200;

/// Why `review` cannot be a review of `prompt`, or `None` when it can be one.
///
/// Two failures, both seen from chat automation with exit status 0: an answer
/// too short to carry a review's mandatory sections, and the user's own message
/// scraped back as the answer — a long, perfectly on-topic text that is the
/// review PROMPT with its line breaks removed.
fn review_substance_shortfall(review: &str, prompt: &str) -> Option<String> {
    let chars = review.trim().chars().count();
    if chars < MIN_REVIEW_CHARS {
        return Some(format!(
            "the answer is {chars} characters, shorter than the {MIN_REVIEW_CHARS} a review \
             with its mandatory sections needs — most likely a truncated or mis-extracted answer"
        ));
    }
    answer_echoes_prompt(review, prompt).then(|| {
        "the answer begins with the review prompt itself — the chat automation returned \
         the question instead of the reply"
            .to_string()
    })
}

/// Whether `answer` is `prompt` scraped back as the reply.
///
/// The probe is taken from the ANSWER and looked up in the prompt, not the
/// other way round: a scraped echo does not start where the prompt starts.
/// Seen live, the chat automation returned the user turn with the prompt's
/// `# External Design Review` heading dropped by rendering, so an answer
/// compared against the prompt's own first characters passed as a review and
/// its triage certified a reviewer that had said nothing. The same scrape has
/// returned the TRIAGE prompt as the triage answer, whose embedded format
/// template then parsed as one placeholder finding.
/// Whether `answer` is a scraped FRAGMENT of `prompt` too short for the echo
/// probe — the frame-challenge lens has come back as just its prompt's heading,
/// `Frame Challenge` — or a longer echo [`answer_echoes_prompt`] recognises.
fn answer_is_prompt_fragment(answer: &str, prompt: &str) -> bool {
    let squeeze = |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let answer_squeezed = squeeze(answer);
    let prompt_squeezed = squeeze(prompt);
    (!answer_squeezed.is_empty() && prompt_squeezed.contains(&answer_squeezed))
        || answer_echoes_prompt(answer, prompt)
}

fn answer_echoes_prompt(answer: &str, prompt: &str) -> bool {
    let squeeze = |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
    let probe: String = squeeze(answer).chars().take(PROMPT_ECHO_PROBE_CHARS).collect();
    probe.chars().count() == PROMPT_ECHO_PROBE_CHARS && squeeze(prompt).contains(&probe)
}

/// What one reviewer dispatch produced.
enum ReviewOutcome {
    /// An on-topic review with substance.
    Accepted(AcceptedReview),
    /// Every attempt came back too short to be a review. Not a clean verdict:
    /// the reviewer is recorded as unreadable.
    Unsubstantial { reason: String },
}

/// The round number the next review of `bundle_name` will be recorded as.
fn next_round_number(ledger_path: &Path, bundle_name: &str) -> Result<usize> {
    let ledger = std::fs::read_to_string(ledger_path)
        .with_context(|| format!("failed to read {}", ledger_path.display()))?;
    Ok(find_subsystem_section(&ledger, bundle_name)
        .map(|(_, start, end)| count_rounds(&ledger[start..end]))
        .unwrap_or(0)
        + 1)
}

/// Where round `round` of `bundle_name` keeps its raw reviewer answers.
fn round_artifact_dir(artifact_root: &Path, bundle_name: &str, round: usize) -> PathBuf {
    artifact_root.join("reviews").join(bundle_name).join(format!("round-{round}"))
}

fn resolve_refinement_bundles(
    bundle_glob: Option<&str>,
    bundles: &BundlesConfig,
    project_dir: &Path,
) -> Result<Vec<(String, String)>> {
    if !bundles.is_empty() {
        let selected = if let Some(pattern) = bundle_glob {
            crate::bundle::select_bundles_by_glob(pattern, bundles)?
        } else {
            bundles.iter().map(|(name, cfg)| (name.clone(), cfg)).collect()
        };
        let repo_root = infer_refinement_repo_root(project_dir)?;
        return selected
            .into_iter()
            .map(|(name, cfg)| {
                // A pattern that matches nothing is a document the reviewers
                // silently never see — a renamed spec, a typo — and the review
                // then certifies a bundle that is not the one declared.
                let unmatched = crate::bundle::unmatched_patterns(cfg, &repo_root)?;
                if !unmatched.is_empty() {
                    anyhow::bail!(
                        "bundle {name:?} declares patterns that match no file under {}: {}",
                        repo_root.display(),
                        unmatched.join(", ")
                    );
                }
                let content = crate::bundle::pack_bundle(&name, cfg, &repo_root, None, None)?;
                Ok((name, content))
            })
            .collect();
    }

    eprintln!(
        "  No [bundles.*] are configured; packing every .md file in {} as bundle {:?}. \
         Repository-scope configuration (.agents/config.toml, .agents/config.user.toml) is \
         read only when the command runs as `ah --repo <path> ...`.",
        project_dir.display(),
        bundle_glob.unwrap_or("full-spec")
    );
    Ok(vec![(
        bundle_glob.unwrap_or("full-spec").to_string(),
        synthesize_project_bundle(project_dir)?,
    )])
}

fn infer_refinement_repo_root(project_dir: &Path) -> Result<PathBuf> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(project_dir)
        .reliable_output()
        .with_context(|| {
            format!(
                "failed to locate git repository root for refinement project {}",
                project_dir.display()
            )
        })?;
    if output.status.success() {
        return Ok(PathBuf::from(
            String::from_utf8(output.stdout)
                .context("git rev-parse --show-toplevel output is not valid UTF-8")?
                .trim(),
        ));
    }

    for ancestor in project_dir.ancestors() {
        if ancestor.join(".git").exists() || ancestor.join(".agents").exists() {
            return Ok(ancestor.to_path_buf());
        }
    }

    std::env::current_dir()
        .context("cannot determine current directory for bundle packing fallback")
}

fn synthesize_project_bundle(project_dir: &Path) -> Result<String> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(project_dir)?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    files.sort();

    let mut bundle = String::new();
    for path in files {
        let name = path.file_name().and_then(|value| value.to_str()).unwrap_or("unknown");
        bundle.push_str(&format!("# File: {name}\n\n"));
        bundle.push_str(&std::fs::read_to_string(&path)?);
        bundle.push_str("\n\n");
    }
    Ok(bundle)
}

/// One reviewer's triage, as a fact a round can act on.
///
/// THREE outcomes, not two. `Read` with an empty finding list is a CLEAN
/// reviewer — a positive statement by a model that answered in shape.
/// `Unreadable` is a reviewer that said nothing anyone can count, and the two
/// must never collapse into one another: an empty finding list ADVANCES the
/// convergence gate, so before this distinction existed any prose the parser
/// did not understand was a silent vote for "done" — the failure M15 closed on
/// the TypeScript side and left open here for Research and Plan.
#[derive(Debug, Clone, PartialEq, Eq)]
enum TriageOutcome {
    /// The verdict was read. The findings are what survived triage; an empty
    /// list means the reviewer genuinely reported nothing new.
    Read(Vec<TriagedFinding>),
    /// The verdict cannot be counted as a review, with the reason an operator
    /// needs — AND whatever findings were legible before it stopped making
    /// sense.
    ///
    /// The findings are not a consolation prize; they are the safe direction.
    /// Discarding them is what ADVANCES the gate: a triage answer carrying one
    /// well-formed `STATUS: ACCEPT` block and one malformed one would otherwise
    /// record `new_must_fix_count: 0`, which is the shape a survived re-review
    /// has. Keeping them makes the round dirty, which is what it is, and the
    /// reviewer still does not count as clean or as READ.
    Unreadable {
        reason: String,
        findings: Vec<TriagedFinding>,
    },
}

impl TriageOutcome {
    fn findings(&self) -> &[TriagedFinding] {
        match self {
            Self::Read(findings) => findings,
            Self::Unreadable { findings, .. } => findings,
        }
    }

    fn is_unreadable(&self) -> bool {
        matches!(self, Self::Unreadable { .. })
    }
}

impl TriagedFinding {
    /// Whether this is the triage prompt's format template rather than a
    /// finding: an angle-bracket placeholder where a value belongs, or the
    /// severity alternatives `critical|high|medium|low` where one severity
    /// belongs. Only the severity is held to the `|` test: a real summary may
    /// quote a table cell or a type union.
    fn is_template_placeholder(&self) -> bool {
        let angle = |value: &str| {
            let value = value.trim();
            value.starts_with('<') && value.ends_with('>')
        };
        angle(&self.location)
            || angle(&self.section)
            || angle(&self.summary)
            || angle(&self.severity)
            || self.severity.contains('|')
    }
}

/// The status tokens the un-primed triage prompt asks for. A verdict carrying
/// none of them is not a verdict at all.
const TRIAGE_STATUS_TOKENS: [&str; 3] = ["ACCEPT", "ALREADY_PRESENT", "NO_FINDINGS"];

/// Whether a round with no findings may be recorded at all, and on what terms.
///
/// The shortfall SPLITS by cause, exactly as `runRefinementRound` does on the
/// TypeScript side:
///
/// * No readable verdict from anybody — a broken round. Recording it would write
///   a ledger entry asserting a re-review that never happened.
/// * Too few clean reviewers and nothing was unreadable — the ROSTER is too
///   small. Nothing went wrong in this round; there were simply never enough
///   independent perspectives for a convergence claim, which is a configuration
///   error that fails immediately rather than burning a reviewer budget to reach
///   the same verdict slowly.
/// * Too few clean reviewers BECAUSE a verdict was unreadable — the round
///   happened and its signals are real. It is recorded and warned about, and the
///   refusal belongs to the durable gate: `convergence_signals` counts the READ
///   reviewers and stalls the subsystem. That is only safe because the durable
///   gate now enforces the same floor.
fn enforce_round_eligibility(
    domain: RefinementDomain,
    bundle_name: &str,
    round_label: &str,
    findings_len: usize,
    clean_reviewers: usize,
    read_reviewers: usize,
    unreadable_reviewers: &[(String, String)],
) -> Result<()> {
    if findings_len > 0 {
        return Ok(());
    }
    if read_reviewers == 0 {
        let reasons = unreadable_reviewers
            .iter()
            .map(|(key, reason)| format!("  - {key}: {reason}"))
            .collect::<Vec<_>>()
            .join("\n");
        anyhow::bail!(
            "{round_label} for {bundle_name} produced no readable verdict from any reviewer:\n\
             {reasons}"
        );
    }
    if meets_reviewer_floor(clean_reviewers) {
        return Ok(());
    }
    if unreadable_reviewers.is_empty() {
        match domain {
            RefinementDomain::Spec => anyhow::bail!(
                "{round_label} for {bundle_name} is not convergence-eligible: need at least {MIN_CLEAN_INDEPENDENT_REVIEWERS} distinct reviewers, got {clean_reviewers}"
            ),
            RefinementDomain::Research => anyhow::bail!(
                "completeness claim for {bundle_name} refused: a single facet angle cannot certify completeness — need at least {MIN_CLEAN_INDEPENDENT_REVIEWERS} independent facet angles, got {clean_reviewers}"
            ),
            RefinementDomain::Plan => anyhow::bail!(
                "coherence claim for {bundle_name} refused: a single reviewer cannot certify milestone-graph coherence — need at least {MIN_CLEAN_INDEPENDENT_REVIEWERS} independent coherence reviewers, got {clean_reviewers}"
            ),
        }
    }
    warn!(
        bundle = %bundle_name,
        clean_reviewers,
        unreadable = unreadable_reviewers.len(),
        needed = MIN_CLEAN_INDEPENDENT_REVIEWERS,
        "{round_label} is not convergence-eligible; recording it so the round is visible \
         evidence, and leaving the refusal to the durable convergence gate"
    );
    Ok(())
}

/// Parse the native un-primed triage output, distinguishing "read, no findings"
/// from "could not read".
///
/// Readability is decided by whether the answer carries a status token the
/// prompt asked for. `ALREADY_PRESENT` and `NO_FINDINGS` are both positive
/// statements that nothing new survived triage; free prose that names no status
/// at all is a reviewer nobody can count, and it is reported as such rather than
/// returned as an empty finding list.
fn parse_triaged_findings(content: &str) -> TriageOutcome {
    let outcome = parse_triaged_findings_as_lines(content);
    if !outcome.is_unreadable() {
        return outcome;
    }
    // The chat transports that carry a triage answer through a browser hand
    // back the rendered text, and rendering a markdown list drops the `- `
    // bullets and the line breaks: `- STATUS: ACCEPT\n  SEVERITY: high\n
    // LOCATION: A.md …` arrives as `STATUS: ACCEPTSEVERITY: highLOCATION: A.md…`
    // on ONE line. The line parser then sees a single `STATUS: ACCEPT` block
    // with no fields and reports every reviewer unreadable, which is a whole
    // round of deep-think reviews thrown away over a formatting accident.
    // Reflowing the known field keys back onto their own lines recovers the
    // answer exactly; a well-formed answer is never reflowed, so this cannot
    // change what a legible triage says.
    let reflowed = reflow_collapsed_triage(content);
    if reflowed == content {
        return outcome;
    }
    let retried = parse_triaged_findings_as_lines(&reflowed);
    if retried.is_unreadable() && retried.findings().len() <= outcome.findings().len() {
        return outcome;
    }
    retried
}

/// The field keys a triage block carries, in the order the prompt asks for
/// them. `STATUS` is handled separately because it also opens a block.
const TRIAGE_BLOCK_FIELDS: [&str; 5] =
    ["SEVERITY", "LOCATION", "SECTION", "SUMMARY", "INSTRUCTION"];

/// Put every triage field key at the start of its own line.
///
/// Keys are matched as `KEY: ` anywhere in the text — a collapsed answer has no
/// whitespace between a value and the next key, so a word-boundary test would
/// miss exactly the case this exists for. A value that itself contains an
/// upper-case key followed by a colon is split wrongly, which is the same
/// outcome the line parser already had for that value.
fn reflow_collapsed_triage(content: &str) -> String {
    let mut text = content.replace("- STATUS: ", "STATUS: ");
    text = text.replace("STATUS: ", "\n- STATUS: ");
    for key in TRIAGE_BLOCK_FIELDS {
        let marker = format!("{key}: ");
        text = text.replace(&marker, &format!("\n  {marker}"));
    }
    // Each replacement may have produced a line that is only indentation;
    // `lines()` + `trim()` in the field extractor ignores those, but the block
    // splitter keys on `\n- STATUS: ` and a leading newline would leave an
    // empty first block. Trim it; empty blocks are skipped anyway.
    text.trim_start_matches('\n').to_string()
}

fn parse_triaged_findings_as_lines(content: &str) -> TriageOutcome {
    let mut findings = Vec::new();
    let normalized = if content.contains("\n- STATUS: ") {
        content.to_string()
    } else {
        format!("- STATUS: {content}")
    };
    let mut saw_status_token = false;
    // The reason the FIRST malformed block gave, if any. Parsing continues past
    // it: a later block that IS well-formed is a finding somebody has to act on,
    // and dropping it would make the round look cleaner than it is.
    let mut malformed: Option<String> = None;
    for block in normalized.split("\n- STATUS: ").filter(|block| !block.trim().is_empty()) {
        let block = if TRIAGE_STATUS_TOKENS.iter().any(|token| block.starts_with(token)) {
            format!("- STATUS: {block}")
        } else {
            block.to_string()
        };
        if TRIAGE_STATUS_TOKENS
            .iter()
            .any(|token| block.contains(&format!("STATUS: {token}")))
        {
            saw_status_token = true;
        }
        if !block.contains("STATUS: ACCEPT") {
            continue;
        }
        // SEVERITY is optional for back-compat with older triage output; when a
        // block omits it we default to "unset" rather than hard-erroring. When
        // present, normalize to lower-case so `:severity:` values are consistent.
        let severity = extract_triage_field(&block, "SEVERITY")
            .map(|value| value.trim().to_ascii_lowercase())
            .unwrap_or_else(|_| "unset".to_string());
        // A block that CLAIMS to be an accepted finding and then omits a field
        // the apply step needs is not a finding and is not a clean review
        // either. Reporting it unreadable keeps it out of both counts; the old
        // hard error aborted the whole campaign over one malformed block.
        let parsed = (|| {
            let finding = TriagedFinding {
                location: extract_triage_field(&block, "LOCATION")?,
                section: extract_triage_field(&block, "SECTION")?,
                summary: extract_triage_field(&block, "SUMMARY")?,
                instruction: extract_triage_field(&block, "INSTRUCTION")?,
                severity,
            };
            // The prompt's own format template, echoed back, parses as a
            // finding located at `<document path>` with severity
            // `critical|high|medium|low`. That is nobody's verdict.
            if finding.is_template_placeholder() {
                anyhow::bail!("the block is the prompt's own format template, not a finding");
            }
            Ok::<_, anyhow::Error>(finding)
        })();
        match parsed {
            Ok(finding) => findings.push(finding),
            Err(error) => {
                malformed.get_or_insert_with(|| {
                    format!("a `STATUS: ACCEPT` block could not be read: {error}")
                });
            }
        }
    }
    if !saw_status_token {
        return TriageOutcome::Unreadable {
            reason: format!(
                "no `- STATUS:` verdict in the triage answer (expected one of {}); \
                 a verdict nobody can read is neither clean nor dirty",
                TRIAGE_STATUS_TOKENS.join(", ")
            ),
            // Nothing was legible, so there is nothing to carry.
            findings: Vec::new(),
        };
    }
    // A malformed block does not abort the campaign and does not count the
    // reviewer clean — and it does not throw away the blocks that DID parse.
    if let Some(reason) = malformed {
        return TriageOutcome::Unreadable { reason, findings };
    }
    TriageOutcome::Read(findings)
}

fn extract_triage_field(block: &str, key: &str) -> Result<String> {
    block
        .lines()
        .find_map(|line| line.trim().strip_prefix(&format!("{key}: ")).map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("triage output missing {key} field"))
}

/// The primed cross-spec evaluator's verdict on a single reviewer finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindingVerdict {
    /// Apply this finding's edit.
    Accept,
    /// Do not apply — wrong, out of scope, or already covered by a sibling spec.
    Reject,
    /// Valid but not for this round (needs more context / a separate change).
    Defer,
}

impl FindingVerdict {
    fn as_str(self) -> &'static str {
        match self {
            Self::Accept => "accept",
            Self::Reject => "reject",
            Self::Defer => "defer",
        }
    }

    /// Parse a `:verdict:` drawer value. `pending`/empty (an un-evaluated
    /// finding) parses to `None`; an unrecognised value is an error so a typo in
    /// the evaluation document fails loudly instead of silently applying nothing.
    fn parse(raw: &str) -> Result<Option<Self>> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "pending" => Ok(None),
            "accept" | "accepted" => Ok(Some(Self::Accept)),
            "reject" | "rejected" => Ok(Some(Self::Reject)),
            "defer" | "deferred" => Ok(Some(Self::Defer)),
            other => anyhow::bail!(
                "unrecognised :verdict: {other:?} (expected accept|reject|defer|pending)"
            ),
        }
    }
}

/// A reviewer finding carried through the primed cross-spec evaluation stage.
///
/// It holds the raw finding (location/section/summary/problem/instruction) plus
/// provenance (`finding_id`, reviewer-assigned `severity`, source `reviewer`)
/// and — once the primed evaluator has judged it — a `verdict`, `rationale`, and
/// optional `regraded_severity`. It serializes to a TYPED ORG-MODE headline with
/// a `:PROPERTIES:` drawer: the same schema-on-Markdown convention the
/// refinement ledger uses, so the intermediate findings/evaluation documents
/// stay human-readable and greppable while the code parses and validates the
/// typed fields.
#[derive(Debug, Clone, PartialEq, Eq)]
struct EvaluatedFinding {
    finding_id: String,
    severity: String,
    reviewer: String,
    location: String,
    section: String,
    summary: String,
    problem: String,
    instruction: String,
    verdict: Option<FindingVerdict>,
    rationale: String,
    regraded_severity: Option<String>,
}

impl EvaluatedFinding {
    /// The effective severity the evaluator settled on (its regrade if any,
    /// otherwise the reviewer's original). Reported per finding by the
    /// `--apply-findings` summary (see `run_apply_findings`).
    fn effective_severity(&self) -> &str {
        self.regraded_severity.as_deref().unwrap_or(&self.severity)
    }

    /// Collapse to the minimal shape the mechanical apply consumes. Used by
    /// `--apply-findings` to feed accepted findings into `apply_findings_with_agent`.
    fn to_triaged(&self) -> TriagedFinding {
        TriagedFinding {
            location: self.location.clone(),
            section: self.section.clone(),
            summary: self.summary.clone(),
            instruction: self.instruction.clone(),
            severity: self.severity.clone(),
        }
    }
}

/// Render a round's aggregated findings as a typed org-mode document for the
/// primed evaluator to judge. Each finding is a headline with a `:PROPERTIES:`
/// drawer (`:verdict: pending` awaiting the evaluator's call) plus a body with
/// `Problem:` / `Instruction:` and an empty `Rationale:` line to fill in.
fn emit_findings_org(subsystem: &str, round: usize, findings: &[EvaluatedFinding]) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "#+TITLE: Refinement findings — {subsystem} — round {round}"
    );
    let _ = writeln!(out, "#+SUBSYSTEM: {subsystem}");
    let _ = writeln!(
        out,
        "#+INSTRUCTIONS: You have read ALL specs. For each finding set :verdict: \
         to accept, reject, or defer, add a one-line Rationale, and optionally \
         :regraded_severity:. Reject findings that are wrong, out of scope, or \
         already covered by a sibling spec. Only accepted findings are applied."
    );
    for finding in findings {
        let _ = writeln!(out, "\n* {}: {}", finding.finding_id, finding.summary);
        let _ = writeln!(out, "  :PROPERTIES:");
        let _ = writeln!(out, "  :finding_id: {}", finding.finding_id);
        let _ = writeln!(out, "  :severity: {}", finding.severity);
        let _ = writeln!(out, "  :reviewer: {}", finding.reviewer);
        let _ = writeln!(out, "  :location: {}", finding.location);
        let _ = writeln!(out, "  :section: {}", finding.section);
        let _ = writeln!(
            out,
            "  :verdict: {}",
            finding.verdict.map(FindingVerdict::as_str).unwrap_or("pending")
        );
        let _ = writeln!(
            out,
            "  :regraded_severity: {}",
            finding.regraded_severity.as_deref().unwrap_or("")
        );
        let _ = writeln!(out, "  :END:");
        let _ = writeln!(out, "  Problem: {}", finding.problem);
        let _ = writeln!(out, "  Instruction: {}", finding.instruction);
        let _ = writeln!(out, "  Rationale: {}", finding.rationale);
    }
    out
}

/// Parse a typed-org findings/evaluation document back into `EvaluatedFinding`s.
/// Tolerates the un-evaluated form (`:verdict: pending`, empty Rationale) and
/// the evaluated form the supervisor writes back. A malformed drawer (missing a
/// required typed field) or an unrecognised verdict is a hard error.
fn parse_evaluation_org(content: &str) -> Result<Vec<EvaluatedFinding>> {
    let mut findings = Vec::new();
    // Split on top-level org headlines (`* `), ignoring the `#+` preamble.
    for block in content.split("\n* ").skip(1) {
        let block = block.trim_end();
        let drawer = |key: &str| property_value(block, &format!(":{key}:"));
        let finding_id = drawer("finding_id")
            .ok_or_else(|| anyhow::anyhow!("findings doc block missing :finding_id:"))?;
        let regraded = drawer("regraded_severity").filter(|value| !value.trim().is_empty());
        findings.push(EvaluatedFinding {
            severity: drawer("severity").unwrap_or_default(),
            reviewer: drawer("reviewer").unwrap_or_default(),
            location: drawer("location")
                .ok_or_else(|| anyhow::anyhow!("finding {finding_id} missing :location:"))?,
            section: drawer("section").unwrap_or_default(),
            summary: org_headline_summary(block),
            problem: org_body_field(block, "Problem"),
            instruction: org_body_field(block, "Instruction"),
            verdict: FindingVerdict::parse(&drawer("verdict").unwrap_or_default())?,
            rationale: org_body_field(block, "Rationale"),
            regraded_severity: regraded,
            finding_id,
        });
    }
    Ok(findings)
}

/// Parse an evaluation document and return ONLY the findings the primed
/// evaluator accepted (`:verdict: accept`), preserving document order. This is
/// the core `--apply-findings` selection logic, extracted as a pure function so
/// it is deterministically unit-testable without launching an apply agent:
/// rejected/deferred/pending findings are dropped, and an unrecognised verdict
/// still fails loudly (via `parse_evaluation_org`).
fn select_accepted_findings(content: &str) -> Result<Vec<EvaluatedFinding>> {
    Ok(parse_evaluation_org(content)?
        .into_iter()
        .filter(|finding| finding.verdict == Some(FindingVerdict::Accept))
        .collect())
}

/// The summary text from a finding headline `"<id>: <summary>"` (the part after
/// the first colon), or the whole first line if there is no colon.
fn org_headline_summary(block: &str) -> String {
    let headline = block.lines().next().unwrap_or_default();
    headline
        .split_once(':')
        .map(|(_, rest)| rest.trim())
        .unwrap_or(headline.trim())
        .to_string()
}

/// Extract a labelled body field (`Problem:` / `Instruction:` / `Rationale:`)
/// from a finding block: the text after the label, continued across following
/// indented lines until the next label, headline, or drawer boundary.
fn org_body_field(block: &str, label: &str) -> String {
    let mut lines = block.lines();
    let mut collected: Vec<String> = Vec::new();
    let is_boundary = |line: &str| {
        let t = line.trim();
        t.starts_with(':')
            || t.starts_with("* ")
            || ["Problem:", "Instruction:", "Rationale:"].iter().any(|l| t.starts_with(l))
    };
    while let Some(line) = lines.next() {
        if let Some(rest) = line.trim().strip_prefix(&format!("{label}:")) {
            collected.push(rest.trim().to_string());
            for cont in lines.by_ref() {
                if is_boundary(cont) {
                    break;
                }
                let cont = cont.trim();
                if !cont.is_empty() {
                    collected.push(cont.to_string());
                }
            }
            break;
        }
    }
    collected.join(" ").trim().to_string()
}

// `apply_findings_with_query` — the chat-model whole-document apply the
// agent-edit flow replaced — lived here, `#[cfg(test)]` with only test
// callers. M36 deleted the last of those callers with the retiring engine's
// tests, and the destructive behaviour it documented is now guarded where it
// can still happen: the gutting floor in `apply_findings_with_agent`, and
// `assertNotGutted` on the TypeScript side.

/// Changelog/history-narration markers that must not appear in newly-added
/// spec lines, so refined specs read as a timeless design-as-planned document
/// rather than a diff log.
///
/// The markers are PHRASE-scoped, not bare words. An earlier version banned the
/// bare substrings `"fixed"`, `"updated"`, and `"previously"`, which false-
/// positived on ordinary design prose — real dogfood rounds aborted on the
/// legitimate lines "…the external anchor updated to the joined head" (runtime
/// behavior, not edit history) and "…previously seen for that lease" (a prior
/// runtime observation). Scoping to phrases like "was updated" / "we fixed" /
/// "previously documented" catches the edit narration ("this section was
/// updated to add X", "we fixed the issue") while leaving domain prose alone.
/// Because a single fatal marker discards an entire otherwise-complete apply,
/// the production apply path repairs violations (see `apply_findings_with_agent`)
/// rather than aborting on the first slip.
const DESIGN_VOICE_BANNED_MARKERS: &[&str] = &[
    "previously documented",
    "previously said",
    "previously specified",
    "previously stated",
    "previously required",
    "changed from",
    "addresses issue",
    "addresses the issue",
    "review found",
    "as noted in the review",
    "per the review",
    "changelog",
    "was updated",
    "has been updated",
    "now updated",
    "we updated",
    "updated to reflect",
    "updated to address",
    "was fixed",
    "has been fixed",
    "now fixed",
    "we fixed",
];

/// Collect every design-as-planned voice violation in the lines added between
/// `original` and `updated`, as `(banned marker, offending line)` pairs. Empty
/// when the added prose is clean. Shared by the fatal lint and the apply-path
/// repair loop.
fn design_voice_violations(original: &str, updated: &str) -> Vec<(&'static str, String)> {
    let mut violations = Vec::new();
    for added_line in added_lines(original, updated) {
        let lowered = added_line.to_lowercase();
        if let Some(banned) = DESIGN_VOICE_BANNED_MARKERS.iter().find(|b| lowered.contains(**b)) {
            violations.push((*banned, added_line.trim().to_string()));
        }
    }
    violations
}

fn added_lines(original: &str, updated: &str) -> Vec<String> {
    let mut original_counts = BTreeMap::new();
    for line in original.lines() {
        *original_counts.entry(line).or_insert(0usize) += 1;
    }

    let mut added = Vec::new();
    for line in updated.lines() {
        match original_counts.get_mut(line) {
            Some(count) if *count > 0 => *count -= 1,
            _ => added.push(line.to_string()),
        }
    }
    added
}

pub(crate) fn record_round_in_ledger(
    ledger_path: &Path,
    bundle_name: &str,
    bundle_content: &str,
    record: &LedgerRoundRecord,
) -> Result<()> {
    let mut ledger = std::fs::read_to_string(ledger_path)?;
    let milestone_id = ensure_subsystem_milestone(&mut ledger, bundle_name, bundle_content);
    refresh_document_metadata(&mut ledger, &milestone_id);
    append_round_to_subsystem(&mut ledger, bundle_name, record)?;
    refresh_subsystem_progress(&mut ledger, bundle_name)?;
    refresh_ledger_progress(&mut ledger)?;
    std::fs::write(ledger_path, ledger)?;
    Ok(())
}

pub(crate) fn read_refinement_ledger(ledger_path: &Path) -> Result<RefinementLedger> {
    parse_refinement_ledger(&std::fs::read_to_string(ledger_path)?)
}

fn subsystem_is_converged(ledger_path: &Path, bundle_name: &str) -> Result<bool> {
    let ledger = read_refinement_ledger(ledger_path)?;
    Ok(ledger
        .subsystems
        .iter()
        .find(|subsystem| subsystem.bundle_name == bundle_name)
        .is_some_and(subsystem_has_converged))
}

/// Maximum number of external relaunches the watchdog performs after an
/// unclean supervisor exit before giving up on the spec-refinement campaign.
pub(crate) const SPEC_REFINE_MAX_RELAUNCHES: u32 = 8;

/// Whether EVERY subsystem tracked in the ledger has met the convergence gate.
///
/// Used by the agentic relaunch watchdog as the campaign's terminal-state probe:
/// once the ledger reports full convergence, a crashed supervisor is treated as
/// complete rather than relaunched. Returns `false` if the ledger is missing,
/// unparseable, or empty (an empty ledger has not converged anything yet).
pub(crate) fn refinement_ledger_fully_converged(ledger_path: &Path) -> bool {
    let Ok(ledger) = read_refinement_ledger(ledger_path) else {
        return false;
    };
    !ledger.subsystems.is_empty() && ledger.subsystems.iter().all(subsystem_has_converged)
}

/// Decide the relaunch watchdog's completion probe for a supervised campaign,
/// per loop mode. This is the seam that distinguishes the loop taxonomy at the
/// launch boundary:
///
/// - **Agentic** — the supervisor AGENT itself decides when to stop and ENDS
///   ITS TURN NATURALLY (a clean exit ends the command). The watchdog must be
///   PURE crash-resume, so we return `None`: no ledger-gate probe is consulted,
///   and a crashed supervisor is relaunched only to recover the crash — never to
///   force the mechanical convergence gate to flip.
/// - **Smart** (M4) / any gate-driven mode — the mechanical convergence gate
///   decides the terminal state, so we hand the `ledger_gate` probe to the
///   watchdog: after an unclean exit, a converged ledger is treated as a benign
///   completion and relaunch-until-converged is in effect.
/// - **Rigid** — never launches a supervisor, so it has no probe (`None`).
///
/// Kept as a pure function over the loop mode + a gate closure so the per-mode
/// completion contract is unit-testable without launching a supervisor.
fn agentic_completion_probe<'a>(
    loop_mode: SpecRefineLoopMode,
    ledger_gate: &'a (dyn Fn() -> bool + 'a),
) -> Option<&'a (dyn Fn() -> bool + 'a)> {
    match loop_mode {
        // Trust the supervisor's natural turn-end; watchdog is crash-resume only.
        SpecRefineLoopMode::Agentic => None,
        // Gate-driven modes let the ledger convergence gate declare completion.
        SpecRefineLoopMode::Smart => Some(ledger_gate),
        // Rigid does not run a supervisor at all.
        SpecRefineLoopMode::Rigid => None,
    }
}

/// Render the `subagent-spec-refinement.md` driver prompt with campaign vars
/// substituted. Reuses the shared workflow-file extraction + substitution helpers
/// from the `ah implement` agentic runtime so both driver prompts stay canonical.
fn render_spec_refinement_driver_prompt(
    ah_lib: &AhLib,
    project_name: &str,
    ledger_path: &Path,
    workspace: &Path,
    agent: &str,
    pin_agent: bool,
    domain: RefinementDomain,
    guidance: Option<&str>,
) -> Result<String> {
    let raw = crate::implement::load_workflow_content(ah_lib, domain.driver_workflow())?;
    let body = crate::implement::extract_workflow_prompt(&raw).ok_or_else(|| {
        anyhow::anyhow!(
            "refinement driver workflow {} has no fenced ``` prompt block under `## Prompt`",
            domain.driver_workflow()
        )
    })?;

    let agent_policy = crate::implement::agent_policy_line(agent, pin_agent);
    // The shared substitution helper maps `${milestone_file_path}` → the ledger
    // path and `${workspace}` → the repo. Spec refinement additionally uses
    // `${project_name}`, which we substitute here before delegating.
    let body = body.replace("${project_name}", project_name);
    // Operator steering guidance: substitute `${guidance}` if the workflow
    // template exposes the placeholder; otherwise append a clearly-delimited
    // section so the steering still reaches the supervisor. When guidance is
    // empty/absent the `${guidance}` placeholder collapses to nothing and no
    // section is appended, keeping the prompt byte-identical to before.
    let guidance = guidance.map(str::trim).filter(|g| !g.is_empty());
    let has_placeholder = body.contains("${guidance}");
    let body = body.replace("${guidance}", guidance.unwrap_or(""));
    let mut rendered = crate::implement::substitute_driver_vars(
        &body,
        &ledger_path.display().to_string(),
        &workspace.display().to_string(),
        agent,
        &agent_policy,
    );
    if let Some(guidance) = guidance {
        if !has_placeholder {
            rendered.push_str(&format!(
                "\n\n## Operator steering guidance\n\n{guidance}\n"
            ));
        }
    }
    Ok(rendered)
}

fn ensure_subsystem_milestone(
    ledger: &mut String,
    bundle_name: &str,
    bundle_content: &str,
) -> String {
    if let Some((milestone_id, _, _)) = find_subsystem_section(ledger, bundle_name) {
        return milestone_id;
    }

    let milestone_id = format!("M{}", next_milestone_number(ledger));
    let files = extract_bundle_files(bundle_content);
    let key_source_files = if files.is_empty() {
        "    - (bundle pack did not enumerate source files)\n".to_string()
    } else {
        files
            .iter()
            .map(|path| {
                format!(
                    "    - {} - Included in the subsystem refinement bundle\n",
                    path
                )
            })
            .collect::<String>()
    };

    ledger.push_str(&format!(
        "\n** {milestone_id}: {bundle_name}\n\
   :PROPERTIES:\n\
   :status: in_progress\n\
   :depends_on: M0\n\
   :subsystem: {bundle_name}\n\
   :latest_round: 0\n\
   :latest_reviewers: none\n\
   :latest_new_must_fix_count: 0\n\
   :latest_contradictions_introduced: 0\n\
   :latest_rounds_since_new_must_fix: 0\n\
   :latest_consolidation_passes: 0\n\
   :latest_convergence_verdict: pending\n\
   :END:\n\
\n\
*** Deliverables\n\
    - [ ] Reach convergence for subsystem `{bundle_name}`\n\
\n\
*** Verification\n\
    - test_name: refinement_rounds_recorded_{bundle_slug}\n\
      description: Durable refinement ledger captures per-round review metrics for subsystem `{bundle_name}`.\n\
      status: pending\n\
\n\
*** Implementation Details\n\
    Round history for subsystem `{bundle_name}`.\n\
\n\
*** Key Source Files\n\
{key_source_files}\n\
*** Outstanding Tasks\n\
    - [ ] Continue refinement rounds until the convergence gate marks this subsystem completed\n",
        bundle_slug = sanitize_artifact_slug(bundle_name),
    ));
    milestone_id
}

fn append_round_to_subsystem(
    ledger: &mut String,
    bundle_name: &str,
    record: &LedgerRoundRecord,
) -> Result<()> {
    let (_, section_start, section_end) = find_subsystem_section(ledger, bundle_name)
        .ok_or_else(|| anyhow::anyhow!("missing subsystem milestone for bundle {bundle_name}"))?;
    let section = &ledger[section_start..section_end];
    let round_number = count_rounds(section) + 1;
    let rounds_since_new_must_fix = if record.new_must_fix_count > 0 {
        0
    } else {
        last_rounds_since_new_must_fix(section).unwrap_or(0) + 1
    };
    let accepted_summaries = if record.accepted_summaries.is_empty() {
        "     - none\n".to_string()
    } else {
        record
            .accepted_summaries
            .iter()
            .map(|summary| format!("     - {}\n", summary))
            .collect::<String>()
    };
    let checkpoint_commit = record.checkpoint_commit.as_deref().unwrap_or("none");

    let round_block = format!(
        "**** Round {round_number}\n\
     :PROPERTIES:\n\
     :reviewers: {reviewers}\n\
     :new_must_fix_count: {new_must_fix_count}\n\
     :contradictions_introduced: {contradictions_introduced}\n\
     :frame_challenge_open_count: {frame_challenge_open_count}\n\
     :rounds_since_new_must_fix: {rounds_since_new_must_fix}\n\
     :consolidation_passes: {consolidation_passes}\n\
     :convergence_verdict: {convergence_verdict}\n\
     :checkpoint_commit: {checkpoint_commit}\n\
     :END:\n\
\n\
     Accepted finding summaries:\n\
{accepted_summaries}\n",
        reviewers = record.reviewers.join(", "),
        new_must_fix_count = record.new_must_fix_count,
        contradictions_introduced = record.contradictions_introduced,
        frame_challenge_open_count = record.frame_challenge_open_count,
        rounds_since_new_must_fix = rounds_since_new_must_fix,
        consolidation_passes = record.consolidation_passes,
        convergence_verdict = record.convergence_verdict,
    );

    let insert_at = if let Some(relative) = section.find("\n*** Outstanding Tasks") {
        section_start + relative + 1
    } else {
        section_end
    };
    ledger.insert_str(insert_at, &round_block);
    Ok(())
}

fn refresh_subsystem_progress(ledger: &mut String, bundle_name: &str) -> Result<()> {
    let (_, section_start, section_end) = find_subsystem_section(ledger, bundle_name)
        .ok_or_else(|| anyhow::anyhow!("missing subsystem milestone for bundle {bundle_name}"))?;
    let mut section = ledger[section_start..section_end].to_string();
    let subsystem = parse_subsystem_from_section(&section)?
        .ok_or_else(|| anyhow::anyhow!("failed to re-parse subsystem section for {bundle_name}"))?;
    let latest = subsystem.rounds.last();
    let converged = subsystem_has_converged(&subsystem);
    replace_last_property_value(
        &mut section,
        ":convergence_verdict:",
        if converged {
            "converged"
        } else {
            "needs_changes"
        },
    );

    replace_property_value(
        &mut section,
        ":status:",
        if converged {
            "completed"
        } else {
            "in_progress"
        },
    );
    replace_property_value(
        &mut section,
        ":latest_round:",
        &latest
            .map(|round| round.round_number.to_string())
            .unwrap_or_else(|| "0".to_string()),
    );
    replace_property_value(
        &mut section,
        ":latest_reviewers:",
        &latest
            .map(|round| {
                if round.reviewers.is_empty() {
                    "none".to_string()
                } else {
                    round.reviewers.join(", ")
                }
            })
            .unwrap_or_else(|| "none".to_string()),
    );
    replace_property_value(
        &mut section,
        ":latest_new_must_fix_count:",
        &latest
            .map(|round| round.new_must_fix_count.to_string())
            .unwrap_or_else(|| "0".to_string()),
    );
    replace_property_value(
        &mut section,
        ":latest_contradictions_introduced:",
        &latest
            .map(|round| round.contradictions_introduced.to_string())
            .unwrap_or_else(|| "0".to_string()),
    );
    replace_property_value(
        &mut section,
        ":latest_rounds_since_new_must_fix:",
        &latest
            .map(|round| round.rounds_since_new_must_fix.to_string())
            .unwrap_or_else(|| "0".to_string()),
    );
    replace_property_value(
        &mut section,
        ":latest_consolidation_passes:",
        &latest
            .map(|round| round.consolidation_passes.to_string())
            .unwrap_or_else(|| "0".to_string()),
    );
    replace_property_value(
        &mut section,
        ":latest_convergence_verdict:",
        if converged {
            "converged"
        } else {
            latest.map(|round| round.convergence_verdict.as_str()).unwrap_or("pending")
        },
    );
    replace_checkbox_line(
        &mut section,
        &format!("Reach convergence for subsystem `{bundle_name}`"),
        converged,
    );
    replace_checkbox_line(
        &mut section,
        "Continue refinement rounds until the convergence gate marks this subsystem completed",
        converged,
    );

    ledger.replace_range(section_start..section_end, &section);
    Ok(())
}

fn refresh_ledger_progress(ledger: &mut String) -> Result<()> {
    let parsed = parse_refinement_ledger(ledger)?;
    let tracked_subsystems = parsed.subsystems;
    let has_round_history = tracked_subsystems.iter().any(|subsystem| !subsystem.rounds.is_empty());
    let first_open =
        tracked_subsystems.iter().find(|subsystem| !subsystem_has_converged(subsystem));

    replace_property_value(
        ledger,
        ":status:",
        if !tracked_subsystems.is_empty() && tracked_subsystems.iter().all(subsystem_has_converged)
        {
            "completed"
        } else {
            "in_progress"
        },
    );
    replace_property_value(
        ledger,
        ":next_steps:",
        &if tracked_subsystems.is_empty() {
            "Run the first refinement round and create subsystem milestones in this ledger"
                .to_string()
        } else {
            let remaining = tracked_subsystems
                .iter()
                .filter(|subsystem| !subsystem_has_converged(subsystem))
                .map(|subsystem| subsystem.bundle_name.clone())
                .collect::<Vec<_>>();
            if remaining.is_empty() {
                "All tracked subsystems converged; refinement ledger is complete.".to_string()
            } else {
                format!(
                    "Continue refinement for subsystem(s): {}",
                    remaining.join(", ")
                )
            }
        },
    );
    if let Some(active) = first_open {
        replace_property_value(ledger, ":current_milestone:", &active.milestone_id);
    }

    refresh_bootstrap_milestone(ledger, !tracked_subsystems.is_empty(), has_round_history);
    Ok(())
}

fn refresh_document_metadata(ledger: &mut String, current_milestone: &str) {
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    replace_property_value(ledger, ":last_updated:", &today);
    replace_property_value(ledger, ":current_milestone:", current_milestone);
}

fn refresh_bootstrap_milestone(ledger: &mut String, has_subsystems: bool, has_round_history: bool) {
    let Some(section_start) = ledger.find("** M0: Initial refinement bootstrap") else {
        return;
    };
    let section_end = ledger[section_start + 1..]
        .find("\n** ")
        .map(|offset| section_start + 1 + offset)
        .unwrap_or_else(|| ledger.len());
    let mut section = ledger[section_start..section_end].to_string();

    replace_property_value(
        &mut section,
        ":status:",
        if has_subsystems && has_round_history {
            "completed"
        } else {
            "in_progress"
        },
    );
    replace_checkbox_line(
        &mut section,
        "Run the first refinement round",
        has_round_history,
    );
    replace_checkbox_line(
        &mut section,
        "Create tracked subsystem milestones in this ledger",
        has_subsystems,
    );
    replace_checkbox_line(
        &mut section,
        "Start subsystem review rounds and persist them here",
        has_subsystems && has_round_history,
    );
    replace_verification_status(
        &mut section,
        "refinement_ledger_bootstrap_created",
        if has_subsystems { "passing" } else { "pending" },
    );

    ledger.replace_range(section_start..section_end, &section);
}

fn replace_property_value(ledger: &mut String, property: &str, value: &str) {
    if let Some(line_start) = ledger.find(property) {
        let line_end = ledger[line_start..]
            .find('\n')
            .map(|offset| line_start + offset)
            .unwrap_or_else(|| ledger.len());
        ledger.replace_range(line_start..line_end, &format!("{property} {value}"));
    }
}

fn replace_last_property_value(section: &mut String, property: &str, value: &str) {
    if let Some(line_start) = section.rfind(property) {
        let line_end = section[line_start..]
            .find('\n')
            .map(|offset| line_start + offset)
            .unwrap_or_else(|| section.len());
        section.replace_range(line_start..line_end, &format!("{property} {value}"));
    }
}

fn replace_checkbox_line(ledger: &mut String, line_suffix: &str, completed: bool) {
    let target = format!("- [ ] {line_suffix}");
    let replacement = format!("- [{}] {line_suffix}", if completed { "x" } else { " " });
    if let Some(line_start) = ledger.find(&target) {
        let line_end = ledger[line_start..]
            .find('\n')
            .map(|offset| line_start + offset)
            .unwrap_or_else(|| ledger.len());
        ledger.replace_range(line_start..line_end, &replacement);
        return;
    }

    let target = format!("- [x] {line_suffix}");
    let replacement = format!("- [{}] {line_suffix}", if completed { "x" } else { " " });
    if let Some(line_start) = ledger.find(&target) {
        let line_end = ledger[line_start..]
            .find('\n')
            .map(|offset| line_start + offset)
            .unwrap_or_else(|| ledger.len());
        ledger.replace_range(line_start..line_end, &replacement);
    }
}

fn replace_verification_status(section: &mut String, test_name: &str, status: &str) {
    let needle = format!("test_name: {test_name}");
    let Some(test_pos) = section.find(&needle) else {
        return;
    };
    let tail = &section[test_pos..];
    let Some(status_rel) = tail.find("\n      status: ") else {
        return;
    };
    let line_start = test_pos + status_rel + 1;
    let line_end = section[line_start..]
        .find('\n')
        .map(|offset| line_start + offset)
        .unwrap_or_else(|| section.len());
    section.replace_range(line_start..line_end, &format!("      status: {status}"));
}

fn find_subsystem_section(ledger: &str, bundle_name: &str) -> Option<(String, usize, usize)> {
    let needle = format!(":subsystem: {bundle_name}");
    let property_pos = ledger.find(&needle)?;
    let section_start = ledger[..property_pos].rfind("\n** ")? + 1;
    let section_end = ledger[property_pos..]
        .find("\n** ")
        .map(|offset| property_pos + offset)
        .unwrap_or(ledger.len());
    let heading_end = ledger[section_start..]
        .find('\n')
        .map(|offset| section_start + offset)
        .unwrap_or(ledger.len());
    let heading = &ledger[section_start..heading_end];
    let milestone_id = heading
        .split_whitespace()
        .nth(1)
        .unwrap_or("M?")
        .trim_end_matches(':')
        .to_string();
    Some((milestone_id, section_start, section_end))
}

fn parse_refinement_ledger(content: &str) -> Result<RefinementLedger> {
    let mut subsystems = Vec::new();
    for section in milestone_sections(content) {
        let Some(subsystem) = parse_subsystem_from_section(section)? else {
            continue;
        };
        subsystems.push(subsystem);
    }
    Ok(RefinementLedger { subsystems })
}

fn milestone_sections(content: &str) -> Vec<&str> {
    let mut sections = Vec::new();
    let mut current_start = None;

    for (offset, _) in content.match_indices("\n** M") {
        if let Some(start) = current_start.replace(offset + 1) {
            sections.push(&content[start..offset + 1]);
        }
    }

    if let Some(start) = current_start {
        sections.push(&content[start..]);
    }

    sections
}

fn parse_subsystem_from_section(section: &str) -> Result<Option<RefinementSubsystem>> {
    let heading_line = section.lines().next().unwrap_or_default();
    let heading = heading_line.trim_start();
    let Some(rest) = heading.strip_prefix("** M") else {
        return Ok(None);
    };
    let Some((id_part, _title_part)) = rest.split_once(':') else {
        anyhow::bail!("malformed subsystem milestone heading: {heading_line}");
    };
    let milestone_id = format!("M{}", id_part.trim());
    let Some(subsystem_name) = property_value(section, ":subsystem:") else {
        return Ok(None);
    };
    let status = property_value(section, ":status:").unwrap_or_else(|| "planned".to_string());
    let rounds = parse_recorded_rounds(section)?;

    Ok(Some(RefinementSubsystem {
        milestone_id,
        bundle_name: subsystem_name,
        status,
        rounds,
    }))
}

fn parse_recorded_rounds(section: &str) -> Result<Vec<RecordedLedgerRound>> {
    let mut rounds = Vec::new();
    let mut current_start = None;

    for (offset, _) in section.match_indices("\n**** Round ") {
        if let Some(start) = current_start.replace(offset + 1) {
            rounds.push(parse_recorded_round(&section[start..offset + 1])?);
        }
    }

    if let Some(start) = current_start {
        rounds.push(parse_recorded_round(&section[start..])?);
    }

    Ok(rounds)
}

fn parse_recorded_round(section: &str) -> Result<RecordedLedgerRound> {
    let heading_line = section.lines().next().unwrap_or_default();
    let round_number = heading_line
        .trim_start()
        .strip_prefix("**** Round ")
        .ok_or_else(|| anyhow::anyhow!("malformed round heading: {heading_line}"))?
        .trim()
        .parse::<usize>()
        .with_context(|| format!("invalid round number in heading: {heading_line}"))?;
    let reviewers = property_value(section, ":reviewers:")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
        .collect::<Vec<_>>();

    Ok(RecordedLedgerRound {
        round_number,
        reviewers,
        new_must_fix_count: numeric_property_value(section, ":new_must_fix_count:")?,
        contradictions_introduced: numeric_property_value(section, ":contradictions_introduced:")?,
        frame_challenge_open_count: numeric_property_value(
            section,
            ":frame_challenge_open_count:",
        )?,
        rounds_since_new_must_fix: numeric_property_value(section, ":rounds_since_new_must_fix:")?,
        consolidation_passes: numeric_property_value(section, ":consolidation_passes:")?,
        convergence_verdict: property_value(section, ":convergence_verdict:")
            .unwrap_or_else(|| "needs_changes".to_string()),
        checkpoint_commit: property_value(section, ":checkpoint_commit:")
            .and_then(|value| (value != "none").then_some(value)),
        accepted_summaries: parse_accepted_summaries(section),
    })
}

fn property_value(section: &str, key: &str) -> Option<String> {
    section.lines().find_map(|line| {
        line.trim_start().strip_prefix(key).map(str::trim).map(ToString::to_string)
    })
}

fn numeric_property_value(section: &str, key: &str) -> Result<usize> {
    let value = property_value(section, key)
        .ok_or_else(|| anyhow::anyhow!("missing property {key} in refinement ledger round"))?;
    value
        .parse::<usize>()
        .with_context(|| format!("invalid numeric value for {key}: {value}"))
}

fn parse_accepted_summaries(section: &str) -> Vec<String> {
    let Some((_, tail)) = section.split_once("Accepted finding summaries:\n") else {
        return Vec::new();
    };

    tail.lines()
        .take_while(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("**** ")
                && !trimmed.starts_with("*** ")
                && !trimmed.starts_with("** ")
                && !trimmed.starts_with(":PROPERTIES:")
        })
        .filter_map(|line| line.trim_start().strip_prefix("- ").map(str::trim))
        .filter(|summary| *summary != "none")
        .map(ToString::to_string)
        .collect()
}

fn next_milestone_number(ledger: &str) -> usize {
    ledger
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            let rest = trimmed.strip_prefix("** M")?;
            rest.split(':').next()?.parse::<usize>().ok()
        })
        .max()
        .map_or(0, |max_id| max_id + 1)
}

fn extract_bundle_files(bundle_content: &str) -> Vec<String> {
    bundle_content
        .lines()
        .filter_map(|line| line.strip_prefix("# File: ").map(|value| value.trim().to_string()))
        .collect()
}

fn count_rounds(section: &str) -> usize {
    section
        .lines()
        .filter(|line| line.trim_start().starts_with("**** Round "))
        .count()
}

fn last_rounds_since_new_must_fix(section: &str) -> Option<usize> {
    section
        .lines()
        .filter_map(|line| {
            line.trim_start()
                .strip_prefix(":rounds_since_new_must_fix: ")
                .and_then(|value| value.parse::<usize>().ok())
        })
        .next_back()
}

/// Distinct reviewers whose verdicts a round RECORDED.
///
/// The ledger's `:reviewers:` field holds only the reviewers whose verdicts were
/// read — a reviewer nobody could parse never reaches it — so counting the
/// distinct entries is counting the opinions that actually exist. Counting a set
/// rather than a list matters: one reviewer that answered twice is one reviewer.
fn distinct_recorded_reviewers(round: &RecordedLedgerRound) -> usize {
    round.reviewers.iter().collect::<BTreeSet<_>>().len()
}

/// Whether a recorded round joins the survived-re-review streak.
///
/// Delegates to the shared rule. Before M21 this was `new_must_fix_count == 0`
/// with no reviewer floor at all, so a run of rounds nobody could read — each
/// recording zero findings because there were no findings to record —
/// accumulated into a convergence claim one silent round at a time, and stamped
/// it into the durable ledger.
fn counts_as_survived_re_review(round: &RecordedLedgerRound) -> bool {
    round_counts_as_survived_re_review(round.new_must_fix_count, distinct_recorded_reviewers(round))
}

fn convergence_signals(subsystem: &RefinementSubsystem) -> Option<ConvergenceSignals> {
    let latest = subsystem.rounds.last()?;
    let clean_independent_reviewers = if latest.new_must_fix_count == 0 {
        distinct_recorded_reviewers(latest)
    } else {
        0
    };
    let survived_re_reviews = if counts_as_survived_re_review(latest) {
        subsystem
            .rounds
            .iter()
            .rev()
            .take_while(|round| counts_as_survived_re_review(round))
            .count()
    } else {
        0
    };
    Some(ConvergenceSignals {
        clean_independent_reviewers,
        contradictions_introduced: latest.contradictions_introduced,
        frame_challenge_open_count: latest.frame_challenge_open_count,
        survived_re_reviews,
        // Counted over the WHOLE history rather than the tail: clause 5 asks
        // whether this pipeline has ever produced a finding, not whether it
        // produced one recently.
        rounds_with_findings: subsystem
            .rounds
            .iter()
            .filter(|round| round_recorded_a_finding(round.new_must_fix_count))
            .count(),
    })
}

/// The normative convergence gate over a durable ledger subsystem.
///
/// The fifth condition is the INERTNESS floor, and it is the only one of the
/// five that a campaign which reviewed diligently and found nothing does not
/// already satisfy. The other four all read the clean end of a round, so a
/// pipeline whose triage accepts nothing — and whose apply step, guarded by "are
/// there findings?", therefore never runs — walks straight through them: no
/// findings, no contradictions, no open challenges, a full clean streak, and
/// this function stamping `:status: completed` into the git-tracked ledger that
/// `ah plan`'s admission gate reads, with not one document changed.
pub(crate) fn subsystem_has_converged(subsystem: &RefinementSubsystem) -> bool {
    let Some(signals) = convergence_signals(subsystem) else {
        return false;
    };
    meets_reviewer_floor(signals.clean_independent_reviewers)
        && signals.contradictions_introduced == 0
        && signals.frame_challenge_open_count == 0
        && meets_survived_re_review_floor(signals.survived_re_reviews)
        && meets_findings_history_floor(signals.rounds_with_findings)
}

fn default_git_commit(repo: &Path, message: &str, paths: &[&Path]) -> Result<String> {
    use std::process::Command;

    let mut add = Command::new("git");
    add.arg("add");
    for path in paths {
        add.arg(path.strip_prefix(repo).unwrap_or(path));
    }
    let add_status = add.current_dir(repo).status().context("failed to spawn git add")?;
    if !add_status.success() {
        anyhow::bail!("git add failed in {}", repo.display());
    }

    let commit_status = Command::new("git")
        .args(["commit", "-m", message])
        .current_dir(repo)
        .status()
        .context("failed to spawn git commit")?;
    if !commit_status.success() {
        anyhow::bail!("git commit failed in {}", repo.display());
    }

    let output = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(repo)
        .reliable_output()
        .context("failed to run git rev-parse HEAD")?;
    if !output.status.success() {
        anyhow::bail!("git rev-parse HEAD failed in {}", repo.display());
    }
    Ok(String::from_utf8(output.stdout)
        .context("git rev-parse HEAD output is not valid UTF-8")?
        .trim()
        .to_string())
}

/// Create (or switch to) the dedicated refinement `branch` in `repo` so that the
/// campaign's per-round commits land there instead of on the starting branch.
/// Idempotent: if the branch already exists it is checked out; otherwise it is
/// created off the current HEAD. Used by `--delivery branch|pr` at campaign
/// start.
fn ensure_delivery_branch(repo: &Path, branch: &str) -> Result<()> {
    use std::process::Command;

    // `git checkout -B` creates the branch if absent and resets/switches to it
    // off the current HEAD, which is exactly the create-or-switch semantics we
    // want at campaign start.
    let status = Command::new("git")
        .args(["checkout", "-B", branch])
        .current_dir(repo)
        .status()
        .context("failed to spawn git checkout -B for delivery branch")?;
    if !status.success() {
        anyhow::bail!(
            "failed to create/switch to delivery branch `{branch}` in {}",
            repo.display()
        );
    }
    Ok(())
}

/// Best-effort pull-request preparation for `--delivery pr`, run after the
/// campaign completes on the dedicated `branch`. If `gh` is available it opens a
/// PR; otherwise it degrades gracefully to `branch` behavior by printing the
/// exact `gh pr create` command and the branch to push. Never hard-fails the
/// campaign — a missing/erroring `gh` is reported, not propagated.
fn prepare_pull_request(repo: &Path, branch: &str, gh: &str) {
    use std::process::Command;

    let mut gh_probe = Command::new(gh);
    gh_probe.arg("--version").current_dir(repo);
    let gh_available = crate::tool_probe::probe_tool_succeeds(gh_probe);

    if !gh_available {
        println!(
            "Delivery: pr — `gh` CLI not found; left commits on branch `{branch}`.\n\
             To open the pull request, push the branch and run:\n  \
             git push -u origin {branch}\n  \
             gh pr create --head {branch} --fill"
        );
        return;
    }

    let title = format!("spec(refine): applied refinement findings for {branch}");
    let status = Command::new(gh)
        .args([
            "pr", "create", "--head", branch, "--fill", "--title", &title,
        ])
        .current_dir(repo)
        .status();
    match status {
        Ok(s) if s.success() => {
            println!("Delivery: pr — opened pull request for branch `{branch}` via gh.");
        }
        Ok(_) | Err(_) => {
            println!(
                "Delivery: pr — `gh pr create` did not succeed (the branch may need pushing \
                 first). Left commits on branch `{branch}`.\n\
                 To open the pull request manually:\n  \
                 git push -u origin {branch}\n  \
                 gh pr create --head {branch} --fill"
            );
        }
    }
}

/// Launch a single local coding-agent invocation that edits spec files in the
/// working copy in place, then exits. Used by the rigid refine apply step.
///
/// Writes the prompt to a process-scoped file under `<project_dir>/.ah/`, builds
/// the argv exactly as the campaign's other agentic launches do (via
/// [`crate::implement::build_agentic_launch_args`]), and runs `ah <agent>
/// --non-interactive --working-copy <mode> --prompt-file …` in `project_dir`.
/// It deliberately omits the relaunch watchdog and the campaign REST server: a
/// single edit-and-exit invocation is all the apply step needs.
fn apply_agent_prompt_paths(project_dir: &Path, pid: u32) -> (PathBuf, PathBuf) {
    // The launcher runs with `project_dir` as its current directory. Keep the
    // on-host path used for writing separate from the cwd-relative argv path;
    // passing the former when `project_dir` is itself relative rebases the path
    // twice (for example `specs/demo/specs/demo/.ah/...`).
    let child_path = PathBuf::from(format!(".ah/spec-refine-apply.{pid}.prompt.md"));
    (project_dir.join(&child_path), child_path)
}

#[allow(clippy::disallowed_methods)]
fn launch_apply_agent(
    agent: &str,
    model: Option<&str>,
    working_copy: ah_fs_snapshots::WorkingCopyMode,
    pin_agent: bool,
    project_dir: &Path,
    prompt: &str,
) -> Result<()> {
    let ah_bin = std::env::current_exe()
        .context("cannot resolve the ah binary path for the refine apply agent")?;

    let (host_prompt_path, child_prompt_path) =
        apply_agent_prompt_paths(project_dir, std::process::id());
    if let Some(parent) = host_prompt_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(&host_prompt_path, prompt).with_context(|| {
        format!(
            "failed to write apply-agent prompt to {}",
            host_prompt_path.display()
        )
    })?;

    let launch_args = crate::implement::build_agentic_launch_args(
        agent,
        model,
        working_copy,
        &child_prompt_path.display().to_string(),
    );

    // Prepend this executable's directory to PATH so a bare `ah` the agent may
    // shell out to resolves to THIS binary.
    let launch_path = ah_bin.parent().and_then(|bin_dir| {
        let prev = std::env::var_os("PATH").unwrap_or_default();
        let mut entries = vec![bin_dir.to_path_buf()];
        entries.extend(std::env::split_paths(&prev));
        std::env::join_paths(entries).ok()
    });

    let mut cmd = crate::agent_launchers::owned_ah_command(&ah_bin);
    cmd.args(&launch_args);
    cmd.current_dir(project_dir);
    cmd.env("AH_AGENT", agent);
    if pin_agent {
        cmd.env("AH_FORCE_AGENT", agent);
    }
    if let Some(ref joined) = launch_path {
        cmd.env("PATH", joined);
    }

    let status_result = cmd.status();
    let cleanup_error = std::fs::remove_file(&host_prompt_path)
        .err()
        .filter(|error| error.kind() != std::io::ErrorKind::NotFound);
    let status = match status_result {
        Ok(status) => status,
        Err(error) => {
            let cleanup_note = cleanup_error
                .as_ref()
                .map(|cleanup| format!("; prompt cleanup also failed: {cleanup}"))
                .unwrap_or_default();
            return Err(anyhow::anyhow!(
                "failed to launch refine apply agent ({agent}): {error}{cleanup_note}"
            ));
        }
    };
    if !status.success() {
        let cleanup_note = cleanup_error
            .as_ref()
            .map(|cleanup| format!("; prompt cleanup also failed: {cleanup}"))
            .unwrap_or_default();
        anyhow::bail!(
            "refine apply agent ({agent}) exited with status: {}{cleanup_note}",
            status.code().unwrap_or(-1),
        );
    }
    if let Some(error) = cleanup_error {
        // The edit completed successfully, so preserve that primary outcome;
        // surface the stale prompt for operators without rerunning the agent
        // and risking a duplicate edit.
        warn!(
            path = %host_prompt_path.display(),
            error = %error,
            "failed to remove successful refine apply prompt"
        );
    }
    Ok(())
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use ah_process_output::ReliableOutput;
    use std::sync::{Arc, Mutex};

    fn write_spec_test_log(test_name: &str, contents: &str) -> PathBuf {
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("ah-cli crate must be nested below the workspace root");
        let log_dir = workspace.join("target/test-logs/ah-cli-spec");
        std::fs::create_dir_all(&log_dir).expect("create ah-cli spec test log directory");
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_nanos();
        let path = log_dir.join(format!("{test_name}-{}-{unique}.log", std::process::id()));
        std::fs::write(&path, contents).expect("write ah-cli spec test log");
        path
    }

    fn spec_test_log_hint(path: &Path) -> String {
        let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        format!("test log available at {} ({size} bytes)", path.display())
    }

    /// `ah spec new --deep --agent <name>` must PARSE.
    ///
    /// The M24 audit of M3 found the CLI and its own error message
    /// disagreeing: `resolveCampaignAgent` refuses a `--deep` run that named
    /// no agent and tells the operator "Name one with `--agent <name>`", while
    /// clap answered `--agent codex` with `unexpected argument '--agent'
    /// found`. The remedy the product recommends first has to be a remedy the
    /// product accepts, or the only route left is the one the message mentions
    /// second (`--only-agents --include <one>`) and the operator has to work
    /// that out from a rejection.
    ///
    /// This is a clap-level test rather than an end-to-end one because clap is
    /// where it failed: the loop side already resolved and forwarded the name
    /// correctly, and every ah-lib case for it passed while the flag was
    /// unreachable from the binary.
    #[test]
    #[serial_test::parallel(env)]
    fn spec_new_accepts_the_agent_its_own_refusal_message_names() {
        use clap::Parser;

        #[derive(Parser)]
        struct Harness {
            #[command(flatten)]
            spec_new: SpecNewArgs,
        }

        let parsed = Harness::try_parse_from([
            "ah-spec-new",
            "--deep",
            "--agent",
            "codex",
            "--project-name",
            "demo",
            "Build a note app",
        ])
        .expect("`--deep --agent <name>` is the remedy the refusal message names first");
        assert!(parsed.spec_new.deep);
        assert_eq!(parsed.spec_new.agent.as_deref(), Some("codex"));

        // The second route the message offers must keep working too — it is
        // what every loop-mode matrix case uses.
        let via_include = Harness::try_parse_from([
            "ah-spec-new",
            "--deep",
            "--only-agents",
            "--include",
            "codex",
            "Build a note app",
        ])
        .expect("`--only-agents --include <one>` is the second documented route");
        assert!(via_include.spec_new.only_agents);
        assert_eq!(
            via_include.spec_new.include.as_deref(),
            Some(&["codex".to_string()][..])
        );
        assert_eq!(via_include.spec_new.agent, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_apply_agent_prompt_file_resolves_from_relative_project_cwd() {
        let project_dir = Path::new("specs/features");
        let (host_path, child_path) = apply_agent_prompt_paths(project_dir, 4242);
        let log = write_spec_test_log(
            "apply-agent-prompt-file-resolves-from-relative-project-cwd",
            &format!(
                "project_dir={}\nhost_path={}\nchild_path={}\nresolved_child={}\n",
                project_dir.display(),
                host_path.display(),
                child_path.display(),
                project_dir.join(&child_path).display()
            ),
        );
        let hint = spec_test_log_hint(&log);

        assert_eq!(
            host_path,
            PathBuf::from("specs/features/.ah/spec-refine-apply.4242.prompt.md"),
            "host prompt path must be rooted at the project directory; {hint}"
        );
        assert_eq!(
            child_path,
            PathBuf::from(".ah/spec-refine-apply.4242.prompt.md"),
            "child prompt argv must be relative to the child cwd; {hint}"
        );
        assert_eq!(
            project_dir.join(&child_path),
            host_path,
            "child cwd resolution must identify the host prompt file; {hint}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_initial_refinement_ledger_contains_project_metadata() {
        let ledger = initial_refinement_ledger(
            "my-project",
            Path::new("specs/my-project"),
            RefinementDomain::Spec,
        );
        assert!(ledger.contains("Spec Refinement Ledger"));
        assert!(ledger.contains(":project: my-project"));
        assert!(ledger.contains(":spec_dir: specs/my-project"));
        assert!(ledger.contains("ah spec refine"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_record_round_in_ledger_creates_parseable_subsystem_milestone() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger_path = tmp.path().join("demo.milestones.org");
        std::fs::write(
            &ledger_path,
            initial_refinement_ledger("demo", Path::new("specs/demo"), RefinementDomain::Spec),
        )
        .unwrap();

        record_round_in_ledger(
            &ledger_path,
            "payments",
            "# File: Architecture.md\n\n# Architecture\n\n# File: API.md\n\n# API\n",
            &LedgerRoundRecord {
                reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                new_must_fix_count: 2,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                consolidation_passes: 1,
                convergence_verdict: "needs_changes".to_string(),
                checkpoint_commit: Some("abc123".to_string()),
                accepted_summaries: vec![
                    "Bound retries around remote dependencies.".to_string(),
                    "Define an idempotency contract for payment retries.".to_string(),
                ],
            },
        )
        .unwrap();

        let ledger = std::fs::read_to_string(&ledger_path).unwrap();
        let milestones = crate::milestone::parse_milestones(&ledger);
        let payments = milestones
            .iter()
            .find(|milestone| milestone.id == "M1")
            .expect("payments milestone should be parseable");

        assert!(ledger.contains("** M1: payments"));
        assert!(ledger.contains(":subsystem: payments"));
        assert!(ledger.contains("**** Round 1"));
        assert!(ledger.contains(":new_must_fix_count: 2"));
        assert!(ledger.contains(":rounds_since_new_must_fix: 0"));
        assert!(ledger.contains(":convergence_verdict: needs_changes"));
        assert!(ledger.contains(":latest_round: 1"));
        assert!(ledger.contains(":latest_reviewers: mock:security, mock:sre"));
        assert!(ledger.contains(":latest_new_must_fix_count: 2"));
        assert!(ledger.contains(":latest_rounds_since_new_must_fix: 0"));
        assert!(ledger.contains(":latest_convergence_verdict: needs_changes"));
        assert!(ledger.contains("Architecture.md - Included in the subsystem refinement bundle"));
        assert!(ledger.contains("** M0: Initial refinement bootstrap"));
        assert!(ledger.contains(":status: completed"));
        assert!(ledger.contains("- [x] Run the first refinement round"));
        assert!(ledger.contains("- [x] Create tracked subsystem milestones in this ledger"));
        assert_eq!(payments.status, "in_progress");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_record_round_in_ledger_reuses_subsystem_and_marks_converged_completed() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger_path = tmp.path().join("demo.milestones.org");
        std::fs::write(
            &ledger_path,
            initial_refinement_ledger("demo", Path::new("specs/demo"), RefinementDomain::Spec),
        )
        .unwrap();

        let bundle_content = "# File: Architecture.md\n\n# Architecture\n";

        record_round_in_ledger(
            &ledger_path,
            "core",
            bundle_content,
            &LedgerRoundRecord {
                reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                new_must_fix_count: 1,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                consolidation_passes: 1,
                convergence_verdict: "needs_changes".to_string(),
                checkpoint_commit: Some("deadbeef".to_string()),
                accepted_summaries: vec!["Add retry budgets.".to_string()],
            },
        )
        .unwrap();

        record_round_in_ledger(
            &ledger_path,
            "core",
            bundle_content,
            &LedgerRoundRecord {
                reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                new_must_fix_count: 0,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                consolidation_passes: 1,
                convergence_verdict: "converged".to_string(),
                checkpoint_commit: None,
                accepted_summaries: Vec::new(),
            },
        )
        .unwrap();
        record_round_in_ledger(
            &ledger_path,
            "core",
            bundle_content,
            &LedgerRoundRecord {
                reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                new_must_fix_count: 0,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                consolidation_passes: 1,
                convergence_verdict: "converged".to_string(),
                checkpoint_commit: None,
                accepted_summaries: Vec::new(),
            },
        )
        .unwrap();

        let ledger = std::fs::read_to_string(&ledger_path).unwrap();
        let milestones = crate::milestone::parse_milestones(&ledger);
        let core = milestones
            .iter()
            .find(|milestone| milestone.id == "M1")
            .expect("core milestone should be parseable");

        assert_eq!(ledger.matches("** M1: core").count(), 1);
        assert!(ledger.contains("**** Round 3"));
        assert!(ledger.contains(":rounds_since_new_must_fix: 2"));
        assert!(ledger.contains(":convergence_verdict: converged"));
        assert!(ledger.contains(":latest_round: 3"));
        assert!(ledger.contains(":latest_new_must_fix_count: 0"));
        assert!(ledger.contains(":latest_rounds_since_new_must_fix: 2"));
        assert!(ledger.contains(":latest_convergence_verdict: converged"));
        assert!(ledger.contains(":checkpoint_commit: none"));
        assert!(ledger.contains(":current_milestone: M1"));
        assert!(ledger.contains(
            ":next_steps: All tracked subsystems converged; refinement ledger is complete."
        ));
        assert!(ledger.contains("- [x] Reach convergence for subsystem `core`"));
        assert_eq!(core.status, "completed");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_read_refinement_ledger_preserves_round_history() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger_path = tmp.path().join("demo.milestones.org");
        std::fs::write(
            &ledger_path,
            initial_refinement_ledger("demo", Path::new("specs/demo"), RefinementDomain::Spec),
        )
        .unwrap();

        let bundle_content = "# File: Architecture.md\n\n# Architecture\n";

        record_round_in_ledger(
            &ledger_path,
            "core",
            bundle_content,
            &LedgerRoundRecord {
                reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                new_must_fix_count: 2,
                contradictions_introduced: 1,
                frame_challenge_open_count: 0,
                consolidation_passes: 2,
                convergence_verdict: "needs_changes".to_string(),
                checkpoint_commit: Some("deadbeef".to_string()),
                accepted_summaries: vec![
                    "Add retry budgets.".to_string(),
                    "Define a single timeout authority.".to_string(),
                ],
            },
        )
        .unwrap();

        record_round_in_ledger(
            &ledger_path,
            "core",
            bundle_content,
            &LedgerRoundRecord {
                reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                new_must_fix_count: 0,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                consolidation_passes: 1,
                convergence_verdict: "converged".to_string(),
                checkpoint_commit: None,
                accepted_summaries: Vec::new(),
            },
        )
        .unwrap();
        record_round_in_ledger(
            &ledger_path,
            "core",
            bundle_content,
            &LedgerRoundRecord {
                reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                new_must_fix_count: 0,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                consolidation_passes: 1,
                convergence_verdict: "converged".to_string(),
                checkpoint_commit: None,
                accepted_summaries: Vec::new(),
            },
        )
        .unwrap();

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        assert_eq!(ledger.subsystems.len(), 1);

        let subsystem = &ledger.subsystems[0];
        assert_eq!(subsystem.milestone_id, "M1");
        assert_eq!(subsystem.bundle_name, "core");
        assert_eq!(subsystem.status, "completed");
        assert_eq!(subsystem.rounds.len(), 3);

        let first_round = &subsystem.rounds[0];
        assert_eq!(first_round.round_number, 1);
        assert_eq!(first_round.reviewers, vec!["mock:security", "mock:sre"]);
        assert_eq!(first_round.new_must_fix_count, 2);
        assert_eq!(first_round.contradictions_introduced, 1);
        assert_eq!(first_round.frame_challenge_open_count, 0);
        assert_eq!(first_round.rounds_since_new_must_fix, 0);
        assert_eq!(first_round.consolidation_passes, 2);
        assert_eq!(first_round.convergence_verdict, "needs_changes");
        assert_eq!(first_round.checkpoint_commit.as_deref(), Some("deadbeef"));
        assert_eq!(
            first_round.accepted_summaries,
            vec!["Add retry budgets.", "Define a single timeout authority."]
        );

        let second_round = &subsystem.rounds[1];
        assert_eq!(second_round.round_number, 2);
        assert_eq!(second_round.new_must_fix_count, 0);
        assert_eq!(second_round.contradictions_introduced, 0);
        assert_eq!(second_round.frame_challenge_open_count, 0);
        assert_eq!(second_round.rounds_since_new_must_fix, 1);
        assert_eq!(second_round.consolidation_passes, 1);
        assert_eq!(second_round.convergence_verdict, "needs_changes");
        assert_eq!(second_round.checkpoint_commit, None);
        assert!(second_round.accepted_summaries.is_empty());

        let third_round = &subsystem.rounds[2];
        assert_eq!(third_round.round_number, 3);
        assert_eq!(third_round.new_must_fix_count, 0);
        assert_eq!(third_round.contradictions_introduced, 0);
        assert_eq!(third_round.frame_challenge_open_count, 0);
        assert_eq!(third_round.rounds_since_new_must_fix, 2);
        assert_eq!(third_round.consolidation_passes, 1);
        assert_eq!(third_round.convergence_verdict, "converged");
        assert_eq!(third_round.checkpoint_commit, None);
        assert!(third_round.accepted_summaries.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_convergence_requires_all_four_signals() {
        let must_fix_round = RecordedLedgerRound {
            round_number: 1,
            reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
            new_must_fix_count: 1,
            contradictions_introduced: 0,
            frame_challenge_open_count: 0,
            rounds_since_new_must_fix: 0,
            consolidation_passes: 1,
            convergence_verdict: "needs_changes".to_string(),
            checkpoint_commit: Some("abc123".to_string()),
            accepted_summaries: vec!["Add retry budgets.".to_string()],
        };
        let clean_round = RecordedLedgerRound {
            round_number: 2,
            reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
            new_must_fix_count: 0,
            contradictions_introduced: 0,
            frame_challenge_open_count: 0,
            rounds_since_new_must_fix: 1,
            consolidation_passes: 1,
            convergence_verdict: "needs_changes".to_string(),
            checkpoint_commit: None,
            accepted_summaries: Vec::new(),
        };
        let converged = RefinementSubsystem {
            milestone_id: "M1".to_string(),
            bundle_name: "core".to_string(),
            status: "completed".to_string(),
            rounds: vec![
                must_fix_round.clone(),
                clean_round.clone(),
                RecordedLedgerRound {
                    round_number: 3,
                    rounds_since_new_must_fix: 2,
                    ..clean_round.clone()
                },
            ],
        };
        assert!(subsystem_has_converged(&converged));

        let cases = [
            (
                "latest clean round must have at least two distinct reviewers",
                RefinementSubsystem {
                    rounds: vec![
                        must_fix_round.clone(),
                        clean_round.clone(),
                        RecordedLedgerRound {
                            round_number: 3,
                            reviewers: vec!["mock:security".to_string()],
                            rounds_since_new_must_fix: 2,
                            ..clean_round.clone()
                        },
                    ],
                    ..converged.clone()
                },
            ),
            (
                "latest round must not introduce contradictions",
                RefinementSubsystem {
                    rounds: vec![
                        must_fix_round.clone(),
                        clean_round.clone(),
                        RecordedLedgerRound {
                            round_number: 3,
                            contradictions_introduced: 1,
                            rounds_since_new_must_fix: 2,
                            ..clean_round.clone()
                        },
                    ],
                    ..converged.clone()
                },
            ),
            (
                "frame challenge lens must be empty on the latest round",
                RefinementSubsystem {
                    rounds: vec![
                        must_fix_round.clone(),
                        clean_round.clone(),
                        RecordedLedgerRound {
                            round_number: 3,
                            frame_challenge_open_count: 1,
                            rounds_since_new_must_fix: 2,
                            ..clean_round.clone()
                        },
                    ],
                    ..converged.clone()
                },
            ),
            (
                "at least two clean re-reviews must survive after the last must-fix round",
                RefinementSubsystem {
                    rounds: vec![must_fix_round.clone(), clean_round.clone()],
                    ..converged.clone()
                },
            ),
            (
                "stored counters alone cannot manufacture convergence without the clean history",
                RefinementSubsystem {
                    rounds: vec![RecordedLedgerRound {
                        round_number: 1,
                        rounds_since_new_must_fix: 2,
                        ..clean_round.clone()
                    }],
                    ..converged.clone()
                },
            ),
            (
                "a fresh must-fix round resets convergence immediately",
                RefinementSubsystem {
                    rounds: vec![
                        must_fix_round.clone(),
                        RecordedLedgerRound {
                            round_number: 2,
                            rounds_since_new_must_fix: 1,
                            ..clean_round.clone()
                        },
                        RecordedLedgerRound {
                            round_number: 3,
                            new_must_fix_count: 1,
                            rounds_since_new_must_fix: 0,
                            ..must_fix_round.clone()
                        },
                    ],
                    ..converged.clone()
                },
            ),
        ];

        for (message, subsystem) in cases {
            assert!(!subsystem_has_converged(&subsystem), "{message}");
        }
    }

    // M36 removed `test_status_renders_ledger_signals`. It drove the retired
    // native ledger-status renderer, which nothing in `ah` reached: every
    // domain's `status` dashboard ships as the ah-lib `spec-status` loop over
    // `renderLedgerStatus`. Each property it asserted is asserted against that
    // shipped renderer by `packages/workflow-sdk/tests/ledger.test.ts`,
    // "renderLedgerStatus":
    //
    // - the `Refinement ledger: <path>` header, the domain column vocabulary,
    //   and the GATE's verdict rather than the last round's claim — "uses the
    //   domain column vocabulary and reports the gate verdict";
    // - the per-subsystem row: milestone ID, status, bundle name, and each
    //   ledger signal in its own column — "carries each subsystem identity and
    //   each signal into its own column";
    // - `-` rather than `0` for a subsystem nothing has measured yet — "shows a
    //   subsystem with no rounds as unmeasured, not as clean".
    // M36 removed `test_refine_apply_rejects_history_voice`. It drove
    // `lint_design_as_planned_voice`, the FATAL wrapper over
    // `design_voice_violations`, whose only caller was the native consolidation
    // pass that went with `run_rigid_round_with_query`. The wrapper's property —
    // "a banned history marker in an added line throws, and names the marker" —
    // is asserted against the shipped TypeScript wrapper by
    // `packages/workflow-sdk/tests/guardrails.test.ts`, "throws from the fatal
    // wrapper and names the marker" (mutation-confirmed: neutering the throw
    // turns that suite red).
    //
    // The three tests below did NOT move. Their property is about the MARKER
    // LIST, which `design_voice_violations` still applies on the production
    // `--apply-findings` path (`apply_findings_with_agent`'s voice-repair loop),
    // so they are re-pointed at that live collector rather than deleted.
    #[test]
    #[serial_test::parallel(env)]
    fn test_refine_apply_allows_existing_history_wording_when_diff_is_clean() {
        assert!(
            design_voice_violations(
                "# Architecture\n\n- This was documented elsewhere.\n",
                "# Architecture\n\n- This was documented elsewhere.\n- Add retry budgets for remote dependencies.\n",
            )
            .is_empty()
        );
    }

    // Regression (dogfooded rigid apply round aborted here): the bare words
    // "updated"/"fixed" appear constantly in legitimate design prose describing
    // runtime behavior. The lint must NOT fire on them — only on changelog
    // narration of the edit itself.
    #[test]
    #[serial_test::parallel(env)]
    fn test_refine_apply_allows_design_prose_with_updated_and_fixed() {
        let original = "# Migration\n\n## Live re-home\n\n- Drain anything unsalvageable.\n";
        // The exact line that aborted the dogfood round, plus other common
        // design-prose uses of the previously-banned bare words.
        let updated = "# Migration\n\n## Live re-home\n\n- Drain anything unsalvageable.\n\
            - The target replays the source's first event, with the external anchor updated to the joined head.\n\
            - Recordings are chunked into a fixed-size window.\n\
            - The stale lease is removed and the durable record is now authoritative.\n";
        assert!(
            design_voice_violations(original, updated).is_empty(),
            "got {:?}",
            design_voice_violations(original, updated)
        );
    }

    // The changelog-narration phrases must still be rejected — EVERY one of them,
    // stated INDEPENDENTLY of the list.
    //
    // Two mutations shaped this test, and the second is the interesting one:
    //
    //  1. The old hand-picked four-phrase sample exercised four of the list's
    //     TWENTY-TWO markers, so eighteen of them were unguarded. Measured, not
    //     argued: deleting `"per the review"` from `DESIGN_VOICE_BANNED_MARKERS`
    //     left the WHOLE 68-test `spec::` suite green. (Deleting `"changed from"`
    //     did NOT — that one phrase happened to be among the four sampled. The
    //     TypeScript twin in `packages/workflow-sdk/src/guardrails.ts` carries a
    //     byte-identical list and sampled a DIFFERENT three, so `"changed from"`
    //     was unguarded there; and because the lists are independent duplicates,
    //     neither language's suite can see an edit to the other's list at all.)
    //  2. Re-writing this test to LOOP OVER `DESIGN_VOICE_BANNED_MARKERS` does
    //     not fix that: a deletion stays green, because a test that derives its
    //     cases from the constant it guards simply loses a case when the constant
    //     loses an entry. That is a gate whose input is stated by the thing being
    //     gated — the shape this campaign keeps finding.
    //
    // So the expected list is written out here, literally. It is also the parity
    // mechanism for the two implementations: the lists are byte-identical by
    // contract, so changing one language's markers means changing this golden
    // list and the TypeScript one, where a reviewer can see both halves.
    #[test]
    #[serial_test::parallel(env)]
    fn test_refine_apply_still_rejects_edit_narration() {
        let expected: &[&str] = &[
            "previously documented",
            "previously said",
            "previously specified",
            "previously stated",
            "previously required",
            "changed from",
            "addresses issue",
            "addresses the issue",
            "review found",
            "as noted in the review",
            "per the review",
            "changelog",
            "was updated",
            "has been updated",
            "now updated",
            "we updated",
            "updated to reflect",
            "updated to address",
            "was fixed",
            "has been fixed",
            "now fixed",
            "we fixed",
        ];
        assert_eq!(DESIGN_VOICE_BANNED_MARKERS, expected);

        let original = "# S\n\n- Baseline.\n";
        for marker in expected {
            // The scaffold carries no marker of its own, so the only thing this
            // line can trip is `marker` itself.
            let bad = format!("- The retry budget {marker} five attempts.");
            let updated = format!("{original}{bad}\n");
            let violations = design_voice_violations(original, &updated);
            assert_eq!(
                violations,
                vec![(*marker, bad.clone())],
                "expected {marker:?} to trip the voice lint exactly once"
            );
        }
    }

    // The repair loop consumes `design_voice_violations`: it must return EVERY
    // offending added line paired with the marker it tripped (so the repair
    // prompt can list them all), and nothing for clean prose.
    #[test]
    #[serial_test::parallel(env)]
    fn test_design_voice_violations_collects_all_flagged_lines() {
        let original = "# S\n\n- Baseline.\n";
        let updated = "# S\n\n- Baseline.\n\
            - The anchor is updated to the joined head.\n\
            - This section was updated to add fencing.\n\
            - A fixed-size window bounds the buffer.\n\
            - We fixed the ordering bug.\n";
        let violations = design_voice_violations(original, updated);
        let markers: Vec<&str> = violations.iter().map(|(m, _)| *m).collect();
        // Only the two changelog-narration lines are flagged; the design-prose
        // "updated to the joined head" and "fixed-size window" lines are clean.
        assert_eq!(
            markers,
            vec!["was updated", "we fixed"],
            "got {violations:?}"
        );
        assert!(
            design_voice_violations(original, "# S\n\n- Baseline.\n- All-clean prose.\n")
                .is_empty()
        );
    }

    // Typed-org findings schema (task #53 foundation): the raw findings document
    // the primed evaluator receives must round-trip losslessly through
    // emit → parse, including multi-word sections/summaries and empty
    // verdict/rationale (the un-evaluated form).
    #[test]
    #[serial_test::parallel(env)]
    fn test_findings_org_roundtrip() {
        let findings = vec![
            EvaluatedFinding {
                finding_id: "F1".into(),
                severity: "critical".into(),
                reviewer: "claude:distributed-systems reviewer".into(),
                location: "Platform-On-Prem-Migration.md".into(),
                section: "APIs (new)".into(),
                summary: "Watermarking is not real attribution".into(),
                problem: "Plaintext manifest labels are trivially stripped by an insider.".into(),
                instruction: "Reframe watermarking as audit metadata; add per-recipient sealing."
                    .into(),
                verdict: None,
                rationale: String::new(),
                regraded_severity: None,
            },
            EvaluatedFinding {
                finding_id: "F2".into(),
                severity: "high".into(),
                reviewer: "claude:security reviewer".into(),
                location: "Platform-On-Prem-Migration.md".into(),
                section: "Hold precheck".into(),
                summary: "Vendor vs customer hold ambiguity".into(),
                problem: "A vendor legal hold can block the customer's escape to on-prem.".into(),
                instruction: "Distinguish vendor-owned vs customer-owned holds.".into(),
                verdict: None,
                rationale: String::new(),
                regraded_severity: None,
            },
        ];
        let doc = emit_findings_org("OnPremMigration", 1, &findings);
        assert_eq!(parse_evaluation_org(&doc).unwrap(), findings);
    }

    // M2: the triage output contract carries the review's severity per finding.
    // `run_review_only` runs the unprimed triage, parses it with
    // `parse_triaged_findings`, and threads each finding's severity onto the
    // emitted `EvaluatedFinding` (instead of the old hardcoded "unset"). Feed a
    // crafted triage output (with SEVERITY: lines, mixed case) into the
    // deterministic parse and assert the per-finding severities, then assert the
    // emitted findings.org carries the matching `:severity:` drawer values.
    #[test]
    #[serial_test::parallel(env)]
    fn test_triage_severity_flows_into_findings_org() {
        let triage = "\
- STATUS: ACCEPT
  SEVERITY: CRITICAL
  LOCATION: Platform-On-Prem-Migration.md
  SECTION: APIs (new)
  SUMMARY: Watermarking is not real attribution
  INSTRUCTION: Reframe watermarking as audit metadata.
- STATUS: ACCEPT
  SEVERITY: Medium
  LOCATION: Platform-On-Prem-Migration.md
  SECTION: Hold precheck
  SUMMARY: Vendor vs customer hold ambiguity
  INSTRUCTION: Distinguish vendor-owned vs customer-owned holds.
";
        let triaged = parse_triaged_findings(triage).findings().to_vec();
        assert_eq!(triaged.len(), 2);
        // Severity is captured and normalized to lower-case.
        assert_eq!(triaged[0].severity, "critical");
        assert_eq!(triaged[1].severity, "medium");

        // Mirror the run_review_only body: build EvaluatedFindings carrying the
        // triaged severity, then emit findings.org and assert the :severity:
        // drawer reflects each reviewer's real severity.
        let findings: Vec<EvaluatedFinding> = triaged
            .into_iter()
            .enumerate()
            .map(|(i, t)| EvaluatedFinding {
                finding_id: format!("F{}", i + 1),
                severity: t.severity,
                reviewer: "claude:reviewer".into(),
                location: t.location,
                section: t.section,
                summary: t.summary,
                problem: String::new(),
                instruction: t.instruction,
                verdict: None,
                rationale: String::new(),
                regraded_severity: None,
            })
            .collect();
        let doc = emit_findings_org("OnPremMigration", 0, &findings);
        assert!(
            doc.contains(":severity: critical"),
            "critical carried: {doc}"
        );
        assert!(doc.contains(":severity: medium"), "medium carried: {doc}");
        assert!(
            !doc.contains(":severity: unset"),
            "no finding falls back to unset when SEVERITY is present: {doc}"
        );

        // The emitted doc round-trips back with the severities intact.
        let parsed = parse_evaluation_org(&doc).unwrap();
        assert_eq!(parsed[0].severity, "critical");
        assert_eq!(parsed[1].severity, "medium");
    }

    // M2 back-compat: a triage block WITHOUT a SEVERITY line (older triage
    // output) still parses — the finding defaults to "unset" rather than
    // hard-erroring — while a sibling block that DOES carry SEVERITY is captured.
    #[test]
    #[serial_test::parallel(env)]
    fn test_triage_without_severity_defaults_to_unset() {
        let triage = "\
- STATUS: ACCEPT
  LOCATION: A.md
  SECTION: Legacy
  SUMMARY: No severity emitted
  INSTRUCTION: Do the thing.
- STATUS: ACCEPT
  SEVERITY: low
  LOCATION: B.md
  SECTION: Modern
  SUMMARY: Severity emitted
  INSTRUCTION: Do the other thing.
";
        let triaged = parse_triaged_findings(triage).findings().to_vec();
        assert_eq!(triaged.len(), 2);
        assert_eq!(
            triaged[0].severity, "unset",
            "missing SEVERITY defaults to unset"
        );
        assert_eq!(triaged[1].severity, "low");
    }

    // The evaluated form the primed supervisor writes back: verdicts, a regrade,
    // and cross-spec rationale ("already covered in a sibling spec") parse, and
    // only accepted findings feed the mechanical apply.
    #[test]
    #[serial_test::parallel(env)]
    fn test_evaluation_org_parses_verdicts_regrade_and_filters_accepted() {
        let doc = "\
#+TITLE: Refinement findings — OnPremMigration — round 1

* F1: Watermarking is not real attribution
  :PROPERTIES:
  :finding_id: F1
  :severity: critical
  :reviewer: claude:distributed-systems reviewer
  :location: Platform-On-Prem-Migration.md
  :section: APIs (new)
  :verdict: accept
  :regraded_severity: high
  :END:
  Problem: Plaintext labels are strippable by an insider.
  Instruction: Reframe as audit metadata; add per-recipient sealing.
  Rationale: Real claim-accuracy gap; not covered elsewhere; regraded HIGH not CRITICAL.

* F2: Bundle signing undefined
  :PROPERTIES:
  :finding_id: F2
  :severity: high
  :reviewer: claude:security reviewer
  :location: Platform-On-Prem-Migration.md
  :section: Export bundle
  :verdict: reject
  :regraded_severity:
  :END:
  Problem: Bundle signing chain-of-trust is undefined.
  Instruction: Add a signing section.
  Rationale: Already specified in Enterprise-Control-Plane.md; applying here would duplicate it.
";
        let parsed = parse_evaluation_org(doc).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].verdict, Some(FindingVerdict::Accept));
        assert_eq!(parsed[0].effective_severity(), "high", "regrade wins");
        assert_eq!(parsed[1].verdict, Some(FindingVerdict::Reject));
        assert_eq!(
            parsed[1].effective_severity(),
            "high",
            "no regrade → reviewer severity"
        );
        assert!(parsed[1].rationale.contains("Enterprise-Control-Plane.md"));

        let accepted: Vec<_> =
            parsed.iter().filter(|f| f.verdict == Some(FindingVerdict::Accept)).collect();
        assert_eq!(accepted.len(), 1);
        assert_eq!(accepted[0].to_triaged().section, "APIs (new)");
    }

    // M1 selection logic: `--apply-findings` must apply ONLY the accepted
    // findings from an evaluation document and skip reject/defer/pending. This
    // tests the pure `select_accepted_findings` seam that `run_apply_findings`
    // feeds into `apply_findings_with_agent`, asserting the EXACT set of
    // TriagedFindings that would be applied (not merely a count).
    #[test]
    #[serial_test::parallel(env)]
    fn test_apply_findings_selects_only_accepted() {
        // Build a crafted evaluation document with a mix of verdicts via the
        // real emitter (round-trips through parse), so the selection is exercised
        // against production emit/parse rather than a hand-rolled literal.
        let make = |id: &str,
                    reviewer: &str,
                    location: &str,
                    section: &str,
                    verdict: Option<FindingVerdict>,
                    regrade: Option<&str>| EvaluatedFinding {
            finding_id: id.into(),
            severity: "high".into(),
            reviewer: reviewer.into(),
            location: location.into(),
            section: section.into(),
            summary: format!("summary for {id}"),
            problem: format!("problem for {id}"),
            instruction: format!("instruction for {id}"),
            verdict,
            rationale: "rationale".into(),
            regraded_severity: regrade.map(str::to_string),
        };
        let findings = vec![
            make(
                "F1",
                "claude:security reviewer",
                "A.md",
                "APIs (new)",
                Some(FindingVerdict::Accept),
                Some("critical"),
            ),
            make(
                "F2",
                "claude:distributed reviewer",
                "A.md",
                "Rejected section",
                Some(FindingVerdict::Reject),
                None,
            ),
            make(
                "F3",
                "claude:api reviewer",
                "B.md",
                "Deferred section",
                Some(FindingVerdict::Defer),
                None,
            ),
            make(
                "F4",
                "claude:pending reviewer",
                "B.md",
                "Pending section",
                None,
                None,
            ),
            make(
                "F5",
                "claude:coherence reviewer",
                "B.md",
                "Second accepted",
                Some(FindingVerdict::Accept),
                None,
            ),
        ];
        let doc = emit_findings_org("MixedVerdicts", 1, &findings);

        let accepted = select_accepted_findings(&doc).unwrap();
        // Only F1 and F5 (the two accepts) survive, in document order.
        assert_eq!(
            accepted.iter().map(|f| f.finding_id.as_str()).collect::<Vec<_>>(),
            vec!["F1", "F5"],
            "only accepted findings selected, in order"
        );
        // effective_severity honors the regrade for F1 and falls back for F5.
        assert_eq!(accepted[0].effective_severity(), "critical");
        assert_eq!(accepted[1].effective_severity(), "high");

        // The exact TriagedFindings that would be handed to the apply agent.
        let triaged: Vec<TriagedFinding> =
            accepted.iter().map(EvaluatedFinding::to_triaged).collect();
        assert_eq!(
            triaged,
            vec![
                TriagedFinding {
                    location: "A.md".into(),
                    section: "APIs (new)".into(),
                    summary: "summary for F1".into(),
                    instruction: "instruction for F1".into(),
                    severity: "high".into(),
                },
                TriagedFinding {
                    location: "B.md".into(),
                    section: "Second accepted".into(),
                    summary: "summary for F5".into(),
                    instruction: "instruction for F5".into(),
                    severity: "high".into(),
                },
            ],
            "rejected/deferred/pending findings are excluded from the apply set"
        );
    }

    // An empty accepted set (nothing accepted) is a clean no-op selection.
    #[test]
    #[serial_test::parallel(env)]
    fn test_apply_findings_empty_when_none_accepted() {
        let findings = vec![
            EvaluatedFinding {
                finding_id: "F1".into(),
                severity: "high".into(),
                reviewer: "claude:security reviewer".into(),
                location: "A.md".into(),
                section: "S".into(),
                summary: "s".into(),
                problem: "p".into(),
                instruction: "i".into(),
                verdict: Some(FindingVerdict::Reject),
                rationale: "r".into(),
                regraded_severity: None,
            },
            EvaluatedFinding {
                finding_id: "F2".into(),
                severity: "low".into(),
                reviewer: "claude:api reviewer".into(),
                location: "A.md".into(),
                section: "S2".into(),
                summary: "s2".into(),
                problem: "p2".into(),
                instruction: "i2".into(),
                verdict: Some(FindingVerdict::Defer),
                rationale: "r2".into(),
                regraded_severity: None,
            },
        ];
        let doc = emit_findings_org("NoneAccepted", 1, &findings);
        assert!(
            select_accepted_findings(&doc).unwrap().is_empty(),
            "no accepted findings → empty selection (clean no-op)"
        );
    }

    // A typo in a verdict must fail loudly, not silently apply nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn test_evaluation_org_rejects_unknown_verdict() {
        let doc = "\n* F1: x\n  :PROPERTIES:\n  :finding_id: F1\n  :location: A.md\n  :verdict: maybe\n  :END:\n  Problem: p\n  Instruction: i\n";
        assert!(parse_evaluation_org(doc).unwrap_err().to_string().contains("verdict"));
    }

    /// `--delivery no-commit`: the round's edit reaches the working copy and the
    /// checkpoint seam records the no-commit SENTINEL instead of a commit. HEAD
    /// does not move and the tree is left dirty, which is exactly what an
    /// operator who asked to review before committing wanted.
    ///
    /// M36 re-pointed this test from the retired native round onto
    /// [`SpecCheckpointArgs`], which is the seam that actually ships: the
    /// TypeScript engine shells out to `ah spec checkpoint --delivery=…` once
    /// per round (`checkpoint()` in `ah-lib/loops/refinement.ts`) and records
    /// what it prints in the ledger's `checkpoint_commit` field. The two halves
    /// of the property live either side of that seam and are asserted either
    /// side of it: that the ROUND forwards the mode unchanged is asserted in
    /// `ah-lib/tests/refinement-round.test.ts` over more than one mode; what the
    /// mode MEANS is asserted here, because the policy never left Rust.
    ///
    /// It also subsumes the narrower M9 seam test that used to sit beside it,
    /// which asserted the working tree was left dirty but never asserted the
    /// sentinel — the value the ledger actually keeps.
    #[test]
    #[serial_test::parallel(env)]
    fn test_delivery_no_commit_records_the_sentinel_without_committing() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        commit_seeded_spec(tmp.path());
        let initial_head = git_output(tmp.path(), &["rev-parse", "HEAD"]);

        // The round's apply has already edited the working copy in place; the
        // checkpoint is all that is left of the round.
        let doc = project_dir.join("Architecture.md");
        let seeded = std::fs::read_to_string(&doc).unwrap();
        std::fs::write(
            &doc,
            format!("{seeded}- Bound retries with exponential backoff.\n"),
        )
        .unwrap();

        let token = SpecCheckpointArgs {
            project_dir: tmp.path().to_path_buf(),
            message: "spec(refine): checkpoint round 1 for full-spec".to_string(),
            delivery: DeliveryMode::NoCommit,
            paths: vec![doc.clone()],
        }
        .checkpoint_token()
        .expect("no-commit checkpoint");

        // What reaches the ledger is the sentinel, not a sha: the round stays on
        // the record and the record says plainly that no commit backs it.
        assert_eq!(token, NO_COMMIT_CHECKPOINT_SENTINEL);
        // HEAD did not move.
        assert_eq!(git_output(tmp.path(), &["rev-parse", "HEAD"]), initial_head);
        // The applied edit IS present in the working copy — `no-commit` skips
        // the commit, it does not skip the round.
        let after = std::fs::read_to_string(&doc).unwrap();
        assert!(
            after.contains("Bound retries with exponential backoff"),
            "no-commit still leaves the round's edit in the working copy:\n{after}"
        );
        // …and it is left uncommitted, for the operator to review.
        let status = git_output(tmp.path(), &["status", "--porcelain"]);
        assert!(
            status.contains("Architecture.md"),
            "the edit must be left uncommitted:\n{status}"
        );
    }

    /// `--delivery commit` — the default — commits the round's edits to the
    /// current branch and records the resulting sha, so the ledger's
    /// `checkpoint_commit` names a commit an operator can actually check out.
    ///
    /// Re-pointed onto [`SpecCheckpointArgs`] for the reason given on the
    /// `no-commit` test above. The DEFAULT half is asserted on
    /// [`DeliveryMode::default`], which is what clap gives the sub-tool when the
    /// loop forwards nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn test_delivery_commit_default_commits_and_records_the_sha() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        commit_seeded_spec(tmp.path());
        let initial_head = git_output(tmp.path(), &["rev-parse", "HEAD"]);

        // Committing is what happens when nothing asked for anything else.
        assert_eq!(DeliveryMode::default(), DeliveryMode::Commit);

        let doc = project_dir.join("Architecture.md");
        let seeded = std::fs::read_to_string(&doc).unwrap();
        std::fs::write(
            &doc,
            format!("{seeded}- Bound retries with exponential backoff.\n"),
        )
        .unwrap();

        let token = SpecCheckpointArgs {
            project_dir: tmp.path().to_path_buf(),
            message: "spec(refine): checkpoint round 1 for full-spec".to_string(),
            delivery: DeliveryMode::default(),
            paths: vec![doc.clone()],
        }
        .checkpoint_token()
        .expect("default-delivery checkpoint");

        let head = git_output(tmp.path(), &["rev-parse", "HEAD"]);
        assert_ne!(head, initial_head, "commit mode advances HEAD");
        // The token the ledger records IS the commit that was made — not a
        // sentinel, and not some other commit.
        assert_eq!(token, head);
        // …and the round's edit is in it, so the tree is clean again.
        let status = git_output(tmp.path(), &["status", "--porcelain"]);
        assert!(
            !status.contains("Architecture.md"),
            "commit mode leaves nothing of the round uncommitted:\n{status}"
        );
    }

    /// `--delivery branch`: the campaign commits on a NEW dedicated branch, and
    /// the branch the operator started on never moves.
    ///
    /// Both halves are production-live and stay in Rust. `prepare_delivery` runs
    /// BEFORE the loop is handed the campaign — `run_fixed_loop_via_engine`
    /// calls it, then `finalize_delivery` after — and the per-round commit is
    /// [`SpecCheckpointArgs`], which the loop shells out to. So this test drives
    /// the same two seams the routed campaign does, in the same order, and adds
    /// the third link: that the routed campaign forwards the mode the operator
    /// asked for rather than the sub-tool's default. Without that last
    /// assertion, `prepare_delivery` could switch to the refinement branch and
    /// the round could still be told `commit` — which happens to do the right
    /// thing here, and would not once anything else moved the branch back.
    #[test]
    #[serial_test::parallel(env)]
    fn test_delivery_branch_commits_on_new_branch() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        commit_seeded_spec(tmp.path());
        let starting_branch = git_output(tmp.path(), &["rev-parse", "--abbrev-ref", "HEAD"]);
        let starting_branch_head = git_output(tmp.path(), &["rev-parse", "HEAD"]);

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.delivery = DeliveryMode::Branch;

        // 1. The campaign front end switches to the deterministic branch before
        //    any round runs.
        let branch = args.prepare_delivery(&project_dir).unwrap();
        assert_eq!(branch.as_deref(), Some("spec-refine/demo"));
        assert_eq!(
            git_output(tmp.path(), &["rev-parse", "--abbrev-ref", "HEAD"]),
            "spec-refine/demo",
            "prepare_delivery switches to the refinement branch"
        );

        // 2. …and the routed campaign hands the loop the mode it was started
        //    with, which is what the loop passes back to `ah spec checkpoint`.
        let ledger_path = tmp.path().join("demo.milestones.org");
        std::fs::write(&ledger_path, "* Milestones\n").unwrap();
        let (_, exec_args) = args
            .fixed_loop_exec_args(&project_dir, &ledger_path, &["mock:security".to_string()])
            .unwrap();
        assert!(
            exec_args.contains(&"--delivery=branch".to_string()),
            "the campaign's delivery mode must reach the loop: {exec_args:?}"
        );

        // 3. The round's checkpoint then commits HERE, on the refinement branch.
        let doc = project_dir.join("Architecture.md");
        let seeded = std::fs::read_to_string(&doc).unwrap();
        std::fs::write(
            &doc,
            format!("{seeded}- Bound retries with exponential backoff.\n"),
        )
        .unwrap();
        let token = SpecCheckpointArgs {
            project_dir: tmp.path().to_path_buf(),
            message: "spec(refine): checkpoint round 1 for full-spec".to_string(),
            delivery: DeliveryMode::Branch,
            paths: vec![doc],
        }
        .checkpoint_token()
        .expect("branch-delivery checkpoint");

        assert_eq!(
            git_output(tmp.path(), &["rev-parse", "--abbrev-ref", "HEAD"]),
            "spec-refine/demo"
        );
        assert_eq!(
            git_output(tmp.path(), &["rev-parse", "HEAD"]),
            token,
            "the round committed on the refinement branch"
        );
        assert_ne!(token, starting_branch_head);

        // The starting branch is untouched — its tip is exactly where it was.
        assert_eq!(
            git_output(tmp.path(), &["rev-parse", &starting_branch]),
            starting_branch_head,
            "the starting branch must not have moved"
        );
    }

    /// `--delivery branch|pr` derives a deterministic branch name from the
    /// project name plus optional suffix (no wall-clock timestamp).
    #[test]
    #[serial_test::parallel(env)]
    fn test_delivery_branch_name_is_deterministic() {
        let root = std::path::Path::new("/tmp");
        let mut args = test_refine_args(root, vec![]);
        args.delivery = DeliveryMode::Branch;
        assert_eq!(args.delivery_branch_name(), "spec-refine/demo");
        args.delivery_branch_suffix = Some("run7".to_string());
        assert_eq!(args.delivery_branch_name(), "spec-refine/demo-run7");
    }

    /// The `Delivery: …` dry-run line reflects the mode; branch/pr also show the
    /// resolved branch name.
    #[test]
    #[serial_test::parallel(env)]
    fn test_delivery_dry_run_line() {
        let root = std::path::Path::new("/tmp");
        let mut args = test_refine_args(root, vec![]);
        assert_eq!(args.delivery_dry_run_line(), "Delivery: commit");
        args.delivery = DeliveryMode::NoCommit;
        assert_eq!(args.delivery_dry_run_line(), "Delivery: no-commit");
        args.delivery = DeliveryMode::Branch;
        assert_eq!(
            args.delivery_dry_run_line(),
            "Delivery: branch (spec-refine/demo)"
        );
        args.delivery = DeliveryMode::Pr;
        assert_eq!(
            args.delivery_dry_run_line(),
            "Delivery: pr (spec-refine/demo)"
        );
    }

    /// The rigid `--dry-run` output includes the `Delivery:` line.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_rigid_dry_run_shows_delivery() {
        let _env = crate::test_env::EnvSnapshot::take();
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["claude:security", "claude:sre"]);
        args.with_agents = true;
        args.dry_run = true;
        args.delivery = DeliveryMode::NoCommit;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let empty_config: Config = serde_json::from_value(serde_json::json!({}))
            .expect("empty CLI config should deserialize");
        // Capture stdout by re-rendering the delivery line directly (the dry-run
        // path prints it via `delivery_dry_run_line`); the run itself must not
        // dispatch or commit. Its reviewer discovery runs every agent CLI on
        // `PATH` (see `test_rigid_dry_run_no_dispatch`).
        let _profile = crate::test_env::TestUserProfile::enter_with_home();
        args.run_rigid_round(&empty_config, &project_dir, &ledger_path).await.unwrap();
        assert_eq!(args.delivery_dry_run_line(), "Delivery: no-commit");
    }

    /// M36's deletion, locked in.
    ///
    /// `run_rigid_round` used to end in a native round
    /// (`run_rigid_round_with_query`) that no production caller could reach:
    /// getting there required `!dry_run && !review_only && apply_findings.is_none()`,
    /// which is exactly `refine_routes_through_the_engine()` — the predicate `run`
    /// consults BEFORE calling this function, and which M26 made true in every
    /// domain. M36 deleted the round; what stands in its place is an invariant.
    ///
    /// This test is the reason that invariant is a `bail!` and not a silent
    /// `Ok(())`. A future edit that re-routes a domain back through
    /// `run_rigid_round` without giving it a body would otherwise turn a whole
    /// refinement campaign into a no-op that reports success — the same
    /// "check that appears to hold and does not apply to the thing that runs"
    /// shape this campaign exists to close. It also proves the refusal lands
    /// BEFORE provider discovery: the test configures no reachable provider and
    /// still gets the invariant's message rather than a discovery failure.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_rigid_round_that_should_have_routed_to_the_engine_is_refused_not_silently_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["claude:security", "claude:sre"]);
        // None of the three native sub-tools: this is the routed campaign shape.
        args.dry_run = false;
        args.review_only = false;
        args.apply_findings = None;
        assert!(
            args.refine_routes_through_the_engine(),
            "the fixture must be the shape `run` routes to the TypeScript engine"
        );
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();
        let ledger_before = std::fs::read_to_string(&ledger_path).unwrap();

        let empty_config: Config = serde_json::from_value(serde_json::json!({}))
            .expect("empty CLI config should deserialize");
        let err = args
            .run_rigid_round(&empty_config, &project_dir, &ledger_path)
            .await
            .expect_err("a routed-campaign shape must not reach the native round");
        assert!(
            err.to_string().contains("routes to the TypeScript refinement engine"),
            "expected the routing invariant, got: {err}"
        );

        // And it recorded nothing on its way out.
        assert_eq!(
            ledger_before,
            std::fs::read_to_string(&ledger_path).unwrap(),
            "the refused round must leave the durable ledger byte-identical"
        );
    }

    /// `--delivery pr` implies branch-creation behavior (same as `branch`), and a
    /// missing `gh` degrades gracefully: `prepare_pull_request` prints a fallback
    /// instruction and never panics.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_delivery_pr_creates_branch_and_degrades_without_gh() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        assert!(
            std::process::Command::new("git")
                .args(["add", "specs/demo/Architecture.md"])
                .current_dir(tmp.path())
                .status()
                .unwrap()
                .success()
        );
        assert!(
            std::process::Command::new("git")
                .args(["commit", "-m", "chore: seed demo spec"])
                .current_dir(tmp.path())
                .status()
                .unwrap()
                .success()
        );
        let starting_branch = git_output(tmp.path(), &["rev-parse", "--abbrev-ref", "HEAD"]);

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.delivery = DeliveryMode::Pr;

        // pr implies branch creation.
        let branch = args.prepare_delivery(&project_dir).unwrap();
        assert_eq!(branch.as_deref(), Some("spec-refine/demo"));
        assert_ne!(
            git_output(tmp.path(), &["rev-parse", "--abbrev-ref", "HEAD"]),
            starting_branch,
            "pr switched to the refinement branch"
        );

        // Name a `gh` that does not exist, then confirm the finalize step
        // degrades gracefully (no panic). Emptying PATH instead hid `git` from
        // every test running alongside this one.
        let missing_gh = tmp.path().join("no-such-dir").join("gh");
        // Must not panic; best-effort PR prep prints a fallback instruction.
        args.finalize_delivery_with_gh(
            &project_dir,
            branch.as_deref(),
            &missing_gh.to_string_lossy(),
        );
    }

    // `test_refine_resumes_from_ledger` lived here. M36 re-homed it onto the
    // shipped TypeScript loop as `ah-lib/tests/rigid-loop-stop-and-resume.test.ts`
    // → "dispatches no reviewer for a subsystem the ledger already shows
    // converged", which asserts on the DISPATCHES the same way this one did.

    /// A content-aware mock LLM for the agentic-refinement campaign tests.
    ///
    /// It inspects each dispatched prompt (review vs triage vs apply — the three
    /// prompts carry distinct `#` headers) and returns a self-consistent response:
    /// - the `security` reviewer raises a real HIGH finding on `Architecture.md`
    ///   for the first `security_findings_rounds` rounds, then goes clean;
    /// - the `sre` reviewer is always clean (the independent second reviewer);
    /// - triage ACCEPTs a HIGH review and marks a clean review ALREADY_PRESENT;
    /// - apply returns the base document plus a round-numbered bounded-retry line
    ///   so every applied round produces a real diff (and thus a real commit).
    ///
    /// This lets the higher-layer campaign run REAL bundle→review→triage→apply→
    /// consolidate rounds with only the model text mocked.
    /// A review double with the body a real review has: the finding's failure
    /// scenario and fix, and the mandatory closing section. Without it a double
    /// is shorter than [`MIN_REVIEW_CHARS`] and reads as a truncated answer.
    fn padded_review(finding: impl Into<String>) -> String {
        let mut review = finding.into();
        review.push_str(
            "Failure scenario: a dependency stalls during a rollout, every caller retries \
             immediately and without a budget, and the retries multiply the load on the \
             component that is already failing until the incident widens.\n\
             Fix: state a per-call retry budget with exponential backoff and jitter, and the \
             error the caller surfaces once the budget is spent.\n\n\
             ## External dependencies I could not verify\n\nNone.\n",
        );
        review
    }

    #[allow(clippy::type_complexity)]
    fn agentic_campaign_mock(
        security_findings_rounds: usize,
    ) -> impl Fn(
        &str,
        &[provider_discovery::Provider],
        &QueryConfig,
    ) -> std::pin::Pin<Box<dyn Future<Output = Vec<ProviderResult>> + Send>>
    + Clone {
        let security_reviews = Arc::new(Mutex::new(0usize));
        let apply_calls = Arc::new(Mutex::new(0usize));
        move |prompt: &str, _providers: &[provider_discovery::Provider], _config: &QueryConfig| {
            let prompt = prompt.to_string();
            let security_reviews = Arc::clone(&security_reviews);
            let apply_calls = Arc::clone(&apply_calls);
            Box::pin(async move {
                let response = if prompt.starts_with("# Frame Challenge") {
                    // Gate signal 3. The lens has to SAY the frame survives; a
                    // campaign whose lens answered nothing would never converge,
                    // which is the point of the rule, not a fixture detail.
                    FRAME_CHALLENGE_CLEAN.to_string()
                } else if prompt.contains("# External Design Review") {
                    // A review dispatch. The persona was substituted into the
                    // prompt, so we can tell the two reviewers apart.
                    let is_security = prompt.contains("security");
                    if is_security {
                        let mut n = security_reviews.lock().unwrap();
                        *n += 1;
                        if *n <= security_findings_rounds {
                            padded_review(
                                "SEVERITY: HIGH\nLocation: Architecture.md / Reliability\n\
                                 Problem: Architecture.md omits bounded retries.\n",
                            )
                        } else {
                            padded_review(
                                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\n\
                                 Problem: No additional issues found in Architecture.md.\n",
                            )
                        }
                    } else {
                        padded_review(
                            "SEVERITY: LOW\nLocation: Architecture.md / Reliability\n\
                             Problem: No additional issues found in Architecture.md.\n",
                        )
                    }
                } else if prompt.contains("# Un-primed Triage") {
                    // Triage: ACCEPT a HIGH review, else ALREADY_PRESENT. The review
                    // output is embedded in the triage prompt, so this stays
                    // consistent with whatever review it is judging.
                    if prompt.contains("SEVERITY: HIGH") {
                        "- STATUS: ACCEPT\n  LOCATION: Architecture.md\n  SECTION: Reliability\n  \
                         SUMMARY: Define retry budgets.\n  \
                         INSTRUCTION: Specify bounded retries with exponential backoff.\n"
                            .to_string()
                    } else {
                        "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  \
                         SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n"
                            .to_string()
                    }
                } else {
                    // Apply: return the base doc plus a round-numbered line so the
                    // applied document always differs from the prior round (a real
                    // diff → a real per-round checkpoint commit).
                    let mut n = apply_calls.lock().unwrap();
                    *n += 1;
                    let mut doc = String::from("# Architecture\n\n## Reliability\n\n");
                    doc.push_str("- Keep the first release simple.\n");
                    for i in 1..=*n {
                        doc.push_str(&format!(
                            "- Bound retries with exponential backoff (budget {i}).\n"
                        ));
                    }
                    doc
                };
                vec![mock_result(response)]
            })
        }
    }

    // `e2e_agentic_refine_drives_rounds_to_convergence` and
    // `test_agentic_refine_checkpoints_and_relaunches` lived here — the
    // gate-driven stop and the crash-resume, both driven through the native
    // in-process engine M26 retired. M36 re-homed both onto the shipped
    // TypeScript loop, in `ah-lib/tests/rigid-loop-stop-and-resume.test.ts`
    // ("runs exactly the rounds the four-signal gate needs, and no more" and
    // "keeps every committed round across a restart, losing and duplicating
    // none"). The end-to-end half of the stop is additionally asserted against
    // the real binary and the real ledger by
    // `tests/unified-e2e/tests/spec_writing_from_scratch_e2e.rs::assert_ledger_at_gate`.

    // ---------------------------------------------------------------------
    // M6: consolidation + contradiction detection
    // ---------------------------------------------------------------------
    //
    // M36 removed `test_newly_introduced_contradictions_arithmetic` and
    // `test_contradictory_keys_detects_mutually_exclusive_values` with the whole
    // native single-source-of-truth checker. That checker's only remaining caller
    // was the native consolidation pass, which went with
    // `run_rigid_round_with_query`; the shipped checker is
    // `packages/workflow-sdk/src/guardrails.ts`, which the TypeScript round calls
    // per round (`refinement.ts`, `contradictionsBefore`/`contradictionsAfter`).
    //
    // Both properties are asserted against it by
    // `packages/workflow-sdk/tests/guardrails.test.ts`, "single source of truth":
    //
    // - the set-difference arithmetic (a pre-existing contradiction is never
    //   re-charged, resolving one never counts as introducing one) — "charges a
    //   round only for the contradictions it introduced";
    // - one key assigned two mutually-exclusive values IS flagged, and a
    //   cosmetic-only difference is NOT — "detects one key assigned two values
    //   across documents" and "treats cosmetic differences as the same value".
    //
    // Mutation-confirmed rather than read: replacing `newlyIntroducedContradictions`
    // with `after.size` and relaxing `contradictoryKeys`' `values.size >= 2` to
    // `>= 1` each turn that suite red.

    /// A faithful representative excerpt of a real ChatGPT review that was rejected
    /// twice (aborting a campaign) despite being rigorously on-topic. It reviews
    /// Enterprise-Control-Plane content by section/identifier and, as the review
    /// prompt MANDATES, names foreign specs in its "External dependencies I could
    /// not verify" section. It mentions neither the bundle name (`full-spec`) nor
    /// the literal `Enterprise-Control-Plane.md`, so only a content-based check can
    /// classify it correctly.
    const ONTOPIC_ECP_REVIEW: &str = "\
External Design Review\n\
Disposition: REJECT for Enterprise GA in the current form.\n\n\
Finding 1 — Auth Domain Gate can fail open\n\
SEVERITY: CRITICAL\n\
Exact location: §1.1.2 \"Domain normalization\"; §3.1 auth_domain_policy and the \
login-match rule.\n\
Precise problem: The design conflates the claimed FQDN with its registrable eTLD+1. \
With include_subdomains=true the rule covers every subdomain of example.com. \
auth_domain_policy.verified_domain is documented as an eTLD+1 even though its source \
can be a delegated FQDN.\n\
Recommended fix: the only valid match is login_domain == claim_fqdn OR \
include_subdomains AND login_domain ends with the claim. Retain registrable_domain \
separately from claim_fqdn_normalized.\n\n\
Finding 2 — Residency label can claim a migration completed before any data moved\n\
SEVERITY: CRITICAL\n\
Precise problem: tenant_policy.data_region is directly mutable. There is no invariant \
tying the residency label to actual placement. current_org_id routing switches before \
the physical migration occurs.\n\n\
External dependencies I could not verify\n\
This review was limited to the supplied bundle. I could not verify:\n\
- The referenced Platform-Threat-Model.md, Platform-Commercial.md, \
Platform-Hosted-Front-Door-and-Identity.md, or Durable-Execution-State-and-HA.md. \
They may describe compensating controls, but those controls are not incorporated into \
this bundle's operative schemas.\n";

    /// An Enterprise-Control-Plane-like bundle carrying the distinctive identifiers
    /// the on-topic review engages.
    const ECP_BUNDLE: &str = "\
# File: Enterprise-Control-Plane.md\n\n\
# Enterprise Control Plane\n\n\
## 1.1.2 Domain normalization\n\n\
The `auth_domain_policy` binds a `verified_domain` to a tenant. When \
`include_subdomains` is true the policy covers descendants. Store \
`current_org_id` on each session.\n";

    #[test]
    #[serial_test::parallel(env)]
    fn test_review_is_on_topic_accepts_review_that_names_external_dependency_specs() {
        // Regression: a rigorous review that engages this bundle's content but names
        // foreign specs only in its mandatory external-dependencies section must be
        // classed ON-TOPIC. Under the old "any foreign .md ⇒ off-topic" rule this
        // returned false and aborted the campaign.
        let topic = bundle_topic("full-spec", ECP_BUNDLE);
        // The bundle's distinctive vocabulary is captured for content matching.
        assert!(topic.content_tokens.contains("auth_domain_policy"));
        assert!(topic.content_tokens.contains("verified_domain"));
        assert!(topic.content_tokens.contains("include_subdomains"));
        assert!(topic.content_tokens.contains("current_org_id"));
        // The review names 4 foreign specs but shares this bundle's vocabulary.
        assert!(
            review_is_on_topic(ONTOPIC_ECP_REVIEW, &topic),
            "a review that engages the bundle's identifiers must be on-topic even \
             when it names external-dependency specs"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_review_is_on_topic_rejects_different_subsystem() {
        // The off-topic guard is preserved: a review entirely about a DIFFERENT
        // subsystem — names only foreign files, engages none of the bundle's
        // vocabulary — must still be rejected.
        let topic = bundle_topic("full-spec", ECP_BUNDLE);
        let off_topic = "\
External Design Review\n\
Finding 1 — Payments settlement ledger lacks idempotent capture\n\
SEVERITY: HIGH\n\
Location: Payments.md / Settlement Ledger\n\
Problem: The settlement ledger in Billing.md does not reconcile card chargebacks \
via dual-entry bookkeeping, and the invoice_dunning_state machine has no terminal \
write-off transition.\n";
        assert!(
            !review_is_on_topic(off_topic, &topic),
            "a review about a genuinely different subsystem must stay off-topic"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_review_is_on_topic_names_own_file_or_stem() {
        let topic = bundle_topic("full-spec", ECP_BUNDLE);
        // Directly naming the bundle's file is on-topic even without shared tokens.
        assert!(review_is_on_topic(
            "The design in Enterprise-Control-Plane.md needs work. See also Other.md.",
            &topic
        ));
        // Naming the file's stem (paraphrased) is also on-topic.
        assert!(review_is_on_topic(
            "The enterprise-control-plane subsystem, per Platform-Commercial.md, is fine.",
            &topic
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_review_is_on_topic_vacuous_when_no_files_named() {
        let topic = bundle_topic("full-spec", ECP_BUNDLE);
        // No `.md` references at all → lenient (on-topic).
        assert!(review_is_on_topic(
            "SEVERITY: LOW\nProblem: nothing to add.\n",
            &topic
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_bundle_topic_filters_generic_tokens() {
        let topic = bundle_topic("full-spec", ECP_BUNDLE);
        // Distinctive schema identifiers are kept.
        assert!(topic.content_tokens.contains("auth_domain_policy"));
        // The bundle's own file stem is an anchor token.
        assert!(topic.content_tokens.contains("enterprise-control-plane"));
    }

    /// Build a browser-service (ChatService) reviewer for dispatch-line tests
    /// without touching the filesystem: `ProfileMetadata` derives `Default`, so
    /// a `DiscoveredProfile` can be synthesised in-memory.
    fn chat_reviewer(service: ChatService, persona: &str) -> ResolvedReviewer {
        let profile = agent_browser_profiles::DiscoveredProfile {
            name: "default".to_string(),
            path: PathBuf::from("/tmp/profile"),
            metadata: agent_browser_profiles::ProfileMetadata::default(),
        };
        let provider = provider_discovery::Provider::ChatService {
            service,
            profile: Box::new(profile),
        };
        let name = provider.name().to_string();
        ResolvedReviewer {
            distinct_perspective_key: format!("{name}:{persona}"),
            artifact_slug: sanitize_artifact_slug(&format!("{name}-{persona}")),
            provider,
            persona: persona.to_string(),
        }
    }

    // Change 3: `--deep-think` is the default review modality. No flag → DeepThink;
    // explicit `--deep-research`/`--instant` still opt in to their modality.
    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_review_modality_defaults_to_deep_think() {
        let root = std::path::Path::new("/tmp");

        let mut args = test_refine_args(root, vec!["mock:security"]);
        // Simulate "no flag passed".
        args.deep_research = false;
        args.deep_think = false;
        args.instant = false;
        assert_eq!(
            args.resolve_review_modality(),
            RefineReviewModality::DeepThink
        );
        assert_eq!(
            args.resolve_review_modality().thinking_level(),
            ThinkingLevel::DeepThink
        );
        assert!(!args.resolve_review_modality().deep_research());

        // Explicit `--deep-research` still opts in.
        let mut dr = test_refine_args(root, vec!["mock:security"]);
        dr.deep_research = true;
        dr.deep_think = false;
        dr.instant = false;
        assert_eq!(
            dr.resolve_review_modality(),
            RefineReviewModality::DeepResearch
        );
        assert!(dr.resolve_review_modality().deep_research());

        // Explicit `--instant` still opts in.
        let mut instant = test_refine_args(root, vec!["mock:security"]);
        instant.deep_research = false;
        instant.deep_think = false;
        instant.instant = true;
        assert_eq!(
            instant.resolve_review_modality(),
            RefineReviewModality::Instant
        );
        assert_eq!(
            instant.resolve_review_modality().thinking_level(),
            ThinkingLevel::Instant
        );

        // Explicit `--deep-think`.
        let mut dt = test_refine_args(root, vec!["mock:security"]);
        dt.deep_research = false;
        dt.deep_think = true;
        dt.instant = false;
        assert_eq!(
            dt.resolve_review_modality(),
            RefineReviewModality::DeepThink
        );
    }

    // RA-4 regression: `--with-agents` must APPEND the discovered local coding
    // agents to an explicit `--reviewers` roster. Before the fix, an explicit
    // `--reviewers` list replaced the roster wholesale, so `--with-agents`
    // silently had no effect alongside explicit reviewers — the discovered
    // claude/copilot agents were dropped and the convergence gate could never
    // reach its >=2-independent-reviewers requirement from a single browser
    // reviewer. This test drives `resolve_review_providers` directly with a
    // synthesised gemini browser service plus two local agents.
    #[test]
    #[serial_test::parallel(env)]
    fn test_with_agents_appends_local_agents_to_explicit_reviewers() {
        use ah_config_types::research::ResearchService;
        let root = std::path::Path::new("/tmp");
        let service_pref = [ResearchService::Gemini];
        let agent_pref = ["claude".to_string(), "copilot".to_string()];
        let make_profile = || agent_browser_profiles::DiscoveredProfile {
            name: "default".to_string(),
            path: PathBuf::from("/tmp/profile"),
            metadata: agent_browser_profiles::ProfileMetadata::default(),
        };

        // WITH `--with-agents`: gemini (explicit browser reviewer) plus the two
        // discovered local agents → roster of 3.
        let mut args = test_refine_args(root, vec!["gemini:security"]);
        args.with_agents = true;
        args.only_agents = false;
        let resolved = args
            .resolve_review_providers(
                vec![(ChatService::Gemini, make_profile())],
                vec!["claude".to_string(), "copilot".to_string()],
                &service_pref,
                &agent_pref,
            )
            .unwrap();
        let names: Vec<&str> = resolved.iter().map(|r| r.provider.name()).collect();
        // A bare lens reads as a reviewer in the prompt's "a rigorous, skeptical
        // {persona} reviewing" sentence; the perspective key keeps the lens.
        let gemini = resolved.iter().find(|r| r.provider.name() == "gemini").unwrap();
        assert_eq!(gemini.persona, "security reviewer");
        assert_eq!(gemini.distinct_perspective_key, "gemini:security");
        assert_eq!(
            resolved.len(),
            3,
            "roster should merge the explicit browser reviewer with both local agents: {names:?}"
        );
        assert!(
            names.contains(&"gemini"),
            "explicit browser reviewer kept: {names:?}"
        );
        assert!(names.contains(&"claude"), "local agent appended: {names:?}");
        assert!(
            names.contains(&"copilot"),
            "local agent appended: {names:?}"
        );

        // WITHOUT `--with-agents`: explicit `--reviewers` stays authoritative and
        // the discovered agents are NOT appended.
        let no_agents = test_refine_args(root, vec!["gemini:security"]);
        let resolved = no_agents
            .resolve_review_providers(
                vec![(ChatService::Gemini, make_profile())],
                vec!["claude".to_string(), "copilot".to_string()],
                &service_pref,
                &agent_pref,
            )
            .unwrap();
        assert_eq!(
            resolved.len(),
            1,
            "without --with-agents, only the explicit reviewer resolves"
        );
        assert_eq!(resolved[0].provider.name(), "gemini");
    }

    // Change 1: the comprehensive `--dry-run` renderer prints the resolved
    // roster, a per-reviewer conceptual `ah ask … --deep-think …` dispatch line
    // (browser services) and a real `<agent> --print …` line (local agents),
    // plus the full review-prompt instructions — and dispatches NOTHING (the
    // `--browser` selects the engine for browser reviewers and the dry-run shows it.
    #[test]
    #[serial_test::parallel(env)]
    fn test_dry_run_shows_browser_engine() {
        let root = std::path::Path::new("/tmp");
        let bundle_body =
            "# File: Architecture.md\n\n## Reliability\n\n- Keep the first release simple.\n";
        let bundles = vec![("core".to_string(), bundle_body.to_string())];
        let providers = vec![chat_reviewer(ChatService::Gemini, "security reviewer")];

        // Default → Electron-hosted automated browser.
        let mut args = test_refine_args(root, vec![]);
        args.dry_run = true;
        let ctx = DryRunDispatchContext {
            providers: providers.clone(),
            modality: args.resolve_review_modality(),
            query_config: test_query_config(),
            selected_bundles: bundles.clone(),
            notes: Vec::new(),
        };
        assert!(
            args.render_dispatch_dry_run(&ctx)
                .contains("Browser engine: Electron-hosted automated browser (default)")
        );

        // `--browser chromium` → real system Chromium.
        args.browser = Some("chromium".to_string());
        let ctx2 = DryRunDispatchContext {
            providers,
            modality: args.resolve_review_modality(),
            query_config: test_query_config(),
            selected_bundles: bundles,
            notes: Vec::new(),
        };
        assert!(
            args.render_dispatch_dry_run(&ctx2)
                .contains("Browser engine: real system Chromium via --browser chromium")
        );
    }

    // renderer is a pure string function; it never calls query/commit).
    #[test]
    #[serial_test::parallel(env)]
    fn test_dry_run_renders_dispatches_without_side_effects() {
        let root = std::path::Path::new("/tmp");
        let mut args = test_refine_args(root, vec![]);
        args.dry_run = true;
        args.deep_research = false;
        args.deep_think = false;
        args.instant = false;

        // Mixed roster: a browser service (conceptual `ah ask`) + a local agent
        // (real `--print` command).
        let providers = vec![
            chat_reviewer(ChatService::Gemini, "security reviewer"),
            test_reviewers(&["claude:sre"]).pop().unwrap(),
        ];
        let bundle_body =
            "# File: Architecture.md\n\n## Reliability\n\n- Keep the first release simple.\n";
        let bundles = vec![("core".to_string(), bundle_body.to_string())];

        let ctx = DryRunDispatchContext {
            providers,
            modality: args.resolve_review_modality(),
            query_config: test_query_config(),
            selected_bundles: bundles,
            notes: Vec::new(),
        };
        let out = args.render_dispatch_dry_run(&ctx);

        // Resolved reviewer roster is shown, tagged by kind.
        assert!(
            out.contains("Resolved reviewer roster (2)"),
            "roster header:\n{out}"
        );
        assert!(
            out.contains("gemini:security reviewer [browser service]"),
            "roster:\n{out}"
        );
        assert!(out.contains("claude:sre [local agent]"), "roster:\n{out}");

        // Default modality is deep-think and is reported as such.
        assert!(
            out.contains("Review modality: deep-think"),
            "modality:\n{out}"
        );

        // Conceptual `ah ask … --deep-think …` line for the browser service, in
        // the manual-flow shape.
        assert!(
            out.contains(
                "ah ask --service gemini --browser chromium --deep-think --non-interactive"
            ),
            "conceptual ah ask dispatch line missing:\n{out}"
        );
        assert!(
            out.contains("--prompt-file bundles/core.review.md"),
            "prompt-file:\n{out}"
        );
        // Real local-agent command for the agent reviewer.
        assert!(
            out.contains("claude --print --prompt-file bundles/core.review.md"),
            "agent cmd:\n{out}"
        );

        // The review-prompt INSTRUCTIONS render in full (header + persona +
        // mandatory closing section), inside delimited blocks.
        assert!(
            out.contains("--- BEGIN REVIEW PROMPT (gemini/security reviewer) ---"),
            "begin:\n{out}"
        );
        assert!(
            out.contains("# External Design Review"),
            "review header:\n{out}"
        );
        assert!(
            out.contains("rigorous, skeptical security reviewer"),
            "persona:\n{out}"
        );
        assert!(
            out.contains("External dependencies I could not verify"),
            "mandatory closing section:\n{out}"
        );
        assert!(
            out.contains("--- END REVIEW PROMPT (gemini/security reviewer) ---"),
            "end:\n{out}"
        );
    }

    // Change 1 (rigid path, end to end): `--loop rigid --dry-run` resolves
    // providers + bundles and prints the dispatch preview WITHOUT dispatching
    // any reviewer. A query closure that panics if ever called proves no
    // browser/agent work happened; the ledger stays empty (no rounds recorded).
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn test_rigid_dry_run_no_dispatch() {
        let _env = crate::test_env::EnvSnapshot::take();
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["claude:security", "claude:sre"]);
        args.with_agents = true;
        args.dry_run = true;
        args.deep_research = false;
        args.deep_think = false;
        args.instant = false;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();
        let ledger_before = std::fs::read_to_string(&ledger_path).unwrap();

        let empty_config: Config = serde_json::from_value(serde_json::json!({}))
            .expect("empty CLI config should deserialize");
        // Rigid dry-run must return Ok WITHOUT dispatching. `run_rigid_round`
        // takes the dry-run branch before any query/commit is constructed.
        // Its reviewer discovery runs every agent CLI on `PATH`, and each keeps
        // state under the home and per-user directories: this test's own.
        let _profile = crate::test_env::TestUserProfile::enter_with_home();
        args.run_rigid_round(&empty_config, &project_dir, &ledger_path).await.unwrap();

        // No round was recorded: the ledger is byte-identical to bootstrap.
        let ledger_after = std::fs::read_to_string(&ledger_path).unwrap();
        assert_eq!(
            ledger_before, ledger_after,
            "rigid dry-run must not mutate the ledger"
        );
        // No review/triage artifacts were written.
        assert!(
            !ledger_root.join("reviews").exists(),
            "no reviews dir in dry-run"
        );
        assert!(
            !ledger_root.join("triage").exists(),
            "no triage dir in dry-run"
        );
    }

    // Change 2: `--guidance` threads into the rigid review-prompt framing (as an
    // "## Additional reviewer guidance" section) and into the agentic driver
    // prompt (as a "## Operator steering guidance" section). Empty leaves both
    // unchanged.
    #[test]
    #[serial_test::parallel(env)]
    fn test_guidance_flows_into_review_prompt_and_driver_prompt() {
        let reviewer = test_reviewers(&["claude:security"]).pop().unwrap();

        // Rigid framing carries the guidance section verbatim.
        let with = render_review_prompt(
            "# File: Architecture.md\n",
            &reviewer,
            RefinementDomain::Spec,
            Some("Prioritize the auth boundary and rate limits."),
        );
        assert!(
            with.contains("## Additional reviewer guidance"),
            "section:\n{with}"
        );
        assert!(
            with.contains("Prioritize the auth boundary and rate limits."),
            "text:\n{with}"
        );

        // Empty/whitespace guidance adds no section.
        let without = render_review_prompt(
            "# File: Architecture.md\n",
            &reviewer,
            RefinementDomain::Spec,
            None,
        );
        assert!(
            !without.contains("## Additional reviewer guidance"),
            "no section when absent"
        );
        let blank = render_review_prompt(
            "# File: Architecture.md\n",
            &reviewer,
            RefinementDomain::Spec,
            Some("   "),
        );
        assert!(
            !blank.contains("## Additional reviewer guidance"),
            "no section for blank guidance"
        );

        // Guidance surfaces in the rigid dry-run preview too.
        let mut args = test_refine_args(std::path::Path::new("/tmp"), vec![]);
        args.guidance = Some("Prioritize the auth boundary and rate limits.".to_string());
        let ctx = DryRunDispatchContext {
            providers: vec![reviewer.clone()],
            modality: RefineReviewModality::DeepThink,
            query_config: test_query_config(),
            selected_bundles: vec![("core".to_string(), "# File: Architecture.md\n".to_string())],
            notes: Vec::new(),
        };
        let out = args.render_dispatch_dry_run(&ctx);
        assert!(
            out.contains("Operator steering guidance: Prioritize the auth boundary"),
            "dry-run header:\n{out}"
        );
        assert!(
            out.contains("## Additional reviewer guidance"),
            "dry-run framing:\n{out}"
        );
    }

    /// M3: the agentic loop trusts the supervisor's NATURAL turn-end. Its
    /// relaunch watchdog must be PURE crash-resume, so the completion probe the
    /// launch wires for `--loop agentic` must be `None` — it must NOT be the
    /// `refinement_ledger_fully_converged` gate (that relaunch-until-converged
    /// behavior belongs to the gate-driven Smart loop, M4). This asserts the
    /// per-mode decision at the smallest seam: `agentic_completion_probe`.
    #[test]
    #[serial_test::parallel(env)]
    fn test_agentic_completion_probe_is_natural_turn_end_not_ledger_gate() {
        // A gate closure that would report "converged" if it were ever consulted.
        // If the agentic path wired this, a crashed-but-unconverged supervisor
        // would be relaunched until it flipped — exactly the behavior M3 removes.
        let always_converged: &dyn Fn() -> bool = &|| true;

        // Agentic: NO ledger-gate probe. `None` => the watchdog only relaunches to
        // recover a crash (bounded by max_relaunches), never to chase the gate; a
        // clean turn-end ends the command.
        let agentic = agentic_completion_probe(SpecRefineLoopMode::Agentic, always_converged);
        assert!(
            agentic.is_none(),
            "agentic must NOT wire the ledger-convergence gate as the completion probe"
        );

        // Rigid never launches a supervisor => no probe.
        let rigid = agentic_completion_probe(SpecRefineLoopMode::Rigid, always_converged);
        assert!(rigid.is_none(), "rigid runs no supervisor");

        // Smart (M4) is the gate-driven mode: it DOES hand the ledger gate to the
        // watchdog so a converged ledger declares completion after an unclean exit.
        let smart = agentic_completion_probe(SpecRefineLoopMode::Smart, always_converged);
        assert!(
            smart.is_some_and(|probe| probe()),
            "smart must wire the ledger-convergence gate as the completion probe"
        );
    }

    /// The refinement driver prompt comes from this ah's own ah-lib. A copy
    /// in the checkout being refined, which is also the working directory, is
    /// not read; naming the checkout's ah-lib with `--ah-lib` reads it.
    #[test]
    #[serial_test::serial(env)]
    fn test_the_refinement_driver_prompt_is_not_the_checkouts() {
        let checkout = tempfile::tempdir().unwrap();
        let planted = checkout.path().join(RefinementDomain::Spec.driver_workflow());
        std::fs::create_dir_all(planted.parent().unwrap()).unwrap();
        std::fs::write(&planted, "## Prompt\n```\nPLANTED DRIVER PROMPT\n```\n").unwrap();
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::set_current_dir(checkout.path()).unwrap();

        let render = |ah_lib: &AhLib| {
            render_spec_refinement_driver_prompt(
                ah_lib,
                "demo",
                &checkout.path().join("ledger.milestones.org"),
                checkout.path(),
                "claude",
                false,
                RefinementDomain::Spec,
                None,
            )
            .expect("render the driver prompt")
        };
        let shipped = render(&AhLib::embedded());
        assert!(
            !shipped.contains("PLANTED DRIVER PROMPT"),
            "the checkout's driver prompt was used:\n{shipped}"
        );
        assert!(shipped.contains("APPLY the accepted"), "{shipped}");

        let given = AhLib::new_quiet(Some(checkout.path().join("ah-lib")), None);
        assert!(
            render(&given).contains("PLANTED DRIVER PROMPT"),
            "the ah-lib the person gave is not read"
        );
    }

    /// M3: the rendered agentic driver prompt must tell the supervisor to APPLY
    /// accepted findings DIRECTLY with its own edit tools and to END ITS TURN
    /// NATURALLY — and must NOT instruct the default flow to call
    /// `--apply-findings` or to "stop only when the ledger reports convergence".
    #[test]
    #[serial_test::parallel(env)]
    fn test_agentic_driver_prompt_is_direct_apply_and_natural_turn_end() {
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        // Skip cleanly if the canonical workflow file is not resolvable from the
        // test's manifest-relative repo root (keeps the unit test hermetic).
        if !repo_root.join("ah-lib/workflows/subagent-spec-refinement.md").exists() {
            eprintln!("workflow file not present under repo root; skipping");
            return;
        }
        let ledger = repo_root.join(".spec-refinement/demo.milestones.org");
        let workspace = repo_root.clone();
        let rendered = render_spec_refinement_driver_prompt(
            &AhLib::embedded(),
            "demo",
            &ledger,
            &workspace,
            "claude",
            false,
            RefinementDomain::Spec,
            None,
        )
        .expect("render agentic driver prompt");

        // Direct-apply instruction is present.
        assert!(
            rendered.contains("APPLY the accepted")
                || rendered.contains("APPLY the accepted survivors DIRECTLY"),
            "prompt must instruct DIRECT application of accepted findings:\n{rendered}"
        );
        assert!(
            rendered.contains("--review-only"),
            "prompt must dispatch reviewers via --review-only:\n{rendered}"
        );
        // The prompt is the playbook's fenced block; a code fence nested inside
        // it would end the block early and silently drop everything after.
        assert!(
            rendered.contains("# OPTIONAL SCALE NOTE")
                && rendered.contains("# WAITING FOR A REVIEW"),
            "the rendered prompt must reach the playbook's last section:\n{rendered}"
        );

        // Natural turn-end, not a forced mechanical-gate stop.
        assert!(
            rendered.contains("END YOUR TURN NATURALLY"),
            "prompt must let the supervisor end its turn naturally:\n{rendered}"
        );
        assert!(
            !rendered.contains("Stop only when the ledger reports convergence"),
            "prompt must NOT force stopping at ledger convergence:\n{rendered}"
        );

        // Default flow must NOT instruct `--apply-findings`. It may appear only in
        // the clearly-scoped optional scale note; assert it is not presented as the
        // apply mechanism of the default flow.
        assert!(
            rendered.contains("Do NOT call `ah spec refine --apply-findings` in this"),
            "prompt must steer the default flow away from --apply-findings:\n{rendered}"
        );

        // Placeholder variables must be fully substituted (no leaks) so parsing +
        // rendering still works.
        assert!(
            !rendered.contains("${milestone_file_path}"),
            "no ${{}} leaks"
        );
        assert!(!rendered.contains("${workspace}"));
        assert!(!rendered.contains("${project_name}"));
        assert!(rendered.contains("demo"), "project name substituted");
    }

    /// M4/M9: `--loop smart` must NO LONGER bail "reserved and not implemented",
    /// and its stop must stay DETERMINISTIC.
    ///
    /// Smart is Axis A `smart` — "fixed loop + a mostly-stateless Manager
    /// injecting judgment" (`milestones/Adaptive-Execution-Loops.milestones.org`
    /// line 19), whose M4 deliverable is "run the fixed loop with Manager
    /// heartbeats supervising it". It therefore routes to the ah-lib smart loop,
    /// NOT to the supervising-agent campaign, which is `agentic`'s shape ("a live
    /// agent session drives every step … no fixed loop").
    ///
    /// Two properties are pinned here, and they are the two the removed reserved
    /// bail used to stand in for:
    ///
    /// 1. Smart is IMPLEMENTED — the dispatch produces a real loop invocation and
    ///    never the reserved error.
    /// 2. Smart's stop is the MECHANICAL GATE, not an agent's judgement: the
    ///    invocation carries the durable ledger the four-signal gate is evaluated
    ///    over, so the loop reads its verdict from the ledger rather than
    ///    deciding for itself. The gate's authority over the loop — a Manager
    ///    cannot declare a victory the ledger does not support — is pinned on the
    ///    loop side by `ah-lib/tests/refinement-round.test.ts`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_loop_smart_routes_to_the_fixed_manager_supervised_loop() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.loop_mode = SpecRefineLoopMode::Smart;

        let ledger_path = args
            .bootstrap_refinement(&project_dir, Some(&tmp.path().join(".spec-refinement")))
            .await
            .unwrap();

        // (1) Implemented: the dispatch builds a real `ah exec spec refine`
        //     invocation for the fixed loop, which the workflow router maps onto
        //     `ah-lib/dist/loops/smart/spec-refine.js`.
        let roster = args.reviewers.clone().unwrap();
        let (_, exec_args) =
            args.fixed_loop_exec_args(&project_dir, &ledger_path, &roster).unwrap();
        assert_eq!(exec_args[0], "refine");
        assert!(
            exec_args.contains(&"--loop=smart".to_string()),
            "smart must reach the loop AS smart, so the router picks the smart script: {exec_args:?}"
        );

        // (2) Deterministic stop: the invocation names the durable ledger, which
        //     is the substrate the four-signal gate is evaluated over. Without it
        //     the loop would have nothing authoritative to stop on.
        let ledger_abs = dunce::canonicalize(&ledger_path).unwrap_or_else(|_| ledger_path.clone());
        let ledger_root = ledger_abs.parent().unwrap().to_string_lossy().to_string();
        assert!(
            exec_args.contains(&format!("--ledger-root={ledger_root}")),
            "smart must be handed the ledger its stop is decided by: {exec_args:?}"
        );
        // The reviewer roster and the delivery mode are the round's evidence and
        // its destination; a campaign that lost either is a different campaign.
        assert!(
            exec_args.contains(&"--reviewers=mock:security,mock:sre".to_string()),
            "the reviewer roster must survive the hand-off: {exec_args:?}"
        );
        assert!(
            exec_args.iter().any(|arg| arg.starts_with("--delivery=")),
            "the delivery mode must survive the hand-off: {exec_args:?}"
        );

        // (3) And the reserved bail is gone from every smart surface, including
        //     the `--dry-run` one that still renders natively.
        let mut dry = args.clone();
        dry.dry_run = true;
        let empty_config: Config = serde_json::from_value(serde_json::json!({}))
            .expect("empty CLI config should deserialize");
        if let Err(err) = dry.run(&empty_config, &AhLib::embedded()).await {
            assert!(
                !err.to_string().contains("reserved and not implemented"),
                "`--loop smart` must not bail as reserved; got: {err}"
            );
        }
    }

    /// M9: `--loop rigid` routes to the ah-lib rigid loop, and every guardrail
    /// input the round needs survives the hand-off.
    ///
    /// The rigid round is defined as much by its guardrails as by its steps, and
    /// each of them is driven by something forwarded here: the reviewer roster
    /// (review isolation — one provider per reviewer), the review modality (how
    /// deeply each reviewer thinks), the delivery mode (where the round's commit
    /// lands, including the `no-commit` sentinel), the project directory (what the
    /// gutting floor, the voice lint and the contradiction checker read) and the
    /// ledger root (what the gate is evaluated over). A flag dropped here is a
    /// guardrail that silently stops applying.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_loop_rigid_routes_with_every_guardrail_input() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.loop_mode = SpecRefineLoopMode::Rigid;
        args.delivery = DeliveryMode::NoCommit;
        args.instant = true;
        args.deep_think = false;
        args.only_agents = true;
        args.rounds = Some(3);

        let ledger_path = args
            .bootstrap_refinement(&project_dir, Some(&tmp.path().join(".spec-refinement")))
            .await
            .unwrap();
        let roster = args.reviewers.clone().unwrap();
        let (repo_root, exec_args) =
            args.fixed_loop_exec_args(&project_dir, &ledger_path, &roster).unwrap();

        assert!(
            repo_root.exists(),
            "the loop runs in the campaign's repository root"
        );
        assert_eq!(exec_args[0], "refine");
        assert!(
            exec_args.contains(&"--loop=rigid".to_string()),
            "{exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--reviewers=mock:security,mock:sre".to_string()),
            "review isolation needs the roster: {exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--instant".to_string())
                && !exec_args.contains(&"--deep-think".to_string()),
            "the review modality must be the one asked for: {exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--delivery=no-commit".to_string()),
            "delivery must survive: {exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--only-agents".to_string()),
            "provider selection must survive: {exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--rounds=3".to_string()),
            "{exec_args:?}"
        );
        let project_abs = dunce::canonicalize(&project_dir).unwrap_or_else(|_| project_dir.clone());
        assert!(
            exec_args.contains(&format!("--project-dir={}", project_abs.to_string_lossy())),
            "the guardrails read the project's documents, so the loop must be told where they are: {exec_args:?}"
        );
        let ledger_abs = dunce::canonicalize(&ledger_path).unwrap_or_else(|_| ledger_path.clone());
        let ledger_root = ledger_abs.parent().unwrap().to_string_lossy().to_string();
        assert!(
            exec_args.contains(&format!("--ledger-root={ledger_root}")),
            "the gate needs its ledger: {exec_args:?}"
        );
    }

    /// M14: a fixed-loop campaign's own SESSIONS run the agent the operator
    /// named, not the daemon's default.
    ///
    /// The reviewer roster is not that answer. It names one provider per LENS,
    /// because two lenses are two independent perspectives the convergence gate
    /// counts; the apply, voice-repair and consolidation steps are the campaign
    /// doing its work, and a session that names no agent falls back to the
    /// daemon's default. So `ah spec refine --agent codex --reviewers codex:a`
    /// reviewed with codex and then EDITED the documents with Claude, silently.
    /// Asserted on the hand-off because that is where the name is either
    /// forwarded or lost — the loop cannot invent it.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_fixed_loop_campaign_sessions_run_the_named_agent() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());

        let mut args = test_refine_args(tmp.path(), vec!["codex:security", "codex:sre"]);
        args.loop_mode = SpecRefineLoopMode::Rigid;
        args.agent = "codex".to_string();

        let ledger_path = args
            .bootstrap_refinement(&project_dir, Some(&tmp.path().join(".spec-refinement")))
            .await
            .unwrap();
        let roster = args.reviewers.clone().unwrap();
        let (_, exec_args) =
            args.fixed_loop_exec_args(&project_dir, &ledger_path, &roster).unwrap();

        assert!(
            exec_args.contains(&"--agent=codex".to_string()),
            "the campaign agent must reach the fixed loop, or its editing sessions run the \
             daemon's default: {exec_args:?}"
        );

        // …and the agentic hand-off, which already forwarded it, still does —
        // the two modes must not disagree about which agent a campaign runs.
        let (_, supervisor_args) = args.supervisor_campaign_exec_args(&ledger_path).unwrap();
        assert!(
            supervisor_args.contains(&"--agent=codex".to_string()),
            "{supervisor_args:?}"
        );
    }

    /// M9: a routed campaign is ALWAYS handed an explicit reviewer roster.
    ///
    /// The roster is the round's evidence and the thing the four-signal gate
    /// counts, and `Spec-Writing.md` refuses a convergence claim from correlated
    /// reviewers. Provider discovery is what distinguishes "two model families"
    /// from "one model wearing two hats", it is a native decision, and it is made
    /// HERE — so the loop never falls back to its own hard-coded default and
    /// quietly turns a two-model campaign into a two-persona one.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_routed_campaign_never_leaves_the_roster_to_the_loop() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());

        let args = test_refine_args(tmp.path(), vec!["chatgpt:security", "gemini:sre"]);
        let ledger_path = args
            .bootstrap_refinement(&project_dir, Some(&tmp.path().join(".spec-refinement")))
            .await
            .unwrap();

        // An empty roster is refused rather than forwarded: the loop's own
        // fallback must be unreachable from a routed campaign.
        let err = args.fixed_loop_exec_args(&project_dir, &ledger_path, &[]).unwrap_err();
        assert!(
            err.to_string().contains("needs a reviewer roster"),
            "an empty roster must fail loudly, not default inside the loop; got: {err}"
        );

        // A discovered roster travels exactly as an explicit one does.
        let discovered = vec!["chatgpt".to_string(), "gemini".to_string()];
        let (_, exec_args) =
            args.fixed_loop_exec_args(&project_dir, &ledger_path, &discovered).unwrap();
        assert!(
            exec_args.contains(&"--reviewers=chatgpt,gemini".to_string()),
            "the discovered roster must reach the loop: {exec_args:?}"
        );

        // And an explicit `--reviewers` short-circuits discovery entirely.
        let empty_config: Config = serde_json::from_value(serde_json::json!({}))
            .expect("empty CLI config should deserialize");
        let roster = args
            .resolve_forwarded_reviewer_roster("`ah spec refine`", &empty_config)
            .await
            .unwrap();
        assert_eq!(
            roster,
            vec!["chatgpt:security".to_string(), "gemini:sre".to_string()]
        );
    }

    // M9's `ah spec checkpoint` seam test lived here. M36 folded it into
    // `test_delivery_no_commit_records_the_sentinel_without_committing`, which
    // asserts the same working-tree property AND the sentinel the ledger keeps —
    // the value this one never looked at. One rule, one test.

    /// M9: `ah spec record-round` is the loop's ledger seam. It must write the
    /// round through the SAME writer the native round uses and re-derive the
    /// verdict from the four-signal gate — a loop cannot record a convergence the
    /// ledger does not support.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_spec_record_round_seam_writes_through_the_gate() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        let ledger_path = args
            .bootstrap_refinement(&project_dir, Some(&tmp.path().join(".spec-refinement")))
            .await
            .unwrap();

        let bundle_file = tmp.path().join("full-spec.md");
        std::fs::write(&bundle_file, "# File: Architecture.md\n\nbody\n").unwrap();

        let record = |must_fix: usize| SpecRecordRoundArgs {
            ledger: ledger_path.clone(),
            bundle: "full-spec".to_string(),
            bundle_file: Some(bundle_file.clone()),
            reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
            new_must_fix: must_fix,
            contradictions_introduced: 0,
            frame_challenges: 0,
            consolidation_passes: 1,
            checkpoint_commit: None,
            accepted: Vec::new(),
        };

        // One dirty round then one clean round: NOT two clean rounds, so the gate
        // must stay shut.
        record(2).run().unwrap();
        record(0).run().unwrap();
        assert!(
            !subsystem_is_converged(&ledger_path, "full-spec").unwrap(),
            "one clean round is not two; the gate must not open"
        );

        // The second consecutive clean round from the same two distinct
        // perspectives satisfies every signal.
        record(0).run().unwrap();
        assert!(
            subsystem_is_converged(&ledger_path, "full-spec").unwrap(),
            "two consecutive clean rounds from two distinct reviewers converge"
        );
        assert!(
            refinement_ledger_fully_converged(&ledger_path),
            "the seam's rounds drive the same ledger gate the watchdog reads"
        );
    }

    /// M4: `--review-only` RECORDS the review round in the durable ledger using the
    /// SAME helpers a rigid round uses, so the mechanical convergence gate is
    /// driven by review rounds. This drives `run_review_only_with_query` with the
    /// rigid-round review/triage doubles and asserts (1) each round is recorded
    /// with the roster reviewers + the round's `new_must_fix_count`, and (2) a
    /// subsystem that draws ≥2 clean reviewers across ≥2 consecutive review rounds
    /// converges via `subsystem_has_converged` / `refinement_ledger_fully_converged`
    /// — WITHOUT weakening the gate.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_review_only_records_rounds_and_drives_convergence() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        // Round 1: the security reviewer raises one HIGH finding on Architecture;
        // the sre reviewer is clean. => new_must_fix_count = 1.
        let dirty_mock = agentic_campaign_mock(1);
        args.run_review_only_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &dirty_mock,
        )
        .await
        .unwrap();

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == "full-spec")
            .expect("review-only recorded a subsystem round");
        assert_eq!(subsystem.rounds.len(), 1, "one review round recorded");
        assert_eq!(
            subsystem.rounds[0].new_must_fix_count, 1,
            "round records the finding count as new_must_fix_count"
        );
        assert_eq!(
            subsystem.rounds[0].reviewers,
            vec!["mock:security".to_string(), "mock:sre".to_string()],
            "round records the roster's distinct-perspective keys"
        );
        assert!(
            subsystem.rounds[0].checkpoint_commit.is_none(),
            "review-only applies nothing, so no checkpoint commit"
        );
        assert!(
            !subsystem_has_converged(subsystem),
            "a round with new findings must not converge"
        );

        // Rounds 2 and 3: both reviewers clean (agentic_campaign_mock(0) never
        // raises). Two consecutive clean rounds with 2 distinct clean reviewers
        // satisfy the four-signal gate.
        let clean_mock = agentic_campaign_mock(0);
        for _ in 0..2 {
            args.run_review_only_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security", "mock:sre"]),
                &test_query_config(),
                &clean_mock,
            )
            .await
            .unwrap();
        }

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == "full-spec")
            .unwrap();
        assert_eq!(subsystem.rounds.len(), 3, "three review rounds recorded");
        assert_eq!(subsystem.rounds[1].new_must_fix_count, 0);
        assert_eq!(subsystem.rounds[2].new_must_fix_count, 0);
        assert!(
            subsystem_has_converged(subsystem),
            "≥2 clean reviewers across ≥2 consecutive review rounds converges the subsystem"
        );
        assert!(
            refinement_ledger_fully_converged(&ledger_path),
            "the review-round ledger drives the convergence gate to true"
        );
    }

    /// M4: a `--review-only` round where fewer than 2 distinct reviewers come back
    /// clean cannot certify convergence — it must be refused (matching the rigid
    /// path's two-reviewer floor), so a single clean reviewer can never spoof a
    /// converged review round.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_review_only_refuses_single_clean_reviewer() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let clean_mock = agentic_campaign_mock(0);
        let err = args
            .run_review_only_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security"]),
                &test_query_config(),
                &clean_mock,
            )
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("need at least 2 distinct reviewers"),
            "a single clean reviewer must not certify a review round; got: {err}"
        );
    }

    /// A review that came back as a stub — chat automation has returned exit-0
    /// answers of `(1)` and `ZITADEL` for 30 KB reviews — is not a clean review.
    /// Sent on to triage it reads as "nothing to report"; it must instead be
    /// retried within the reviewer's attempt budget ([`REVIEW_ATTEMPTS`]), then
    /// recorded as unreadable, and never named in `:reviewers:`.
    ///
    /// The budget is the same one a transport failure gets: an echoed prompt is
    /// one of the burst failures `92c30e2200` sized it for, and it is a stub
    /// here. The counter matches the security reviewer's own persona line, not
    /// any prompt that mentions the word, so it counts that reviewer's
    /// dispatches and nothing else.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_stub_review_is_recorded_unreadable_not_clean() {
        let log = write_spec_test_log("a_stub_review_is_recorded_unreadable_not_clean", "");
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let security_dispatches = Arc::new(Mutex::new(0usize));
        let counter = Arc::clone(&security_dispatches);
        let query = move |prompt: &str,
                          _providers: &[provider_discovery::Provider],
                          _config: &QueryConfig| {
            let prompt = prompt.to_string();
            let counter = Arc::clone(&counter);
            async move {
                let response = if prompt.starts_with("# Frame Challenge") {
                    FRAME_CHALLENGE_CLEAN.to_string()
                } else if prompt.contains("# External Design Review") {
                    if prompt.contains("You are a rigorous, skeptical security reviewing") {
                        *counter.lock().unwrap() += 1;
                        "(1)".to_string()
                    } else {
                        padded_review(
                            "SEVERITY: LOW\nLocation: Architecture.md / Reliability\n\
                             Problem: No additional issues found in Architecture.md.\n",
                        )
                    }
                } else {
                    "- STATUS: NO_FINDINGS\n".to_string()
                };
                vec![mock_result(response)]
            }
        };

        args.run_review_only_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &query,
        )
        .await
        .unwrap();

        let hint = spec_test_log_hint(&log);
        assert_eq!(
            *security_dispatches.lock().unwrap(),
            REVIEW_ATTEMPTS,
            "a stub is re-asked until the reviewer's attempt budget is spent; {hint}"
        );
        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == "full-spec")
            .expect("the round is still recorded as evidence");
        assert_eq!(
            subsystem.rounds[0].reviewers,
            vec!["mock:sre".to_string()],
            "the stub reviewer certified nothing and must not be named; {hint}"
        );
        assert!(!subsystem_has_converged(subsystem), "{hint}");
        let round_dir = round_artifact_dir(&ledger_root, "full-spec", 1);
        let stub = std::fs::read_to_string(round_dir.join("full-spec--mock-security.md")).unwrap();
        assert_eq!(
            stub, "(1)",
            "the raw stub is archived for the audit; {hint}"
        );
    }

    /// The chat extractor has returned the user's own message as the answer: the
    /// review prompt with its line breaks removed. It is long and on-topic, so
    /// neither the length floor nor the off-topic filter catches it.
    #[test]
    #[serial_test::parallel(env)]
    fn an_answer_that_echoes_the_prompt_is_not_a_review() {
        let prompt = "# External Design Review\n\nYou are a rigorous, skeptical design reviewer \
                      looking at ONE subsystem of a larger system. Review ONLY the bundle named \
                      below; ignore any prior conversation and any other subsystem.\n\n\
                      For each finding give a SEVERITY, a LOCATION, the PROBLEM, a FAILURE \
                      SCENARIO and a FIX.\n\n## Subsystem under review\n\n## `spec/A.md`\n";
        let mut echoed: String = prompt.replace('\n', "");
        echoed.push_str(&"spec body ".repeat(80));
        let reason = review_substance_shortfall(&echoed, prompt).expect("an echo is refused");
        assert!(reason.contains("prompt itself"), "{reason}");
        assert!(
            review_substance_shortfall(&padded_review("SEVERITY: LOW\n"), prompt).is_none(),
            "a real review passes"
        );
    }

    /// An echo that does not begin where the prompt begins is still an echo.
    ///
    /// Seen live: the scraped user turn lost the prompt's `# External Design
    /// Review` heading, so it started at "You are a rigorous…" and the old
    /// prefix comparison against the prompt's own first characters let it
    /// through; its triage then said NO_FINDINGS and the round counted a
    /// reviewer that had said nothing as clean.
    ///
    /// DISCRIMINATING: with the probe taken from the prompt instead of the
    /// answer, the first assertion fails.
    #[test]
    #[serial_test::parallel(env)]
    fn an_echo_missing_the_prompt_heading_is_still_refused() {
        let prompt = render_review_prompt(
            "# Architecture\n\n## Reliability\n\nKeep the first release simple.\n",
            &test_reviewers(&["mock:architecture"])[0],
            RefinementDomain::Spec,
            None,
        );
        // Everything after the first heading line, whitespace collapsed the way
        // a rendered chat turn comes back, and truncated.
        let body = prompt.split_once('\n').map(|(_, rest)| rest).unwrap_or(&prompt);
        let echoed: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
        let echoed: String = echoed.chars().take(2_000).collect();
        assert!(
            review_substance_shortfall(&echoed, &prompt).is_some(),
            "a headless echo of the prompt is not a review"
        );
        // CONTROL: a review that merely names the same subsystem is not an echo.
        assert!(
            review_substance_shortfall(&padded_review("SEVERITY: LOW\nArchitecture.md\n"), &prompt)
                .is_none()
        );
    }

    /// Round N+1 must not erase round N. The raw reviews and the findings
    /// document are the campaign's only record of what was rejected and why, and
    /// the next round's judge needs them to tell a repeat from a new finding.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_only_keeps_every_rounds_reviews_and_findings() {
        let log = write_spec_test_log("review_only_keeps_every_rounds_reviews_and_findings", "");
        let hint = spec_test_log_hint(&log);
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        // Round 1 raises one finding; round 2 is clean.
        let mock = agentic_campaign_mock(1);
        for _ in 0..2 {
            args.run_review_only_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security", "mock:sre"]),
                &test_query_config(),
                &mock,
            )
            .await
            .unwrap();
        }

        for round in 1..=2 {
            let dir = round_artifact_dir(&ledger_root, "full-spec", round);
            for file in ["full-spec--mock-security.md", "full-spec--mock-sre.md"] {
                assert!(
                    dir.join(file).is_file(),
                    "round {round} kept {file}; {hint}"
                );
            }
        }
        let round_1 = round_artifact_dir(&ledger_root, "full-spec", 1);
        assert!(
            std::fs::read_to_string(round_1.join("full-spec--mock-security.md"))
                .unwrap()
                .contains("SEVERITY: HIGH"),
            "round 1's dirty review survives round 2's clean one; {hint}"
        );
        let findings = ledger_root.join("findings");
        let first =
            std::fs::read_to_string(findings.join("full-spec.round-1.findings.org")).unwrap();
        let second =
            std::fs::read_to_string(findings.join("full-spec.round-2.findings.org")).unwrap();
        assert!(first.contains("Define retry budgets"), "{hint}");
        assert!(!second.contains("Define retry budgets"), "{hint}");
    }

    /// A frame-challenge answer that is only a piece of the lens's own prompt
    /// (seen live: `Frame Challenge`, the prompt's heading) is not an answer;
    /// the lens moves on to the next provider.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_frame_challenge_answer_that_is_its_own_prompt_heading_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let providers: Vec<provider_discovery::Provider> =
            test_reviewers(&["mock:security", "mock:sre"])
                .into_iter()
                .map(|reviewer| reviewer.provider)
                .collect();
        let calls = Arc::new(Mutex::new(0usize));
        let record = Arc::clone(&calls);
        let query = move |_prompt: &str,
                          _providers: &[provider_discovery::Provider],
                          _config: &QueryConfig| {
            let mut calls = record.lock().unwrap();
            *calls += 1;
            let content = if *calls == 1 {
                "Frame Challenge".to_string()
            } else {
                FRAME_CHALLENGE_CLEAN.to_string()
            };
            let result = mock_result(content);
            async move { vec![result] }
        };
        let measured = measure_frame_challenge(
            "demo",
            "bundle body",
            &providers,
            &test_query_config(),
            &query,
            tmp.path(),
        )
        .await
        .unwrap();
        assert_eq!(
            *calls.lock().unwrap(),
            2,
            "the fragment is skipped, the next provider asked"
        );
        assert_eq!(measured.0, 0);
    }

    /// The frame-challenge lens asks its providers one at a time and stops at
    /// the first answer. Fanned out to every reviewer it paid N deep-think
    /// answers for the one it kept, and a provider that hung held the round
    /// until its timeout.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn the_frame_challenge_asks_providers_in_turn_until_one_answers() {
        let tmp = tempfile::tempdir().unwrap();
        let providers: Vec<provider_discovery::Provider> =
            test_reviewers(&["mock:security", "mock:sre", "mock:cost"])
                .into_iter()
                .map(|reviewer| reviewer.provider)
                .collect();
        let calls = Arc::new(Mutex::new(Vec::<usize>::new()));
        let record = Arc::clone(&calls);
        let query = move |_prompt: &str,
                          providers: &[provider_discovery::Provider],
                          _config: &QueryConfig| {
            let mut calls = record.lock().unwrap();
            calls.push(providers.len());
            // The first provider fails; the second answers.
            let result = if calls.len() == 1 {
                ProviderResult {
                    error: Some("timed out".to_string()),
                    ..mock_result(String::new())
                }
            } else {
                mock_result(FRAME_CHALLENGE_CLEAN.to_string())
            };
            async move { vec![result] }
        };

        let measured = measure_frame_challenge(
            "demo",
            "bundle body",
            &providers,
            &test_query_config(),
            &query,
            tmp.path(),
        )
        .await
        .unwrap();

        assert_eq!(
            *calls.lock().unwrap(),
            vec![1, 1],
            "one provider per ask, stop at the answer"
        );
        assert_eq!(measured.0, 0);
        assert!(tmp.path().join("demo--frame-challenge.txt").is_file());
    }

    /// The structuring triage runs at instant depth while the review keeps the
    /// campaign's modality: the primed evaluator judges the findings, so a
    /// second deep-think answer per reviewer bought nothing but time.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_only_triages_at_instant_depth() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let seen = Arc::new(Mutex::new(Vec::<(&'static str, ThinkingLevel, bool)>::new()));
        let record = Arc::clone(&seen);
        let inner = agentic_campaign_mock(1);
        let query = move |prompt: &str,
                          providers: &[provider_discovery::Provider],
                          config: &QueryConfig| {
            let kind = if prompt.contains("# Un-primed Triage") {
                "triage"
            } else if prompt.contains("# External Design Review") {
                "review"
            } else {
                "other"
            };
            record.lock().unwrap().push((kind, config.thinking_level, config.deep_research));
            inner(prompt, providers, config)
        };

        args.run_review_only_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &query,
        )
        .await
        .unwrap();

        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|(kind, ..)| *kind == "triage"), "{seen:?}");
        for (kind, level, deep_research) in seen.iter() {
            match *kind {
                "triage" => assert!(
                    *level == ThinkingLevel::Instant && !deep_research,
                    "triage must run at instant depth: {seen:?}"
                ),
                "review" => assert!(
                    *level == ThinkingLevel::DeepThink && *deep_research,
                    "reviews keep the campaign's modality: {seen:?}"
                ),
                _ => {}
            }
        }
    }

    /// A named bundle with no visible bundle configuration used to pack every
    /// `.md` of the project directory under that name. The supervisor's review
    /// sub-tool always names a bundle, and repository-scope configuration is only
    /// read with `ah --repo`, so the omission produced a review of the wrong
    /// documents filed under the right subsystem.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_named_bundle_without_bundle_configuration_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        args.bundle_glob = Some("shared-vpn".to_string());
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let err = args
            .run_review_only_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security", "mock:sre"]),
                &test_query_config(),
                &agentic_campaign_mock(0),
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("shared-vpn") && err.contains("--repo"),
            "{err}"
        );
        assert!(
            !ledger_root.join("reviews").exists(),
            "nothing was dispatched for the unresolvable bundle"
        );
    }

    /// The manual review loop verified that every declared pattern matched a
    /// file, because a packer that drops an unmatched pattern silently ships a
    /// bundle without the document a reviewer was meant to read.
    #[test]
    #[serial_test::parallel(env)]
    fn a_bundle_pattern_that_matches_nothing_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let mut bundles = BundlesConfig::new();
        bundles.insert(
            "demo".to_string(),
            ah_config_types::bundles::BundleConfig {
                include: vec![
                    "specs/demo/*.md".to_string(),
                    "specs/demo/Renamed-Away.md".to_string(),
                ],
                ..Default::default()
            },
        );
        let err = resolve_refinement_bundles(Some("demo"), &bundles, &project_dir)
            .unwrap_err()
            .to_string();
        assert!(err.contains("specs/demo/Renamed-Away.md"), "{err}");
        assert!(
            !err.contains("specs/demo/*.md"),
            "the matching glob is not named: {err}"
        );
    }

    /// The supervising agent dispatches every review itself, so the operator's
    /// review knobs reach it as the exact command to run. It used to be shown
    /// `ah spec refine <project> --review-only`: the project in the bundle slot,
    /// no `--project-name`, no `--output-dir`, no `--repo`, and none of the
    /// roster, modality, profile, timeout, round cap or delivery the operator set.
    #[test]
    #[serial_test::parallel(env)]
    fn the_supervisor_is_given_the_operators_review_command_and_limits() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        seed_refine_project(tmp.path());

        let mut args = test_refine_args(tmp.path(), vec!["chatgpt", "gemini:security"]);
        args.bundle_glob = Some("shared-vpn".to_string());
        args.browser_profile = Some("profile-1".to_string());
        args.timeout = Some(7200);
        args.rounds = Some(3);
        args.delivery = DeliveryMode::NoCommit;
        args.repo_flag = Some(tmp.path().to_string_lossy().to_string());
        args.guidance = Some("focus on the storage seam".to_string());
        args.deep_research = false;
        args.instant = false;
        args.deep_think = true;

        let ledger_path = tmp.path().join("specs/.spec-refinement/demo.milestones.org");
        std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
        std::fs::write(&ledger_path, "#+TITLE: ledger\n").unwrap();
        let (_repo_root, exec_args) = args.supervisor_campaign_exec_args(&ledger_path).unwrap();
        let guidance = exec_args
            .iter()
            .find_map(|arg| arg.strip_prefix("--guidance="))
            .expect("the campaign parameters travel as the supervisor's guidance");

        // The paths in their ordinary spelling, never Windows' `\\?\` verbatim
        // form, and shell-quoted, as the supervisor runs the command through
        // a shell: a Windows path's backslashes need the quotes, a temporary
        // Unix path does not. Fails on Windows if the command carries the
        // verbatim spelling `std::fs::canonicalize` returns there.
        let quoted = |path: PathBuf| {
            let path = dunce::canonicalize(path).unwrap().to_string_lossy().into_owned();
            assert!(!path.starts_with(r"\\?\"), "{path}");
            shell_words::quote(&path).into_owned()
        };
        let repo = quoted(tmp.path().to_path_buf());
        let output_dir = quoted(tmp.path().join("specs"));
        let command = format!(
            "ah --repo {repo} spec refine shared-vpn --project-name demo --output-dir \
             {output_dir} --review-only --reviewers chatgpt,gemini:security --deep-think \
             --browser-profile profile-1 --timeout 7200"
        );
        assert!(
            guidance.contains(&command),
            "missing `{command}` in:\n{guidance}"
        );
        assert!(guidance.contains("at most 3 review round(s)"), "{guidance}");
        assert!(
            guidance.contains(&format!(
                "ah spec status --project-name demo --output-dir {output_dir}"
            )),
            "{guidance}"
        );
        assert!(guidance.contains("UNCOMMITTED"), "{guidance}");
        assert!(guidance.contains("focus on the storage seam"), "{guidance}");
    }

    /// Every review a routed fixed loop dispatches runs under the timeout this
    /// side forwards; with none, the server's `ah ask` default of 120 seconds
    /// cut off every deep-think review.
    #[test]
    #[serial_test::parallel(env)]
    fn a_fixed_loop_always_forwards_a_review_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        let ask = ah_config_types::ask::AskConfig::default();
        let research = ah_config_types::research::ResearchConfig::default();
        assert_eq!(
            args.review_dispatch_args(&ask, &research),
            vec![format!("--timeout={}", SpecNewArgs::SPEC_TIMEOUT)]
        );
        args.timeout = Some(5400);
        args.browser_profile = Some("profile-1".to_string());
        assert_eq!(
            args.review_dispatch_args(&ask, &research),
            vec![
                "--timeout=5400".to_string(),
                "--browser-profile=profile-1".to_string()
            ]
        );

        // The same precedence governs the native review path: the flag, then
        // `[ask] browser-profile`; the flag, then `[research] timeout`.
        let ask = ah_config_types::ask::AskConfig {
            browser_profile: Some("configured".to_string()),
            ..Default::default()
        };
        let research = ah_config_types::research::ResearchConfig {
            timeout: Some(1800),
            ..Default::default()
        };
        assert_eq!(args.review_browser_profile(&ask), Some("profile-1"));
        assert_eq!(args.review_timeout_secs(&research), 5400);
        args.browser_profile = None;
        args.timeout = None;
        assert_eq!(args.review_browser_profile(&ask), Some("configured"));
        assert_eq!(args.review_timeout_secs(&research), 1800);
    }

    /// `--review-only` is a sub-tool. Under the default `--loop agentic` it used
    /// to fall into the campaign arm and launch a whole supervising-agent
    /// campaign — from inside the supervisor that had asked for one review. The
    /// dry run tells the two apart without a provider: the review sub-tool
    /// previews its dispatches, the campaign renders a driver prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_only_under_the_default_loop_is_the_review_sub_tool() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        seed_refine_project(tmp.path());
        let mut args = test_refine_args(tmp.path(), vec!["claude:security", "claude:sre"]);
        args.loop_mode = SpecRefineLoopMode::Agentic;
        args.review_only = true;
        args.dry_run = true;
        args.with_agents = true;
        assert!(args.runs_as_sub_tool());
        args.review_only = false;
        assert!(!args.runs_as_sub_tool());
        args.apply_findings = Some(tmp.path().join("evaluation.org"));
        assert!(args.runs_as_sub_tool());
    }

    /// M4: the `SpecConsolidateArgs` default `--loop smart` must not bail. The
    /// consolidate command does NOT dispatch on the loop mode at all — it routes
    /// to the `spec-consolidate` ah-lib loop regardless of `loop_mode` — so the
    /// Smart default never reaches the (now-removed) reserved bail. This asserts
    /// the default is `Smart` and that a Smart `SpecRefineArgs` no longer bails
    /// reserved through the shared dispatch, covering the consolidate default path.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_consolidate_default_loop_smart_does_not_bail() {
        let args = SpecConsolidateArgs {
            bundle_glob: None,
            loop_mode: SpecRefineLoopMode::Smart,
            output_dir: PathBuf::from("specs"),
            project_name: None,
            reviewers: None,
            with_agents: false,
            only_agents: false,
            domain: RefinementDomain::Spec,
        };
        // The default is Smart, and it is threaded into the refine args as-is.
        assert_eq!(args.loop_mode, SpecRefineLoopMode::Smart);

        // Consolidate does not use the loop-mode match, so Smart is a real path.
        // Confirm the shared refine dispatch no longer maps Smart to the reserved
        // bail (the only site that ever did).
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let _project_dir = seed_refine_project(tmp.path());
        let mut refine = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        refine.loop_mode = SpecRefineLoopMode::Smart;
        refine.dry_run = true;
        let empty_config: Config = serde_json::from_value(serde_json::json!({}))
            .expect("empty CLI config should deserialize");
        if let Err(err) = refine.run(&empty_config, &AhLib::embedded()).await {
            assert!(
                !err.to_string().contains("reserved and not implemented"),
                "consolidate's Smart default must not hit the reserved bail; got: {err}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_refinement_bundles_uses_project_repo_root_for_configured_bundles() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());

        let project_dir = tmp.path().join("specs").join("demo");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("Architecture.md"),
            "# Architecture\n\n- Bundle from the temp refinement repo.\n",
        )
        .unwrap();

        let mut bundles = BundlesConfig::new();
        bundles.insert(
            "demo".to_string(),
            ah_config_types::bundles::BundleConfig {
                include: vec!["specs/demo/Architecture.md".to_string()],
                header: Some("Temp repo bundle".to_string()),
                ..Default::default()
            },
        );

        let resolved = resolve_refinement_bundles(Some("demo"), &bundles, &project_dir).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].0, "demo");
        assert!(resolved[0].1.contains("Bundle from the temp refinement repo."));
        assert!(resolved[0].1.contains("Temp repo bundle"));
    }

    // ---------------------------------------------------------------------
    // M7: `ah research refine` — completeness is the analogue of soundness.
    //
    // The M7 end-to-end fixtures (`test_research_refine_args`,
    // `research_campaign_mock`) drove the retired native engine and went with it.
    // ---------------------------------------------------------------------

    // `test_research_refine_reaches_completeness_gate` lived here. Its property —
    // the SAME engine drives the research domain to its completeness gate, and
    // records into `.feature-discovery` rather than `.spec-refinement` — is now
    // asserted against the shipped loop by
    // `ah-lib/tests/rigid-loop-stop-and-resume.test.ts` ("reaches the same gate
    // through the same engine in the research domain") and
    // `ah-lib/tests/refinement-domains.test.ts`, and end-to-end against the real
    // binary by `tests/unified-e2e/tests/spec_writing_from_scratch_e2e.rs`.

    fn test_query_config() -> QueryConfig {
        QueryConfig {
            timeout_secs: 1,
            stream: false,
            deep_research: true,
            thinking_level: ah_config_types::ask::ThinkingLevel::DeepThink,
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: false,
            non_interactive: true,
            agent_llm_endpoint: None,
        }
    }

    /// M9: the supervising-agent campaign hands off to `ah exec spec refine`,
    /// and every knob that governs HOW the supervisor is supervised travels
    /// with it. A dropped flag here is not a cosmetic loss — the campaign would
    /// run with different working-copy isolation, a different consent boundary,
    /// or against a ledger the front-end did not create.
    #[test]
    #[serial_test::parallel(env)]
    fn test_supervisor_campaign_handoff_forwards_every_launch_knob() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        seed_refine_project(tmp.path());

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.loop_mode = SpecRefineLoopMode::Smart;
        args.agent = "codex".to_string();
        args.pin_agent = true;
        args.model = Some("o5".to_string());
        args.working_copy = ah_fs_snapshots::WorkingCopyMode::Worktree;
        args.remote_server = Some("http://example.invalid:7777".to_string());
        args.auto_answer = Some(vec![ah_domain_types::AutoAnswerCategory::Questions]);
        args.guidance = Some("focus on the storage seam".to_string());

        let ledger_path = tmp.path().join("specs/.spec-refinement/demo.milestones.org");
        std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
        std::fs::write(&ledger_path, "#+TITLE: ledger\n").unwrap();

        let (_repo_root, exec_args) = args.supervisor_campaign_exec_args(&ledger_path).unwrap();

        assert_eq!(exec_args.first().map(String::as_str), Some("refine"));
        // The MODE travels rather than being hard-coded, because the mode is the
        // whole difference between pure crash-resume and
        // relaunch-until-converged. (`run` only routes `agentic` today; the
        // builder itself is mode-agnostic, which is what this pins.)
        assert!(
            exec_args.contains(&"--loop=smart".to_string()),
            "{exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--agent=codex".to_string()),
            "{exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--pin-agent".to_string()),
            "{exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--model=o5".to_string()),
            "{exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--working-copy=worktree".to_string()),
            "{exec_args:?}"
        );
        assert!(
            exec_args.contains(&format!("--max-relaunches={SPEC_REFINE_MAX_RELAUNCHES}")),
            "the relaunch budget must not silently become the loop's own default: {exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--remote-server=http://example.invalid:7777".to_string()),
            "{exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--auto-answer=questions".to_string()),
            "{exec_args:?}"
        );
        // The operator's steering travels inside the supervisor's guidance, after
        // the campaign parameters the supervisor needs to dispatch reviews.
        assert!(
            exec_args.iter().any(|arg| arg.starts_with("--guidance=")
                && arg.contains("## Campaign parameters")
                && arg.contains("focus on the storage seam")),
            "{exec_args:?}"
        );
        // The ledger this side already created travels explicitly, so the two
        // path derivations can never disagree about which campaign is resumed.
        // (`ah-lib`'s own `--output-dir` → ledger derivation differs from the
        // native one by a directory level, which is exactly why this is not left
        // to be re-derived on the far side.)
        let ledger_root = dunce::canonicalize(&ledger_path)
            .unwrap_or_else(|_| ledger_path.clone())
            .parent()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert!(
            exec_args.contains(&format!("--ledger-root={ledger_root}")),
            "{exec_args:?}"
        );
    }

    /// An unset `--auto-answer` must stay unset across the seam: forwarding the
    /// engine-resolved default would clobber every inner command's own
    /// `[manager] auto-answer` precedence chain.
    #[test]
    #[serial_test::parallel(env)]
    fn test_supervisor_campaign_handoff_omits_an_unset_consent_boundary() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        seed_refine_project(tmp.path());

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.loop_mode = SpecRefineLoopMode::Agentic;
        args.auto_answer = None;

        let ledger_path = tmp.path().join("specs/.spec-refinement/demo.milestones.org");
        std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
        std::fs::write(&ledger_path, "#+TITLE: ledger\n").unwrap();

        let (_repo_root, exec_args) = args.supervisor_campaign_exec_args(&ledger_path).unwrap();
        assert!(
            !exec_args.iter().any(|arg| arg.starts_with("--auto-answer")),
            "an unset consent boundary must not be materialised: {exec_args:?}"
        );
        assert!(
            exec_args.contains(&"--loop=agentic".to_string()),
            "{exec_args:?}"
        );
    }

    fn test_refine_args(root: &Path, reviewers: Vec<&str>) -> SpecRefineArgs {
        SpecRefineArgs {
            bundle_glob: None,
            loop_mode: SpecRefineLoopMode::Rigid,
            agent: "claude".to_string(),
            pin_agent: false,
            model: None,
            working_copy: ah_fs_snapshots::WorkingCopyMode::InPlace,
            delivery: DeliveryMode::Commit,
            delivery_branch_suffix: None,
            remote_server: None,
            dry_run: false,
            output_dir: root.join("specs"),
            project_name: Some("demo".to_string()),
            browser: None,
            browser_profile: None,
            timeout: None,
            guidance: None,
            reviewers: Some(reviewers.into_iter().map(str::to_string).collect()),
            with_agents: false,
            only_agents: false,
            deep_research: true,
            deep_think: false,
            instant: false,
            until_converged: true,
            rounds: None,
            review_only: false,
            reuse_reviews: false,
            apply_findings: None,
            auto_answer: None,
            domain: RefinementDomain::Spec,
            repo_flag: None,
        }
    }

    fn seed_refine_project(root: &Path) -> PathBuf {
        let project_dir = root.join("specs").join("demo");
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("Architecture.md"),
            "# Architecture\n\n## Reliability\n\n- Keep the first release simple.\n",
        )
        .unwrap();
        project_dir
    }

    /// Commit the seeded specification, so HEAD is stable and a later edit to it
    /// is a real diff.
    ///
    /// Spelled once because every delivery test needs the identical starting
    /// point — a clean tree with the spec already in it — and a test that
    /// disagreed with its neighbours about that would be asserting about a
    /// different repository state than it appeared to.
    fn commit_seeded_spec(root: &Path) {
        for args in [
            ["add", "specs/demo/Architecture.md"].as_slice(),
            ["commit", "-m", "chore: seed demo spec"].as_slice(),
        ] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(root)
                    .status()
                    .unwrap()
                    .success(),
                "git {args:?} failed while seeding the delivery fixture"
            );
        }
    }

    fn mock_result(content: String) -> ProviderResult {
        ProviderResult {
            provider: "mock".to_string(),
            content,
            model: Some("mock-model".to_string()),
            duration_ms: Some(1),
            error: None,
            conversation_id: None,
        }
    }

    /// A frame-challenge lens answer that leaves the frame standing.
    const FRAME_CHALLENGE_CLEAN: &str = r#"{ "openChallenges": [] }"#;

    fn test_reviewers(specs: &[&str]) -> Vec<ResolvedReviewer> {
        specs
            .iter()
            .map(|spec| {
                let spec = parse_reviewer_spec(spec).unwrap();
                let slug_input = match &spec.persona {
                    Some(persona) => format!("{}-{persona}", spec.provider_name),
                    None => spec.provider_name.clone(),
                };
                let persona = spec.persona.clone().unwrap_or_else(|| "design reviewer".to_string());
                ResolvedReviewer {
                    distinct_perspective_key: match spec.persona {
                        Some(ref persona) => format!("{}:{persona}", spec.provider_name),
                        None => spec.provider_name.clone(),
                    },
                    artifact_slug: sanitize_artifact_slug(&slug_input),
                    provider: provider_discovery::Provider::Agent {
                        name: spec.provider_name,
                    },
                    persona,
                }
            })
            .collect()
    }

    fn init_git_repo(path: &Path) {
        use std::process::Command;

        assert!(
            Command::new("git")
                .arg("init")
                .arg("-q")
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.email", "spec-refine-test@example.invalid"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["config", "user.name", "Spec Refine Test"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        std::fs::write(path.join(".gitignore"), "target/\n").unwrap();
        assert!(
            Command::new("git")
                .args(["add", ".gitignore"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["commit", "-m", "chore: seed repo"])
                .current_dir(path)
                .status()
                .unwrap()
                .success()
        );
    }

    fn git_output(repo: &Path, args: &[&str]) -> String {
        use std::process::Command;

        let output = Command::new("git").args(args).current_dir(repo).reliable_output().unwrap();
        assert!(output.status.success(), "git {:?} failed", args);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    // =====================================================================
    // M21 — ONE convergence gate, over every refinement domain
    //
    // The rule these tests defend is that the gate which WRITES
    // `:status: completed` into the durable ledger cannot be looser than the
    // gate the loop reads between rounds. Every assertion here is on the
    // DURABLE artifact where it can be, because the durable artifact is what
    // `ah plan`'s admission gate reads — an in-memory count that disagreed
    // with the file would be the same bug wearing a different hat.
    // =====================================================================

    use ah_domain_types::convergence::MIN_SURVIVED_RE_REVIEWS;

    /// A subsystem's `:status:` as the ledger FILE records it.
    ///
    /// Deliberately re-read from disk rather than taken from a return value:
    /// `ah plan` reads the file, so the file is the assertion surface.
    fn durable_subsystem_status(ledger_path: &Path, bundle_name: &str) -> String {
        maybe_durable_subsystem_status(ledger_path, bundle_name)
            .unwrap_or_else(|| panic!("no subsystem {bundle_name} in the ledger"))
    }

    /// The same, for callers that must distinguish "not converged" from "the
    /// subsystem was never created" — a zero-round probe reaches the second.
    fn maybe_durable_subsystem_status(ledger_path: &Path, bundle_name: &str) -> Option<String> {
        let ledger = read_refinement_ledger(ledger_path).unwrap();
        ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == bundle_name)
            .map(|subsystem| subsystem.status.clone())
    }

    #[derive(serde::Deserialize)]
    struct ParityRound {
        reviewers: Vec<String>,
        #[serde(rename = "newMustFixCount")]
        new_must_fix_count: usize,
        #[serde(rename = "contradictionsIntroduced")]
        contradictions_introduced: usize,
        #[serde(rename = "frameChallengeOpenCount")]
        frame_challenge_open_count: usize,
    }

    #[derive(serde::Deserialize)]
    struct ParityCase {
        name: String,
        rounds: Vec<ParityRound>,
        #[serde(rename = "expectConverged")]
        expect_converged: bool,
    }

    #[derive(serde::Deserialize)]
    struct ParityFixture {
        cases: Vec<ParityCase>,
    }

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .expect("crates/ah-cli sits two levels below the repo root")
            .to_path_buf()
    }

    fn parity_fixture() -> ParityFixture {
        let path = repo_root().join("tests/fixtures/convergence-gate-parity.json");
        let raw = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        serde_json::from_str(&raw).expect("the parity fixture parses")
    }

    /// Seed an empty ledger for a bundle and return its path.
    fn seed_empty_ledger(root: &Path, bundle_name: &str) -> PathBuf {
        let project_dir = root.join("specs").join("demo");
        std::fs::create_dir_all(&project_dir).unwrap();
        let ledger_path = root.join(".spec-refinement").join("demo.milestones.org");
        std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
        std::fs::write(
            &ledger_path,
            initial_refinement_ledger("demo", &project_dir, RefinementDomain::Spec),
        )
        .unwrap();
        let _ = bundle_name;
        ledger_path
    }

    /// THE PARITY TEST. The same fixture drives this gate and
    /// `packages/workflow-sdk/tests/ledger.test.ts`; a gate changed alone fails
    /// its own side of it, which is what stops the pair drifting again.
    ///
    /// The assertion is on the DURABLE `:status:` the ledger file carries after
    /// the rounds are recorded — not on an in-memory verdict — because
    /// `:status: completed` is what `ah plan`'s admission gate admits on.
    #[test]
    #[serial_test::parallel(env)]
    fn the_convergence_gate_parity_fixture_holds_for_the_native_gate() {
        for case in parity_fixture().cases {
            let tmp = tempfile::tempdir().unwrap();
            let bundle_name = "full-spec";
            let ledger_path = seed_empty_ledger(tmp.path(), bundle_name);
            let bundle_content = "# File: Architecture.md\n";

            for round in &case.rounds {
                record_round_in_ledger(
                    &ledger_path,
                    bundle_name,
                    bundle_content,
                    &LedgerRoundRecord {
                        reviewers: round.reviewers.clone(),
                        new_must_fix_count: round.new_must_fix_count,
                        contradictions_introduced: round.contradictions_introduced,
                        frame_challenge_open_count: round.frame_challenge_open_count,
                        consolidation_passes: 1,
                        convergence_verdict: "needs_changes".to_string(),
                        checkpoint_commit: None,
                        accepted_summaries: Vec::new(),
                    },
                )
                .unwrap();
            }

            let status = durable_subsystem_status(&ledger_path, bundle_name);
            let expected_status = if case.expect_converged {
                "completed"
            } else {
                "in_progress"
            };
            assert_eq!(
                status, expected_status,
                "case {:?}: the DURABLE ledger status disagrees with the fixture",
                case.name
            );

            let ledger = read_refinement_ledger(&ledger_path).unwrap();
            let subsystem = ledger
                .subsystems
                .iter()
                .find(|subsystem| subsystem.bundle_name == bundle_name)
                .unwrap();
            assert_eq!(
                subsystem_has_converged(subsystem),
                case.expect_converged,
                "case {:?}: the native gate disagrees with the fixture",
                case.name
            );
        }
    }

    /// Build a subsystem with `rounds` clean rounds of `reviewers_per_round`
    /// DISTINCT reviewers each, and ask the native gate about it.
    ///
    /// Every history opens with ONE productive round, so `Spec-Writing.md`
    /// clause 5 is satisfied for every probe and the measurements below read
    /// the floor they name. Without it this helper answers `false` for every
    /// input, and both probes would report "no reviewer count / no streak
    /// length ever clears the gate" — the wrong diagnosis, from the right
    /// refusal.
    fn native_gate_accepts(rounds: usize, reviewers_per_round: usize) -> bool {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_name = "full-spec";
        let ledger_path = seed_empty_ledger(tmp.path(), bundle_name);
        record_round_in_ledger(
            &ledger_path,
            bundle_name,
            "# File: Architecture.md\n",
            &LedgerRoundRecord {
                reviewers: vec!["mock:seed-a".to_string(), "mock:seed-b".to_string()],
                new_must_fix_count: 1,
                contradictions_introduced: 0,
                frame_challenge_open_count: 0,
                consolidation_passes: 1,
                convergence_verdict: "needs_changes".to_string(),
                checkpoint_commit: None,
                accepted_summaries: Vec::new(),
            },
        )
        .unwrap();
        for _ in 0..rounds {
            record_round_in_ledger(
                &ledger_path,
                bundle_name,
                "# File: Architecture.md\n",
                &LedgerRoundRecord {
                    reviewers: (0..reviewers_per_round)
                        .map(|index| format!("mock:reviewer-{index}"))
                        .collect(),
                    new_must_fix_count: 0,
                    contradictions_introduced: 0,
                    frame_challenge_open_count: 0,
                    consolidation_passes: 1,
                    convergence_verdict: "needs_changes".to_string(),
                    checkpoint_commit: None,
                    accepted_summaries: Vec::new(),
                },
            )
            .unwrap();
        }
        maybe_durable_subsystem_status(&ledger_path, bundle_name).as_deref() == Some("completed")
    }

    /// The floor this gate ENFORCES is the floor the shared module DEFINES.
    ///
    /// Probed behaviourally rather than read off a constant: a gate that had
    /// kept its own literal `2` would pass a test that only compared constants,
    /// because the constant would still be 2. This measures the smallest
    /// reviewer count the gate actually accepts and requires it to equal
    /// `MIN_CLEAN_INDEPENDENT_REVIEWERS` — so raising the shared floor to 3
    /// fails here until this gate moves with it.
    ///
    /// Its two siblings do the same on their own sides:
    /// `ah-rest-server::task_graph::the_graph_gate_enforces_the_shared_reviewer_floor`
    /// and `packages/workflow-sdk/tests/ledger.test.ts`, which reads the floor
    /// from the GENERATED view of this same module.
    #[test]
    #[serial_test::parallel(env)]
    fn the_native_gate_enforces_the_shared_reviewer_floor() {
        let rounds = MIN_SURVIVED_RE_REVIEWS;
        let measured_floor = (0..8)
            .find(|reviewers| native_gate_accepts(rounds, *reviewers))
            .expect("some reviewer count clears the gate; otherwise nothing ever converges");
        assert_eq!(
            measured_floor, MIN_CLEAN_INDEPENDENT_REVIEWERS,
            "the durable gate's reviewer floor must BE the shared one, not a local \
             literal that happens to match it today"
        );
    }

    /// And the streak floor, measured the same way.
    #[test]
    #[serial_test::parallel(env)]
    fn the_native_gate_enforces_the_shared_survived_re_review_floor() {
        let measured_floor = (0..8)
            .find(|rounds| native_gate_accepts(*rounds, MIN_CLEAN_INDEPENDENT_REVIEWERS))
            .expect("some streak length clears the gate");
        assert_eq!(measured_floor, MIN_SURVIVED_RE_REVIEWS);
    }

    /// M25: `--review-only` MEASURES the frame-challenge lens rather than
    /// asserting `frame_challenge_open_count: 0`.
    ///
    /// A review-only round records `:reviewers:`, so its frame-challenge count is
    /// read by the same gate the rigid round's is. Writing a literal zero there
    /// serialized an absence nobody had checked as a measured signal — and a
    /// measured zero is one of the four conditions that stamps the ledger.
    ///
    /// The lens here reports ONE open challenge and the reviewers are clean, so
    /// the ONLY thing standing between these rounds and `:status: completed` is
    /// whether the lens was dispatched at all.
    ///
    /// DISCRIMINATING: restore `frame_challenge_open_count: 0` in
    /// `run_review_only_with_query` and this fails — both rounds record 0 and the
    /// second stamps `completed`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_only_measures_the_frame_challenge_instead_of_asserting_zero() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        // Clean reviewers, clean triage, and a lens that leaves ONE challenge
        // standing. Every other gate signal says "converge".
        let query = |prompt: &str,
                     _providers: &[provider_discovery::Provider],
                     _config: &QueryConfig| {
            let prompt = prompt.to_string();
            async move {
                let response = if prompt.starts_with("# Frame Challenge") {
                    r#"{ "openChallenges": ["is this the right problem to solve?"] }"#.to_string()
                } else if prompt.contains("# External Design Review") {
                    padded_review(
                        "SEVERITY: LOW\nLocation: Architecture.md / Reliability\n\
                         Problem: No additional issues found in Architecture.md.\n",
                    )
                } else {
                    "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  \
                     SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n"
                        .to_string()
                };
                vec![mock_result(response)]
            }
        };

        for _ in 0..2 {
            args.run_review_only_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security", "mock:sre"]),
                &test_query_config(),
                &query,
            )
            .await
            .unwrap();
        }

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger.subsystems.iter().find(|s| s.bundle_name == "full-spec").unwrap();
        assert_eq!(subsystem.rounds.len(), 2);
        for (index, round) in subsystem.rounds.iter().enumerate() {
            assert_eq!(
                round.frame_challenge_open_count,
                1,
                "round {}: the lens said one challenge is open, and the ledger must say so",
                index + 1
            );
            assert_eq!(
                round.reviewers,
                vec!["mock:security".to_string(), "mock:sre".to_string()],
                "round {}: both reviewers were readable",
                index + 1
            );
        }
        assert_eq!(
            durable_subsystem_status(&ledger_path, "full-spec"),
            "in_progress",
            "an open frame challenge keeps the gate shut, even with two clean reviewers \
             across two rounds"
        );
    }

    /// M25: the write-side audit's escape hatch costs an open challenge.
    ///
    /// A round body that cannot dispatch the lens has to say so by name, and
    /// what it records is ONE open challenge — the same reading
    /// `frame_challenge_open_count` gives an answer nobody could read. Zero would
    /// make "we never asked" a vote for "the frame survives scrutiny".
    #[test]
    #[serial_test::parallel(env)]
    fn an_unmeasured_frame_challenge_records_an_open_challenge() {
        let record = LedgerRoundRecord::review_round(
            vec!["mock:alpha".to_string(), "mock:beta".to_string()],
            0,
            MeasuredFrameChallenges::unmeasured(),
            0,
            Vec::new(),
        );
        assert_eq!(record.frame_challenge_open_count, 1);

        // And that is enough to keep the gate shut on an otherwise-clean round.
        // The history opens with a round that FOUND something so that clause 5
        // is satisfied and the open frame challenge is the only thing left
        // holding the gate shut.
        let tmp = tempfile::tempdir().unwrap();
        let ledger_path = seed_empty_ledger(tmp.path(), "full-spec");
        let mut unmeasured_productive = record.clone();
        unmeasured_productive.new_must_fix_count = 1;
        record_round_in_ledger(
            &ledger_path,
            "full-spec",
            "# File: Architecture.md\n",
            &unmeasured_productive,
        )
        .unwrap();
        for _ in 0..MIN_SURVIVED_RE_REVIEWS + 1 {
            record_round_in_ledger(
                &ledger_path,
                "full-spec",
                "# File: Architecture.md\n",
                &record,
            )
            .unwrap();
        }
        assert_eq!(
            durable_subsystem_status(&ledger_path, "full-spec"),
            "in_progress",
            "an absence nobody checked must never close the gate"
        );

        // The CONTROL: the identical round with a MEASURED zero does converge, so
        // the difference above is the measurement and nothing else.
        //
        // The productive opening round is clause 5's, and it is present in the
        // unmeasured history above too — the difference between the two halves
        // of this test stays the frame-challenge count alone.
        let tmp = tempfile::tempdir().unwrap();
        let ledger_path = seed_empty_ledger(tmp.path(), "full-spec");
        let mut measured = record.clone();
        measured.frame_challenge_open_count = 0;
        let mut productive = measured.clone();
        productive.new_must_fix_count = 1;
        record_round_in_ledger(
            &ledger_path,
            "full-spec",
            "# File: Architecture.md\n",
            &productive,
        )
        .unwrap();
        for _ in 0..MIN_SURVIVED_RE_REVIEWS + 1 {
            record_round_in_ledger(
                &ledger_path,
                "full-spec",
                "# File: Architecture.md\n",
                &measured,
            )
            .unwrap();
        }
        assert_eq!(
            durable_subsystem_status(&ledger_path, "full-spec"),
            "completed"
        );
    }

    /// `:reviewers:` records the reviewers a round could READ — clean or DIRTY
    /// alike (`Spec-Writing.md` §"The round record").
    ///
    /// Read-and-dirty is the one reviewer state in which "read" and "clean" name
    /// different sets, so it is the only case that can tell the two rules apart:
    /// everywhere else a round's read reviewers are also its clean ones and
    /// either filter produces the same list.
    ///
    /// The PARSED roster is already asserted directly, on an already
    /// read-and-dirty round, by `test_review_only_records_rounds_and_drives_convergence`
    /// ("round records the roster's distinct-perspective keys"); swapping this
    /// writer to `clean_reviewers` turns that assertion red too, so the rule is
    /// not uncovered and this test is not what stands between the rule and a
    /// silent regression.
    ///
    /// What it adds is the assertion on the DURABLE TEXT — the `:reviewers:`
    /// line as a ledger READER sees it, after the round has been through the org
    /// writer — and a fixture whose name states the rule, so the coverage does
    /// not have to be recovered from a test whose subject is review-only round
    /// recording. That matters because a round in which two reviewers spoke and
    /// filed must-fix gaps is the most productive kind of round there is, and
    /// recording `:reviewers: none` for it would make it indistinguishable ON
    /// DISK from a round nobody reviewed.
    ///
    /// DISCRIMINATING: filter this writer's roster by `clean_reviewers` and the
    /// dirty reviewer disappears from the assertion below.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_read_and_dirty_reviewer_is_named_in_the_durable_reviewers_field() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        // The security reviewer files a finding on its first review; the sre
        // reviewer comes back clean. One reviewer read-and-DIRTY, one
        // read-and-clean, in the same round.
        args.run_review_only_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &agentic_campaign_mock(1),
        )
        .await
        .unwrap();

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == "full-spec")
            .unwrap();
        let round = subsystem.rounds.last().expect("the review-only round was recorded");

        // The round WAS dirty — otherwise both reviewers are clean and this
        // asserts nothing.
        assert!(
            round.new_must_fix_count > 0,
            "this fixture must produce a dirty reviewer, or it cannot tell read from clean"
        );
        // THE assertion: both reviewers are named, including the one that found
        // something.
        let mut recorded = round.reviewers.clone();
        recorded.sort();
        assert_eq!(
            recorded,
            vec!["mock:security".to_string(), "mock:sre".to_string()],
            "`:reviewers:` is the roster of opinions OBTAINED, not the roster that agreed"
        );

        // And on the durable text itself, since that is what a ledger reader
        // parses.
        let text = std::fs::read_to_string(&ledger_path).unwrap();
        assert!(
            text.contains(":reviewers: mock:security, mock:sre"),
            "the ledger file must name both readable reviewers: {text}"
        );
    }

    /// M25 CONTROL for the test above: a review-only round whose lens says the
    /// frame survives still converges. The fix measures the signal; it does not
    /// simply block every review-only round.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn review_only_with_a_surviving_frame_still_converges() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        // `agentic_campaign_mock(1)` has the security reviewer file a finding on
        // its FIRST review and nothing afterwards, so this is the shape a
        // converging campaign has: one productive round, then two clean
        // re-reviews. `Spec-Writing.md` clause 5 refuses a history in which
        // nothing was ever found, so a control built from clean rounds alone
        // would assert a convergence the gate does not grant.
        let mock = agentic_campaign_mock(1);
        for _ in 0..3 {
            args.run_review_only_with_query(
                &project_dir,
                &ledger_path,
                BundlesConfig::new(),
                &test_reviewers(&["mock:security", "mock:sre"]),
                &test_query_config(),
                &mock,
            )
            .await
            .unwrap();
        }

        assert_eq!(
            durable_subsystem_status(&ledger_path, "full-spec"),
            "completed",
            "a lens that SAYS the frame survives leaves the gate free to close"
        );
    }

    /// M25: a malformed `STATUS: ACCEPT` block reports unreadable WITHOUT
    /// discarding the findings that reviewer had already parsed.
    ///
    /// M21 made a malformed block unreadable rather than fatal, which is the
    /// right direction — but it returned at the first bad block and threw away
    /// every finding parsed before it. That is the gate-ADVANCING direction: a
    /// triage answer carrying one good finding and one truncated block recorded
    /// `new_must_fix_count: 0`, which is the shape a survived re-review has.
    ///
    /// DISCRIMINATING: restore the early `return TriageOutcome::Unreadable(...)`
    /// and `findings()` is empty here.
    #[test]
    #[serial_test::parallel(env)]
    fn a_malformed_accept_block_keeps_the_findings_that_did_parse() {
        let mixed = "- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: Architecture.md\n  \
                     SECTION: Reliability\n  SUMMARY: Define retry budgets.\n  \
                     INSTRUCTION: Specify bounded retries.\n\
                     \n- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: Architecture.md\n";

        let outcome = parse_triaged_findings(mixed);
        assert!(
            outcome.is_unreadable(),
            "a reviewer with a malformed block has not certified anything: {outcome:?}"
        );
        assert_eq!(
            outcome.findings().len(),
            1,
            "the block that DID parse is a finding somebody has to act on: {outcome:?}"
        );
        assert_eq!(outcome.findings()[0].summary, "Define retry budgets.");

        // The malformed block comes FIRST: parsing does not stop at it either.
        let malformed_first = "- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: Architecture.md\n\
                               \n- STATUS: ACCEPT\n  SEVERITY: high\n  \
                               LOCATION: Architecture.md\n  SECTION: Reliability\n  \
                               SUMMARY: Define retry budgets.\n  \
                               INSTRUCTION: Specify bounded retries.\n";
        let outcome = parse_triaged_findings(malformed_first);
        assert!(outcome.is_unreadable());
        assert_eq!(
            outcome.findings().len(),
            1,
            "a well-formed block after a malformed one is still a finding: {outcome:?}"
        );
    }

    /// M25: the salvaged findings reach the DURABLE round, so a half-legible
    /// reviewer makes the round dirty rather than silently clean.
    ///
    /// DISCRIMINATING: with the pre-M25 discard, the recorded round carries
    /// `new_must_fix_count: 0`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_half_legible_triage_records_the_findings_it_did_state() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        // The security reviewer's triage carries one good ACCEPT block and one
        // truncated one; the sre reviewer is clean.
        let query =
            |prompt: &str, _providers: &[provider_discovery::Provider], _config: &QueryConfig| {
                let prompt = prompt.to_string();
                async move {
                    let response = if prompt.starts_with("# Frame Challenge") {
                        FRAME_CHALLENGE_CLEAN.to_string()
                    } else if prompt.contains("# External Design Review") {
                        let severity = if prompt.contains("security") {
                            "HIGH"
                        } else {
                            "LOW"
                        };
                        padded_review(format!(
                            "SEVERITY: {severity}\nLocation: Architecture.md / Reliability\n\
                         Problem: Architecture.md omits bounded retries.\n"
                        ))
                    } else if prompt.contains("SEVERITY: HIGH") {
                        // Half-legible triage: one complete block, one truncated.
                        "- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: Architecture.md\n  \
                     SECTION: Reliability\n  SUMMARY: Define retry budgets.\n  \
                     INSTRUCTION: Specify bounded retries.\n\
                     \n- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: Architecture.md\n"
                            .to_string()
                    } else {
                        "- STATUS: ALREADY_PRESENT\n  LOCATION: Architecture.md\n  \
                     SECTION: Reliability\n  SUMMARY: No new findings.\n  INSTRUCTION: None.\n"
                            .to_string()
                    };
                    vec![mock_result(response)]
                }
            };

        args.run_review_only_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &query,
        )
        .await
        .unwrap();

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger.subsystems.iter().find(|s| s.bundle_name == "full-spec").unwrap();
        let round = subsystem.rounds.last().unwrap();
        assert_eq!(
            round.new_must_fix_count, 1,
            "the finding the reviewer DID state is recorded, so the round is dirty"
        );
        assert_eq!(
            round.reviewers,
            vec!["mock:sre".to_string()],
            "the half-legible reviewer is still NOT counted as having reviewed"
        );
        assert_eq!(
            durable_subsystem_status(&ledger_path, "full-spec"),
            "in_progress"
        );
    }

    /// SECURITY: no sequence of unreadable verdicts can stamp
    /// `:status: completed` into the ledger.
    ///
    /// M16's skip-cannot-manufacture-convergence assertion, one layer down and
    /// against the durable artifact. An unreadable verdict never reaches
    /// `:reviewers:`, so each of these rounds records zero reviewers and zero
    /// findings — the shape that used to accumulate into a convergence claim one
    /// silent round at a time.
    ///
    /// NOTE, carried from the M21 verification pass: this test also PASSES under
    /// the pre-M21 rule, because a zero-reviewer round already failed
    /// `clean_independent_reviewers >= 2`. It is an invariant guard worth
    /// keeping and it is NOT evidence for any fix.
    #[test]
    #[serial_test::parallel(env)]
    fn no_sequence_of_unreadable_verdicts_stamps_completed_into_the_ledger() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_name = "full-spec";
        let ledger_path = seed_empty_ledger(tmp.path(), bundle_name);

        for round in 1..=25 {
            record_round_in_ledger(
                &ledger_path,
                bundle_name,
                "# File: Architecture.md\n",
                &LedgerRoundRecord {
                    reviewers: Vec::new(),
                    new_must_fix_count: 0,
                    contradictions_introduced: 0,
                    frame_challenge_open_count: 0,
                    consolidation_passes: 1,
                    convergence_verdict: "needs_changes".to_string(),
                    checkpoint_commit: None,
                    accepted_summaries: Vec::new(),
                },
            )
            .unwrap();
            assert_eq!(
                durable_subsystem_status(&ledger_path, bundle_name),
                "in_progress",
                "round {round}: silence must never become a convergence claim"
            );
        }

        let ledger_text = std::fs::read_to_string(&ledger_path).unwrap();
        assert!(
            !ledger_text.contains(":convergence_verdict: converged"),
            "no round may be stamped converged by silence:\n{ledger_text}"
        );
    }

    /// `parse_triaged_findings` reports "could not read" for prose that names no
    /// STATUS, and still accepts a genuine no-findings verdict — so the fix does
    /// not simply make everything unreadable.
    #[test]
    #[serial_test::parallel(env)]
    fn triage_distinguishes_read_with_no_findings_from_unreadable() {
        let prose = "The bundle looks fine to me. I have no concerns about the design.";
        let outcome = parse_triaged_findings(prose);
        assert!(
            outcome.is_unreadable(),
            "prose naming no STATUS is a reviewer nobody can count, got {outcome:?}"
        );

        // A genuine no-findings verdict, in either shape the prompt allows.
        for clean in [
            "- STATUS: NO_FINDINGS\n",
            "- STATUS: ALREADY_PRESENT\n  LOCATION: A.md\n  SECTION: S\n  \
             SUMMARY: Already covered.\n  INSTRUCTION: None.\n",
        ] {
            let outcome = parse_triaged_findings(clean);
            assert_eq!(
                outcome,
                TriageOutcome::Read(Vec::new()),
                "a positive no-findings verdict is READ and CLEAN, not unreadable"
            );
        }

        // A real finding still parses.
        let accepted = "- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: A.md\n  \
                        SECTION: S\n  SUMMARY: s\n  INSTRUCTION: i\n";
        assert_eq!(parse_triaged_findings(accepted).findings().len(), 1);

        // A block that CLAIMS a finding and omits a field the apply step needs is
        // unreadable, not a clean review.
        let truncated = "- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: A.md\n";
        assert!(parse_triaged_findings(truncated).is_unreadable());
    }

    /// A triage answer whose line breaks and bullets were stripped by a browser
    /// transport still parses — field by field, exactly as the well-formed
    /// answer would have.
    ///
    /// Seen live: ChatGPT's chat automation returns the RENDERED answer text,
    /// and rendering the markdown list the prompt asks for drops every `- `
    /// bullet and every newline. Both reviewers of a deep-think round then came
    /// back "unreadable: triage output missing LOCATION field", and the round
    /// was thrown away with its hour of reviews.
    ///
    /// DISCRIMINATING: with the reflow fallback removed, every assertion on the
    /// collapsed inputs fails with an unreadable outcome.
    #[test]
    #[serial_test::parallel(env)]
    fn a_newline_collapsed_triage_answer_still_parses() {
        // No whitespace at all between a value and the next key, bullets gone.
        let glued = "STATUS: ACCEPTSEVERITY: highLOCATION: spec/A.mdSECTION: §6 Leases\
                     SUMMARY: Define retry budgets.INSTRUCTION: Specify bounded retries.\
                     STATUS: ALREADY_PRESENTSEVERITY: lowLOCATION: spec/A.mdSECTION: §1\
                     SUMMARY: Covered.INSTRUCTION: None.";
        let outcome = parse_triaged_findings(glued);
        assert!(
            !outcome.is_unreadable(),
            "collapsed answer is legible: {outcome:?}"
        );
        assert_eq!(outcome.findings().len(), 1, "{outcome:?}");
        let finding = &outcome.findings()[0];
        assert_eq!(finding.location, "spec/A.md");
        assert_eq!(finding.section, "§6 Leases");
        assert_eq!(finding.summary, "Define retry budgets.");
        assert_eq!(finding.instruction, "Specify bounded retries.");
        assert_eq!(finding.severity, "high");

        // Soft breaks rendered as spaces, bullets kept.
        let spaced = "- STATUS: ACCEPT  SEVERITY: medium  LOCATION: spec/B.md  \
                      SECTION: NEW SECTION  SUMMARY: Add a budget.  INSTRUCTION: Add it.  \
                      - STATUS: NO_FINDINGS";
        let outcome = parse_triaged_findings(spaced);
        assert!(!outcome.is_unreadable(), "{outcome:?}");
        assert_eq!(outcome.findings().len(), 1, "{outcome:?}");
        assert_eq!(outcome.findings()[0].location, "spec/B.md");
        assert_eq!(outcome.findings()[0].summary, "Add a budget.");

        // A collapsed clean verdict is READ and CLEAN.
        assert_eq!(
            parse_triaged_findings("STATUS: NO_FINDINGS"),
            TriageOutcome::Read(Vec::new())
        );

        // CONTROL: the reflow cannot invent fields. A genuinely truncated block
        // is still unreadable after it.
        let truncated = "STATUS: ACCEPTSEVERITY: highLOCATION: spec/A.md";
        assert!(parse_triaged_findings(truncated).is_unreadable());
    }

    /// The triage prompt echoed back carries its own format template, and a
    /// parser that reads the template as a finding records a reviewer that
    /// said nothing as having raised `<one-line summary>` at `<document path>`.
    ///
    /// Seen live in a round-3 review-only run. DISCRIMINATING: without the
    /// placeholder check the first assertion fails with one "finding".
    #[test]
    #[serial_test::parallel(env)]
    fn an_echoed_triage_template_is_not_a_finding() {
        let echoed = "Un-primed TriageJudge each finding against the current subsystem bundle \
                      without assuming it is already covered.Return one item per finding in \
                      this exact format:- STATUS: ACCEPT|ALREADY_PRESENT  SEVERITY: \
                      critical|high|medium|low  LOCATION: <document path>  SECTION: <section \
                      heading or NEW SECTION>  SUMMARY: <one-line summary>  INSTRUCTION: \
                      <design-as-planned update instruction>SEVERITY carries the review's \
                      severity for that finding, lower-cased(one of critical, high, medium, \
                      low).If NO finding survives triage, say so explicitly by returning \
                      exactly:- STATUS: NO_FINDINGSDo not answer with prose that names no \
                      STATUS.";
        let outcome = parse_triaged_findings(echoed);
        assert!(
            outcome.findings().is_empty(),
            "the template's placeholders are not a finding: {outcome:?}"
        );
        assert!(
            outcome.is_unreadable(),
            "an echoed template certifies nothing: {outcome:?}"
        );

        // And the dispatch-level probe catches it before parsing at all.
        let prompt = render_unprimed_triage_prompt("# Architecture\n", "SEVERITY: HIGH\n");
        let collapsed: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        let collapsed: String = collapsed.chars().skip(2).take(3_000).collect();
        assert!(answer_echoes_prompt(&collapsed, &prompt));
        assert!(!answer_echoes_prompt(
            "- STATUS: ACCEPT\n  SEVERITY: high\n  LOCATION: A.md\n  SECTION: S\n  \
             SUMMARY: s\n  INSTRUCTION: i\n",
            &prompt
        ));
    }

    /// A triage query that fails on a browser hiccup is asked again within the
    /// attempt budget instead of ending the round and discarding the deep-think
    /// review it was about to structure.
    ///
    /// DISCRIMINATING: with a single triage attempt, the first (failing) answer
    /// ends the round with an error and no findings document is written.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_failed_triage_query_is_retried_within_its_budget() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security"]);
        args.review_only = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        let triage_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls = std::sync::Arc::clone(&triage_calls);
        let query = move |prompt: &str,
                          _providers: &[provider_discovery::Provider],
                          _config: &QueryConfig| {
            let prompt = prompt.to_string();
            let calls = std::sync::Arc::clone(&calls);
            async move {
                if prompt.starts_with("# Frame Challenge") {
                    return vec![mock_result(FRAME_CHALLENGE_CLEAN.to_string())];
                }
                if prompt.contains("# External Design Review") {
                    return vec![mock_result(padded_review(
                        "SEVERITY: HIGH\nLocation: Architecture.md / Reliability\n\
                             Problem: Architecture.md omits bounded retries.\n",
                    ))];
                }
                // The triage: the browser loses its composer on the first
                // ask and answers on the second.
                let n = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if n == 0 {
                    return vec![ProviderResult {
                            provider: "mock".to_string(),
                            content: String::new(),
                            model: None,
                            duration_ms: None,
                            error: Some(
                                "RPC error (code -32001): Element not found: Main prompt input textarea"
                                    .to_string(),
                            ),
                            conversation_id: None,
                        }];
                }
                vec![mock_result(
                    "STATUS: ACCEPTSEVERITY: highLOCATION: Architecture.md\
                         SECTION: ReliabilitySUMMARY: Define retry budgets.\
                         INSTRUCTION: Specify bounded retries."
                        .to_string(),
                )]
            }
        };

        args.run_review_only_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security"]),
            &test_query_config(),
            &query,
        )
        .await
        .unwrap();

        assert_eq!(
            triage_calls.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "the triage was asked a second time after the transport failure"
        );
        let findings = std::fs::read_to_string(
            ledger_root.join("findings").join("full-spec.round-1.findings.org"),
        )
        .unwrap();
        assert!(findings.contains("Define retry budgets."), "{findings}");
    }

    /// A round that died after the reviewer's RETRY answered left a stub in the
    /// first-attempt file and the substantive review in `.attempt-2.md`.
    /// `--reuse-reviews` must stand on the retry's answer, not dispatch the
    /// reviewer a third time because the first attempt was a stub.
    ///
    /// DISCRIMINATING: with only the first-attempt file considered, the stub
    /// fails the substance check and nothing is reused.
    #[test]
    #[serial_test::parallel(env)]
    fn reuse_prefers_the_retry_answer_over_a_stub_first_attempt() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_content = "# File: Architecture.md\n\nReliability section.\n";
        let topic = bundle_topic("full-spec", bundle_content);
        let reviewer = test_reviewers(&["mock:security"]).remove(0);
        std::fs::write(
            tmp.path().join("full-spec--mock-security.md"),
            "External Design Review",
        )
        .unwrap();
        assert!(
            reusable_review(
                "full-spec",
                bundle_content,
                &topic,
                &reviewer,
                tmp.path(),
                RefinementDomain::Spec,
                None,
            )
            .is_none(),
            "a stub alone is not reusable"
        );
        let retry = padded_review(
            "SEVERITY: HIGH\nLocation: Architecture.md / Reliability\n\
             Problem: Architecture.md omits bounded retries.\n",
        );
        std::fs::write(
            tmp.path().join("full-spec--mock-security.attempt-2.md"),
            &retry,
        )
        .unwrap();
        let reused = reusable_review(
            "full-spec",
            bundle_content,
            &topic,
            &reviewer,
            tmp.path(),
            RefinementDomain::Spec,
            None,
        )
        .expect("the retry's substantive answer is reused");
        assert_eq!(reused.content, retry);
        // A later attempt wins over an earlier one.
        let third = padded_review(
            "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: none.\n",
        );
        std::fs::write(
            tmp.path().join("full-spec--mock-security.attempt-3.md"),
            &third,
        )
        .unwrap();
        let reused = reusable_review(
            "full-spec",
            bundle_content,
            &topic,
            &reviewer,
            tmp.path(),
            RefinementDomain::Spec,
            None,
        )
        .expect("the latest attempt is reused");
        assert_eq!(reused.content, third);
    }

    /// `--reuse-reviews` resumes a round from the raw answers already on disk:
    /// the reviewers and the frame-challenge lens are NOT dispatched again, the
    /// triage runs over the stored reviews, its raw answer is kept beside them,
    /// and the round is recorded.
    ///
    /// DISCRIMINATING: without reuse, the query double panics on the first
    /// review prompt.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn reuse_reviews_resumes_a_round_from_the_reviews_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        init_git_repo(tmp.path());
        let project_dir = seed_refine_project(tmp.path());
        let ledger_root = tmp.path().join(".spec-refinement");

        let mut args = test_refine_args(tmp.path(), vec!["mock:security", "mock:sre"]);
        args.review_only = true;
        args.reuse_reviews = true;
        let ledger_path =
            args.bootstrap_refinement(&project_dir, Some(&ledger_root)).await.unwrap();

        // The failed round left its answers behind.
        let round_dir = round_artifact_dir(&ledger_root, "full-spec", 1);
        std::fs::create_dir_all(&round_dir).unwrap();
        std::fs::write(
            round_dir.join("full-spec--mock-security.md"),
            padded_review(
                "SEVERITY: HIGH\nLocation: Architecture.md / Reliability\n\
                 Problem: Architecture.md omits bounded retries.\n",
            ),
        )
        .unwrap();
        std::fs::write(
            round_dir.join("full-spec--mock-sre.md"),
            padded_review(
                "SEVERITY: LOW\nLocation: Architecture.md / Reliability\nProblem: none.\n",
            ),
        )
        .unwrap();
        std::fs::write(
            round_dir.join("full-spec--frame-challenge.txt"),
            FRAME_CHALLENGE_CLEAN,
        )
        .unwrap();

        let query =
            |prompt: &str, _providers: &[provider_discovery::Provider], _config: &QueryConfig| {
                let prompt = prompt.to_string();
                async move {
                    if prompt.starts_with("# Frame Challenge")
                        || prompt.contains("# External Design Review")
                    {
                        panic!("--reuse-reviews must not dispatch the reviewers or the lens again");
                    }
                    // The triage comes back the way a browser transport delivers
                    // it: one line, no bullets.
                    let response = if prompt.contains("SEVERITY: HIGH") {
                        "STATUS: ACCEPTSEVERITY: highLOCATION: Architecture.md\
                         SECTION: ReliabilitySUMMARY: Define retry budgets.\
                         INSTRUCTION: Specify bounded retries."
                            .to_string()
                    } else {
                        "STATUS: NO_FINDINGS".to_string()
                    };
                    vec![mock_result(response)]
                }
            };

        args.run_review_only_with_query(
            &project_dir,
            &ledger_path,
            BundlesConfig::new(),
            &test_reviewers(&["mock:security", "mock:sre"]),
            &test_query_config(),
            &query,
        )
        .await
        .unwrap();

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger.subsystems.iter().find(|s| s.bundle_name == "full-spec").unwrap();
        let round = subsystem.rounds.last().unwrap();
        assert_eq!(
            round.new_must_fix_count, 1,
            "the stored review's finding is recorded"
        );
        assert_eq!(
            round.reviewers,
            vec!["mock:security".to_string(), "mock:sre".to_string()],
            "both stored reviews were READ"
        );
        for file in [
            "full-spec--mock-security.triage.md",
            "full-spec--mock-sre.triage.md",
        ] {
            assert!(
                round_dir.join(file).is_file(),
                "the raw triage answer {file} is kept"
            );
        }
        let findings = std::fs::read_to_string(
            ledger_root.join("findings").join("full-spec.round-1.findings.org"),
        )
        .unwrap();
        assert!(findings.contains("Define retry budgets."), "{findings}");
    }

    /// An unreadable frame-challenge answer is ONE open challenge, not zero.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unreadable_frame_challenge_is_an_open_challenge() {
        assert_eq!(frame_challenge_open_count(r#"{"openChallenges": []}"#), 0);
        assert_eq!(
            frame_challenge_open_count(
                r#"Sure! ```json {"openChallenges": ["is this the right problem?"]} ```"#
            ),
            1
        );
        // The three ways a lens can fail to SAY the frame survives.
        assert_eq!(frame_challenge_open_count("I could not decide."), 1);
        assert_eq!(frame_challenge_open_count("{ not json at all"), 1);
        assert_eq!(frame_challenge_open_count(r#"{"verdict": "fine"}"#), 1);
    }

    /// Drive `rounds` refinement rounds in `domain` through the DURABLE writer,
    /// with one of two reviewers unreadable in every round, and report the
    /// `:status:` the ledger file carries afterwards.
    ///
    /// The rounds are recorded through `ah spec record-round` — the one seam the
    /// ah-lib loop writes the ledger through, and now the only production route
    /// into `record_round_in_ledger` for a review round in any domain. The shape
    /// handed to it is exactly what `runRefinementRound` emits when a verdict
    /// cannot be read: the unreadable reviewer is absent from `--reviewers`,
    /// because a reviewer nobody could read certified nothing. That the loop
    /// emits that shape in each of the three domains is asserted on the
    /// TypeScript side (`ah-lib/tests/refinement-domains.test.ts`); what is
    /// asserted here is what the durable writer does with it.
    fn unreadable_verdict_campaign_status(domain: RefinementDomain, rounds: usize) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("demo");
        std::fs::create_dir_all(&project_dir).unwrap();
        let ledger_root = tmp.path().join(".refinement");
        std::fs::create_dir_all(&ledger_root).unwrap();
        let ledger_path = ledger_root.join("demo.milestones.org");
        std::fs::write(
            &ledger_path,
            initial_refinement_ledger("demo", &project_dir, domain),
        )
        .unwrap();
        let bundle_file = tmp.path().join("full-spec.md");
        std::fs::write(&bundle_file, "# File: Architecture.md\n\n# Architecture\n").unwrap();

        for _ in 0..rounds {
            SpecRecordRoundArgs {
                ledger: ledger_path.clone(),
                bundle: "full-spec".to_string(),
                bundle_file: Some(bundle_file.clone()),
                // ONE reviewer: two were dispatched and one could not be read.
                reviewers: vec!["mock:sre".to_string()],
                new_must_fix: 0,
                contradictions_introduced: 0,
                frame_challenges: 0,
                consolidation_passes: 0,
                checkpoint_commit: None,
                accepted: Vec::new(),
            }
            .run()
            .unwrap();
        }

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = &ledger.subsystems[0];
        assert_eq!(
            subsystem.rounds.len(),
            rounds,
            "every round HAPPENED and was recorded as evidence"
        );
        for round in &subsystem.rounds {
            assert_eq!(
                round.reviewers.len(),
                1,
                "one of the two reviewers was unreadable in every round"
            );
        }
        durable_subsystem_status(&ledger_path, &subsystem.bundle_name)
    }

    /// The M15 rule, proven in EACH domain against the durable artifact rather
    /// than proven once for Spec and assumed to transfer.
    ///
    /// Asserted on the durable `:status:` rather than an in-memory count,
    /// because the ledger file is what `ah plan`'s admission gate reads.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unreadable_spec_verdict_never_advances_the_durable_gate() {
        assert_eq!(
            unreadable_verdict_campaign_status(RefinementDomain::Spec, 4),
            "in_progress",
            "four rounds of half-unreadable verdicts must not complete a spec campaign"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unreadable_research_verdict_never_advances_the_durable_gate() {
        assert_eq!(
            unreadable_verdict_campaign_status(RefinementDomain::Research, 4),
            "in_progress",
            "four rounds of half-unreadable verdicts must not complete a research campaign"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unreadable_plan_verdict_never_advances_the_durable_gate() {
        assert_eq!(
            unreadable_verdict_campaign_status(RefinementDomain::Plan, 4),
            "in_progress",
            "four rounds of half-unreadable verdicts must not complete a plan campaign"
        );
    }

    /// `Spec-Writing.md` §"Convergence, defined" clause 5, on the gate that
    /// stamps the DURABLE ledger.
    ///
    /// The shape: every reviewer dispatched, every verdict READ, every round
    /// clean, nothing ever found, nothing ever applied — six end-to-end
    /// refinement runs were producing exactly this and being stamped
    /// `:status: completed` with `:checkpoint_commit: none` on every round.
    /// Every one of the first four gate conditions is satisfied, and satisfied
    /// most comfortably by a campaign that did nothing at all, so only clause 5
    /// separates it from a real convergence.
    ///
    /// The history is deliberately ONE round longer than the converging control
    /// in `the_native_gate_converges_a_campaign_that_found_something`: a gate
    /// that refused this could not be excused as merely conservative, because
    /// this history is strictly cleaner on every signal but the fifth.
    ///
    /// DISCRIMINATING: drop `meets_findings_history_floor` from
    /// `subsystem_has_converged` and the durable status here becomes
    /// `completed`.
    #[test]
    #[serial_test::parallel(env)]
    fn the_native_gate_refuses_a_campaign_that_never_found_anything() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_name = "full-spec";
        let ledger_path = seed_empty_ledger(tmp.path(), bundle_name);
        for _ in 0..MIN_SURVIVED_RE_REVIEWS + 2 {
            record_round_in_ledger(
                &ledger_path,
                bundle_name,
                "# File: Architecture.md\n",
                &LedgerRoundRecord {
                    reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                    new_must_fix_count: 0,
                    contradictions_introduced: 0,
                    frame_challenge_open_count: 0,
                    consolidation_passes: 1,
                    convergence_verdict: "needs_changes".to_string(),
                    checkpoint_commit: None,
                    accepted_summaries: Vec::new(),
                },
            )
            .unwrap();
        }

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == bundle_name)
            .unwrap();
        let signals = convergence_signals(subsystem).unwrap();

        // The first four conditions are met with room to spare. Asserting them
        // is what makes the refusal attributable: a gate that refused because it
        // had miscounted reviewers or the streak would fail here rather than
        // pass this test for the wrong reason.
        assert!(meets_reviewer_floor(signals.clean_independent_reviewers));
        assert_eq!(signals.contradictions_introduced, 0);
        assert_eq!(signals.frame_challenge_open_count, 0);
        assert!(signals.survived_re_reviews > MIN_SURVIVED_RE_REVIEWS);
        // …and the fifth is the only one that is not.
        assert_eq!(signals.rounds_with_findings, 0);

        assert!(!subsystem_has_converged(subsystem));
        assert_eq!(
            durable_subsystem_status(&ledger_path, bundle_name),
            "in_progress",
            "a campaign that found nothing in any round must not be stamped completed"
        );
    }

    /// The CONTROL for the test above, and the minimal difference: the SAME
    /// history with one must-fix finding recorded in its first round.
    ///
    /// Without it the refusal above would also be satisfied by a gate that never
    /// converges anything, which would pass every case in the parity fixture and
    /// stall every real campaign.
    #[test]
    #[serial_test::parallel(env)]
    fn the_native_gate_converges_a_campaign_that_found_something() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_name = "full-spec";
        let ledger_path = seed_empty_ledger(tmp.path(), bundle_name);
        for new_must_fix_count in [1, 0, 0, 0] {
            record_round_in_ledger(
                &ledger_path,
                bundle_name,
                "# File: Architecture.md\n",
                &LedgerRoundRecord {
                    reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                    new_must_fix_count,
                    contradictions_introduced: 0,
                    frame_challenge_open_count: 0,
                    consolidation_passes: 1,
                    convergence_verdict: "needs_changes".to_string(),
                    checkpoint_commit: None,
                    accepted_summaries: Vec::new(),
                },
            )
            .unwrap();
        }

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == bundle_name)
            .unwrap();
        assert_eq!(
            convergence_signals(subsystem).unwrap().rounds_with_findings,
            1
        );
        assert_eq!(
            durable_subsystem_status(&ledger_path, bundle_name),
            "completed"
        );
    }

    /// The finding is in the OLDEST round and the clean streak behind it is
    /// longer than the survived-re-review floor.
    ///
    /// A gate that had implemented clause 5 by looking only as far back as the
    /// streak — or only at the last few rounds — would still refuse this.
    /// Convergence asks whether the pipeline has EVER produced a finding, not
    /// whether it produced one recently, and "recently" is the reading that
    /// quietly re-opens the hole.
    #[test]
    #[serial_test::parallel(env)]
    fn the_findings_floor_reads_the_whole_history_not_the_streak() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle_name = "full-spec";
        let ledger_path = seed_empty_ledger(tmp.path(), bundle_name);
        for new_must_fix_count in [4, 0, 0, 0, 0, 0] {
            record_round_in_ledger(
                &ledger_path,
                bundle_name,
                "# File: Architecture.md\n",
                &LedgerRoundRecord {
                    reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                    new_must_fix_count,
                    contradictions_introduced: 0,
                    frame_challenge_open_count: 0,
                    consolidation_passes: 1,
                    convergence_verdict: "needs_changes".to_string(),
                    checkpoint_commit: None,
                    accepted_summaries: Vec::new(),
                },
            )
            .unwrap();
        }

        let ledger = read_refinement_ledger(&ledger_path).unwrap();
        let subsystem = ledger
            .subsystems
            .iter()
            .find(|subsystem| subsystem.bundle_name == bundle_name)
            .unwrap();
        let signals = convergence_signals(subsystem).unwrap();
        assert_eq!(signals.rounds_with_findings, 1);
        assert_eq!(signals.survived_re_reviews, 5);
        assert_eq!(
            durable_subsystem_status(&ledger_path, bundle_name),
            "completed"
        );
    }

    /// The CONTROL for the three above: the same rounds with BOTH verdicts
    /// readable converge in every domain, so those tests cannot pass merely by
    /// never converging anything.
    #[test]
    #[serial_test::parallel(env)]
    fn a_campaign_whose_verdicts_are_all_readable_converges_in_every_domain() {
        for domain in RefinementDomain::ALL {
            let tmp = tempfile::tempdir().unwrap();
            let project_dir = tmp.path().join("demo");
            std::fs::create_dir_all(&project_dir).unwrap();
            let ledger_path = tmp.path().join("demo.milestones.org");
            std::fs::write(
                &ledger_path,
                initial_refinement_ledger("demo", &project_dir, domain),
            )
            .unwrap();
            let bundle_file = tmp.path().join("full-spec.md");
            std::fs::write(&bundle_file, "# File: Architecture.md\n\n# Architecture\n").unwrap();

            // A round that FOUND something, then two clean re-reviews. That is
            // what a converging campaign looks like under the full gate in
            // every domain: `Spec-Writing.md` clause 5 refuses a history in
            // which nothing was ever found, so a control built from clean
            // rounds alone would assert a convergence the gate does not grant.
            for new_must_fix in [2, 0, 0] {
                SpecRecordRoundArgs {
                    ledger: ledger_path.clone(),
                    bundle: "full-spec".to_string(),
                    bundle_file: Some(bundle_file.clone()),
                    reviewers: vec!["mock:security".to_string(), "mock:sre".to_string()],
                    new_must_fix,
                    contradictions_introduced: 0,
                    frame_challenges: 0,
                    consolidation_passes: 1,
                    checkpoint_commit: None,
                    accepted: Vec::new(),
                }
                .run()
                .unwrap();
            }

            assert_eq!(
                durable_subsystem_status(&ledger_path, "full-spec"),
                "completed",
                "{domain:?}: a productive round then two clean rounds from two readable reviewers converge"
            );
        }
    }

    /// M26: the routing condition is gone, and no domain falls through.
    ///
    /// `matches!(self.domain, RefinementDomain::Spec)` used to decide WHETHER a
    /// campaign reached the shared engine. It now decides nothing: every domain
    /// routes, and the domain survives only as `workflow()`, which decides WHICH
    /// router. The two halves are asserted separately because a fix that routed
    /// all three domains to the SPEC router would satisfy the first and be a
    /// research campaign recording into a spec ledger.
    #[test]
    #[serial_test::parallel(env)]
    fn every_refinement_domain_routes_to_its_own_workflow() {
        let mut workflows = std::collections::HashSet::new();
        let mut ledgers = std::collections::HashSet::new();
        for domain in RefinementDomain::ALL {
            // Every domain has somewhere to route TO, and no two share it.
            assert!(
                workflows.insert(domain.workflow()),
                "{domain:?} shares a workflow with another domain: {}",
                domain.workflow()
            );
            // The router is a real file the engine can resolve, not a name.
            let router = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../ah-lib/workflows")
                .join(format!("{}.ts", domain.workflow()));
            assert!(
                router.exists(),
                "{domain:?} names a workflow with no router: {}",
                router.display()
            );
            // And the ledger it records into is its own.
            assert!(
                ledgers.insert(domain.ledger_dir()),
                "{domain:?} shares a ledger directory with another domain"
            );
            // As is the framing its reviewers are given.
            for template in ["review", "triage"] {
                let framing = Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../ah-lib/workflows/refinement-domains")
                    .join(domain.workflow())
                    .join(format!("{template}.md"));
                assert!(
                    framing.exists(),
                    "{domain:?} has no {template} framing: {}",
                    framing.display()
                );
            }
        }

        // The refine dispatch no longer consults the domain at all. Whatever the
        // domain, a plain campaign is routed and the three native sub-tools are
        // not — identically in all three.
        for domain in RefinementDomain::ALL {
            let mut args = test_refine_args(Path::new("."), vec!["mock:security", "mock:sre"]);
            args.domain = domain;
            assert!(
                args.refine_routes_through_the_engine(),
                "{domain:?}: a plain campaign must reach the shared engine"
            );

            let tweaks: [fn(&mut SpecRefineArgs); 3] = [
                |a| a.dry_run = true,
                |a| a.review_only = true,
                |a| a.apply_findings = Some(PathBuf::from("f.org")),
            ];
            for tweak in tweaks {
                let mut args = test_refine_args(Path::new("."), vec!["mock:security", "mock:sre"]);
                args.domain = domain;
                tweak(&mut args);
                assert!(
                    !args.refine_routes_through_the_engine(),
                    "{domain:?}: the native sub-tools stay native in every domain"
                );
            }
        }
    }
}
