// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Plan Modal ViewModel (IP-M11)
//!
//! This module provides the view model for the dashboard's "Plan" action
//! introduced in IP-M11 of the iterative-planning campaign. Triggering the
//! Plan action (default keybinding =Ctrl+P=, see
//! [`KeyboardOperation::PlanNewTask`] and =TUI-Keyboard-Shortcuts.md=) opens
//! a goal-input modal with:
//!
//! - a multi-line goal textarea (pre-filled with the planning editor
//!   template the CLI uses for =ah plan= with no goal argument),
//! - an iteration-mode picker (=1=, =auto=, =N= with =auto= as default),
//! - a live output-path preview computed from the goal text using the same
//!   inference rule as the CLI surface, and
//! - a related-spec multi-select (deferred to a follow-up — see Notes
//!   below; the field is captured but no widget renders a picker yet).
//!
//! On submit, the modal builds the same =CreateTaskRequest= body the CLI
//! would, by delegating to
//! [`ah_workflows::plan_resolver::resolve_plan`]. The dashboard then POSTs
//! that body to =/api/v1/tasks= via the configured REST client; the
//! orchestrator phase events (Discovery → Draft → Review → Fix →
//! FinalReview → Report; see IP-M6) are surfaced on the task-list row as
//! status text via [`phase_to_status_text`].
//!
//! ## Notes
//!
//! - The related-spec multi-select is intentionally deferred: the
//!   dashboard ViewModel does not currently provide a generic multi-
//!   select widget pulling from the spec directory. A follow-up
//!   milestone (or a small extension to IP-M12) should wire that picker
//!   in. The modal still carries a [`PlanModalViewModel::related_specs`]
//!   field so the property bundle stays compatible with the CLI shape.
//! - The editor template is held in [`PLAN_EDITOR_TEMPLATE`] here to
//!   avoid a cyclic dependency on =ah-cli=; the text is kept in sync
//!   with =crates/ah-cli/src/plan.rs::PLAN_EDITOR_HINT= (any drift
//!   between the two surfaces is a bug).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_workflows::plan_resolver::{
    DEFAULT_MAX_ITERATIONS, DEFAULT_OUTPUT_DIRECTORY, PlanBlock, ResolvedPlan, resolve_plan,
};

/// Editor template prefixed into the goal textarea when the Plan modal
/// opens with no initial content. Mirrors `PLAN_EDITOR_HINT` in
/// `crates/ah-cli/src/plan.rs` so the TUI and CLI surfaces stay in
/// lockstep; placeholders are filled the same way (see
/// [`format_plan_editor_template`]).
pub const PLAN_EDITOR_TEMPLATE: &str = "# Please describe what you want to plan above. Be specific about\n\
     # WHAT is being built, not HOW. The planning agent decomposes the\n\
     # \"how\" into milestones.\n\
     #\n\
     # Example: \"Add per-tenant Postgres sharding to the billing service,\n\
     # including a directory shard for the tenant registry and the\n\
     # observability hooks for the BA-M9 promotion-gate metrics.\"\n\
     #\n\
     # An empty prompt aborts.\n\
     # Comment lines like this are stripped before submission.\n\
     #\n\
     # Output goes to:   {{INFERRED_OUTPUT_PATH}}\n\
     # Iteration mode:   {{ITERATION_MODE}}";

/// Fill `PLAN_EDITOR_TEMPLATE` placeholders with current modal state.
///
/// `output_preview` is the live inferred path (or the user's explicit
/// override). The iteration string is the picker's current selection.
pub fn format_plan_editor_template(output_preview: &str, iteration: &str) -> String {
    PLAN_EDITOR_TEMPLATE
        .replace("{{INFERRED_OUTPUT_PATH}}", output_preview)
        .replace("{{ITERATION_MODE}}", iteration)
}

/// Strip `#`-prefixed comment lines from a goal textarea before
/// submission. Mirrors the post-editor cleanup the CLI performs in
/// `process_plan_template`.
pub fn strip_template_comments(content: &str) -> String {
    content
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

/// Iteration mode picker value carried by the modal.
///
/// `Auto` is the default per
/// `specs/Public/Iterative-Planning.md` ("Flags") and
/// =Iterative-Planning-Decisions.md= D5. The =N= variant matches the
/// CLI's =--iteration=N= surface.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PlanIterationPicker {
    /// `--iteration=1`: single-pass; produce the draft only.
    Single,
    /// `--iteration=auto`: converge loop with the safety cap.
    #[default]
    Auto,
    /// `--iteration=N` for `N >= 2`.
    Fixed(u32),
}

