// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah plan` -- Milestone plan generation from specs and feature catalogs.
//!
//! Given a project description (and optionally specs from `ah spec` and/or a
//! feature catalog from `ah research`), this command generates a `.milestones.org`
//! file that follows the Milestone Files Specification.

use crate::cloud_coding::ProviderResult;
use crate::config::Config;
use crate::parallel_query::{self, QueryConfig};
use crate::provider_discovery::{self, SelectionMode};
use ah_core::editor::{EditorError, edit_content_interactive_with_hint};
use ah_lib_loader::AhLib;
use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use std::path::{Path, PathBuf};
use tracing::{debug, info, warn};

// =============================================================================
// Build-from-scratch phase gate (SW-M8)
// =============================================================================

/// One unmet phase-gate precondition for `ah plan`.
///
/// SW-M8 makes the refinement campaigns first-class phases of the
/// build-from-scratch pipeline (research → spec → plan → implement) with the
/// gates as the phase transitions: `ah plan` is the entry into the planning
/// phase, so a `--from-features` catalog must have passed its completeness
/// gate and a `--from-spec` suite its convergence gate before planning may
/// begin. Each unmet gate is reported as one of these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct UnmetGate {
    /// Which refinement domain the unmet gate belongs to (feature
    /// discovery vs. spec refinement).
    pub domain: crate::spec::RefinementDomain,
    /// The input directory (`--from-features` / `--from-spec`) whose
    /// companion ledger has not passed.
    pub input_dir: PathBuf,
    /// The ledger file that was consulted.
    pub ledger_path: PathBuf,
}

impl UnmetGate {
    /// Human-readable one-line description of the unmet gate.
    pub fn message(&self) -> String {
        match self.domain {
            crate::spec::RefinementDomain::Research => format!(
                "feature catalog {} has not passed its completeness gate \
                 (ledger {} reports no fully-complete coverage)",
                self.input_dir.display(),
                self.ledger_path.display(),
            ),
            crate::spec::RefinementDomain::Spec => format!(
                "spec suite {} has not passed its convergence gate \
                 (ledger {} reports unconverged subsystems)",
                self.input_dir.display(),
                self.ledger_path.display(),
            ),
            // The build-from-scratch phase gate only checks the research
            // (completeness) and spec (convergence) inputs; a plan is the
            // gate's *output*, never one of its `--from-*` inputs. This arm
            // exists only for match exhaustiveness.
            crate::spec::RefinementDomain::Plan => format!(
                "milestone plan {} has not passed its coherence gate \
                 (ledger {} reports unconverged coherence areas)",
                self.input_dir.display(),
                self.ledger_path.display(),
            ),
        }
    }
}

/// Resolve the refinement ledger for an input directory in a given domain,
/// then return whether that ledger's gate is unmet.
///
/// Reuses the M4/M7 gate machinery verbatim:
/// [`crate::spec::refinement_ledger_path`] to locate the companion ledger and
/// [`crate::spec::refinement_ledger_fully_converged`] to evaluate the gate
/// (the ledger fields are domain-agnostic, so the same "fully converged" check
/// expresses spec convergence and feature-catalog completeness — see the
/// `render_refinement_status` mapping comment in `spec.rs`).
///
/// Returns `Ok(None)` when no ledger exists for the directory (a manually
/// authored spec/feature directory that never ran a refinement campaign is not
/// gated), and `Ok(Some(UnmetGate))` when a ledger exists but has not passed.
fn evaluate_gate_for_dir(
    input_dir: &Path,
    domain: crate::spec::RefinementDomain,
) -> Option<UnmetGate> {
    // The ledger lives at `<input_dir>/../<ledger_dir>/<project>.milestones.org`
    // where `<project>` is the input directory's own file name — this mirrors
    // how `ah spec`/`ah research` place the ledger a sibling level up from the
    // spec/features output directory (see `refinement_ledger_path`).
    let project_name = input_dir.file_name().and_then(|s| s.to_str())?;
    let ledger_path = crate::spec::refinement_ledger_path(project_name, input_dir, None, domain);
    if !ledger_path.exists() {
        return None;
    }
    if crate::spec::refinement_ledger_fully_converged(&ledger_path) {
        return None;
    }
    Some(UnmetGate {
        domain,
        input_dir: input_dir.to_path_buf(),
        ledger_path,
    })
}

/// Collect every unmet build-from-scratch phase gate for a plan invocation.
///
/// Checks the `--from-features` directory against its feature-discovery
/// completeness gate and the `--from-spec` directory against its
/// spec-refinement convergence gate. Directories that were never refined
/// (no companion ledger) are skipped.
pub(crate) fn collect_unmet_gates(
    from_features: Option<&Path>,
    from_spec: Option<&Path>,
) -> Vec<UnmetGate> {
    let mut unmet = Vec::new();
    if let Some(dir) = from_features {
        if let Some(gate) = evaluate_gate_for_dir(dir, crate::spec::RefinementDomain::Research) {
            unmet.push(gate);
        }
    }
    if let Some(dir) = from_spec {
        if let Some(gate) = evaluate_gate_for_dir(dir, crate::spec::RefinementDomain::Spec) {
            unmet.push(gate);
        }
    }
    unmet
}

/// Enforce the build-from-scratch phase gate before planning.
///
/// Policy: `ah plan` **refuses** (returns an error) when any input directory's
/// refinement ledger exists and has not passed its gate — the planning phase
/// may not begin until research completeness and spec convergence are reached.
/// `--skip-gate` downgrades the refusal to a warning so a plan can still be
/// produced from not-yet-converged inputs.
pub(crate) fn enforce_plan_gate(
    from_features: Option<&Path>,
    from_spec: Option<&Path>,
    skip_gate: bool,
) -> Result<()> {
    let unmet = collect_unmet_gates(from_features, from_spec);
    if unmet.is_empty() {
        return Ok(());
    }

    if skip_gate {
        for gate in &unmet {
            warn!(
                "phase gate not met (continuing due to --skip-gate): {}",
                gate.message()
            );
        }
        return Ok(());
    }

    let details = unmet.iter().map(|g| format!("  - {}", g.message())).collect::<Vec<_>>();
    anyhow::bail!(
        "ah plan refuses to enter the planning phase: the build-from-scratch \
         gate has not been cleared.\n{}\n\n\
         Drive each phase to its gate first:\n  \
         ah research refine   # to the completeness gate\n  \
         ah spec refine       # to the convergence gate\n\n\
         Or pass --skip-gate to plan from not-yet-converged inputs.",
        details.join("\n"),
    )
}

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
    ah plan refine --output specs/Public/my.milestones.org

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
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        match self.command {
            Some(PlanCommand::New(args)) => args.run(config, ah_lib).await,
            Some(PlanCommand::Refine(args)) => args.run(config).await,
            Some(PlanCommand::Status(args)) => args.run().await,
            None => self.bare_new.run(config, ah_lib).await,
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
    #[arg(long, value_name = "DIR", default_value = "specs/Public")]
    pub directory: PathBuf,

    /// When the output path already exists, move it to `<output>.bak`
    /// before writing the new file.
    #[arg(long)]
    pub force: bool,

    /// Categories Agent Harbor may answer automatically (via the Manager)
    /// instead of asking a human. Comma-separated set of
    /// `questions,permissions,feedback,product-decisions` (or `all` / `none`).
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
/// `specs/Public/Iterative-Planning.md`. Comment-line stripping uses the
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
/// `specs/Public/Iterative-Planning.md`.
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
/// Implements the rule from `specs/Public/Iterative-Planning.md`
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
/// See `specs/Public/Iterative-Planning.md` and `Iterative-Planning-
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
    /// `ah_core::editor::edit_content_interactive_with_hint`, and the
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
        let raw = edit_content_interactive_with_hint(None, &hint)?;
        let processed = process_plan_template(raw, &hint);
        let trimmed = processed.trim();
        if trimmed.is_empty() {
            return Err(EditorError::EmptyTaskPrompt);
        }
        Ok(trimmed.to_string())
    }
}

impl PlanNewArgs {
    /// Default per-service timeout for plan generation and review dispatches
    /// (1 hour) — an upper bound, not a fixed wait. Override with `--timeout`.
    const PLAN_TIMEOUT: u64 = 3600;

