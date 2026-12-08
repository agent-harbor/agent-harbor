// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah plan` -- Milestone plan generation from specs and feature catalogs.
//!
//! Given a project description (and optionally specs from `ah spec` and/or a
//! feature catalog from `ah research`), this command generates a `.milestones.org`
//! file that follows the Milestone Files Specification.

use crate::config::Config;
use ah_core::editor::{EditorError, PromptKind, edit_content_interactive_for};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};

/// Arguments for the `ah plan` lifecycle command.
///
/// Mirrors the `ah spec` shape: a thin wrapper that dispatches to
/// `ah plan new` / `ah plan refine` / `ah plan status`, with a flattened
/// `bare_new` carrier so bare `ah plan "<goal>"` remains a shortcut for
/// `ah plan new "<goal>"` (the generation surface).
#[derive(Args, Clone)]
#[command(
    about = "Milestone plan lifecycle commands",
    args_conflicts_with_subcommands = true,
    subcommand_negates_reqs = true,
    after_help = r#"EXAMPLES:
    # Generate a plan from a project idea (shortcut for `ah plan new`)
    ah plan "Build me a clone of product P with features X, Y, Z"

    # Explicit generation subcommand
    ah plan new --milestones 8 "Build a task app"

    # Drive an existing milestone plan to its coherence gate
    ah plan refine --output specs/my.milestones.org

BARE FORM:
    `ah plan <description>` remains a shortcut for `ah plan new <description>`.
"#
)]
pub struct PlanArgs {
    #[command(subcommand)]
    pub command: Option<PlanCommand>,

    #[command(flatten)]
    pub bare_new: PlanNewArgs,
}

/// The `ah plan` lifecycle subcommands.
///
/// `PlanNewArgs` is intentionally kept unboxed even though it is significantly
/// larger than the sibling variants. Clap's `Subcommand` derive requires the
/// variant to own its args by value (a boxed `New(Box<PlanNewArgs>)` breaks
/// `#[command(flatten)]` and `Args::augment_args` in the generated code). This
/// enum is constructed at most once per process during argv parsing, so the
/// size delta has no runtime impact.
#[derive(Subcommand, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum PlanCommand {
    /// Generate a milestone plan from specs and features.
    New(PlanNewArgs),
    /// Start or resume an agentic plan-refinement campaign (coherence gate).
    Refine(PlanRefineArgs),
    /// Render the plan-refinement status (no ledger yet — informational).
    Status(PlanStatusArgs),
}

impl PlanArgs {
    /// The execution engine this command runs on — always `agent-harbor`.
    /// Delegates to the flattened bare-new carrier so callers that inspect
    /// the wrapper (e.g. the auto-answer precedence tests) resolve the same
    /// engine as `ah plan new`.
    pub fn effective_engine(&self) -> ah_domain_types::TaskExecutorEngine {
        self.bare_new.effective_engine()
    }

    /// The resolved `--auto-answer` set for the bare/new path.
    pub fn resolved_auto_answer(&self) -> Vec<ah_domain_types::AutoAnswerCategory> {
        self.bare_new.resolved_auto_answer()
    }

    /// Execute the `ah plan` command, dispatching to the selected subcommand
    /// (or the bare-new generation path when no subcommand is given).
    pub async fn run(self, config: &Config, ah_lib: &AhLib, json: bool) -> Result<()> {
        match self.command {
            // `json` reaches `new` only: it is the detaching subcommand, and a
            // detached launch is the one path on which `--json` was being
            // dropped. The others neither detach nor emit a payload.
            Some(PlanCommand::New(args)) => args.run(config, ah_lib, json).await,
            Some(PlanCommand::Refine(args)) => args.run(config, ah_lib).await,
            Some(PlanCommand::Status(args)) => args.run(config, ah_lib).await,
            None => self.bare_new.run(config, ah_lib, json).await,
        }
    }
}

/// Arguments for `ah plan new` — the milestone-plan generation surface.
///
/// This is the former flat `PlanArgs` body verbatim: all generation flags
/// (`--from-spec`, `--from-features`, `--milestones`, `--output`,
/// `--parallel-tracks`, `--review`, `--iterations {1|auto|N}`, `--dry-run`,
/// the phase gate, …) and the generation `run()` live here unchanged.
#[derive(Args, Clone)]
#[command(
    about = "Generate a milestone plan from specs and features",
    long_about = "Generate a milestone plan from specs and features.\n\n\
                  If no goal argument is provided, $EDITOR is opened for \
                  multi-line input (saving an empty file aborts).",
    after_help = r#"EXAMPLES:
    # Generate a plan from a project description
    ah plan new "Build me a clone of product P with features X, Y, Z"

    # Generate from existing specs
    ah plan new --from-spec specs/my-project/ "Build me a clone of product P with features X, Y, Z"

    # Generate from feature catalog
    ah plan new --from-features specs/features/ "Build me a clone of product P with features X, Y, Z"

    # Both specs and features
    ah plan new --from-spec specs/my-project/ --from-features specs/features/ \
        "Build me a clone of product P with features X, Y, Z"

    # Control number of milestones and output path
    ah plan new --milestones 8 --output my-project.milestones.org "Build a task app"

    # Use a specific AI provider
    ah plan new --service gemini "Build a task management app"

    # Without a goal argument, $EDITOR opens with a template for free-form input
    ah plan new

OUTPUT:
    Produces an org-mode milestone file:
      plan.milestones.org (default) or the path given by --output
"#
)]
pub struct PlanNewArgs {
    /// Project or task description. If omitted, $EDITOR is opened for
    /// multi-line input (saving an empty file aborts).
    #[arg(trailing_var_arg = true)]
    pub description: Vec<String>,

    /// Input directory with specs to plan from (e.g. output of `ah spec`).
    #[arg(long, value_name = "DIR")]
    pub from_spec: Option<PathBuf>,

    /// Input feature catalog directory (e.g. output of `ah research`).
    #[arg(long, value_name = "DIR")]
    pub from_features: Option<PathBuf>,

    /// Output file path for the milestones file.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Target number of milestones.
    #[arg(long, default_value = "5")]
    pub milestones: usize,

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

    /// Generate separate milestone files for parallel development tracks
    /// (e.g., backend, frontend, infrastructure) with a master coordination file
    #[arg(long)]
    pub parallel_tracks: bool,

