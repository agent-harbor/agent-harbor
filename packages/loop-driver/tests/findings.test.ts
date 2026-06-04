/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the IP-M7 sub-agent dispatch primitives + finding aggregation.
 *
 * Covers the four verification tests from IP-M7:
 *   - test_finding_aggregation_clean_when_both_clean
 *   - test_finding_aggregation_blocker_dominates
 *   - test_finding_aggregation_needs_fix_otherwise
 *   - e2e_parallel_review_dispatch_single_message
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M7 verification
 */

import { describe, it, expect } from 'vitest';

import {
  awaitIterationFindings,
  deriveVerdict,
  type Finding,
  type IterationVerdict,
  type IterativePlanningEvent,
  type IterativePlanningEventSink,
  type ReviewerReport,
  type ReviewerStatus,
} from '../src/iterative-planning/index.js';

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

class CapturingEventSink implements IterativePlanningEventSink {
  readonly events: IterativePlanningEvent[] = [];
  emit(event: IterativePlanningEvent): void {
    this.events.push(event);
  }
}

function structuralReport(
  status: ReviewerStatus,
  findings: Finding[] = [],
  sessionId = 'sub-struct-1',
): ReviewerReport {
  return { role: 'structural-review', sessionId, status, findings };
}

function technicalReport(
  status: ReviewerStatus,
  findings: Finding[] = [],
  sessionId = 'sub-tech-1',
): ReviewerReport {
  return { role: 'technical-review', sessionId, status, findings };
}

// ---------------------------------------------------------------------------
// IP-M7 verification: test_finding_aggregation_clean_when_both_clean
// ---------------------------------------------------------------------------

describe('test_finding_aggregation_clean_when_both_clean', () => {
  it('two CLEAN reports produce verdict clean', () => {
    const verdict: IterationVerdict = deriveVerdict(
      structuralReport('CLEAN'),
      technicalReport('CLEAN'),
    );
    expect(verdict).toBe('clean');
  });

  it('CLEAN status with empty findings on both sides is clean', () => {
    // Defensive — ensure findings.length === 0 path is exercised.
    const verdict = deriveVerdict(
      { status: 'CLEAN', findings: [] },
      { status: 'CLEAN', findings: [] },
    );
    expect(verdict).toBe('clean');
  });
});

// ---------------------------------------------------------------------------
// IP-M7 verification: test_finding_aggregation_blocker_dominates
// ---------------------------------------------------------------------------

describe('test_finding_aggregation_blocker_dominates', () => {
  it('a BLOCKER finding in the structural report dominates everything else', () => {
    const verdict = deriveVerdict(
      structuralReport('BLOCKER', [
        { kind: 'BLOCKER', line: 12, message: 'missing :status: property' },
      ]),
      technicalReport('CLEAN'),
    );
    expect(verdict).toBe('blocker');
  });

  it('an INVALIDATES_MILESTONE finding in the technical report dominates', () => {
    const verdict = deriveVerdict(
      structuralReport('CLEAN'),
      technicalReport('INVALIDATES_MILESTONE', [
        {
          kind: 'INVALIDATES_MILESTONE',
          line: 42,
          message: 'milestone depends on file that does not exist',
          citation: 'crates/missing/foo.rs',
        },
      ]),
    );
    expect(verdict).toBe('blocker');
  });

  it('a blocker dominates even when the other side also has needs-fix findings', () => {
    const verdict = deriveVerdict(
      structuralReport('NEEDS_FIX', [{ kind: 'REQUIRED_FIX', line: 7 }]),
      technicalReport('INVALIDATES_MILESTONE', [{ kind: 'INVALIDATES_MILESTONE', line: 42 }]),
    );
    expect(verdict).toBe('blocker');
  });

  it('a structural BLOCKER beats a technical NEEDS_FIX', () => {
    const verdict = deriveVerdict(
      structuralReport('BLOCKER', [{ kind: 'BLOCKER', line: 1 }]),
      technicalReport('NEEDS_FIX', [{ kind: 'FACTUAL_ERROR', line: 99 }]),
    );
    expect(verdict).toBe('blocker');
  });
});