impl PlanIterationPicker {
    /// Render this picker value as the string the REST contract expects
    /// in `iterativePlanning.iteration` (see `IterationMode` in
    /// `ah-rest-api-contract/src/types.rs`).
    pub fn as_request_value(&self) -> String {
        match self {
            Self::Single => "1".to_string(),
            Self::Auto => "auto".to_string(),
            Self::Fixed(n) => n.to_string(),
        }
    }

    /// Render this picker value as the user-visible label shown in the
    /// modal footer.
    pub fn as_display_label(&self) -> String {
        match self {
            Self::Single => "1 (single-pass)".to_string(),
            Self::Auto => "auto".to_string(),
            Self::Fixed(n) => format!("{n} iterations"),
        }
    }

    /// Cycle to the next picker option in the order `auto -> 1 ->
    /// 2 -> 3 -> 5 -> auto` (the CLI's documented "common" counts).
    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::Single,
            Self::Single => Self::Fixed(2),
            Self::Fixed(2) => Self::Fixed(3),
            Self::Fixed(3) => Self::Fixed(5),
            Self::Fixed(_) => Self::Auto,
        }
    }

    /// Cycle in the reverse direction of [`Self::next`].
    ///
    /// `Fixed(n)` values that are not on the canonical `2/3/5` ladder
    /// (e.g. set programmatically via configuration) fall back to
    /// `Auto` to keep the picker reachable.
    pub fn prev(self) -> Self {
        match self {
            Self::Auto => Self::Fixed(5),
            Self::Fixed(5) => Self::Fixed(3),
            Self::Fixed(3) => Self::Fixed(2),
            Self::Fixed(2) => Self::Single,
            Self::Single => Self::Auto,
            Self::Fixed(_) => Self::Auto,
        }
    }
}

/// Focus element within the Plan modal. Driven by Tab / Shift+Tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlanModalFocus {
    /// Multi-line goal textarea.
    #[default]
    Goal,
    /// Iteration-mode picker.
    Iteration,
    /// Submit button.
    Submit,
    /// Cancel button.
    Cancel,
}

impl PlanModalFocus {
    /// Move focus to the next element.
    pub fn next(self) -> Self {
        match self {
            Self::Goal => Self::Iteration,
            Self::Iteration => Self::Submit,
            Self::Submit => Self::Cancel,
            Self::Cancel => Self::Goal,
        }
    }

    /// Move focus to the previous element.
    pub fn prev(self) -> Self {
        match self {
            Self::Goal => Self::Cancel,
            Self::Iteration => Self::Goal,
            Self::Submit => Self::Iteration,
            Self::Cancel => Self::Submit,
        }
    }
}

/// View model for the dashboard's Plan modal.
///
/// All UI state lives here; the dashboard model holds an
/// `Option<PlanModalViewModel>` and renders it when present.
#[derive(Debug, Clone)]
pub struct PlanModalViewModel {
    /// Goal textarea contents (multi-line; includes the editor
    /// template's comment lines until the user removes them or until
    /// [`Self::submit_request`] runs them through
    /// [`strip_template_comments`]).
    pub goal: String,

    /// Cursor position in the goal textarea (byte offset within
    /// `goal`). Used by the view layer to place the textarea cursor.
    pub cursor_position: usize,

    /// Iteration-mode picker value.
    pub iteration: PlanIterationPicker,

    /// Safety cap for `auto` mode. Surfaced for the REST contract and
    /// not editable in the modal in this milestone (the default mirrors
    /// the CLI default).
    pub max_iterations: usize,

    /// Workspace-relative directory under which inferred output paths
    /// live (default: `specs/Public`).
    pub directory: PathBuf,

    /// Optional explicit override of the inferred output path. When
    /// `Some`, [`Self::output_preview`] returns it verbatim; when
    /// `None`, the preview is inferred from the (comment-stripped)
    /// goal.
    pub output_override: Option<PathBuf>,

    /// Workspace-relative paths to specs that should be surfaced to the
    /// outer agent as related reading. Currently set programmatically
    /// only (see Notes in module docs).
    pub related_specs: Vec<String>,