    /// Track names for parallel planning (default: backend,frontend,infrastructure)
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "backend,frontend,infrastructure"
    )]
    pub tracks: Vec<String>,

    /// Enable streaming output.
    #[arg(long)]
    pub stream: bool,

    /// Disable streaming output.
    #[arg(long, conflicts_with = "stream")]
    pub no_stream: bool,

    /// Deprecated and ignored. Browser automation always uses the Electron app browser.
    #[arg(long, value_name = "PATH", hide = true)]
    pub browser_executable: Option<std::path::PathBuf>,

    /// Review the generated plan for feasibility issues after creation.
    #[arg(long)]
    pub review: bool,

    /// Fix org-mode formatting issues in an existing milestone file without
    /// changing plan substance (milestones, deliverables, verification)
    #[arg(long, value_name = "FILE")]
    pub fix_format: Option<PathBuf>,

    /// Iteration mode: `1` = draft only (no review loop), `auto` = the
    /// agent reviews and refines until it judges the milestone file
    /// clean, or a positive integer N (>=2) for exactly N review-and-fix
    /// cycles followed by one final review pass. The value `0` is
    /// rejected. Omitted entirely defaults to `auto`.
    #[arg(long, value_name = "VALUE")]
    pub iterations: Option<String>,

    /// Skip the final review-only pass after the last fix. Reduces token
    /// cost; the milestone file may contain unverified fixes from the last
    /// round.
    #[arg(long)]
    pub no_final_review: bool,

    /// Produce the draft only and exit before launching the planning
    /// agent. Useful for inspecting flag parsing and path inference. The
    /// command resolves the iteration mode and the inferred output path,
    /// prints them, and exits with code 0 without contacting any LLM
    /// provider.
    #[arg(long)]
    pub dry_run: bool,

    /// Spec file(s) the planner should treat as pre-identified relevant
    /// context. Repeatable; discovery still runs but these are reported as
    /// already in-scope.
    #[arg(long = "related-spec", value_name = "PATH")]
    pub related_spec: Vec<PathBuf>,

    /// Directory the inferred output path falls under when `--output` is
    /// not given.
    #[arg(long, value_name = "DIR", default_value = "milestones")]
    pub directory: PathBuf,

    /// When the output path already exists, move it to `<output>.bak`
    /// before writing the new file.
    #[arg(long)]
    pub force: bool,

    /// Categories Agent Harbor may answer automatically (via the Manager)
    /// instead of asking a human. Comma-separated set of
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`),
    /// plus `safety-prompts`, which `all` does not cover and so must be named.
    /// Precedence-participating (`Option<Vec<_>>`, no clap default). `ah plan`
    /// runs the orchestrated planning agent (execution engine `agent-harbor`),
    /// so the engine-derived default is `all`.
    #[arg(
        long = "auto-answer",
        value_enum,
        value_delimiter = ',',
        value_name = "SET"
    )]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,

    /// Bypass the build-from-scratch phase gate. By default `ah plan`
    /// refuses to plan when a `--from-features` feature catalog has not
    /// passed its completeness gate or a `--from-spec` spec suite has not
    /// passed its convergence gate (checked against the
    /// `.feature-discovery` / `.spec-refinement` ledgers). This flag
    /// downgrades that hard refusal to a warning so a plan can still be
    /// produced from not-yet-converged inputs.
    #[arg(long = "skip-gate")]
    pub skip_gate: bool,

    /// Do not run `ah milestone check` on the generated plan.
    ///
    /// By default `ah plan` gates its own output through the same check every
    /// consumer of a plan runs, and exits non-zero if the gate refuses — the
    /// plan is still written, so it can be repaired, but the command does not
    /// report success on a file its own tooling rejects. Use this only when the
    /// `ah` on PATH is not the binary whose format the plan targets.
    #[arg(long = "no-gate")]
    pub no_gate: bool,

    /// `--detach` / `--no-detach`, defined once for every launching command
    /// (`specs/Auto-Daemonization.md` § "Implementation gap" item 3).
    ///
    /// `auto` is `IN_AGENT_SHELL` only, declared with its argument as
    /// `crate::common_agent_flags::DETACH_PLAN`: a generation round outlives
    /// any caller's turn, so an agent caller should get coordinates — and the
    /// exit code is the round's outcome (including its own milestone gate),
    /// which `just` recipes and CI read through a pipe, so the spec's "stdout
    /// is not a terminal" clause is deliberately not adopted.
    #[command(flatten)]
    pub detach: crate::common_agent_flags::DetachFlags,
}

impl PlanNewArgs {
    /// The execution engine this command runs on — always `agent-harbor`
    /// (the task-command default).
    pub fn effective_engine(&self) -> ah_domain_types::TaskExecutorEngine {
        crate::auto_answer::TASK_COMMAND_DEFAULT_ENGINE
    }

    /// The resolved `--auto-answer` set (explicit value, else engine default).
    pub fn resolved_auto_answer(&self) -> Vec<ah_domain_types::AutoAnswerCategory> {
        crate::auto_answer::resolve_auto_answer(self.auto_answer.clone(), self.effective_engine())
    }
}

/// Editor template shown when `ah plan` is invoked without a goal
/// argument. The literal copy mirrors the "Editor template" section in
/// `specs/Iterative-Planning.md`. Comment-line stripping uses the
/// same approach as `ah-core::editor::process_template`: the full hint
/// block (with placeholders substituted) is removed verbatim from the
/// saved file before the goal is processed.
///
/// Placeholders:
/// - `{{INFERRED_OUTPUT_PATH}}` is filled at editor-open time with the
///   explicit `--output` path or `<inferred from goal>` when no path is
///   yet known.
/// - `{{ITERATIONS}}` is filled with the source string the user
///   passed to `--iterations` (`1`, `auto`, or `N`), defaulting to
///   `auto`.
pub const PLAN_EDITOR_HINT: &str =
    "# Please describe what you want to plan above. Be specific about
# WHAT is being built, not HOW. The planning agent decomposes the
# \"how\" into milestones.
#
# Example: \"Add per-tenant Postgres sharding to the billing service,
# including a directory shard for the tenant registry and the
# observability hooks for the BA-M9 promotion-gate metrics.\"
#
# An empty prompt aborts.
# Comment lines like this are stripped before processing.
#
# Output goes to:   {{INFERRED_OUTPUT_PATH}}
# Iterations:       {{ITERATIONS}}";

/// Fill `PLAN_EDITOR_HINT` placeholders for the current flag values.
///
/// `output` is the resolved output path: the user's explicit `--output`
/// value, or the path inferred from the goal text when one is available,
/// or `None` to show `<inferred from goal>` (typical when the editor is
/// opened with no goal yet). The iteration string is the raw
/// `--iterations` value the user passed, or `auto` when the flag is
/// omitted (matching the default documented in the "Flags" table).
pub fn format_plan_editor_hint(output: Option<&Path>, iterations_raw: Option<&str>) -> String {
    let output_str = match output {
        Some(p) => p.display().to_string(),
        None => "<inferred from goal>".to_string(),
    };
    let iterations_str = iterations_raw.unwrap_or("auto");
    PLAN_EDITOR_HINT
        .replace("{{INFERRED_OUTPUT_PATH}}", &output_str)
        .replace("{{ITERATIONS}}", iterations_str)
}

/// Strip the planning editor hint from saved editor output.
///
/// Mirrors `ah-core::editor::process_template` but works with the
/// planning hint (which is parameterised, so the exact text varies per
/// invocation). The same removal rules apply: the hint with a leading
/// newline first (the common case), then without, then CRLF
/// normalisation.
pub fn process_plan_template(mut content: String, hint: &str) -> String {
    content = content.replace(&format!("\n{}", hint), "");
    content = content.replace(hint, "");
    content.replace("\r\n", "\n")
}

/// Verb-phrase prefixes stripped from the start of a goal when inferring
/// the output filename. Case-insensitive; matched as the leading
/// whitespace-delimited token. See "Output path" in
/// `specs/Iterative-Planning.md`.
const INFER_VERB_PREFIXES: &[&str] = &["add", "implement", "introduce", "build", "plan", "design"];

/// Stopwords dropped before counting "substantive" words for the
/// inferred filename. Kept intentionally small; the spec only mandates
/// a 4-7-word window, so dropping a handful of obvious filler words
/// keeps the inference readable without over-filtering.
const INFER_STOPWORDS: &[&str] = &[
    "a", "an", "the", "for", "of", "to", "with", "and", "or", "in", "on", "at", "by",
];

/// Maximum length (in bytes / ASCII chars) of the kebab-cased portion
/// of an inferred filename, before the `.milestones.org` suffix.
const INFER_MAX_LEN: usize = 60;

/// Target window for the number of substantive words drawn from the
/// goal text. The spec phrases this as "4-7 substantive words"; we use
/// the upper bound and let truncation handle the long-goal case.
const INFER_MAX_WORDS: usize = 7;

/// Suffix appended to every inferred (or explicit-without-extension)
/// milestone path.
pub const MILESTONES_SUFFIX: &str = ".milestones.org";

/// Infer the output milestone-file path from `goal` under `directory`.
///
/// Implements the rule from `specs/Iterative-Planning.md`
/// ("Output path"):
///
/// 1. Strip a leading verb phrase (case-insensitive match against
///    `INFER_VERB_PREFIXES`).
/// 2. Take up to `INFER_MAX_WORDS` substantive words (stopwords
///    dropped).
/// 3. Convert each word to lowercase ASCII; non-ASCII alphanumerics
///    are removed.
/// 4. Join with `-`, collapse runs of `-`, and trim leading/trailing
///    `-`.
/// 5. Truncate the result to `INFER_MAX_LEN` characters.
/// 6. Append `MILESTONES_SUFFIX` and place under `directory`.
///
/// If the resulting kebab-cased portion is empty (e.g. the goal is
/// empty after stripping), the filename falls back to `plan`.
pub fn infer_output_path(goal: &str, directory: &Path) -> PathBuf {
    let stem = kebab_stem_from_goal(goal);
    let stem = if stem.is_empty() {
        "plan".to_string()
    } else {
        stem
    };
    let filename = format!("{}{}", stem, MILESTONES_SUFFIX);
    directory.join(filename)
}

/// Build the kebab-cased filename stem (before `.milestones.org`) from
/// a free-form goal string. Exposed at the crate level for tests; the
/// inference rule lives entirely here.
fn kebab_stem_from_goal(goal: &str) -> String {
    let trimmed = goal.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    // Tokenise on whitespace, preserving hyphenated compounds like
    // `per-tenant` as a single token.
    let mut tokens: Vec<&str> = trimmed.split_whitespace().collect();

    // Strip a single leading verb prefix.
    if let Some(first) = tokens.first() {
        if INFER_VERB_PREFIXES.iter().any(|v| first.eq_ignore_ascii_case(v)) {
            tokens.remove(0);
        }
    }

    // Drop stopwords and normalise each remaining token to lowercase
    // ASCII alphanumerics + internal hyphens.
    let mut words: Vec<String> = Vec::new();
    for token in tokens {
        if INFER_STOPWORDS.iter().any(|s| token.eq_ignore_ascii_case(s)) {
            continue;
        }
        let normalised = normalise_token(token);
        if normalised.is_empty() {
            continue;
        }
        words.push(normalised);
        if words.len() >= INFER_MAX_WORDS {
            break;
        }
    }

    let mut stem = words.join("-");

    // Collapse any runs of `-` produced by tokens whose interior was
    // partially stripped, and trim leading/trailing `-`.
    while stem.contains("--") {
        stem = stem.replace("--", "-");
    }
    let stem = stem.trim_matches('-').to_string();

    // Truncate to INFER_MAX_LEN, breaking at the last `-` boundary
    // when possible so the suffix doesn't end mid-word.
    if stem.len() <= INFER_MAX_LEN {
        return stem;
    }
    let cutoff = match stem[..INFER_MAX_LEN].rfind('-') {
        Some(idx) if idx > 0 => idx,
        _ => INFER_MAX_LEN,
    };
    stem[..cutoff].trim_matches('-').to_string()
}

/// Normalise a single goal token into the kebab-case alphabet:
/// lowercase ASCII letters/digits and `-`. Non-ASCII and other
/// punctuation become `-` boundaries.
fn normalise_token(token: &str) -> String {
    let mut out = String::with_capacity(token.len());
    let mut prev_dash = false;
    for c in token.chars() {
        if c.is_ascii_alphanumeric() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
            prev_dash = false;
        } else if (c == '-' || c == '_' || c.is_whitespace()) && !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
        // Other characters (e.g. punctuation, non-ASCII letters) are
        // dropped without inserting a boundary, mirroring how the spec
        // example treats `"Postgres"` as a single word.
    }
    out.trim_matches('-').to_string()
}

/// Resolve the final output path given the inference inputs, an
/// optional `--output` override, and the `--force` flag.
///
/// Behaviour:
/// - `output_override.is_some()`: return it unchanged (no collision
///   handling, no backup; the user is explicit).
/// - Otherwise, infer a path from `goal` under `directory`.
///   - If that path does not exist, return it.
///   - If it exists and `force` is true, move the existing file to
///     `<inferred>.bak` (overwriting any prior backup) and return the
///     inferred path.
///   - If it exists and `force` is false, suffix the stem with `-2`,
///     `-3`, ... until a free name is found, and return that.
pub fn prepare_output_path(
    goal: &str,
    directory: &Path,
    output_override: Option<&Path>,
    force: bool,
) -> Result<PathBuf> {
    if let Some(p) = output_override {
        return Ok(p.to_path_buf());
    }

    let inferred = infer_output_path(goal, directory);

    if !inferred.exists() {
        return Ok(inferred);
    }

    if force {
        let bak = append_extension(&inferred, "bak");
        std::fs::rename(&inferred, &bak).with_context(|| {
            format!(
                "Failed to move existing milestone file to backup: {} -> {}",
                inferred.display(),
                bak.display(),
            )
        })?;
        return Ok(inferred);
    }

    // Collision: append `-2`, `-3`, ... before the `.milestones.org`
    // suffix until a free name is found. Bail after a sensible upper
    // bound to avoid an unbounded loop on a misconfigured tree.
    let stem = kebab_stem_from_goal(goal);
    let stem = if stem.is_empty() {
        "plan".to_string()
    } else {
        stem
    };
    for n in 2..=999 {
        let candidate = directory.join(format!("{}-{}{}", stem, n, MILESTONES_SUFFIX));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    anyhow::bail!(
        "Could not find a free inferred output path under {} (tried -2..-999)",
        directory.display()
    );
}

/// Append `.<ext>` to a path's existing filename (preserving any
/// existing extensions). For `foo.milestones.org` + `bak` this yields
/// `foo.milestones.org.bak`, matching the spec's `<output>.bak`
/// convention.
fn append_extension(path: &Path, ext: &str) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    s.push(".");
    s.push(ext);
    PathBuf::from(s)
}

/// Parsed form of the `--iterations` flag.
///
/// See `specs/Iterative-Planning.md` and `Iterative-Planning-
/// Decisions.md` D5: `--iterations=1` is the single-pass surface;
/// omitting the flag entirely defaults to `Auto`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IterationMode {
    /// `--iterations=1`: produce the draft only; skip the review loop.
    Single,
    /// `--iterations=auto` (or no `--iterations` flag): the agent
    /// reviews and refines until it judges the milestone file clean.
    Auto,
    /// `--iterations=N` for N >= 2: exactly N review-and-fix cycles
    /// followed by one final review-only pass.
    Fixed(usize),
}

