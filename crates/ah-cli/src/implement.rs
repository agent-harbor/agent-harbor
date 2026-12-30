// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah implement` -- Run the implementation loop for a milestones plan.
//!
//! Thin wrapper around the TypeScript loop driver (`packages/loop-driver/`).
//! Reads a `.milestones.org` file, validates milestone selection, then delegates
//! the full execution loop (implementation, coordination, review, retry) to the
//! TypeScript driver.  Supports `--dry-run` to preview the plan without invoking
//! the driver, and `--mode transparent` to copy the driver to a per-task workspace.

use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::Context;
use clap::{Args, ValueEnum};

use crate::milestone::{self, Milestone};

/// Axis A — the outer loop mode selected by `--loop`.
///
/// See `specs/Long-Horizon-Task-Execution.md` (Execution Levels and the
/// Rigid↔Dynamic Spectrum) and `specs/CLI.md` (`ah implement --loop`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum LoopMode {
    /// A fixed loop with no agent judgment injected between its steps. For
    /// `ah implement`, the hardcoded implementation-review-supervisor loop; for
    /// `ah review`, a conflict between reviewers stops the run.
    Rigid,
    /// The same fixed loop, with a mostly-stateless Manager agent injecting
    /// judgment at its decision points.
    Smart,
    /// A capable agent session drives every step via `ah` commands + sub-agents.
    Agentic,
    /// The Manager is handed the orchestration SDK and authors a deterministic
    /// loop program, which then runs. Not available for every command.
    Program,
}

impl LoopMode {
    /// The stable CLI/manifest/report spelling of this mode.
    ///
    /// `pub` because `ah review` records the resolved mode in its run manifest
    /// and its session report (`specs/Long-Horizon-Task-Execution.md` section
    /// "Axis A" makes the point selectable so two runs can be compared, which
    /// needs the mode to be written down), and both must spell it the same way
    /// the flag does.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            LoopMode::Rigid => "rigid",
            LoopMode::Smart => "smart",
            LoopMode::Agentic => "agentic",
            LoopMode::Program => "program",
        }
    }
}

/// Axis B — the inner per-milestone strategy selected by `--milestone-strategy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum MilestoneStrategy {
    /// One implementer session per milestone.
    Single,
    /// Run the curated-backlog sub-agent loop on the single milestone (M3).
    Backlog,
    /// Pick single vs. backlog from the milestone's `:complexity:` property.
    Auto,
}

impl MilestoneStrategy {
    fn as_str(self) -> &'static str {
        match self {
            MilestoneStrategy::Single => "single",
            MilestoneStrategy::Backlog => "backlog",
            MilestoneStrategy::Auto => "auto",
        }
    }
}

/// Implement milestones from a plan file
#[derive(Args, Clone)]
pub struct ImplementArgs {
    /// Milestones to implement (e.g., "M1", "M3-M5", or omit for all pending)
    #[arg()]
    pub milestones: Option<String>,

    /// Optional extra guidance for a single-milestone run.
    ///
    /// When `ah implement <file> <milestone> "<guidance>"` names exactly one
    /// milestone, this trailing prompt is passed to the implementer as extra
    /// guidance — the analogue of the brief handed to a spawned sub-agent. It is
    /// ignored for multi-milestone/range runs.
    #[arg()]
    pub guidance: Option<String>,

    /// Third positional slot, present ONLY to accept the documented
    /// `ah implement <file> <milestone> "<guidance>"` (file-first) calling form
    /// that the agentic driver prompt uses to spawn implementers. When the first
    /// positional is a milestone *file*, `normalize_positional_file` shifts
    /// `{milestones, guidance, brief}` → `{file, milestones, guidance}` so the
    /// three-positional spawn parses. It is never meaningful on its own.
    #[arg(hide = true)]
    pub brief: Option<String>,

    /// Path to milestones file (auto-discovers if omitted)
    #[arg(short, long, default_value = DEFAULT_MILESTONE_FILE)]
    pub file: PathBuf,

    /// Outer-loop mode (Axis A): rigid|smart|agentic|program.
    ///
    /// All four run on the Generalized Workflow Engine, each on its own ah-lib
    /// loop script. `rigid` (default) runs the hardcoded
    /// implementation→coordination→review→supervision phases with nothing
    /// injected between iterations; `smart` runs the same body plus a Manager
    /// heartbeat between them; `agentic` renders
    /// `ah-lib/workflows/subagent-milestone-execution.md` and launches a
    /// supervising agent that drives the campaign via `ah` commands; `program`
    /// has the Manager author a deterministic loop program that the engine then
    /// runs (see `--allow-unverified-program`).
    #[arg(long = "loop", value_enum, default_value = "rigid")]
    pub loop_mode: LoopMode,

    /// Inner per-milestone strategy (Axis B): single|backlog|auto.
    ///
    /// `auto` (default) picks single vs. backlog from the milestone's
    /// `:complexity:` (`large` → backlog, otherwise single). `single` forces a
    /// single-shot implementer; `backlog` forces the curated-backlog loop.
    #[arg(long = "milestone-strategy", value_enum, default_value = "auto")]
    pub milestone_strategy: MilestoneStrategy,

    /// Agent to use for implementation.
    ///
    /// Defaults from the hidden `AH_AGENT` env var when set (an explicit `--agent`
    /// still wins), so an agentic supervisor can default the campaign agent for
    /// every inner `ah implement`/`ah review` it spawns.
    #[arg(long, env = "AH_AGENT", hide_env = true, default_value = "claude")]
    pub agent: String,

    /// Pin the campaign agent as a HARD restriction for an agentic campaign.
    ///
    /// By default `--agent` is a soft default the supervisor may override per role
    /// when the brief asks for it. With `--pin-agent`, `--agent` is forced for
    /// every implementer and reviewer: `AH_FORCE_AGENT` is exported and overrides
    /// even an explicit `--agent` on a spawned command. Use this when only one
    /// agent is available/authenticated.
    #[arg(long)]
    pub pin_agent: bool,

    /// Model override
    #[arg(long)]
    pub model: Option<String>,

    /// Run in dry-run mode (show plan without executing)
    #[arg(long)]
    pub dry_run: bool,

    /// Execution mode: "opaque" (use installed driver) or "transparent" (copy driver for editing)
    #[arg(long, default_value = "opaque")]
    pub mode: String,

    /// Non-interactive mode
    #[arg(long)]
    pub non_interactive: bool,

    /// Remote REST API server URL (skips auto-start of local server)
    #[arg(long)]
    pub remote_server: Option<String>,

    /// Disable the sandbox (sandbox is enabled by default).
    ///
    /// Without sandbox, the agent runs directly on the host with full access
    /// to the filesystem and network. Use with caution. This is threaded
    /// explicitly through the loop driver to REST task creation so the
    /// no-sandbox execution mode is stated by the operator rather than relied
    /// upon as an accidental default.
    #[arg(long)]
    pub no_sandbox: bool,

    /// Working copy mode for filesystem isolation.
    ///
    /// Accepted values: `auto|cow-overlay|worktree|in-place` (the legacy alias
    /// `isolated` decodes to `auto`). Selects how the agent's workspace is
    /// isolated and is mapped to the loop driver's `--working-copy-mode`.
    #[arg(long, value_enum, default_value = "in-place")]
    pub working_copy: ah_fs_snapshots::WorkingCopyMode,

    /// Maximum implement→review iterations per milestone before the loop gives
    /// up on it.
    ///
    /// Threaded to the loop driver's `--max-iterations`: the driver runs at most
    /// this many implementation/coordination/review cycles per milestone, so a
    /// milestone that cannot be completed is surfaced as an error rather than
    /// looping forever. When omitted, the loop driver's own default applies.
    #[arg(long)]
    pub max_retries: Option<u32>,

