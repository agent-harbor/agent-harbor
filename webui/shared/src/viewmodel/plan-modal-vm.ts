/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plan Modal ViewModel (IP-M12)
 *
 * Powers the WebUI "Plan" affordance introduced by IP-M12 of the
 * iterative-planning campaign. Mirrors the Rust
 * `crates/ah-tui/src/view_model/plan_modal.rs` viewmodel so the WebUI,
 * the TUI, and the CLI produce byte-identical request bodies for the
 * same inputs (the contract is enforced by
 * `plan-modal-vm.test.ts::iterative_planning_bundle_matches_cli_shape`).
 *
 * Responsibilities:
 *   - hold the multi-line goal textarea state,
 *   - hold the iteration-mode picker (1 / auto / N),
 *   - derive a live output-path preview from the (comment-stripped) goal
 *     using the same kebab-case inference rule as the CLI surface,
 *   - hold the (currently optional) related-spec multi-select list,
 *   - build the `CreateTaskRequest`-shaped body the WebUI POSTs to
 *     `/api/v1/tasks` so the planning loop driver receives the same
 *     property bundle (`taskExecutor.iterativePlanning`) as the CLI.
 *
 * **Why a separate viewmodel?** The existing `DraftCardVM` powers the
 * generic Task Feed draft cards (single-line prompt, no iteration
 * mode, no output preview). Planning has a distinct surface — a
 * dedicated multi-line goal editor, iteration picker, and live output
 * inference — so a separate viewmodel keeps both surfaces simple and
 * lets the planning page have its own test surface for the
 * CLI/TUI/WebUI equivalence test.
 */

// =============================================================================
// Constants kept in lockstep with the Rust surface
// =============================================================================

/**
 * Default safety cap for the auto-iteration loop. Mirrors
 * `DEFAULT_MAX_ITERATIONS` in
 * `crates/ah-workflows/src/plan_resolver.rs`.
 */
export const DEFAULT_MAX_ITERATIONS = 5;

/**
 * Default directory under which inferred output paths live, mirroring
 * `DEFAULT_OUTPUT_DIRECTORY` in
 * `crates/ah-workflows/src/plan_resolver.rs`.
 */
export const DEFAULT_OUTPUT_DIRECTORY = 'specs/Public';

/** Sub-agent prompt paths surfaced into the `iterativePlanning` bundle. */
export const SUB_AGENT_PROMPT_DISCOVERY = 'ah-lib/workflows/iterative-planning/discovery.md';
export const SUB_AGENT_PROMPT_STRUCTURAL_REVIEW =
  'ah-lib/workflows/iterative-planning/structural-review.md';
export const SUB_AGENT_PROMPT_TECHNICAL_REVIEW =
  'ah-lib/workflows/iterative-planning/technical-review.md';

/** Path to the outer-agent prompt template, surfaced into the bundle. */
export const OUTER_AGENT_PROMPT_PATH = 'ah-lib/workflows/iterative-planning/outer-agent.md';

/**
 * Editor template prefixed into the goal textarea when the modal opens
 * with no initial content. Mirrors `PLAN_EDITOR_TEMPLATE` in
 * `crates/ah-tui/src/view_model/plan_modal.rs`; placeholders are filled
 * the same way (see `formatPlanEditorTemplate`).
 */
export const PLAN_EDITOR_TEMPLATE = [
  '# Please describe what you want to plan above. Be specific about',
  '# WHAT is being built, not HOW. The planning agent decomposes the',
  '# "how" into milestones.',
  '#',
  '# Example: "Add per-tenant Postgres sharding to the billing service,',
  '# including a directory shard for the tenant registry and the',
  '# observability hooks for the BA-M9 promotion-gate metrics."',
  '#',
  '# An empty prompt aborts.',
  '# Comment lines like this are stripped before submission.',
  '#',
  '# Output goes to:   {{INFERRED_OUTPUT_PATH}}',
  '# Iteration mode:   {{ITERATION_MODE}}',
].join('\n');

/**
 * Fill `PLAN_EDITOR_TEMPLATE` placeholders with current modal state.
 *
 * @param outputPreview - The live inferred path or the user's explicit
 *   override.
 * @param iteration - The picker's current selection.
 */
export function formatPlanEditorTemplate(outputPreview: string, iteration: string): string {
  return PLAN_EDITOR_TEMPLATE.replace('{{INFERRED_OUTPUT_PATH}}', outputPreview).replace(
    '{{ITERATION_MODE}}',
    iteration,
  );
}

