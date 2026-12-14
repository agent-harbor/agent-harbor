/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plan Modal ViewModel (IP-M12)
 *
 * Powers the WebUI "Plan" affordance. Mirrors the Rust
 * `crates/ah-tui/src/view_model/plan_modal.rs` viewmodel so the WebUI,
 * the TUI, and the CLI surfaces all kick off equivalent planning tasks.
 *
 * Architecturally the iterative-planning feature is a *prompt generator*
 * driving a single agent invocation. The WebUI does not assemble the
 * outer-agent prompt itself; instead it submits a standard
 * `CreateTaskRequest` whose `prompt` field is a `/plan iterations=<v>`
 * workflow directive followed by the goal text. The daemon resolves the
 * directive on the server side (via the shared
 * `crates/ah-workflows/src/plan_resolver.rs` helper) so the WebUI, TUI,
 * and CLI all share one substitution path.
 *
 * Responsibilities:
 *   - hold the multi-line goal textarea state,
 *   - hold the iteration picker (1 / auto / N),
 *   - derive a live output-path preview from the (comment-stripped) goal
 *     using the same kebab-case inference rule as the CLI surface,
 *   - hold the (currently optional) related-spec multi-select list,
 *   - build the `CreateTaskRequest`-shaped body the WebUI POSTs to
 *     `/api/v1/tasks`.
 */

import { format, t, tn } from '../l10n';

// =============================================================================
// Constants kept in lockstep with the Rust surface
// =============================================================================

/**
 * Default directory under which inferred output paths live, mirroring
 * `DEFAULT_OUTPUT_DIRECTORY` in
 * `crates/ah-workflows/src/plan_resolver.rs`.
 */
export const DEFAULT_OUTPUT_DIRECTORY = 'milestones';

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
  '# Iterations:       {{ITERATIONS}}',
].join('\n');

/**
 * `PLAN_EDITOR_TEMPLATE` in the current locale with its placeholders filled
 * from the modal state. In English the result is the template with
 * `{{INFERRED_OUTPUT_PATH}}` and `{{ITERATIONS}}` replaced. Each paragraph is
 * one message, written with its `# ` comment prefixes so the lines stay
 * comment lines (stripped by {@link stripTemplateComments}) in every locale.
 */