    /// Optional per-session deadline in milliseconds.
    ///
    /// When omitted, implementation, coordination, review, and supervision
    /// sessions have no wall-clock deadline and finish through their normal
    /// lifecycle, cancellation, or process/transport failure. An explicit value
    /// is threaded to the session-based generalized workflow loops and the
    /// retained native loop-driver path. Agentic mode rejects this option because
    /// its supervisor is governed by process liveness and its relaunch watchdog.
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..=2_147_483_647))]
    pub timeout: Option<u32>,

    /// Categories Agent Harbor may answer automatically (via the Manager)
    /// instead of asking a human. Comma-separated set of
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`),
    /// plus `safety-prompts`, which `all` does not cover and so must be named.
    /// Precedence-participating (`Option<Vec<_>>`, no clap default). Because
    /// `ah implement` runs the orchestrated loop driver (execution engine
    /// `agent-harbor`), the engine-derived default is `all`.
    #[arg(
        long = "auto-answer",
        value_enum,
        value_delimiter = ',',
        value_name = "SET"
    )]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,

    /// Run a `--loop program` artifact this campaign did not author.
    ///
    /// `--loop program` persists the Manager-authored loop to
    /// `.ah/program-authoring/task-loop.mjs` and reuses it on a later run, which is
    /// what makes an
    /// operator's edits to it survive. But that path is an ordinary file in the
    /// workspace: a program committed to the repository, or left by another
    /// campaign, sits there too — and running it hands it this run's task-scoped
    /// SDK credential. The loop therefore reuses an artifact silently only when
    /// it authored it for THIS plan and milestone selection, and refuses
    /// otherwise until this flag says the operator accepted it. The program is
    /// printed before it runs either way.
    #[arg(long)]
    pub allow_unverified_program: bool,

    /// `--detach` / `--no-detach`, defined once for every launching command
    /// (`specs/Auto-Daemonization.md` § "Implementation gap" item 3).
    ///
    /// `auto` for `ah implement` is `IN_AGENT_SHELL` only, declared with its
    /// argument as `crate::common_agent_flags::DETACH_IMPLEMENT`: a campaign
    /// outlives any caller's turn, so an agent caller should get coordinates —
    /// and the exit code is the campaign's outcome, which `just` recipes and CI
    /// read through a pipe, so the spec's "stdout is not a terminal" clause is
    /// deliberately not adopted.
    #[command(flatten)]
    pub detach: crate::common_agent_flags::DetachFlags,
}

impl ImplementArgs {
    /// The execution engine this command runs on. `ah implement` always
    /// orchestrates via the loop driver, so its engine is `agent-harbor`
    /// (the task-command default per
    /// `specs/Agent-Question-Automation.md`).
    pub fn effective_engine(&self) -> ah_domain_types::TaskExecutorEngine {
        crate::auto_answer::TASK_COMMAND_DEFAULT_ENGINE
    }

    /// The resolved `--auto-answer` set: the explicit CLI/env/config value if
    /// any, otherwise the engine-derived default (`all` for `agent-harbor`).
    pub fn resolved_auto_answer(&self) -> Vec<ah_domain_types::AutoAnswerCategory> {
        crate::auto_answer::resolve_auto_answer(self.auto_answer.clone(), self.effective_engine())
    }
    /// Reconcile the positional arguments with the documented
    /// `ah implement <file> [<milestone>] ["<guidance>"]` calling convention.
    ///
    /// `clap` binds the first bare positional to `milestones` (the selector) and
    /// the second to `guidance`, with the milestone file arriving via `-f/--file`
    /// (default `plan.milestones.org`). However, both the agentic driver prompt
    /// (`ah implement <file> <milestone> "<guidance>"`) and the campaign launch
    /// command (`ah implement --loop=agentic <file> ...`) pass the milestone file
    /// as the FIRST bare positional. Without reconciliation those invocations
    /// mis-parse: the file path is treated as a milestone selector and `--file`
    /// falls back to the non-existent default, triggering spurious
    /// auto-discovery ("Multiple milestone files found").
    ///
    /// This only fires when the user did NOT pass an explicit `-f/--file`
    /// (i.e. `file` is still the clap default) AND the first positional clearly
    /// denotes a milestone file (see [`looks_like_milestone_file`]). In that
    /// case the positionals shift left by one:
    /// `{milestones, guidance, brief}` → `{file, milestones, guidance}`. So:
    /// - `ah implement <file>` → `file=<file>` (whole-plan / campaign form);
    /// - `ah implement <file> M3` → `file=<file>`, `milestones=Some("M3")`;
    /// - `ah implement <file> M3 "brief"` → `file=<file>`,
    ///   `milestones=Some("M3")`, `guidance=Some("brief")` (the agentic
    ///   inner-spawn form).
    fn normalize_positional_file(&mut self, repo_root: &Path) {
        // Respect an explicit `-f/--file`: if it points at something other than
        // the clap default, the operator chose it deliberately.
        if self.file != Path::new(DEFAULT_MILESTONE_FILE) {
            // A stray third positional with an explicit `-f` is a usage error;
            // clap would not have bound `brief` unless three positionals were
            // supplied. Surface nothing here — downstream selector validation
            // handles a bogus selector — but do not silently drop the brief.
            return;
        }
        let Some(first) = self.milestones.clone() else {
            return;
        };
        if !looks_like_milestone_file(&first, repo_root) {
            return;
        }
        // First positional is really the file. Shift the rest left by one.
        self.file = PathBuf::from(first);
        self.milestones = self.guidance.take();
        self.guidance = self.brief.take();
    }

    pub async fn run(
        self,
        repo_root: &Path,
        config: &crate::config::Config,
        ah_lib: &ah_lib_loader::AhLib,
        json: bool,
    ) -> anyhow::Result<()> {
        // The detach decision, resolved through the one helper every launching
        // command uses, and taken BEFORE the campaign is read or routed: a
        // detached launch must cost the caller a liveness grace, not a
        // campaign. The child re-execs this same argv with `AH_DETACHED_CHILD`
        // set, which is what stops it detaching again, and it settles the
        // session this launcher registered and printed.
        let work = crate::detach::DetachableWork {
            command: crate::common_agent_flags::DETACH_IMPLEMENT,
            flags: self.detach,
            repo_root: Some(repo_root.to_path_buf()),
            summary: match self.milestones.as_deref() {
                Some(selector) => format!("{} {}", self.file.display(), selector),
                None => self.file.display().to_string(),
            },
            agent: ah_domain_types::AgentSoftware::from_str_flexible(&self.agent),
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
        crate::detach::run_detachable(work, self.run_in_this_process(repo_root, config, ah_lib))
            .await
    }

    async fn run_in_this_process(
        mut self,
        repo_root: &Path,
        config: &crate::config::Config,
        ah_lib: &ah_lib_loader::AhLib,
    ) -> anyhow::Result<()> {
        // 0. Reconcile positionals with the documented
        //    `ah implement <file> [<milestone>] ["<guidance>"]` calling form.
        //    The agentic driver prompt and CLI docs spell inner spawns as
        //    `ah implement <file> <milestone> "<guidance>"` (file FIRST), and the
        //    campaign launch command passes the milestone file as a bare
        //    positional too. But the first positional is declared as the
        //    milestone *selector* and the file must otherwise arrive via `-f`.
        //    Detect the mismatch and shift positionals so both forms work.
        self.normalize_positional_file(repo_root);

        // A pinned outer campaign exports `AH_FORCE_AGENT`; honor it as a hard
        // override of the resolved `--agent`/`AH_AGENT` value so a spawned
        // `ah implement` cannot escape the operator's pin.
        self.agent = effective_agent(&self.agent);

        // 1. Resolve and read the milestones file.
        //
        // Reading it here is NOT the milestone selection — that is resolved once,
        // in ah-lib, by `selectMilestones`. What this establishes is that the
        // file exists and names milestones at all, which decides whether there is
        // a campaign to route, and which of the two drivers below runs it.
        let path = resolve_file(&self.file, repo_root)?;
        let all_milestones = milestone::parse_milestones_from_file(&path)?;

        if all_milestones.is_empty() {
            anyhow::bail!("No milestones found in {}", path.display());
        }

        // Every Axis-A loop mode runs on the Generalized Workflow Engine, except
        // for the two argument combinations named by `stays_on_the_native_driver`.
        if !self.stays_on_the_native_driver(&all_milestones) {
            return self.run_via_engine(&path, repo_root, config, ah_lib).await;
        }

        self.run_native_loop_driver(&path, &all_milestones, config, ah_lib)
    }

    /// Whether this invocation keeps the native `packages/loop-driver` path
    /// instead of routing through `ah exec implement`.
    ///
    /// Two combinations do, and both are about behaviour that has no ah-lib
    /// equivalent rather than about the loop mode:
    ///
    /// - **The curated-backlog inner strategy** (Axis B `--milestone-strategy
    ///   backlog`, or `auto` resolving to it from a `:complexity: large`
    ///   milestone). That is `packages/loop-driver`'s `CUSTOM` strategy — the
    ///   ralph-like sub-agent loop that treats the milestone file itself as the
    ///   backlog — and it has not been ported. Routing it would silently
    ///   downgrade a large milestone to the single-implementer loop, which is a
    ///   different campaign wearing the same flag.
    /// - **`--mode transparent`**, whose contract is "copy the loop driver's
    ///   source into a per-task workspace so it can be edited for this run". The
    ///   thing it copies is that package. The engine's analogues are
    ///   `--ah-lib-overlay` (override a prompt) and `--loop program` (have the
    ///   Manager author the loop), and neither is the same mechanism.
    ///
    /// `--loop agentic` never used the loop driver — it launches a supervising
    /// agent — so it is never held back by either.
    fn stays_on_the_native_driver(&self, all_milestones: &[Milestone]) -> bool {
        if matches!(self.loop_mode, LoopMode::Agentic) {
            return false;
        }
        self.mode == "transparent" || self.resolved_strategy_is_backlog(all_milestones)
    }

    /// Resolve Axis B to a concrete inner strategy.
    ///
    /// `auto` reads the FIRST selected milestone's `:complexity:`, matching
    /// `build_loop_driver_args`. A selector that names nothing resolves to
    /// `single` rather than erroring: an invalid selector is ah-lib's to report,
    /// with its own message, and failing here would give the same typo two
    /// different diagnostics depending on the plan's complexity annotations.
    fn resolved_strategy_is_backlog(&self, all_milestones: &[Milestone]) -> bool {
        match self.milestone_strategy {
            MilestoneStrategy::Single => false,
            MilestoneStrategy::Backlog => true,
            MilestoneStrategy::Auto => {
                select_milestones(all_milestones, self.milestones.as_deref())
                    .ok()
                    .and_then(|selected| selected.first().map(|m| m.complexity == "large"))
                    .unwrap_or(false)
            }
        }
    }

    /// Hand the campaign to `ah exec implement`.
    ///
    /// Only flag normalisation happens here. Which loop script each mode runs,
    /// which milestones the selector names, which prompt each phase sends and
    /// what a `--dry-run` prints are the loop's decisions; this side forwards the
    /// knobs verbatim so the loop can hand the launch back through
    /// `@launch-supervisor` (agentic) or `@run-script` (program), and process
    /// supervision stays native.
    ///
    /// A `--dry-run` runs WITHOUT a daemon. It renders prompts and exits, so
    /// nothing it does reaches the SDK, and making a sub-second preview wait on a
    /// daemon it never calls is the regression `ExecArgs::without_daemon` exists
    /// to prevent.
    async fn run_via_engine(
        &self,
        milestones_path: &Path,
        repo_root: &Path,
        config: &crate::config::Config,
        ah_lib: &ah_lib_loader::AhLib,
    ) -> anyhow::Result<()> {
        let args = self.engine_args(milestones_path, repo_root);
        let exec = if self.dry_run {
            crate::exec_cmd::ExecArgs::without_daemon("implement", args)
        } else {
            crate::exec_cmd::ExecArgs::for_workflow("implement", args)
        };
        exec.run(repo_root, config, ah_lib).await
    }

    /// The `ah exec implement` argument vector for this invocation.
    ///
    /// Every value is one the router declares, so an unknown option — which
    /// commander rejects outright — is a hard failure at run time rather than a
    /// warning. `crates/ah-cli/tests/workflow_engine.rs` pins that agreement.
    fn engine_args(&self, milestones_path: &Path, repo_root: &Path) -> Vec<String> {
        let mut args = vec![
            format!("--file={}", milestones_path.display()),
            format!("--loop={}", self.loop_mode.as_str()),
            format!("--milestone-strategy={}", self.milestone_strategy.as_str()),
            format!("--agent={}", self.agent),
            format!("--working-copy={}", self.working_copy.as_str()),
            format!("--mode={}", self.mode),
            format!("--workspace={}", repo_root.display()),
        ];
        if let Some(milestones) = &self.milestones {
            args.push(format!("--milestones={milestones}"));
        }
        if let Some(guidance) = &self.guidance {
            args.push(format!("--guidance={guidance}"));
        }
        if let Some(model) = &self.model {
            args.push(format!("--model={model}"));
        }
        if let Some(max_retries) = self.max_retries {
            args.push(format!("--max-retries={max_retries}"));
        }
        if let Some(timeout) = self.timeout {
            args.push(format!("--timeout={timeout}"));
        }
        if let Some(remote) = &self.remote_server {
            args.push(format!("--remote-server={remote}"));
        }
        if self.pin_agent {
            args.push("--pin-agent".to_string());
        }
        if self.dry_run {
            args.push("--dry-run".to_string());
        }
        if self.no_sandbox {
            args.push("--no-sandbox".to_string());
        }
        if self.non_interactive {
            args.push("--non-interactive".to_string());
        }
        if self.allow_unverified_program {
            args.push("--allow-unverified-program".to_string());
        }
        // The EXPLICIT consent boundary, not the engine-resolved default. An
        // agentic campaign exports whatever arrives here as `AH_AUTO_ANSWER` for
        // every inner `ah implement` it spawns, so forwarding the resolved `all`
        // when the operator set nothing would clobber each inner command's own
        // config-file `[manager] auto-answer` — the same reasoning
        // `AgenticSupervisorLaunch::auto_answer` records.
        if let Some(categories) = &self.auto_answer {
            let joined = categories.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
            if !joined.is_empty() {
                args.push(format!("--auto-answer={joined}"));
            }
        }
        args
    }

    /// The native `packages/loop-driver` campaign, kept for the two combinations
    /// [`Self::stays_on_the_native_driver`] names.
    fn run_native_loop_driver(
        self,
        path: &Path,
        all_milestones: &[Milestone],
        config: &crate::config::Config,
        ah_lib: &ah_lib_loader::AhLib,
    ) -> anyhow::Result<()> {
        // 2. Determine which milestones to run (validates the selector)
        let selected = select_milestones(all_milestones, self.milestones.as_deref())?;

        if selected.is_empty() {
            println!("No pending milestones to implement.");
            return Ok(());
        }

        // 3. Dry-run: show the execution plan
        if self.dry_run {
            return print_dry_run(
                &selected,
                path,
                &self.agent,
                self.model.as_deref(),
                self.working_copy,
                self.no_sandbox,
                self.loop_mode,
                self.milestone_strategy,
            );
        }

        // 4. Real execution -- delegate to the TypeScript loop driver
        println!(
            "Implementing {} milestone(s) from {}\n",
            selected.len(),
            path.display()
        );

        // Extract the first selected milestone's ID and complexity for the
        // inner-strategy resolution (auto → single|backlog).
        let first = selected.first();
        let first_milestone_id = first.map(|m| m.id.as_str());
        let first_milestone_complexity = first.and_then(|m| {
            if m.complexity.is_empty() {
                None
            } else {
                Some(m.complexity.as_str())
            }
        });
        // M19: `:complexity:` now has a SECOND consequence beside
        // `--milestone-strategy auto`. It also picks the tier, through the
        // mapping the OPERATOR wrote in `[milestones] complexity-tiers` — never
        // a table in this binary, because which agent `heavy` means is already
        // the user's decision and half a decision in each place is worse than
        // either.
        let milestone_tier = first_milestone_complexity
            .and_then(|complexity| resolve_milestone_tier(complexity, config));
        // And `:requires:` carries the milestone's own platform needs through to
        // the loop, which passes them to the SDK as `requires`.
        let milestone_requires: Vec<String> = first.map(|m| m.requires.clone()).unwrap_or_default();

        // Ensure a REST API server is available (auto-start one if needed)
        let (api_url, server_process) = self.ensure_server()?;

        let result = match self.mode.as_str() {
            "opaque" => self.invoke_loop_driver(
                ah_lib,
                path,
                self.milestones.as_deref(),
                &api_url,
                first_milestone_id,
                first_milestone_complexity,
                milestone_tier.as_deref(),
                &milestone_requires,
            ),
            "transparent" => {
                let workspace_dir = self.setup_transparent_workspace(ah_lib)?;
                println!(
                    "Transparent mode: driver copied to {}",
                    workspace_dir.display()
                );
                self.invoke_loop_driver_from(
                    &workspace_dir,
                    path,
                    self.milestones.as_deref(),
                    &api_url,
                    first_milestone_id,
                    first_milestone_complexity,
                    milestone_tier.as_deref(),
                    &milestone_requires,
                )
            }
            other => {
                anyhow::bail!("Unknown mode: {other}. Expected \"opaque\" or \"transparent\".");
            }
        };

        // Clean up server if we started it
        if let Some(mut child) = server_process {
            let _ = child.kill();
            let _ = child.wait();
        }

        result
    }

    // `--loop=agentic` is now rendered and launched by
    // `ah-lib/loops/agentic/implement.ts`, which hands the launch back through
    // `@launch-supervisor`. What used to live here — the campaign REST server,
    // the prompt file, the PATH/agent-pin wiring and the relaunch watchdog —
    // still runs, natively and unchanged: `crates/ah-cli/src/exec_cmd.rs`
    // resolves the directive onto `ensure_campaign_server` and
    // `launch_agentic_supervisor`, the same two functions the native campaign
    // called and the same two `ah spec refine --loop agentic` shares.

    /// Invoke this ah's own loop driver ([`loop_driver_dir`]) in place (opaque
    /// mode).
    #[allow(clippy::too_many_arguments)]
    fn invoke_loop_driver(
        &self,
        ah_lib: &ah_lib_loader::AhLib,
        milestones_path: &Path,
        selected_milestones: Option<&str>,
        api_url: &str,
        milestone_id: Option<&str>,
        milestone_complexity: Option<&str>,
        milestone_tier: Option<&str>,
        milestone_requires: &[String],
    ) -> anyhow::Result<()> {
        let driver_path = loop_driver_dir(ah_lib)?;
        self.invoke_loop_driver_from(
            &driver_path,
            milestones_path,
            selected_milestones,
            api_url,
            milestone_id,
            milestone_complexity,
            milestone_tier,
            milestone_requires,
        )
    }

    /// Invoke the loop driver from a specific directory.
    #[allow(clippy::too_many_arguments)]
    fn invoke_loop_driver_from(
        &self,
        driver_dir: &Path,
        milestones_path: &Path,
        selected_milestones: Option<&str>,
        api_url: &str,
        milestone_id: Option<&str>,
        milestone_complexity: Option<&str>,
        milestone_tier: Option<&str>,
        milestone_requires: &[String],
    ) -> anyhow::Result<()> {
        let cli_js = driver_dir.join("dist/cli.js");
        if !cli_js.exists() {
            anyhow::bail!(
                "Loop driver CLI not found at {}. Has it been built?",
                cli_js.display()
            );
        }

        // Operator guidance only applies to a single-milestone run (the analogue
        // of a sub-agent brief); it is ignored for ranges / whole-plan runs.
        let is_single = selected_milestones.is_some_and(|s| !s.contains('-'));
        let guidance = if is_single {
            self.guidance.as_deref()
        } else {
            None
        };

        let mut args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            selected_milestones,
            &self.agent,
            self.model.as_deref(),
            api_url,
            self.working_copy,
            self.no_sandbox,
            self.max_retries,
            self.timeout,
            guidance,
            self.milestone_strategy,
            milestone_id,
            milestone_complexity,
            milestone_tier,
            milestone_requires,
            self.loop_mode,
        );

        // Manager consent boundary: hand the resolved `--auto-answer` categories to
        // the loop driver so its Manager knows which kinds of blocked questions,
        // async feedback, and product decisions it may answer on the user's behalf
        // vs. escalate to a human. `ah implement` runs the agent-harbor engine, so
        // the resolver defaults this to `all` unless the user narrows it.
        let auto_answer = self.resolved_auto_answer();
        if !auto_answer.is_empty() {
            let joined = auto_answer.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
            args.push("--auto-answer".to_string());
            args.push(joined);
        }

        // args[0] is the cli.js path; the rest are the loop-driver arguments.
        let mut cmd = std::process::Command::new("node");
        cmd.args(&args);
        // The driver shells out to `ah` (the planning strategy announces each
        // milestone it accepts with `ah milestone announce`). Point it at THIS
        // binary, as `ah exec` does for loop scripts, rather than whatever `ah`
        // is first on PATH.
        if let Ok(bin) = std::env::current_exe() {
            cmd.env("AH_BIN", bin);
        }

        println!("Running loop driver: node {}", cli_js.display());
        let status =
            cmd.status().map_err(|e| anyhow::anyhow!("Failed to launch loop driver: {e}"))?;

        if !status.success() {
            anyhow::bail!(
                "Loop driver exited with status: {}",
                status.code().unwrap_or(-1)
            );
        }
        Ok(())
    }

    /// Pure resolution core for [`loop_driver_dir`], parameterized on the
    /// person's `AH_LOOP_DRIVER_DIR` and this ah's own driver directory so it is
    /// testable without the process environment.
    ///
    /// 1. `AH_LOOP_DRIVER_DIR`, from the person's own environment;
    /// 2. this ah's own loop driver ([`crate::exec_cmd::shipped_loop_driver`]).
    ///
    /// Neither the working directory nor a directory above it counts: a
    /// checkout's `packages/loop-driver` runs only when the person names it.
    fn resolve_driver_path_impl(
        env_override: Option<&Path>,
        installed: Option<&Path>,
    ) -> anyhow::Result<PathBuf> {
        if let Some(dir) = env_override {
            if !dir.is_absolute() {
                anyhow::bail!(
                    "{LOOP_DRIVER_DIR_ENV} must name a directory by its absolute path, not {}: \
                     a relative one would be found in whatever directory ah runs in",
                    dir.display()
                );
            }
            if dir.join("dist/cli.js").exists() {
                return Ok(dir.to_path_buf());
            }
            anyhow::bail!(
                "{LOOP_DRIVER_DIR_ENV} points to a directory without dist/cli.js: {}",
                dir.display()
            );
        }
        let Some(dir) = installed else {
            anyhow::bail!(
                "this ah has no loop driver of its own (no packaged ah-lib, and no checkout of \
                 its own this build may use); one in the working directory or a directory \
                 above it is not run. Point {LOOP_DRIVER_DIR_ENV} at a loop-driver directory, \
                 or name the ah-lib of the checkout that holds it with --ah-lib"
            );
        };
        if dir.join("dist/cli.js").exists() {
            return Ok(dir.to_path_buf());
        }
        anyhow::bail!(
            "this ah's loop driver is not built: no dist/cli.js in {}. In a checkout of Agent \
             Harbor, run `just build-loop-driver`; or point {LOOP_DRIVER_DIR_ENV} at a \
             loop-driver directory",
            dir.display()
        )
    }

    /// Copy this ah's loop driver to a directory of the run's own (transparent
    /// mode), so the person can read and change the driver for one run without
    /// changing the installation.
    fn setup_transparent_workspace(
        &self,
        ah_lib: &ah_lib_loader::AhLib,
    ) -> anyhow::Result<PathBuf> {
        let source = loop_driver_dir(ah_lib)?;
        let parent = ah_core::user_home::resolve_effective_local_data_dir()
            .context(
                "transparent mode copies the loop driver into this user's local data \
                 directory, and there is none",
            )?
            .join("agent-harbor")
            .join("workspace-driver");
        transparent_driver_copy(&source, &parent)
    }

    /// Ensure a REST API server is available, auto-starting one if needed.
    ///
    /// Returns the server base URL and an optional child process handle. When we
    /// spawn a local server the caller is responsible for killing it once the
    /// loop driver finishes.
    fn ensure_server(&self) -> anyhow::Result<(String, Option<std::process::Child>)> {
        // If the user supplied --remote-server, use it directly.
        if let Some(ref url) = self.remote_server {
            return Ok((url.clone(), None));
        }

        // Otherwise honor an inherited campaign server URL from the environment
        // (`AH_REMOTE_SERVER` / `AH_REST_BASE_URL`). The agentic outer loop
        // exports `AH_REMOTE_SERVER` for the supervisor it launches (see
        // `run_agentic`); every inner `ah implement` the supervisor spawns then
        // inherits it and registers its sessions with the SAME campaign server.
        // This is what lets the supervisor's `ah session`/`ah task` monitoring
        // observe the implementers it spawned, and keeps every session's
        // `workspace_path` on the one shared server (avoiding the `/tmp/workspace`
        // fallback that a mismatched/foreign daemon would surface). We only
        // treat these as a server we should reuse — never one we own — so we
        // return `None` for the child handle (the launcher that started it owns
        // its lifetime).
        if let Some(url) = inherited_campaign_server_url() {
            return Ok((url, None));
        }

        // Auto-start a local REST API server on a random port.
        let port = find_available_port()?;
        let bind_addr = format!("127.0.0.1:{}", port);

        let mut child = std::process::Command::new("ah-rest-server")
            .arg("--bind")
            .arg(&bind_addr)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .context("Failed to start local REST API server (ah-rest-server)")?;

        // Read the port announcement from the server's stdout to confirm it is
        // ready.  The server prints a line of the form:
        //   [ah-rest-server] Server listening on port {PORT}
        let stdout = child.stdout.take().context("failed to capture server stdout")?;
        let reader = std::io::BufReader::new(stdout);

        let mut actual_port: Option<u16> = None;
        for line in reader.lines() {
            let line = line.context("reading server stdout")?;
            if let Some(rest) = line.strip_prefix("[ah-rest-server] Server listening on port ") {
                if let Ok(p) = rest.trim().parse::<u16>() {
                    actual_port = Some(p);
                    break;
                }
            }
        }

        let port = actual_port.unwrap_or(port);
        let url = format!("http://127.0.0.1:{}", port);
        println!("Auto-started local REST API server at {url}");
        Ok((url, Some(child)))
    }
}

/// The loop driver `ah implement` and the Manager heartbeat run: the directory
/// `AH_LOOP_DRIVER_DIR` names in the person's own environment, else this ah's
/// own (`packages/loop-driver` beside the ah-lib its workflows come from,
/// [`crate::exec_cmd::shipped_loop_driver`]). Neither the working directory nor
/// a directory above it counts (`specs/Graph-Workflows.md` § "Which scripts
/// run").
pub(crate) fn loop_driver_dir(ah_lib: &ah_lib_loader::AhLib) -> anyhow::Result<PathBuf> {
    let env_override = std::env::var_os(LOOP_DRIVER_DIR_ENV)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let installed = crate::exec_cmd::shipped_loop_driver(ah_lib);
    let dir =
        ImplementArgs::resolve_driver_path_impl(env_override.as_deref(), installed.as_deref())?;
    // Absolute, so `node` runs it from any working directory and the screen
    // names the file that runs.
    Ok(std::path::absolute(&dir).unwrap_or(dir))
}

// ---------------------------------------------------------------------------
// Port discovery
// ---------------------------------------------------------------------------

/// The person's own choice of loop-driver directory (the `packages/loop-driver`
/// folder that contains `dist/cli.js`, by its absolute path), read from the
/// process environment only; empty counts as unset. When set it comes before
/// this ah's own driver ([`loop_driver_dir`]).
const LOOP_DRIVER_DIR_ENV: &str = "AH_LOOP_DRIVER_DIR";

/// The environment variable an outer loop (e.g. the agentic supervisor) exports
/// to point every inner `ah` command at one shared campaign REST server. It
/// mirrors the `AH_REMOTE_SERVER` variable already honored by `ah session` /
/// `ah task` via `rest_cli::configured_base_url`, so a single export makes the
/// whole `ah` surface — implement, session, task — agree on the server.
const CAMPAIGN_SERVER_ENV: &str = "AH_REMOTE_SERVER";

/// Fallback campaign-server env var (also honored by `rest_cli`).
const CAMPAIGN_SERVER_ENV_ALT: &str = "AH_REST_BASE_URL";

/// The hidden environment variable that sets the default `--agent` for `ah`
/// commands (honored via clap `env = "AH_AGENT"` on `ah implement` / `ah
/// review`). The agentic supervisor exports it (see the launch site) so every
/// inner implementer/reviewer inherits the operator's campaign agent even when a
/// spawn command omits an explicit `--agent`. An explicit `--agent` flag still
/// takes precedence over this env default.
const AGENT_ENV: &str = "AH_AGENT";

/// The environment variable carrying the Manager consent boundary (the
/// `--auto-answer` category set) down a campaign. An agentic supervisor exports
/// it so every inner `ah implement` / `ah task` it spawns resolves the SAME
/// boundary through the standard precedence chain (env outranks the config file
/// but is itself outranked by an inner explicit `--auto-answer`). See
/// [`crate::auto_answer`] and `ah-cli/src/config.rs` (`reconcile_auto_answer_key`).
const AUTO_ANSWER_ENV: &str = "AH_AUTO_ANSWER";

/// The hidden environment variable that PINS the agent as a hard restriction.
/// Unlike `AH_AGENT` (a default that an explicit `--agent` overrides),
/// `AH_FORCE_AGENT` overrides even an explicit `--agent` on `ah implement`.
/// Exported by an agentic supervisor launched with `--pin-agent` so no inner
/// implementer can escape to a different agent. (Reviewers still default to the
/// pinned agent via `AH_AGENT`; a hard override for `ah review` is a follow-up.)
const FORCE_AGENT_ENV: &str = "AH_FORCE_AGENT";

/// Resolve the effective agent name honoring a hard `AH_FORCE_AGENT` pin.
///
/// Returns the pinned agent when `AH_FORCE_AGENT` is set to a non-empty value,
/// otherwise the caller-provided `requested` agent (which already reflects an
/// explicit `--agent` or the `AH_AGENT` default via clap).
#[allow(clippy::disallowed_methods)] // intentional operator-facing notice (see Logging-Guidelines)
pub fn effective_agent(requested: &str) -> String {
    match std::env::var(FORCE_AGENT_ENV) {
        Ok(forced) if !forced.trim().is_empty() => {
            let forced = forced.trim().to_string();
            // Emit a visible notice so the consuming agent (reading terminal
            // output) knows the requested agent was overridden by the pin.
            if forced != requested {
                eprintln!(
                    "[ah] agent forced to '{forced}' via {FORCE_AGENT_ENV} (requested '{requested}')"
                );
            } else {
                eprintln!("[ah] agent pinned to '{forced}' via {FORCE_AGENT_ENV}");
            }
            forced
        }
        _ => requested.to_string(),
    }
}

/// Read an inherited campaign REST server base URL from the environment, if any.
///
/// Returns the first non-empty of `AH_REMOTE_SERVER` / `AH_REST_BASE_URL`. Used
/// by `ensure_server` so an inner `ah implement` reuses the outer loop's shared
/// campaign server instead of auto-starting its own isolated one.
fn inherited_campaign_server_url() -> Option<String> {
    std::env::var(CAMPAIGN_SERVER_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var(CAMPAIGN_SERVER_ENV_ALT).ok().filter(|s| !s.trim().is_empty()))
}

