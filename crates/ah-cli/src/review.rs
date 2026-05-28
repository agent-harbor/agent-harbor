// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah review` — Run automated review agents.
//!
//! Review execution uses the same foreground launcher path as `ah codex`,
//! `ah claude`, and the other direct agent commands. In-place reviews run in
//! the current checkout by default. Reviews that use an isolated workspace first
//! prepare a workspace, then launch the reviewer with `--working-copy in-place`
//! inside that prepared workspace so cleanup is explicit and auditable.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use ah_domain_types::WorkspacePrepareOutput;
use anyhow::Context as _;
use clap::{Args, Subcommand};
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;

use ah_domain_types::AgentSoftware;
use ah_fs_snapshots::WorkingCopyMode;
use ah_lib_loader::AhLib;
use ah_mux_core::{CommandOptions, Multiplexer, SplitDirection, WindowOptions};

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
    #[arg(long, default_value = "claude")]
    pub agent: AgentSoftware,

    /// Model override passed to the selected direct agent launcher.
    #[arg(long)]
    pub model: Option<String>,

    /// Credential account to use for the selected direct agent launcher.
    #[arg(long, value_name = "NAME")]
    pub account: Option<String>,

    /// Disable the launcher sandbox for review agents.
    #[arg(long)]
    pub no_sandbox: bool,

    /// Allow or deny network access in the launcher sandbox.
    #[arg(long, value_parser = crate::agent::start::parse_bool)]
    pub allow_network: Option<bool>,

    /// Enable web search capabilities for agents that support it.
    #[arg(long)]
    pub web: bool,

    /// Maximum number of reviewer sessions to run concurrently.
    ///
    /// Defaults to all reviewers when `--working-copy` selects isolation, and
    /// to 1 for in-place review. Values above the reviewer count are capped.
    #[arg(long, short = 'j', value_name = "N")]
    pub jobs: Option<usize>,

    /// Multiplexer to use for concurrent review panes.
    #[arg(long, value_enum)]
    pub multiplexer: Option<crate::tui::TerminalMultiplexer>,

    /// Working copy mode for reviewer execution.
    ///
    /// Defaults to in-place.
    #[arg(long = "working-copy", value_enum)]
    pub working_copy: Option<WorkingCopyMode>,

    /// Filesystem snapshot provider for isolated reviewer workspaces.
    #[arg(long = "fs-snapshots", value_enum, default_value = "auto")]
    pub fs_snapshots: crate::tui::FsSnapshotsType,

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
}

impl ReviewArgs {
    pub async fn run(self, ah_lib: &AhLib) -> anyhow::Result<()> {
        match self.command {
            ReviewCommand::Cleanup(args) => cleanup_review_run(args).await,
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
        let run_dir = review_run_dir(&self.common, &repo_root);
        fs::create_dir_all(&run_dir)
            .with_context(|| format!("failed to create review output dir {}", run_dir.display()))?;

        println!("Review scope: {}", subject.scope_label());
        println!("Review target:\n{}\n", subject.summary);
        println!(
            "Running {} reviewer(s) with concurrency {} via ah {}: {}",
            reviewers.len(),
            execution.concurrent_sessions,
            launcher_for_agent(self.common.agent)?.subcommand,
            reviewers.join(", ")
        );
        println!("Review artifacts: {}", run_dir.display());

        if execution.uses_prepared_workspaces() && !self.common.dry_run {
            return self
                .run_prepared_reviewers(
                    ah_lib, &subject, &reviewers, &run_dir, &repo_root, execution,
                )
                .await;
        }

        let prompt_package = build_prompt_package(
            ah_lib,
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
            println!("\n--- Dry Run ---");
            for run in &reviewer_runs {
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
                        "{} workspace: ah agent workspace prepare --json --cwd {} --working-copy {}",
                        run.reviewer,
                        repo_root.display(),
                        execution.working_copy.as_str()
                    );
                }
                let args = build_launcher_args(
                    &self.common,
                    &run.prompt_file,
                    dry_run_repo_root,
                    dry_run_working_copy,
                )?;
                println!("{}: {}", run.reviewer, format_command_for_display(&args));
                println!("  prompt: {}", run.prompt_file.display());
                println!("  report: {}", run.output_file.display());
            }
            return Ok(());
        }

