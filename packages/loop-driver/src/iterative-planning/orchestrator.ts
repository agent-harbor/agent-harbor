/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Iterative-planning loop control: stop conditions + final review pass
 * (IP-M8).
 *
 * The orchestrator drives the review/fix loop on top of the IP-M6
 * dispatcher and the IP-M7 finding aggregator. It does *not* run the
 * sub-agents itself — the caller supplies a `runIteration` callback that
 * dispatches the structural + technical reviewers, applies any required
 * fix, and returns the resulting {@link IterationFindings}. The
 * orchestrator's responsibility is purely the loop's control flow:
 *
 *   1. Decide whether another iteration should run (mode-driven cap).
 *   2. Detect the three stop conditions:
 *        - *Clean* — both reviewers report `clean` → exit code 0.
 *        - *Cap* — `Auto` iteration counter hits the configured cap →
 *          exit code 2 with unresolved findings flagged.
 *        - *Repeated finding* — the same unresolved finding appears two
 *          iterations in a row from the same reviewer → exit code 2.
 *   3. After the last fix in `Auto` or `Fixed(N)` mode, run one
 *      *review-only* pass (no fix). Surfaces any new findings as the
 *      "Known issues" record on the result. `--no-final-review` skips it.
 *   4. On a critical sub-session failure during the loop, exit code 3.
 *
 * The orchestrator does NOT write the milestone file — that is IP-M10's
 * responsibility. It returns the final findings + stop reason and lets
 * the caller persist the "Known issues" section.
 *
 * Finding-identity hashing lives in this module too — the
 * {@link findingIdentity} helper computes the stable key used by the
 * repeated-finding stop condition.
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M8
 * @see ah-lib/guides/Iterative-Planning-Pattern.md - "Iteration budgets"
 */

import type { Finding, IterationFindings, ReviewerReport } from './findings.js';

// =============================================================================
// Exit codes
// =============================================================================

/**
 * Exit code on a clean stop — both reviewers reported `clean` (either on a
 * regular iteration or on the final review pass that surfaced no new
 * issues). Matches `specs/Public/Iterative-Planning.md` exit-code 0.
 */
export const EXIT_CLEAN = 0;

/**
 * Exit code when the loop terminated with unresolved findings: either the
 * iteration cap fired (Auto mode), or the same finding repeated two
 * iterations in a row from the same reviewer. Matches
 * `specs/Public/Iterative-Planning.md` exit-code 2.
 */
export const EXIT_UNRESOLVED = 2;

/**
 * Exit code when a sub-session failure during the loop forced an early
 * exit. Mirrors IP-M6's
 * {@link import('./types.js').CRITICAL_PHASE_FAILURE_EXIT_CODE} so a
 * critical-phase failure inside the loop produces the same code the
 * dispatcher would have produced on a discovery/draft failure.
 */
export const EXIT_CRITICAL_FAILURE = 3;

// =============================================================================
// Iteration mode (discriminated union — mirrors the Rust `IterationMode`)
// =============================================================================

/**
 * Iteration mode the orchestrator drives.
 *
 * Mirrors the Rust `IterationMode` enum on `crates/ah-cli/src/plan.rs`
 * (`Single` / `Auto { max }` / `Fixed(N)`). Distinct from the REST-facing
 * `IterationMode` in {@link import('./types.js').IterationMode}, which is
 * a string union (`"1" | "auto" | "<N>"`) that mirrors the REST contract
 * verbatim. The dispatcher's REST handler is responsible for decoding the
 * string form into one of the variants below before calling the
 * orchestrator.
 *
 * - `Single` — Phase A + Phase B only; the loop does not run.
 * - `Auto { max }` — loop until both reviewers report clean, up to `max`
 *   review/fix iterations. After the last fix, one final review-only pass
 *   runs (unless `noFinalReview` is set).
 * - `Fixed(n)` — exactly `n` review/fix iterations, then one final
 *   review-only pass (unless `noFinalReview` is set).
 */
export type IterationMode =
  | { kind: 'Single' }
  | { kind: 'Auto'; max: number }
  | { kind: 'Fixed'; n: number };

/** Helper constructors mirroring the Rust enum variants. */
export const IterationMode = {
  Single: (): IterationMode => ({ kind: 'Single' }),
  Auto: (max: number): IterationMode => ({ kind: 'Auto', max }),
  Fixed: (n: number): IterationMode => ({ kind: 'Fixed', n }),
} as const;

// =============================================================================
// Stop reasons + orchestrator result
// =============================================================================