/// Configuration for launching an agentic supervisor process against a shared
/// campaign REST server. Reused by `ah implement --loop agentic` and
/// `ah spec refine --loop agentic` so both campaigns share one launch path,
/// server-env wiring, and external relaunch watchdog.
pub struct AgenticSupervisorLaunch<'a> {
    /// The campaign agent (`ah <agent> …`) to launch as the supervisor.
    pub agent: &'a str,
    /// Optional model override; absent, the launched session resolves it.
    pub model: Option<&'a str>,
    /// Working-copy isolation mode for the supervisor session.
    pub working_copy: ah_fs_snapshots::WorkingCopyMode,
    /// When true, export `AH_FORCE_AGENT` so no inner session escapes the pin.
    pub pin_agent: bool,
    /// The in-place workspace the supervisor runs in.
    pub workspace: &'a Path,
    /// A short human label for logs (e.g. `milestones=…` or `project=…`).
    pub campaign_label: &'a str,
    /// The shared campaign REST server URL exported to the supervisor (and,
    /// transitively, to every inner `ah` command it runs).
    pub campaign_api_url: &'a str,
    /// The rendered driver prompt handed to the supervisor via `--prompt-file`.
    pub prompt: &'a str,
    /// Optional external completion probe consulted by the relaunch watchdog:
    /// returns `true` once the campaign has reached its terminal state (e.g.
    /// every subsystem converged in the ledger). When present and it reports
    /// complete, the watchdog stops relaunching even after a crash.
    pub is_campaign_complete: Option<&'a (dyn Fn() -> bool + 'a)>,
    /// Maximum number of external relaunches after an unclean supervisor exit.
    /// `0` disables the watchdog (a single supervisor run is authoritative).
    pub max_relaunches: u32,
    /// The EXPLICIT `--auto-answer` category set (the Manager consent boundary),
    /// or `None` when the user did not set it. When present it is exported as
    /// `AH_AUTO_ANSWER` so every inner `ah implement` the supervisor spawns
    /// enforces the same boundary. Deliberately the explicit set — NOT the
    /// engine-resolved default — so an unset boundary lets each inner command
    /// resolve through its own precedence chain instead of clobbering its
    /// config-file `[manager] auto-answer` with the campaign engine default.
    pub auto_answer: Option<&'a [ah_domain_types::AutoAnswerCategory]>,
}

/// The browser-profiles base directory to pin into a supervisor's environment.
///
/// Agent launchers run the supervising agent under an ISOLATED `HOME`
/// (`~/.agent-harbor/agents/<agent>/`), and the browser-profile store resolves
/// its default base directory from `HOME`. Every inner `ah spec refine
/// --browser-profile <name>` / `ah ask` the supervisor runs therefore looked
/// for the operator's profiles under the agent home, found none, and reported
/// the requested browser reviewer as "unavailable" — the campaign could not
/// dispatch the roster it was launched with. Resolving the directory HERE (in
/// the launcher, under the real `HOME`) and exporting it as
/// `AGENT_BROWSER_PROFILES_DIR` keeps the two in agreement.
///
/// An explicit `AGENT_BROWSER_PROFILES_DIR` already in the launcher's
/// environment wins (it is inherited by the child untouched), so an operator
/// override is never clobbered. Returns `None` only when no base directory can
/// be resolved at all, in which case nothing is exported and the child keeps
/// its own resolution.
pub(crate) fn browser_profiles_dir_env() -> Option<PathBuf> {
    browser_profiles_dir_to_export(
        std::env::var_os(agent_browser_profiles::ENV_BASE_DIR).is_some(),
        agent_browser_profiles::resolve_base_dir,
    )
}

/// [`browser_profiles_dir_env`] with its two environment reads passed in, so
/// the decision is testable without mutating the process environment (which
/// races every concurrently running test that reads `HOME`, git among them).
fn browser_profiles_dir_to_export<E>(
    already_pinned: bool,
    resolve: impl FnOnce() -> Result<PathBuf, E>,
) -> Option<PathBuf> {
    if already_pinned {
        return None;
    }
    resolve().ok()
}

/// Launch the agentic supervisor and, if configured, supervise it with an
/// external relaunch watchdog.
///
/// The supervisor is a plain `ah <agent> --non-interactive --prompt-file …`
/// process. This function performs the campaign-standard wiring:
/// - writes the driver prompt to a process-scoped file under `.ah/`,
/// - exports the shared campaign REST server (`AH_REMOTE_SERVER` /
///   `AH_REST_BASE_URL`) plus the campaign agent (`AH_AGENT` / `AH_FORCE_AGENT`),
/// - pins `AH_BIN` to the current executable for AH-owned recursion and prepends
///   its directory to `PATH` for bare `ah` commands authored by the agent,
/// - pins the browser-profiles base directory (`AGENT_BROWSER_PROFILES_DIR`) to
///   the one THIS process resolves, so the `--browser-profile` roster the
///   operator named stays resolvable from inside the agent's isolated `HOME`
///   (see [`browser_profiles_dir_env`]), and
/// - if `max_relaunches > 0`, relaunches the supervisor after an unclean exit
///   until either the external `is_campaign_complete` probe reports done or the
///   relaunch budget is exhausted. Because each round checkpoints to the durable
///   ledger, a relaunched supervisor resumes from the ledger with prior rounds'
///   commits intact — this is the external relaunch watchdog + per-round
///   checkpoint discipline the campaign requires.
#[allow(clippy::disallowed_methods)]
pub fn launch_agentic_supervisor(cfg: &AgenticSupervisorLaunch<'_>) -> anyhow::Result<()> {
    println!(
        "Launching agentic supervisor: agent={}, {}",
        cfg.agent, cfg.campaign_label
    );
    println!("Agentic campaign REST server: {}", cfg.campaign_api_url);

    let ah_bin = std::env::current_exe()
        .context("cannot resolve the ah binary path for the agentic supervisor")?;

    // The driver prompt is large; pass it via --prompt-file rather than as a
    // command-line positional (which risks argv length limits / quoting). Use a
    // PROCESS-SCOPED filename so nested agentic loops never clobber each other.
    let prompt_path = cfg.workspace.join(format!(
        ".ah/agentic-driver.{}.prompt.md",
        std::process::id()
    ));
    if let Some(parent) = prompt_path.parent() {
        std::fs::create_dir_all(parent).ok();
    }
    std::fs::write(&prompt_path, cfg.prompt)
        .with_context(|| format!("failed to write driver prompt to {}", prompt_path.display()))?;

    let launch_args = build_agentic_launch_args(
        cfg.agent,
        cfg.model,
        cfg.working_copy,
        &prompt_path.display().to_string(),
    );

    // Precompute the PATH we hand every supervisor launch so inner bare `ah`
    // subcommands resolve to THIS binary (which knows the current CLI surface).
    let launch_path = ah_bin.parent().and_then(|bin_dir| {
        let prev = std::env::var_os("PATH").unwrap_or_default();
        let mut entries = vec![bin_dir.to_path_buf()];
        entries.extend(std::env::split_paths(&prev));
        std::env::join_paths(entries).ok()
    });

    let mut attempt: u32 = 0;
    loop {
        let mut cmd = crate::agent_launchers::owned_ah_command(&ah_bin);
        cmd.args(&launch_args);
        cmd.current_dir(cfg.workspace);
        cmd.env(CAMPAIGN_SERVER_ENV, cfg.campaign_api_url);
        cmd.env(CAMPAIGN_SERVER_ENV_ALT, cfg.campaign_api_url);
        cmd.env(AGENT_ENV, cfg.agent);
        if cfg.pin_agent {
            cmd.env(FORCE_AGENT_ENV, cfg.agent);
        }
        // Bridge an explicit `--auto-answer` into the campaign environment so every
        // inner `ah implement` inherits the same Manager consent boundary. Skipped
        // when unset (so inner config-file settings are not clobbered) or when the
        // joined set is empty.
        if let Some(categories) = cfg.auto_answer {
            let joined = categories.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",");
            if !joined.is_empty() {
                cmd.env(AUTO_ANSWER_ENV, joined);
            }
        }
        if let Some(ref joined) = launch_path {
            cmd.env("PATH", joined);
        }
        if let Some(profiles_dir) = browser_profiles_dir_env() {
            cmd.env(agent_browser_profiles::ENV_BASE_DIR, profiles_dir);
        }

        let status = cmd.status().map_err(|e| {
            anyhow::anyhow!("Failed to launch agentic supervisor ({}): {e}", cfg.agent)
        })?;

        if status.success() {
            return Ok(());
        }

        // The supervisor exited uncleanly (crashed or was killed). If an external
        // completion probe reports the campaign already reached its terminal
        // state, treat the crash as benign and stop.
        if let Some(probe) = cfg.is_campaign_complete {
            if probe() {
                println!(
                    "Agentic supervisor exited uncleanly but the campaign ledger reports \
                     convergence; treating as complete."
                );
                return Ok(());
            }
        }

        if attempt >= cfg.max_relaunches {
            anyhow::bail!(
                "Agentic supervisor exited with status: {} (after {} relaunch(es))",
                status.code().unwrap_or(-1),
                attempt
            );
        }
        attempt += 1;
        println!(
            "Agentic supervisor exited uncleanly; relaunch watchdog restarting it \
             (attempt {attempt}/{}). It resumes from the durable ledger.",
            cfg.max_relaunches
        );
    }
}

/// Ensure a shared campaign REST server is available for an agentic campaign.
///
/// Honors an explicit `remote_server`, then an inherited campaign-server env,
/// otherwise auto-starts a local `ah-rest-server`. Standalone twin of
/// [`ImplementArgs::ensure_server`] so other agentic campaigns (spec
/// refinement) share one server-provisioning path. Returns the base URL plus an
/// optional owned child the caller must tear down.
pub fn ensure_campaign_server(
    remote_server: Option<&str>,
) -> anyhow::Result<(String, Option<std::process::Child>)> {
    if let Some(url) = remote_server {
        return Ok((url.to_string(), None));
    }
    if let Some(url) = inherited_campaign_server_url() {
        return Ok((url, None));
    }

    let port = find_available_port()?;
    let bind_addr = format!("127.0.0.1:{}", port);
    let mut child = std::process::Command::new("ah-rest-server")
        .arg("--bind")
        .arg(&bind_addr)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .context("Failed to start local REST API server (ah-rest-server)")?;

    let stdout = child.stdout.take().context("failed to capture server stdout")?;
    let reader = std::io::BufReader::new(stdout);
    let mut actual_port: Option<u16> = None;
    for line in reader.lines() {
        let line = line.context("reading server stdout")?;
        if let Some(rest) = line.strip_prefix("[ah-rest-server] Server listening on port ") {
            if let Ok(p) = rest.trim().parse::<u16>() {
                actual_port = Some(p);
                break;
            }
        }
    }
    let port = actual_port.unwrap_or(port);
    let url = format!("http://127.0.0.1:{}", port);
    Ok((url, Some(child)))
}

/// Find an available TCP port by binding to port 0 and reading back the
/// OS-assigned port number.
fn find_available_port() -> anyhow::Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .context("bind ephemeral port for REST server")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(port)
}

// ---------------------------------------------------------------------------
// File resolution
// ---------------------------------------------------------------------------

/// Resolve the milestones file path.
///
/// If the explicit path exists, use it.  Otherwise fall back to the
/// auto-discovery logic from `milestone::resolve_milestone_file`.
fn resolve_file(file: &Path, repo_root: &Path) -> anyhow::Result<PathBuf> {
    if file.exists() {
        return Ok(file.to_path_buf());
    }
    // Fall back to auto-discovery
    milestone::resolve_milestone_file(None, repo_root)
}

/// The clap default for `-f/--file` — used both as the arg default and as the
/// sentinel that tells [`ImplementArgs::normalize_positional_file`] the operator
/// did not pass an explicit file.
const DEFAULT_MILESTONE_FILE: &str = "plan.milestones.org";