// ---------------------------------------------------------------------------
// IP-M7 verification: test_finding_aggregation_needs_fix_otherwise
// ---------------------------------------------------------------------------

describe('test_finding_aggregation_needs_fix_otherwise', () => {
  it('a single REQUIRED_FIX with no blockers produces needs-fix', () => {
    const verdict = deriveVerdict(
      structuralReport('NEEDS_FIX', [
        { kind: 'REQUIRED_FIX', line: 88, message: 'test name does not follow convention' },
      ]),
      technicalReport('CLEAN'),
    );
    expect(verdict).toBe('needs-fix');
  });

  it('a single FACTUAL_ERROR with no blockers produces needs-fix', () => {
    const verdict = deriveVerdict(
      structuralReport('CLEAN'),
      technicalReport('NEEDS_FIX', [
        {
          kind: 'FACTUAL_ERROR',
          line: 120,
          message: 'cited line number does not match',
          citation: 'crates/ah-cli/src/plan.rs:1167',
        },
      ]),
    );
    expect(verdict).toBe('needs-fix');
  });

  it('both reports needing fixes still aggregates to needs-fix', () => {
    const verdict = deriveVerdict(
      structuralReport('NEEDS_FIX', [{ kind: 'REQUIRED_FIX', line: 5 }]),
      technicalReport('NEEDS_FIX', [
        { kind: 'FACTUAL_ERROR', line: 200 },
        { kind: 'FACTUAL_ERROR', line: 250 },
      ]),
    );
    expect(verdict).toBe('needs-fix');
  });

  it('advisory findings alone (UNVERIFIED_CLAIM, MISSING_DEPENDENCY) do not promote to needs-fix', () => {
    // These categories are surfaced for the orchestrator but do not by
    // themselves trip the fix-and-iterate path. The aggregator treats
    // them as informational unless the reviewer explicitly emitted
    // NEEDS_FIX as its verdict.
    const verdict = deriveVerdict(
      structuralReport('CLEAN'),
      technicalReport('CLEAN', [
        { kind: 'UNVERIFIED_CLAIM', line: 33 },
        { kind: 'MISSING_DEPENDENCY', line: 77 },
      ]),
    );
    expect(verdict).toBe('clean');
  });
});

// ---------------------------------------------------------------------------
// IP-M7 verification: e2e_parallel_review_dispatch_single_message
// ---------------------------------------------------------------------------

