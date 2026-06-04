/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the IP-M10 iteration-log writer + "Known issues" persistence.
 *
 * Verification tests from IP-M10 in
 * `specs/Public/Iterative-Planning.milestones.org`:
 *
 *   - test_iteration_log_atomic_write
 *   - test_iteration_log_appends_one_entry_per_phase
 *   - test_known_issues_section_appended_correctly
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { promises as fs } from 'node:fs';
import os from 'node:os';
import path from 'node:path';

import {
  appendIterationLogEntry,
  buildKnownIssueEntries,
  detectExistingIterationLog,
  iterationLogPathFor,
  renderIterationLogEntry,
  writeKnownIssues,
  type Finding,
  type IterationFindings,
  type IterationLogEntry,
  type KnownIssueEntry,
  type ReviewerReport,
} from '../src/iterative-planning/index.js';

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

async function makeTempDir(): Promise<string> {
  return fs.mkdtemp(path.join(os.tmpdir(), 'ip-m10-'));
}

async function rmDir(dir: string): Promise<void> {
  await fs.rm(dir, { recursive: true, force: true });
}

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

// ---------------------------------------------------------------------------
// Shared tempdir lifecycle
// ---------------------------------------------------------------------------

let tmp: string;

beforeEach(async () => {
  tmp = await makeTempDir();
});

afterEach(async () => {
  await rmDir(tmp);
});

// ---------------------------------------------------------------------------
// IP-M10 verification: test_iteration_log_atomic_write
// ---------------------------------------------------------------------------

describe('test_iteration_log_atomic_write', () => {
  it('a partial write at <path>.tmp does not affect the existing log', async () => {
    const logPath = path.join(tmp, 'plan.milestones.org.iteration-log.md');

    // First, write a clean log via the public API. This is the
    // pre-existing "good" log that a mid-write crash must not touch.
    await appendIterationLogEntry(logPath, {
      phase: 'Discovery',
      iteration: 0,
      timestamp: '2026-06-04T00:00:00.000Z',
    });
    const before = await fs.readFile(logPath, 'utf8');

    // Simulate a crash mid-write: write a partial/garbage payload to the
    // temp file, then DO NOT rename. The atomic-write contract says
    // `fs.rename` is the commit point; without it the existing log must
    // remain unchanged and visible.
    const tempPath = `${logPath}.tmp`;
    await fs.writeFile(tempPath, 'PARTIAL_GARBAGE_NEVER_RENAMED', 'utf8');

    // The original log must still be the only visible content at logPath.
    const observed = await fs.readFile(logPath, 'utf8');
    expect(observed).toBe(before);
    expect(observed).not.toContain('PARTIAL_GARBAGE_NEVER_RENAMED');

    // The orphan temp file is allowed to exist (the next successful
    // append will overwrite it). Clean up so it doesn't leak into other
    // assertions.
    await fs.unlink(tempPath);

    // A subsequent successful append must still produce a valid log
    // (the orphan temp did not interfere with the next write).
    await appendIterationLogEntry(logPath, {
      phase: 'Draft',
      iteration: 0,
      timestamp: '2026-06-04T00:00:01.000Z',
    });
    const after = await fs.readFile(logPath, 'utf8');
    expect(after).toContain('## Discovery');
    expect(after).toContain('## Draft');
    expect(after).not.toContain('PARTIAL_GARBAGE_NEVER_RENAMED');
  });

  it('the orphan temp file from a crash does not break a subsequent append', async () => {
    const logPath = path.join(tmp, 'crash-recovery.iteration-log.md');
    const tempPath = `${logPath}.tmp`;

    // Pre-seed an orphan temp file from a "crashed" prior process.
    await fs.writeFile(tempPath, 'STALE_CRASH_LEFTOVER', 'utf8');

    await appendIterationLogEntry(logPath, {
      phase: 'Discovery',
      iteration: 0,
      timestamp: '2026-06-04T00:00:00.000Z',
    });

    const content = await fs.readFile(logPath, 'utf8');
    expect(content).toContain('## Discovery');
    expect(content).not.toContain('STALE_CRASH_LEFTOVER');
  });
});

// ---------------------------------------------------------------------------
// IP-M10 verification: test_iteration_log_appends_one_entry_per_phase
// ---------------------------------------------------------------------------