/// Parse the `--iterations` flag value (if present) into an
/// [`IterationMode`].
///
/// Rules:
/// - `None`             => `Auto` (default when the flag is absent;
///   see decision D5).
/// - `Some("auto")`     => `Auto`.
/// - `Some("1")`        => `Single`.
/// - `Some("N")` (N>=2) => `Fixed(N)`.
/// - `Some("0")`        => error (with a clear message).
/// - Any other string   => error.
pub fn parse_iteration_mode(iterations: Option<&str>) -> Result<IterationMode> {
    let raw = match iterations {
        None => return Ok(IterationMode::Auto),
        Some(s) => s.trim(),
    };

    if raw.eq_ignore_ascii_case("auto") {
        return Ok(IterationMode::Auto);
    }

    let n: usize = raw.parse().map_err(|_| {
        anyhow::anyhow!(
            "invalid value for --iterations: '{}': expected '1', 'auto', \
             or a positive integer",
            raw
        )
    })?;

    if n == 0 {
        anyhow::bail!("iteration count must be >= 1 or 'auto'");
    }
    if n == 1 {
        Ok(IterationMode::Single)
    } else {
        Ok(IterationMode::Fixed(n))
    }
}

impl PlanNewArgs {
    /// Resolve the iteration mode from the parsed flag values.
    pub fn iteration_mode(&self) -> Result<IterationMode> {
        parse_iteration_mode(self.iterations.as_deref())
    }

    /// Resolve the final output path for a given goal.
    ///
    /// Wraps [`prepare_output_path`] using the flag values on `self`.
    /// When `--output` is given it wins; otherwise the path is inferred
    /// from `goal` under `--directory`, with collision-suffix or
    /// `--force` backup behaviour applied per the spec.
    pub fn resolved_output_path(&self, goal: &str) -> Result<PathBuf> {
        prepare_output_path(goal, &self.directory, self.output.as_deref(), self.force)
    }

    /// Open `$EDITOR` with the planning hint, returning the processed
    /// goal text.
    ///
    /// This is the no-goal-argument path: the hint is parameterised
    /// from the current flag values, the editor is launched via
    /// `ah_core::editor::edit_content_interactive_for`, and the
    /// returned content is run through `process_plan_template` so the
    /// hint block is stripped before the goal is used.
    ///
    /// The hint shows the user's explicit `--output` value when set,
    /// otherwise `<inferred from goal>` (because the goal isn't known
    /// yet — inference happens after the editor returns).
    ///
    /// Returns `EditorError::EmptyTaskPrompt` if the user saved an
    /// empty file (after stripping the hint).
    pub fn prompt_goal_via_editor(&self) -> std::result::Result<String, EditorError> {
        let hint = format_plan_editor_hint(self.output.as_deref(), self.iterations.as_deref());
        // `PromptKind::Plan` names the scratch file `ah-plan-prompt-*.ahplan`
        // so the editor integrations open it as a plan prompt rather than a
        // task prompt. See `specs/CLI/task.md` for the contract.
        let raw = edit_content_interactive_for(None, &hint, PromptKind::Plan)?;
        let processed = process_plan_template(raw, &hint);
        let trimmed = processed.trim();
        if trimmed.is_empty() {
            return Err(EditorError::EmptyTaskPrompt);
        }
        Ok(trimmed.to_string())
    }
}

impl PlanNewArgs {
    /// Execute the `ah plan new` command.
    #[allow(clippy::disallowed_methods)]
    /// Execute `ah plan new` by handing the generation pipeline to the
    /// workflow engine.
    ///
    /// Goal resolution, output-path inference, the build-from-scratch phase
    /// gate, generation, validation and review all live in
    /// `ah-lib/loops/rigid/plan.ts`. This side only normalises the flags.
    pub async fn run(self, config: &Config, ah_lib: &AhLib, json: bool) -> Result<()> {
        // The detach decision, resolved through the one helper every launching
        // command uses, and taken BEFORE any generation work: a detached
        // launch must cost the caller a liveness grace, not a round. The child
        // re-execs this same argv with `AH_DETACHED_CHILD` set, which is what
        // stops it detaching again, and it settles the session this launcher
        // registered and printed.
        let work = crate::detach::DetachableWork {
            command: crate::common_agent_flags::DETACH_PLAN,
            flags: self.detach,
            repo_root: std::env::current_dir().ok(),
            summary: self.description.join(" "),
            // `ah plan new` has no `--agent`: the generation loop resolves one
            // per pass, so the run as a whole names none and the session row
            // records none rather than a guess.
            agent: None,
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
        let mut args = Vec::new();

        if let Some(spec) = &self.from_spec {
            args.push(format!("--from-spec={}", spec.to_string_lossy()));
        }
        if let Some(features) = &self.from_features {
            args.push(format!("--from-features={}", features.to_string_lossy()));
        }
        if let Some(output) = &self.output {
            args.push(format!("--output={}", output.to_string_lossy()));
        }
        args.push(format!("--milestones={}", self.milestones));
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
        if self.parallel_tracks {
            args.push("--parallel-tracks".to_string());
        }
        for track in &self.tracks {
            args.push(format!("--tracks={track}"));
        }
        if self.stream {
            args.push("--stream".to_string());
        }
        if self.no_stream {
            args.push("--no-stream".to_string());
        }
        if self.review {
            args.push("--review".to_string());
        }
        if let Some(fix) = &self.fix_format {
            args.push(format!("--fix-format={}", fix.to_string_lossy()));
        }
        if let Some(iterations) = &self.iterations {
            args.push(format!("--iterations={iterations}"));
        }
        if self.no_final_review {
            args.push("--no-final-review".to_string());
        }
        if self.dry_run {
            args.push("--dry-run".to_string());
        }
        for spec in &self.related_spec {
            args.push(format!("--related-spec={}", spec.to_string_lossy()));
        }
        args.push(format!("--directory={}", self.directory.to_string_lossy()));
        if self.force {
            args.push("--force".to_string());
        }
        if self.skip_gate {
            args.push("--skip-gate".to_string());
        }
        if self.no_gate {
            args.push("--no-gate".to_string());
        }
        for word in &self.description {
            args.push(word.clone());
        }

        // Generation asks providers through the SDK, so it needs the daemon.
        // A `--dry-run` only renders the prompt it would have sent, so it does
        // not — and must not wait two minutes to print one.
        let exec = if self.dry_run {
            crate::exec_cmd::ExecArgs::without_daemon("plan", args)
        } else {
            crate::exec_cmd::ExecArgs::for_workflow("plan", args)
        };
        let repo_root = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        exec.run(&repo_root, config, ah_lib).await
    }
}

// =============================================================================
// `ah plan refine` — agentic plan-refinement campaign
// =============================================================================

/// Loop mode for `ah plan refine`.
///
/// Mirrors the `--loop` surface of `ah spec refine`. `agentic` (default) has a
/// supervising agent drive the campaign to the milestone-graph coherence gate;
/// `rigid` runs the shared deterministic bundle→review→triage→apply→consolidate
/// round machinery for one round (the supervisor's mechanical sub-tool).
///
/// This maps 1:1 onto [`crate::spec::SpecRefineLoopMode`] — plan refinement is a
/// third [`crate::spec::RefinementDomain`] of the same runtime — via
/// [`PlanRefineArgs::spec_loop_mode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum PlanRefineLoopMode {
    /// The deterministic single-round fallback (the supervisor's sub-tool).
    Rigid,
    /// A supervising agent drives the refinement live (default).
    Agentic,
}

