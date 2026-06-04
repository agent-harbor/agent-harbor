/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sub-agent dispatch primitives + finding aggregation for the iterative-
 * planning execution mode (IP-M7).
 *
 * The orchestrator dispatches the structural and technical reviewers in
 * parallel within a single review iteration. The helpers in this module:
 *
 *   1. Await both reviewer completions concurrently, given either two
 *      already-running sub-session promises or two sub-session ids paired
 *      with a result-fetcher.
 *   2. Aggregate the two reports into a single typed
 *      {@link IterationFindings} record carrying a derived
 *      {@link IterationVerdict}:
 *        - a single `BLOCKER` or `INVALIDATES_MILESTONE` finding in either
 *          report → verdict = `blocker`
 *        - any `REQUIRED FIX` or `FACTUAL ERROR` finding (and no blockers)
 *          → verdict = `needs-fix`
 *        - both reports `CLEAN` (no findings) → verdict = `clean`
 *   3. Emit per-iteration events on the task event stream:
 *        - `review.iteration.started` — when the parallel dispatch begins
 *        - `review.findings.received` — once per reviewer report
 *        - `review.iteration.completed` — with the aggregated verdict
 *
 * IP-M8 consumes the verdict to decide whether to fix-and-iterate, stop
 * cleanly, or terminate on a blocker.
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M7
 * @see ah-lib/workflows/iterative-planning/structural-review.md - output format
 * @see ah-lib/workflows/iterative-planning/technical-review.md - output format
 */

import type { IterativePlanningEvent, IterativePlanningSubAgentRole } from './types.js';
import type { IterativePlanningEventSink } from './dispatcher.js';
import type { RejectedFinding } from './verify.js';

// =============================================================================
// Finding + report types
// =============================================================================

/**
 * Kind of an individual reviewer finding.
 *
 * The two reviewers produce different finding-kind enums per their template
 * specs:
 *
 *   - Structural reviewer (`structural-review.md`): `BLOCKER`, `REQUIRED_FIX`.
 *   - Technical reviewer (`technical-review.md`):
 *     `INVALIDATES_MILESTONE`, `FACTUAL_ERROR`, `UNVERIFIED_CLAIM`,
 *     `MISSING_DEPENDENCY`.
 *
 * The aggregator merges them into a single union so it can apply the
 * uniform verdict-derivation rule. `CLEAN` is the no-finding case (the
 * reviewer's verdict line says "CLEAN" with an empty findings list).
 */
export type FindingKind =
  | 'CLEAN'
  | 'REQUIRED_FIX'
  | 'BLOCKER'
  | 'FACTUAL_ERROR'
  | 'INVALIDATES_MILESTONE'
  | 'UNVERIFIED_CLAIM'
  | 'MISSING_DEPENDENCY';

/**
 * An individual finding emitted by a reviewer.
 *
 * The shape is intentionally minimal — the aggregator only needs `kind`
 * for verdict derivation. The location/quote/citation fields are passed
 * through verbatim from the reviewer so IP-M8 can compute the finding's
 * stable identity (line+rule pair for structural; milestone+claim+truth
 * triple for technical) and IP-M9 can apply the proposed fix.
 */
export interface Finding {
  kind: FindingKind;
  /** Line number(s) in the milestone file the finding cites. */
  line?: number;
  /** Quoted offending content from the milestone file. */
  quote?: string;
  /**
   * For structural findings: the spec rule the violation cites.
   * For technical findings: the ground-truth citation (file:line or
   * file:symbol) the reviewer used to ground its claim.
   */
  citation?: string;
  /** Human-readable message: what the reviewer said. */
  message?: string;
  /** Proposed fix the reviewer suggested. */
  proposedFix?: string;
}

/**
 * Status reported by an individual reviewer.
 *
 * Mirrors the "Verdict" section in `structural-review.md` and
 * `technical-review.md`:
 *
 *   - `CLEAN` — no findings of either severity.
 *   - `NEEDS_FIX` — at least one `REQUIRED_FIX` or `FACTUAL_ERROR`, no
 *     blockers. (Either reviewer emits this when it has actionable
 *     findings that do not invalidate the milestone shape.)
 *   - `BLOCKER` — structural reviewer found a hard-rule violation.
 *   - `INVALIDATES_MILESTONE` — technical reviewer found a claim so wrong
 *     that the milestone built on it cannot be executed.
 */