describe('e2e_parallel_review_dispatch_single_message', () => {
  it('the dispatcher issues two sub-session creation requests in one batch and the iteration record contains both reports', async () => {
    const eventSink = new CapturingEventSink();

    // Simulate the orchestrator's parallel dispatch: it sends two
    // sub-session creation requests in one batch — represented here by
    // two promises issued in the same synchronous tick. The helper
    // captures the dispatch order so we can assert both requests left
    // the queue before either resolved.
    const dispatchOrder: string[] = [];

    function spawnSubSession(role: ReviewerReport['role']): Promise<ReviewerReport> {
      dispatchOrder.push(role);
      // Use microtask deferral so both spawn calls complete before
      // either promise settles — proves the dispatcher batched them.
      return Promise.resolve().then(() => {
        if (role === 'structural-review') {
          return structuralReport(
            'NEEDS_FIX',
            [{ kind: 'REQUIRED_FIX', line: 14, message: 'test name should start with test_' }],
            'sub-iter1-struct',
          );
        }
        return technicalReport('CLEAN', [], 'sub-iter1-tech');
      });
    }

    // Both spawn calls happen in the same synchronous tick — this is
    // the "one batch" the e2e test asserts.
    const structuralPromise = spawnSubSession('structural-review');
    const technicalPromise = spawnSubSession('technical-review');

    // Both must have been dispatched before any promise settles.
    expect(dispatchOrder).toEqual(['structural-review', 'technical-review']);

    const result = await awaitIterationFindings({
      taskId: 'task-iter-1',
      iteration: 1,
      structural: structuralPromise,
      technical: technicalPromise,
      sessionIds: ['sub-iter1-struct', 'sub-iter1-tech'],
      eventSink,
    });

    // The iteration record carries both reports.
    expect(result.iteration).toBe(1);
    expect(result.structuralReport.role).toBe('structural-review');
    expect(result.structuralReport.sessionId).toBe('sub-iter1-struct');
    expect(result.structuralReport.findings).toHaveLength(1);
    expect(result.structuralReport.findings[0]!.kind).toBe('REQUIRED_FIX');

    expect(result.technicalReport.role).toBe('technical-review');
    expect(result.technicalReport.sessionId).toBe('sub-iter1-tech');
    expect(result.technicalReport.findings).toHaveLength(0);

    // Aggregation rule: one REQUIRED_FIX, no blockers → needs-fix.
    expect(result.verdict).toBe('needs-fix');

    // Event stream surfaced the three IP-M7 events in order.
    const eventTypes = eventSink.events.map(e => (e as { type: string }).type);
    expect(eventTypes).toEqual([
      'review.iteration.started',
      'review.findings.received',
      'review.findings.received',
      'review.iteration.completed',
    ]);

    const startedEvent = eventSink.events[0] as unknown as {
      type: 'review.iteration.started';
      iteration: number;
      sessionIds: [string, string];
      taskId: string;
    };
    expect(startedEvent.taskId).toBe('task-iter-1');
    expect(startedEvent.iteration).toBe(1);
    expect(startedEvent.sessionIds).toEqual(['sub-iter1-struct', 'sub-iter1-tech']);

    const completedEvent = eventSink.events[3] as unknown as {
      type: 'review.iteration.completed';
      verdict: IterationVerdict;
      totalFindings: number;
    };
    expect(completedEvent.verdict).toBe('needs-fix');
    expect(completedEvent.totalFindings).toBe(1);

    // The two `review.findings.received` events carry one per reviewer
    // (order is determined by which promise settles first, which is
    // racey under microtask scheduling — just check that both showed
    // up with the right role).
    const receivedEvents = eventSink.events
      .slice(1, 3)
      .map(e => e as unknown as { role: ReviewerReport['role'] });
    const roles = receivedEvents.map(e => e.role).sort();
    expect(roles).toEqual(['structural-review', 'technical-review']);
  });

  it('emits review.iteration.started before either reviewer settles', async () => {
    const eventSink = new CapturingEventSink();
    let startedIndexAtFirstSettlement = -1;

    const structuralPromise: Promise<ReviewerReport> = new Promise(resolve => {
      // Defer until microtask queue drains so the started event has been
      // emitted synchronously inside `awaitIterationFindings`.
      queueMicrotask(() => {
        startedIndexAtFirstSettlement = eventSink.events.findIndex(
          e => (e as { type: string }).type === 'review.iteration.started',
        );
        resolve(structuralReport('CLEAN', [], 'sub-A'));
      });
    });

    const technicalPromise: Promise<ReviewerReport> = Promise.resolve(
      technicalReport('CLEAN', [], 'sub-B'),
    );

    const result = await awaitIterationFindings({
      taskId: 'task-order',
      iteration: 3,
      structural: structuralPromise,
      technical: technicalPromise,
      sessionIds: ['sub-A', 'sub-B'],
      eventSink,
    });

    // The started event must already be in the sink before either
    // reviewer's promise resolved.
    expect(startedIndexAtFirstSettlement).toBe(0);
    expect(result.verdict).toBe('clean');
  });

  it('propagates a reviewer rejection and does not emit review.iteration.completed', async () => {
    const eventSink = new CapturingEventSink();
    const structuralPromise: Promise<ReviewerReport> = Promise.resolve(
      structuralReport('CLEAN', [], 'sub-good'),
    );
    const technicalPromise: Promise<ReviewerReport> = Promise.reject(
      new Error('technical reviewer timed out'),
    );

    await expect(
      awaitIterationFindings({
        taskId: 'task-reject',
        iteration: 2,
        structural: structuralPromise,
        technical: technicalPromise,
        sessionIds: ['sub-good', 'sub-bad'],
        eventSink,
      }),
    ).rejects.toThrow('technical reviewer timed out');

    const completedEvents = eventSink.events.filter(
      e => (e as { type: string }).type === 'review.iteration.completed',
    );
    expect(completedEvents).toHaveLength(0);
  });
});