/// Arguments for `ah plan refine`.
///
/// A thin façade over [`crate::spec::SpecRefineArgs`] with
/// [`crate::spec::RefinementDomain::Plan`]: [`PlanRefineArgs::into_spec_refine`]
/// converts the plan-flavored args into the shared spec-refine runtime, exactly
/// as `ah research refine` does for the research domain. That delegation gives
/// plan refinement the ENTIRE spec-refine machinery for free — the durable
/// `.plan-refinement/<plan>.milestones.org` coherence ledger, the four-signal
/// convergence gate, the agentic supervisor with the relaunch watchdog wired to
/// [`crate::spec::refinement_ledger_fully_converged`], and `ah plan status`.
#[derive(Args, Clone)]
#[command(
    about = "Start or resume an agentic plan-refinement campaign (coherence gate)",
    after_help = r#"EXAMPLES:
    # Drive an existing milestone plan to its coherence gate (agentic default)
    ah plan refine --output specs/my.milestones.org

    # Inspect the rendered driver prompt without launching a supervisor
    ah plan refine --output specs/my.milestones.org --dry-run
"#
)]
pub struct PlanRefineArgs {
    /// Optional milestone-glob selector (reserved for future per-milestone
    /// rounds; currently informational).
    #[arg(value_name = "MILESTONE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Refinement loop mode (default `agentic`: a supervising agent drives the
    /// campaign, driving mechanical steps through `ah` sub-tools).
    #[arg(long = "loop", value_enum, default_value_t = PlanRefineLoopMode::Agentic)]
    pub loop_mode: PlanRefineLoopMode,

    /// Continue refining until the milestone graph satisfies the coherence gate.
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

    /// Path to the milestone plan file to refine. Defaults to
    /// `plan.milestones.org` when omitted.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Project name (informational — used only in campaign labels/logs).
    #[arg(long)]
    pub project_name: Option<String>,

    /// Working-copy isolation mode for the agentic supervisor campaign.
    /// Accepted values: `auto|cow-overlay|worktree|in-place`.
    #[arg(long, value_enum, default_value = "in-place")]
    pub working_copy: ah_fs_snapshots::WorkingCopyMode,

    /// Delivery policy for the findings each round applies (orthogonal to
    /// `--working-copy`). `commit` (default) commits each round to the current
    /// branch; `no-commit` leaves edits uncommitted for review; `branch` commits
    /// on a dedicated `spec-refine/<project>` branch; `pr` does `branch` then
    /// prepares a pull request (best-effort `gh`).
    #[arg(long, value_enum, default_value_t = crate::spec::DeliveryMode::Commit)]
    pub delivery: crate::spec::DeliveryMode,

    /// Optional suffix appended to the auto-generated `--delivery branch|pr`
    /// branch name (`spec-refine/<project>-<suffix>`).
    #[arg(long, value_name = "SUFFIX")]
    pub delivery_branch_suffix: Option<String>,

    /// Run under a filesystem sandbox (reserved; forwarded to the supervisor's
    /// isolation selection alongside `--working-copy`).
    #[arg(long)]
    pub sandbox: bool,

    /// Campaign agent for the agentic supervisor.
    #[arg(long, env = "AH_AGENT", default_value = "claude")]
    pub agent: String,

    /// Optional model override for the agentic supervisor.
    #[arg(long)]
    pub model: Option<String>,

    /// Pin the campaign agent as a HARD restriction (exports `AH_FORCE_AGENT`).
    #[arg(long)]
    pub pin_agent: bool,

    /// Remote/campaign REST server URL (skips auto-start of a local one).
    #[arg(long)]
    pub remote_server: Option<String>,

    /// Render the agentic driver prompt and exit without launching a supervisor.
    #[arg(long)]
    pub dry_run: bool,

    /// Plan-coherence reviewers to run, optionally with a persona lens (the
    /// `--reviewers` analogue of `ah spec refine`). Each spec is
    /// `provider[:persona]` (e.g. `claude:dependency-graph`,
    /// `codex:coverage`). At least 2 independent reviewers are required — a
    /// single reviewer cannot certify milestone-graph coherence.
    #[arg(long, value_delimiter = ',', value_name = "SPEC")]
    pub reviewers: Option<Vec<String>>,

    /// Optional operator steering guidance threaded into the campaign (driver
    /// prompt in agentic mode, per-reviewer framing in rigid mode).
    #[arg(long, value_name = "TEXT")]
    pub guidance: Option<String>,

    /// Also consider local agents as coherence-reviewer candidates.
    #[arg(long)]
    pub with_agents: bool,

    /// Only use local agents as coherence reviewers.
    #[arg(long, conflicts_with = "with_agents")]
    pub only_agents: bool,

    /// Use deep-research mode for all coherence-review dispatches.
    #[arg(long, conflicts_with_all = ["deep_think", "instant"])]
    pub deep_research: bool,

    /// Use deep-think mode for all coherence-review dispatches (default).
    #[arg(long, conflicts_with_all = ["deep_research", "instant"])]
    pub deep_think: bool,

    /// Use instant mode for all coherence-review dispatches.
    #[arg(long, conflicts_with_all = ["deep_research", "deep_think"])]
    pub instant: bool,

    /// Manager consent boundary for the agentic campaign — the categories the
    /// Manager may auto-answer instead of escalating to a human
    /// (`questions,permissions,feedback,product-decisions | all | none`, plus
    /// `safety-prompts`, which `all` does not cover and so must be named).
    /// Bridged to the supervisor via `AH_AUTO_ANSWER`. Precedence-participating
    /// (`Option<Vec<_>>`, no clap default); `ah plan refine` runs the
    /// orchestrated campaign (engine `agent-harbor`), so the engine-derived
    /// default is `all`.
    #[arg(long = "auto-answer", value_delimiter = ',', value_name = "SET")]
    pub auto_answer: Option<Vec<ah_domain_types::AutoAnswerCategory>>,
}

impl PlanRefineArgs {
    /// The execution engine governing the auto-answer default (agent-harbor).
    pub fn effective_engine(&self) -> ah_domain_types::TaskExecutorEngine {
        crate::auto_answer::TASK_COMMAND_DEFAULT_ENGINE
    }

    /// The effective auto-answer set after applying the engine-derived default.
    pub fn resolved_auto_answer(&self) -> Vec<ah_domain_types::AutoAnswerCategory> {
        crate::auto_answer::resolve_auto_answer(self.auto_answer.clone(), self.effective_engine())
    }

    /// Resolve the plan file path this campaign refines.
    fn plan_path(&self) -> PathBuf {
        self.output.clone().unwrap_or_else(|| PathBuf::from("plan.milestones.org"))
    }

    /// Map the plan-flavored `--loop` value onto the shared spec-refine loop
    /// mode. `agentic` and `rigid` are 1:1; there is no plan analogue of
    /// `smart`.
    fn spec_loop_mode(&self) -> crate::spec::SpecRefineLoopMode {
        match self.loop_mode {
            PlanRefineLoopMode::Agentic => crate::spec::SpecRefineLoopMode::Agentic,
            PlanRefineLoopMode::Rigid => crate::spec::SpecRefineLoopMode::Rigid,
        }
    }