export type ReviewerStatus = 'CLEAN' | 'NEEDS_FIX' | 'BLOCKER' | 'INVALIDATES_MILESTONE';

/**
 * One reviewer's report for a single iteration.
 *
 * The driver does not parse the reviewer's free-form markdown output — the
 * orchestrator (or its glue code) supplies a structured `ReviewerReport`
 * after extracting the findings. This keeps the aggregator purely
 * concerned with verdict derivation and event emission, and lets the
 * parser evolve independently of the dispatch layer.
 */
export interface ReviewerReport {
  /** Which reviewer produced this report. */
  role: Extract<IterativePlanningSubAgentRole, 'structural-review' | 'technical-review'>;
  /** Sub-session id that produced the report. */
  sessionId: string;
  /** The reviewer's overall verdict from its "Verdict" section. */
  status: ReviewerStatus;
  /** Parsed list of individual findings. May be empty when `status` is `CLEAN`. */
  findings: Finding[];
}

/**
 * Aggregated verdict for a review iteration.
 *
 * Derived from both reviewer reports per the IP-M7 aggregation rule
 * (see {@link deriveVerdict}). IP-M8 consumes this to drive the loop:
 *
 *   - `clean` — both reviewers clean; stop the loop on this iteration.
 *   - `needs-fix` — at least one actionable finding, no blockers; apply
 *     fixes and run another iteration.
 *   - `blocker` — at least one hard-stop finding; surface the contested
 *     decision and exit.
 */
export type IterationVerdict = 'clean' | 'needs-fix' | 'blocker';

/**
 * Aggregated record returned by {@link awaitIterationFindings}.
 *
 * Carries both reviewer reports plus the derived verdict. The orchestrator
 * uses this as the canonical iteration record — it goes into the task's
 * event stream (via `review.iteration.completed`) and feeds the IP-M8 stop
 * condition logic.
 */
export interface IterationFindings {
  /** 1-based iteration number. Matches the `iteration` field on phase events. */
  iteration: number;
  /** Structural reviewer's report for this iteration. */
  structuralReport: ReviewerReport;
  /** Technical reviewer's report for this iteration. */
  technicalReport: ReviewerReport;
  /** Aggregated verdict derived per the IP-M7 rule. */
  verdict: IterationVerdict;
  /**
   * Findings the orchestrator decided NOT to apply because ground-truth
   * verification disagreed with the reviewer's claim. Added by IP-M9 to
   * carry the trust-but-verify audit trail forward into the iteration
   * log. Empty when no findings were rejected (or before the orchestrator
   * has run verification on this iteration's reports).
   *
   * @see ./verify.ts - {@link RejectedFinding}
   */
  rejectedFindings?: RejectedFinding[];
}

// =============================================================================
// Per-iteration events
// =============================================================================

/**
 * Emitted by {@link awaitIterationFindings} when the parallel dispatch
 * begins (i.e. both reviewer sub-sessions have been issued and the helper
 * is now waiting for their results).
 */
export interface ReviewIterationStartedEvent {
  type: 'review.iteration.started';
  taskId: string;
  iteration: number;
  /**
   * Sub-session ids the helper is awaiting. Two entries, ordered
   * `[structural, technical]`.
   */
  sessionIds: [string, string];
  timestamp: Date;
}

/**
 * Emitted once per reviewer when its report comes back.
 */
export interface ReviewFindingsReceivedEvent {
  type: 'review.findings.received';
  taskId: string;
  iteration: number;
  role: ReviewerReport['role'];
  sessionId: string;
  status: ReviewerStatus;
  /** Number of findings in the report. Zero when `status` is `CLEAN`. */
  findingCount: number;
  timestamp: Date;
}

/**
 * Emitted when both reviewer reports are in and the aggregator has
 * computed the iteration's verdict.
 */