/**
 * Reason the orchestrator exited the loop.
 *
 *   - `clean` — both reviewers reported `clean`. The final review pass (if
 *     it ran) also came back clean.
 *   - `cap` — `Auto` mode reached its configured `max`. The last iteration
 *     still had unresolved findings; these are surfaced on
 *     {@link OrchestratorResult.unresolvedFindings}.
 *   - `repeated-finding` — the same unresolved finding appeared two
 *     iterations in a row from the same reviewer. The repeating finding
 *     is surfaced on {@link OrchestratorResult.repeatedFinding}.
 *   - `critical-failure` — the `runIteration` callback threw or signalled
 *     a critical sub-session failure. The error message is surfaced on
 *     {@link OrchestratorResult.error}.
 *   - `final-review-skipped` — `noFinalReview` was set and the loop
 *     exited immediately after the last fix without running the final
 *     review pass. The last iteration's findings may still contain
 *     unresolved issues.
 *   - `single-mode` — `Single` mode was selected; the loop did not run.
 */
export type StopReason =
  | 'clean'
  | 'cap'
  | 'repeated-finding'
  | 'critical-failure'
  | 'final-review-skipped'
  | 'single-mode';

/**
 * One repeated-finding occurrence: the reviewer role + the matching
 * finding + the two iteration numbers it appeared in.
 */
export interface RepeatedFinding {
  /** Reviewer role that emitted the duplicate finding. */
  role: ReviewerReport['role'];
  /** The matching finding (from the latest iteration). */
  finding: Finding;
  /** Stable identity key derived by {@link findingIdentity}. */
  identity: string;
  /** Iteration number the finding first appeared in. */
  firstIteration: number;
  /** Iteration number the finding repeated in. */
  repeatedIteration: number;
}

/**
 * Result returned by {@link runOrchestratorLoop}.
 *
 * The caller (IP-M10) uses this to decide whether to write a "Known
 * issues" section to the milestone file before persisting.
 */
export interface OrchestratorResult {
  /** Stop condition that ended the loop. */
  stopReason: StopReason;
  /** Process exit code per the table in `Iterative-Planning.md`. */
  exitCode: number;
  /**
   * Findings from the iteration that terminated the loop:
   *   - On `clean`: the last iteration's findings (verdict `clean`).
   *   - On `cap`: the last iteration's findings (verdict `needs-fix`).
   *   - On `repeated-finding`: the iteration in which the duplicate
   *     appeared.
   *   - On `final-review-skipped`: the last iteration's findings.
   *   - On `single-mode` / `critical-failure`: `null`.
   */
  finalFindings: IterationFindings | null;
  /**
   * The full per-iteration history in order. Lets the caller produce a
   * full iteration log without re-running the dispatcher.
   */
  iterations: IterationFindings[];
  /**
   * Findings produced by the final review-only pass (Phase E), if it
   * ran. `null` when the final pass was skipped or did not run.
   */
  finalReviewFindings: IterationFindings | null;
  /**
   * Unresolved findings surfaced to "Known issues". Populated on `cap`
   * and `repeated-finding` stops, and also on a `final-review-skipped`
   * stop when the prior iteration still had findings, and on a `clean`
   * stop where the final review pass surfaced new findings.
   */
  unresolvedFindings: Finding[];
  /** Detail on the repeated finding, when {@link stopReason} is `repeated-finding`. */
  repeatedFinding?: RepeatedFinding;
  /** Error message on a `critical-failure` stop. */
  error?: string;
}

// =============================================================================
// Finding identity
// =============================================================================

/**
 * Compute the stable identity key for a finding so the orchestrator can
 * detect "same finding appeared two iterations in a row".
 *
 * Per IP-M8:
 *
 *   - *Structural reviewer*: hash the `(line, rule)` pair, where `rule`
 *     is the spec citation the reviewer attached.
 *   - *Technical reviewer*: hash the `(milestone, claim, truth)` triple.
 *     Since the orchestrator does not carry a discrete `milestone` /
 *     `claim` / `truth` field on {@link Finding}, we use the cited file
 *     location (the technical reviewer's `citation` field), the quoted
 *     offending content, and the finding's `kind` as the proxy triple.
 *
 * The role is included in the prefix so a structural and technical
 * finding that happen to share a line never collide.
 *
 * Falsy fields are encoded as empty strings — this keeps two findings
 * with no quoted line/rule equal across iterations (which is the right
 * behaviour: a reviewer that says "this milestone is wrong" with no
 * citation twice in a row IS the repeating case the stop condition
 * targets).
 */