describe('test_iteration_log_appends_one_entry_per_phase', () => {
  it('a 3-iteration session produces exactly 10 entries (Discovery + Draft + 3*(Review+Fix) + Final Review + Report)', async () => {
    const logPath = path.join(tmp, 'session.milestones.org.iteration-log.md');

    const entries: IterationLogEntry[] = [
      { phase: 'Discovery', iteration: 0 },
      { phase: 'Draft', iteration: 0 },
      {
        phase: 'Review',
        iteration: 1,
        findings: iterationFindings(
          1,
          structReport([{ kind: 'REQUIRED_FIX', line: 10, message: 'fix me' }]),
          techReport(),
        ),
      },
      { phase: 'Fix', iteration: 1, note: '1 edit applied.' },
      {
        phase: 'Review',
        iteration: 2,
        findings: iterationFindings(
          2,
          structReport([{ kind: 'REQUIRED_FIX', line: 20, message: 'fix me too' }]),
          techReport(),
        ),
      },
      { phase: 'Fix', iteration: 2, note: '1 edit applied.' },
      {
        phase: 'Review',
        iteration: 3,
        findings: iterationFindings(3, structReport(), techReport(), 'clean'),
      },
      { phase: 'Fix', iteration: 3, note: 'no fixes required.' },
      {
        phase: 'FinalReview',
        iteration: 0,
        findings: iterationFindings(4, structReport(), techReport(), 'clean'),
      },
      { phase: 'Report', iteration: 0, note: 'Session converged on iteration 3.' },
    ];

    for (const entry of entries) {
      await appendIterationLogEntry(logPath, entry);
    }

    const content = await fs.readFile(logPath, 'utf8');

    // Count entries by counting `## ` headings. Each call to
    // appendIterationLogEntry emits exactly one heading.
    const headings = content.match(/^## /gm) ?? [];
    expect(headings.length).toBe(10);

    // Verify the phase headings appear in the expected order.
    const expectedHeadings = [
      '## Discovery',
      '## Draft',
      '## Review 1',
      '## Fix 1',
      '## Review 2',
      '## Fix 2',
      '## Review 3',
      '## Fix 3',
      '## Final Review',
      '## Report',
    ];
    let cursor = 0;
    for (const expected of expectedHeadings) {
      const found = content.indexOf(expected, cursor);
      expect(
        found,
        `expected to find ${expected} at or after offset ${cursor}`,
      ).toBeGreaterThanOrEqual(cursor);
      cursor = found + expected.length;
    }

    // The log file is created with the self-describing header on first
    // write — verify it survives all 10 appends.
    expect(content).toContain('# Iterative-Planning Iteration Log');
  });

  it('renderIterationLogEntry produces stable headings for each phase variant', () => {
    expect(renderIterationLogEntry({ phase: 'Discovery', iteration: 0 })).toContain('## Discovery');
    expect(renderIterationLogEntry({ phase: 'Draft', iteration: 0 })).toContain('## Draft');
    expect(renderIterationLogEntry({ phase: 'Review', iteration: 2 })).toContain('## Review 2');
    expect(renderIterationLogEntry({ phase: 'Fix', iteration: 3 })).toContain('## Fix 3');
    expect(renderIterationLogEntry({ phase: 'FinalReview', iteration: 0 })).toContain(
      '## Final Review',
    );
    expect(renderIterationLogEntry({ phase: 'Report', iteration: 0 })).toContain('## Report');
  });
});

// ---------------------------------------------------------------------------
// IP-M10 verification: test_known_issues_section_appended_correctly
// ---------------------------------------------------------------------------

describe('test_known_issues_section_appended_correctly', () => {
  it('appends a "* Known issues" section before "* References" listing every unresolved finding', async () => {
    const milestonePath = path.join(tmp, 'plan.milestones.org');

    // Seed a representative org-mode milestone file with a References
    // section at the end.
    const seed = [
      '#+TITLE: Sharding plan',
      '',
      '* IP-M1: First milestone',
      '  :PROPERTIES:',
      '  :status: planned',
      '  :END:',
      '',
      '  Some body text.',
      '',
      '* References',
      '',
      '  - spec/foo.md',
      '',
    ].join('\n');
    await fs.writeFile(milestonePath, seed, 'utf8');

    const finding1: Finding = {
      kind: 'REQUIRED_FIX',
      line: 7,
      message: 'milestone is missing dependency declaration',
      citation: 'ah-lib/specs/Milestones-Files.md:42',
    };
    const finding2: Finding = {
      kind: 'FACTUAL_ERROR',
      line: 8,
      message: 'cited symbol does not exist',
      quote: 'crates/ah-cli/src/plan.rs:99',
      citation: 'crates/ah-cli/src/plan.rs',
    };

    const entries: KnownIssueEntry[] = [
      { iteration: 3, role: 'structural-review', finding: finding1, verdict: 'needs-fix' },
      { iteration: 3, role: 'technical-review', finding: finding2, verdict: 'needs-fix' },
    ];

    await writeKnownIssues(milestonePath, entries);

    const content = await fs.readFile(milestonePath, 'utf8');

    // The Known issues section must appear before References.
    const knownIdx = content.indexOf('* Known issues');
    const refsIdx = content.indexOf('* References');
    expect(knownIdx).toBeGreaterThan(0);
    expect(refsIdx).toBeGreaterThan(knownIdx);

    // Every finding's message must appear inside the section.
    const sectionBlock = content.slice(knownIdx, refsIdx);
    expect(sectionBlock).toContain('milestone is missing dependency declaration');
    expect(sectionBlock).toContain('cited symbol does not exist');

    // Each entry's iteration + reviewer role must be tagged.
    expect(sectionBlock).toContain('iteration 3');
    expect(sectionBlock).toContain('structural-review');
    expect(sectionBlock).toContain('technical-review');
    expect(sectionBlock).toContain('REQUIRED_FIX');
    expect(sectionBlock).toContain('FACTUAL_ERROR');

    // The existing milestone content must be preserved verbatim.
    expect(content).toContain('* IP-M1: First milestone');
    expect(content).toContain('  - spec/foo.md');
  });

  it('appends "* Known issues" at end-of-file when no "* References" heading exists', async () => {
    const milestonePath = path.join(tmp, 'no-refs.milestones.org');
    const seed = [
      '#+TITLE: Plan without references',
      '',
      '* IP-M1: Only milestone',
      '  :PROPERTIES:',
      '  :status: planned',
      '  :END:',
      '',
      '  Body.',
      '',
    ].join('\n');
    await fs.writeFile(milestonePath, seed, 'utf8');

    const entries: KnownIssueEntry[] = [
      {
        iteration: 5,
        role: 'structural-review',
        finding: { kind: 'BLOCKER', line: 4, message: 'missing :END:' },
        verdict: 'blocker',
      },
    ];
    await writeKnownIssues(milestonePath, entries);

    const content = await fs.readFile(milestonePath, 'utf8');
    expect(content).toContain('* IP-M1: Only milestone');
    expect(content).toContain('* Known issues');
    expect(content).not.toContain('* References');
    expect(content).toContain('missing :END:');
    expect(content).toContain('iteration 5');
  });

  it('is a no-op when there are no unresolved findings', async () => {
    const milestonePath = path.join(tmp, 'clean.milestones.org');
    const seed = '#+TITLE: Clean plan\n\n* IP-M1: Done\n';
    await fs.writeFile(milestonePath, seed, 'utf8');

    await writeKnownIssues(milestonePath, []);

    const after = await fs.readFile(milestonePath, 'utf8');
    expect(after).toBe(seed);
  });
});

// ---------------------------------------------------------------------------
// Cross-session resume detection
// ---------------------------------------------------------------------------

describe('detectExistingIterationLog', () => {
  it('returns kind: "none" when the log does not exist', async () => {
    const outputPath = path.join(tmp, 'no-such.milestones.org');
    const result = await detectExistingIterationLog(outputPath);
    expect(result.kind).toBe('none');
    expect(result.logPath).toBe(iterationLogPathFor(outputPath));
  });

  it('returns kind: "existing" with size when the log file is present', async () => {
    const outputPath = path.join(tmp, 'has-log.milestones.org');
    await appendIterationLogEntry(iterationLogPathFor(outputPath), {
      phase: 'Discovery',
      iteration: 0,
      timestamp: '2026-06-04T00:00:00.000Z',
    });
    const result = await detectExistingIterationLog(outputPath);
    expect(result.kind).toBe('existing');
    if (result.kind === 'existing') {
      expect(result.size).toBeGreaterThan(0);
      expect(result.logPath).toBe(iterationLogPathFor(outputPath));
    }
  });
});

// ---------------------------------------------------------------------------
// buildKnownIssueEntries — orchestrator-result -> known-issue entries
// ---------------------------------------------------------------------------

describe('buildKnownIssueEntries', () => {
  it('attaches each unresolved finding to its source iteration', () => {
    const finding1: Finding = { kind: 'REQUIRED_FIX', line: 10, message: 'a' };
    const finding2: Finding = { kind: 'FACTUAL_ERROR', line: 20, message: 'b' };

    const iter1 = iterationFindings(1, structReport([finding1]), techReport());
    const iter2 = iterationFindings(2, structReport(), techReport([finding2]));

    const entries = buildKnownIssueEntries({
      iterations: [iter1, iter2],
      finalReviewFindings: null,
      unresolvedFindings: [finding1, finding2],
    });

    expect(entries).toHaveLength(2);
    expect(entries[0]?.iteration).toBe(1);
    expect(entries[0]?.role).toBe('structural-review');
    expect(entries[1]?.iteration).toBe(2);
    expect(entries[1]?.role).toBe('technical-review');
  });
});