    /// Current focus within the modal.
    pub focus: PlanModalFocus,
}

impl Default for PlanModalViewModel {
    fn default() -> Self {
        Self::new()
    }
}

impl PlanModalViewModel {
    /// Build a fresh Plan modal with the editor template pre-filled
    /// into the goal textarea and `auto` iteration as the default.
    pub fn new() -> Self {
        let iteration = PlanIterationPicker::default();
        let template =
            format_plan_editor_template("<inferred from goal>", &iteration.as_request_value());
        Self {
            goal: template,
            cursor_position: 0,
            iteration,
            max_iterations: DEFAULT_MAX_ITERATIONS,
            directory: PathBuf::from(DEFAULT_OUTPUT_DIRECTORY),
            output_override: None,
            related_specs: Vec::new(),
            focus: PlanModalFocus::default(),
        }
    }

    /// Replace the goal textarea contents and reset the cursor to the
    /// end of the new content.
    pub fn set_goal(&mut self, goal: &str) {
        self.goal = goal.to_string();
        self.cursor_position = self.goal.len();
    }

    /// Cycle the iteration picker to the next value.
    pub fn iteration_next(&mut self) {
        self.iteration = self.iteration.next();
    }

    /// Cycle the iteration picker to the previous value.
    pub fn iteration_prev(&mut self) {
        self.iteration = self.iteration.prev();
    }

    /// Move focus to the next field.
    pub fn focus_next(&mut self) {
        self.focus = self.focus.next();
    }

    /// Move focus to the previous field.
    pub fn focus_prev(&mut self) {
        self.focus = self.focus.prev();
    }

    /// Return the live output-path preview rendered into the modal.
    ///
    /// When [`Self::output_override`] is set, returns it unchanged.
    /// Otherwise, infers a path from the comment-stripped goal under
    /// [`Self::directory`] using the same rule as the CLI surface.
    /// When the goal is empty after stripping, returns the literal
    /// placeholder `<inferred from goal>` so the user sees what the
    /// inference will do once they start typing.
    pub fn output_preview(&self) -> String {
        if let Some(p) = &self.output_override {
            return p.display().to_string();
        }
        let goal = strip_template_comments(&self.goal);
        if goal.is_empty() {
            return "<inferred from goal>".to_string();
        }
        infer_output_path(&goal, &self.directory).display().to_string()
    }

    /// True when the modal has enough content to submit (a non-empty
    /// goal after comment-stripping).
    pub fn is_submittable(&self) -> bool {
        !strip_template_comments(&self.goal).is_empty()
    }

    /// Build the REST request body the dashboard should POST to
    /// =/api/v1/tasks=, matching the CLI's shape.
    ///
    /// Returns `Err(message)` when the modal is not submittable (the
    /// caller should keep the modal open and surface the error). On
    /// success, returns the resolved plan whose
    /// [`ResolvedPlan::request_body`] is the JSON to send.
    ///
    /// The =outer_agent_template= argument is loaded by the caller
    /// from the embedded =ah-lib= bundle (or read off disk in tests);
    /// keeping the load out of this method preserves headless
    /// testability.
    pub fn submit_request(
        &self,
        outer_agent_template: &str,
        repo_root: &str,
    ) -> Result<ResolvedPlan, String> {
        let goal = strip_template_comments(&self.goal);
        if goal.is_empty() {
            return Err("Plan goal is empty".to_string());
        }

        let mut options = BTreeMap::new();
        options.insert("iteration".to_string(), self.iteration.as_request_value());
        options.insert(
            "max-iterations".to_string(),
            self.max_iterations.to_string(),
        );
        options.insert("output".to_string(), self.output_preview_for_request(&goal));
        options.insert(
            "directory".to_string(),
            self.directory.display().to_string(),
        );
        if !self.related_specs.is_empty() {
            options.insert("related-specs".to_string(), self.related_specs.join(","));
        }

        let block = PlanBlock { options, goal };
        Ok(resolve_plan(&block, outer_agent_template, repo_root))
    }

    /// Internal helper: return the resolved output path string used in
    /// the request body. Unlike [`Self::output_preview`], this never
    /// returns the `<inferred from goal>` placeholder — the caller has
    /// already validated that the goal is non-empty.
    fn output_preview_for_request(&self, stripped_goal: &str) -> String {
        if let Some(p) = &self.output_override {
            return p.display().to_string();
        }
        infer_output_path(stripped_goal, &self.directory).display().to_string()
    }
}