/**
 * Strip `#`-prefixed comment lines from the goal textarea before
 * submission. Mirrors the post-editor cleanup the CLI performs in
 * `process_plan_template`.
 */
export function stripTemplateComments(content: string): string {
  return content
    .split(/\r?\n/)
    .filter(line => !line.trimStart().startsWith('#'))
    .join('\n')
    .trim();
}

// =============================================================================
// Iteration mode picker
// =============================================================================

/**
 * Iteration mode picker value carried by the modal. `Auto` is the
 * default per `specs/Public/Iterative-Planning.md`.
 */
export type PlanIteration = { kind: 'single' } | { kind: 'auto' } | { kind: 'fixed'; n: number };

export const PLAN_ITERATION_AUTO: PlanIteration = { kind: 'auto' };
export const PLAN_ITERATION_SINGLE: PlanIteration = { kind: 'single' };

/** Construct a `Fixed(n)` iteration value. */
export function planIterationFixed(n: number): PlanIteration {
  return { kind: 'fixed', n };
}

/**
 * Render the picker value as the string the REST contract expects in
 * `iterativePlanning.iteration` (see `IterationMode` in
 * `crates/ah-rest-api-contract/src/types.rs`).
 */
export function planIterationAsRequestValue(p: PlanIteration): string {
  switch (p.kind) {
    case 'single':
      return '1';
    case 'auto':
      return 'auto';
    case 'fixed':
      return p.n.toString();
  }
}

/** Render this picker value as the user-visible label shown in the modal. */
export function planIterationAsDisplayLabel(p: PlanIteration): string {
  switch (p.kind) {
    case 'single':
      return '1 (single-pass)';
    case 'auto':
      return 'auto';
    case 'fixed':
      return `${p.n} iterations`;
  }
}

/**
 * Cycle to the next picker option in the order
 * `auto → 1 → 2 → 3 → 5 → auto` (the CLI's documented common counts).
 */
export function planIterationNext(p: PlanIteration): PlanIteration {
  switch (p.kind) {
    case 'auto':
      return { kind: 'single' };
    case 'single':
      return { kind: 'fixed', n: 2 };
    case 'fixed':
      if (p.n === 2) return { kind: 'fixed', n: 3 };
      if (p.n === 3) return { kind: 'fixed', n: 5 };
      if (p.n === 5) return { kind: 'auto' };
      return { kind: 'auto' };
  }
}

/** Cycle in the reverse direction of `planIterationNext`. */
export function planIterationPrev(p: PlanIteration): PlanIteration {
  switch (p.kind) {
    case 'auto':
      return { kind: 'fixed', n: 5 };
    case 'fixed':
      if (p.n === 5) return { kind: 'fixed', n: 3 };
      if (p.n === 3) return { kind: 'fixed', n: 2 };
      if (p.n === 2) return { kind: 'single' };
      return { kind: 'auto' };
    case 'single':
      return { kind: 'auto' };
  }
}

/** Parse the canonical four picker options the picker UI exposes. */
export const PLAN_ITERATION_OPTIONS: readonly PlanIteration[] = [
  { kind: 'auto' },
  { kind: 'single' },
  { kind: 'fixed', n: 2 },
  { kind: 'fixed', n: 3 },
  { kind: 'fixed', n: 5 },
];

// =============================================================================
// Output-path inference (mirrors the Rust CLI / TUI surface)
// =============================================================================
//
// Same rule as `ah-cli::plan::infer_output_path` and
// `crates/ah-tui/src/view_model/plan_modal.rs::infer_output_path`.

const INFER_VERB_PREFIXES = ['add', 'implement', 'introduce', 'build', 'plan', 'design'];

const INFER_STOPWORDS = [
  'a',
  'an',
  'the',
  'for',
  'of',
  'to',
  'with',
  'and',
  'or',
  'in',
  'on',
  'at',
  'by',
];

const INFER_MAX_LEN = 60;
const INFER_MAX_WORDS = 7;
const MILESTONES_SUFFIX = '.milestones.org';

/** Infer the output milestone-file path from `goal` under `directory`. */
export function inferOutputPath(goal: string, directory: string): string {
  let stem = kebabStemFromGoal(goal);
  if (stem.length === 0) {
    stem = 'plan';
  }
  const filename = `${stem}${MILESTONES_SUFFIX}`;
  // Mimic Rust's PathBuf::join — no double-slash even if directory ends with `/`.
  const trimmedDir = directory.replace(/\/+$/, '');
  return trimmedDir.length === 0 ? filename : `${trimmedDir}/${filename}`;
}