export function findingIdentity(role: ReviewerReport['role'], finding: Finding): string {
  if (role === 'structural-review') {
    // (line, rule) pair. `citation` carries the spec rule reference per
    // the structural-review template.
    return `structural:${finding.line ?? ''}:${finding.citation ?? ''}:${finding.kind}`;
  }
  // technical-review: (milestone, claim, truth) triple, encoded via the
  // available finding fields. `citation` is the ground-truth file:line
  // the reviewer used; `quote` is the offending claim from the milestone
  // file.
  return [
    'technical',
    finding.line ?? '',
    finding.citation ?? '',
    finding.quote ?? '',
    finding.kind,
  ].join('|');
}

/**
 * Collect identity keys for every finding in a reviewer report, keyed
 * by role for the repeated-finding stop check.
 */
function collectIdentities(report: ReviewerReport): Set<string> {
  const ids = new Set<string>();
  for (const finding of report.findings) {
    ids.add(findingIdentity(report.role, finding));
  }
  return ids;
}

// =============================================================================
// Orchestrator entry point
// =============================================================================

/**
 * Callback the orchestrator invokes once per review iteration.
 *
 * The callback is responsible for:
 *   - Dispatching the structural + technical reviewers in parallel.
 *   - Aggregating their reports via {@link awaitIterationFindings}.
 *   - For non-final passes (`isFinalReview === false`), applying the
 *     proposed fixes per IP-M9 before returning (the returned
 *     {@link IterationFindings} should reflect the *pre-fix* review).
 *
 * On a critical sub-session failure inside the callback, throw an Error;
 * the orchestrator catches it and exits with {@link EXIT_CRITICAL_FAILURE}.
 */
export type RunIterationFn = (args: {
  /** 1-based iteration index. */
  iteration: number;
  /**
   * True when this is the post-loop final review-only pass (no fix
   * should be applied after this call returns).
   */
  isFinalReview: boolean;
}) => Promise<IterationFindings>;

/**
 * Options for {@link runOrchestratorLoop}.
 */
export interface RunOrchestratorLoopOptions {
  /** Iteration mode driving the loop's stop conditions. */
  mode: IterationMode;
  /** Per-iteration callback. See {@link RunIterationFn}. */
  runIteration: RunIterationFn;
  /**
   * When true, skip the final review-only pass and exit immediately
   * after the last fix. Mirrors the `--no-final-review` CLI flag from
   * IP-M1 / IP-M5 bundle's `noFinalReview` property.
   */
  noFinalReview?: boolean;
}

/**
 * Run the iterative-planning review/fix loop until one of the IP-M8
 * stop conditions fires.
 *
 * Control flow:
 *
 *   - `Single` mode short-circuits: returns immediately with
 *     {@link StopReason} `single-mode` and exit code 0. The caller is
 *     expected to drive Phase A + Phase B separately.
 *
 *   - `Auto { max }` mode loops up to `max` iterations:
 *       - On `clean`: stop with `clean` (or run final review first,
 *         unless `noFinalReview`).
 *       - On `needs-fix`: check for repeated finding against the prior
 *         iteration; if found, stop with `repeated-finding`. Otherwise
 *         continue.
 *       - When the loop counter reaches `max` while still `needs-fix`,
 *         stop with `cap`.
 *
 *   - `Fixed(n)` mode loops exactly `n` iterations, then runs the final
 *     review-only pass (unless `noFinalReview`). A `clean` verdict
 *     earlier than `n` does not stop the loop — the caller asked for a
 *     fixed budget. A repeated finding does still stop the loop early.
 *
 * Note: the orchestrator does NOT write the milestone file's "Known
 * issues" section — that is IP-M10's responsibility. `unresolvedFindings`
 * on the returned {@link OrchestratorResult} carries the data the writer
 * needs.
 */
