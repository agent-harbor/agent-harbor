/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the IP-M9 trust-but-verify primitives: `verify_claim`,
 * `apply_edit`, edit conflict handling, and the rejected-finding entry on
 * the iteration log.
 *
 * Verification tests from IP-M9 in
 * `specs/Public/Iterative-Planning.milestones.org`:
 *
 *   - e2e_orchestrator_verifies_factual_claims
 *   - test_rejected_finding_appears_in_iteration_log
 *   - test_edit_conflict_aborts_iteration_cleanly
 */

import { mkdtemp, readFile, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';

import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import {
  EditConflictError,
  EXIT_CRITICAL_FAILURE,
  OrchestratorIterationMode,
  applyEdit,
  createClaimVerifier,
  runOrchestratorLoop,
  verifyClaim,
  type ClaimVerification,
  type Finding,
  type IterationFindings,
  type RejectedFinding,
  type ReviewerReport,
  type RunIterationFn,
  type UnifiedDiff,
} from '../src/iterative-planning/index.js';

// ---------------------------------------------------------------------------
// Test fixtures
// ---------------------------------------------------------------------------

/**
 * Synthetic `foo.rs` content used in the e2e verification test. Line 42
 * carries a known marker so the test can assert the orchestrator sees the
 * actual ground truth rather than the reviewer's claim.
 */
const FOO_RS_LINES: string[] = (() => {
  const lines: string[] = [];
  for (let i = 1; i <= 60; i += 1) {
    if (i === 42) {
      lines.push('pub fn the_actual_function_name() -> Result<(), Error> {');
    } else {
      lines.push(`// filler line ${i}`);
    }
  }
  return lines;
})();
const FOO_RS_CONTENT = FOO_RS_LINES.join('\n') + '\n';

let tmpRepoRoot: string;

beforeEach(async () => {
  tmpRepoRoot = await mkdtemp(join(tmpdir(), 'ip-m9-verify-'));
});

afterEach(async () => {
  // Best-effort cleanup; node tmpdir cleanup is not load-bearing for
  // correctness.
  const { rm } = await import('node:fs/promises');
  await rm(tmpRepoRoot, { recursive: true, force: true });
});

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

// ---------------------------------------------------------------------------
// IP-M9 verification: e2e_orchestrator_verifies_factual_claims
// ---------------------------------------------------------------------------

describe('e2e_orchestrator_verifies_factual_claims', () => {
  it('dispatches verify_claim against the cited location and receives the actual content', async () => {
    await writeFile(join(tmpRepoRoot, 'foo.rs'), FOO_RS_CONTENT, 'utf8');

    // Synthetic technical-reviewer finding citing foo.rs:42 with a claim
    // about that line's content.
    const reviewerClaim = 'foo.rs:42 declares fn old_misremembered_name';
    const finding: Finding = {
      kind: 'FACTUAL_ERROR',
      citation: 'foo.rs:42',
      line: 42,
      quote: 'fn old_misremembered_name',
      message: reviewerClaim,
    };

    // The orchestrator (in IP-M9, the per-iteration callback owns this
    // step) dispatches verify_claim against the cited location BEFORE
    // deciding whether to apply.
    const verify = createClaimVerifier({ repoRoot: tmpRepoRoot });

    let dispatchedVerification: ClaimVerification | null = null;
    const runIteration: RunIterationFn = async ({ iteration }) => {
      // Reviewer report carries the synthetic finding (held in the
      // technical reviewer's report on the path the orchestrator
      // dispatches against in production); rebuilt here for shape but
      // not used in the simplified return below.
      const structural = structReport();

      // Trust-but-verify: dispatch verify_claim against the reviewer's
      // citation before propagating.
      dispatchedVerification = await verify({
        file: 'foo.rs',
        line: finding.line!,
      });

      // The orchestrator compares ground truth against the reviewer's
      // claim. They differ → finding is rejected.
      const rejected: RejectedFinding[] = [];
      if (
        dispatchedVerification.content !== null &&
        !dispatchedVerification.content.includes(finding.quote!)
      ) {
        rejected.push({
          finding,
          reviewerClaim,
          groundTruth: dispatchedVerification.content,
          reason: 'reviewer cited a function name that does not appear at the cited location',
        });
      }

      // With the finding rejected we report clean for this iteration so
      // the loop terminates cleanly and we can assert on the result.
      return {
        iteration,
        structuralReport: structural,
        technicalReport: techReport(),
        verdict: 'clean',
        rejectedFindings: rejected,
      };
    };

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(3),
      runIteration,
    });

    // verify_claim ran against the exact cited location and returned the
    // actual ground-truth line.
    expect(dispatchedVerification).not.toBeNull();
    expect(dispatchedVerification!.citation.file).toBe('foo.rs');
    expect(dispatchedVerification!.citation.line).toBe(42);
    expect(dispatchedVerification!.content).toBe(
      'pub fn the_actual_function_name() -> Result<(), Error> {',
    );

    // The orchestrator decided NOT to apply because verification
    // contradicted the reviewer's claim.
    expect(result.iterations).toHaveLength(1);
    expect(result.iterations[0]!.rejectedFindings).toHaveLength(1);
    expect(result.iterations[0]!.rejectedFindings![0]!.finding).toEqual(finding);
  });

  it('verifyClaim returns null content + error when the file does not exist', async () => {
    const result = await verifyClaim(
      { file: 'does-not-exist.rs', line: 1 },
      { repoRoot: tmpRepoRoot },
    );
    expect(result.content).toBeNull();
    expect(result.error).toMatch(/failed to read does-not-exist\.rs/);
  });

  it('verifyClaim returns the requested line range when endLine is set', async () => {
    await writeFile(join(tmpRepoRoot, 'foo.rs'), FOO_RS_CONTENT, 'utf8');
    const result = await verifyClaim(
      { file: 'foo.rs', line: 41, endLine: 43 },
      { repoRoot: tmpRepoRoot },
    );
    expect(result.content).toBe(
      [
        '// filler line 41',
        'pub fn the_actual_function_name() -> Result<(), Error> {',
        '// filler line 43',
      ].join('\n'),
    );
  });

  it('verifyClaim returns the whole file when no line is supplied', async () => {
    await writeFile(join(tmpRepoRoot, 'foo.rs'), 'whole-file-content\n', 'utf8');
    const result = await verifyClaim({ file: 'foo.rs' }, { repoRoot: tmpRepoRoot });
    expect(result.content).toBe('whole-file-content\n');
  });

  it('verifyClaim flags an out-of-range line with a clear error', async () => {
    await writeFile(join(tmpRepoRoot, 'foo.rs'), 'a\nb\nc\n', 'utf8');
    const result = await verifyClaim({ file: 'foo.rs', line: 99 }, { repoRoot: tmpRepoRoot });
    expect(result.content).toBeNull();
    expect(result.error).toMatch(/line 99 is out of range/);
  });
});