function kebabStemFromGoal(goal: string): string {
  const trimmed = goal.trim();
  if (trimmed.length === 0) return '';

  let tokens = trimmed.split(/\s+/);
  const first = tokens[0];
  if (first !== undefined && INFER_VERB_PREFIXES.some(v => v === first.toLowerCase())) {
    tokens = tokens.slice(1);
  }

  const words: string[] = [];
  for (const token of tokens) {
    if (INFER_STOPWORDS.some(s => s === token.toLowerCase())) continue;
    const normalised = normaliseToken(token);
    if (normalised.length === 0) continue;
    words.push(normalised);
    if (words.length >= INFER_MAX_WORDS) break;
  }

  let stem = words.join('-');
  while (stem.includes('--')) {
    stem = stem.replace(/--/g, '-');
  }
  stem = stem.replace(/^-+|-+$/g, '');

  if (stem.length <= INFER_MAX_LEN) return stem;
  const cutoff = stem.slice(0, INFER_MAX_LEN).lastIndexOf('-');
  const truncatedAt = cutoff > 0 ? cutoff : INFER_MAX_LEN;
  return stem.slice(0, truncatedAt).replace(/^-+|-+$/g, '');
}

function normaliseToken(token: string): string {
  let out = '';
  let prevDash = false;
  for (const c of token) {
    if (/[a-zA-Z0-9]/.test(c)) {
      out += c.toLowerCase();
      prevDash = false;
    } else if ((c === '-' || c === '_' || /\s/.test(c)) && !prevDash && out.length > 0) {
      out += '-';
      prevDash = true;
    }
  }
  return out.replace(/^-+|-+$/g, '');
}

// =============================================================================
// Plan request bundle (CLI / TUI / WebUI shared shape)
// =============================================================================

/**
 * Inputs to `buildPlanCreateTaskRequest`. The fields mirror the
 * options carried by the `PlanModalViewModel` in the Rust TUI.
 */
export interface PlanRequestInputs {
  /** The user's goal text (already comment-stripped). */
  goal: string;
  /** Resolved output milestone-file path. */
  outputPath: string;
  /** Iteration mode picker as a request value: `"1"`, `"auto"`, or `"N"`. */
  iteration: string;
  /** Safety cap (only used in `auto` mode but always surfaced). */
  maxIterations: number;
  /** Whether to skip the final review pass. */
  noFinalReview?: boolean;
  /** Workspace-relative directory under which the output lives. */
  directory: string;
  /** Workspace-relative spec paths surfaced to the outer agent. */
  relatedSpecs: string[];
}

/**
 * Build the `iterativePlanning` property bundle the REST backend
 * consumes via `taskExecutor.iterativePlanning`. Mirrors the JSON shape
 * produced by `ah_workflows::plan_resolver::resolve_plan`.
 */
export function buildIterativePlanningBundle(inputs: PlanRequestInputs): Record<string, unknown> {
  return {
    goal: inputs.goal,
    outputPath: inputs.outputPath,
    iteration: inputs.iteration,
    maxIterations: inputs.maxIterations,
    noFinalReview: inputs.noFinalReview ?? false,
    outerAgentPrompt: OUTER_AGENT_PROMPT_PATH,
    subAgentPrompts: {
      discovery: SUB_AGENT_PROMPT_DISCOVERY,
      structuralReview: SUB_AGENT_PROMPT_STRUCTURAL_REVIEW,
      technicalReview: SUB_AGENT_PROMPT_TECHNICAL_REVIEW,
    },
    relatedSpecs: inputs.relatedSpecs,
    directory: inputs.directory,
  };
}

/**
 * Build the full `CreateTaskRequest`-shaped body the WebUI POSTs to
 * `/api/v1/tasks`. Type-erased to `Record<string, unknown>` because the
 * existing `CreateTaskRequest` interface in the rest-client package
 * does not yet describe the `iterativePlanning` extension (that
 * extension lives in the REST contract spec; updating the TS surface
 * across packages is tracked as a backend follow-up — see IP-M5
 * implementation notes).
 *
 * The body matches what the CLI's `ah plan` and the TUI's
 * `PlanModalViewModel::submit_request` emit, so an end-to-end client
 * round-trip test can compare bytes between the three surfaces.
 */