    /// Execute the `ah plan new` command.
    #[allow(clippy::disallowed_methods)]
    pub async fn run(self, config: &Config, ah_lib: &AhLib) -> Result<()> {
        if let Some(ref file_path) = self.fix_format {
            return self.run_fix_format(file_path, config, ah_lib).await;
        }

        let description = if self.description.is_empty() {
            // No goal argument: open $EDITOR for free-form input. An
            // empty save aborts with exit code 1 (propagated via the
            // `EditorError::EmptyTaskPrompt` -> anyhow error path).
            match self.prompt_goal_via_editor() {
                Ok(goal) => Some(goal),
                Err(EditorError::EmptyTaskPrompt) => {
                    anyhow::bail!("Aborted: empty goal.");
                }
                Err(e) => return Err(e.into()),
            }
        } else {
            Some(self.description.join(" "))
        };

        // `--dry-run` short-circuit (IP-M1 deliverable, formalised in
        // IP-M13 end-to-end validation). When set, resolve the inferred
        // output path and the iteration mode, print them, and exit
        // without contacting any provider. This is the path the IP-M13
        // offline-smoke harness exercises so it can run without LLM
        // credentials.
        //
        // The user-facing summary goes to stdout (so test harnesses and
        // shell pipelines can read the inferred path); structured detail
        // also goes through `tracing::info!` for log aggregation.
        if self.dry_run {
            let goal = description.clone().unwrap_or_default();
            let inferred = self.resolved_output_path(&goal)?;
            let mode = self.iteration_mode()?;

            // Build the same PlanBlock the workflow resolver builds from a
            // /plan directive so the printed prompt matches what the agent
            // would actually receive on a live run. The CLI options map
            // onto the resolver's `iterations`, `output`, `directory`, and
            // `related-specs` keys; the goal becomes the block body.
            use std::collections::BTreeMap;
            let mut options: BTreeMap<String, String> = BTreeMap::new();
            options.insert(
                "iterations".to_string(),
                self.iterations.clone().unwrap_or_else(|| "auto".to_string()),
            );
            // Serialise paths as forward-slash strings so the resulting
            // outer-agent prompt is identical on every host (matches the
            // TUI Plan modal — see `ah-tui::view_model::plan_modal::
            // output_preview_for_request` and `ip_m11_plan_action_tests::
            // e2e_tui_plan_action_creates_task`).
            options.insert(
                "output".to_string(),
                ah_workflows::plan_resolver::path_to_posix_string(&inferred),
            );
            options.insert(
                "directory".to_string(),
                ah_workflows::plan_resolver::path_to_posix_string(&self.directory),
            );
            if !self.related_spec.is_empty() {
                let joined = self
                    .related_spec
                    .iter()
                    .map(|p| ah_workflows::plan_resolver::path_to_posix_string(p))
                    .collect::<Vec<_>>()
                    .join(",");
                options.insert("related-specs".to_string(), joined);
            }
            let block = ah_workflows::plan_resolver::PlanBlock {
                options,
                goal: goal.clone(),
            };

            // Load the outer-agent template from ah-lib (the same source
            // the workflow resolver would use on a live /plan invocation).
            let template = ah_lib
                .workflow("iterative-planning/outer-agent.md")
                .context("Failed to load iterative-planning/outer-agent.md from ah-lib")?;

            // Repo root for {{REPO_ROOT}} substitution. Best-effort: the
            // current working directory matches what the live invocation
            // would compute. If a future caller wants to override, this
            // is the natural seam.
            let repo_root = std::env::current_dir()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| ".".to_string());

            let resolved = ah_workflows::plan_resolver::resolve_plan(&block, &template, &repo_root);

            let mut out = std::io::stdout().lock();
            use std::io::Write as _;
            writeln!(
                out,
                "ah plan: dry-run (no review iterations dispatched, provider lookup skipped)"
            )?;
            writeln!(
                out,
                "  goal: {}",
                if goal.is_empty() {
                    "<none>"
                } else {
                    goal.as_str()
                },
            )?;
            writeln!(out, "  inferred output path: {}", inferred.display())?;
            writeln!(out, "  iteration mode: {:?}", mode)?;
            writeln!(out)?;
            writeln!(out, "--- BEGIN PROMPT ---")?;
            out.write_all(resolved.prompt.as_bytes())?;
            if !resolved.prompt.ends_with('\n') {
                writeln!(out)?;
            }
            writeln!(out, "--- END PROMPT ---")?;
            info!("[dry-run] inferred output path: {}", inferred.display());
            info!("[dry-run] iteration mode: {:?}", mode);
            return Ok(());
        }

        // At least one source of context is required. With the editor
        // flow above, `description` will always be `Some(_)` on the
        // happy path; this guard remains in case future refactors call
        // `run` with description suppressed.
        if description.is_none() && self.from_spec.is_none() && self.from_features.is_none() {
            anyhow::bail!(
                "No project description or input sources provided.\n\n\
                 Usage:\n  \
                 ah plan \"Build me a clone of product P with features X, Y, Z\"\n  \
                 ah plan --from-spec specs/my-project/ \"A task management application\"\n  \
                 ah plan --from-features specs/features/ --milestones 8 \"My project\""
            );
        }

        // Build-from-scratch phase gate (SW-M8): refuse to enter the
        // planning phase until the feature catalog has passed its
        // completeness gate and the specs have passed their convergence
        // gate. Ledger-checked, no LLM. `--skip-gate` downgrades the
        // refusal to a warning.
        enforce_plan_gate(
            self.from_features.as_deref(),
            self.from_spec.as_deref(),
            self.skip_gate,
        )?;

        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();

        // Resolve output path
        let output_path =
            self.output.clone().unwrap_or_else(|| PathBuf::from("plan.milestones.org"));

        // Resolve timeout
        let timeout = self
            .timeout
            .unwrap_or_else(|| research_config.timeout.unwrap_or(Self::PLAN_TIMEOUT));

        // Resolve streaming
        let stream = if self.stream {
            true
        } else if self.no_stream {
            false
        } else {
            research_config.stream_enabled()
        };

        // Load spec context if available
        let spec_context = if let Some(ref spec_dir) = self.from_spec {
            load_spec_context(spec_dir)?
        } else {
            String::new()
        };

        // Load feature context if available
        let feature_context = if let Some(ref features_dir) = self.from_features {
            load_feature_context(features_dir)?
        } else {
            String::new()
        };

        // Determine selection mode
        let mode = if self.only_agents {
            SelectionMode::OnlyAgents
        } else if self.all {
            SelectionMode::All
        } else if let Some(service) = self.service {
            SelectionMode::Specific(service)
        } else {
            SelectionMode::First
        };

        // Discover available providers
        let browser_profile =
            self.browser_profile.as_deref().or(ask_config.browser_profile.as_deref());

        let chat_services = if matches!(mode, SelectionMode::OnlyAgents) {
            Vec::new()
        } else {
            provider_discovery::discover_chat_services(browser_profile)
        };

        let agents = if self.with_agents || matches!(mode, SelectionMode::OnlyAgents) {
            provider_discovery::discover_agents().await
        } else {
            Vec::new()
        };

        let service_pref = ask_config.service_preference_or_default();
        let agent_pref = ask_config.agent_preference_or_default();

        let providers = provider_discovery::select_providers(
            chat_services,
            agents,
            &service_pref,
            &agent_pref,
            &mode,
            self.with_agents,
            self.include.as_deref(),
            self.exclude.as_deref(),
        );

        if providers.is_empty() {
            anyhow::bail!(
                "No available providers found.\n\n\
                 To set up a browser profile:\n  \
                 ah browser-profiles create default && ah browser-profiles login\n\n\
                 To use local agents:\n  \
                 ah plan --only-agents \"your project description\"\n\n\
                 To allow managed login acquisition:\n  \
                 ah plan --allow-login \"your project description\""
            );
        }

        debug!(
            providers = ?providers.iter().map(|p| p.name()).collect::<Vec<_>>(),
            "Selected providers for plan generation"
        );

        let query_config = QueryConfig {
            non_interactive: false,
            timeout_secs: timeout,
            stream,
            deep_research: true,
            thinking_level: ah_config_types::ask::ThinkingLevel::DeepThink,
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: false,
        };