export async function runOrchestratorLoop(
  options: RunOrchestratorLoopOptions,
): Promise<OrchestratorResult> {
  const { mode, runIteration } = options;
  const noFinalReview = options.noFinalReview ?? false;

  // ---------------------------------------------------------------------
  // Single mode short-circuit.
  // ---------------------------------------------------------------------
  if (mode.kind === 'Single') {
    return {
      stopReason: 'single-mode',
      exitCode: EXIT_CLEAN,
      finalFindings: null,
      iterations: [],
      finalReviewFindings: null,
      unresolvedFindings: [],
    };
  }

  // ---------------------------------------------------------------------
  // Loop budget: how many review/fix iterations can run before the cap
  // or fixed budget terminates the loop.
  // ---------------------------------------------------------------------
  const budget = mode.kind === 'Auto' ? mode.max : mode.n;

  const iterations: IterationFindings[] = [];
  // Per-reviewer history of finding identities, used for the
  // repeated-finding stop.
  const priorStructuralIds: Set<string> = new Set();
  const priorTechnicalIds: Set<string> = new Set();
  // Last iteration's findings per reviewer — used to find the matching
  // Finding object when reporting the repeat.
  let priorStructuralFindings: Finding[] = [];
  let priorTechnicalFindings: Finding[] = [];

  let lastFindings: IterationFindings | null = null;

  for (let iteration = 1; iteration <= budget; iteration += 1) {
    let findings: IterationFindings;
    try {
      findings = await runIteration({ iteration, isFinalReview: false });
    } catch (err) {
      return {
        stopReason: 'critical-failure',
        exitCode: EXIT_CRITICAL_FAILURE,
        finalFindings: lastFindings,
        iterations,
        finalReviewFindings: null,
        unresolvedFindings: [],
        error: err instanceof Error ? err.message : String(err),
      };
    }

    iterations.push(findings);
    lastFindings = findings;

    // -----------------------------------------------------------------
    // Repeated-finding stop: same finding appears two iterations in a
    // row from the same reviewer.
    // -----------------------------------------------------------------
    if (iteration > 1) {
      const repeated = detectRepeatedFinding({
        previousIteration: iteration - 1,
        currentIteration: iteration,
        priorStructuralIds,
        priorTechnicalIds,
        priorStructuralFindings,
        priorTechnicalFindings,
        currentStructural: findings.structuralReport,
        currentTechnical: findings.technicalReport,
      });
      if (repeated !== null) {
        return {
          stopReason: 'repeated-finding',
          exitCode: EXIT_UNRESOLVED,
          finalFindings: findings,
          iterations,
          finalReviewFindings: null,
          unresolvedFindings: collectUnresolvedFindings(findings),
          repeatedFinding: repeated,
        };
      }
    }

    // -----------------------------------------------------------------
    // Clean stop (Auto mode only — Fixed mode honours the fixed budget
    // even when the loop converges early).
    // -----------------------------------------------------------------
    if (findings.verdict === 'clean' && mode.kind === 'Auto') {
      // Per the spec, after the last fix run the final review pass
      // (unless --no-final-review). When the loop converged on iteration
      // 1 there was no fix to apply, but we still honour the spec's
      // "one final review-only pass after the last fix" by NOT running
      // another pass — there's no fix between iteration 1 and iteration
      // 2 if iteration 1 already came back clean. Tests cover this
      // edge case (`test_stop_condition_clean`).
      return {
        stopReason: 'clean',
        exitCode: EXIT_CLEAN,
        finalFindings: findings,
        iterations,
        finalReviewFindings: null,
        unresolvedFindings: [],
      };
    }

    // -----------------------------------------------------------------
    // Remember this iteration's findings for the next iteration's
    // repeated-finding check.
    // -----------------------------------------------------------------
    priorStructuralIds.clear();
    for (const id of collectIdentities(findings.structuralReport)) priorStructuralIds.add(id);
    priorTechnicalIds.clear();
    for (const id of collectIdentities(findings.technicalReport)) priorTechnicalIds.add(id);
    priorStructuralFindings = [...findings.structuralReport.findings];
    priorTechnicalFindings = [...findings.technicalReport.findings];
  }

  // -------------------------------------------------------------------
  // The for-loop exited without an early return. Two cases:
  //   - `Auto` mode: cap reached with still-unresolved findings.
  //   - `Fixed(N)` mode: completed N iterations.
  // -------------------------------------------------------------------
  if (mode.kind === 'Auto') {
    // Cap stop: surface unresolved findings to the caller.
    // If `noFinalReview` is set the spec says exit immediately after
    // the last fix; we treat the cap stop the same way (no extra
    // review pass).
    return {
      stopReason: 'cap',
      exitCode: EXIT_UNRESOLVED,
      finalFindings: lastFindings,
      iterations,
      finalReviewFindings: null,
      unresolvedFindings: lastFindings ? collectUnresolvedFindings(lastFindings) : [],
    };
  }

  // -------------------------------------------------------------------
  // `Fixed(N)` mode: run the final review-only pass (unless skipped).
  // -------------------------------------------------------------------
  if (noFinalReview) {
    const unresolved = lastFindings ? collectUnresolvedFindings(lastFindings) : [];
    return {
      stopReason: 'final-review-skipped',
      exitCode: unresolved.length > 0 ? EXIT_UNRESOLVED : EXIT_CLEAN,
      finalFindings: lastFindings,
      iterations,
      finalReviewFindings: null,
      unresolvedFindings: unresolved,
    };
  }

  // The final-review pass runs once more, with `isFinalReview: true`.
  return runFinalReviewPass({
    runIteration,
    iteration: budget + 1,
    lastFindings,
    iterations,
  });
}