export interface ReviewIterationCompletedEvent {
  type: 'review.iteration.completed';
  taskId: string;
  iteration: number;
  verdict: IterationVerdict;
  /** Number of findings across both reports. */
  totalFindings: number;
  timestamp: Date;
}

/** Union of the per-iteration event types added in IP-M7. */
export type IterativePlanningReviewIterationEvent =
  | ReviewIterationStartedEvent
  | ReviewFindingsReceivedEvent
  | ReviewIterationCompletedEvent;

// =============================================================================
// Verdict derivation
// =============================================================================

/**
 * Returns true if a finding (or a reviewer status) is a blocker per the
 * IP-M7 aggregation rule.
 */
function isBlocker(kind: FindingKind | ReviewerStatus): boolean {
  return kind === 'BLOCKER' || kind === 'INVALIDATES_MILESTONE';
}

/**
 * Returns true if a finding kind counts as `needs-fix` per the IP-M7 rule
 * (i.e. it's actionable but not a hard stop).
 */
function isNeedsFix(kind: FindingKind): boolean {
  return kind === 'REQUIRED_FIX' || kind === 'FACTUAL_ERROR';
}

/**
 * Derive the iteration verdict from two reviewer reports.
 *
 * Rule (per IP-M7 verification tests
 * `test_finding_aggregation_clean_when_both_clean`,
 * `test_finding_aggregation_blocker_dominates`,
 * `test_finding_aggregation_needs_fix_otherwise`):
 *
 *   - A single `BLOCKER` or `INVALIDATES_MILESTONE` in either report
 *     → `blocker`.
 *   - Otherwise any `REQUIRED FIX` or `FACTUAL ERROR` → `needs-fix`.
 *   - Both reports `CLEAN` (status `CLEAN` and no findings) → `clean`.
 *
 * `UNVERIFIED_CLAIM` and `MISSING_DEPENDENCY` (technical-reviewer
 * categories that are advisory rather than hard fixes) do not on their
 * own trigger a `needs-fix` verdict; if the orchestrator wants to act on
 * them it should re-classify them upstream of the aggregator. They are
 * still surfaced in the iteration record so IP-M9 can decide.
 */
export function deriveVerdict(
  structural: Pick<ReviewerReport, 'status' | 'findings'>,
  technical: Pick<ReviewerReport, 'status' | 'findings'>,
): IterationVerdict {
  const reports = [structural, technical];

  // Rule 1: any blocker dominates.
  for (const report of reports) {
    if (isBlocker(report.status)) return 'blocker';
    for (const finding of report.findings) {
      if (isBlocker(finding.kind)) return 'blocker';
    }
  }

  // Rule 2: actionable non-blocker findings → needs-fix.
  for (const report of reports) {
    if (report.status === 'NEEDS_FIX') return 'needs-fix';
    for (const finding of report.findings) {
      if (isNeedsFix(finding.kind)) return 'needs-fix';
    }
  }

  // Rule 3: otherwise clean.
  return 'clean';
}

// =============================================================================
// Parallel-dispatch helper
// =============================================================================

/**
 * Arguments to {@link awaitIterationFindings}.
 *
 * The helper accepts already-running promises rather than spawning the
 * sub-sessions itself, so callers retain full control over how the
 * sub-session requests are batched and dispatched (the dispatcher in
 * IP-M6 sends them through `routeSubSession`, but the e2e test wires
 * them up as plain promises).
 *
 * Both promises must resolve to a fully-parsed {@link ReviewerReport};
 * the helper does not parse free-form reviewer markdown. The orchestrator
 * (or its parser glue) is responsible for converting the reviewer's
 * text output into a `ReviewerReport` before settling the promise.
 *
 * The structural and technical promises are awaited concurrently — the
 * caller can therefore issue both sub-session creation requests in one
 * batch (the
 * `e2e_parallel_review_dispatch_single_message` verification test
 * confirms the batching contract). See the test for the expected wiring.
 */