// ---------------------------------------------------------------------------
// IP-M9 verification: test_rejected_finding_appears_in_iteration_log
// ---------------------------------------------------------------------------

describe('test_rejected_finding_appears_in_iteration_log', () => {
  it('records the rejection with reviewer claim, ground truth, and reasoning', async () => {
    await writeFile(join(tmpRepoRoot, 'foo.rs'), FOO_RS_CONTENT, 'utf8');

    const reviewerClaim =
      "line 42 declares fn old_misremembered_name (reviewer's drifted citation)";
    const groundTruthExpected = 'pub fn the_actual_function_name() -> Result<(), Error> {';

    const finding: Finding = {
      kind: 'FACTUAL_ERROR',
      citation: 'foo.rs:42',
      line: 42,
      quote: 'fn old_misremembered_name',
      message: reviewerClaim,
    };

    const verify = createClaimVerifier({ repoRoot: tmpRepoRoot });

    const runIteration: RunIterationFn = async ({ iteration }) => {
      const verification = await verify({ file: 'foo.rs', line: 42 });
      const rejected: RejectedFinding[] = [
        {
          finding,
          reviewerClaim,
          groundTruth: verification.content ?? '',
          reason:
            'reviewer said the line declares old_misremembered_name; ' +
            'ground truth shows the_actual_function_name; finding rejected',
        },
      ];
      return {
        iteration,
        structuralReport: structReport(),
        technicalReport: techReport(),
        verdict: 'clean',
        rejectedFindings: rejected,
      };
    };

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(3),
      runIteration,
    });

    expect(result.iterations).toHaveLength(1);
    const log = result.iterations[0]!.rejectedFindings;
    expect(log).toBeDefined();
    expect(log).toHaveLength(1);

    const entry = log![0]!;
    expect(entry.finding).toEqual(finding);
    expect(entry.reviewerClaim).toBe(reviewerClaim);
    expect(entry.groundTruth).toBe(groundTruthExpected);
    expect(entry.reason).toMatch(/finding rejected/);
    expect(entry.reason).toMatch(/ground truth/);
  });
});

// ---------------------------------------------------------------------------
// IP-M9 verification: test_edit_conflict_aborts_iteration_cleanly
// ---------------------------------------------------------------------------

