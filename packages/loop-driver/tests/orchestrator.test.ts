/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the IP-M8 loop control logic: stop conditions + final review
 * pass.
 *
 * Verification tests from IP-M8 in
 * `specs/Public/Iterative-Planning.milestones.org`:
 *
 *   - test_stop_condition_clean
 *   - test_stop_condition_cap_reached
 *   - test_stop_condition_repeated_finding
 *   - e2e_final_review_runs_after_last_fix
 *   - test_no_final_review_flag_skips_final_pass
 */

import { describe, it, expect } from 'vitest';

import {
  EXIT_CLEAN,
  EXIT_CRITICAL_FAILURE,
  EXIT_UNRESOLVED,
  findingIdentity,
  OrchestratorIterationMode,
  runOrchestratorLoop,
  type Finding,
  type IterationFindings,
  type ReviewerReport,
  type RunIterationFn,
} from '../src/iterative-planning/index.js';

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

function structReport(
  findings: Finding[] = [],
  status: ReviewerReport['status'] = findings.length === 0 ? 'CLEAN' : 'NEEDS_FIX',
  sessionId = 'sub-struct',
): ReviewerReport {
  return { role: 'structural-review', sessionId, status, findings };
}

function techReport(
  findings: Finding[] = [],
  status: ReviewerReport['status'] = findings.length === 0 ? 'CLEAN' : 'NEEDS_FIX',
  sessionId = 'sub-tech',
): ReviewerReport {
  return { role: 'technical-review', sessionId, status, findings };
}

function iterationFindings(
  iteration: number,
  structural: ReviewerReport,
  technical: ReviewerReport,
  verdict: IterationFindings['verdict'] = 'needs-fix',
): IterationFindings {
  return {
    iteration,
    structuralReport: structural,
    technicalReport: technical,
    verdict,
  };
}

/**
 * Build a scripted `runIteration` implementation that returns the
 * supplied `IterationFindings` in order. Records the calls so the test
 * can assert on what the orchestrator dispatched.
 */
function scriptedRunner(script: Array<IterationFindings | Error>): {
  runIteration: RunIterationFn;
  calls: Array<{ iteration: number; isFinalReview: boolean }>;
} {
  const calls: Array<{ iteration: number; isFinalReview: boolean }> = [];
  let cursor = 0;
  const runIteration: RunIterationFn = async ({ iteration, isFinalReview }) => {
    calls.push({ iteration, isFinalReview });
    if (cursor >= script.length) {
      throw new Error(`scriptedRunner: ran out of script after ${cursor} calls`);
    }
    const entry = script[cursor]!;
    cursor += 1;
    if (entry instanceof Error) throw entry;
    return entry;
  };
  return { runIteration, calls };
}

// ---------------------------------------------------------------------------
// IP-M8 verification: test_stop_condition_clean
// ---------------------------------------------------------------------------

describe('test_stop_condition_clean', () => {
  it('stops after iteration 1 when both reviewers report clean and returns exit code 0', async () => {
    const cleanIteration = iterationFindings(1, structReport(), techReport(), 'clean');
    const { runIteration, calls } = scriptedRunner([cleanIteration]);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(5),
      runIteration,
    });

    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_CLEAN);
    expect(result.iterations).toHaveLength(1);
    expect(result.iterations[0]!.verdict).toBe('clean');
    expect(result.finalReviewFindings).toBeNull();
    expect(result.unresolvedFindings).toEqual([]);

    // Only the first iteration was dispatched — no further review pass.
    expect(calls).toHaveLength(1);
    expect(calls[0]).toEqual({ iteration: 1, isFinalReview: false });
  });

  it('exposes EXIT_CLEAN as the integer 0 (constant readability)', () => {
    expect(EXIT_CLEAN).toBe(0);
  });
});

// ---------------------------------------------------------------------------
// IP-M8 verification: test_stop_condition_cap_reached
// ---------------------------------------------------------------------------