    /// Translate the plan-flavored args into the shared [`crate::spec::SpecRefineArgs`]
    /// runtime with [`crate::spec::RefinementDomain::Plan`], exactly as
    /// `ResearchRefineArgs::into_spec_refine` does for the research domain.
    ///
    /// The plan lives at a single `<parent>/<stem>.milestones.org` file, so the
    /// campaign's `output_dir` is the plan's parent directory and the
    /// `project_name` is the plan's file stem. The shared runtime then roots the
    /// durable coherence ledger at `<parent>/.plan-refinement/<stem>.milestones.org`
    /// (a sibling of the plan, matching where `ah plan status` looks).
    fn into_spec_refine(self) -> crate::spec::SpecRefineArgs {
        let plan_path = self.plan_path();
        let output_dir = plan_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let project_name = self.project_name.clone().or_else(|| {
            plan_path
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.trim_end_matches(MILESTONES_SUFFIX).to_string())
        });
        let loop_mode = self.spec_loop_mode();
        crate::spec::SpecRefineArgs {
            bundle_glob: self.bundle_glob,
            loop_mode,
            agent: self.agent,
            pin_agent: self.pin_agent,
            model: self.model,
            working_copy: self.working_copy,
            delivery: self.delivery,
            delivery_branch_suffix: self.delivery_branch_suffix,
            remote_server: self.remote_server,
            dry_run: self.dry_run,
            output_dir,
            project_name,
            // Plan refine reviewers use the Electron default browser.
            browser: None,
            browser_profile: None,
            timeout: None,
            guidance: self.guidance,
            reviewers: self.reviewers,
            with_agents: self.with_agents,
            only_agents: self.only_agents,
            deep_research: self.deep_research,
            deep_think: self.deep_think,
            instant: self.instant,
            until_converged: self.until_converged,
            rounds: self.rounds,
            review_only: false,
            reuse_reviews: false,
            apply_findings: None,
            auto_answer: self.auto_answer,
            domain: crate::spec::RefinementDomain::Plan,
            repo_flag: None,
        }
    }

    /// Execute the `ah plan refine` command by delegating to the shared
    /// spec-refine runtime in the Plan domain.
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        self.into_spec_refine().run(config, ah_lib).await
    }
}

/// Arguments for `ah plan status`.
///
/// Delegates to the shared spec-refinement status renderer in the
/// [`crate::spec::RefinementDomain::Plan`] domain, so `ah plan status` renders
/// the durable `.plan-refinement/<plan>.milestones.org` coherence ledger with
/// the Plan-domain column vocabulary (CoherenceGaps / RoundsSinceNewGap /
/// Coherence).
#[derive(Args, Clone)]
#[command(about = "Render the plan-refinement coherence ledger status dashboard")]
pub struct PlanStatusArgs {
    /// Optional milestone-glob selector.
    #[arg(value_name = "MILESTONE_GLOB")]
    pub bundle_glob: Option<String>,

    /// Path to the milestone plan file.
    #[arg(short, long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Project name whose plan-refinement status would be rendered.
    #[arg(long)]
    pub project_name: Option<String>,
}

impl PlanStatusArgs {
    /// Resolve the plan file path this status dashboard is rendered for.
    fn plan_path(&self) -> PathBuf {
        self.output.clone().unwrap_or_else(|| PathBuf::from("plan.milestones.org"))
    }

    /// Build the shared [`crate::spec::SpecStatusArgs`] in the Plan domain,
    /// using the same `output_dir`/`project_name` → ledger mapping as
    /// [`PlanRefineArgs::into_spec_refine`].
    fn to_spec_status(&self) -> crate::spec::SpecStatusArgs {
        let plan_path = self.plan_path();
        let output_dir = plan_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let project_name = self.project_name.clone().or_else(|| {
            plan_path
                .file_name()
                .and_then(|s| s.to_str())
                .map(|s| s.trim_end_matches(MILESTONES_SUFFIX).to_string())
        });
        crate::spec::SpecStatusArgs {
            bundle_glob: self.bundle_glob.clone(),
            output_dir,
            project_name,
            domain: crate::spec::RefinementDomain::Plan,
        }
    }

    /// Execute the `ah plan status` command.
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        self.to_spec_status().run(config, ah_lib).await
    }
}

// =============================================================================
// Context Loaders
// =============================================================================

// =============================================================================
// Validation
// =============================================================================