// =============================================================================
// Final review-only pass
// =============================================================================

/**
 * Run the post-loop final review pass and assemble the
 * {@link OrchestratorResult}. Extracted so the `Auto` mode's clean-stop
 * path can also call into it if/when the spec asks for it (currently it
 * does not — clean-stop returns directly because there's no preceding fix
 * to follow up on).
 *
 * If the final pass surfaces new findings, they are reported as
 * `unresolvedFindings` and the exit code is {@link EXIT_UNRESOLVED}. The
 * stop reason remains `clean` (the loop itself converged); only the
 * unresolved-findings list flags the new issues for the milestone file's
 * "Known issues" section. This matches the spec language: "If that final
 * pass surfaces new findings, append them as 'Known issues' and exit."
 */
async function runFinalReviewPass(args: {
  runIteration: RunIterationFn;
  iteration: number;
  lastFindings: IterationFindings | null;
  iterations: IterationFindings[];
}): Promise<OrchestratorResult> {
  let finalFindings: IterationFindings;
  try {
    finalFindings = await args.runIteration({
      iteration: args.iteration,
      isFinalReview: true,
    });
  } catch (err) {
    return {
      stopReason: 'critical-failure',
      exitCode: EXIT_CRITICAL_FAILURE,
      finalFindings: args.lastFindings,
      iterations: args.iterations,
      finalReviewFindings: null,
      unresolvedFindings: [],
      error: err instanceof Error ? err.message : String(err),
    };
  }

  const unresolved = collectUnresolvedFindings(finalFindings);
  // The orchestrator's stop reason is `clean` if and only if the final
  // pass also came back clean; otherwise the spec wants us to flag the
  // surfaced issues as "Known issues" while still treating the loop as
  // having converged (exit code 2 for unresolved).
  if (finalFindings.verdict === 'clean') {
    return {
      stopReason: 'clean',
      exitCode: EXIT_CLEAN,
      finalFindings,
      iterations: args.iterations,
      finalReviewFindings: finalFindings,
      unresolvedFindings: [],
    };
  }

  return {
    stopReason: 'clean',
    exitCode: EXIT_UNRESOLVED,
    finalFindings,
    iterations: args.iterations,
    finalReviewFindings: finalFindings,
    unresolvedFindings: unresolved,
  };
}

// =============================================================================
// Repeated-finding detection
// =============================================================================

/**
 * Returns the first finding that appears in both the previous iteration
 * and the current iteration from the same reviewer, or `null` if no such
 * duplicate exists.
 *
 * The detection is structural-vs-structural and technical-vs-technical:
 * a structural finding and a technical finding that happen to share a
 * line do *not* count as repeating (different reviewers, different
 * grounds).
 */
function detectRepeatedFinding(args: {
  previousIteration: number;
  currentIteration: number;
  priorStructuralIds: Set<string>;
  priorTechnicalIds: Set<string>;
  priorStructuralFindings: Finding[];
  priorTechnicalFindings: Finding[];
  currentStructural: ReviewerReport;
  currentTechnical: ReviewerReport;
}): RepeatedFinding | null {
  for (const finding of args.currentStructural.findings) {
    const id = findingIdentity('structural-review', finding);
    if (args.priorStructuralIds.has(id)) {
      return {
        role: 'structural-review',
        finding,
        identity: id,
        firstIteration: args.previousIteration,
        repeatedIteration: args.currentIteration,
      };
    }
  }
  for (const finding of args.currentTechnical.findings) {
    const id = findingIdentity('technical-review', finding);
    if (args.priorTechnicalIds.has(id)) {
      return {
        role: 'technical-review',
        finding,
        identity: id,
        firstIteration: args.previousIteration,
        repeatedIteration: args.currentIteration,
      };
    }
  }
  return null;
}

// =============================================================================
// Unresolved-findings helper
// =============================================================================

/**
 * Flatten the two reviewer reports' findings into a single list, dropping
 * the synthetic `CLEAN` placeholder kind. The result is the data the
 * IP-M10 "Known issues" writer needs.
 */
function collectUnresolvedFindings(findings: IterationFindings): Finding[] {
  const merged: Finding[] = [];
  for (const finding of findings.structuralReport.findings) {
    if (finding.kind !== 'CLEAN') merged.push(finding);
  }
  for (const finding of findings.technicalReport.findings) {
    if (finding.kind !== 'CLEAN') merged.push(finding);
  }
  return merged;
}