describe('test_edit_conflict_aborts_iteration_cleanly', () => {
  it('applyEdit throws EditConflictError when the pre-image does not match', async () => {
    const path = join(tmpRepoRoot, 'plan.md');
    await writeFile(
      path,
      ['line one', 'line two (CURRENT)', 'line three'].join('\n') + '\n',
      'utf8',
    );

    const diff: UnifiedDiff = {
      file: 'plan.md',
      startLine: 2,
      // Pre-image does NOT match what the file actually contains at line 2
      // — someone modified `plan.md` out-of-band since the orchestrator
      // last read it.
      preImage: ['line two (STALE EXPECTATION)'],
      postImage: ['line two (NEW)'],
    };

    let captured: unknown = null;
    try {
      await applyEdit(diff, { repoRoot: tmpRepoRoot });
    } catch (err) {
      captured = err;
    }

    expect(captured).toBeInstanceOf(EditConflictError);
    const conflict = captured as EditConflictError;
    expect(conflict.file).toBe('plan.md');
    expect(conflict.startLine).toBe(2);
    expect(conflict.endLine).toBe(2);
    expect(conflict.expected).toEqual(['line two (STALE EXPECTATION)']);
    expect(conflict.actual).toEqual(['line two (CURRENT)']);
    // The error message must mention the file path and the mismatched
    // line range so the iteration's failure surface is actionable.
    expect(conflict.message).toContain('plan.md');
    expect(conflict.message).toMatch(/lines 2-2/);

    // The file on disk remains unchanged because applyEdit aborted before
    // writing.
    const after = await readFile(path, 'utf8');
    expect(after).toContain('line two (CURRENT)');
    expect(after).not.toContain('line two (NEW)');
  });

  it('aborts the iteration with critical-failure exit code when a conflict propagates from runIteration', async () => {
    const path = join(tmpRepoRoot, 'plan.md');
    await writeFile(path, ['alpha', 'beta', 'gamma'].join('\n') + '\n', 'utf8');

    // The orchestrator's per-iteration callback tries to apply an edit
    // whose pre-image is stale. The EditConflictError propagates out of
    // the callback; the orchestrator catches it and exits with
    // EXIT_CRITICAL_FAILURE, marking the iteration as failed in the
    // event stream / OrchestratorResult.
    const runIteration: RunIterationFn = async () => {
      await applyEdit(
        {
          file: 'plan.md',
          startLine: 2,
          preImage: ['DELTA-not-beta'],
          postImage: ['beta-fixed'],
        },
        { repoRoot: tmpRepoRoot },
      );
      // Unreached.
      return {
        iteration: 1,
        structuralReport: structReport(),
        technicalReport: techReport(),
        verdict: 'clean',
      } satisfies IterationFindings;
    };

    const result = await runOrchestratorLoop({
      mode: OrchestratorIterationMode.Auto(3),
      runIteration,
    });

    expect(result.stopReason).toBe('critical-failure');
    expect(result.exitCode).toBe(EXIT_CRITICAL_FAILURE);
    expect(result.error).toBeDefined();
    expect(result.error).toContain('plan.md');
    expect(result.error).toMatch(/lines 2-2/);

    // The file on disk remains unchanged.
    const after = await readFile(path, 'utf8');
    expect(after).toBe(['alpha', 'beta', 'gamma'].join('\n') + '\n');
  });

  it('applyEdit successfully rewrites the file when the pre-image matches', async () => {
    const path = join(tmpRepoRoot, 'plan.md');
    await writeFile(path, ['alpha', 'beta', 'gamma'].join('\n') + '\n', 'utf8');

    const result = await applyEdit(
      {
        file: 'plan.md',
        startLine: 2,
        preImage: ['beta'],
        postImage: ['beta-revised', 'beta-revised-line-2'],
      },
      { repoRoot: tmpRepoRoot },
    );

    expect(result.applied).toBe(true);
    expect(result.newContent).toBe(
      ['alpha', 'beta-revised', 'beta-revised-line-2', 'gamma'].join('\n') + '\n',
    );

    // The file's content on disk matches the returned newContent so the
    // next iteration can read it back without going through the loop
    // driver again.
    const after = await readFile(path, 'utf8');
    expect(after).toBe(result.newContent);
  });

  it('applyEdit supports pure-deletion edits (empty postImage)', async () => {
    const path = join(tmpRepoRoot, 'plan.md');
    await writeFile(path, ['keep', 'drop', 'keep'].join('\n') + '\n', 'utf8');

    const result = await applyEdit(
      {
        file: 'plan.md',
        startLine: 2,
        preImage: ['drop'],
        postImage: [],
      },
      { repoRoot: tmpRepoRoot },
    );

    expect(result.newContent).toBe(['keep', 'keep'].join('\n') + '\n');
  });

  it('applyEdit supports pure-insertion edits (empty preImage)', async () => {
    const path = join(tmpRepoRoot, 'plan.md');
    await writeFile(path, ['alpha', 'gamma'].join('\n') + '\n', 'utf8');

    const result = await applyEdit(
      {
        file: 'plan.md',
        startLine: 2,
        preImage: [],
        postImage: ['beta'],
      },
      { repoRoot: tmpRepoRoot },
    );

    expect(result.newContent).toBe(['alpha', 'beta', 'gamma'].join('\n') + '\n');
  });
});