export interface AwaitIterationFindingsArgs {
  /** Task id that owns this review iteration. Used in event payloads. */
  taskId: string;
  /** 1-based iteration number. */
  iteration: number;
  /** Promise resolving to the structural reviewer's parsed report. */
  structural: Promise<ReviewerReport>;
  /** Promise resolving to the technical reviewer's parsed report. */
  technical: Promise<ReviewerReport>;
  /**
   * Sub-session ids assigned by the spawner before the reports come back.
   * Surfaced in the `review.iteration.started` event so subscribers can
   * cross-reference the iteration with the underlying sub-session stream
   * even before the reports are parsed. Ordered
   * `[structural, technical]`.
   */
  sessionIds: [string, string];
  /** Event sink the helper emits per-iteration events through. */
  eventSink: IterativePlanningEventSink;
}

/**
 * Await both reviewer sub-sessions in parallel and produce a typed
 * {@link IterationFindings} record.
 *
 * Emits three events on the configured sink in order:
 *
 *   1. `review.iteration.started` — before the await begins.
 *   2. `review.findings.received` — once per reviewer, in completion order
 *      (the helper races the two promises so the structural report may
 *      land first or second).
 *   3. `review.iteration.completed` — once both are in, with the derived
 *      verdict.
 *
 * If either promise rejects, the rejection propagates to the caller and
 * no `review.iteration.completed` event is emitted. The dispatcher's own
 * `iterative_planning_subsession_failure` event (from IP-M6) covers the
 * failure case on the underlying sub-session stream.
 */
export async function awaitIterationFindings(
  args: AwaitIterationFindingsArgs,
): Promise<IterationFindings> {
  emitReviewEvent(args.eventSink, {
    type: 'review.iteration.started',
    taskId: args.taskId,
    iteration: args.iteration,
    sessionIds: args.sessionIds,
    timestamp: new Date(),
  });

  // Wrap each promise to emit `review.findings.received` as soon as its
  // report lands, while still allowing `Promise.all` to wait for both.
  const structuralWatched = args.structural.then(report => {
    emitReviewEvent(args.eventSink, {
      type: 'review.findings.received',
      taskId: args.taskId,
      iteration: args.iteration,
      role: report.role,
      sessionId: report.sessionId,
      status: report.status,
      findingCount: report.findings.length,
      timestamp: new Date(),
    });
    return report;
  });
  const technicalWatched = args.technical.then(report => {
    emitReviewEvent(args.eventSink, {
      type: 'review.findings.received',
      taskId: args.taskId,
      iteration: args.iteration,
      role: report.role,
      sessionId: report.sessionId,
      status: report.status,
      findingCount: report.findings.length,
      timestamp: new Date(),
    });
    return report;
  });

  const [structuralReport, technicalReport] = await Promise.all([
    structuralWatched,
    technicalWatched,
  ]);

  const verdict = deriveVerdict(structuralReport, technicalReport);
  const findings: IterationFindings = {
    iteration: args.iteration,
    structuralReport,
    technicalReport,
    verdict,
  };

  emitReviewEvent(args.eventSink, {
    type: 'review.iteration.completed',
    taskId: args.taskId,
    iteration: args.iteration,
    verdict,
    totalFindings: structuralReport.findings.length + technicalReport.findings.length,
    timestamp: new Date(),
  });

  return findings;
}

// =============================================================================
// Event-sink bridge
// =============================================================================

/**
 * The IP-M6 {@link IterativePlanningEventSink} carries a union typed to
 * the phase + sub-session-failure events that the dispatcher emits. The
 * IP-M7 review-iteration events are an additive extension; we surface
 * them on the same sink via this small adapter so subscribers can fan
 * the whole stream out without juggling two sinks.
 *
 * The cast is the single place this widening happens — downstream
 * subscribers that pattern-match on `event.type` see the IP-M7 variants
 * exactly as documented by {@link IterativePlanningReviewIterationEvent}.
 */
function emitReviewEvent(
  sink: IterativePlanningEventSink,
  event: IterativePlanningReviewIterationEvent,
): void {
  sink.emit(event as unknown as IterativePlanningEvent);
}