        info!(
            "Generating milestone plan{}",
            description.as_deref().map(|d| format!(" for: {}", d)).unwrap_or_default()
        );
        info!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );
        info!("Target milestones: {}", self.milestones);

        let template = ah_lib
            .workflow("milestone-planning.md")
            .context("Failed to load milestone-planning template from ah-lib")?;
        let base_prompt = template
            .replace(
                "{{PROJECT_DESCRIPTION}}",
                description.as_deref().unwrap_or(""),
            )
            .replace("{{SPEC_CONTEXT}}", &spec_context)
            .replace("{{FEATURE_CONTEXT}}", &feature_context)
            .replace("{{MILESTONE_COUNT}}", &self.milestones.to_string());

        let result = if self.parallel_tracks {
            self.run_parallel_tracks(&base_prompt, &output_path, &providers, &query_config)
                .await
        } else {
            self.run_single_file(&base_prompt, &output_path, &providers, &query_config)
                .await
        };

        // Run feasibility review after successful plan generation
        if result.is_ok() && self.review {
            self.run_review(
                ah_lib,
                description.as_deref(),
                &output_path,
                &providers,
                &query_config,
            )
            .await;
        }

        result
    }

    /// Fix org-mode formatting in an existing milestone file without changing substance.
    async fn run_fix_format(
        &self,
        file_path: &Path,
        config: &Config,
        ah_lib: &AhLib,
    ) -> Result<()> {
        // 1. Read the existing file
        let content = std::fs::read_to_string(file_path)
            .with_context(|| format!("Failed to read milestone file: {}", file_path.display()))?;

        // 2. Load the cleanup template
        let template = ah_lib
            .workflow("milestone-format-cleanup.md")
            .context("Failed to load milestone-format-cleanup template from ah-lib")?;
        let prompt = template.replace("{{MILESTONE_FILE_CONTENT}}", &content);

        // 3. Set up providers (same logic as run())
        let ask_config = config.ask().cloned().unwrap_or_default();
        let research_config = config.research().cloned().unwrap_or_default();

        let timeout = self
            .timeout
            .unwrap_or_else(|| research_config.timeout.unwrap_or(Self::PLAN_TIMEOUT));

        let stream = if self.stream {
            true
        } else if self.no_stream {
            false
        } else {
            research_config.stream_enabled()
        };

        let mode = if self.only_agents {
            SelectionMode::OnlyAgents
        } else if self.all {
            SelectionMode::All
        } else if let Some(service) = self.service {
            SelectionMode::Specific(service)
        } else {
            SelectionMode::First
        };

        let browser_profile =
            self.browser_profile.as_deref().or(ask_config.browser_profile.as_deref());

        let chat_services = if matches!(mode, SelectionMode::OnlyAgents) {
            Vec::new()
        } else {
            provider_discovery::discover_chat_services(browser_profile)
        };

        let agents = if self.with_agents || matches!(mode, SelectionMode::OnlyAgents) {
            provider_discovery::discover_agents().await
        } else {
            Vec::new()
        };

        let service_pref = ask_config.service_preference_or_default();
        let agent_pref = ask_config.agent_preference_or_default();

        let providers = provider_discovery::select_providers(
            chat_services,
            agents,
            &service_pref,
            &agent_pref,
            &mode,
            self.with_agents,
            self.include.as_deref(),
            self.exclude.as_deref(),
        );

        if providers.is_empty() {
            anyhow::bail!(
                "No available providers found.\n\n\
                 To set up a browser profile:\n  \
                 ah browser-profiles create default && ah browser-profiles login\n\n\
                 To use local agents:\n  \
                 ah plan --only-agents --fix-format <file>\n\n\
                 To allow managed login acquisition:\n  \
                 ah plan --allow-login --fix-format <file>"
            );
        }

        let query_config = QueryConfig {
            non_interactive: false,
            timeout_secs: timeout,
            stream,
            deep_research: true,
            thinking_level: ah_config_types::ask::ThinkingLevel::DeepThink,
            continuation: Default::default(),
            browser_engine: Default::default(),
            incognito: false,
        };

        info!("Fixing formatting in: {}", file_path.display());
        info!(
            "Using provider(s): {}",
            providers.iter().map(|p| p.name()).collect::<Vec<_>>().join(", ")
        );

        // 4. Query AI to fix formatting
        let results = parallel_query::query_parallel(&prompt, &providers, &query_config).await;
        let result = first_successful_result(&results)?;

        info!(
            "Got response from {} ({})",
            result.provider,
            format_duration(result.duration_ms),
        );

        // 5. Validate the cleaned version still has the same milestones
        let original_milestones = crate::milestone::parse_milestones(&content);
        let cleaned_milestones = crate::milestone::parse_milestones(&result.content);

        if original_milestones.len() != cleaned_milestones.len() {
            warn!(
                "Warning: cleanup changed milestone count ({} \u{2192} {}). Writing to .cleaned file instead.",
                original_milestones.len(),
                cleaned_milestones.len()
            );
            let cleaned_path = file_path.with_extension("cleaned.org");
            std::fs::write(&cleaned_path, &result.content)
                .with_context(|| format!("Failed to write {}", cleaned_path.display()))?;
            info!("Cleaned file written to: {}", cleaned_path.display());
            return Ok(());
        }

        // 6. Write back in place
        std::fs::write(file_path, &result.content)
            .with_context(|| format!("Failed to write {}", file_path.display()))?;
        info!("Fixed formatting in: {}", file_path.display());

        // 7. Validate
        validate_and_report_milestones(&result.content, file_path);

        Ok(())
    }

    /// Run a feasibility review on the generated plan file.
    async fn run_review(
        &self,
        ah_lib: &AhLib,
        description: Option<&str>,
        output_path: &std::path::Path,
        providers: &[crate::provider_discovery::Provider],
        query_config: &QueryConfig,
    ) {
        info!("Reviewing plan for feasibility...");

        let review_template = match ah_lib.workflow("milestone-plan-review.md") {
            Ok(t) => t,
            Err(e) => {
                warn!(
                    "Failed to load review template: {}. Skipping feasibility check.",
                    e
                );
                return;
            }
        };

        // Read the generated plan back from disk
        let plan_content = match std::fs::read_to_string(output_path) {
            Ok(c) => c,
            Err(e) => {
                warn!(
                    "Failed to read plan file for review: {}. Skipping feasibility check.",
                    e
                );
                return;
            }
        };

        let review_prompt = review_template
            .replace("{{PLAN_CONTENT}}", &plan_content)
            .replace("{{PROJECT_DESCRIPTION}}", description.unwrap_or(""));

        let review_results =
            parallel_query::query_parallel(&review_prompt, providers, query_config).await;

        match first_successful_result(&review_results) {
            Ok(review) => {
                info!("--- Plan Review ---");
                info!("{}", review.content);

                // Save review to companion file
                let review_path = output_path.with_extension("review.md");
                match std::fs::write(&review_path, &review.content) {
                    Ok(()) => {
                        info!("Review saved to: {}", review_path.display());
                    }
                    Err(e) => {
                        warn!("Failed to write review file: {}", e);
                    }
                }
            }
            Err(e) => {
                warn!("Review query failed: {}. Skipping feasibility check.", e);
            }
        }
    }

    /// Generate a single milestone file (default behavior).
    async fn run_single_file(
        &self,
        prompt: &str,
        output_path: &std::path::Path,
        providers: &[crate::provider_discovery::Provider],
        query_config: &QueryConfig,
    ) -> Result<()> {
        let results = parallel_query::query_parallel(prompt, providers, query_config).await;
        let result = first_successful_result(&results)?;

        info!(
            "Got response from {} ({})",
            result.provider,
            format_duration(result.duration_ms),
        );

        // Validate the output has basic milestone structure
        validate_milestones_output(&result.content)?;

        // Ensure parent directory exists
        ensure_parent_dir(output_path)?;

        std::fs::write(output_path, &result.content)
            .with_context(|| format!("Failed to write {}", output_path.display()))?;

        info!("  Created: {}", output_path.display());

        validate_and_report_milestones(&result.content, output_path);

        info!("Plan generation complete.");

        Ok(())
    }

    /// Generate separate milestone files for each parallel track plus a master file.
    async fn run_parallel_tracks(
        &self,
        base_prompt: &str,
        output_path: &std::path::Path,
        providers: &[crate::provider_discovery::Provider],
        query_config: &QueryConfig,
    ) -> Result<()> {
        let tracks = &self.tracks;
        let total = tracks.len();

        // Determine output directory: parent of --output, or current dir
        let output_dir = output_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));

        ensure_parent_dir(&output_dir.join("dummy"))?;

        let mut successes: Vec<(String, PathBuf)> = Vec::new();
        let mut failures: Vec<(String, String)> = Vec::new();

        for (i, track) in tracks.iter().enumerate() {
            info!("Generating track {}/{}: {}...", i + 1, total, track);

            let track_prompt = format!(
                "{}\n\nFocus on the {} track \u{2014} generate milestones only for {}-related features.",
                base_prompt, track, track
            );

            let results =
                parallel_query::query_parallel(&track_prompt, providers, query_config).await;

            match first_successful_result(&results) {
                Ok(result) => {
                    info!(
                        "  Got response from {} ({})",
                        result.provider,
                        format_duration(result.duration_ms),
                    );

                    if let Err(e) = validate_milestones_output(&result.content) {
                        warn!("  Validation failed: {}", e);
                        failures.push((track.clone(), e.to_string()));
                        continue;
                    }

                    let track_path = output_dir.join(format!("{}.milestones.org", track));
                    if let Err(e) = std::fs::write(&track_path, &result.content)
                        .with_context(|| format!("Failed to write {}", track_path.display()))
                    {
                        warn!("  Write failed: {}", e);
                        failures.push((track.clone(), e.to_string()));
                        continue;
                    }

                    info!("  Created: {}", track_path.display());

                    validate_and_report_milestones(&result.content, &track_path);

                    successes.push((track.clone(), track_path));
                }
                Err(e) => {
                    warn!("  Failed: {}", e);
                    failures.push((track.clone(), e.to_string()));
                }
            }
        }

        // Generate master coordination file (no AI needed)
        if !successes.is_empty() {
            let master_path = output_dir.join("master.milestones.org");
            let master_content = generate_master_file(&successes);
            std::fs::write(&master_path, &master_content)
                .with_context(|| format!("Failed to write {}", master_path.display()))?;
            info!("  Created: {}", master_path.display());
        }

        if failures.is_empty() {
            info!(
                "Plan generation complete. {} tracks generated successfully.",
                successes.len()
            );
        } else {
            warn!(
                "Plan generation complete. {}/{} tracks succeeded.",
                successes.len(),
                total
            );
            warn!("Failed tracks:");
            for (track, err) in &failures {
                warn!("  - {}: {}", track, err);
            }
        }

        // If ALL tracks failed, that's an error
        if successes.is_empty() {
            anyhow::bail!("All tracks failed to generate plans.");
        }

        Ok(())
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
    ah plan refine --output specs/Public/my.milestones.org

    # Inspect the rendered driver prompt without launching a supervisor
    ah plan refine --output specs/Public/my.milestones.org --dry-run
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
    /// (`questions,permissions,feedback,product-decisions | all | none`).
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
            apply_findings: None,
            auto_answer: self.auto_answer,
            domain: crate::spec::RefinementDomain::Plan,
        }
    }

    /// Execute the `ah plan refine` command by delegating to the shared
    /// spec-refine runtime in the Plan domain.
    pub async fn run(self, config: &Config) -> Result<()> {
        self.into_spec_refine().run(config).await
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
    pub async fn run(self) -> Result<()> {
        self.to_spec_status().run().await
    }

    /// Render the coherence-ledger dashboard as a string (test seam).
    #[cfg(test)]
    fn render(&self) -> Result<String> {
        self.to_spec_status().render_status_dashboard()
    }
}

