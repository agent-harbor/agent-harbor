// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // CLI command intentionally prints to stdout

//! `ah review` — Run automated review agents.
//!
//! Review execution uses the same foreground launcher path as `ah codex`,
//! `ah claude`, and the other direct agent commands. Each reviewer is launched
//! sequentially as a recorded `ah <agent>` session so progress is visible through
//! the normal Agent Harbor recording/daemon path while fixes land in the current
//! working copy.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::Context as _;
use clap::{Args, Subcommand};
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;

use ah_domain_types::AgentSoftware;
use ah_lib_loader::AhLib;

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

/// Flags shared by `ah review changes` and `ah review codebase`.
#[derive(Args, Clone, Debug)]
pub struct ReviewCommonArgs {
    /// Comma-separated list of reviewer types to run.
    ///
    /// Available reviewers: goal-adherence, test-integrity, security,
    /// dependency-hygiene, architecture, duplication, performance,
    /// concurrency, idioms, compatibility, corner-cases, accessibility.
    ///
    /// Default: all non-conditional reviewers.
    #[arg(long, value_delimiter = ',')]
    pub reviewers: Option<Vec<String>>,

    /// Free-form review focus instructions.
    ///
    /// Repeat this flag to provide multiple focus areas, such as a subsystem,
    /// tenant boundary, workflow, or attack class.
    #[arg(long = "focus", value_name = "TEXT")]
    pub focus: Vec<String>,

    /// Run only the security reviewer unless combined with --reviewers or
    /// other reviewer shortcut flags.
    #[arg(long)]
    pub security: bool,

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

    /// Run reviewers in parallel.
    ///
    /// This is currently rejected because review agents are allowed to fix
    /// issues in the working copy and concurrent edits would be unsafe.
    #[arg(long)]
    pub parallel: bool,

    /// Directory for review prompts and JSON output files.
    #[arg(long = "output-dir")]
    pub output_dir: Option<PathBuf>,

    /// Directory where generated reviewer prompts should be written.
    #[arg(long = "prompt-dir")]
    pub prompt_dir: Option<PathBuf>,

    /// Print generated reviewer prompts to stdout.
    #[arg(long = "print-prompts")]
    pub print_prompts: bool,

    /// Generate prompts and command lines without launching agents.
    #[arg(long)]
    pub dry_run: bool,
}

impl ReviewArgs {
    pub async fn run(self, ah_lib: &AhLib) -> anyhow::Result<()> {
        let invocation = ReviewInvocation::from(self.command);
        invocation.run(ah_lib).await
    }
}

#[derive(Clone, Debug)]
struct ReviewInvocation {
    mode: ReviewSubjectKind,
    target: Option<String>,
    paths: Vec<PathBuf>,
    common: ReviewCommonArgs,
}

impl ReviewInvocation {
    async fn run(self, ah_lib: &AhLib) -> anyhow::Result<()> {
        if self.common.parallel {
            anyhow::bail!(
                "--parallel is not supported for fix-first review execution; \
                 reviewers run sequentially because they may edit the working copy"
            );
        }

        let repo_root = git_repo_root()?;
        let subject = self.review_subject()?;
        if subject.is_empty_changeset() {
            println!("No changes to review.");
            return Ok(());
        }

        let reviewers = resolve_reviewers(&self.common);
        let run_dir = review_run_dir(&self.common, &repo_root);
        fs::create_dir_all(&run_dir)
            .with_context(|| format!("failed to create review output dir {}", run_dir.display()))?;

        println!("Review scope: {}", subject.scope_label());
        println!("Review target:\n{}\n", subject.summary);
        println!(
            "Running {} reviewer(s) sequentially via ah {}: {}",
            reviewers.len(),
            launcher_for_agent(self.common.agent)?.subcommand,
            reviewers.join(", ")
        );
        println!("Review artifacts: {}", run_dir.display());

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
                let args = build_launcher_args(&self.common, &run.prompt_file, &repo_root)?;
                println!("{}: {}", run.reviewer, format_command_for_display(&args));
                println!("  prompt: {}", run.prompt_file.display());
                println!("  report: {}", run.output_file.display());
            }
            return Ok(());
        }

        for run in reviewer_runs {
            self.run_single_reviewer(&run, &repo_root).await?;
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

    async fn run_single_reviewer(&self, run: &ReviewerRun, repo_root: &Path) -> anyhow::Result<()> {
        let args = build_launcher_args(&self.common, &run.prompt_file, repo_root)?;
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
            let prompt_name = reviewer_prompt_name(reviewer).ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown built-in reviewer '{reviewer}'. Use --reviewers with one of: {}",
                    all_reviewer_names().join(", ")
                )
            })?;
            let output_file = run_dir.join(format!("ah-review-{reviewer}.json"));
            let role_prompt = ah_lib
                .review_agent(prompt_name)
                .with_context(|| format!("failed to load reviewer prompt '{prompt_name}'"))?;
            let body = [
                harness.replace("${output_file}", &output_file.display().to_string()),
                dynamic_context.clone(),
                role_prompt,
            ]
            .join("\n\n");
            Ok(ReviewerPrompt {
                reviewer: reviewer.clone(),
                body,
                output_file,
            })
        })
        .collect()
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
        selected.extend(list.iter().map(|name| normalize_reviewer_name(name)));
    }

    add_shortcut_reviewers(common, &mut selected);

    if selected.is_empty() {
        return DEFAULT_REVIEWERS.iter().map(|name| (*name).to_string()).collect();
    }

    selected.into_iter().collect()
}