export function formatPlanEditorTemplate(outputPreview: string, iteration: string): string {
  const outputPath = outputPreview;
  const iterations = iteration;
  return [
    format(
      t({
        comment:
          'Comment lines of the planning editor: keep every line starting with "# " (they are stripped before submission). WHAT/HOW are emphasized.',
      })`# Please describe what you want to plan above. Be specific about
# WHAT is being built, not HOW. The planning agent decomposes the
# "how" into milestones.`,
    ),
    format(
      t({
        comment:
          'Comment lines of the planning editor: keep every line starting with "# ". An example planning goal.',
      })`# Example: "Add per-tenant Postgres sharding to the billing service,
# including a directory shard for the tenant registry and the
# observability hooks for the BA-M9 promotion-gate metrics."`,
    ),
    format(
      t({
        comment: 'Comment lines of the planning editor: keep every line starting with "# ".',
      })`# An empty prompt aborts.
# Comment lines like this are stripped before submission.`,
    ),
    format(
      t({
        comment:
          'Comment lines of the planning editor: keep every line starting with "# "; the values are aligned. outputPath: the milestone file path the plan is written to; iterations: the iteration setting (auto, 1, 2…)',
      })`# Output goes to:   ${outputPath}
# Iterations:       ${iterations}`,
    ),
  ].join('\n#\n');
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
// Iteration picker
// =============================================================================

export type PlanIteration = { kind: 'single' } | { kind: 'auto' } | { kind: 'fixed'; n: number };

export const PLAN_ITERATION_AUTO: PlanIteration = { kind: 'auto' };
export const PLAN_ITERATION_SINGLE: PlanIteration = { kind: 'single' };

export function planIterationFixed(n: number): PlanIteration {
  return { kind: 'fixed', n };
}

/**
 * Render the picker value as the string used in the `/plan iterations=<v>`
 * workflow directive (consumed server-side by `plan_resolver`).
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
      return format(t({ ctx: 'planning iterations' })`1 (single-pass)`);
    case 'auto':
      return format(t({ ctx: 'planning iterations' })`auto`);
    case 'fixed': {
      const n = p.n;
      return format(
        tn(
          '{$n} iteration',
          '{$n} iterations',
          { n },
          { comment: 'n: number of planning iterations' },
        ),
      );
    }
  }
}

/**
 * Cycle to the next picker option in the order
 * `auto → 1 → 2 → 3 → 5 → auto`.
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
// Plan request body builder (CLI / TUI / WebUI shared shape)
// =============================================================================

/** Inputs to `buildPlanCreateTaskRequest`. */
export interface PlanRequestInputs {
  /** The user's goal text (already comment-stripped). */
  goal: string;
  /** Resolved output milestone-file path. */
  outputPath: string;
  /** Iteration picker as a request value: `"1"`, `"auto"`, or `"N"`. */
  iteration: string;
  /** Workspace-relative directory under which the output lives. */
  directory: string;
  /** Workspace-relative spec paths surfaced to the outer agent. */
  relatedSpecs: string[];
}

/**
 * Build the `/plan iterations=<v>` workflow directive that becomes the
 * task description. The daemon's plan resolver substitutes this into
 * the outer-agent prompt template (server side), keeping the WebUI,
 * TUI, and CLI surfaces consistent without each one having to load the
 * template.
 */
export function buildPlanDirective(inputs: PlanRequestInputs): string {
  const directiveOptions: string[] = [`iterations=${inputs.iteration}`];
  directiveOptions.push(`output=${inputs.outputPath}`);
  directiveOptions.push(`directory=${inputs.directory}`);
  if (inputs.relatedSpecs.length > 0) {
    directiveOptions.push(`related-specs=${inputs.relatedSpecs.join(',')}`);
  }
  return `/plan ${directiveOptions.join(' ')}\n${inputs.goal}`;
}

/**
 * Build the full `CreateTaskRequest`-shaped body the WebUI POSTs to
 * `/api/v1/tasks`. The body is a standard task-creation request whose
 * description (`prompt` field) is the `/plan iterations=<v>` directive.
 * The daemon resolves the directive server-side via the shared
 * `plan_resolver` helper.
 */
export function buildPlanCreateTaskRequest(inputs: PlanRequestInputs): Record<string, unknown> {
  return {
    prompt: buildPlanDirective(inputs),
    taskExecutor: {
      engine: 'agent-harbor',
    },
  };
}

// =============================================================================
// Plan modal viewmodel
// =============================================================================

/**
 * The output-path preview shown before the goal names anything to infer a
 * path from: `<inferred from goal>`.
 */
export function inferredFromGoalPlaceholder(): string {
  return format(
    t({ comment: 'Shown in place of a file path until the goal is written' })`<inferred from goal>`,
  );
}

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
  /** Optional override of {@link DEFAULT_OUTPUT_DIRECTORY}. */
  directory?: string;
  /** When set, beats the inference and is returned verbatim by `outputPreview`. */
  outputOverride?: string;
  /** Workspace-relative spec paths the user has selected. */
  relatedSpecs?: string[];
  /** Available related specs to surface in the multi-select (may be empty). */
  availableRelatedSpecs?: RelatedSpecItem[];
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
   * otherwise infers from the comment-stripped goal under `directory`.
   * When the goal is empty after stripping, returns the placeholder
   * `<inferred from goal>` so the user sees what the inference will do.
   */
  get outputPreview(): string {
    if (this.config.outputOverride !== undefined) {
      return this.config.outputOverride;
    }
    const goal = this.strippedGoal;
    if (goal.length === 0) return inferredFromGoalPlaceholder();
    return inferOutputPath(goal, this.directory);
  }

  /** Resolved output path that goes into the request body. */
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
      errors.push(format(t`Goal is required`));
    }
    return errors;
  }

  /** Display label for the submit button. */
  get submitButtonText(): string {
    return this.isSubmitting
      ? format(t`Creating...`)
      : format(t({ ctx: 'button: start planning' })`Plan`);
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
   */
  buildRequestBody(): Record<string, unknown> {
    if (this.strippedGoal.length === 0) {
      throw new Error('Plan goal is empty');
    }
    return buildPlanCreateTaskRequest({
      goal: this.strippedGoal,
      outputPath: this.resolvedOutputPath,
      iteration: this.iterationRequestValue,
      directory: this.directory,
      relatedSpecs: this.relatedSpecs,
    });
  }
}