export function buildPlanCreateTaskRequest(
  inputs: PlanRequestInputs,
  outerAgentPrompt: string,
): Record<string, unknown> {
  return {
    prompt: outerAgentPrompt,
    taskExecutor: {
      engine: 'agent-harbor',
      mode: 'iterative-planning',
      iterativePlanning: buildIterativePlanningBundle(inputs),
    },
  };
}

// =============================================================================
// Plan modal viewmodel
// =============================================================================

/** Source of an item in the related-spec multi-select. */
export interface RelatedSpecItem {
  /** Workspace-relative path under the repository spec directory. */
  path: string;
  /** Short human label (e.g. the file's first H1). Optional. */
  label?: string;
}

/** External inputs to the `PlanModalVM` constructor. */
export interface PlanModalVMConfig {
  /** Current goal textarea contents. */
  goal: string;
  /** Current iteration picker value. */
  iteration: PlanIteration;
  /** Optional safety cap override; defaults to {@link DEFAULT_MAX_ITERATIONS}. */
  maxIterations?: number;
  /** Optional override of {@link DEFAULT_OUTPUT_DIRECTORY}. */
  directory?: string;
  /** When set, beats the inference and is returned verbatim by `outputPreview`. */
  outputOverride?: string;
  /** Workspace-relative spec paths the user has selected. */
  relatedSpecs?: string[];
  /** Available related specs to surface in the multi-select (may be empty). */
  availableRelatedSpecs?: RelatedSpecItem[];
  /** Whether to skip the final review pass (rare; off by default). */
  noFinalReview?: boolean;
  /** Whether a submission is in progress. */
  isSubmitting?: boolean;
}

/**
 * View model for the dashboard's Plan modal / page.
 *
 * Pure presentation logic — no DOM, SolidJS, or browser APIs.
 */
export class PlanModalVM {
  private config: PlanModalVMConfig;

  constructor(config: PlanModalVMConfig) {
    this.config = config;
  }

  /** Update the view model configuration in place. */
  update(updates: Partial<PlanModalVMConfig>): void {
    this.config = { ...this.config, ...updates };
  }

  // -- Raw getters --

  get goal(): string {
    return this.config.goal;
  }

  get iteration(): PlanIteration {
    return this.config.iteration;
  }

  get maxIterations(): number {
    return this.config.maxIterations ?? DEFAULT_MAX_ITERATIONS;
  }

  get directory(): string {
    return this.config.directory ?? DEFAULT_OUTPUT_DIRECTORY;
  }

  get outputOverride(): string | undefined {
    return this.config.outputOverride;
  }

  get relatedSpecs(): string[] {
    return this.config.relatedSpecs ?? [];
  }

  get availableRelatedSpecs(): RelatedSpecItem[] {
    return this.config.availableRelatedSpecs ?? [];
  }

  get noFinalReview(): boolean {
    return this.config.noFinalReview ?? false;
  }

  get isSubmitting(): boolean {
    return this.config.isSubmitting ?? false;
  }

  // -- Derived --

  /** Goal with comment lines stripped. */
  get strippedGoal(): string {
    return stripTemplateComments(this.config.goal);
  }

  /**
   * Live output-path preview. Returns the override unchanged when set;
   * otherwise infers from the comment-stripped goal under
   * `directory`. When the goal is empty after stripping, returns the
   * placeholder `<inferred from goal>` so the user sees what the
   * inference will do.
   */
  get outputPreview(): string {
    if (this.config.outputOverride !== undefined) {
      return this.config.outputOverride;
    }
    const goal = this.strippedGoal;
    if (goal.length === 0) return '<inferred from goal>';
    return inferOutputPath(goal, this.directory);
  }

  /**
   * Resolved output path that goes into the request body. Unlike
   * {@link outputPreview}, never returns the `<inferred from goal>`
   * placeholder — callers are expected to have verified
   * {@link isSubmittable} first.
   */
  get resolvedOutputPath(): string {
    if (this.config.outputOverride !== undefined) {
      return this.config.outputOverride;
    }
    return inferOutputPath(this.strippedGoal, this.directory);
  }

  /** Iteration picker as the user-visible label. */
  get iterationLabel(): string {
    return planIterationAsDisplayLabel(this.iteration);
  }

  /** Iteration picker as the request value (`"1"`, `"auto"`, or `"N"`). */
  get iterationRequestValue(): string {
    return planIterationAsRequestValue(this.iteration);
  }