fn add_shortcut_reviewers(common: &ReviewCommonArgs, selected: &mut BTreeSet<String>) {
    let shortcuts = [
        (common.goal_adherence, "goal-adherence"),
        (common.test_integrity, "test-integrity"),
        (common.security, "security"),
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
}

fn build_launcher_args(
    common: &ReviewCommonArgs,
    prompt_file: &Path,
    repo_root: &Path,
) -> anyhow::Result<Vec<String>> {
    let launcher = launcher_for_agent(common.agent)?;
    let mut args = Vec::new();
    args.push(launcher.subcommand.to_string());
    args.extend(launcher.extra_args.iter().map(|arg| (*arg).to_string()));
    args.extend([
        "--non-interactive".to_string(),
        "--no-viewer".to_string(),
        "--working-copy".to_string(),
        "in-place".to_string(),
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
    common.output_dir.clone().unwrap_or_else(|| {
        repo_root
            .join("target")
            .join("ah-review")
            .join(uuid::Uuid::new_v4().to_string())
    })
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

fn reviewer_prompt_name(reviewer: &str) -> Option<&'static str> {
    match reviewer {
        "goal-adherence" => Some("Goal-Adherence-Reviewer"),
        "test-integrity" => Some("Test-Integrity-Reviewer"),
        "security" => Some("Security-Reviewer"),
        "dependency-hygiene" => Some("Dependency-Hygiene-Reviewer"),
        "architecture" => Some("Architecture-Layering-Reviewer"),
        "duplication" => Some("Duplication-DRY-Reviewer"),
        "performance" => Some("Performance-Reviewer"),
        "concurrency" => Some("Concurrency-Reviewer"),
        "idioms" => Some("Idioms-Conventions-Reviewer"),
        "compatibility" => Some("Compatibility-Policy-Reviewer"),
        "corner-cases" => Some("Corner-Cases-Reviewer"),
        "accessibility" => Some("Accessibility-Reviewer"),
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
            parallel: false,
            output_dir: None,
            prompt_dir: None,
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
        args.focus.push("Review multi-tenant authorization boundaries".to_string());

        let subject = ReviewSubject {
            kind: ReviewSubjectKind::Codebase,
            summary: "Codebase review over all tracked files\nTracked files: 2".to_string(),
            file_list: vec![
                "crates/ah-rest-server/src/lib.rs".to_string(),
                "platform/crates/ah-auth/src/lib.rs".to_string(),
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
        assert!(prompt.contains("Review multi-tenant authorization boundaries"));
        assert!(prompt.contains("Detector"));
        assert!(!prompt.contains("```diff"));
    }

    #[test]
    fn launcher_args_use_direct_foreground_agent_prompt_file() {
        let mut args = common_args();
        args.agent = AgentSoftware::Codex;
        args.model = Some("gpt-5.2".to_string());
        args.allow_network = Some(false);
        let prompt_file = Path::new("/tmp/review prompt.md");
        let repo_root = Path::new("/workspace/repo");

        let command_args = build_launcher_args(&args, prompt_file, repo_root).expect("args");

        assert_eq!(command_args[0], "codex");
        assert!(command_args.contains(&"--non-interactive".to_string()));
        assert!(command_args.windows(2).any(|w| w == ["--prompt-file", "/tmp/review prompt.md"]));
        assert!(command_args.windows(2).any(|w| w == ["--working-copy", "in-place"]));
        assert!(command_args.windows(2).any(|w| w == ["--model", "gpt-5.2"]));
        assert!(command_args.windows(2).any(|w| w == ["--allow-network", "false"]));
    }

    #[test]
    fn default_review_run_dir_is_under_repo_target() {
        let args = common_args();
        let run_dir = review_run_dir(&args, Path::new("/workspace/repo"));

        assert!(run_dir.starts_with("/workspace/repo/target/ah-review"));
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