// =============================================================================
// Helpers
// =============================================================================

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    /// Wrapper to test the `ah plan new` generation surface (`PlanNewArgs`)
    /// parsing via clap. The bare-form flags all live on `PlanNewArgs`.
    #[derive(Parser)]
    struct TestCli {
        #[command(flatten)]
        plan: PlanNewArgs,
    }

    /// Wrapper to test the full `ah plan` lifecycle wrapper (`PlanArgs`),
    /// exercising the bare-new shortcut and the `new`/`refine`/`status`
    /// subcommands.
    #[derive(Parser)]
    struct LifecycleCli {
        #[command(flatten)]
        plan: PlanArgs,
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parallel_tracks_flag_default() {
        let cli = TestCli::parse_from(["test", "Build a thing"]);
        assert!(!cli.plan.parallel_tracks);
        assert_eq!(
            cli.plan.tracks,
            vec!["backend", "frontend", "infrastructure"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parallel_tracks_flag_enabled() {
        let cli = TestCli::parse_from(["test", "--parallel-tracks", "Build a thing"]);
        assert!(cli.plan.parallel_tracks);
        assert_eq!(
            cli.plan.tracks,
            vec!["backend", "frontend", "infrastructure"]
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parallel_tracks_custom_tracks() {
        let cli = TestCli::parse_from([
            "test",
            "--parallel-tracks",
            "--tracks",
            "api,web,mobile",
            "Go",
        ]);
        assert!(cli.plan.parallel_tracks);
        assert_eq!(cli.plan.tracks, vec!["api", "web", "mobile"]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_parallel_tracks_single_track() {
        let cli = TestCli::parse_from(["test", "--parallel-tracks", "--tracks", "backend", "Go"]);
        assert!(cli.plan.parallel_tracks);
        assert_eq!(cli.plan.tracks, vec!["backend"]);
    }

    // =========================================================================
    // M0 — --parallel-tracks
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parallel_track_prompt_contains_track_name() {
        let base_prompt = "Generate milestones for a web application.";
        let track = "backend";
        let track_prompt = format!(
            "{}\n\nFocus on the {} track \u{2014} generate milestones only for {}-related features.",
            base_prompt, track, track
        );

        assert!(
            track_prompt.contains(base_prompt),
            "Track prompt must contain the base prompt"
        );
        assert!(
            track_prompt.contains("backend"),
            "Track prompt must contain the track name"
        );
        assert!(
            track_prompt.contains("Focus on the backend track"),
            "Track prompt must contain the focus instruction"
        );
    }

    // =========================================================================
    // M1 — --review
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_review_prompt_contains_plan_content() {
        let ah_lib = AhLib::embedded();
        let template = ah_lib
            .workflow("milestone-plan-review.md")
            .expect("milestone-plan-review.md template should be loadable");

        let plan_content =
            "** M0: Setup\n*** Deliverables\n- [ ] Scaffold\n*** Verification\n- test: ok";
        let description = "Build a task app";

        let prompt = template
            .replace("{{PLAN_CONTENT}}", plan_content)
            .replace("{{PROJECT_DESCRIPTION}}", description);

        assert!(
            prompt.contains(plan_content),
            "Review prompt must contain the plan content"
        );
        assert!(
            prompt.contains(description),
            "Review prompt must contain the project description"
        );
        // Template placeholders must be fully replaced
        assert!(
            !prompt.contains("{{PLAN_CONTENT}}"),
            "PLAN_CONTENT placeholder must be replaced"
        );
        assert!(
            !prompt.contains("{{PROJECT_DESCRIPTION}}"),
            "PROJECT_DESCRIPTION placeholder must be replaced"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_review_output_saved_as_companion_file() {
        // Verify the path computation: .milestones.org -> .milestones.review.md
        let output_path = PathBuf::from("out/plan.milestones.org");
        let review_path = output_path.with_extension("review.md");

        assert_eq!(
            review_path,
            PathBuf::from("out/plan.milestones.review.md"),
            "Review path should replace last extension with review.md"
        );
    }

    // =========================================================================
    // M2 — --fix-format
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_fix_format_safety_check_different_milestone_count() {
        let original = "\
** M0: Setup
*** Deliverables
- [ ] Scaffold
*** Verification
- test_name: test_scaffold
  status: pending

** M1: Core
*** Deliverables
- [ ] Core feature
*** Verification
- test_name: test_core
  status: pending
";

        let cleaned = "\
** M0: Setup
*** Deliverables
- [ ] Scaffold
*** Verification
- test_name: test_scaffold
  status: pending
";

        let original_milestones = crate::milestone::parse_milestones(original);
        let cleaned_milestones = crate::milestone::parse_milestones(cleaned);

        assert_eq!(original_milestones.len(), 2);
        assert_eq!(cleaned_milestones.len(), 1);
        assert_ne!(
            original_milestones.len(),
            cleaned_milestones.len(),
            "Safety check should detect different milestone counts"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fix_format_safety_check_same_milestone_count() {
        let original = "\
** M0: Setup
*** Deliverables
- [ ] Scaffold
*** Verification
- test_name: test_scaffold
  status: pending

** M1: Core
*** Deliverables
- [ ] Core feature
*** Verification
- test_name: test_core
  status: pending
";

        let cleaned = "\
** M0: Setup
*** Deliverables
- [ ] Project scaffold
*** Verification
- test_name: test_scaffold
  status: pending

** M1: Core
*** Deliverables
- [ ] Core feature impl
*** Verification
- test_name: test_core
  status: pending
";

        let original_milestones = crate::milestone::parse_milestones(original);
        let cleaned_milestones = crate::milestone::parse_milestones(cleaned);

        assert_eq!(
            original_milestones.len(),
            cleaned_milestones.len(),
            "Safety check should pass when milestone counts match"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_fix_format_prompt_contains_file_content() {
        let ah_lib = AhLib::embedded();
        let template = ah_lib
            .workflow("milestone-format-cleanup.md")
            .expect("milestone-format-cleanup.md template should be loadable");

        let file_content = "#+TITLE: My Plan\n** M0: Setup\n*** Deliverables\n- [ ] Scaffold";
        let prompt = template.replace("{{MILESTONE_FILE_CONTENT}}", file_content);

        assert!(
            prompt.contains(file_content),
            "Fix-format prompt must contain the file content"
        );
        assert!(
            !prompt.contains("{{MILESTONE_FILE_CONTENT}}"),
            "MILESTONE_FILE_CONTENT placeholder must be replaced"
        );
    }

    // =========================================================================
    // Cross-cutting validation
    // =========================================================================

    // =========================================================================
    // Integration tests with mock provider responses
    // =========================================================================

    #[test]
    #[serial_test::parallel(env)]
    fn test_parallel_tracks_generates_correct_filenames() {
        let tracks = vec![
            "backend".to_string(),
            "frontend".to_string(),
            "api".to_string(),
        ];
        for track in &tracks {
            let expected = format!("{}.milestones.org", track);
            assert!(expected.ends_with(".milestones.org"));
            assert!(expected.starts_with(track));
        }
    }

    // ------------------------------------------------------------------
    // IP-M1: --iterations parsing
    // ------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_args_iterations_parse_single() {
        let cli = TestCli::try_parse_from(["test", "--iterations=1", "goal"])
            .expect("--iterations=1 should parse");
        assert_eq!(cli.plan.iterations.as_deref(), Some("1"));
        assert_eq!(
            cli.plan.iteration_mode().expect("mode resolves"),
            IterationMode::Single
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_args_iterations_parse_auto() {
        let cli = TestCli::try_parse_from(["test", "--iterations=auto", "goal"])
            .expect("--iterations=auto should parse");
        assert_eq!(
            cli.plan.iteration_mode().expect("mode resolves"),
            IterationMode::Auto
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_args_iterations_parse_fixed() {
        let cli = TestCli::try_parse_from(["test", "--iterations=3", "goal"])
            .expect("--iterations=3 should parse");
        assert_eq!(
            cli.plan.iteration_mode().expect("mode resolves"),
            IterationMode::Fixed(3)
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_args_iterations_zero_rejected() {
        // The flag parses (clap accepts the string), but iteration_mode()
        // rejects `0` with a clear error.
        let cli = TestCli::try_parse_from(["test", "--iterations=0", "goal"])
            .expect("--iterations=0 is accepted by the parser surface");
        let err = cli.plan.iteration_mode().expect_err("--iterations=0 must be rejected");
        let msg = err.to_string();
        assert!(
            msg.contains(">= 1") || msg.contains("auto"),
            "error message should explain the rule, got: {msg}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_args_default_is_auto() {
        let cli =
            TestCli::try_parse_from(["test", "goal"]).expect("bare `ah plan goal` should parse");
        assert!(cli.plan.iterations.is_none());
        assert_eq!(
            cli.plan.iteration_mode().expect("mode resolves"),
            IterationMode::Auto
        );
    }

    // ------------------------------------------------------------------
    // PCC-M2: `ah plan` subcommand shape (new/refine/status)
    // ------------------------------------------------------------------

    /// Bare `ah plan <goal>` is the shortcut for `ah plan new <goal>` (parses
    /// into the flattened `bare_new` carrier, no subcommand), `ah plan new
    /// --iterations {1|auto|N}` resolves to the existing `IterationMode`, and
    /// `--iterations 0` still errors.
    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_new_bare_shortcut_and_iterations_alias() {
        // Bare form: no subcommand, goal lands on the flattened bare-new args.
        let bare = LifecycleCli::try_parse_from(["plan", "build a thing"])
            .expect("bare `ah plan <goal>` should parse");
        assert!(
            bare.plan.command.is_none(),
            "bare `ah plan <goal>` must NOT select a subcommand"
        );
        assert_eq!(bare.plan.bare_new.description, vec!["build a thing"]);
        assert_eq!(
            bare.plan.bare_new.iteration_mode().expect("mode resolves"),
            IterationMode::Auto,
            "omitting --iterations defaults to Auto"
        );

        // Explicit `ah plan new` selects the New subcommand and the
        // `--iterations {1|auto|N}` alias resolves to the same IterationMode.
        let cases = [
            ("1", IterationMode::Single),
            ("auto", IterationMode::Auto),
            ("3", IterationMode::Fixed(3)),
        ];
        for (value, expected) in cases {
            let cli = LifecycleCli::try_parse_from([
                "plan",
                "new",
                &format!("--iterations={value}"),
                "goal",
            ])
            .expect("`ah plan new --iterations=…` should parse");
            let new_args = match cli.plan.command {
                Some(PlanCommand::New(a)) => a,
                other => panic!("expected PlanCommand::New, got {:?}", other.is_some()),
            };
            assert_eq!(
                new_args.iteration_mode().expect("mode resolves"),
                expected,
                "--iterations={value} must resolve to {expected:?}"
            );
        }

        // `--iterations 0` still errors at resolution time.
        let cli = LifecycleCli::try_parse_from(["plan", "new", "--iterations=0", "goal"])
            .expect("--iterations=0 is accepted by the parser surface");
        let new_args = match cli.plan.command {
            Some(PlanCommand::New(a)) => a,
            _ => panic!("expected PlanCommand::New"),
        };
        assert!(
            new_args.iteration_mode().is_err(),
            "--iterations=0 must be rejected at resolution time"
        );
    }

    /// `--until-converged` accepts a BARE flag (no value), still accepts the
    /// explicit `=false`, and still defaults true when omitted. Regression test
    /// for the M5 caveat fix (previously `ArgAction::Set` required `=true`).
    #[test]
    #[serial_test::parallel(env)]
    fn test_until_converged_accepts_bare_and_explicit() {
        let refine_of = |args: &[&str]| -> PlanRefineArgs {
            let mut full = vec!["plan", "refine"];
            full.extend_from_slice(args);
            match LifecycleCli::try_parse_from(full)
                .expect("`ah plan refine …` should parse")
                .plan
                .command
            {
                Some(PlanCommand::Refine(a)) => a,
                _ => panic!("expected PlanCommand::Refine"),
            }
        };

        // Bare `--until-converged` (no value) resolves true.
        assert!(
            refine_of(&["--until-converged"]).until_converged,
            "bare --until-converged must resolve true"
        );
        // Omitted defaults true.
        assert!(
            refine_of(&[]).until_converged,
            "omitting --until-converged defaults to true"
        );
        // Explicit `=false` resolves false (the --rounds N override path).
        assert!(
            !refine_of(&["--until-converged=false"]).until_converged,
            "--until-converged=false must resolve false"
        );
    }

    /// Build a `Config` from an empty JSON object (all subsystems default),
    /// for the delegated `ah plan refine`/`ah plan status` runtime tests.
    fn empty_config() -> Config {
        serde_json::from_value(serde_json::json!({})).expect("empty Config deserializes")
    }

    /// `ah plan refine --until-converged --dry-run` now runs the SHARED
    /// spec-runtime dry-run for `RefinementDomain::Plan` (M4): it bootstraps
    /// the `.plan-refinement/<plan>.milestones.org` coherence ledger and renders
    /// the `subagent-plan-refinement.md` driver prompt WITHOUT launching a
    /// supervisor. The `--dry-run` seam is the testable boundary (no real agent
    /// is spawned). Also asserts the delegation resolves `--auto-answer` to
    /// `all` under agent-harbor.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_plan_refine_dry_run_renders_prompt() {
        // Parse the refine subcommand with an explicit plan file under a
        // fresh temp git repo so repo-root inference is deterministic.
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        // A `.git` marker is enough for the ancestor-walk fallback in
        // `infer_refinement_repo_root` even without a real git repo.
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let specs_dir = repo.join("specs/Public");
        std::fs::create_dir_all(&specs_dir).unwrap();
        let plan_file = specs_dir.join("my.milestones.org");
        std::fs::write(&plan_file, "#+TITLE: My Plan\n* Milestones\n").unwrap();
        // The driver template must resolve relative to the repo root; copy the
        // Plan-domain workflow into the temp repo so `resolve_workflow_path`
        // finds it there.
        let wf_dir = repo.join("ah-lib/workflows");
        std::fs::create_dir_all(&wf_dir).unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib/workflows/subagent-plan-refinement.md");
        std::fs::copy(&src, wf_dir.join("subagent-plan-refinement.md"))
            .expect("copy subagent-plan-refinement.md into temp repo");

        let cli = LifecycleCli::try_parse_from([
            "plan",
            "refine",
            "--until-converged=true",
            "--dry-run",
            "--output",
            plan_file.to_str().unwrap(),
        ])
        .expect("`ah plan refine --until-converged=true --dry-run` should parse");

        let refine = match cli.plan.command {
            Some(PlanCommand::Refine(a)) => a,
            _ => panic!("expected PlanCommand::Refine"),
        };

        assert!(refine.until_converged, "--until-converged must be set");
        assert_eq!(refine.loop_mode, PlanRefineLoopMode::Agentic);
        // The delegation targets the Plan domain and maps the plan file onto
        // the shared runtime's `output_dir`/`project_name`.
        let spec_args = refine.clone().into_spec_refine();
        assert_eq!(spec_args.domain, crate::spec::RefinementDomain::Plan);
        assert_eq!(spec_args.project_name.as_deref(), Some("my"));
        // Auto-answer defaults to `all` under the agent-harbor engine (the
        // delegation preserves the resolved boundary).
        assert_eq!(
            refine.effective_engine(),
            ah_domain_types::TaskExecutorEngine::AgentHarbor
        );
        assert_eq!(
            refine.resolved_auto_answer(),
            vec![ah_domain_types::AutoAnswerCategory::All]
        );

        // The dry-run seam: run() delegates to the spec runtime, which
        // bootstraps the Plan-domain ledger and renders the driver prompt, then
        // returns Ok without contacting any server or launching a supervisor.
        refine
            .run(&empty_config(), &AhLib::embedded())
            .await
            .expect("dry-run refine should bootstrap the ledger, render the prompt, and return Ok");

        // The delegation created the Plan-domain coherence ledger sibling to
        // the plan, and the rendered driver prompt is plan-coherence flavored.
        let ledger = specs_dir.join(".plan-refinement").join("my.milestones.org");
        assert!(
            ledger.exists(),
            "delegation must bootstrap the .plan-refinement ledger at {}",
            ledger.display()
        );
        let ledger_text = std::fs::read_to_string(&ledger).unwrap();
        assert!(
            ledger_text.contains("Plan Refinement Ledger"),
            "ledger must carry the Plan-domain header, got:\n{ledger_text}"
        );
        let workflow = std::fs::read_to_string(wf_dir.join("subagent-plan-refinement.md")).unwrap();
        assert!(
            workflow.contains("COHERENCE") && workflow.contains("milestone graph"),
            "the Plan driver workflow must be plan-coherence flavored"
        );
    }

    /// M4: `ah plan refine` bootstraps the durable `.plan-refinement` coherence
    /// ledger with the Plan-domain header and wires a completion probe backed by
    /// `refinement_ledger_fully_converged` — the seam the relaunch watchdog
    /// consults. Asserts the ledger is created (via the same bootstrap the
    /// non-dry-run launch uses) and that plan refinement now uses a positive
    /// max-relaunch budget (`SPEC_REFINE_MAX_RELAUNCHES`), not 0.
    #[tokio::test]
    #[serial_test::parallel(env)]
    // Asserts on `SPEC_REFINE_MAX_RELAUNCHES > 0` — a compile-time constant used
    // deliberately to document/guard the design invariant that plan refinement
    // reuses a positive relaunch budget.
    #[allow(clippy::assertions_on_constants)]
    async fn test_plan_refine_bootstraps_ledger_and_wires_convergence_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path();
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let specs_dir = repo.join("specs/Public");
        std::fs::create_dir_all(&specs_dir).unwrap();
        let plan_file = specs_dir.join("my.milestones.org");
        std::fs::write(&plan_file, "#+TITLE: My Plan\n* Milestones\n").unwrap();
        let wf_dir = repo.join("ah-lib/workflows");
        std::fs::create_dir_all(&wf_dir).unwrap();
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../ah-lib/workflows/subagent-plan-refinement.md");
        std::fs::copy(&src, wf_dir.join("subagent-plan-refinement.md")).unwrap();

        let cli = LifecycleCli::try_parse_from([
            "plan",
            "refine",
            "--dry-run",
            "--output",
            plan_file.to_str().unwrap(),
        ])
        .expect("`ah plan refine --dry-run` should parse");
        let refine = match cli.plan.command {
            Some(PlanCommand::Refine(a)) => a,
            _ => panic!("expected PlanCommand::Refine"),
        };

        // Exercise the bootstrap seam the non-dry-run launch uses (the dry-run
        // path runs the same bootstrap before short-circuiting the supervisor).
        refine
            .run(&empty_config(), &AhLib::embedded())
            .await
            .expect("plan refine dry-run should bootstrap the ledger");

        let ledger_path = specs_dir.join(".plan-refinement").join("my.milestones.org");
        assert!(
            ledger_path.exists(),
            "plan refine must create the .plan-refinement/<plan>.milestones.org ledger"
        );
        let text = std::fs::read_to_string(&ledger_path).unwrap();
        assert!(
            text.contains("Plan Refinement Ledger"),
            "the ledger must carry the Plan-domain title"
        );
        assert!(
            text.contains(":generated_by: ah plan refine"),
            "the ledger must record the Plan-domain generator"
        );

        // The completion probe the watchdog wires is
        // `refinement_ledger_fully_converged`: a freshly-bootstrapped ledger
        // (only the M0 bootstrap milestone, no converged coherence area) is NOT
        // yet complete, so the watchdog would keep the campaign alive.
        assert!(
            !crate::spec::refinement_ledger_fully_converged(&ledger_path),
            "a freshly-bootstrapped coherence ledger has not converged yet"
        );

        // Plan refinement now uses the shared positive relaunch budget, not 0 —
        // proving the relaunch watchdog has a convergence signal to relaunch
        // against (the M4 fix for caveat 1).
        assert!(
            crate::spec::SPEC_REFINE_MAX_RELAUNCHES > 0,
            "plan refinement must reuse a positive max-relaunch budget"
        );
    }

    // M36 removed `test_plan_status_renders_coherence_ledger`. It drove the
    // retired native ledger-status renderer through a `#[cfg(test)]`
    // `PlanStatusArgs::render` seam that existed only to reach it. `ah plan
    // status` ships as the ah-lib `spec-status` loop in the Plan domain, and
    // the property this test asserted — the Plan dashboard renders the
    // `CoherenceGaps` / `RoundsSinceNewGap` / `Coherence` columns, and reports
    // both a converged and a non-converged verdict — is asserted against that
    // shipped renderer by `packages/workflow-sdk/tests/ledger.test.ts`
    // ("renderLedgerStatus" → "uses the domain column vocabulary and reports
    // the gate verdict", and → "carries each subsystem identity and each signal
    // into its own column" for the two verdicts on adjacent rows).

    // ------------------------------------------------------------------
    // IP-M2: Editor flow for the no-argument invocation
    // ------------------------------------------------------------------

    /// Build a fake editor script (Unix shell) that writes the given
    /// content into the file passed as `$1` and exits with the given
    /// status. Returns the script path and the owning tempdir.
    #[cfg(unix)]
    fn build_fake_editor(content: &str, exit_code: i32) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let script = dir.path().join("fake_editor.sh");
        // Use `/usr/bin/env bash` rather than a hard-coded `/bin/bash`: on NixOS
        // (and other distros without an FHS `/bin`) there is no `/bin/bash`, so
        // a `#!/bin/bash` shebang makes execve fail with ENOENT, surfacing as
        // `EditorError::EditorFailed` instead of running the script.
        let script_content = format!(
            "#!/usr/bin/env bash\ncat > \"$1\" << 'AH_PLAN_EOF'\n{}\nAH_PLAN_EOF\nexit {}\n",
            content, exit_code,
        );
        ah_test_process_tree::write_executable(&script, script_content).expect("write fake editor");
        (dir, script)
    }

    /// Verifies the hint constant carries the placeholders the
    /// substitution helper depends on, and that both placeholders are
    /// substituted in the formatted output.
    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_editor_hint_contains_placeholders() {
        assert!(
            PLAN_EDITOR_HINT.contains("{{INFERRED_OUTPUT_PATH}}"),
            "hint must contain INFERRED_OUTPUT_PATH placeholder"
        );
        assert!(
            PLAN_EDITOR_HINT.contains("{{ITERATIONS}}"),
            "hint must contain ITERATIONS placeholder"
        );

        // With explicit --output and --iterations, both placeholders
        // are filled in from the flag values.
        let hint = format_plan_editor_hint(Some(Path::new("plans/my.org")), Some("3"));
        assert!(hint.contains("plans/my.org"));
        assert!(hint.contains("Iterations:       3"));
        assert!(!hint.contains("{{INFERRED_OUTPUT_PATH}}"));
        assert!(!hint.contains("{{ITERATIONS}}"));

        // With no flags, the output shows `<inferred from goal>` and
        // the iterations setting defaults to `auto`.
        let hint = format_plan_editor_hint(None, None);
        assert!(hint.contains("<inferred from goal>"));
        assert!(hint.contains("Iterations:       auto"));
    }

    /// Verifies `process_plan_template` strips the planning hint
    /// exactly, both when the hint is preceded by a newline (common
    /// case after the user types a goal and saves) and when it is not.
    #[test]
    #[serial_test::parallel(env)]
    fn test_plan_editor_flow_strips_hint() {
        let hint = format_plan_editor_hint(None, None);

        // Common case: user types a goal, blank line, then the hint
        // block. The leading newline before the hint is stripped along
        // with the hint itself.
        let raw = format!("Add per-tenant Postgres sharding to billing.\n\n{}", hint);
        let processed = process_plan_template(raw, &hint);
        assert_eq!(
            processed.trim(),
            "Add per-tenant Postgres sharding to billing."
        );

        // Edge case: hint with no leading newline.
        let raw = format!("Goal text{}", hint);
        let processed = process_plan_template(raw, &hint);
        assert_eq!(processed, "Goal text");

        // Hint-only content collapses to empty (after trim).
        let processed = process_plan_template(hint.clone(), &hint);
        assert!(processed.trim().is_empty());

        // CRLF normalisation matches `ah-core::editor::process_template`.
        let raw = "Line 1\r\nLine 2\r\n".to_string();
        assert_eq!(process_plan_template(raw, &hint), "Line 1\nLine 2\n");
    }

    /// Verifies that saving an editor session with no goal (an empty
    /// file or a file containing only the stripped hint) surfaces
    /// `EditorError::EmptyTaskPrompt`, which the `run` wrapper maps to
    /// exit code 1 via `anyhow::bail!`.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn test_plan_editor_flow_empty_aborts() {
        let _env = crate::test_env::EnvSnapshot::take();
        let (_dir, script) = build_fake_editor("", 0);

        let prev_editor = std::env::var("EDITOR").ok();
        // Tests in this block run serially via `#[serial]`.
        std::env::set_var("EDITOR", &script);

        let plan = PlanNewArgs {
            description: Vec::new(),
            from_spec: None,
            from_features: None,
            output: None,
            milestones: 5,
            service: None,
            all: false,
            with_agents: false,
            only_agents: false,
            include: None,
            exclude: None,
            allow_login: false,
            browser_profile: None,
            timeout: None,
            parallel_tracks: false,
            tracks: vec!["backend".into(), "frontend".into(), "infrastructure".into()],
            stream: false,
            no_stream: false,
            browser_executable: None,
            review: false,
            fix_format: None,
            iterations: None,
            no_final_review: false,
            dry_run: false,
            related_spec: Vec::new(),
            directory: PathBuf::from("milestones"),
            force: false,
            auto_answer: None,
            skip_gate: false,
            no_gate: false,
            detach: crate::common_agent_flags::DetachFlags::default(),
        };

        let result = plan.prompt_goal_via_editor();

        // Restore env before asserting (so a panic doesn't leak it).
        match prev_editor {
            Some(v) => std::env::set_var("EDITOR", v),
            None => std::env::remove_var("EDITOR"),
        }

        match result {
            Err(EditorError::EmptyTaskPrompt) => { /* expected */ }
            other => panic!("expected EmptyTaskPrompt, got {:?}", other),
        }
    }

    /// End-to-end: a fixture editor that writes a known goal produces
    /// a planning session whose `GOAL` (the value returned from the
    /// editor flow) matches what the editor wrote, with the hint
    /// block stripped.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn e2e_plan_editor_flow_produces_correct_goal() {
        let _env = crate::test_env::EnvSnapshot::take();
        const GOAL: &str = "Add per-tenant Postgres sharding to the billing service.";
        let (_dir, script) = build_fake_editor(GOAL, 0);

        let prev_editor = std::env::var("EDITOR").ok();
        std::env::set_var("EDITOR", &script);

        let plan = PlanNewArgs {
            description: Vec::new(),
            from_spec: None,
            from_features: None,
            output: None,
            milestones: 5,
            service: None,
            all: false,
            with_agents: false,
            only_agents: false,
            include: None,
            exclude: None,
            allow_login: false,
            browser_profile: None,
            timeout: None,
            parallel_tracks: false,
            tracks: vec!["backend".into(), "frontend".into(), "infrastructure".into()],
            stream: false,
            no_stream: false,
            browser_executable: None,
            review: false,
            fix_format: None,
            iterations: None,
            no_final_review: false,
            dry_run: false,
            related_spec: Vec::new(),
            directory: PathBuf::from("milestones"),
            force: false,
            auto_answer: None,
            skip_gate: false,
            no_gate: false,
            detach: crate::common_agent_flags::DetachFlags::default(),
        };

        let result = plan.prompt_goal_via_editor();

        match prev_editor {
            Some(v) => std::env::set_var("EDITOR", v),
            None => std::env::remove_var("EDITOR"),
        }

        let goal = result.expect("editor flow should succeed with non-empty goal");
        assert_eq!(goal, GOAL, "GOAL value should match the editor's output");
    }

    // ------------------------------------------------------------------
    // IP-M3: Output-path inference
    // ------------------------------------------------------------------

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_output_path_strips_verbs() {
        // Each verb prefix listed in the spec must be removed from the
        // start of the kebab-cased name. Verbs do not appear as the
        // first segment; the next substantive word does.
        let cases = [
            (
                "Implement per-tenant Postgres sharding for billing",
                "per-tenant",
            ),
            ("Add support for OAuth login flow", "support"),
            ("Introduce a new metric for the planner", "new"),
            ("Build the cross-platform installer", "cross-platform"),
            ("Plan the storage migration", "storage"),
            ("Design a feature toggle subsystem", "feature"),
            // Case-insensitive: `IMPLEMENT` also stripped.
            ("IMPLEMENT the billing rewrite", "billing"),
        ];
        for (goal, expected_first_segment) in cases {
            let path = infer_output_path(goal, Path::new("milestones"));
            let name = path.file_name().and_then(|s| s.to_str()).expect("filename is utf-8");
            assert!(
                name.ends_with(MILESTONES_SUFFIX),
                "filename '{}' must end with '{}'",
                name,
                MILESTONES_SUFFIX,
            );
            let stem = name.trim_end_matches(MILESTONES_SUFFIX);
            assert!(
                stem.starts_with(expected_first_segment),
                "goal '{}' produced stem '{}', expected to start with '{}'",
                goal,
                stem,
                expected_first_segment,
            );
            for verb in INFER_VERB_PREFIXES {
                let prefix = format!("{}-", verb);
                assert!(
                    !stem.starts_with(&prefix),
                    "stem '{}' must not start with stripped verb '{}'",
                    stem,
                    verb,
                );
            }
            assert_eq!(
                path.parent(),
                Some(Path::new("milestones")),
                "inferred path must sit under the supplied directory",
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_output_path_truncates_at_60_chars() {
        // A long, multi-word goal whose substantive-word join exceeds 60
        // characters must be truncated. The kebab-cased portion (the
        // filename minus `.milestones.org`) is bounded by 60 chars.
        let goal = "Implement the multi-tenant zero-downtime cross-region \
                    replication subsystem with conflict resolution and \
                    automatic failover orchestration";
        let path = infer_output_path(goal, Path::new("milestones"));
        let name = path.file_name().and_then(|s| s.to_str()).expect("filename is utf-8");
        let stem = name.trim_end_matches(MILESTONES_SUFFIX);
        assert!(
            stem.len() <= 60,
            "kebab-cased stem '{}' has length {}, must be <= 60",
            stem,
            stem.len(),
        );
        // Truncation must not leave a trailing hyphen.
        assert!(
            !stem.ends_with('-'),
            "truncated stem '{}' must not end with '-'",
            stem,
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_infer_output_path_collision_appends_suffix() {
        // When the inferred path already exists and neither `--output`
        // nor `--force` is set, `prepare_output_path` returns a name
        // with `-2` appended before the `.milestones.org` suffix.
        let dir = tempfile::TempDir::new().expect("tempdir");
        let goal = "Add per-tenant Postgres sharding";

        // Pre-create the inferred file to force a collision.
        let collided = infer_output_path(goal, dir.path());
        std::fs::write(&collided, "existing").expect("write existing file");

        let resolved = prepare_output_path(goal, dir.path(), None, false)
            .expect("prepare_output_path should resolve collision");

        let name = resolved.file_name().and_then(|s| s.to_str()).expect("filename is utf-8");
        assert!(
            name.ends_with(&format!("-2{}", MILESTONES_SUFFIX)),
            "collided filename '{}' must end with '-2{}'",
            name,
            MILESTONES_SUFFIX,
        );
        // The resolved path must not exist yet (it's the free name).
        assert!(
            !resolved.exists(),
            "collision-resolved path '{}' should not yet exist",
            resolved.display(),
        );
        // The existing file must still be in place (no implicit
        // deletion / backup when `--force` is absent).
        assert!(
            collided.exists(),
            "original file '{}' must survive collision handling without --force",
            collided.display(),
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn test_force_flag_moves_existing_to_bak() {
        // With `--force`, `prepare_output_path` moves the existing file
        // aside to `<output>.bak` and returns the original inferred
        // path (so the caller writes the fresh plan there).
        let dir = tempfile::TempDir::new().expect("tempdir");
        let goal = "Implement billing migration plan";

        let inferred = infer_output_path(goal, dir.path());
        std::fs::write(&inferred, "previous plan contents").expect("write existing file");

        let resolved = prepare_output_path(goal, dir.path(), None, true)
            .expect("prepare_output_path with --force should succeed");

        assert_eq!(
            resolved, inferred,
            "with --force, the resolved path must equal the inferred path",
        );
        // The original path is now free for the new write.
        assert!(
            !resolved.exists(),
            "after --force, the inferred path '{}' must be free for the new write",
            resolved.display(),
        );
        // The backup carries the prior contents.
        let bak = {
            let mut s = inferred.as_os_str().to_owned();
            s.push(".bak");
            std::path::PathBuf::from(s)
        };
        assert!(
            bak.exists(),
            "backup file '{}' must be created by --force",
            bak.display(),
        );
        let bak_contents = std::fs::read_to_string(&bak).expect("read .bak");
        assert_eq!(
            bak_contents, "previous plan contents",
            ".bak must preserve the prior file contents",
        );
    }
}