  /** True when the modal has enough content to submit. */
  get isSubmittable(): boolean {
    return !this.isSubmitting && this.strippedGoal.length > 0;
  }

  /** Validation messages to surface when the user attempts to submit. */
  get validationErrors(): string[] {
    const errors: string[] = [];
    if (this.strippedGoal.length === 0) {
      errors.push('Goal is required');
    }
    return errors;
  }

  /** Display label for the submit button. */
  get submitButtonText(): string {
    return this.isSubmitting ? 'Creating...' : 'Plan';
  }

  // -- Cycling helpers (used by keyboard shortcuts in the page) --

  iterationNext(): void {
    this.config.iteration = planIterationNext(this.config.iteration);
  }

  iterationPrev(): void {
    this.config.iteration = planIterationPrev(this.config.iteration);
  }

  /** Toggle a related-spec path in the selected list. */
  toggleRelatedSpec(path: string): void {
    const current = this.relatedSpecs;
    const idx = current.indexOf(path);
    this.config.relatedSpecs =
      idx >= 0 ? [...current.slice(0, idx), ...current.slice(idx + 1)] : [...current, path];
  }

  // -- Submission --

  /**
   * Build the `CreateTaskRequest`-shaped body to POST. Throws when the
   * modal is not submittable; callers should check {@link isSubmittable}
   * first.
   *
   * `outerAgentPrompt` is supplied by the caller — typically loaded
   * from the embedded ah-lib bundle or, in WebUI integration tests, a
   * placeholder string. Passing it in keeps this method headlessly
   * testable.
   */
  buildRequestBody(outerAgentPrompt: string): Record<string, unknown> {
    if (this.strippedGoal.length === 0) {
      throw new Error('Plan goal is empty');
    }
    return buildPlanCreateTaskRequest(
      {
        goal: this.strippedGoal,
        outputPath: this.resolvedOutputPath,
        iteration: this.iterationRequestValue,
        maxIterations: this.maxIterations,
        noFinalReview: this.noFinalReview,
        directory: this.directory,
        relatedSpecs: this.relatedSpecs,
      },
      outerAgentPrompt,
    );
  }
}

// =============================================================================
// Phase-event rendering (IP-M6 / IP-M7 — used by the task detail view)
// =============================================================================

/**
 * Canonical phase names emitted by the planning loop driver. Order
 * matches the `Discovery → Draft → Review → Fix → FinalReview →
 * Report` sequence documented in `specs/Public/Iterative-Planning-
 * Pattern.md`.
 */
export type PlanPhaseName = 'Discovery' | 'Draft' | 'Review' | 'Fix' | 'FinalReview' | 'Report';

/** Order of phases for the timeline view. */
export const PLAN_PHASE_ORDER: readonly PlanPhaseName[] = [
  'Discovery',
  'Draft',
  'Review',
  'Fix',
  'FinalReview',
  'Report',
];

/**
 * Map a phase identifier coming off the orchestrator event stream into
 * the human-friendly status text the task detail page should display.
 *
 * Mirrors `phase_to_status_text` in
 * `crates/ah-tui/src/view_model/plan_modal.rs` (a TUI/WebUI shared
 * mapping). Unknown phases fall through unchanged so future phases
 * added by the orchestrator render reasonably out of the box.
 */
export function phaseToStatusText(phase: string, iteration?: number): string {
  const canonical = phase.trim();
  switch (canonical) {
    case 'Discovery':
      return 'Discovery';
    case 'Draft':
      return 'Draft';
    case 'Review':
      return iteration !== undefined ? `Review ${iteration}` : 'Review';
    case 'Fix':
      return iteration !== undefined ? `Fix ${iteration}` : 'Fix';
    case 'FinalReview':
      return 'Final Review';
    case 'Report':
      return 'Report';
    default:
      return canonical;
  }
}

/** Status of a phase in the rendered phase timeline. */
export type PlanPhaseStatus = 'pending' | 'active' | 'done';

/** A row in the rendered phase timeline. */
export interface PlanPhaseRow {
  phase: PlanPhaseName;
  /** Display-ready status text (with optional iteration index). */
  label: string;
  /** Where this phase is in the timeline. */
  status: PlanPhaseStatus;
  /** Optional iteration index for `Review` / `Fix` rows. */
  iteration?: number;
}