// ---------------------------------------------------------------------
// Output-path inference
// ---------------------------------------------------------------------
//
// Mirrors the rule documented in `specs/Public/Iterative-Planning.md`
// ("Output path") and implemented by `ah-cli::plan::infer_output_path`.
// Kept here so the TUI surface doesn't depend on ah-cli (avoiding a
// crate-graph cycle).

const INFER_VERB_PREFIXES: &[&str] = &["add", "implement", "introduce", "build", "plan", "design"];

const INFER_STOPWORDS: &[&str] = &[
    "a", "an", "the", "for", "of", "to", "with", "and", "or", "in", "on", "at", "by",
];

const INFER_MAX_LEN: usize = 60;
const INFER_MAX_WORDS: usize = 7;
const MILESTONES_SUFFIX: &str = ".milestones.org";

/// Infer the output milestone-file path from `goal` under `directory`.
///
/// Same rule as `ah-cli::plan::infer_output_path`. See module doc for
/// the spec reference.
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

fn kebab_stem_from_goal(goal: &str) -> String {
    let trimmed = goal.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    let mut tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if let Some(first) = tokens.first() {
        if INFER_VERB_PREFIXES.iter().any(|v| first.eq_ignore_ascii_case(v)) {
            tokens.remove(0);
        }
    }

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
    while stem.contains("--") {
        stem = stem.replace("--", "-");
    }
    let stem = stem.trim_matches('-').to_string();

    if stem.len() <= INFER_MAX_LEN {
        return stem;
    }
    let cutoff = match stem[..INFER_MAX_LEN].rfind('-') {
        Some(idx) if idx > 0 => idx,
        _ => INFER_MAX_LEN,
    };
    stem[..cutoff].trim_matches('-').to_string()
}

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
    }
    out.trim_matches('-').to_string()
}

// ---------------------------------------------------------------------
// Phase-event -> status text mapping (IP-M11 deliverable 6)
// ---------------------------------------------------------------------