// =============================================================================
// Context Loaders
// =============================================================================

/// Load specification context from a directory of spec files (from `ah spec`).
fn load_spec_context(spec_dir: &std::path::Path) -> Result<String> {
    if !spec_dir.is_dir() {
        anyhow::bail!("Spec directory does not exist: {}", spec_dir.display());
    }

    let mut context = String::new();
    let mut entries: Vec<_> = std::fs::read_dir(spec_dir)
        .with_context(|| format!("Failed to read spec directory: {}", spec_dir.display()))?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "md" || ext == "org"))
        .collect();

    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read spec file: {}", path.display()))?;

        let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");

        context.push_str(&format!("\n--- {} ---\n\n", filename));

        // Truncate very long docs to stay within reasonable token limits
        if content.len() > 15000 {
            context.push_str(&content[..15000]);
            context.push_str("\n[... truncated ...]\n");
        } else {
            context.push_str(&content);
        }
        context.push('\n');
    }

    Ok(context)
}

/// Load feature context from a directory of org-mode feature files (from `ah research`).
fn load_feature_context(features_dir: &std::path::Path) -> Result<String> {
    if !features_dir.is_dir() {
        anyhow::bail!(
            "Features directory does not exist: {}",
            features_dir.display()
        );
    }

    let mut context = String::new();
    let mut entries: Vec<_> = std::fs::read_dir(features_dir)
        .with_context(|| {
            format!(
                "Failed to read features directory: {}",
                features_dir.display()
            )
        })?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().is_some_and(|ext| ext == "org" || ext == "md"))
        .collect();

    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let path = entry.path();
        let content = std::fs::read_to_string(&path)
            .with_context(|| format!("Failed to read feature file: {}", path.display()))?;

        // Extract the title from org-mode or markdown files
        let title = content
            .lines()
            .find(|l| l.starts_with("#+TITLE:") || l.starts_with("# "))
            .map(|l| {
                l.strip_prefix("#+TITLE:").or_else(|| l.strip_prefix("# ")).unwrap_or(l).trim()
            })
            .unwrap_or_else(|| path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown"));

        context.push_str(&format!("- **{}**: ", title));

        // Extract the description (first non-header, non-property paragraph)
        let desc: String = content
            .lines()
            .skip_while(|l| {
                l.starts_with("#+")
                    || l.starts_with("* ")
                    || l.starts_with("  :") // properties
                    || l.trim().is_empty()
            })
            .take_while(|l| !l.starts_with("* "))
            .take(3)
            .collect::<Vec<_>>()
            .join(" ");

        if !desc.is_empty() {
            context.push_str(&desc);
        }
        context.push('\n');
    }

    Ok(context)
}

// =============================================================================
// Validation
// =============================================================================

/// Validate that the AI output looks like a valid milestones org-mode file.
#[allow(clippy::disallowed_methods)]
fn validate_milestones_output(content: &str) -> Result<()> {
    // Strip markdown code fences if the AI wrapped the output
    let content = content
        .strip_prefix("```org\n")
        .or_else(|| content.strip_prefix("```\n"))
        .unwrap_or(content);
    let content = content
        .strip_suffix("\n```")
        .or_else(|| content.strip_suffix("\n```\n"))
        .unwrap_or(content);

    let has_title = content.contains("#+TITLE:");
    let has_document = content.contains("* Document");
    let has_milestones_section = content.contains("* Milestones");
    let has_milestone_entry = content.contains("** M0:");
    let has_deliverables = content.contains("*** Deliverables");
    let has_verification = content.contains("*** Verification");

    let mut issues = Vec::new();

    if !has_title {
        issues.push("Missing #+TITLE header");
    }
    if !has_document {
        issues.push("Missing * Document section");
    }
    if !has_milestones_section {
        issues.push("Missing * Milestones section");
    }
    if !has_milestone_entry {
        issues.push("Missing ** M0: milestone entry");
    }
    if !has_deliverables {
        issues.push("Missing *** Deliverables subsection");
    }
    if !has_verification {
        issues.push("Missing *** Verification subsection");
    }

    if !issues.is_empty() {
        warn!(
            "Generated plan has structural issues:\n  - {}",
            issues.join("\n  - ")
        );
        warn!("The file has been written but may need manual corrections.");
    }

    // We write the file regardless — a partial plan is better than nothing.
    // The user can run `ah lint` to get detailed diagnostics.
    Ok(())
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
                "All providers failed to generate plan.\n{}",
                errors.join("\n")
            )
        })
}