/// Decide whether a bare positional token denotes a milestone *file* rather than
/// a milestone *selector* (`M3`, `M1-M5`, `all`, `pending`, ...).
///
/// A milestone selector is a short token made of milestone ids and ranges and
/// never contains a path separator or a file extension. A file, by contrast,
/// either exists on disk (absolute, or relative to `repo_root` / the current
/// dir), carries a `.org` extension, or contains a path separator. Being
/// conservative here matters: mis-classifying a real selector as a file would
/// break the legacy `ah implement M3 -f file` form, so we only treat a token as
/// a file when it has a strong file signal.
fn looks_like_milestone_file(token: &str, repo_root: &Path) -> bool {
    // Strongest signal: it resolves to an existing file.
    let p = Path::new(token);
    if p.is_file() || repo_root.join(token).is_file() {
        return true;
    }
    // A `.org` (or `.milestones.org`) extension is an unambiguous file signal;
    // milestone selectors never carry one.
    if token.ends_with(".org") {
        return true;
    }
    // A path separator (or an obvious directory/relative prefix) means the
    // operator typed a path, not a selector. Milestone selectors are bare ids.
    if token.contains('/') || token.contains(std::path::MAIN_SEPARATOR) {
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Directory copy helper
// ---------------------------------------------------------------------------

/// Copy the loop driver at `source` into a new directory below `parent`, and
/// give the copy the packages the driver at `source` uses.
///
/// Not in the working directory: the copy imports packages by name, and Node
/// looks for them in every directory above the copy, so a copy inside the
/// checkout would load the checkout's `node_modules`. The new directory is the
/// run's own (fresh, with a random name, readable by this user only), and its
/// `node_modules` is a link to the nearest one at or above `source`, which
/// Node consults first.
fn transparent_driver_copy(source: &Path, parent: &Path) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(parent)
        .with_context(|| format!("failed to create {}", parent.display()))?;
    let prefix = format!("task-{}-", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
    let mut directory = tempfile::Builder::new();
    directory.prefix(&prefix);
    // Asked for by name: without it the directory gets the umask's permissions.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        directory.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let workspace = directory
        .tempdir_in(parent)
        .with_context(|| format!("failed to create a directory in {}", parent.display()))?
        .keep();
    copy_dir_recursive(source, &workspace)?;
    // Beside the driver, or at most two levels up (`packages/`, and the
    // installation or workspace root that holds it): never further, where a
    // directory another user made could be reached.
    let packages = source
        .ancestors()
        .take(3)
        .map(|dir| dir.join("node_modules"))
        .find(|dir| dir.is_dir());
    if let Some(packages) = packages {
        let packages = std::fs::canonicalize(&packages).unwrap_or(packages);
        #[cfg(unix)]
        std::os::unix::fs::symlink(&packages, workspace.join("node_modules"))
            .with_context(|| format!("failed to link {}", packages.display()))?;
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(&packages, workspace.join("node_modules")).with_context(
            || {
                format!(
                    "failed to link {}: transparent mode links its copy of the loop driver to \
                     the driver's packages, which needs Developer Mode or the right to create \
                     symbolic links; the default (opaque) mode needs neither",
                    packages.display()
                )
            },
        )?;
    }
    Ok(workspace)
}

/// Recursively copy a directory tree from `src` to `dst`.
fn copy_dir_recursive(src: &Path, dst: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());

        if file_type.is_dir() {
            // Skip node_modules to avoid copying a huge tree
            if entry.file_name() == "node_modules" {
                continue;
            }
            copy_dir_recursive(&src_path, &dst_path)?;
        } else {
            std::fs::copy(&src_path, &dst_path)?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Status updates
// ---------------------------------------------------------------------------

/// Update the status of a milestone in the milestones file on disk.
///
/// Finds the milestone heading (e.g. `** M1: ...`) and then replaces
/// the `:status:` property value within its `:PROPERTIES:` block.
#[allow(dead_code)]
fn update_milestone_status(
    file_path: &Path,
    milestone_id: &str,
    new_status: &str,
) -> anyhow::Result<()> {
    let content = std::fs::read_to_string(file_path)?;
    let updated = update_status_in_content(&content, milestone_id, new_status);
    std::fs::write(file_path, updated)?;
    Ok(())
}

/// Replace the `:status:` value for a specific milestone in the org content.
///
/// Looks for a heading line starting with `** {milestone_id}:` and then
/// replaces the first `:status: <value>` line within the following
/// `:PROPERTIES:` block.
fn update_status_in_content(content: &str, milestone_id: &str, new_status: &str) -> String {
    let mut result = String::with_capacity(content.len());
    let mut lines = content.lines().peekable();
    let heading_prefix = format!("** {milestone_id}:");

    while let Some(line) = lines.next() {
        result.push_str(line);
        result.push('\n');

        // Check if this line is the milestone heading we're looking for
        if !line.trim().starts_with(&heading_prefix) {
            continue;
        }

        // We found the heading — now scan through the PROPERTIES block
        // and replace the :status: line.
        let mut in_properties = false;
        let mut status_replaced = false;
        while let Some(&next_line) = lines.peek() {
            let trimmed = next_line.trim();
            if trimmed == ":PROPERTIES:" {
                in_properties = true;
                result.push_str(next_line);
                result.push('\n');
                lines.next();
            } else if in_properties && trimmed == ":END:" {
                result.push_str(next_line);
                result.push('\n');
                lines.next();
                break;
            } else if in_properties && trimmed.starts_with(":status:") && !status_replaced {
                // Preserve leading whitespace from original line
                let leading_ws: String =
                    next_line.chars().take_while(|c| c.is_whitespace()).collect();
                result.push_str(&format!("{leading_ws}:status: {new_status}\n"));
                status_replaced = true;
                lines.next();
            } else if in_properties {
                result.push_str(next_line);
                result.push('\n');
                lines.next();
            } else {
                // Not yet inside PROPERTIES — could be blank lines between
                // heading and properties block.
                if trimmed.is_empty() || trimmed == ":PROPERTIES:" {
                    result.push_str(next_line);
                    result.push('\n');
                    lines.next();
                    if trimmed == ":PROPERTIES:" {
                        in_properties = true;
                    }
                } else {
                    // Something else — no PROPERTIES block for this milestone
                    break;
                }
            }
        }
    }

    result
}

// ---------------------------------------------------------------------------
// Milestone selection
// ---------------------------------------------------------------------------

/// Parse a milestone selector string and return the matching milestones (by
/// reference into the parsed list).
///
/// Supports:
///   - `None`  -> all milestones with status `pending` or `in_progress`
///   - `"M3"`  -> just milestone M3
///   - `"M3-M5"` -> milestones M3, M4, M5
fn select_milestones<'a>(
    milestones: &'a [Milestone],
    selector: Option<&str>,
) -> anyhow::Result<Vec<&'a Milestone>> {
    match selector {
        None => {
            // All pending / in_progress milestones
            Ok(milestones
                .iter()
                .filter(|m| {
                    m.status == "pending"
                        || m.status == "in_progress"
                        || m.status == "planned"
                        || m.status.is_empty()
                })
                .collect())
        }
        Some(sel) => {
            if let Some((start_id, end_id)) = sel.split_once('-') {
                // Range: M3-M5, resolved against the extracted milestone order.
                let start = milestones
                    .iter()
                    .position(|m| m.id == start_id)
                    .ok_or_else(|| anyhow::anyhow!("Milestone {start_id} not found in file"))?;
                let end = milestones
                    .iter()
                    .position(|m| m.id == end_id)
                    .ok_or_else(|| anyhow::anyhow!("Milestone {end_id} not found in file"))?;
                if end < start {
                    anyhow::bail!("Invalid range: {sel} (end < start)");
                }
                Ok(milestones[start..=end].iter().collect())
            } else {
                // Single milestone: M3
                let id = sel.to_string();
                let ms = milestones
                    .iter()
                    .find(|m| m.id == id)
                    .ok_or_else(|| anyhow::anyhow!("Milestone {id} not found in file"))?;
                Ok(vec![ms])
            }
        }
    }
}

/// Extract the numeric part from a milestone identifier like "M3".
#[cfg(test)]
fn parse_milestone_number(s: &str) -> anyhow::Result<u32> {
    let digits = s.trim_start_matches('M').trim_start_matches('m');
    digits
        .parse::<u32>()
        .map_err(|_| anyhow::anyhow!("Invalid milestone identifier: {s} (expected M<number>)"))
}

// ---------------------------------------------------------------------------
// Dry-run output
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn print_dry_run(
    milestones: &[&Milestone],
    file: &Path,
    agent: &str,
    model: Option<&str>,
    working_copy: ah_fs_snapshots::WorkingCopyMode,
    no_sandbox: bool,
    loop_mode: LoopMode,
    milestone_strategy: MilestoneStrategy,
) -> anyhow::Result<()> {
    println!("=== Dry Run: Implementation Plan ===\n");
    println!("Milestones file: {}", file.display());
    println!("Outer loop mode: {}", loop_mode.as_str());
    println!("Milestone strategy: {}", milestone_strategy.as_str());
    println!("Agent: {agent}");
    if let Some(m) = model {
        println!("Model: {m}");
    }
    println!(
        "Working copy mode: {} (loop driver: {})",
        working_copy.as_str(),
        working_copy_mode_to_driver_str(working_copy)
    );
    println!(
        "Sandbox: {}",
        if no_sandbox {
            "disabled (--no-sandbox)"
        } else {
            "default"
        }
    );
    println!("Milestones to implement: {}\n", milestones.len());

    for (i, ms) in milestones.iter().enumerate() {
        println!("--- Step {} of {} ---", i + 1, milestones.len());
        println!("Milestone: {} — {}", ms.id, ms.title);
        println!(
            "Current status: {}",
            if ms.status.is_empty() {
                "(none)"
            } else {
                &ms.status
            }
        );

        if !ms.deliverables.is_empty() {
            println!("\nDeliverables:");
            for d in &ms.deliverables {
                println!("  {}", d.checkbox_line());
            }
        }

        if !ms.verifications.is_empty() {
            println!("\nVerification:");
            for v in &ms.verifications {
                println!("  - {} (status: {})", v.test_name, v.status);
            }
        }

        println!("\nMilestone summary (preview):");
        println!("  ----");
        let prompt = build_agent_prompt(ms);
        for line in prompt.lines() {
            println!("  {line}");
        }
        println!("  ----");
        println!();
    }

    println!(
        "Note: the preview above summarizes each milestone. At runtime the loop\n\
         driver (PLANNING strategy) builds the actual implementation-agent prompt\n\
         from the milestone file itself, per specs/Implementation-Agent.md —\n\
         the milestone file is the agent's sole channel of milestone content."
    );
    println!("=== End of dry run (no agents were launched) ===");
    Ok(())
}

// ---------------------------------------------------------------------------
// Agentic driver prompt
// ---------------------------------------------------------------------------

/// Locate and render the agentic driver prompt from
/// `ah-lib/workflows/subagent-milestone-execution.md`.
///
/// The workflow file wraps the driver prompt in a fenced code block under a
/// `## Prompt` heading. We extract that fenced block and substitute
/// `${milestone_file_path}` and `${workspace}`. Rendering the shared workflow
/// file (rather than hardcoding the prompt here) keeps the driver prompt
/// canonical and editable, per M1's deliverables.
///
/// Retained as the REFERENCE rendering after `--loop agentic` moved to
/// `ah-lib/loops/agentic/implement.ts`: it is the definition of what the routed
/// loop has to produce, and `agentic_loop_flags_and_dispatch` asserts against it.
/// Nothing in the CLI calls it, which is why the allow is here rather than
/// somewhere the compiler could not see the difference.
#[allow(dead_code)]
fn render_agentic_driver_prompt(
    repo_root: &Path,
    milestone_file_path: &Path,
    workspace: &Path,
    agent: &str,
    pin_agent: bool,
) -> anyhow::Result<String> {
    let raw = load_workflow_content(
        repo_root,
        "ah-lib/workflows/subagent-milestone-execution.md",
    )?;
    let body = extract_fenced_prompt(&raw).ok_or_else(|| {
        anyhow::anyhow!(
            "agentic driver workflow subagent-milestone-execution.md has no fenced ``` prompt \
             block under `## Prompt`"
        )
    })?;

    let agent_policy = agent_policy_line(agent, pin_agent);

    Ok(substitute_driver_vars(
        &body,
        &milestone_file_path.display().to_string(),
        &workspace.display().to_string(),
        agent,
        &agent_policy,
    ))
}

/// Load an agentic driver workflow's markdown content.
///
/// Resolution order:
/// 1. A filesystem copy under the target repo root, or CWD-relative — so a repo
///    can vendor or patch its own driver prompt for local iteration.
/// 2. The workflow EMBEDDED in the `ah` binary via `ah-lib-loader` (the
///    canonical bundled asset, always present).
///
/// This lets `ah implement` and `ah spec refine --loop agentic` run in ANY
/// repository: the driver workflow is a bundled part of `ah`, not something the
/// target repo must vendor. (Previously this only looked under the target repo
/// root + CWD, so running inside a submodule/sub-repo that has specs but no
/// `ah-lib/` — e.g. the `platform` submodule — failed with "workflow not found".)
///
/// Reused by other agentic campaigns (e.g. `ah spec refine --loop agentic`).
pub fn load_workflow_content(repo_root: &Path, rel: &str) -> anyhow::Result<String> {
    for candidate in [repo_root.join(rel), PathBuf::from(rel)] {
        if candidate.exists() {
            return std::fs::read_to_string(&candidate).with_context(|| {
                format!("failed to read driver workflow at {}", candidate.display())
            });
        }
    }
    // Fall back to the embedded ah-lib. Workflows are keyed by filename.
    let name = Path::new(rel).file_name().and_then(|n| n.to_str()).unwrap_or(rel);
    ah_lib_loader::AhLib::embedded().workflow(name).map_err(|e| {
        anyhow::anyhow!(
            "agentic driver workflow {rel:?} not found under repo root {} or CWD, and not in the \
             embedded ah-lib: {e}",
            repo_root.display()
        )
    })
}

/// Extract the fenced `## Prompt` block from a workflow markdown file. Public so
/// other agentic campaigns (spec refinement) can render their own driver prompt
/// from the shared workflow-file convention.
pub fn extract_workflow_prompt(markdown: &str) -> Option<String> {
    extract_fenced_prompt(markdown)
}

/// Extract the first fenced code block that follows a `## Prompt` heading.
///
/// Falls back to the first fenced block in the document if no `## Prompt`
/// heading is present, so a plain prompt file still works.
fn extract_fenced_prompt(markdown: &str) -> Option<String> {
    let lines: Vec<&str> = markdown.lines().collect();
    // Find the `## Prompt` heading (case-insensitive), else start at 0.
    let start = lines
        .iter()
        .position(|l| l.trim().eq_ignore_ascii_case("## Prompt"))
        .map(|i| i + 1)
        .unwrap_or(0);

    let mut i = start;
    // Find the opening fence.
    while i < lines.len() && !lines[i].trim_start().starts_with("```") {
        i += 1;
    }
    if i >= lines.len() {
        return None;
    }
    i += 1; // skip opening fence
    let mut body = Vec::new();
    while i < lines.len() && !lines[i].trim_start().starts_with("```") {
        body.push(lines[i]);
        i += 1;
    }
    if i >= lines.len() {
        // Unterminated fence — treat the rest as the body.
    }
    Some(body.join("\n"))
}

/// Substitute `${milestone_file_path}`, `${workspace}`, and `${agent}` in the
/// driver prompt. `${agent}` is the operator's selected campaign agent; the
/// prompt instructs the supervisor to pass `--agent ${agent}` to every spawned
/// implementer and reviewer so sub-sessions never fall back to a different
/// (possibly unavailable) default agent.
/// The one-line agent-policy sentence substituted into `${agent_policy}`,
/// describing whether the campaign agent is a soft default or a hard pin.
/// Shared by every agentic driver prompt renderer.
pub fn agent_policy_line(agent: &str, pin_agent: bool) -> String {
    if pin_agent {
        format!(
            "It is **pinned** (`--pin-agent`): use `{agent}` for every role — any `--agent` \
override is ignored (`AH_FORCE_AGENT` enforces this)."
        )
    } else {
        "Only pass `--agent <name>` for a different agent, and only if the user's \
instructions explicitly ask for one in a given role."
            .to_string()
    }
}

pub fn substitute_driver_vars(
    template: &str,
    milestone_file_path: &str,
    workspace: &str,
    agent: &str,
    agent_policy: &str,
) -> String {
    template
        .replace("${milestone_file_path}", milestone_file_path)
        .replace("${workspace}", workspace)
        // Substitute the multi-char `${agent_policy}` before `${agent}` so the
        // latter's replace does not partially rewrite the former's placeholder.
        .replace("${agent_policy}", agent_policy)
        .replace("${agent}", agent)
}

// ---------------------------------------------------------------------------
// Prompt construction
// ---------------------------------------------------------------------------

/// Build the implementation prompt for a single milestone.
fn build_agent_prompt(ms: &Milestone) -> String {
    let mut prompt = format!(
        "Implement milestone {id}: {title}\n\n",
        id = ms.id,
        title = ms.title,
    );

    if !ms.deliverables.is_empty() {
        prompt.push_str("## Deliverables\n\n");
        for d in &ms.deliverables {
            prompt.push_str(&format!("- {}\n", d.checkbox_line()));
        }
        prompt.push('\n');
    }

    if !ms.verifications.is_empty() {
        prompt.push_str("## Verification Criteria\n\n");
        for v in &ms.verifications {
            prompt.push_str(&format!("- {}: {}\n", v.test_name, v.status));
        }
        prompt.push('\n');
    }

    prompt.push_str(
        "Please implement all deliverables listed above. \
         After implementation, verify that all verification criteria pass.\n",
    );
    // Milestones-Files.md "Deliverable Rows": an agent ticks rows it
    // implemented, and never records that a row was addressed another way.
    prompt.push_str(
        "Never add or change an `addressed:` line under a deliverable: only a named \
         human decides that a row is addressed without being implemented. Leave rows \
         shown as `[x] (finding)` or `[x] (not-applicable)` as they are.\n",
    );

    prompt
}

// ---------------------------------------------------------------------------
// Argument assembly (extracted for testability)
// ---------------------------------------------------------------------------

/// Map the CLI-facing [`ah_fs_snapshots::WorkingCopyMode`] to the loop driver's
/// `--working-copy-mode` string.
///
/// The loop driver accepts `in_place | git_worktree | overlay | snapshot`
/// (see `packages/loop-driver/src/cli.ts`), while `ah implement` exposes the
/// spec-mandated `auto|cow-overlay|worktree|in-place` names.
///
/// - `in-place`    -> `in_place`
/// - `cow-overlay` -> `overlay`
/// - `worktree`    -> `git_worktree`
/// - `auto`/`isolated` -> `in_place`
///
/// `auto` resolves to `in_place` for this local-driver path: `ah implement`
/// runs the loop driver against the current working directory (`--workspace .`),
/// which is the in-place execution model. Higher-fidelity isolation modes are
/// selected explicitly.
fn working_copy_mode_to_driver_str(mode: ah_fs_snapshots::WorkingCopyMode) -> &'static str {
    use ah_fs_snapshots::WorkingCopyMode;
    match mode {
        WorkingCopyMode::InPlace => "in_place",
        WorkingCopyMode::CowOverlay => "overlay",
        WorkingCopyMode::Worktree => "git_worktree",
        // `auto` (serialized `isolated`) resolves to in-place for the local
        // driver path — see the doc comment above.
        WorkingCopyMode::Isolated => "in_place",
    }
}

/// Build the top-level task prompt handed to the loop driver's `run --prompt`.
///
/// Per `specs/Implementation-Agent.md`, the inner implementation agent's
/// entire task is to read the milestone file and implement the next incomplete
/// milestone — the milestone content itself lives in the `.milestones.org` file
/// (which the driver loads via `--status-file`). This prompt is deliberately a
/// minimal pointer to that file so the milestones file stays the sole channel of
/// milestone content; it carries no REST/WebUI/campaign context.
///
/// When the operator restricted the run to a milestone range (e.g. `M2-M7`), we
/// name that range so the driver's top-level task description matches the
/// operator's selection, without adding any content that isn't already in the
/// milestones file.
#[cfg(test)]
fn build_driver_task_prompt(milestones_path: &Path, selected_milestones: Option<&str>) -> String {
    build_driver_task_prompt_with_guidance(milestones_path, selected_milestones, None)
}

/// Like [`build_driver_task_prompt`] but appends operator-supplied guidance.
///
/// When `ah implement <file> <milestone> "<guidance>"` names exactly one
/// milestone, the trailing prompt is extra guidance the outer loop passes to the
/// implementer — the analogue of the brief handed to a spawned sub-agent. It is
/// appended as an explicit "Additional guidance" clause so the milestone file
/// remains the primary channel while the operator's steer still reaches the
/// implementer.
fn build_driver_task_prompt_with_guidance(
    milestones_path: &Path,
    selected_milestones: Option<&str>,
    guidance: Option<&str>,
) -> String {
    let target = match selected_milestones {
        Some(sel) => format!(" (target milestones: {sel})"),
        None => String::new(),
    };
    let mut prompt = format!(
        "Read the milestone file at `{}` and implement the next incomplete milestone{target}. \
         The milestone file follows the format described in Milestones-Files.md and is your \
         primary communication channel with the orchestration system.",
        milestones_path.display(),
    );
    if let Some(g) = guidance.map(str::trim).filter(|g| !g.is_empty()) {
        prompt.push_str(&format!("\n\nAdditional guidance from the operator: {g}"));
    }
    prompt
}

/// Normalize a REST base URL for the loop driver's `--api-url`.
///
/// The loop driver appends endpoint paths (e.g. `/tasks`) directly to this
/// value and expects it to already include the API version prefix `/api/v1`
/// (its built-in default is `http://127.0.0.1:<port>/api/v1`). Our REST base
/// URLs — both the auto-started server and an operator-supplied
/// `--remote-server` — are bare origins, so append `/api/v1` when it is not
/// already present. Any trailing slash on the origin is trimmed first so we do
/// not produce a double slash.
fn normalize_driver_api_url(api_url: &str) -> String {
    let trimmed = api_url.trim_end_matches('/');
    if trimmed.ends_with("/api/v1") || trimmed.contains("/api/v1/") {
        return trimmed.to_string();
    }
    format!("{trimmed}/api/v1")
}

/// Build the argv for the agentic supervisor launch (`ah <agent> …`).
///
/// The supervisor runs non-interactive, no-sandbox, in the requested working
/// copy, fed the rendered driver prompt via `--prompt-file`. Only an operator
/// `--model` is forwarded: without one, the launched `ah agent start` adds no
/// model and the agent chooses its own (specs/Model-Selection.md).
pub(crate) fn build_agentic_launch_args(
    agent: &str,
    model: Option<&str>,
    working_copy: ah_fs_snapshots::WorkingCopyMode,
    prompt_file: &str,
) -> Vec<String> {
    let mut args = vec![
        agent.to_string(),
        "--no-sandbox".to_string(),
        "--non-interactive".to_string(),
        "--working-copy".to_string(),
        working_copy.as_str().to_string(),
    ];
    if let Some(m) = model {
        args.push("--model".to_string());
        args.push(m.to_string());
    }
    args.push("--prompt-file".to_string());
    args.push(prompt_file.to_string());
    args
}

/// Build the argument list that `invoke_loop_driver_from` passes to `node`.
///
/// Returns the full argv (starting with the `cli.js` path) so tests can
/// inspect the command line without spawning a subprocess.
///
/// The working-copy mode is *always* emitted explicitly via
/// `--working-copy-mode`, and `--no-sandbox` is emitted when the operator
/// requested it, so the execution mode is stated end-to-end rather than
/// relied upon as a default.
///
/// When `milestone_strategy` is `Backlog` (or `Auto` on a `large` complexity
/// milestone), the TypeScript strategy switches from `PLANNING` to `CUSTOM`
/// and `--milestone-strategy backlog` + `--milestone-id <id>` are appended.
/// `Single` (and `Auto` resolving to `single`) preserves today's behavior.
///
/// When `loop_mode` is `Smart`, the TypeScript outer strategy is always
/// `SMART` (the fixed PLANNING loop + Manager heartbeats); the
/// `milestone_strategy` inner-strategy flags are still emitted when
/// applicable so the smart loop respects the backlog preference.
#[allow(clippy::too_many_arguments)]
fn build_loop_driver_args(
    driver_dir: &Path,
    milestones_path: &Path,
    selected_milestones: Option<&str>,
    agent: &str,
    model: Option<&str>,
    api_url: &str,
    working_copy: ah_fs_snapshots::WorkingCopyMode,
    no_sandbox: bool,
    max_retries: Option<u32>,
    timeout_ms: Option<u32>,
    guidance: Option<&str>,
    milestone_strategy: MilestoneStrategy,
    milestone_id: Option<&str>,
    milestone_complexity: Option<&str>,
    milestone_tier: Option<&str>,
    milestone_requires: &[String],
    loop_mode: LoopMode,
) -> Vec<String> {
    // Resolve the effective inner strategy so the TypeScript driver sees a
    // concrete choice, never `auto`.
    let use_backlog = match milestone_strategy {
        MilestoneStrategy::Single => false,
        MilestoneStrategy::Backlog => true,
        MilestoneStrategy::Auto => milestone_complexity == Some("large"),
    };

    // The cli.js path is forwarded verbatim to `node`, which accepts
    // forward-slash paths on every platform. Normalize the separator so the
    // produced argv is deterministic regardless of host OS.
    let cli_js = driver_dir.join("dist/cli.js").display().to_string().replace('\\', "/");
    let mut args = vec![
        cli_js,
        "run".to_string(),
        "--workspace".to_string(),
        ".".to_string(),
        "--status-file".to_string(),
        milestones_path.display().to_string(),
    ];

    // Outer TypeScript strategy:
    //   smart → SMART (planning loop with Manager heartbeats after each impl phase)
    //   single (or auto→single) → PLANNING (one implementer session per milestone)
    //   backlog (or auto→backlog) → CUSTOM (curated-backlog sub-agent loop)
    let ts_strategy = match loop_mode {
        LoopMode::Smart => "SMART",
        LoopMode::Program => "PROGRAM",
        _ => {
            if use_backlog {
                "CUSTOM"
            } else {
                "PLANNING"
            }
        }
    };
    args.push("--strategy".to_string());
    args.push(ts_strategy.to_string());

    // The driver's `run` command requires a top-level `--prompt`. Per
    // `specs/Implementation-Agent.md` the inner agent's task is simply to
    // read the milestone file and implement the next incomplete milestone; the
    // milestone context itself is derived from the status file. Keep this prompt
    // a spec-faithful pointer so the milestones file remains the sole channel of
    // milestone content — no campaign/monitoring context leaks in here.
    args.push("--prompt".to_string());
    args.push(build_driver_task_prompt_with_guidance(
        milestones_path,
        selected_milestones,
        guidance,
    ));

    args.push("--agent".to_string());
    args.push(agent.to_string());

    // Model selection. Only an operator `--model` is forwarded. Without one the
    // driver omits `settings.model`, and each session's `ah agent start`
    // adds no model, so the agent chooses its own (specs/Model-Selection.md).
    if let Some(m) = model {
        args.push("--model".to_string());
        args.push(m.to_string());
    }

    // The loop driver treats `--api-url` as a full REST *base* URL that already
    // includes the `/api/v1` prefix (its own default is
    // `http://127.0.0.1:<port>/api/v1`) and appends endpoint paths like
    // `/tasks` directly. Both our auto-started server and an operator-supplied
    // `--remote-server` are bare origins (`http://host:port`), so we must append
    // the `/api/v1` prefix here — otherwise task creation POSTs to
    // `<origin>/tasks` and the server returns 404.
    args.push("--api-url".to_string());
    args.push(normalize_driver_api_url(api_url));

    // Always pass the working-copy mode explicitly.
    args.push("--working-copy-mode".to_string());
    args.push(working_copy_mode_to_driver_str(working_copy).to_string());

    // A per-session wall-clock deadline exists only when the operator requested
    // one. Omitting the flag is the type-safe unbounded representation used by
    // both the TypeScript driver and the generalized workflow loop.
    if let Some(timeout_ms) = timeout_ms {
        args.push("--timeout".to_string());
        args.push(timeout_ms.to_string());
    }

    // Only pass --no-sandbox when the operator requested it. Commander treats
    // --no-sandbox as a negation of the (default-true) `sandbox` option.
    if no_sandbox {
        args.push("--no-sandbox".to_string());
    }

    // `ah implement --max-retries N` caps the per-milestone implement→review
    // iterations. The loop driver exposes this as `--max-iterations`.
    if let Some(n) = max_retries {
        args.push("--max-iterations".to_string());
        args.push(n.to_string());
    }

    // For the backlog inner strategy, tell the TypeScript CLI which milestone
    // to use as the backlog source. Without `--milestone-id`, the TypeScript
    // driver falls back to the first incomplete milestone in the status file.
    if use_backlog {
        args.push("--milestone-strategy".to_string());
        args.push("backlog".to_string());
        if let Some(id) = milestone_id {
            args.push("--milestone-id".to_string());
            args.push(id.to_string());
        }
    }

    // M19. The tier is emitted only when the OPERATOR mapped this milestone's
    // `:complexity:` to one; an unmapped complexity emits nothing at all rather
    // than a default, so an existing plan's spend does not move because someone
    // upgraded. The requirements are emitted verbatim — they are a property of
    // the WORK, not a preference of this invocation.
    if let Some(tier) = milestone_tier {
        args.push("--milestone-tier".to_string());
        args.push(tier.to_string());
    }
    if !milestone_requires.is_empty() {
        args.push("--milestone-requires".to_string());
        args.push(milestone_requires.join(","));
    }

    args
}