        for run in reviewer_runs {
            self.run_single_reviewer(&run, &repo_root, execution.working_copy).await?;
        }

        println!("All review agents completed with pass verdicts.");
        Ok(())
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
    ) -> anyhow::Result<()> {
        let args = build_launcher_args(&self.common, &run.prompt_file, repo_root, working_copy)?;
        println!("\n--- {} reviewer ---", run.reviewer);
        println!("{}", format_command_for_display(&args));

        let executable = std::env::current_exe().context("failed to resolve current ah binary")?;
        let status = Command::new(executable)
            .args(&args)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .await
            .with_context(|| format!("failed to launch {} reviewer", run.reviewer))?;

        if !status.success() {
            anyhow::bail!(
                "{} reviewer exited with status {}",
                run.reviewer,
                status.code().map_or_else(|| "signal".to_string(), |code| code.to_string())
            );
        }

        let report = read_review_report(&run.output_file)
            .with_context(|| format!("{} reviewer did not produce a valid report", run.reviewer))?;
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

    async fn run_prepared_reviewers(
        &self,
        ah_lib: &AhLib,
        subject: &ReviewSubject,
        reviewers: &[String],
        run_dir: &Path,
        repo_root: &Path,
        execution: ReviewExecution,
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
            if let Err(cleanup_error) = cleanup_review_workspaces(
                &review_cleanup_targets_from_plans(&plans),
                repo_root,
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

        let setup_result = (|| -> anyhow::Result<()> {
            write_parallel_manifest(run_dir, &plans)?;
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

        let run_result = if let Err(error) = setup_result {
            Err(error)
        } else if execution.concurrent_sessions <= 1 {
            run_prepared_reviewers_directly(&plans).await
        } else {
            let mux = build_review_multiplexer(self.common.multiplexer.as_ref())?;
            let mut result = Ok(());
            for chunk in plans.chunks(execution.concurrent_sessions) {
                if let Err(error) =
                    launch_parallel_review_panes(mux.as_ref(), run_dir, repo_root, chunk)
                {
                    result = Err(error);
                    break;
                }
                if let Err(error) = wait_for_parallel_reviewers(chunk).await {
                    result = Err(error);
                    break;
                }
            }
            result
        };
        let archive_result = archive_review_reports(&plans);
        let cleanup_result = cleanup_review_workspaces(
            &review_cleanup_targets_from_plans(&plans),
            repo_root,
            self.common.keep_workspaces,
            false,
        )
        .await;

        let mut final_error = run_result.err();
        if let Err(error) = archive_result {
            if final_error.is_none() {
                final_error = Some(error);
            } else {
                tracing::warn!("failed to archive review reports after review failure: {error:#}");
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

        for reviewer in reviewers {
            let workspace =
                prepare_review_workspace(&self.common, repo_root, reviewer, working_copy).await?;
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
            let prompt = build_reviewer_prompt(
                ah_lib,
                subject,
                &self.common,
                &self.paths,
                reviewer,
                &output_file,
            )?;
            let prompt_file =
                workspace_run_dir.join("prompts").join(format!("{reviewer}.prompt.md"));
            fs::write(&prompt_file, &prompt.body)
                .with_context(|| format!("failed to write prompt {}", prompt_file.display()))?;

            let archived_prompt_file = archive_prompt_dir.join(format!("{reviewer}.prompt.md"));
            if archived_prompt_file != prompt_file {
                fs::write(&archived_prompt_file, &prompt.body).with_context(|| {
                    format!(
                        "failed to archive prompt {}",
                        archived_prompt_file.display()
                    )
                })?;
            }

            let archived_output_file =
                archive_report_dir.join(format!("ah-review-{reviewer}.json"));
            let status_file = run_dir.join(format!("ah-review-{reviewer}.status"));
            let args = build_launcher_args(
                &self.common,
                &prompt_file,
                &workspace.exec_path,
                WorkingCopyMode::InPlace,
            )?;
            let command =
                build_review_shell_command(&args, &workspace.exec_path, &status_file, repo_root)?;
            plans.push(ParallelReviewerRun {
                reviewer: reviewer.clone(),
                workspace,
                prompt_file,
                archived_prompt_file,
                output_file,
                archived_output_file,
                status_file,
                args,
                command,
            });
        }

        Ok(())
    }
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
    let harness = ah_lib
        .review_harness()
        .context("failed to load shared review harness from ah-lib")?;
    let dynamic_context = dynamic_prompt_context(subject, common, paths);

    reviewers
        .iter()
        .map(|reviewer| {
            let output_file = run_dir.join(format!("ah-review-{reviewer}.json"));
            build_reviewer_prompt_with_context(
                ah_lib,
                &harness,
                &dynamic_context,
                reviewer,
                &output_file,
            )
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
    let harness = ah_lib
        .review_harness()
        .context("failed to load shared review harness from ah-lib")?;
    let dynamic_context = dynamic_prompt_context(subject, common, paths);
    build_reviewer_prompt_with_context(ah_lib, &harness, &dynamic_context, reviewer, output_file)
}

fn build_reviewer_prompt_with_context(
    ah_lib: &AhLib,
    harness: &str,
    dynamic_context: &str,
    reviewer: &str,
    output_file: &Path,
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
        harness.replace("${output_file}", &output_file.display().to_string()),
        dynamic_context.to_string(),
    ];
    parts.extend(role_prompts);
    Ok(ReviewerPrompt {
        reviewer: reviewer.to_string(),
        body: parts.join("\n\n"),
        output_file: output_file.to_path_buf(),
    })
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

    if !paths.is_empty() {
        context.push('\n');
        context.push_str("## Path Filter\n");
        context.push_str(&format_path_filter(paths));
        context.push('\n');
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
            fs::write(&prompt_file, &prompt.body)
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
        reviewer_count
    } else {
        1
    };

    Ok(ReviewExecution {
        working_copy,
        concurrent_sessions,
    })
}

fn build_launcher_args(
    common: &ReviewCommonArgs,
    prompt_file: &Path,
    repo_root: &Path,
    working_copy: WorkingCopyMode,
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
    ]);

    if let Some(model) = &common.model {
        args.push("--model".to_string());
        args.push(model.clone());
    }
    if let Some(account) = &common.account {
        args.push("--account".to_string());
        args.push(account.clone());
    }
    if common.no_sandbox {
        args.push("--no-sandbox".to_string());
    }
    if let Some(allow_network) = common.allow_network {
        args.push("--allow-network".to_string());
        args.push(allow_network.to_string());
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LauncherCommand {
    subcommand: &'static str,
    extra_args: &'static [&'static str],
}

fn launcher_for_agent(agent: AgentSoftware) -> anyhow::Result<LauncherCommand> {
    let launcher = match agent {
        AgentSoftware::Codex => LauncherCommand {
            subcommand: "codex",
            extra_args: &[],
        },
        AgentSoftware::Claude => LauncherCommand {
            subcommand: "claude",
            extra_args: &[],
        },
        AgentSoftware::Copilot => LauncherCommand {
            subcommand: "copilot",
            extra_args: &[],
        },
        AgentSoftware::Gemini => LauncherCommand {
            subcommand: "gemini",
            extra_args: &[],
        },
        AgentSoftware::Opencode => LauncherCommand {
            subcommand: "opencode",
            extra_args: &[],
        },
        AgentSoftware::Qwen => LauncherCommand {
            subcommand: "qwen",
            extra_args: &[],
        },
        AgentSoftware::CursorCli => LauncherCommand {
            subcommand: "cursor",
            extra_args: &[],
        },
        AgentSoftware::Goose => LauncherCommand {
            subcommand: "goose",
            extra_args: &[],
        },
        AgentSoftware::Amp => LauncherCommand {
            subcommand: "amp",
            extra_args: &[],
        },
        AgentSoftware::CloudCodex => LauncherCommand {
            subcommand: "codex",
            extra_args: &["--cloud"],
        },
        AgentSoftware::CloudCopilot => LauncherCommand {
            subcommand: "copilot",
            extra_args: &["--cloud"],
        },
        AgentSoftware::CloudCursor => LauncherCommand {
            subcommand: "cursor",
            extra_args: &["--cloud"],
        },
        AgentSoftware::CloudJules => LauncherCommand {
            subcommand: "gemini",
            extra_args: &["--cloud"],
        },
        AgentSoftware::Acp => {
            anyhow::bail!(
                "ah review launches direct foreground agents; --agent acp is not supported here"
            );
        }
    };
    Ok(launcher)
}

fn review_run_dir(common: &ReviewCommonArgs, repo_root: &Path) -> PathBuf {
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
    reviewer: &str,
    working_copy: WorkingCopyMode,
) -> anyhow::Result<PreparedReviewWorkspace> {
    if matches!(working_copy, WorkingCopyMode::InPlace) {
        return Ok(PreparedReviewWorkspace {
            exec_path: repo_root.to_path_buf(),
            cleanup_token: None,
            working_copy: WorkingCopyMode::InPlace.as_str().to_string(),
            provider: "none".to_string(),
            task_branch: None,
        });
    }

    let task_id = format!(
        "ah-review-{}-{}",
        reviewer,
        uuid::Uuid::new_v4().simple().to_string().chars().take(8).collect::<String>()
    );
    let executable = std::env::current_exe().context("failed to resolve current ah binary")?;
    let mut command = Command::new(executable);
    command
        .args(["agent", "workspace", "prepare", "--json"])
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
    Ok(PreparedReviewWorkspace {
        exec_path: prepared.exec_path,
        cleanup_token: prepared.cleanup_token,
        working_copy: prepared.working_copy,
        provider: prepared.provider,
        task_branch: prepared.task_branch,
    })
}

fn build_review_multiplexer(
    multiplexer: Option<&crate::tui::TerminalMultiplexer>,
) -> anyhow::Result<Box<dyn Multiplexer + Send + Sync>> {
    let mux_type = if let Some(mux_type) =
        multiplexer.and_then(crate::tui::TerminalMultiplexer::to_core_type)
    {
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
    let title = format!(
        "ah-review-{}",
        run_dir.file_name().and_then(|name| name.to_str()).unwrap_or("security")
    );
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
    }
    println!(
        "Parallel review manifest: {}",
        run_dir.join("parallel-reviewers.json").display()
    );
    Ok(())
}

async fn wait_for_parallel_reviewers(plans: &[ParallelReviewerRun]) -> anyhow::Result<()> {
    let mut completed = BTreeSet::new();
    let mut failures = Vec::new();
    while completed.len() < plans.len() {
        for plan in plans {
            if completed.contains(&plan.reviewer) || !plan.status_file.exists() {
                continue;
            }
            let status_text = fs::read_to_string(&plan.status_file).with_context(|| {
                format!("failed to read status file {}", plan.status_file.display())
            })?;
            let status_code = status_text.trim().parse::<i32>().unwrap_or(1);
            completed.insert(plan.reviewer.clone());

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

            let report = read_review_report(&plan.output_file).with_context(|| {
                format!(
                    "{} reviewer did not produce a valid report at {}",
                    plan.reviewer,
                    plan.output_file.display()
                )
            })?;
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

async fn run_prepared_reviewers_directly(plans: &[ParallelReviewerRun]) -> anyhow::Result<()> {
    let executable = std::env::current_exe().context("failed to resolve current ah binary")?;
    for plan in plans {
        println!("\n--- {} reviewer ---", plan.reviewer);
        println!("{}", format_command_for_display(&plan.args));

        let status = Command::new(&executable)
            .args(&plan.args)
            .current_dir(&plan.workspace.exec_path)
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()
            .await
            .with_context(|| format!("failed to launch {} reviewer", plan.reviewer))?;
        let status_code = status.code().unwrap_or(1);
        fs::write(&plan.status_file, format!("{status_code}\n")).with_context(|| {
            format!("failed to write status file {}", plan.status_file.display())
        })?;

        if !status.success() {
            anyhow::bail!(
                "{} reviewer exited with status {}",
                plan.reviewer,
                status.code().map_or_else(|| "signal".to_string(), |code| code.to_string())
            );
        }

        let report = read_review_report(&plan.output_file).with_context(|| {
            format!(
                "{} reviewer did not produce a valid report at {}",
                plan.reviewer,
                plan.output_file.display()
            )
        })?;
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
    }

    Ok(())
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
        fs::copy(&plan.output_file, &plan.archived_output_file).with_context(|| {
            format!(
                "failed to archive review report {} to {}",
                plan.output_file.display(),
                plan.archived_output_file.display()
            )
        })?;
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewWorkspaceCleanupTarget {
    reviewer: String,
    #[serde(alias = "workspace")]
    exec_path: PathBuf,
    cleanup_token: Option<String>,
    provider: Option<String>,
    task_branch: Option<String>,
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
            provider: Some(plan.workspace.provider.clone()),
            task_branch: plan.workspace.task_branch.clone(),
        })
        .collect()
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

    cleanup_review_workspaces(&targets, &repo_root, false, args.dry_run).await
}

async fn cleanup_review_workspaces(
    targets: &[ReviewWorkspaceCleanupTarget],
    repo_root: &Path,
    keep_workspaces: bool,
    dry_run: bool,
) -> anyhow::Result<()> {
    if keep_workspaces {
        println!("Keeping reviewer workspaces because --keep-workspaces is set.");
        return Ok(());
    }

    let executable = std::env::current_exe().context("failed to resolve current ah binary")?;
    let mut failures = Vec::new();
    for target in targets {
        if let Some(token) = target.cleanup_token.as_deref().filter(|token| !token.is_empty()) {
            if dry_run {
                println!(
                    "Would clean {} workspace: ah agent workspace cleanup --cleanup-token {} --exec-path {}",
                    target.reviewer,
                    display_arg(token),
                    target.exec_path.display()
                );
            } else {
                let output = Command::new(&executable)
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
                    .await
                    .with_context(|| {
                        format!("failed to run workspace cleanup for {}", target.reviewer)
                    })?;
                if !output.status.success() {
                    failures.push(format!(
                        "{} workspace cleanup failed: {}",
                        target.reviewer,
                        String::from_utf8_lossy(&output.stderr).trim()
                    ));
                }
            }
        }

        if target.provider.as_deref() == Some("git") {
            if let Some(branch) =
                target.task_branch.as_deref().filter(|branch| branch.starts_with("ah-review-"))
            {
                if dry_run {
                    println!("Would delete temporary review branch: {branch}");
                } else {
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
                        failures.push(format!(
                            "failed to delete review branch {branch}: {}",
                            String::from_utf8_lossy(&output.stderr).trim()
                        ));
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

fn build_review_shell_command(
    args: &[String],
    cwd: &Path,
    status_file: &Path,
    return_cwd: &Path,
) -> anyhow::Result<String> {
    let executable = std::env::current_exe().context("failed to resolve current ah binary")?;
    let command = format_executable_command(&executable, args);
    let status_tmp = status_file.with_extension("status.tmp");
    let script = format!(
        "cd {cwd}\n{command}\nstatus=$?\nprintf '%s\\n' \"$status\" > {status_tmp}\nmv {status_tmp} {status_file}\ncd {return_cwd}\necho 'ah review finished with status' \"$status\"\nexec ${{SHELL:-sh}}",
        cwd = shell_escape(&cwd.display().to_string()),
        command = command,
        status_tmp = shell_escape(&status_tmp.display().to_string()),
        status_file = shell_escape(&status_file.display().to_string()),
        return_cwd = shell_escape(&return_cwd.display().to_string()),
    );
    Ok(format!("sh -lc {}", shell_escape(&script)))
}

fn format_executable_command(executable: &Path, args: &[String]) -> String {
    let mut rendered = shell_escape(&executable.display().to_string());
    for arg in args {
        rendered.push(' ');
        rendered.push_str(&shell_escape(arg));
    }
    rendered
}

fn shell_escape(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_parallel_manifest(run_dir: &Path, plans: &[ParallelReviewerRun]) -> anyhow::Result<()> {
    let manifest = plans
        .iter()
        .map(|plan| {
            serde_json::json!({
                "reviewer": plan.reviewer,
                "workspace": plan.workspace.exec_path,
                "cleanupToken": plan.workspace.cleanup_token,
                "workingCopy": plan.workspace.working_copy,
                "provider": plan.workspace.provider,
                "taskBranch": plan.workspace.task_branch,
                "promptFile": plan.prompt_file,
                "promptArchiveFile": plan.archived_prompt_file,
                "reportFile": plan.output_file,
                "reportArchiveFile": plan.archived_output_file,
                "statusFile": plan.status_file,
            })
        })
        .collect::<Vec<_>>();
    let path = run_dir.join("parallel-reviewers.json");
    fs::write(&path, serde_json::to_string_pretty(&manifest)?)
        .with_context(|| format!("failed to write parallel manifest {}", path.display()))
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
}

#[derive(Debug)]
struct ParallelReviewerRun {
    reviewer: String,
    workspace: PreparedReviewWorkspace,
    prompt_file: PathBuf,
    archived_prompt_file: PathBuf,
    output_file: PathBuf,
    archived_output_file: PathBuf,
    status_file: PathBuf,
    args: Vec<String>,
    command: String,
}

#[derive(Debug, Deserialize)]
struct ReviewReport {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn common_args() -> ReviewCommonArgs {
        ReviewCommonArgs {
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
            no_sandbox: false,
            allow_network: None,
            web: false,
            jobs: None,
            multiplexer: None,
            working_copy: None,
            fs_snapshots: crate::tui::FsSnapshotsType::Auto,
            output_dir: None,
            prompt_dir: None,
            keep_workspaces: false,
            print_prompts: false,
            dry_run: false,
        }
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
        assert!(prompt.contains("Review authorization-sensitive API boundaries"));
        assert!(prompt.contains("Detector"));
        assert!(!prompt.contains("```diff"));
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
    }

    #[test]
    fn launcher_args_use_direct_foreground_agent_prompt_file() {
        let mut args = common_args();
        args.agent = AgentSoftware::Codex;
        args.model = Some("gpt-5.2".to_string());
        args.allow_network = Some(false);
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
    fn isolated_review_defaults_to_all_reviewers_without_parallel_flag() {
        let mut args = common_args();
        args.working_copy = Some(WorkingCopyMode::Isolated);

        assert_eq!(
            resolve_review_execution(&args, 4).expect("execution"),
            ReviewExecution {
                working_copy: WorkingCopyMode::Isolated,
                concurrent_sessions: 4
            }
        );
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
    fn executable_command_shell_escapes_every_argument() {
        let args = vec![
            "claude".to_string(),
            "--prompt-file".to_string(),
            "/tmp/review's prompt; touch nope".to_string(),
        ];

        assert_eq!(
            format_executable_command(Path::new("/tmp/ah binary"), &args),
            "'/tmp/ah binary' 'claude' '--prompt-file' '/tmp/review'\\''s prompt; touch nope'"
        );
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
            },
            prompt_file: workspace_path.join("target/ah-review/run/prompts/security.prompt.md"),
            archived_prompt_file: run_dir.path().join("prompts/security.prompt.md"),
            output_file: workspace_path.join("target/ah-review/run/ah-review-security.json"),
            archived_output_file: run_dir.path().join("reports/ah-review-security.json"),
            status_file: run_dir.path().join("ah-review-security.status"),
            args: vec!["claude".to_string()],
            command: "true".to_string(),
        };

        write_parallel_manifest(run_dir.path(), &[plan]).expect("write manifest");

        let manifest_path = run_dir.path().join("parallel-reviewers.json");
        let manifest = fs::read_to_string(&manifest_path).expect("manifest");
        assert!(manifest.contains("cleanupToken"));
        assert!(manifest.contains("promptArchiveFile"));
        assert!(manifest.contains("reportArchiveFile"));

        let targets: Vec<ReviewWorkspaceCleanupTarget> =
            serde_json::from_str(&manifest).expect("cleanup targets");
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].exec_path, workspace_path);
        assert_eq!(
            targets[0].cleanup_token.as_deref(),
            Some("git:/tmp/workspace")
        );
        assert_eq!(targets[0].provider.as_deref(), Some("git"));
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
}