/**
 * Build a phase-timeline view by folding a chronological stream of
 * phase events into a list of rows. The most recent event determines
 * which phase is active; earlier phases are marked `done`, later
 * phases `pending`.
 *
 * Each `Review N` / `Fix N` pair is collapsed to a single row labelled
 * `Review N` / `Fix N`. Unknown phases are passed through verbatim and
 * placed at the end of the list (after the canonical phases) so they
 * remain visible even when the orchestrator adds new phases.
 */
export interface PlanPhaseEvent {
  /** Phase name as emitted by the orchestrator. */
  phase: string;
  /** Iteration index for `Review` / `Fix` (1-based). Optional. */
  iteration?: number;
  /** When the event was emitted (used only for ordering). */
  ts?: number | string | undefined;
}

export function buildPhaseTimeline(events: PlanPhaseEvent[]): PlanPhaseRow[] {
  // Stable sort by ts (numeric or ISO string). Events without ts keep
  // their insertion order, so the caller can pre-sort if they want.
  const ordered = [...events].sort((a, b) => compareTs(a.ts, b.ts));
  const lastEvent = ordered[ordered.length - 1];

  // Track for each canonical (or iteration-indexed) row whether the
  // orchestrator has visited it at any point in the stream.
  const visitedRows = new Set<string>();
  for (const ev of ordered) {
    visitedRows.add(rowKey(ev.phase, ev.iteration));
  }

  // The "active" row is the one matching the most recent event.
  const activeKey =
    lastEvent !== undefined ? rowKey(lastEvent.phase, lastEvent.iteration) : undefined;

  const rows: PlanPhaseRow[] = [];
  for (const phase of PLAN_PHASE_ORDER) {
    if (phase === 'Review' || phase === 'Fix') {
      const seenIters = collectIterations(ordered, phase);
      if (seenIters.length === 0) {
        rows.push({
          phase,
          label: phaseToStatusText(phase),
          status: 'pending',
        });
        continue;
      }
      for (const it of seenIters) {
        const key = rowKey(phase, it);
        rows.push({
          phase,
          iteration: it,
          label: phaseToStatusText(phase, it),
          status: classifyRow(key, activeKey, visitedRows),
        });
      }
      continue;
    }

    const key = rowKey(phase, undefined);
    rows.push({
      phase,
      label: phaseToStatusText(phase),
      status: classifyRow(key, activeKey, visitedRows),
    });
  }

  // Append any unknown (non-canonical) phases at the end so future
  // orchestrator phases still render.
  for (const ev of ordered) {
    const isCanonical = (PLAN_PHASE_ORDER as readonly string[]).includes(ev.phase);
    if (isCanonical) continue;
    const key = rowKey(ev.phase, ev.iteration);
    rows.push({
      phase: ev.phase as PlanPhaseName,
      label: phaseToStatusText(ev.phase, ev.iteration),
      status: key === activeKey ? 'active' : 'done',
    });
  }

  return rows;
}

function rowKey(phase: string, iteration: number | undefined): string {
  if (phase === 'Review' || phase === 'Fix') {
    return `${phase}:${iteration ?? 0}`;
  }
  return phase;
}

function compareTs(a: number | string | undefined, b: number | string | undefined): number {
  if (a === undefined && b === undefined) return 0;
  if (a === undefined) return -1;
  if (b === undefined) return 1;
  const an = typeof a === 'number' ? a : Date.parse(a);
  const bn = typeof b === 'number' ? b : Date.parse(b);
  return an - bn;
}

function collectIterations(events: PlanPhaseEvent[], phase: PlanPhaseName): number[] {
  const set = new Set<number>();
  for (const ev of events) {
    if (ev.phase === phase && ev.iteration !== undefined) {
      set.add(ev.iteration);
    }
  }
  return [...set].sort((a, b) => a - b);
}

/**
 * Classify a single row's status. A row is `active` when its key
 * matches the latest event, `done` when the orchestrator has visited
 * it at some prior point, and `pending` otherwise.
 *
 * We rely on the visited-set rather than canonical phase indices
 * because the orchestrator alternates `Review N` / `Fix N` across
 * iterations, and a strict canonical-index comparison would
 * incorrectly mark earlier `Fix` rows as `pending` after a later
 * `Review` event with a higher iteration index.
 */
function classifyRow(
  key: string,
  activeKey: string | undefined,
  visitedRows: Set<string>,
): PlanPhaseStatus {
  if (activeKey === undefined) return 'pending';
  if (key === activeKey) return 'active';
  if (visitedRows.has(key)) return 'done';
  return 'pending';
}