/// Normalise a phase identifier coming off the orchestrator event
/// stream into the status text the TUI task-list row should display.
///
/// The orchestrator emits phase-transition events as documented in
/// IP-M6 (`Discovery`, `Draft`, `Review`, `Fix`, `FinalReview`,
/// `Report`). The TUI surfaces those names with light cosmetic
/// formatting so they read naturally as status text:
///
/// - `FinalReview` -> `"Final Review"` (split CamelCase boundary)
/// - `Review` with an iteration index renders as `"Review N"`
///   (the iteration index is passed in by the caller; see
///   `IP-M7` event payload for the source of `iteration`).
/// - Other phase names are returned with leading uppercase preserved.
///
/// Unknown phase strings fall through unchanged so future phase names
/// added by the orchestrator render reasonably out of the box.
pub fn phase_to_status_text(phase: &str, iteration: Option<u32>) -> String {
    let canonical = phase.trim();
    match canonical {
        "Discovery" => "Discovery".to_string(),
        "Draft" => "Draft".to_string(),
        "Review" => match iteration {
            Some(n) => format!("Review {n}"),
            None => "Review".to_string(),
        },
        "Fix" => match iteration {
            Some(n) => format!("Fix {n}"),
            None => "Fix".to_string(),
        },
        "FinalReview" => "Final Review".to_string(),
        "Report" => "Report".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The modal opens with the editor template pre-filled and the
    /// iteration picker defaulted to `auto`.
    #[test]
    fn plan_modal_new_pre_fills_editor_template_with_auto_iteration() {
        let vm = PlanModalViewModel::new();
        assert_eq!(vm.iteration, PlanIterationPicker::Auto);
        assert!(vm.goal.contains("Please describe what you want to plan"));
        assert!(vm.goal.contains("Iteration mode:   auto"));
        assert!(vm.goal.contains("Output goes to:   <inferred from goal>"));
        assert_eq!(vm.focus, PlanModalFocus::Goal);
        assert!(
            !vm.is_submittable(),
            "template-only goal is not submittable"
        );
    }

    /// The iteration picker cycles through auto -> 1 -> 2 -> 3 -> 5 ->
    /// auto in both directions and renders correctly as request values
    /// and display labels.
    #[test]
    fn plan_iteration_picker_cycles_in_both_directions() {
        let mut p = PlanIterationPicker::Auto;
        assert_eq!(p.as_request_value(), "auto");
        p = p.next();
        assert_eq!(p, PlanIterationPicker::Single);
        assert_eq!(p.as_request_value(), "1");
        p = p.next();
        assert_eq!(p, PlanIterationPicker::Fixed(2));
        p = p.next();
        assert_eq!(p, PlanIterationPicker::Fixed(3));
        p = p.next();
        assert_eq!(p, PlanIterationPicker::Fixed(5));
        p = p.next();
        assert_eq!(p, PlanIterationPicker::Auto);

        // Reverse
        p = p.prev();
        assert_eq!(p, PlanIterationPicker::Fixed(5));
        p = p.prev();
        assert_eq!(p, PlanIterationPicker::Fixed(3));
        p = p.prev();
        assert_eq!(p, PlanIterationPicker::Fixed(2));
        p = p.prev();
        assert_eq!(p, PlanIterationPicker::Single);
        p = p.prev();
        assert_eq!(p, PlanIterationPicker::Auto);

        assert_eq!(
            PlanIterationPicker::Fixed(3).as_display_label(),
            "3 iterations"
        );
        assert_eq!(
            PlanIterationPicker::Single.as_display_label(),
            "1 (single-pass)"
        );
    }

    /// Tab / Shift+Tab cycle focus across the modal's four fields.
    #[test]
    fn plan_modal_focus_cycles_forward_and_backward() {
        let mut f = PlanModalFocus::Goal;
        f = f.next();
        assert_eq!(f, PlanModalFocus::Iteration);
        f = f.next();
        assert_eq!(f, PlanModalFocus::Submit);
        f = f.next();
        assert_eq!(f, PlanModalFocus::Cancel);
        f = f.next();
        assert_eq!(f, PlanModalFocus::Goal);

        f = f.prev();
        assert_eq!(f, PlanModalFocus::Cancel);
        f = f.prev();
        assert_eq!(f, PlanModalFocus::Submit);
        f = f.prev();
        assert_eq!(f, PlanModalFocus::Iteration);
        f = f.prev();
        assert_eq!(f, PlanModalFocus::Goal);
    }

    /// The output preview updates as the goal text changes, mirroring
    /// the inference rule documented in
    /// `specs/Public/Iterative-Planning.md`.
    #[test]
    fn plan_modal_output_preview_updates_with_goal() {
        let mut vm = PlanModalViewModel::new();
        assert_eq!(vm.output_preview(), "<inferred from goal>");

        vm.set_goal("Add per-tenant Postgres sharding to billing");
        let preview = vm.output_preview();
        assert!(
            preview.ends_with(".milestones.org"),
            "preview should end with milestones suffix: {preview}"
        );
        assert!(
            preview.contains("per-tenant-postgres-sharding"),
            "preview should reflect inferred stem: {preview}"
        );
        assert!(
            preview.starts_with("specs/Public/"),
            "preview should live under default directory: {preview}"
        );

        // An explicit override beats inference.
        vm.output_override = Some(PathBuf::from("specs/Public/Custom.milestones.org"));
        assert_eq!(vm.output_preview(), "specs/Public/Custom.milestones.org");
    }

    /// Comment lines are stripped from the goal before submission.
    #[test]
    fn strip_template_comments_removes_hash_lines() {
        let raw = "# This is a comment\nReal goal text.\n# Another comment\nMore goal.";
        assert_eq!(strip_template_comments(raw), "Real goal text.\nMore goal.");
    }

    /// Phase names map to display-ready status text per IP-M6's phase
    /// list, including iteration indices for Review/Fix.
    #[test]
    fn phase_to_status_text_renders_known_phases() {
        assert_eq!(phase_to_status_text("Discovery", None), "Discovery");
        assert_eq!(phase_to_status_text("Draft", None), "Draft");
        assert_eq!(phase_to_status_text("Review", Some(2)), "Review 2");
        assert_eq!(phase_to_status_text("Review", None), "Review");
        assert_eq!(phase_to_status_text("Fix", Some(3)), "Fix 3");
        assert_eq!(phase_to_status_text("FinalReview", None), "Final Review");
        assert_eq!(phase_to_status_text("Report", None), "Report");
        // Unknown phases fall through unchanged.
        assert_eq!(phase_to_status_text("Custom", None), "Custom");
    }
}