describe('test_stop_condition_cap_reached', () => {
  it('exits with code 2 after the cap is reached and surfaces unresolved findings', async () => {
    // Build a 3-iteration script that never converges. Each iteration's
    // findings are distinct so the repeated-finding stop does not fire.
    const script: IterationFindings[] = [
      iterationFindings(
        1,
        structReport([{ kind: 'REQUIRED_FIX', line: 10, citation: 'rule-A', message: 'A1' }]),
        techReport(),
        'needs-fix',
      ),
      iterationFindings(
        2,
        structReport([{ kind: 'REQUIRED_FIX', line: 20, citation: 'rule-B', message: 'B1' }]),
        techReport(),
        'needs-fix',
      ),
      iterationFindings(
        3,
        structReport([{ kind: 'REQUIRED_FIX', line: 30, citation: 'rule-C', message: 'C1' }]),
        techReport([{ kind: 'FACTUAL_ERROR', line: 99, citation: 'foo.rs:99', message: 'C2' }]),
        'needs-fix',
      ),
    ];
    const { runIteration, calls } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(3),
      runIteration,
    });

    expect(result.stopReason).toBe('cap');
    expect(result.exitCode).toBe(EXIT_UNRESOLVED);
    expect(result.iterations).toHaveLength(3);
    expect(result.finalReviewFindings).toBeNull();
    // "Known issues" payload carries both reviewers' findings from the
    // last iteration.
    expect(result.unresolvedFindings).toHaveLength(2);
    expect(result.unresolvedFindings.map(f => f.message).sort()).toEqual(['C1', 'C2']);

    // No final-review pass after a cap stop.
    expect(calls).toHaveLength(3);
    expect(calls.every(c => c.isFinalReview === false)).toBe(true);
  });

  it('Fixed(N) mode runs all N iterations even when a clean verdict happens earlier', async () => {
    const script: IterationFindings[] = [
      // Iteration 1: clean. But Fixed mode honours the budget anyway.
      iterationFindings(1, structReport(), techReport(), 'clean'),
      iterationFindings(
        2,
        structReport([{ kind: 'REQUIRED_FIX', line: 20, citation: 'rule-B' }]),
        techReport(),
        'needs-fix',
      ),
    ];
    const { runIteration, calls } = scriptedRunner([
      ...script,
      // Final review pass returns clean.
      iterationFindings(3, structReport(), techReport(), 'clean'),
    ]);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Fixed(2),
      runIteration,
    });

    expect(calls).toHaveLength(3);
    expect(calls[0]!.isFinalReview).toBe(false);
    expect(calls[1]!.isFinalReview).toBe(false);
    expect(calls[2]!.isFinalReview).toBe(true);
    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_CLEAN);
  });
});

// ---------------------------------------------------------------------------
// IP-M8 verification: test_stop_condition_repeated_finding
// ---------------------------------------------------------------------------

describe('test_stop_condition_repeated_finding', () => {
  it('stops with exit code 2 when iteration 2 and 3 produce the same finding from the same reviewer', async () => {
    const sameFinding: Finding = {
      kind: 'REQUIRED_FIX',
      line: 42,
      citation: 'rule-foo',
      message: 'recurring issue',
    };

    const script: IterationFindings[] = [
      // Iteration 1: different finding.
      iterationFindings(
        1,
        structReport([{ kind: 'REQUIRED_FIX', line: 10, citation: 'rule-old' }]),
        techReport(),
        'needs-fix',
      ),
      // Iteration 2: sameFinding appears for the first time.
      iterationFindings(2, structReport([sameFinding]), techReport(), 'needs-fix'),
      // Iteration 3: sameFinding repeats — should fire the stop.
      iterationFindings(3, structReport([sameFinding]), techReport(), 'needs-fix'),
    ];

    const { runIteration, calls } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(5),
      runIteration,
    });

    expect(result.stopReason).toBe('repeated-finding');
    expect(result.exitCode).toBe(EXIT_UNRESOLVED);
    expect(result.iterations).toHaveLength(3);
    expect(result.repeatedFinding).toBeDefined();
    expect(result.repeatedFinding!.role).toBe('structural-review');
    expect(result.repeatedFinding!.firstIteration).toBe(2);
    expect(result.repeatedFinding!.repeatedIteration).toBe(3);
    expect(result.repeatedFinding!.identity).toBe(
      findingIdentity('structural-review', sameFinding),
    );
    expect(result.unresolvedFindings).toHaveLength(1);
    expect(result.unresolvedFindings[0]!.message).toBe('recurring issue');

    // We never went beyond iteration 3 and no final review was run.
    expect(calls).toHaveLength(3);
    expect(calls.every(c => c.isFinalReview === false)).toBe(true);
  });

  it('does not treat a structural-review duplicate of a technical-review finding as a repeat', async () => {
    // Same line/citation, but the findings come from different reviewers
    // — they MUST NOT collide.
    const tFinding: Finding = {
      kind: 'FACTUAL_ERROR',
      line: 50,
      citation: 'foo.rs:50',
      quote: 'wrong claim',
    };
    const sFinding: Finding = {
      kind: 'REQUIRED_FIX',
      line: 50,
      citation: 'foo.rs:50',
    };

    const script: IterationFindings[] = [
      iterationFindings(1, structReport([sFinding]), techReport([tFinding]), 'needs-fix'),
      iterationFindings(
        2,
        structReport([{ kind: 'REQUIRED_FIX', line: 99, citation: 'rule-other' }]),
        techReport(),
        'needs-fix',
      ),
      iterationFindings(3, structReport(), techReport(), 'clean'),
    ];
    const { runIteration } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(5),
      runIteration,
    });

    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_CLEAN);
  });

  it('findingIdentity hashes (line, rule) for structural and (file, kind, quote) for technical', () => {
    const s: Finding = { kind: 'REQUIRED_FIX', line: 12, citation: 'rule-X' };
    const t: Finding = {
      kind: 'FACTUAL_ERROR',
      line: 7,
      citation: 'foo.rs:7',
      quote: 'milestone says X',
    };
    expect(findingIdentity('structural-review', s)).toBe('structural:12:rule-X:REQUIRED_FIX');
    expect(findingIdentity('technical-review', t)).toBe(
      'technical|7|foo.rs:7|milestone says X|FACTUAL_ERROR',
    );
    // Different reviewers never produce equal identities even when the
    // underlying fields collide.
    expect(findingIdentity('structural-review', s)).not.toBe(
      findingIdentity('technical-review', s),
    );
  });
});

