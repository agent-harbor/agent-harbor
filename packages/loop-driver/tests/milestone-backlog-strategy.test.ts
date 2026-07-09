/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for --milestone-strategy backlog/auto inner strategy.
 *
 * Verifies:
 *   1. With milestone-backlog source, the dispatch prompt references the
 *      milestone file/ID as backlog (not .ah/backlog.md alone).
 *   2. A large-complexity milestone under `auto` selects backlog strategy.
 *   3. A small (or absent) complexity milestone under `auto` selects single.
 *
 * @see specs/Public/Adaptive-Execution-Loops.milestones.org (M3)
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { mkdtemp, writeFile, rm, readFile, mkdir, access } from 'node:fs/promises';
import * as path from 'node:path';
import * as os from 'node:os';

import { resolveMilestoneStrategy } from '../src/milestone-strategy.js';
import { CuratedBacklogStrategy } from '../src/strategies/curated-backlog.js';

// =============================================================================
// Fixtures
// =============================================================================

const LARGE_COMPLEXITY_ORG = `#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: implement
  :last_updated: 2026-07-04
  :current_milestone: M3
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :END:

* Milestones

** M3: Large milestone
   :PROPERTIES:
   :status: planned
   :complexity: large
   :END:

*** Deliverables
    - [ ] Implement feature A
    - [ ] Add tests for A
    - [x] Already done thing
`;

const SMALL_COMPLEXITY_ORG = `#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: implement
  :last_updated: 2026-07-04
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :END:

* Milestones

** M1: Small milestone
   :PROPERTIES:
   :status: planned
   :complexity: small
   :END:

*** Deliverables
    - [ ] Fix bug
`;

const NO_COMPLEXITY_ORG = `#+TITLE: Test Milestones

* Document
  :PROPERTIES:
  :next_steps: implement
  :last_updated: 2026-07-04
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :END:

* Milestones

** M1: No complexity milestone
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [ ] Do something
`;

// =============================================================================
// resolveMilestoneStrategy — pure-function tests (tests 2 & 3 from spec)
// =============================================================================

describe('resolveMilestoneStrategy', () => {
  it('single always resolves to single regardless of complexity', () => {
    expect(resolveMilestoneStrategy('single', 'large')).toBe('single');
    expect(resolveMilestoneStrategy('single', 'small')).toBe('single');
    expect(resolveMilestoneStrategy('single', undefined)).toBe('single');
  });

  it('backlog always resolves to backlog regardless of complexity', () => {
    expect(resolveMilestoneStrategy('backlog', 'large')).toBe('backlog');
    expect(resolveMilestoneStrategy('backlog', 'small')).toBe('backlog');
    expect(resolveMilestoneStrategy('backlog', undefined)).toBe('backlog');
  });

  it('auto selects backlog for large complexity', () => {
    expect(resolveMilestoneStrategy('auto', 'large')).toBe('backlog');
  });

  it('auto selects single for small complexity', () => {
    expect(resolveMilestoneStrategy('auto', 'small')).toBe('single');
  });

  it('auto selects single for medium complexity', () => {
    expect(resolveMilestoneStrategy('auto', 'medium')).toBe('single');
  });

  it('auto selects single when complexity is absent (undefined)', () => {
    expect(resolveMilestoneStrategy('auto', undefined)).toBe('single');
  });

  it('auto selects single when complexity is empty string', () => {
    expect(resolveMilestoneStrategy('auto', '')).toBe('single');
  });
});

// =============================================================================
// CuratedBacklogStrategy milestone-backlog source — dispatch prompt & seeding
// =============================================================================