// =============================================================================
// Phase-event rendering (used by the task detail view)
// =============================================================================

/**
 * Canonical phase names emitted by the planning agent as part of its
 * streamed output. Order matches the `Discovery → Draft → Review → Fix
 * → FinalReview → Report` sequence documented in
 * `specs/Iterative-Planning.md`.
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
 * Map a phase identifier coming off the agent's streamed output into the
 * human-friendly status text the task detail page should display.
 *
 * Mirrors `phase_to_status_text` in
 * `crates/ah-tui/src/view_model/plan_modal.rs` (a TUI/WebUI shared
 * mapping). Unknown phases fall through unchanged so future phases
 * added by the agent render reasonably out of the box.
 */
export function phaseToStatusText(phase: string, iteration?: number): string {
  const canonical = phase.trim();
  switch (canonical) {
    case 'Discovery':
      return format(t({ ctx: 'plan phase' })`Discovery`);
    case 'Draft':
      return format(t({ ctx: 'plan phase' })`Draft`);
    case 'Review':
      return iteration !== undefined
        ? format(
            t({
              ctx: 'plan phase',
              comment: 'iteration: the review round, 1-based',
            })`Review ${iteration}`,
          )
        : format(t({ ctx: 'plan phase' })`Review`);
    case 'Fix':
      return iteration !== undefined
        ? format(
            t({
              ctx: 'plan phase',
              comment: 'iteration: the fix round, 1-based',
            })`Fix ${iteration}`,
          )
        : format(t({ ctx: 'plan phase' })`Fix`);
    case 'FinalReview':
      return format(t({ ctx: 'plan phase' })`Final Review`);
    case 'Report':
      return format(t({ ctx: 'plan phase' })`Report`);
    default:
      // A phase this surface does not know is the agent's own word.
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
 * A phase event consumed by `buildPhaseTimeline`. The agent emits these
 * as part of its streamed output (typically by writing a recognised
 * line such as `[phase] Review 2`); the WebUI's event router parses
 * them out of the generic task event stream and feeds them here.
 */
export interface PlanPhaseEvent {
  /** Phase name as emitted by the agent. */
  phase: string;
  /** Iteration index for `Review` / `Fix` (1-based). Optional. */
  iteration?: number;
  /** When the event was emitted (used only for ordering). */
  ts?: number | string | undefined;
}

/**
 * Build a phase-timeline view by folding a chronological stream of
 * phase events into a list of rows. The most recent event determines
 * which phase is active; earlier phases are marked `done`, later
 * phases `pending`.
 */
export function buildPhaseTimeline(events: PlanPhaseEvent[]): PlanPhaseRow[] {
  const ordered = [...events].sort((a, b) => compareTs(a.ts, b.ts));
  const lastEvent = ordered[ordered.length - 1];

  const visitedRows = new Set<string>();
  for (const ev of ordered) {
    visitedRows.add(rowKey(ev.phase, ev.iteration));
  }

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
  // agent phases still render.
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