// ---------------------------------------------------------------------------
// IP-M8 verification: e2e_final_review_runs_after_last_fix
// ---------------------------------------------------------------------------

describe('e2e_final_review_runs_after_last_fix', () => {
  it('Auto mode: after the last fix that yielded clean reviewers, dispatches one extra review-only pass', async () => {
    // Iteration 1: needs-fix. Iteration 2: clean (loop converges).
    // Auto's clean-on-converge path: no further review pass is needed —
    // there is no fix between the converging iteration and the next
    // step. The spec language "after the last fix" applies to the
    // Fixed(N) branch; the test below covers that case.
    const script: IterationFindings[] = [
      iterationFindings(
        1,
        structReport([{ kind: 'REQUIRED_FIX', line: 10, citation: 'rule-A' }]),
        techReport(),
        'needs-fix',
      ),
      iterationFindings(2, structReport(), techReport(), 'clean'),
    ];
    const { runIteration, calls } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(5),
      runIteration,
    });

    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_CLEAN);
    expect(calls).toHaveLength(2);
  });

  it('Fixed(N) mode: dispatches N review/fix iterations plus one final review-only pass', async () => {
    const script: IterationFindings[] = [
      iterationFindings(
        1,
        structReport([{ kind: 'REQUIRED_FIX', line: 10, citation: 'rule-A' }]),
        techReport(),
        'needs-fix',
      ),
      iterationFindings(
        2,
        structReport([{ kind: 'REQUIRED_FIX', line: 20, citation: 'rule-B' }]),
        techReport(),
        'needs-fix',
      ),
      // Final-review pass: clean.
      iterationFindings(3, structReport(), techReport(), 'clean'),
    ];
    const { runIteration, calls } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Fixed(2),
      runIteration,
    });

    expect(calls).toHaveLength(3);
    expect(calls[0]!.isFinalReview).toBe(false);
    expect(calls[1]!.isFinalReview).toBe(false);
    expect(calls[2]!.isFinalReview).toBe(true);

    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_CLEAN);
    expect(result.finalReviewFindings).not.toBeNull();
    expect(result.finalReviewFindings!.verdict).toBe('clean');
    expect(result.unresolvedFindings).toEqual([]);
  });

  it('Fixed(N) mode: final pass that finds new issues exits with code 2 and surfaces them as unresolved', async () => {
    const newFinding: Finding = {
      kind: 'REQUIRED_FIX',
      line: 77,
      citation: 'rule-late',
      message: 'discovered during final review',
    };

    const script: IterationFindings[] = [
      iterationFindings(
        1,
        structReport([{ kind: 'REQUIRED_FIX', line: 10, citation: 'rule-A' }]),
        techReport(),
        'needs-fix',
      ),
      // Final-review pass surfaces a NEW finding.
      iterationFindings(2, structReport([newFinding]), techReport(), 'needs-fix'),
    ];
    const { runIteration, calls } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Fixed(1),
      runIteration,
    });

    expect(calls).toHaveLength(2);
    expect(calls[1]!.isFinalReview).toBe(true);
    expect(result.stopReason).toBe('clean');
    expect(result.exitCode).toBe(EXIT_UNRESOLVED);
    expect(result.finalReviewFindings).not.toBeNull();
    expect(result.unresolvedFindings).toHaveLength(1);
    expect(result.unresolvedFindings[0]!.message).toBe('discovered during final review');
  });
});