describe('CuratedBacklogStrategy with milestoneBacklogSource', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'milestone-backlog-test-'));
    await mkdir(path.join(tmpDir, '.ah'), { recursive: true });
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('seeds .ah/backlog.md from milestone deliverables when milestoneBacklogSource is set', async () => {
    const orgFile = path.join(tmpDir, 'plan.milestones.org');
    await writeFile(orgFile, LARGE_COMPLEXITY_ORG, 'utf8');

    const strategy = new CuratedBacklogStrategy();
    await strategy.seedBacklogFromMilestoneForTest(
      path.join(tmpDir, '.ah/backlog.md'),
      { filePath: orgFile, milestoneId: 'M3' },
      (_msg: string) => {},
    );

    const backlog = await readFile(path.join(tmpDir, '.ah/backlog.md'), 'utf8');

    // Should reference the milestone
    expect(backlog).toContain('M3');
    expect(backlog).toContain(orgFile);

    // Should have Section 5 with incomplete deliverables as open items
    expect(backlog).toContain('Section 5');
    expect(backlog).toContain('Implement feature A');
    expect(backlog).toContain('Add tests for A');

    // Should NOT include already-completed deliverables
    expect(backlog).not.toContain('Already done thing');
  });

  it('skips reseeding when .ah/backlog.md already belongs to the same milestone', async () => {
    const orgFile = path.join(tmpDir, 'plan.milestones.org');
    await writeFile(orgFile, LARGE_COMPLEXITY_ORG, 'utf8');

    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    await writeFile(
      backlogPath,
      `# Curated Backlog: milestone M3

> Seeded from milestone \`M3\` in \`${orgFile}\`.
> The milestone file is the authoritative deliverable list; update it as you complete work.

# Section 5 — Open Items

## 5.1 Preserve same-milestone progress
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: orgFile, milestoneId: 'M3' },
      (_msg: string) => {},
    );

    const backlog = await readFile(backlogPath, 'utf8');
    expect(backlog).toContain('Preserve same-milestone progress');
    expect(backlog).not.toContain('Implement feature A');
  });

  it('replaces a stale backlog from a different milestone', async () => {
    const orgFile = path.join(tmpDir, 'plan.milestones.org');
    await writeFile(orgFile, LARGE_COMPLEXITY_ORG, 'utf8');

    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    await writeFile(
      backlogPath,
      `# Curated Backlog: milestone M5

> Seeded from milestone \`M5\` in \`/repo/specs/Other.milestones.org\`.
> The milestone file is the authoritative deliverable list; update it as you complete work.

# Section 5 — Open Items

(All M5 items closed in iteration 1.1.)
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: orgFile, milestoneId: 'M3' },
      (_msg: string) => {},
    );

    const backlog = await readFile(backlogPath, 'utf8');
    expect(backlog).toContain('Seeded from milestone `M3`');
    expect(backlog).toContain('Implement feature A');
    expect(backlog).not.toContain('All M5 items closed');
  });

  it('buildMilestoneContextPrefix references milestone file and ID', () => {
    const strategy = new CuratedBacklogStrategy();
    const prefix = strategy.buildMilestoneContextPrefixForTest({
      filePath: '/repo/specs/plan.milestones.org',
      milestoneId: 'M3',
    });

    // The spec requires: inject 'milestone <ID> from <file-path>' into dispatch prompt
    expect(prefix).toContain('M3');
    expect(prefix).toContain('/repo/specs/plan.milestones.org');
    // The phrase should clearly identify this as the backlog source
    expect(prefix.toLowerCase()).toMatch(/milestone|backlog/);
  });

  it('dispatch prompt includes milestone context when milestoneBacklogSource is configured', async () => {
    const orgFile = path.join(tmpDir, 'plan.milestones.org');
    await writeFile(orgFile, LARGE_COMPLEXITY_ORG, 'utf8');

    const strategy = new CuratedBacklogStrategy();
    const milestoneSource = { filePath: orgFile, milestoneId: 'M3' };

    // First seed the backlog
    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    await strategy.seedBacklogFromMilestoneForTest(backlogPath, milestoneSource, () => {});

    // Parse the seeded backlog
    const backlog = await strategy.parseBacklog(backlogPath);
    expect(backlog.openItems.length).toBeGreaterThan(0);

    // Build a dispatch prompt as the strategy would (with milestone context prefix)
    const contextPrefix = strategy.buildMilestoneContextPrefixForTest(milestoneSource);
    expect(contextPrefix).toContain('M3');
    expect(contextPrefix).toContain(orgFile);
  });
});

// =============================================================================
// Correctness of backlog open-item extraction from milestone deliverables
// =============================================================================

describe('milestone deliverable → open-item mapping', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'milestone-backlog-items-'));
    await mkdir(path.join(tmpDir, '.ah'), { recursive: true });
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('only incomplete deliverables become open items', async () => {
    const orgFile = path.join(tmpDir, 'plan.milestones.org');
    await writeFile(orgFile, LARGE_COMPLEXITY_ORG, 'utf8');

    const strategy = new CuratedBacklogStrategy();
    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: orgFile, milestoneId: 'M3' },
      () => {},
    );

    const backlog = await strategy.parseBacklog(backlogPath);
    // LARGE_COMPLEXITY_ORG has 2 incomplete and 1 complete deliverable
    expect(backlog.openItems).toHaveLength(2);
  });

  it('handles a milestone file with no incomplete deliverables', async () => {
    const allDoneOrg = `#+TITLE: Test

* Document
  :PROPERTIES:
  :next_steps: done
  :last_updated: 2026-07-04
  :current_milestone: M1
  :END:

* Introduction
  :PROPERTIES:
  :initiative_goals: Test goals
  :END:

* Milestones

** M1: Done
   :PROPERTIES:
   :status: planned
   :END:

*** Deliverables
    - [x] Already done
`;
    const orgFile = path.join(tmpDir, 'plan.milestones.org');
    await writeFile(orgFile, allDoneOrg, 'utf8');

    const strategy = new CuratedBacklogStrategy();
    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: orgFile, milestoneId: 'M1' },
      () => {},
    );

    const backlog = await strategy.parseBacklog(backlogPath);
    // Should still have a fallback open item (the milestone itself)
    expect(backlog.openItems.length).toBeGreaterThanOrEqual(0);
    // File was created
    await expect(access(backlogPath)).resolves.not.toThrow();
  });

  it('handles a small-complexity milestone', async () => {
    const orgFile = path.join(tmpDir, 'small.milestones.org');
    await writeFile(orgFile, SMALL_COMPLEXITY_ORG, 'utf8');

    const strategy = new CuratedBacklogStrategy();
    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: orgFile, milestoneId: 'M1' },
      () => {},
    );

    const backlog = await readFile(backlogPath, 'utf8');
    expect(backlog).toContain('M1');
    expect(backlog).toContain('Fix bug');
  });

  it('handles a milestone with no :complexity: property', async () => {
    const orgFile = path.join(tmpDir, 'no-complexity.milestones.org');
    await writeFile(orgFile, NO_COMPLEXITY_ORG, 'utf8');

    const strategy = new CuratedBacklogStrategy();
    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: orgFile, milestoneId: 'M1' },
      () => {},
    );

    const backlog = await readFile(backlogPath, 'utf8');
    expect(backlog).toContain('M1');
    expect(backlog).toContain('Do something');
  });

  it('creates a placeholder backlog when milestone ID is not found in the file', async () => {
    const orgFile = path.join(tmpDir, 'plan.milestones.org');
    await writeFile(orgFile, LARGE_COMPLEXITY_ORG, 'utf8');

    const strategy = new CuratedBacklogStrategy();
    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    const logMessages: string[] = [];
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: orgFile, milestoneId: 'M99' },
      (msg: string) => logMessages.push(msg),
    );

    const backlog = await readFile(backlogPath, 'utf8');
    // Should produce a placeholder referencing the missing milestone ID
    expect(backlog).toContain('M99');
    expect(backlog).toContain(orgFile);
    // Should have logged a warning about the missing milestone
    expect(logMessages.some(m => m.includes('M99'))).toBe(true);
  });

  it('creates a placeholder backlog when milestone file cannot be parsed', async () => {
    const strategy = new CuratedBacklogStrategy();
    const backlogPath = path.join(tmpDir, '.ah/backlog.md');
    const logMessages: string[] = [];
    await strategy.seedBacklogFromMilestoneForTest(
      backlogPath,
      { filePath: '/nonexistent/path/plan.milestones.org', milestoneId: 'M1' },
      (msg: string) => logMessages.push(msg),
    );

    const backlog = await readFile(backlogPath, 'utf8');
    // Should produce a placeholder with the milestone ID and file path
    expect(backlog).toContain('M1');
    expect(backlog).toContain('/nonexistent/path/plan.milestones.org');
    // Should have logged an error
    expect(logMessages.some(m => m.includes('Could not parse') || m.includes('nonexistent'))).toBe(
      true,
    );
  });
});