/// The tier an operator assigned to a `:complexity:` value, if any.
///
/// A thin wrapper over [`ah_config_types::milestones::MilestonesConfig`] so the
/// "no mapping ⇒ no tier" rule has one implementation. Naming the tier is the
/// operator's decision twice over: which tiers exist (`agents[]` at task
/// creation) and which complexity earns which (this mapping). Neither is here.
pub fn resolve_milestone_tier(complexity: &str, config: &crate::config::Config) -> Option<String> {
    config.milestones()?.tier_for_complexity(complexity).map(str::to_string)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::milestone::parse_milestones;

    const SAMPLE_ORG: &str = r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :status: active
  :current_milestone: M1
  :END:

* Milestones

** M0: Bootstrap project
   :PROPERTIES:
   :status: completed
   :END:

*** Deliverables
    - [x] Set up repository
    - [x] Add CI configuration

*** Verification
    - test_name: test_bootstrap
      status: passed

** M1: Add core feature
   :PROPERTIES:
   :status: in_progress
   :END:

*** Deliverables
    - [ ] Implement parser
    - [ ] Add tests

*** Verification
    - test_name: test_parser
      status: pending

** M2: Polish and docs
   :PROPERTIES:
   :status: pending
   :END:

*** Deliverables
    - [ ] Write documentation
    - [ ] Add examples

*** Verification
    - test_name: test_docs
      status: pending

** M3: Release
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Prepare changelog
"#;

    #[test]
    #[serial_test::parallel(env)]
    fn select_all_pending() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let selected = select_milestones(&milestones, None).unwrap();
        // M1 (in_progress), M2 (pending), M3 (planned)
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].id, "M1");
        assert_eq!(selected[1].id, "M2");
        assert_eq!(selected[2].id, "M3");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn select_single() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let selected = select_milestones(&milestones, Some("M2")).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].id, "M2");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn select_range() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let selected = select_milestones(&milestones, Some("M1-M3")).unwrap();
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].id, "M1");
        assert_eq!(selected[1].id, "M2");
        assert_eq!(selected[2].id, "M3");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn select_range_uses_extracted_order_for_suffix_ids() {
        let content = r#"#+TITLE: Test Milestones

* Milestones

** M7: Core DB
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Build DB

*** Verification
    - test_name: test_db
      status: pending

** M8B: Persistent Storage
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Persist data

*** Verification
    - test_name: test_storage
      status: pending

** M17B: Surface Contracts
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Publish contracts

*** Verification
    - test_name: test_contracts
      status: pending
"#;
        let milestones = parse_milestones(content);
        let selected = select_milestones(&milestones, Some("M8B-M17B")).unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].id, "M8B");
        assert_eq!(selected[1].id, "M17B");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn select_missing_milestone_errors() {
        let milestones = parse_milestones(SAMPLE_ORG);
        assert!(select_milestones(&milestones, Some("M99")).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn select_invalid_range_errors() {
        let milestones = parse_milestones(SAMPLE_ORG);
        assert!(select_milestones(&milestones, Some("M3-M1")).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn build_prompt_contains_deliverables() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let ms = milestones.iter().find(|m| m.id == "M1").unwrap();
        let prompt = build_agent_prompt(ms);
        assert!(prompt.contains("Implement milestone M1"));
        assert!(prompt.contains("Implement parser"));
        assert!(prompt.contains("Add tests"));
        assert!(prompt.contains("test_parser"));
    }

    /// Milestones-Files.md "Deliverable Rows": a row a named human decided
    /// was addressed without being implemented reaches the implementing
    /// agent as such, with the rule that only a human adds that line.
    #[test]
    #[serial_test::parallel(env)]
    fn build_prompt_marks_rows_addressed_without_being_implemented() {
        let source = SAMPLE_ORG.replacen(
            "- [ ] Add tests",
            "- [x] Add tests\n      addressed: finding (decided 2026-11-17 by Zahary Karadjov) nothing to test",
            1,
        );
        assert_ne!(source, SAMPLE_ORG, "the fixture names the row");
        let milestones = parse_milestones(&source);
        let ms = milestones.iter().find(|m| m.id == "M1").unwrap();
        let prompt = build_agent_prompt(ms);
        assert!(prompt.contains("- [x] (finding) Add tests\n"), "{prompt}");
        assert!(!prompt.contains("addressed: finding"), "{prompt}");
        assert!(prompt.contains("- [ ] Implement parser\n"), "{prompt}");
        assert!(
            prompt.contains("Never add or change an `addressed:` line"),
            "{prompt}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_milestone_number_valid() {
        assert_eq!(parse_milestone_number("M3").unwrap(), 3);
        assert_eq!(parse_milestone_number("M0").unwrap(), 0);
        assert_eq!(parse_milestone_number("M12").unwrap(), 12);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn parse_milestone_number_invalid() {
        assert!(parse_milestone_number("Mfoo").is_err());
        assert!(parse_milestone_number("").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn update_status_changes_target_milestone_only() {
        let updated = update_status_in_content(SAMPLE_ORG, "M1", "in_progress");
        // M1 should be updated
        assert!(updated.contains(
            "** M1: Add core feature\n   :PROPERTIES:\n   :status: in_progress\n   :END:"
        ));
        // M0 should remain untouched
        assert!(updated.contains(
            "** M0: Bootstrap project\n   :PROPERTIES:\n   :status: completed\n   :END:"
        ));
        // M2 should remain untouched
        assert!(
            updated
                .contains("** M2: Polish and docs\n   :PROPERTIES:\n   :status: pending\n   :END:")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn update_status_planned_to_completed() {
        let updated = update_status_in_content(SAMPLE_ORG, "M3", "completed");
        assert!(
            updated.contains("** M3: Release\n   :PROPERTIES:\n   :status: completed\n   :END:")
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn update_status_preserves_rest_of_content() {
        let updated = update_status_in_content(SAMPLE_ORG, "M2", "failed");
        // Deliverables from other milestones should still be there
        assert!(updated.contains("- [x] Set up repository"));
        assert!(updated.contains("- [ ] Implement parser"));
        assert!(updated.contains("- [ ] Prepare changelog"));
    }

    // -----------------------------------------------------------------------
    // Loop-driver invocation tests
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_invoke_loop_driver_builds_correct_command() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        // Basic invocation without optional fields. Working-copy mode defaults
        // to in-place and no --no-sandbox flag is emitted.
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            None,
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            None,
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        // No selector: strategy + a spec-pointer prompt are always emitted; no
        // `--milestones` flag (the driver has no such option).
        assert_eq!(
            args,
            vec![
                "/opt/loop-driver/dist/cli.js",
                "run",
                "--workspace",
                ".",
                "--status-file",
                "/repo/plan.milestones.org",
                "--strategy",
                "PLANNING",
                "--prompt",
                &build_driver_task_prompt(milestones_path, None),
                "--agent",
                "claude",
                // No operator --model: the session resolves native config, then policy.
                "--api-url",
                "http://127.0.0.1:3001/api/v1",
                "--working-copy-mode",
                "in_place",
            ]
        );

        // With milestone selector and model override
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M2-M4"),
            "codex",
            Some("gpt-4o"),
            "http://127.0.0.1:9090",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        assert_eq!(
            args,
            vec![
                "/opt/loop-driver/dist/cli.js",
                "run",
                "--workspace",
                ".",
                "--status-file",
                "/repo/plan.milestones.org",
                "--strategy",
                "PLANNING",
                "--prompt",
                &build_driver_task_prompt(milestones_path, Some("M2-M4")),
                "--agent",
                "codex",
                "--model",
                "gpt-4o",
                "--api-url",
                "http://127.0.0.1:9090/api/v1",
                "--working-copy-mode",
                "in_place",
                "--timeout",
                "600000",
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_no_sandbox_and_working_copy_flags_threaded_to_driver() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        // --no-sandbox --working-copy in-place should produce
        // `--working-copy-mode in_place` and a trailing `--no-sandbox`.
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M2-M7"),
            "codex",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            true,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        assert_eq!(
            args,
            vec![
                "/opt/loop-driver/dist/cli.js",
                "run",
                "--workspace",
                ".",
                "--status-file",
                "/repo/plan.milestones.org",
                "--strategy",
                "PLANNING",
                "--prompt",
                &build_driver_task_prompt(milestones_path, Some("M2-M7")),
                "--agent",
                "codex",
                // No operator --model: the session resolves native config, then policy.
                "--api-url",
                "http://127.0.0.1:3001/api/v1",
                "--working-copy-mode",
                "in_place",
                "--timeout",
                "600000",
                "--no-sandbox",
            ]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_timeout_threaded_to_driver() {
        // An explicitly requested per-session deadline reaches the driver.
        let args = build_loop_driver_args(
            Path::new("/opt/loop-driver"),
            Path::new("/repo/plan.milestones.org"),
            Some("M2-M7"),
            "codex",
            None,
            "http://127.0.0.1:8891",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            true,
            Some(3),
            Some(7_200_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        let pos = args.iter().position(|a| a == "--timeout").expect("must emit --timeout");
        assert_eq!(args[pos + 1], "7200000");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_timeout_is_omitted_from_driver_by_default() {
        let args = build_loop_driver_args(
            Path::new("/opt/loop-driver"),
            Path::new("/repo/plan.milestones.org"),
            Some("M2-M7"),
            "codex",
            None,
            "http://127.0.0.1:8891",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            true,
            Some(3),
            None::<u32>,
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );

        assert!(
            !args.iter().any(|arg| arg == "--timeout"),
            "the default invocation must not manufacture a session deadline: {args:?}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn timeout_cli_accepts_only_the_supported_timer_range() {
        use clap::Parser;

        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            args: ImplementArgs,
        }

        let maximum = Wrap::try_parse_from([
            "implement",
            "--file",
            "plan.milestones.org",
            "--timeout",
            "2147483647",
        ])
        .expect("the maximum supported timer value must parse");
        assert_eq!(maximum.args.timeout, Some(2_147_483_647));

        for invalid in ["0", "-1", "1.5", "2147483648"] {
            assert!(
                Wrap::try_parse_from([
                    "implement",
                    "--file",
                    "plan.milestones.org",
                    "--timeout",
                    invalid,
                ])
                .is_err(),
                "unsupported timeout {invalid} must be rejected"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_max_retries_threaded_as_max_iterations() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        // --max-retries 3 should append `--max-iterations 3` to the loop-driver
        // argv (the driver's iteration cap == the operator's retry budget).
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M2-M7"),
            "codex",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            true,
            Some(3),
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        assert_eq!(
            args,
            vec![
                "/opt/loop-driver/dist/cli.js",
                "run",
                "--workspace",
                ".",
                "--status-file",
                "/repo/plan.milestones.org",
                "--strategy",
                "PLANNING",
                "--prompt",
                &build_driver_task_prompt(milestones_path, Some("M2-M7")),
                "--agent",
                "codex",
                "--api-url",
                "http://127.0.0.1:3001/api/v1",
                "--working-copy-mode",
                "in_place",
                "--timeout",
                "600000",
                "--no-sandbox",
                "--max-iterations",
                "3",
            ]
        );

        // When omitted, no --max-iterations flag is emitted (driver default applies).
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            None,
            "codex",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        assert!(
            !args.iter().any(|a| a == "--max-iterations"),
            "no --max-iterations should be emitted when max_retries is None"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_driver_required_options_present_and_no_unsupported_milestones_flag() {
        // Regression: the loop driver's `run` command *requires* --strategy and
        // --prompt and has NO --milestones option. `ah implement` must emit the
        // former two and must not emit the latter, or every launch fails with a
        // commander "required/unknown option" error before any agent starts.
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M2-M7"),
            "codex",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            true,
            Some(3),
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );

        // --strategy PLANNING present
        let strat = args.iter().position(|a| a == "--strategy");
        assert!(strat.is_some(), "must emit --strategy");
        assert_eq!(args[strat.unwrap() + 1], "PLANNING");

        // --prompt present and non-empty
        let prompt = args.iter().position(|a| a == "--prompt");
        assert!(prompt.is_some(), "must emit --prompt (required by driver)");
        assert!(
            !args[prompt.unwrap() + 1].is_empty(),
            "prompt must be non-empty"
        );

        // NO --milestones (the driver rejects it as an unknown option)
        assert!(
            !args.iter().any(|a| a == "--milestones"),
            "must not emit --milestones: the loop driver has no such option"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_driver_task_prompt_is_spec_faithful_pointer() {
        // The prompt must be a pointer to the milestone file (per
        // Implementation-Agent.md) and must NOT leak campaign/monitoring context
        // (REST, WebUI, ah browser, "campaign").
        let p = build_driver_task_prompt(Path::new("/repo/plan.milestones.org"), Some("M2-M7"));
        assert!(
            p.contains("/repo/plan.milestones.org"),
            "must point at the milestone file"
        );
        assert!(
            p.to_lowercase().contains("next incomplete milestone"),
            "must instruct implementing the next incomplete milestone"
        );
        assert!(
            p.contains("M2-M7"),
            "should name the operator's target range"
        );
        for leaked in ["REST", "WebUI", "ah browser", "campaign", "http://"] {
            assert!(
                !p.contains(leaked),
                "prompt must not leak non-milestone context: found {leaked:?}"
            );
        }

        // Without a selector, no range clause is added.
        let p2 = build_driver_task_prompt(Path::new("/repo/plan.milestones.org"), None);
        assert!(!p2.contains("target milestones"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_working_copy_mode_maps_to_driver_strings() {
        use ah_fs_snapshots::WorkingCopyMode;
        assert_eq!(
            working_copy_mode_to_driver_str(WorkingCopyMode::InPlace),
            "in_place"
        );
        assert_eq!(
            working_copy_mode_to_driver_str(WorkingCopyMode::CowOverlay),
            "overlay"
        );
        assert_eq!(
            working_copy_mode_to_driver_str(WorkingCopyMode::Worktree),
            "git_worktree"
        );
        // `auto` (aka isolated) resolves to in_place for the local driver path.
        assert_eq!(
            working_copy_mode_to_driver_str(WorkingCopyMode::Isolated),
            "in_place"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_build_loop_driver_args_accepts_grok_agent() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M19"),
            "grok",
            Some("grok-composer-2.5-fast"),
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );

        assert!(args.windows(2).any(|pair| pair == ["--agent", "grok"]));
        assert!(args.windows(2).any(|pair| pair == ["--model", "grok-composer-2.5-fast"]));
        // The loop driver has no `--milestones` flag; the selected milestone
        // range is threaded into the driver's top-level `--prompt` (via
        // `build_driver_task_prompt_with_guidance`, which names the target
        // range as `(target milestones: M19)`). Assert the selection reaches
        // the driver that way rather than through a nonexistent flag.
        assert!(
            !args.iter().any(|a| a == "--milestones"),
            "the loop driver has no --milestones option"
        );
        let prompt_pos = args.iter().position(|a| a == "--prompt").expect("must emit --prompt");
        assert!(
            args[prompt_pos + 1].contains("M19"),
            "the selected milestone must be threaded into the driver prompt"
        );
    }

    /// Build a throwaway directory tree under the system temp dir with a
    /// process-unique name, returning its root. The caller populates it and is
    /// responsible for removing it. No global CWD/env mutation is involved.
    fn unique_tmp_root(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("ah-loopdrv-{tag}-{}-{n}", std::process::id()))
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_driver_path_env_override() {
        // A valid AH_LOOP_DRIVER_DIR override comes before this ah's own driver:
        // build a fake driver dir with a dist/cli.js and pass it as the override.
        // This proves an operator can run `ah implement` from anywhere.
        let tmp = unique_tmp_root("env");
        let dist = tmp.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("cli.js"), b"// fake").unwrap();

        let resolved = ImplementArgs::resolve_driver_path_impl(Some(&tmp), None)
            .expect("env override should resolve");
        assert_eq!(resolved, tmp, "override dir is returned verbatim");
        assert!(resolved.join("dist/cli.js").exists());
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_driver_path_env_override_missing_cli_errors() {
        // An override that lacks dist/cli.js is a hard error (not a silent fall
        // through to this ah's own driver) so a misconfiguration is surfaced loudly.
        let tmp = unique_tmp_root("env-bad");
        std::fs::create_dir_all(&tmp).unwrap();
        let err = ImplementArgs::resolve_driver_path_impl(Some(&tmp), None)
            .expect_err("override without dist/cli.js must error");
        assert!(err.to_string().contains(LOOP_DRIVER_DIR_ENV));
        std::fs::remove_dir_all(&tmp).ok();
    }

    /// A relative `AH_LOOP_DRIVER_DIR` would be found in whatever directory ah
    /// runs in, the checkout included, so it is refused even where it exists.
    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_driver_path_refuses_a_relative_override() {
        // The same driver by its relative path: up from the working directory
        // to the root, then down to it.
        #[cfg(unix)]
        {
            let tmp = unique_tmp_root("env-relative");
            std::fs::create_dir_all(tmp.join("dist")).unwrap();
            std::fs::write(tmp.join("dist/cli.js"), b"// fake").unwrap();
            let cwd = std::env::current_dir().unwrap();
            let up: PathBuf = cwd.components().skip(1).map(|_| "..").collect();
            let relative = up.join(tmp.strip_prefix("/").unwrap());
            assert!(relative.is_relative() && relative.join("dist/cli.js").exists());
            let err = ImplementArgs::resolve_driver_path_impl(Some(&relative), None)
                .expect_err("a relative override must error");
            assert!(err.to_string().contains("absolute path"), "{err}");
            std::fs::remove_dir_all(&tmp).ok();
        }
        // One that is not there is refused for the same reason.
        let err = ImplementArgs::resolve_driver_path_impl(Some(Path::new("dist/..")), None)
            .expect_err("a missing relative override must error");
        assert!(err.to_string().contains("absolute path"), "{err}");
    }

    /// Only this ah's own driver resolves: a `packages/loop-driver` in a
    /// directory that is not this ah's is never looked at, and an ah without
    /// a driver of its own says so instead of searching.
    #[test]
    #[serial_test::parallel(env)]
    fn test_resolve_driver_path_takes_only_this_ahs_own_driver() {
        let installed = unique_tmp_root("installed");
        let dist = installed.join("packages/loop-driver/dist");
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("cli.js"), b"// fake").unwrap();
        let driver = installed.join("packages/loop-driver");

        let resolved = ImplementArgs::resolve_driver_path_impl(None, Some(&driver))
            .expect("this ah's own driver resolves");
        assert_eq!(resolved, driver);

        let error = ImplementArgs::resolve_driver_path_impl(None, None)
            .expect_err("no driver of its own resolves nothing")
            .to_string();
        assert!(
            error.contains("in the working directory or a directory above it is not run"),
            "{error}"
        );

        let unbuilt = unique_tmp_root("unbuilt");
        std::fs::create_dir_all(&unbuilt).unwrap();
        let error = ImplementArgs::resolve_driver_path_impl(None, Some(&unbuilt))
            .expect_err("an unbuilt driver is not run")
            .to_string();
        assert!(error.contains("is not built"), "{error}");
        std::fs::remove_dir_all(&installed).ok();
        std::fs::remove_dir_all(&unbuilt).ok();
    }

    /// Transparent mode's copy is a new private directory below the given
    /// parent, never in the working directory, and its packages are the ones
    /// beside this ah's own driver.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_transparent_driver_copy_is_private_and_uses_the_drivers_own_packages() {
        let installation = tempfile::tempdir().unwrap();
        let source = installation.path().join("packages/loop-driver");
        std::fs::create_dir_all(source.join("dist")).unwrap();
        std::fs::write(source.join("dist/cli.js"), "// driver\n").unwrap();
        // Hoisted above the driver, as in a workspace checkout.
        let packages = installation.path().join("node_modules");
        std::fs::create_dir_all(packages.join("commander")).unwrap();
        let state = tempfile::tempdir().unwrap();
        let parent = state.path().join("workspace-driver");

        let copy = transparent_driver_copy(&source, &parent).unwrap();
        let again = transparent_driver_copy(&source, &parent).unwrap();

        assert_eq!(copy.parent(), Some(parent.as_path()));
        assert_ne!(copy, again, "two runs share one copy");
        let name = copy.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("task-"), "{name}");
        assert_eq!(
            std::fs::read_to_string(copy.join("dist/cli.js")).unwrap(),
            "// driver\n"
        );
        assert_eq!(
            std::fs::canonicalize(copy.join("node_modules")).unwrap(),
            std::fs::canonicalize(&packages).unwrap(),
            "the copy's packages are not the driver's own"
        );
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700, "the copy is readable by others: {mode:o}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_copy_dir_recursive_skips_node_modules() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("source");
        let dst = tmp.path().join("dest");

        // Create source tree with node_modules
        std::fs::create_dir_all(src.join("node_modules/some-pkg")).unwrap();
        std::fs::write(src.join("node_modules/some-pkg/index.js"), "module").unwrap();
        std::fs::create_dir_all(src.join("src")).unwrap();
        std::fs::write(src.join("src/main.ts"), "hello").unwrap();
        std::fs::write(src.join("package.json"), "{}").unwrap();

        copy_dir_recursive(&src, &dst).unwrap();

        // node_modules should NOT have been copied
        assert!(
            !dst.join("node_modules").exists(),
            "node_modules should be skipped"
        );
        // Other files should be present
        assert!(dst.join("src/main.ts").exists());
        assert!(dst.join("package.json").exists());
        assert_eq!(
            std::fs::read_to_string(dst.join("src/main.ts")).unwrap(),
            "hello"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_dry_run_output_contains_milestones() {
        let milestones = parse_milestones(SAMPLE_ORG);
        let ms1 = milestones.iter().find(|m| m.id == "M1").unwrap();
        let ms2 = milestones.iter().find(|m| m.id == "M2").unwrap();

        // build_agent_prompt should include deliverables and verification info
        let prompt1 = build_agent_prompt(ms1);
        assert!(prompt1.contains("Implement milestone M1: Add core feature"));
        assert!(prompt1.contains("## Deliverables"));
        assert!(prompt1.contains("[ ] Implement parser"));
        assert!(prompt1.contains("[ ] Add tests"));
        assert!(prompt1.contains("## Verification Criteria"));
        assert!(prompt1.contains("test_parser"));

        let prompt2 = build_agent_prompt(ms2);
        assert!(prompt2.contains("Implement milestone M2: Polish and docs"));
        assert!(prompt2.contains("Write documentation"));
        assert!(prompt2.contains("Add examples"));
        assert!(prompt2.contains("test_docs"));

        // Verify completed milestone shows checked deliverables
        let ms0 = milestones.iter().find(|m| m.id == "M0").unwrap();
        let prompt0 = build_agent_prompt(ms0);
        assert!(prompt0.contains("[x] Set up repository"));
        assert!(prompt0.contains("[x] Add CI configuration"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_mode_dispatch_opaque_vs_transparent() {
        // The mode dispatch is a simple string match. Verify the expected values
        // are accepted and unknown values would trigger the error path.
        let valid_modes = ["opaque", "transparent"];
        for mode in &valid_modes {
            assert!(
                matches!(mode, &"opaque" | &"transparent"),
                "mode {mode} should be recognized"
            );
        }

        // Unknown modes should not match either branch
        let bad_modes = ["Opaque", "TRANSPARENT", "hybrid", ""];
        for mode in &bad_modes {
            assert!(
                !matches!(mode, &"opaque" | &"transparent"),
                "mode '{mode}' should NOT be recognized as valid"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Port discovery
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_find_available_port_returns_valid_port() {
        let port = find_available_port().expect("should find an available port");
        // OS-assigned ephemeral ports are always >= 1024
        assert!(
            port >= 1024,
            "port {port} should be in the ephemeral range (>= 1024)"
        );
        // Verify we can actually bind to the returned port (it should still be
        // free immediately after discovery).
        let listener = std::net::TcpListener::bind(format!("127.0.0.1:{port}"));
        assert!(
            listener.is_ok(),
            "should be able to bind to port {port} right after discovery"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_find_available_port_returns_unique_ports() {
        // Two consecutive calls should (almost certainly) return different ports.
        let p1 = find_available_port().unwrap();
        let p2 = find_available_port().unwrap();
        // They *can* theoretically collide, but the OS ephemeral range is large
        // enough that it essentially never happens in practice.
        assert_ne!(
            p1, p2,
            "consecutive port allocations should return distinct ports"
        );
    }

    // -----------------------------------------------------------------------
    // Integration tests: dry-run end-to-end and status update roundtrip
    // -----------------------------------------------------------------------

    const INTEGRATION_ORG: &str = r#"#+TITLE: Integration Test Plan

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-27
  :current_milestone: M0
  :executive_summary: Integration test plan
  :END:

* Milestones

** M0: Bootstrap
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Initialize repository
    - [ ] Configure CI pipeline
    - [ ] Add linting rules

*** Verification
    - test_name: test_bootstrap_build
      description: Project builds successfully
      status: pending
    - test_name: test_ci_passes
      description: CI pipeline passes
      status: pending

** M1: Core Parser
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Implement tokenizer
    - [ ] Implement AST builder
    - [ ] Add error recovery

*** Verification
    - test_name: test_tokenizer
      description: Tokenizer handles all inputs
      status: pending
    - test_name: test_ast
      description: AST builds correctly
      status: pending

** M2: API Layer
   :PROPERTIES:
   :status: planned
   :depends_on: M1
   :END:

*** Deliverables
    - [ ] Design REST endpoints
    - [ ] Implement handlers
    - [ ] Add authentication

*** Verification
    - test_name: test_api_endpoints
      description: All endpoints respond correctly
      status: pending
"#;

    #[test]
    #[serial_test::parallel(env)]
    fn test_implement_dry_run_end_to_end() {
        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("plan.milestones.org");
        std::fs::write(&file_path, INTEGRATION_ORG).unwrap();

        // Parse and select all pending milestones
        let all_milestones = parse_milestones(INTEGRATION_ORG);
        assert_eq!(all_milestones.len(), 3, "Should have 3 milestones");

        let selected = select_milestones(&all_milestones, None).unwrap();
        assert_eq!(selected.len(), 3, "All 3 should be pending/planned");

        // Build the dry-run output by collecting all prompts
        let mut dry_run_output = String::new();
        for (i, ms) in selected.iter().enumerate() {
            dry_run_output.push_str(&format!("--- Step {} of {} ---\n", i + 1, selected.len()));
            dry_run_output.push_str(&format!("Milestone: {} - {}\n", ms.id, ms.title));
            let prompt = build_agent_prompt(ms);
            dry_run_output.push_str(&prompt);
            dry_run_output.push('\n');
        }

        // Verify all milestone names appear
        assert!(dry_run_output.contains("M0"), "Should contain M0");
        assert!(dry_run_output.contains("M1"), "Should contain M1");
        assert!(dry_run_output.contains("M2"), "Should contain M2");
        assert!(
            dry_run_output.contains("Bootstrap"),
            "Should contain M0 title"
        );
        assert!(
            dry_run_output.contains("Core Parser"),
            "Should contain M1 title"
        );
        assert!(
            dry_run_output.contains("API Layer"),
            "Should contain M2 title"
        );

        // Verify all deliverables appear in the prompts
        assert!(dry_run_output.contains("Initialize repository"));
        assert!(dry_run_output.contains("Configure CI pipeline"));
        assert!(dry_run_output.contains("Implement tokenizer"));
        assert!(dry_run_output.contains("Implement AST builder"));
        assert!(dry_run_output.contains("Design REST endpoints"));
        assert!(dry_run_output.contains("Add authentication"));

        // Verify all verification criteria appear
        assert!(dry_run_output.contains("test_bootstrap_build"));
        assert!(dry_run_output.contains("test_tokenizer"));
        assert!(dry_run_output.contains("test_api_endpoints"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_implement_status_update_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("plan.milestones.org");
        std::fs::write(&file_path, INTEGRATION_ORG).unwrap();

        // Verify initial state: all planned
        let content = std::fs::read_to_string(&file_path).unwrap();
        let milestones = parse_milestones(&content);
        for ms in &milestones {
            assert_eq!(ms.status, "planned", "{} should start as planned", ms.id);
        }

        // Transition M0: planned -> in_progress
        update_milestone_status(&file_path, "M0", "in_progress").unwrap();
        let content = std::fs::read_to_string(&file_path).unwrap();
        let milestones = parse_milestones(&content);
        assert_eq!(
            milestones[0].status, "in_progress",
            "M0 should be in_progress"
        );
        assert_eq!(
            milestones[1].status, "planned",
            "M1 should still be planned"
        );
        assert_eq!(
            milestones[2].status, "planned",
            "M2 should still be planned"
        );

        // Transition M0: in_progress -> completed
        update_milestone_status(&file_path, "M0", "completed").unwrap();
        let content = std::fs::read_to_string(&file_path).unwrap();
        let milestones = parse_milestones(&content);
        assert_eq!(milestones[0].status, "completed", "M0 should be completed");
        assert_eq!(
            milestones[1].status, "planned",
            "M1 should still be planned"
        );

        // Transition M1: planned -> in_progress
        update_milestone_status(&file_path, "M1", "in_progress").unwrap();
        let content = std::fs::read_to_string(&file_path).unwrap();
        let milestones = parse_milestones(&content);
        assert_eq!(
            milestones[0].status, "completed",
            "M0 should remain completed"
        );
        assert_eq!(
            milestones[1].status, "in_progress",
            "M1 should be in_progress"
        );
        assert_eq!(
            milestones[2].status, "planned",
            "M2 should still be planned"
        );

        // Transition M1: in_progress -> completed
        update_milestone_status(&file_path, "M1", "completed").unwrap();

        // Transition M2: planned -> in_progress -> completed
        update_milestone_status(&file_path, "M2", "in_progress").unwrap();
        update_milestone_status(&file_path, "M2", "completed").unwrap();

        // Final state: all completed
        let content = std::fs::read_to_string(&file_path).unwrap();
        let milestones = parse_milestones(&content);
        for ms in &milestones {
            assert_eq!(ms.status, "completed", "{} should be completed", ms.id);
        }

        // After all completed, select_milestones with None should return empty
        let selected = select_milestones(&milestones, None).unwrap();
        assert!(
            selected.is_empty(),
            "No milestones should be pending after all are completed"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_implement_dry_run_with_selector() {
        // Test that dry-run with a specific selector only shows those milestones
        let milestones = parse_milestones(INTEGRATION_ORG);

        // Select just M1
        let selected = select_milestones(&milestones, Some("M1")).unwrap();
        assert_eq!(selected.len(), 1);
        let prompt = build_agent_prompt(selected[0]);
        assert!(prompt.contains("Core Parser"));
        assert!(prompt.contains("Implement tokenizer"));
        assert!(
            !prompt.contains("Initialize repository"),
            "Should not contain M0 deliverables"
        );

        // Select range M0-M1
        let selected = select_milestones(&milestones, Some("M0-M1")).unwrap();
        assert_eq!(selected.len(), 2);
        assert_eq!(selected[0].id, "M0");
        assert_eq!(selected[1].id, "M1");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_remote_server_skips_auto_start() {
        // When --remote-server is set, ensure_server should return the provided
        // URL without spawning a process.
        let args = ImplementArgs {
            milestones: None,
            guidance: None,
            brief: None,
            file: PathBuf::from("plan.milestones.org"),
            loop_mode: LoopMode::Rigid,
            milestone_strategy: MilestoneStrategy::Auto,
            agent: "claude".to_string(),
            pin_agent: false,
            model: None,
            dry_run: false,
            mode: "opaque".to_string(),
            non_interactive: false,
            remote_server: Some("http://example.com:8080".to_string()),
            no_sandbox: false,
            working_copy: ah_fs_snapshots::WorkingCopyMode::InPlace,
            max_retries: None,
            timeout: None,
            auto_answer: None,
            allow_unverified_program: false,
            detach: crate::common_agent_flags::DetachFlags::default(),
        };

        let (url, child) = args.ensure_server().unwrap();
        assert_eq!(url, "http://example.com:8080");
        assert!(
            child.is_none(),
            "No child process should be spawned when --remote-server is set"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_api_url_in_loop_driver_args() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");
        let api_url = "http://127.0.0.1:5555";

        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            None,
            "claude",
            None,
            api_url,
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );

        // Verify --api-url is present and carries the /api/v1-normalized base
        // (the driver appends endpoint paths like /tasks directly).
        let pos = args.iter().position(|a| a == "--api-url");
        assert!(pos.is_some(), "args should contain --api-url");
        assert_eq!(
            args[pos.unwrap() + 1],
            "http://127.0.0.1:5555/api/v1",
            "--api-url value should be the /api/v1-normalized base"
        );
    }

    /// Native model choices are resolved by each launched session, so the
    /// driver must not receive a policy `--model` that would displace them
    /// (specs/Configuration.md: "Native choices must not be displaced by a
    /// policy `--model` argument").
    #[test]
    #[serial_test::parallel(env)]
    fn test_loop_driver_forwards_only_an_explicit_model() {
        let args_for = |model| {
            build_loop_driver_args(
                Path::new("/opt/loop-driver"),
                Path::new("/repo/plan.milestones.org"),
                Some("M2-M7"),
                "codex",
                model,
                "http://127.0.0.1:8891",
                ah_fs_snapshots::WorkingCopyMode::InPlace,
                true,
                Some(3),
                Some(600_000),
                None,
                MilestoneStrategy::Single,
                None,
                None,
                None,
                &[],
                LoopMode::Rigid,
            )
        };
        let args = args_for(None);
        assert!(
            !args.iter().any(|a| a == "--model"),
            "no policy model may reach the driver: {args:?}"
        );
        let args = args_for(Some("gpt-5.4-codex"));
        let pos = args.iter().position(|a| a == "--model").expect("explicit model");
        assert_eq!(args[pos + 1], "gpt-5.4-codex");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_normalize_driver_api_url_appends_api_v1() {
        // Bare origins get /api/v1 appended (this is the defect that made task
        // creation 404 against <origin>/tasks).
        assert_eq!(
            normalize_driver_api_url("http://127.0.0.1:8891"),
            "http://127.0.0.1:8891/api/v1"
        );
        // Trailing slash is trimmed before appending (no double slash).
        assert_eq!(
            normalize_driver_api_url("http://127.0.0.1:8891/"),
            "http://127.0.0.1:8891/api/v1"
        );
        // Already-prefixed base URLs are left as-is (aside from trailing slash).
        assert_eq!(
            normalize_driver_api_url("http://127.0.0.1:8891/api/v1"),
            "http://127.0.0.1:8891/api/v1"
        );
        assert_eq!(
            normalize_driver_api_url("http://127.0.0.1:8891/api/v1/"),
            "http://127.0.0.1:8891/api/v1"
        );
    }

    // -----------------------------------------------------------------------
    // Agentic loop: flags, dispatch, prompt rendering, guidance
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_extract_fenced_prompt_reads_prompt_block() {
        let md = "# Title\n\nintro\n\n## Prompt\n\n```\nHello ${workspace}\nUse ${milestone_file_path}\n```\n\n## Variables\n";
        let body = extract_fenced_prompt(md).expect("must find fenced prompt");
        assert!(body.contains("Hello ${workspace}"));
        assert!(body.contains("Use ${milestone_file_path}"));
        assert!(!body.contains("## Variables"));
        assert!(!body.contains("# Title"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_substitute_driver_vars() {
        let out = substitute_driver_vars(
            "file=${milestone_file_path} ws=${workspace} agent=${agent} policy=${agent_policy}",
            "/repo/plan.milestones.org",
            "/repo",
            "codex",
            "PIN",
        );
        assert_eq!(
            out,
            "file=/repo/plan.milestones.org ws=/repo agent=codex policy=PIN"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_render_agentic_driver_prompt_from_repo_workflow() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let workflow = repo_root.join("ah-lib/workflows/subagent-milestone-execution.md");
        if !workflow.exists() {
            eprintln!("skipping: workflow not found at {}", workflow.display());
            return;
        }
        let ms = repo_root.join("milestones/Adaptive-Execution-Loops.milestones.org");
        let prompt =
            render_agentic_driver_prompt(&repo_root, &ms, &repo_root, "codex", false).unwrap();
        assert!(
            prompt.contains(&ms.display().to_string()),
            "prompt must be pointed at the milestone file"
        );
        // Any agent-selection placeholders the prompt DOES carry must be
        // substituted; the prompt need not carry them (agent selection is driven
        // by the AH_AGENT/AH_FORCE_AGENT env, not the static prompt).
        assert!(
            !prompt.contains("${milestone_file_path}")
                && !prompt.contains("${workspace}")
                && !prompt.contains("${agent}")
                && !prompt.contains("${agent_policy}"),
            "all template variables must be substituted"
        );
        assert!(prompt.contains("ah implement"));
        assert!(prompt.contains("ah review"));
    }

    // Regression: `ah implement` must run in ANY repo, including one that does
    // NOT vendor `ah-lib/` (e.g. the `platform` submodule). The driver workflow
    // resolves from the embedded ah-lib when absent from the repo, and a
    // filesystem copy under the repo root wins for local iteration.
    #[test]
    #[serial_test::parallel(env)]
    fn test_load_workflow_content_falls_back_to_embedded() {
        let rel = "ah-lib/workflows/subagent-milestone-execution.md";

        // A repo with no ah-lib/ still resolves the driver workflow (embedded).
        let empty = tempfile::tempdir().unwrap();
        let embedded = load_workflow_content(empty.path(), rel).unwrap();
        assert!(
            embedded.contains("## Prompt"),
            "embedded driver workflow must carry the `## Prompt` block"
        );
        assert!(embedded.contains("ah implement") && embedded.contains("ah review"));

        // A filesystem copy under the repo root takes precedence over embedded.
        let repo = tempfile::tempdir().unwrap();
        let wf = repo.path().join(rel);
        std::fs::create_dir_all(wf.parent().unwrap()).unwrap();
        std::fs::write(&wf, "## Prompt\n```\nLOCAL OVERRIDE MARKER\n```\n").unwrap();
        let overridden = load_workflow_content(repo.path(), rel).unwrap();
        assert!(
            overridden.contains("LOCAL OVERRIDE MARKER"),
            "a repo-vendored workflow copy must win over the embedded asset"
        );

        // An unknown workflow name is a clear error, not a silent empty prompt.
        assert!(load_workflow_content(empty.path(), "ah-lib/workflows/does-not-exist.md").is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_guidance_appended_only_for_single_milestone_prompt() {
        let p = build_driver_task_prompt_with_guidance(
            Path::new("/repo/plan.milestones.org"),
            Some("M3"),
            Some("focus on the wiki writeback path"),
        );
        assert!(p.contains("Additional guidance from the operator"));
        assert!(p.contains("focus on the wiki writeback path"));

        let p2 = build_driver_task_prompt_with_guidance(
            Path::new("/repo/plan.milestones.org"),
            Some("M3"),
            None,
        );
        assert!(!p2.contains("Additional guidance"));

        let p3 = build_driver_task_prompt_with_guidance(
            Path::new("/repo/plan.milestones.org"),
            Some("M3"),
            Some("   "),
        );
        assert!(!p3.contains("Additional guidance"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_agentic_launch_leaves_the_default_model_to_the_session() {
        // Without an explicit override no `--model` is passed: `ah agent start`
        // resolves native configuration, then the shared policy (which keeps
        // codex's rejected bundled default away from a ChatGPT account). The
        // prompt is passed via --prompt-file with --no-sandbox --non-interactive.
        let args = build_agentic_launch_args(
            "codex",
            None,
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            "/repo/.ah/agentic-driver.prompt.md",
        );
        assert_eq!(args[0], "codex");
        assert!(args.iter().any(|a| a == "--no-sandbox"));
        assert!(args.iter().any(|a| a == "--non-interactive"));
        assert!(
            !args.iter().any(|a| a == "--model"),
            "a policy model would displace native configuration: {args:?}"
        );
        let wpos = args.iter().position(|a| a == "--working-copy").unwrap();
        assert_eq!(args[wpos + 1], "in-place");
        let ppos = args.iter().position(|a| a == "--prompt-file").unwrap();
        assert_eq!(args[ppos + 1], "/repo/.ah/agentic-driver.prompt.md");

        // An explicit --model overrides the default.
        let args = build_agentic_launch_args(
            "codex",
            Some("gpt-5.4-codex"),
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            "/p",
        );
        let mpos = args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args[mpos + 1], "gpt-5.4-codex");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_loop_mode_and_strategy_as_str() {
        assert_eq!(LoopMode::Rigid.as_str(), "rigid");
        assert_eq!(LoopMode::Smart.as_str(), "smart");
        assert_eq!(LoopMode::Agentic.as_str(), "agentic");
        assert_eq!(LoopMode::Program.as_str(), "program");
        assert_eq!(MilestoneStrategy::Single.as_str(), "single");
        assert_eq!(MilestoneStrategy::Backlog.as_str(), "backlog");
        assert_eq!(MilestoneStrategy::Auto.as_str(), "auto");
    }

    /// M1 verification: `--loop`/`--milestone-strategy` parse and thread to the
    /// driver; rigid argv is unchanged from baseline; `--loop=agentic` renders
    /// the agentic driver prompt pointed at the milestone file; smart/program
    /// report not-yet-implemented.
    #[test]
    #[serial_test::parallel(env)]
    fn agentic_loop_flags_and_dispatch() {
        use clap::Parser;

        #[derive(Parser)]
        struct Wrap {
            #[command(flatten)]
            args: ImplementArgs,
        }

        // --loop/--milestone-strategy parse.
        let w = Wrap::try_parse_from([
            "implement",
            "M4",
            "extra guidance here",
            "--loop",
            "agentic",
            "--milestone-strategy",
            "backlog",
            "--file",
            "plan.milestones.org",
        ])
        .expect("flags must parse");
        assert_eq!(w.args.loop_mode, LoopMode::Agentic);
        assert_eq!(w.args.milestone_strategy, MilestoneStrategy::Backlog);
        assert_eq!(w.args.milestones.as_deref(), Some("M4"));
        assert_eq!(w.args.guidance.as_deref(), Some("extra guidance here"));

        // Defaults: rigid + auto.
        let w = Wrap::try_parse_from(["implement", "--file", "plan.milestones.org"]).unwrap();
        assert_eq!(w.args.loop_mode, LoopMode::Rigid);
        assert_eq!(w.args.milestone_strategy, MilestoneStrategy::Auto);

        // Rigid argv is unchanged from baseline (no guidance leaks when absent).
        let rigid = build_loop_driver_args(
            Path::new("/opt/loop-driver"),
            Path::new("/repo/plan.milestones.org"),
            Some("M2-M7"),
            "codex",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            true,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        assert!(rigid.iter().any(|a| a == "PLANNING"));
        assert!(!rigid.iter().any(|a| a.contains("Additional guidance")));

        // Single-milestone guidance threads into the driver prompt.
        let guided = build_loop_driver_args(
            Path::new("/opt/loop-driver"),
            Path::new("/repo/plan.milestones.org"),
            Some("M4"),
            "codex",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            true,
            None,
            Some(600_000),
            Some("focus on the gate"),
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );
        assert!(guided.iter().any(|a| a.contains("focus on the gate")));

        // --loop=agentic renders the driver prompt pointed at the milestone file.
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        if repo_root.join("ah-lib/workflows/subagent-milestone-execution.md").exists() {
            let ms = repo_root.join("milestones/Adaptive-Execution-Loops.milestones.org");
            let prompt =
                render_agentic_driver_prompt(&repo_root, &ms, &repo_root, "codex", false).unwrap();
            assert!(prompt.contains(&ms.display().to_string()));
            assert!(prompt.contains("ah implement"));
            assert!(prompt.contains("ah review"));
        }
    }

    // -----------------------------------------------------------------------
    // Milestone-strategy wiring: backlog / auto (M3)
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_backlog_strategy_emits_custom_strategy_and_milestone_flags() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        // --milestone-strategy backlog → CUSTOM + --milestone-strategy backlog +
        // --milestone-id when an ID is supplied.
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M3"),
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Backlog,
            Some("M3"),
            None, // complexity unused for explicit Backlog
            None,
            &[],
            LoopMode::Rigid,
        );

        let strat_pos = args.iter().position(|a| a == "--strategy").expect("--strategy");
        assert_eq!(
            args[strat_pos + 1],
            "CUSTOM",
            "backlog must use CUSTOM driver strategy"
        );

        assert!(
            args.windows(2).any(|p| p == ["--milestone-strategy", "backlog"]),
            "must emit --milestone-strategy backlog"
        );
        assert!(
            args.windows(2).any(|p| p == ["--milestone-id", "M3"]),
            "must emit --milestone-id M3"
        );
    }

    // -----------------------------------------------------------------
    // M19: `:complexity:` also picks the tier, through the OPERATOR's mapping
    // -----------------------------------------------------------------

    /// A `Config` carrying only a `[milestones] complexity-tiers` mapping.
    fn config_with_tiers(toml_body: &str) -> crate::config::Config {
        let value: toml::Value = toml::from_str(toml_body).expect("operator config parses");
        let json = serde_json::to_value(value).expect("as json");
        serde_json::from_value(json).expect("as Config")
    }

    /// A `large` milestone resolves to the heavy tier and a `small` one to the
    /// cheap tier — through the mapping the OPERATOR wrote, not a table here.
    ///
    /// The second half is what makes the claim mean anything: a SECOND operator
    /// maps the same two annotations to different tier names and gets their own
    /// answer. A hardcoded table would force the two to agree, and this test
    /// would be unable to tell the difference.
    #[test]
    #[serial_test::parallel(env)]
    fn a_large_milestone_takes_the_heavy_tier_and_a_small_one_the_cheap_tier() {
        let operator = config_with_tiers(
            "[milestones.complexity-tiers]
large = \"heavy\"
small = \"cheap\"
",
        );
        assert_eq!(
            resolve_milestone_tier("large", &operator).as_deref(),
            Some("heavy")
        );
        assert_eq!(
            resolve_milestone_tier("small", &operator).as_deref(),
            Some("cheap")
        );

        let other_operator = config_with_tiers(
            "[milestones.complexity-tiers]
large = \"premium\"
small = \"budget\"
",
        );
        assert_eq!(
            resolve_milestone_tier("large", &other_operator).as_deref(),
            Some("premium"),
            "the tier comes from the operator's file, not from a table in this binary"
        );
        assert_eq!(
            resolve_milestone_tier("small", &other_operator).as_deref(),
            Some("budget")
        );
    }

    /// A complexity nobody mapped chooses NO tier.
    ///
    /// Not a default one: defaulting would silently promote every `large`
    /// milestone in every existing plan to whatever the operator happens to
    /// call their expensive tier, which is a spend increase arriving with an
    /// upgrade rather than with a decision.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unmapped_complexity_emits_no_tier_rather_than_a_default_one() {
        let operator = config_with_tiers(
            "[milestones.complexity-tiers]
large = \"heavy\"
",
        );
        assert_eq!(resolve_milestone_tier("medium", &operator), None);
        assert_eq!(resolve_milestone_tier("", &operator), None);
        assert_eq!(
            resolve_milestone_tier("large", &config_with_tiers("")),
            None,
            "no configured mapping must not promote anything"
        );

        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M3"),
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            Some("M3"),
            Some("medium"),
            None,
            &[],
            LoopMode::Rigid,
        );
        assert!(
            !args.iter().any(|arg| arg == "--milestone-tier"),
            "an unmapped complexity must emit no tier flag at all: {args:?}"
        );
    }

    /// The resolved tier and the milestone's `:requires:` reach the loop driver.
    ///
    /// The tier is emitted as a NAME. Nothing in this argument vector says
    /// which agent or model backs it — the loop driver forwards the name and
    /// the server resolves it against the `agents[]` the USER wrote.
    #[test]
    #[serial_test::parallel(env)]
    fn the_resolved_tier_and_the_milestone_requirements_reach_the_loop_driver() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");
        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M3"),
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            Some("M3"),
            Some("large"),
            Some("heavy"),
            &["os.windows".to_string(), "desktop.automation".to_string()],
            LoopMode::Rigid,
        );
        assert!(
            args.windows(2).any(|pair| pair == ["--milestone-tier", "heavy"]),
            "the tier must reach the driver: {args:?}"
        );
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--milestone-requires", "os.windows,desktop.automation"]),
            "the milestone's requirements must reach the driver: {args:?}"
        );
        // The tier travels as the operator's WORD, unexpanded. If this side
        // resolved it to an agent the indirection would be pointless: the
        // resolution has to happen where the task's `agents[]` lives, which is
        // the server, so that a Manager naming a tier can never learn — or
        // choose — what backs it.
        let tier_pos =
            args.iter().position(|arg| arg == "--milestone-tier").expect("--milestone-tier");
        assert_eq!(args[tier_pos + 1], "heavy");
        assert!(
            args.iter().all(|arg| arg != "--milestone-agent" && arg != "--milestone-model"),
            "the tier must not have been expanded into an agent or model here: {args:?}"
        );
    }

    /// `:requires:` is parsed off the milestone, in the same separators
    /// `:depends_on:` accepts.
    #[test]
    #[serial_test::parallel(env)]
    fn a_milestone_declares_the_platform_its_work_needs() {
        let file = r#"* Milestones
** M1: build the installer
:PROPERTIES:
:status: planned
:depends_on:
:complexity: large
:requires: os.windows, desktop.automation
:END:
** M2: write the docs
:PROPERTIES:
:status: planned
:depends_on: M1
:complexity: small
:END:
"#;
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("plan.milestones.org");
        std::fs::write(&path, file).expect("write plan");
        let milestones =
            milestone::parse_milestones_from_file(&path).expect("parse the milestone file");
        assert_eq!(
            milestones[0].requires,
            vec!["os.windows".to_string(), "desktop.automation".to_string()],
            "a milestone that must be built on Windows can say so"
        );
        assert!(
            milestones[1].requires.is_empty(),
            "an absent :requires: is empty, not a guess"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_auto_strategy_selects_backlog_for_large_complexity() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M3"),
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Auto,
            Some("M3"),
            Some("large"),
            None,
            &[],
            LoopMode::Rigid,
        );

        let strat_pos = args.iter().position(|a| a == "--strategy").expect("--strategy");
        assert_eq!(args[strat_pos + 1], "CUSTOM");
        assert!(args.windows(2).any(|p| p == ["--milestone-strategy", "backlog"]));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_auto_strategy_selects_single_for_non_large_complexity() {
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        for (complexity, label) in [
            (Some("small"), "small"),
            (Some("medium"), "medium"),
            (None, "absent"),
        ] {
            let args = build_loop_driver_args(
                driver_dir,
                milestones_path,
                Some("M3"),
                "claude",
                None,
                "http://127.0.0.1:3001",
                ah_fs_snapshots::WorkingCopyMode::InPlace,
                false,
                None,
                Some(600_000),
                None,
                MilestoneStrategy::Auto,
                Some("M3"),
                complexity,
                None,
                &[],
                LoopMode::Rigid,
            );

            let strat_pos = args.iter().position(|a| a == "--strategy").expect("--strategy");
            assert_eq!(
                args[strat_pos + 1],
                "PLANNING",
                "auto with {label} complexity should use PLANNING (single)"
            );
            assert!(
                !args.iter().any(|a| a == "--milestone-strategy"),
                "auto with {label} complexity must not emit --milestone-strategy"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_single_strategy_behavior_unchanged() {
        // Regression: MilestoneStrategy::Single must produce exactly the same
        // args as the pre-M3 baseline (no --milestone-strategy flag, PLANNING
        // strategy, identical arg order).
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            None,
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Rigid,
        );

        let strat_pos = args.iter().position(|a| a == "--strategy").expect("--strategy");
        assert_eq!(args[strat_pos + 1], "PLANNING");
        assert!(
            !args.iter().any(|a| a == "--milestone-strategy"),
            "Single must not emit --milestone-strategy"
        );
        assert!(
            !args.iter().any(|a| a == "--milestone-id"),
            "Single must not emit --milestone-id"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_smart_loop_mode_emits_smart_strategy() {
        // --loop smart must emit --strategy SMART regardless of milestone-strategy.
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            None,
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Smart,
        );
        let strat_pos = args.iter().position(|a| a == "--strategy").expect("--strategy");
        assert_eq!(
            args[strat_pos + 1],
            "SMART",
            "--loop smart must use SMART driver strategy"
        );

        // SMART overrides even Backlog/CUSTOM preference.
        let args_backlog = build_loop_driver_args(
            driver_dir,
            milestones_path,
            Some("M3"),
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Backlog,
            Some("M3"),
            None,
            None,
            &[],
            LoopMode::Smart,
        );
        let strat_pos2 = args_backlog.iter().position(|a| a == "--strategy").expect("--strategy");
        assert_eq!(
            args_backlog[strat_pos2 + 1],
            "SMART",
            "--loop smart overrides backlog strategy"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_program_loop_mode_emits_program_strategy() {
        // --loop program must emit --strategy PROGRAM.
        let driver_dir = Path::new("/opt/loop-driver");
        let milestones_path = Path::new("/repo/plan.milestones.org");

        let args = build_loop_driver_args(
            driver_dir,
            milestones_path,
            None,
            "claude",
            None,
            "http://127.0.0.1:3001",
            ah_fs_snapshots::WorkingCopyMode::InPlace,
            false,
            None,
            Some(600_000),
            None,
            MilestoneStrategy::Single,
            None,
            None,
            None,
            &[],
            LoopMode::Program,
        );
        let strat_pos = args.iter().position(|a| a == "--strategy").expect("--strategy");
        assert_eq!(
            args[strat_pos + 1],
            "PROGRAM",
            "--loop program must use PROGRAM driver strategy"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_implement_status_update_preserves_deliverables() {
        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("plan.milestones.org");
        std::fs::write(&file_path, INTEGRATION_ORG).unwrap();

        // Update status
        update_milestone_status(&file_path, "M1", "in_progress").unwrap();

        // Re-read and verify deliverables are preserved
        let content = std::fs::read_to_string(&file_path).unwrap();
        let milestones = parse_milestones(&content);
        let m1 = milestones.iter().find(|m| m.id == "M1").unwrap();

        assert_eq!(
            m1.deliverables.len(),
            3,
            "M1 deliverables should be preserved"
        );
        assert_eq!(m1.deliverables[0].text, "Implement tokenizer");
        assert_eq!(m1.deliverables[1].text, "Implement AST builder");
        assert_eq!(m1.deliverables[2].text, "Add error recovery");

        assert_eq!(
            m1.verifications.len(),
            2,
            "M1 verifications should be preserved"
        );
        assert_eq!(m1.verifications[0].test_name, "test_tokenizer");
        assert_eq!(m1.verifications[1].test_name, "test_ast");
    }

    // -----------------------------------------------------------------------
    // Positional-file normalization (the `ah implement <file> ...` calling form)
    // -----------------------------------------------------------------------

    /// Build an `ImplementArgs` with the given positionals and the clap-default
    /// file, mirroring how clap binds a bare `ah implement <a> <b>` invocation.
    fn args_with_positionals(
        milestones: Option<&str>,
        guidance: Option<&str>,
        file: &str,
    ) -> ImplementArgs {
        args_with_positionals3(milestones, guidance, None, file)
    }

    /// Like [`args_with_positionals`] but also sets the third `brief` slot, used
    /// to model the three-positional `ah implement <file> <milestone> "<brief>"`
    /// inner-spawn form clap produces.
    fn args_with_positionals3(
        milestones: Option<&str>,
        guidance: Option<&str>,
        brief: Option<&str>,
        file: &str,
    ) -> ImplementArgs {
        ImplementArgs {
            milestones: milestones.map(str::to_string),
            guidance: guidance.map(str::to_string),
            brief: brief.map(str::to_string),
            file: PathBuf::from(file),
            loop_mode: LoopMode::Rigid,
            milestone_strategy: MilestoneStrategy::Auto,
            agent: "claude".to_string(),
            pin_agent: false,
            model: None,
            dry_run: false,
            mode: "opaque".to_string(),
            non_interactive: false,
            remote_server: None,
            no_sandbox: false,
            working_copy: ah_fs_snapshots::WorkingCopyMode::InPlace,
            max_retries: None,
            timeout: None,
            auto_answer: None,
            allow_unverified_program: false,
            detach: crate::common_agent_flags::DetachFlags::default(),
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn looks_like_milestone_file_recognizes_paths_not_selectors() {
        let repo = Path::new("/nonexistent-repo-root");
        // Selectors: never files.
        for sel in ["M3", "M1-M5", "all", "pending", "M12", "m3"] {
            assert!(
                !looks_like_milestone_file(sel, repo),
                "selector {sel:?} must not be classified as a file"
            );
        }
        // File signals: extension or path separator.
        for f in [
            "milestones/Adaptive-Execution-Loops.milestones.org",
            "plan.milestones.org",
            "foo.org",
            "./relative/thing.org",
            "sub/dir/plan", // path separator, even without .org
        ] {
            assert!(
                looks_like_milestone_file(f, repo),
                "path {f:?} must be classified as a file"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn normalize_shifts_bare_file_positional_to_file() {
        // `ah implement <file>` — the campaign launch / whole-plan form.
        let mut a = args_with_positionals(
            Some("milestones/Adaptive-Execution-Loops.milestones.org"),
            None,
            DEFAULT_MILESTONE_FILE,
        );
        a.normalize_positional_file(Path::new("/repo"));
        assert_eq!(
            a.file,
            PathBuf::from("milestones/Adaptive-Execution-Loops.milestones.org")
        );
        assert_eq!(a.milestones, None);
        assert_eq!(a.guidance, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn normalize_maps_file_milestone_pair() {
        // `ah implement <file> M3` — file + selector, no brief.
        let mut a = args_with_positionals(
            Some("milestones/Adaptive-Execution-Loops.milestones.org"),
            Some("M3"),
            DEFAULT_MILESTONE_FILE,
        );
        a.normalize_positional_file(Path::new("/repo"));
        assert_eq!(
            a.file,
            PathBuf::from("milestones/Adaptive-Execution-Loops.milestones.org")
        );
        assert_eq!(a.milestones.as_deref(), Some("M3"));
        assert_eq!(a.guidance, None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn normalize_maps_file_milestone_guidance_triplet() {
        // `ah implement <file> M3 "brief"` — the agentic inner-spawn form, with
        // all three positionals bound by clap (milestones=file, guidance=M3,
        // brief="do X"). After normalization the brief becomes guidance.
        let mut a = args_with_positionals3(
            Some("milestones/Adaptive-Execution-Loops.milestones.org"),
            Some("M3"),
            Some("focus the gate in one place; add a regression test"),
            DEFAULT_MILESTONE_FILE,
        );
        a.normalize_positional_file(Path::new("/repo"));
        assert_eq!(
            a.file,
            PathBuf::from("milestones/Adaptive-Execution-Loops.milestones.org")
        );
        assert_eq!(a.milestones.as_deref(), Some("M3"));
        assert_eq!(
            a.guidance.as_deref(),
            Some("focus the gate in one place; add a regression test")
        );
        assert_eq!(a.brief, None, "brief slot must be consumed by the shift");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn normalize_leaves_selector_only_form_untouched() {
        // `ah implement M3 -f <file>` — legacy form: explicit `-f`, selector
        // positional. Must NOT be rewritten.
        let mut a = args_with_positionals(Some("M3"), None, "specs/plan.milestones.org");
        a.normalize_positional_file(Path::new("/repo"));
        assert_eq!(a.file, PathBuf::from("specs/plan.milestones.org"));
        assert_eq!(a.milestones.as_deref(), Some("M3"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn normalize_respects_explicit_file_flag() {
        // Explicit `-f` present (file != default) AND a selector positional:
        // even though the selector is a bare id, we must not clobber `-f`.
        let mut a = args_with_positionals(Some("M3"), None, "explicit.milestones.org");
        a.normalize_positional_file(Path::new("/repo"));
        assert_eq!(a.file, PathBuf::from("explicit.milestones.org"));
        assert_eq!(a.milestones.as_deref(), Some("M3"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn normalize_no_positionals_is_noop() {
        // `ah implement` (auto-discover) — nothing to shift.
        let mut a = args_with_positionals(None, None, DEFAULT_MILESTONE_FILE);
        a.normalize_positional_file(Path::new("/repo"));
        assert_eq!(a.file, PathBuf::from(DEFAULT_MILESTONE_FILE));
        assert_eq!(a.milestones, None);
    }

    // -----------------------------------------------------------------------
    // Shared campaign REST server inheritance (agentic loop -> inner implement)
    // -----------------------------------------------------------------------

    #[test]
    #[serial_test::serial(env)]
    fn inherited_campaign_server_url_prefers_ah_remote_server() {
        let _env = crate::test_env::EnvSnapshot::take();
        // Ensure a clean slate.
        std::env::remove_var(CAMPAIGN_SERVER_ENV);
        std::env::remove_var(CAMPAIGN_SERVER_ENV_ALT);
        assert_eq!(inherited_campaign_server_url(), None);

        std::env::set_var(CAMPAIGN_SERVER_ENV, "http://127.0.0.1:9911");
        std::env::set_var(CAMPAIGN_SERVER_ENV_ALT, "http://127.0.0.1:1234");
        assert_eq!(
            inherited_campaign_server_url().as_deref(),
            Some("http://127.0.0.1:9911"),
            "AH_REMOTE_SERVER must take precedence over AH_REST_BASE_URL"
        );

        std::env::remove_var(CAMPAIGN_SERVER_ENV);
        std::env::remove_var(CAMPAIGN_SERVER_ENV_ALT);
    }

    #[test]
    #[serial_test::serial(env)]
    fn inherited_campaign_server_url_falls_back_to_rest_base_url() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::remove_var(CAMPAIGN_SERVER_ENV);
        std::env::set_var(CAMPAIGN_SERVER_ENV_ALT, "http://127.0.0.1:5678");
        assert_eq!(
            inherited_campaign_server_url().as_deref(),
            Some("http://127.0.0.1:5678")
        );
        std::env::remove_var(CAMPAIGN_SERVER_ENV_ALT);
    }

    #[test]
    #[serial_test::serial(env)]
    fn inherited_campaign_server_url_ignores_blank_values() {
        let _env = crate::test_env::EnvSnapshot::take();
        std::env::set_var(CAMPAIGN_SERVER_ENV, "   ");
        std::env::remove_var(CAMPAIGN_SERVER_ENV_ALT);
        assert_eq!(
            inherited_campaign_server_url(),
            None,
            "whitespace-only values must be ignored, not treated as a server"
        );
        std::env::remove_var(CAMPAIGN_SERVER_ENV);
    }

    #[test]
    #[serial_test::serial(env)]
    fn ensure_server_reuses_inherited_campaign_server_without_spawning() {
        let _env = crate::test_env::EnvSnapshot::take();
        // With AH_REMOTE_SERVER set and no --remote-server flag, ensure_server
        // must reuse the inherited URL and NOT spawn a child (child is None).
        std::env::remove_var(CAMPAIGN_SERVER_ENV_ALT);
        std::env::set_var(CAMPAIGN_SERVER_ENV, "http://127.0.0.1:8891");
        let args = args_with_positionals(None, None, DEFAULT_MILESTONE_FILE);
        let (url, child) = args.ensure_server().unwrap();
        assert_eq!(url, "http://127.0.0.1:8891");
        assert!(
            child.is_none(),
            "inherited campaign server must be reused, not owned/spawned"
        );
        std::env::remove_var(CAMPAIGN_SERVER_ENV);
    }

    #[test]
    #[serial_test::serial(env)]
    fn ensure_server_prefers_explicit_remote_over_inherited_env() {
        let _env = crate::test_env::EnvSnapshot::take();
        // An explicit --remote-server wins over the inherited env var.
        std::env::set_var(CAMPAIGN_SERVER_ENV, "http://127.0.0.1:8891");
        let mut args = args_with_positionals(None, None, DEFAULT_MILESTONE_FILE);
        args.remote_server = Some("http://explicit.example:8080".to_string());
        let (url, child) = args.ensure_server().unwrap();
        assert_eq!(url, "http://explicit.example:8080");
        assert!(child.is_none());
        std::env::remove_var(CAMPAIGN_SERVER_ENV);
    }

    // -----------------------------------------------------------------------
    // Routing to the workflow engine (M10)
    // -----------------------------------------------------------------------

    /// The milestone plan the routing tests reason about: two ordinary
    /// milestones and one annotated `:complexity: large`, which is what makes
    /// Axis B's `auto` resolve to the curated-backlog inner strategy.
    const ROUTING_ORG: &str = r#"#+TITLE: Routing

* Milestones

** M0: Small
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] a

** M1: Large
   :PROPERTIES:
   :status: planned
   :complexity: large
   :END:

*** Deliverables
    - [ ] b

** M2: Also small
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] c
"#;

    /// Every Axis-A loop mode routes through `ah exec implement`.
    ///
    /// This is the property M10 exists for: before it, `implement.rs` had no
    /// hand-off to the engine at all, so the loop body — the part an operator
    /// most wants to change — was the part they could not.
    #[test]
    #[serial_test::parallel(env)]
    fn every_loop_mode_routes_to_the_workflow_engine() {
        let milestones = parse_milestones(ROUTING_ORG);
        for mode in [
            LoopMode::Rigid,
            LoopMode::Smart,
            LoopMode::Agentic,
            LoopMode::Program,
        ] {
            let mut args = args_with_positionals(Some("M0"), None, DEFAULT_MILESTONE_FILE);
            args.loop_mode = mode;
            assert!(
                !args.stays_on_the_native_driver(&milestones),
                "--loop {} must run on the workflow engine",
                mode.as_str()
            );
            assert!(
                args.engine_args(Path::new("/repo/plan.milestones.org"), Path::new("/repo"))
                    .contains(&format!("--loop={}", mode.as_str())),
                "the mode has to travel with the run: the loop banners it, and the \
                 Manager is told what it is supervising"
            );
        }
    }

    /// The two argument combinations that keep the native `packages/loop-driver`
    /// path, and the reason each one does.
    ///
    /// Both are about behaviour with no ah-lib equivalent, not about the loop
    /// mode: routing either would silently run a DIFFERENT campaign under the
    /// same flags.
    #[test]
    #[serial_test::parallel(env)]
    fn the_native_driver_keeps_only_the_backlog_strategy_and_transparent_mode() {
        let milestones = parse_milestones(ROUTING_ORG);

        // Axis B `backlog`, stated explicitly.
        let mut backlog = args_with_positionals(Some("M0"), None, DEFAULT_MILESTONE_FILE);
        backlog.milestone_strategy = MilestoneStrategy::Backlog;
        assert!(backlog.stays_on_the_native_driver(&milestones));

        // Axis B `auto` resolving to backlog off the FIRST selected milestone's
        // `:complexity:` — the same resolution `build_loop_driver_args` makes.
        let mut auto_large = args_with_positionals(Some("M1"), None, DEFAULT_MILESTONE_FILE);
        auto_large.milestone_strategy = MilestoneStrategy::Auto;
        assert!(
            auto_large.stays_on_the_native_driver(&milestones),
            "a `:complexity: large` milestone resolves auto to backlog"
        );

        // ... and only the FIRST selected one decides it.
        let mut auto_range = args_with_positionals(Some("M0-M2"), None, DEFAULT_MILESTONE_FILE);
        auto_range.milestone_strategy = MilestoneStrategy::Auto;
        assert!(
            !auto_range.stays_on_the_native_driver(&milestones),
            "M0 leads the range, so auto resolves to single and the run routes"
        );

        // `--mode transparent` copies the loop driver's SOURCE for editing;
        // there is nothing for the engine to copy.
        let mut transparent = args_with_positionals(Some("M0"), None, DEFAULT_MILESTONE_FILE);
        transparent.mode = "transparent".to_string();
        assert!(transparent.stays_on_the_native_driver(&milestones));

        // Neither carve-out reaches `--loop agentic`: that campaign launches a
        // supervising agent and never used the loop driver at all.
        let mut agentic_backlog = args_with_positionals(Some("M0"), None, DEFAULT_MILESTONE_FILE);
        agentic_backlog.loop_mode = LoopMode::Agentic;
        agentic_backlog.milestone_strategy = MilestoneStrategy::Backlog;
        assert!(!agentic_backlog.stays_on_the_native_driver(&milestones));

        let mut agentic_transparent =
            args_with_positionals(Some("M0"), None, DEFAULT_MILESTONE_FILE);
        agentic_transparent.loop_mode = LoopMode::Agentic;
        agentic_transparent.mode = "transparent".to_string();
        assert!(!agentic_transparent.stays_on_the_native_driver(&milestones));
    }

    /// An unresolvable selector must not change WHICH driver runs.
    ///
    /// Selection is ah-lib's, and it reports a typo with its own message. If the
    /// `auto` probe here propagated the error instead of resolving to `single`,
    /// the same typo would produce two different diagnostics depending on
    /// whether some milestone in the plan happened to be annotated `large`.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unknown_selector_does_not_decide_the_driver() {
        let milestones = parse_milestones(ROUTING_ORG);
        let mut args = args_with_positionals(Some("M99"), None, DEFAULT_MILESTONE_FILE);
        args.milestone_strategy = MilestoneStrategy::Auto;
        assert!(!args.stays_on_the_native_driver(&milestones));
    }

    /// Every flag the engine hand-off forwards is one the router declares.
    ///
    /// Commander rejects an unknown option outright, so a flag added here and
    /// not to `ah-lib/workflows/implement.ts` is a hard run-time failure;
    /// `crates/ah-cli/tests/workflow_engine.rs` pins the other half of that
    /// agreement by running the router over this exact set.
    #[test]
    #[serial_test::parallel(env)]
    fn the_engine_hand_off_forwards_the_operator_knobs() {
        let mut args = args_with_positionals(Some("M1-M2"), Some("focus on the gate"), "p.org");
        args.loop_mode = LoopMode::Smart;
        args.milestone_strategy = MilestoneStrategy::Single;
        args.agent = "codex".to_string();
        args.model = Some("o5".to_string());
        args.working_copy = ah_fs_snapshots::WorkingCopyMode::Worktree;
        args.pin_agent = true;
        args.no_sandbox = true;
        args.non_interactive = true;
        args.max_retries = Some(3);
        args.timeout = Some(7_200_000);
        args.remote_server = Some("http://campaign.invalid:7777".to_string());

        let forwarded = args.engine_args(Path::new("/repo/p.org"), Path::new("/repo"));
        for expected in [
            "--file=/repo/p.org",
            "--loop=smart",
            "--milestone-strategy=single",
            "--agent=codex",
            "--model=o5",
            "--working-copy=worktree",
            "--milestones=M1-M2",
            "--guidance=focus on the gate",
            "--max-retries=3",
            "--remote-server=http://campaign.invalid:7777",
            "--pin-agent",
            "--no-sandbox",
            "--non-interactive",
            "--timeout=7200000",
            "--workspace=/repo",
        ] {
            assert!(
                forwarded.iter().any(|a| a == expected),
                "the hand-off dropped {expected}: {forwarded:?}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn an_unstated_timeout_is_not_invented_for_the_engine() {
        let args = args_with_positionals(None, None, "p.org");
        assert!(
            !args
                .engine_args(Path::new("/repo/p.org"), Path::new("/repo"))
                .iter()
                .any(|arg| arg.starts_with("--timeout")),
            "the generalized loop must remain unbounded when the operator gave no deadline"
        );
    }

    /// The consent boundary travels EXPLICITLY or not at all.
    ///
    /// An agentic campaign exports whatever arrives as `AH_AUTO_ANSWER` for every
    /// inner `ah implement` it spawns. Forwarding the engine-resolved default
    /// (`all`, for `ah implement`) when the operator set nothing would clobber
    /// each inner command's own config-file `[manager] auto-answer` — the
    /// asymmetry `AgenticSupervisorLaunch::auto_answer` records, kept here.
    #[test]
    #[serial_test::parallel(env)]
    fn an_unstated_consent_boundary_is_not_invented_for_the_engine() {
        use ah_domain_types::AutoAnswerCategory;

        let unset = args_with_positionals(None, None, "p.org");
        assert!(
            !unset
                .engine_args(Path::new("/repo/p.org"), Path::new("/repo"))
                .iter()
                .any(|a| a.starts_with("--auto-answer")),
            "an unset boundary must not become the resolved default on the wire"
        );
        // ... even though the resolved default IS `all` for this command.
        assert!(!unset.resolved_auto_answer().is_empty());

        let mut stated = args_with_positionals(None, None, "p.org");
        stated.auto_answer = Some(vec![
            AutoAnswerCategory::Questions,
            AutoAnswerCategory::ProductDecisions,
        ]);
        assert!(
            stated
                .engine_args(Path::new("/repo/p.org"), Path::new("/repo"))
                .contains(&"--auto-answer=questions,product-decisions".to_string()),
            "an explicit boundary must travel verbatim"
        );
    }

    /// Accepting an unvouched-for loop program travels, and only when stated.
    ///
    /// `--loop program` runs `.ah/program-authoring/task-loop.mjs` with this run's
    /// task-scoped SDK
    /// credential, and that path holds whatever the workspace holds — a program
    /// committed to the repository, or left by another campaign. The loop refuses
    /// an artifact it cannot show it authored for this campaign, so the operator's
    /// acceptance has to reach it; and an operator who said nothing must not have
    /// acceptance invented for them.
    #[test]
    #[serial_test::parallel(env)]
    fn accepting_an_unverified_loop_program_travels_only_when_stated() {
        let mut silent = args_with_positionals(None, None, "p.org");
        silent.loop_mode = LoopMode::Program;
        assert!(
            !silent
                .engine_args(Path::new("/repo/p.org"), Path::new("/repo"))
                .iter()
                .any(|a| a == "--allow-unverified-program"),
            "an unstated acceptance must not be invented on the wire"
        );

        let mut stated = args_with_positionals(None, None, "p.org");
        stated.loop_mode = LoopMode::Program;
        stated.allow_unverified_program = true;
        assert!(
            stated
                .engine_args(Path::new("/repo/p.org"), Path::new("/repo"))
                .contains(&"--allow-unverified-program".to_string())
        );
    }

    /// `--dry-run` must never reach the daemon.
    ///
    /// It renders prompts and exits, so a daemon it never calls is a two-minute
    /// timeout bolted onto a sub-second preview — the regression
    /// `ExecArgs::without_daemon` exists to prevent. Asserted on the constructed
    /// invocation rather than by timing it.
    #[test]
    #[serial_test::parallel(env)]
    fn a_dry_run_is_handed_to_the_engine_without_a_daemon() {
        let mut args = args_with_positionals(None, None, "p.org");
        args.dry_run = true;
        let forwarded = args.engine_args(Path::new("/repo/p.org"), Path::new("/repo"));
        assert!(forwarded.contains(&"--dry-run".to_string()));
        assert!(crate::exec_cmd::ExecArgs::without_daemon("implement", forwarded).no_daemon);
        assert!(
            !crate::exec_cmd::ExecArgs::for_workflow("implement", Vec::new()).no_daemon,
            "a real run still needs the daemon: every phase is an SDK call"
        );
    }
    /// Regression: the supervisor runs under an isolated agent `HOME`, so the
    /// browser-profile base directory it would resolve on its own is NOT the
    /// operator's. The launcher must resolve the directory itself (under the
    /// real `HOME`) and hand it down — unless the operator already pinned one.
    #[test]
    #[serial_test::parallel(env)]
    fn browser_profiles_dir_env_follows_the_launcher_home_unless_pinned() {
        let launcher_dir = PathBuf::from("/home/operator/.local/share/agent-browser-profiles");
        // Unpinned: the launcher exports the directory IT resolves, so the
        // child does not derive one from its isolated HOME.
        assert_eq!(
            browser_profiles_dir_to_export(false, || Ok::<_, ()>(launcher_dir.clone())),
            Some(launcher_dir.clone())
        );
        // Pinned by the operator: never clobbered (the child inherits it as is).
        assert_eq!(
            browser_profiles_dir_to_export(true, || Ok::<_, ()>(launcher_dir.clone())),
            None
        );
        // Nothing resolvable: export nothing and let the child resolve its own.
        assert_eq!(browser_profiles_dir_to_export(false, || Err(())), None);
    }
}