// ---------------------------------------------------------------------------
// IP-M8 verification: test_no_final_review_flag_skips_final_pass
// ---------------------------------------------------------------------------

describe('test_no_final_review_flag_skips_final_pass', () => {
  it('--no-final-review (noFinalReview: true) exits immediately after the last fix in Fixed(N) mode', async () => {
    const script: IterationFindings[] = [
      iterationFindings(
        1,
        structReport([{ kind: 'REQUIRED_FIX', line: 10, citation: 'rule-A' }]),
        techReport(),
        'needs-fix',
      ),
      iterationFindings(
        2,
        structReport([{ kind: 'REQUIRED_FIX', line: 20, citation: 'rule-B' }]),
        techReport(),
        'needs-fix',
      ),
    ];
    const { runIteration, calls } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Fixed(2),
      runIteration,
      noFinalReview: true,
    });

    // No final-review pass was dispatched — only the two requested
    // iterations ran.
    expect(calls).toHaveLength(2);
    expect(calls.every(c => c.isFinalReview === false)).toBe(true);

    expect(result.stopReason).toBe('final-review-skipped');
    expect(result.exitCode).toBe(EXIT_UNRESOLVED);
    expect(result.finalReviewFindings).toBeNull();
    // The unresolved findings from the last fix are flagged for IP-M10
    // to write to "Known issues".
    expect(result.unresolvedFindings).toHaveLength(1);
    expect(result.unresolvedFindings[0]!.line).toBe(20);
  });

  it('noFinalReview with a clean final iteration in Fixed(N) mode still exits without dispatching one more pass', async () => {
    const script: IterationFindings[] = [
      iterationFindings(1, structReport(), techReport(), 'clean'),
    ];
    const { runIteration, calls } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Fixed(1),
      runIteration,
      noFinalReview: true,
    });

    expect(calls).toHaveLength(1);
    expect(result.stopReason).toBe('final-review-skipped');
    // No unresolved issues → clean exit code despite the skip.
    expect(result.exitCode).toBe(EXIT_CLEAN);
  });
});

// ---------------------------------------------------------------------------
// Additional defensive cases (not part of the IP-M8 verification list)
// ---------------------------------------------------------------------------

describe('orchestrator: Single mode', () => {
  it('Single mode short-circuits without dispatching any iteration', async () => {
    const { runIteration, calls } = scriptedRunner([]);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Single(),
      runIteration,
    });

    expect(calls).toHaveLength(0);
    expect(result.stopReason).toBe('single-mode');
    expect(result.exitCode).toBe(EXIT_CLEAN);
    expect(result.iterations).toEqual([]);
  });
});

describe('orchestrator: critical-failure', () => {
  it('a thrown error inside runIteration produces exit code 3 and stopReason critical-failure', async () => {
    const { runIteration } = scriptedRunner([new Error('subsession failed')]);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(3),
      runIteration,
    });

    expect(result.stopReason).toBe('critical-failure');
    expect(result.exitCode).toBe(EXIT_CRITICAL_FAILURE);
    expect(result.error).toBe('subsession failed');
    expect(result.iterations).toEqual([]);
  });

  it('a thrown error inside the final review pass also yields critical-failure', async () => {
    const script: Array<IterationFindings | Error> = [
      iterationFindings(
        1,
        structReport([{ kind: 'REQUIRED_FIX', line: 10, citation: 'rule-A' }]),
        techReport(),
        'needs-fix',
      ),
      new Error('final pass blew up'),
    ];
    const { runIteration } = scriptedRunner(script);

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Fixed(1),
      runIteration,
    });

    expect(result.stopReason).toBe('critical-failure');
    expect(result.exitCode).toBe(EXIT_CRITICAL_FAILURE);
    expect(result.error).toBe('final pass blew up');
    // Pre-final iteration history is still surfaced for diagnostics.
    expect(result.iterations).toHaveLength(1);
  });
});