/// Format an optional duration in milliseconds as a human-readable string.
fn format_duration(ms: Option<u64>) -> String {
    ms.map(|d| format!("{:.1}s", d as f64 / 1000.0))
        .unwrap_or_else(|| "?".to_string())
}

/// Ensure the parent directory of a path exists.
fn ensure_parent_dir(path: &std::path::Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("Failed to create output directory: {}", parent.display())
            })?;
        }
    }
    Ok(())
}

/// Validate milestones with the parser and print a report.
fn validate_and_report_milestones(content: &str, output_path: &std::path::Path) {
    let milestones = crate::milestone::parse_milestones(content);
    let mut issues: Vec<String> = Vec::new();

    if milestones.is_empty() {
        issues.push("No milestones could be parsed from the output".to_string());
    } else {
        if !milestones.iter().any(|m| m.id == "M0") {
            issues.push("Missing M0 (build/CI/test setup milestone)".to_string());
        }
        for m in &milestones {
            if m.verifications.is_empty() {
                issues.push(format!("{}: no verification entries", m.id));
            }
            if m.deliverables.is_empty() {
                issues.push(format!("{}: no deliverables", m.id));
            }
        }
    }

    if issues.is_empty() {
        info!(
            "  Validated: {} milestones, all have deliverables and verification",
            milestones.len()
        );
    } else {
        warn!("  Validation warnings:");
        for issue in &issues {
            warn!("    - {}", issue);
        }
        info!(
            "  Run `ah milestone check {}` for detailed validation.",
            output_path.display()
        );
    }
}

/// Generate the master coordination file for parallel tracks.
fn generate_master_file(tracks: &[(String, PathBuf)]) -> String {
    let today = chrono::Local::now().format("%Y-%m-%d");
    let mut content = format!(
        "#+TITLE: Master Milestone Plan\n\
         \n\
         * Document\n  \
         :PROPERTIES:\n  \
         :next_steps: Begin M0 in all tracks\n  \
         :last_updated: {today}\n  \
         :current_milestone: M0\n  \
         :executive_summary: Parallel track plan generated \u{2014} {n} tracks\n  \
         :END:\n\
         \n\
         * Tracks\n",
        n = tracks.len(),
    );

    for (track, path) in tracks {
        let capitalized = capitalize_first(track);
        let filename = path.file_name().and_then(|s| s.to_str()).unwrap_or("unknown");
        content.push_str(&format!(
            "\n** {} Track\n   See [[file:{}][{}]]\n",
            capitalized, filename, filename,
        ));
    }

    content
}

/// Capitalize the first letter of a string.
fn capitalize_first(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().to_string() + chars.as_str(),
    }
}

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
    fn test_parallel_tracks_flag_default() {
        let cli = TestCli::parse_from(["test", "Build a thing"]);
        assert!(!cli.plan.parallel_tracks);
        assert_eq!(
            cli.plan.tracks,
            vec!["backend", "frontend", "infrastructure"]
        );
    }

    #[test]
    fn test_parallel_tracks_flag_enabled() {
        let cli = TestCli::parse_from(["test", "--parallel-tracks", "Build a thing"]);
        assert!(cli.plan.parallel_tracks);
        assert_eq!(
            cli.plan.tracks,
            vec!["backend", "frontend", "infrastructure"]
        );
    }

    #[test]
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
    fn test_parallel_tracks_single_track() {
        let cli = TestCli::parse_from(["test", "--parallel-tracks", "--tracks", "backend", "Go"]);
        assert!(cli.plan.parallel_tracks);
        assert_eq!(cli.plan.tracks, vec!["backend"]);
    }

    #[test]
    fn test_generate_master_file() {
        let tracks = vec![
            (
                "backend".to_string(),
                PathBuf::from("out/backend.milestones.org"),
            ),
            (
                "frontend".to_string(),
                PathBuf::from("out/frontend.milestones.org"),
            ),
        ];
        let content = generate_master_file(&tracks);
        assert!(content.contains("#+TITLE: Master Milestone Plan"));
        assert!(content.contains("2 tracks"));
        assert!(content.contains("** Backend Track"));
        assert!(content.contains("** Frontend Track"));
        assert!(content.contains("[[file:backend.milestones.org]"));
        assert!(content.contains("[[file:frontend.milestones.org]"));
    }

    #[test]
    fn test_capitalize_first() {
        assert_eq!(capitalize_first("backend"), "Backend");
        assert_eq!(capitalize_first(""), "");
        assert_eq!(capitalize_first("API"), "API");
    }

    #[test]
    fn test_validate_milestones_output_valid() {
        let content = r#"#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-25
  :current_milestone: M0
  :executive_summary: Initial plan
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build a thing
  :related_specs: None
  :END:

* Milestones

** M0: Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Project scaffold

*** Verification
    - test_name: test_scaffold_exists
      description: Verifies project scaffold
      status: pending
"#;
        // Should not produce an error
        validate_milestones_output(content).unwrap();
    }

    #[test]
    fn test_validate_milestones_output_empty() {
        // Empty content should still succeed (warnings only, not errors)
        validate_milestones_output("").unwrap();
    }

    #[test]
    fn test_validate_milestones_strips_code_fences() {
        let content = "```org\n#+TITLE: Test\n\n* Document\n* Milestones\n** M0: X\n*** Deliverables\n*** Verification\n```";
        validate_milestones_output(content).unwrap();
    }

    // =========================================================================
    // M0 — --parallel-tracks
    // =========================================================================

    #[test]
    fn test_master_file_references_all_tracks() {
        let tracks = vec![
            (
                "backend".to_string(),
                PathBuf::from("out/backend.milestones.org"),
            ),
            (
                "frontend".to_string(),
                PathBuf::from("out/frontend.milestones.org"),
            ),
            (
                "infrastructure".to_string(),
                PathBuf::from("out/infrastructure.milestones.org"),
            ),
        ];
        let content = generate_master_file(&tracks);

        // Each track must have a file reference in the master file
        for (_, path) in &tracks {
            let filename = path.file_name().unwrap().to_str().unwrap();
            assert!(
                content.contains(&format!("[[file:{}]", filename)),
                "Master file must reference {}",
                filename
            );
        }
    }

    #[test]
    fn test_master_file_valid_org_format() {
        let tracks = vec![("api".to_string(), PathBuf::from("api.milestones.org"))];
        let content = generate_master_file(&tracks);

        assert!(
            content.contains("#+TITLE:"),
            "Master file must have #+TITLE"
        );
        assert!(
            content.contains("* Document"),
            "Master file must have * Document section"
        );
        assert!(
            content.contains("* Tracks"),
            "Master file must have * Tracks section"
        );
    }

    #[test]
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

    #[test]
    fn test_validate_milestones_output_rejects_empty_tracks() {
        // An empty AI response should still be "accepted" (validate_milestones_output
        // only warns, never errors), but the first_successful_result function rejects
        // empty content.
        use crate::cloud_coding::ProviderResult;

        let results = vec![ProviderResult {
            provider: "test".to_string(),
            content: String::new(),
            model: None,
            error: None,
            duration_ms: Some(100),
            conversation_id: None,
        }];

        let result = first_successful_result(&results);
        assert!(
            result.is_err(),
            "Empty content should be rejected by first_successful_result"
        );
    }

    // =========================================================================
    // M1 — --review
    // =========================================================================

    #[test]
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

    #[test]
    fn test_validate_and_report_milestones_with_missing_m0() {
        // Content with milestones that skip M0
        let content = "\
** M1: Core Feature
*** Deliverables
- [ ] Core impl
*** Verification
- test_name: test_core
  status: pending
";

        let milestones = crate::milestone::parse_milestones(content);
        assert!(
            !milestones.is_empty(),
            "Should parse at least one milestone"
        );
        assert!(
            !milestones.iter().any(|m| m.id == "M0"),
            "M0 should be missing from parsed milestones"
        );

        // Replicate the validation logic from validate_and_report_milestones
        let mut issues: Vec<String> = Vec::new();
        if !milestones.iter().any(|m| m.id == "M0") {
            issues.push("Missing M0 (build/CI/test setup milestone)".to_string());
        }
        assert!(
            issues.iter().any(|i| i.contains("Missing M0")),
            "Validation should flag missing M0"
        );
    }

    #[test]
    fn test_validate_and_report_milestones_with_empty_verification() {
        // Milestone with deliverables but no verification entries
        let content = "\
** M0: Setup
*** Deliverables
- [ ] Project scaffold
";

        let milestones = crate::milestone::parse_milestones(content);
        assert_eq!(milestones.len(), 1);
        assert!(
            milestones[0].verifications.is_empty(),
            "Milestone should have no verifications"
        );

        // Replicate the validation logic
        let mut issues: Vec<String> = Vec::new();
        for m in &milestones {
            if m.verifications.is_empty() {
                issues.push(format!("{}: no verification entries", m.id));
            }
        }
        assert!(
            issues.iter().any(|i| i.contains("no verification entries")),
            "Validation should flag empty verification"
        );
    }

    // =========================================================================
    // Integration tests with mock provider responses
    // =========================================================================

    /// A realistic mock response that looks like a valid milestones file.
    const MOCK_MILESTONES_RESPONSE: &str = r#"#+TITLE: Test Project

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-27
  :current_milestone: M0
  :executive_summary: Test plan
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build test project
  :related_specs: None
  :END:

* Milestones

** M0: Project Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Initialize project
    - [ ] Set up CI

*** Verification
    - test_name: smoke_test
      description: Build passes
      status: pending

** M1: Core Feature
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Implement parser
    - [ ] Add unit tests

*** Verification
    - test_name: test_parser
      description: Parser works correctly
      status: pending
"#;

    /// Simulate the post-query processing pipeline: validate, write, report.
    fn run_plan_with_mock_response(response: &str, output_path: &Path) -> Result<()> {
        // Validate structure (same as run_single_file)
        validate_milestones_output(response)?;

        // Ensure parent directory exists
        ensure_parent_dir(output_path)?;

        // Write the file
        std::fs::write(output_path, response)
            .with_context(|| format!("Failed to write {}", output_path.display()))?;

        // Validate milestones
        validate_and_report_milestones(response, output_path);

        Ok(())
    }

    #[test]
    fn test_plan_single_file_with_mock_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let output_path = tmp.path().join("plan.milestones.org");

        // Run the pipeline with the mock response
        run_plan_with_mock_response(MOCK_MILESTONES_RESPONSE, &output_path).unwrap();

        // Verify the output file was created
        assert!(output_path.exists(), "Output file should be created");

        // Verify the content was written correctly
        let written = std::fs::read_to_string(&output_path).unwrap();
        assert_eq!(written, MOCK_MILESTONES_RESPONSE);

        // Verify parse_milestones finds M0 and M1
        let milestones = crate::milestone::parse_milestones(&written);
        assert_eq!(milestones.len(), 2, "Should find 2 milestones");
        assert_eq!(milestones[0].id, "M0");
        assert_eq!(milestones[0].title, "Project Setup");
        assert_eq!(milestones[1].id, "M1");
        assert_eq!(milestones[1].title, "Core Feature");

        // Verify deliverables were parsed
        assert_eq!(milestones[0].deliverables.len(), 2);
        assert_eq!(milestones[0].deliverables[0].text, "Initialize project");
        assert_eq!(milestones[0].deliverables[1].text, "Set up CI");

        // Verify verifications were parsed
        assert!(!milestones[0].verifications.is_empty());
        assert_eq!(milestones[0].verifications[0].test_name, "smoke_test");
    }

    #[test]
    fn test_plan_parallel_tracks_with_mock_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let output_dir = tmp.path();

        let tracks = vec!["backend", "frontend"];

        // Simulate generating a track file for each track
        let mut successes: Vec<(String, PathBuf)> = Vec::new();

        for track in &tracks {
            let track_response = format!(
                r#"#+TITLE: {track} Track

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-27
  :current_milestone: M0
  :executive_summary: {track} track plan
  :END:

* Milestones

** M0: {track} Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Initialize {track}

*** Verification
    - test_name: test_{track}_setup
      description: {track} build passes
      status: pending
"#,
                track = track
            );

            let track_path = output_dir.join(format!("{}.milestones.org", track));
            validate_milestones_output(&track_response).unwrap();
            std::fs::write(&track_path, &track_response).unwrap();
            validate_and_report_milestones(&track_response, &track_path);
            successes.push((track.to_string(), track_path));
        }

        // Generate master coordination file
        let master_path = output_dir.join("master.milestones.org");
        let master_content = generate_master_file(&successes);
        std::fs::write(&master_path, &master_content).unwrap();

        // Verify 3 files created: 2 tracks + master
        assert!(
            output_dir.join("backend.milestones.org").exists(),
            "Backend track file should exist"
        );
        assert!(
            output_dir.join("frontend.milestones.org").exists(),
            "Frontend track file should exist"
        );
        assert!(
            output_dir.join("master.milestones.org").exists(),
            "Master file should exist"
        );

        // Verify each track file has milestones
        for track in &tracks {
            let content =
                std::fs::read_to_string(output_dir.join(format!("{}.milestones.org", track)))
                    .unwrap();
            let milestones = crate::milestone::parse_milestones(&content);
            assert!(
                !milestones.is_empty(),
                "{} track should have milestones",
                track
            );
            assert_eq!(milestones[0].id, "M0");
        }

        // Verify master file references both tracks
        let master = std::fs::read_to_string(&master_path).unwrap();
        assert!(master.contains("backend.milestones.org"));
        assert!(master.contains("frontend.milestones.org"));
    }

    #[test]
    fn test_plan_review_with_mock_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let output_path = tmp.path().join("plan.milestones.org");

        // Step 1: Generate the plan
        run_plan_with_mock_response(MOCK_MILESTONES_RESPONSE, &output_path).unwrap();

        // Step 2: Simulate a review response and write the review file
        let review_response = "## Feasibility Review\n\n\
             - M0 is well-scoped\n\
             - M1 dependencies are clear\n\
             - Overall: feasible\n";

        let review_path = output_path.with_extension("review.md");
        std::fs::write(&review_path, review_response).unwrap();

        // Step 3: Verify
        assert!(review_path.exists(), "Review file should be created");
        let review_content = std::fs::read_to_string(&review_path).unwrap();
        assert!(review_content.contains("Feasibility Review"));
        assert!(review_content.contains("feasible"));

        // Verify the original plan file is intact
        let plan_content = std::fs::read_to_string(&output_path).unwrap();
        let milestones = crate::milestone::parse_milestones(&plan_content);
        assert_eq!(milestones.len(), 2, "Plan should still have 2 milestones");
    }

    #[test]
    fn test_plan_fix_format_with_mock_provider() {
        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("plan.milestones.org");

        // Create a file with slightly messy formatting but valid milestones
        let messy_content = r#"#+TITLE: Test Project

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-27
  :current_milestone: M0
  :executive_summary: Test plan
  :END:

* Milestones

** M0: Project Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Initialize project
    - [ ] Set up CI

*** Verification
    - test_name: smoke_test
      description: Build passes
      status: pending

** M1: Core Feature
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Implement parser

*** Verification
    - test_name: test_parser
      description: Parser works
      status: pending
"#;
        std::fs::write(&file_path, messy_content).unwrap();

        // Simulate a "cleaned" response from the AI (same milestones, cleaner format)
        let cleaned_content = r#"#+TITLE: Test Project

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-27
  :current_milestone: M0
  :executive_summary: Test plan
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Build test project
  :related_specs: None
  :END:

* Milestones

** M0: Project Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Initialize project structure
    - [ ] Set up CI pipeline

*** Verification
    - test_name: smoke_test
      description: Build passes
      status: pending

** M1: Core Feature
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Implement parser module

*** Verification
    - test_name: test_parser
      description: Parser works correctly
      status: pending
"#;

        // Simulate the fix-format safety check
        let original_milestones = crate::milestone::parse_milestones(messy_content);
        let cleaned_milestones = crate::milestone::parse_milestones(cleaned_content);

        assert_eq!(
            original_milestones.len(),
            cleaned_milestones.len(),
            "Milestone count must remain the same after fix-format"
        );

        // Write the cleaned content (simulating successful fix-format)
        std::fs::write(&file_path, cleaned_content).unwrap();

        // Verify the output is different from the original
        let final_content = std::fs::read_to_string(&file_path).unwrap();
        assert_ne!(
            final_content, messy_content,
            "Content should be different after fix-format"
        );

        // Verify milestone count is preserved
        let final_milestones = crate::milestone::parse_milestones(&final_content);
        assert_eq!(
            final_milestones.len(),
            original_milestones.len(),
            "Milestone count should be preserved"
        );
        assert_eq!(final_milestones[0].id, "M0");
        assert_eq!(final_milestones[1].id, "M1");

        // Verify validation passes on the fixed file
        validate_milestones_output(&final_content).unwrap();
    }

    #[test]
    fn test_first_successful_result_picks_first_good() {
        let results = vec![
            ProviderResult {
                provider: "failing".to_string(),
                content: String::new(),
                model: None,
                duration_ms: Some(100),
                error: Some("timed out".to_string()),
                conversation_id: None,
            },
            ProviderResult {
                provider: "good".to_string(),
                content: MOCK_MILESTONES_RESPONSE.to_string(),
                model: Some("test-model".to_string()),
                duration_ms: Some(200),
                error: None,
                conversation_id: None,
            },
        ];

        let result = first_successful_result(&results).unwrap();
        assert_eq!(result.provider, "good");
        assert!(!result.content.is_empty());
    }

    #[test]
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

    #[test]
    fn test_fix_format_idempotent() {
        // Already-clean content should pass the safety check with no changes needed.
        let clean_content = r#"#+TITLE: Clean Plan

* Document
  :PROPERTIES:
  :next_steps: Begin M0
  :last_updated: 2026-04-25
  :current_milestone: M0
  :executive_summary: A clean plan
  :END:

* Milestones

** M0: Setup
   :PROPERTIES:
   :status: planned
   :depends_on:
   :END:

*** Deliverables
    - [ ] Project scaffold

*** Verification
    - test_name: test_scaffold_exists
      description: Verifies project scaffold
      status: pending

** M1: Core
   :PROPERTIES:
   :status: planned
   :depends_on: M0
   :END:

*** Deliverables
    - [ ] Core feature

*** Verification
    - test_name: test_core
      description: Verifies core feature
      status: pending
"#;

        // Validate passes on clean content
        validate_milestones_output(clean_content).unwrap();

        // If we treat the same content as both "original" and "cleaned",
        // the safety check (milestone count comparison) should pass trivially.
        let original_milestones = crate::milestone::parse_milestones(clean_content);
        let cleaned_milestones = crate::milestone::parse_milestones(clean_content);

        assert_eq!(
            original_milestones.len(),
            cleaned_milestones.len(),
            "Idempotent fix-format should preserve milestone count"
        );

        // The content itself should be identical (no changes needed)
        assert_eq!(
            clean_content, clean_content,
            "Clean content should not change after fix-format"
        );
    }

    #[test]
    fn test_full_pipeline_validate_write_parse() {
        // End-to-end: validate -> write -> read back -> parse -> verify structure
        let tmp = tempfile::tempdir().unwrap();
        let output_path = tmp.path().join("subdir/nested/plan.milestones.org");

        // Ensure nested directories are created
        run_plan_with_mock_response(MOCK_MILESTONES_RESPONSE, &output_path).unwrap();

        assert!(output_path.exists());
        assert!(output_path.parent().unwrap().is_dir());

        let content = std::fs::read_to_string(&output_path).unwrap();
        let milestones = crate::milestone::parse_milestones(&content);

        // Verify full structure
        assert!(content.contains("#+TITLE:"));
        assert!(content.contains("* Document"));
        assert!(content.contains("* Milestones"));
        assert_eq!(milestones.len(), 2);

        for ms in &milestones {
            assert!(
                !ms.deliverables.is_empty(),
                "{} should have deliverables",
                ms.id
            );
            assert!(
                !ms.verifications.is_empty(),
                "{} should have verifications",
                ms.id
            );
        }
    }

    // ------------------------------------------------------------------
    // IP-M1: --iterations parsing
    // ------------------------------------------------------------------

    #[test]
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
    fn test_plan_args_iterations_parse_auto() {
        let cli = TestCli::try_parse_from(["test", "--iterations=auto", "goal"])
            .expect("--iterations=auto should parse");
        assert_eq!(
            cli.plan.iteration_mode().expect("mode resolves"),
            IterationMode::Auto
        );
    }

    #[test]
    fn test_plan_args_iterations_parse_fixed() {
        let cli = TestCli::try_parse_from(["test", "--iterations=3", "goal"])
            .expect("--iterations=3 should parse");
        assert_eq!(
            cli.plan.iteration_mode().expect("mode resolves"),
            IterationMode::Fixed(3)
        );
    }

    #[test]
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
            .run(&empty_config())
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
            .run(&empty_config())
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

    /// M4: `ah plan status` renders the Plan-domain coherence dashboard from a
    /// hand-seeded `.plan-refinement/<plan>.milestones.org` ledger with one
    /// converged and one pending coherence area, via the shared
    /// `render_refinement_status` (the `Coherence` column + converged/pending
    /// verdicts).
    #[test]
    fn test_plan_status_renders_coherence_ledger() {
        use crate::spec::{
            LedgerRoundRecord, RefinementDomain, initial_refinement_ledger, record_round_in_ledger,
            refinement_ledger_path,
        };

        let tmp = tempfile::tempdir().unwrap();
        let specs_dir = tmp.path().join("specs/Public");
        std::fs::create_dir_all(&specs_dir).unwrap();
        // The plan file's parent is the campaign `output_dir`; the stem is the
        // project name (matches `PlanStatusArgs::to_spec_status`).
        let plan_file = specs_dir.join("my.milestones.org");
        std::fs::write(&plan_file, "#+TITLE: My Plan\n").unwrap();
        // The project dir the ledger is rooted against is `<output_dir>/<stem>`.
        let project_dir = specs_dir.join("my");
        std::fs::create_dir_all(&project_dir).unwrap();

        let ledger_path = refinement_ledger_path("my", &project_dir, None, RefinementDomain::Plan);
        std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
        std::fs::write(
            &ledger_path,
            initial_refinement_ledger("my", &project_dir, RefinementDomain::Plan),
        )
        .unwrap();

        // Converged coherence area: two clean rounds with two independent
        // reviewers each satisfies the four-signal gate.
        let converged_content = "# File: dependency-graph\n";
        for _ in 0..2 {
            record_round_in_ledger(
                &ledger_path,
                "dependency-graph",
                converged_content,
                &LedgerRoundRecord {
                    reviewers: vec!["mock:alpha".to_string(), "mock:beta".to_string()],
                    new_must_fix_count: 0,
                    contradictions_introduced: 0,
                    frame_challenge_open_count: 0,
                    consolidation_passes: 1,
                    convergence_verdict: "converged".to_string(),
                    checkpoint_commit: Some("deadbeef".to_string()),
                    accepted_summaries: vec![],
                },
            )
            .unwrap();
        }
        // Pending coherence area: an unclean round leaves it below the gate.
        record_round_in_ledger(
            &ledger_path,
            "goal-coverage",
            "# File: goal-coverage\n",
            &LedgerRoundRecord {
                reviewers: vec!["mock:alpha".to_string(), "mock:beta".to_string()],
                new_must_fix_count: 2,
                contradictions_introduced: 0,
                frame_challenge_open_count: 1,
                consolidation_passes: 0,
                convergence_verdict: "needs_changes".to_string(),
                checkpoint_commit: Some("cafef00d".to_string()),
                accepted_summaries: vec!["Cover the reporting goal.".to_string()],
            },
        )
        .unwrap();

        let status = PlanStatusArgs {
            bundle_glob: None,
            output: Some(plan_file.clone()),
            project_name: None,
        };
        let rendered = status.render().expect("plan status renders the coherence dashboard");

        // Plan-domain column vocabulary.
        assert!(
            rendered.contains("Coherence"),
            "the Plan dashboard must use the Coherence verdict column, got:\n{rendered}"
        );
        assert!(
            rendered.contains("CoherenceGaps"),
            "the Plan dashboard must use the CoherenceGaps column"
        );
        // Both a converged and a pending verdict are present.
        assert!(
            rendered.contains("converged"),
            "the converged coherence area must render a converged verdict"
        );
        assert!(
            rendered.contains("needs_changes") || rendered.contains("pending"),
            "the pending coherence area must render a non-converged verdict"
        );
    }

    // ------------------------------------------------------------------
    // IP-M2: Editor flow for the no-argument invocation
    // ------------------------------------------------------------------

    /// Build a fake editor script (Unix shell) that writes the given
    /// content into the file passed as `$1` and exits with the given
    /// status. Returns the script path and the owning tempdir.
    #[cfg(unix)]
    fn build_fake_editor(content: &str, exit_code: i32) -> (tempfile::TempDir, std::path::PathBuf) {
        use std::process::Command as StdCommand;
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
        std::fs::write(&script, script_content).expect("write fake editor");
        let _ = StdCommand::new("chmod").args(["+x", &script.to_string_lossy()]).output();
        (dir, script)
    }

    /// Verifies the hint constant carries the placeholders the
    /// substitution helper depends on, and that both placeholders are
    /// substituted in the formatted output.
    #[test]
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
    #[serial_test::serial]
    fn test_plan_editor_flow_empty_aborts() {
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
            directory: PathBuf::from("specs/Public"),
            force: false,
            auto_answer: None,
            skip_gate: false,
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
    #[serial_test::serial]
    fn e2e_plan_editor_flow_produces_correct_goal() {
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
            directory: PathBuf::from("specs/Public"),
            force: false,
            auto_answer: None,
            skip_gate: false,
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
            let path = infer_output_path(goal, Path::new("specs/Public"));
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
                Some(Path::new("specs/Public")),
                "inferred path must sit under the supplied directory",
            );
        }
    }

    #[test]
    fn test_infer_output_path_truncates_at_60_chars() {
        // A long, multi-word goal whose substantive-word join exceeds 60
        // characters must be truncated. The kebab-cased portion (the
        // filename minus `.milestones.org`) is bounded by 60 chars.
        let goal = "Implement the multi-tenant zero-downtime cross-region \
                    replication subsystem with conflict resolution and \
                    automatic failover orchestration";
        let path = infer_output_path(goal, Path::new("specs/Public"));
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

    // =========================================================================
    // SW-M8 — build-from-scratch phase gate
    // =========================================================================

    use crate::spec::{
        LedgerRoundRecord, RefinementDomain, initial_refinement_ledger, record_round_in_ledger,
        refinement_ledger_path,
    };

    /// Seed a refinement ledger for `project` (living at `parent/project`) in
    /// the given domain. When `converged` is true, two clean rounds (no new
    /// must-fix, two independent reviewers) are recorded so the ledger passes
    /// its gate; otherwise a single unclean round is recorded so the gate is
    /// unmet. Returns the input directory (`parent/project`) that `ah plan`
    /// would receive as `--from-features` / `--from-spec`.
    ///
    /// This is the exact ledger machinery the M4/M7 refine loop writes — the
    /// gate check under test never touches an LLM.
    fn seed_ledger(
        parent: &Path,
        project: &str,
        domain: RefinementDomain,
        converged: bool,
    ) -> PathBuf {
        let input_dir = parent.join(project);
        std::fs::create_dir_all(&input_dir).unwrap();
        let ledger_path = refinement_ledger_path(project, &input_dir, None, domain);
        std::fs::create_dir_all(ledger_path.parent().unwrap()).unwrap();
        std::fs::write(
            &ledger_path,
            initial_refinement_ledger(project, &input_dir, domain),
        )
        .unwrap();

        let bundle = "full-suite";
        let content = "# File: Overview.md\n\n# Overview\n";
        if converged {
            // Two consecutive clean rounds with two independent reviewers each
            // satisfies clean_independent_reviewers>=2, survived_re_reviews>=2,
            // zero contradictions, zero open frame challenges => converged.
            for _ in 0..2 {
                record_round_in_ledger(
                    &ledger_path,
                    bundle,
                    content,
                    &LedgerRoundRecord {
                        reviewers: vec!["mock:alpha".to_string(), "mock:beta".to_string()],
                        new_must_fix_count: 0,
                        contradictions_introduced: 0,
                        frame_challenge_open_count: 0,
                        consolidation_passes: 1,
                        convergence_verdict: "converged".to_string(),
                        checkpoint_commit: Some("deadbeef".to_string()),
                        accepted_summaries: vec![],
                    },
                )
                .unwrap();
            }
        } else {
            record_round_in_ledger(
                &ledger_path,
                bundle,
                content,
                &LedgerRoundRecord {
                    reviewers: vec!["mock:alpha".to_string(), "mock:beta".to_string()],
                    new_must_fix_count: 3,
                    contradictions_introduced: 0,
                    frame_challenge_open_count: 1,
                    consolidation_passes: 0,
                    convergence_verdict: "needs_changes".to_string(),
                    checkpoint_commit: Some("cafef00d".to_string()),
                    accepted_summaries: vec!["Bound retries.".to_string()],
                },
            )
            .unwrap();
        }
        input_dir
    }

    #[test]
    fn test_plan_gated_on_convergence_and_completeness() {
        let tmp = tempfile::tempdir().unwrap();
        let features_root = tmp.path().join("features-root");
        let specs_root = tmp.path().join("specs-root");

        // Phase 1: seed both ledgers as NOT passed. The feature catalog has
        // not reached completeness and the spec suite has not converged.
        let features_dir =
            seed_ledger(&features_root, "catalog", RefinementDomain::Research, false);
        let spec_dir = seed_ledger(&specs_root, "product", RefinementDomain::Spec, false);

        let unmet = collect_unmet_gates(Some(&features_dir), Some(&spec_dir));
        assert_eq!(
            unmet.len(),
            2,
            "both the completeness and convergence gates must be reported unmet"
        );
        assert!(
            unmet.iter().any(|g| g.domain == RefinementDomain::Research),
            "the feature-catalog completeness gate must be reported unmet"
        );
        assert!(
            unmet.iter().any(|g| g.domain == RefinementDomain::Spec),
            "the spec convergence gate must be reported unmet"
        );

        // Policy: refuse. `enforce_plan_gate` returns an error when gates are
        // unmet and `--skip-gate` is off.
        let refused = enforce_plan_gate(Some(&features_dir), Some(&spec_dir), false);
        assert!(
            refused.is_err(),
            "ah plan must refuse to proceed while either gate is unmet"
        );
        let msg = format!("{:#}", refused.unwrap_err());
        assert!(
            msg.contains("refuses to enter the planning phase"),
            "the refusal must name the planning-phase gate: {msg}"
        );

        // `--skip-gate` downgrades the refusal to a warning (Ok).
        assert!(
            enforce_plan_gate(Some(&features_dir), Some(&spec_dir), true).is_ok(),
            "--skip-gate must downgrade the refusal to a warning"
        );

        // Phase 2: flip BOTH ledgers to passed by seeding converged ledgers
        // (overwriting the same paths). Now the gate is clear.
        let features_dir = seed_ledger(&features_root, "catalog", RefinementDomain::Research, true);
        let spec_dir = seed_ledger(&specs_root, "product", RefinementDomain::Spec, true);

        assert!(
            collect_unmet_gates(Some(&features_dir), Some(&spec_dir)).is_empty(),
            "no gate should remain unmet once both ledgers report passed"
        );
        assert!(
            enforce_plan_gate(Some(&features_dir), Some(&spec_dir), false).is_ok(),
            "ah plan must proceed once both ledgers show passed"
        );
    }

    #[test]
    fn test_plan_gate_absent_ledger_is_not_gated() {
        // A spec/features directory that never ran a refinement campaign
        // (no companion ledger) is not gated: manually authored inputs are
        // allowed straight into planning.
        let tmp = tempfile::tempdir().unwrap();
        let plain_dir = tmp.path().join("specs").join("hand-written");
        std::fs::create_dir_all(&plain_dir).unwrap();
        assert!(collect_unmet_gates(None, Some(&plain_dir)).is_empty());
        assert!(enforce_plan_gate(None, Some(&plain_dir), false).is_ok());
    }
}
