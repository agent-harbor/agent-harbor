/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the Curated Backlog Loop strategy. The hot spot is the backlog
 * parser — section detection, open-item extraction, and iteration-number
 * tracking — since the rest of the strategy is plumbing around it.
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { mkdtemp, writeFile, rm, readFile, access, mkdir } from 'node:fs/promises';
import * as path from 'node:path';
import * as os from 'node:os';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { SessionEventCollectionTimeoutError } from '@agent-harbor/sse-client';

import {
  CuratedBacklogStrategy,
  collectSessionEventsWithStatusFallback,
} from '../src/strategies/curated-backlog.js';
import { renderCuratedBacklogPrompt } from '../src/prompts/curated-backlog-prompt.js';
import { getStrategy, isStrategyImplemented } from '../src/strategies/index.js';

const execFileAsync = promisify(execFile);

describe('CuratedBacklogStrategy.parseBacklog', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'curated-backlog-test-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('parses mission, open items, and iteration numbers from a fresh backlog', async () => {
    const backlogPath = path.join(tmpDir, 'backlog.md');
    await writeFile(
      backlogPath,
      `# Curated Backlog: bug_hunt

# Section 0 — Mission

Sweep the auth module for vulnerabilities.

STATUS: in_progress.

# Section 5 — Open Items

## 5.1 Audit token validation

Look for missing nonce checks. Worked example: commit \`abc1234\` shows the
right pattern.
Leverage: high.

## 5.2 Audit session expiry

Enumerate all session-creation sites.
Leverage: medium.

# Iterations

## 1.1 First sweep — entry-point coverage

Closed by commits \`def5678\`, \`ghi9012\`. 3/3 entry points covered.

## 1.2 Token expiry follow-up

Closed by commit \`jkl3456\`.
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const parsed = await strategy.parseBacklog(backlogPath);

    expect(parsed.mission).toContain('Sweep the auth module');
    expect(parsed.mission).toContain('STATUS: in_progress.');
    expect(parsed.openItems).toHaveLength(2);
    expect(parsed.openItems[0]?.id).toBe('5.1');
    expect(parsed.openItems[0]?.title).toBe('Audit token validation');
    expect(parsed.openItems[0]?.workedExampleSha).toBe('abc1234');
    expect(parsed.openItems[1]?.id).toBe('5.2');
    expect(parsed.openItems[1]?.workedExampleSha).toBeUndefined();

    expect(parsed.highestIterationNumber).toBe(2);
    expect(parsed.recentIterationNumbers).toEqual(['1.2', '1.1']);
  });

  it('treats an empty section 5 as mission complete (no open items)', async () => {
    const backlogPath = path.join(tmpDir, 'backlog.md');
    await writeFile(
      backlogPath,
      `# Curated Backlog: lint_cleanup

# Section 0 — Mission

Drive lint to clean.

# Section 5 — Open Items

# Iterations

## 1.1 All warnings closed

Closed by commit \`zzz9999\`. lint exits 0.
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const parsed = await strategy.parseBacklog(backlogPath);

    expect(parsed.openItems).toHaveLength(0);
    expect(parsed.highestIterationNumber).toBe(1);
  });

  it('parses the plain-text "5. NEXT STEPS / OPEN ITEMS" format used by external handoff docs', async () => {
    const backlogPath = path.join(tmpDir, 'plain.txt');
    await writeFile(
      backlogPath,
      `=====
0. MISSION
=====

Drain the migration backlog.

=====
5. NEXT STEPS / OPEN ITEMS
=====

5.1 GUI failures with high-leverage fixes
-----------------------------------------

Fix the panel that's blocking 3 tests.

5.2 GUI failures requiring deeper product work
----------------------------------------------

(a) Sub-item — 3 tests
(b) Sub-item — 2 tests

5.3 App shell beyond the per-panel views
-----------------------------------------------

Body text here.

5.7 reload_reconnect (web mode) — CLOSED in 1.37
------------------------------------------------

Closed by 1.37.

=====
6. COMMANDS REFERENCE
=====

Some other content here.

1.31 Earlier iteration entry
1.32 Later iteration entry
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const parsed = await strategy.parseBacklog(backlogPath);

    // 5.1, 5.2, 5.3 should be picked up. 5.7 is CLOSED — must be skipped.
    // Sub-items 5.2(a) and 5.2(b) must NOT count as top-level items.
    const ids = parsed.openItems.map(i => i.id);
    expect(ids).toEqual(['5.1', '5.2', '5.3']);
    expect(parsed.highestIterationNumber).toBe(32);
    expect(parsed.recentIterationNumbers).toEqual(['1.32', '1.31']);
    expect(parsed.mission).toContain('Drain the migration backlog.');
  });

  it('returns 0 highestIterationNumber when no iterations have been recorded', async () => {
    const backlogPath = path.join(tmpDir, 'backlog.md');
    await writeFile(
      backlogPath,
      `# Section 0 — Mission

Fresh campaign.

# Section 5 — Open Items

## 5.1 First task

Do the thing.

# Iterations
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const parsed = await strategy.parseBacklog(backlogPath);

    expect(parsed.openItems).toHaveLength(1);
    expect(parsed.highestIterationNumber).toBe(0);
    expect(parsed.recentIterationNumbers).toEqual([]);
  });

  it('parses campaign backlog files that use a top-level Open Items heading', async () => {
    const backlogPath = path.join(tmpDir, 'campaign-backlog.md');
    await writeFile(
      backlogPath,
      `# Mission

STATUS: Drive the current test baseline to green.

# Iterations

1. completed - Existing pass

# Active Passes

- in progress - Keep existing investigation notes.

# Open Items

1. high - Triage the failed JUnit entries into clusters.
2. high - Fix task/session state visibility and daemon restart failures.
3. medium - Fix terminal wait/release exit code handling.

# Campaign Conventions

- Use the narrowest documented test target.
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const parsed = await strategy.parseBacklog(backlogPath);

    expect(parsed.openItems.map(i => i.id)).toEqual(['1', '2', '3']);
    expect(parsed.openItems[0]?.title).toBe(
      'high - Triage the failed JUnit entries into clusters.',
    );
  });

  it('parses plain numbered post-loop campaign clusters under Open Items', async () => {
    const backlogPath = path.join(tmpDir, 'post-loop-campaign-backlog.md');
    await writeFile(
      backlogPath,
      `# Mission

STATUS: Drive the current \`just test-rust\` baseline to green.

# Iterations

1.12 completed - Earlier pass

# Active Passes

- none.

# Test Status

- Current failed tests: 48.

# Open Items

1. REST task/session response and editor/unified task history convergence:
   - Impact: many failures.
   - Evidence: session_ids[0] missing.
   - Starting tests: focused unified target.
2. Electron automation built-app resolution for bare Electron:
   - Impact: three failures.
   - Starting test: focused ah-core target.
3. CLOSED - Already handled item:
   - Should not be dispatched.

# Campaign Conventions

- Use the narrowest documented test target.
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const parsed = await strategy.parseBacklog(backlogPath);

    expect(parsed.openItems.map(i => i.id)).toEqual(['1', '2']);
    expect(parsed.openItems[0]?.title).toBe(
      'REST task/session response and editor/unified task history convergence:',
    );
    expect(parsed.openItems[0]?.body).toContain('session_ids[0] missing');
    expect(parsed.openItems[1]?.title).toBe(
      'Electron automation built-app resolution for bare Electron:',
    );
    expect(parsed.highestIterationNumber).toBe(12);
  });
});

describe('renderCuratedBacklogPrompt', () => {
  it('points the agent at the backlog file with the picked item id', () => {
    const prompt = renderCuratedBacklogPrompt({
      userPrompt: 'Find SQL injection bugs',
      backlogRelPath: '.ah/backlog.md',
      nextIterationId: '1.5',
      pickedItem: {
        id: '5.3',
        title: 'Audit query builders',
        body: 'Check for unparameterized SQL.',
      },
      recentIterationNumbers: ['1.4', '1.3'],
    });

    expect(prompt).toContain('5.3');
    expect(prompt).toContain('1.5');
    expect(prompt).toContain('.ah/backlog.md');
    expect(prompt).toContain('Audit query builders');
    expect(prompt).toContain('1.4, 1.3');
    expect(prompt).toContain('Find SQL injection bugs');
  });

  it('requires campaign context before backlog sections when provided', () => {
    const prompt = renderCuratedBacklogPrompt({
      userPrompt: 'Fix tests in repeated passes',
      backlogRelPath: '.ah/backlog.md',
      requiredContextRelPaths: ['.ah/issue-fixing-campaign-context.md'],
      nextIterationId: '1.6',
      pickedItem: {
        id: '1',
        title: 'Refresh baseline',
        body: 'Run the current baseline first.',
      },
      recentIterationNumbers: ['1.5'],
    });

    expect(prompt).toContain('Open these context file(s) before selecting or changing work');
    expect(prompt).toContain('`.ah/issue-fixing-campaign-context.md`');
    expect(prompt).toContain('Context files are authoritative for campaign-wide ground rules');
    expect(prompt).toContain('If a required context file says a prerequisite is still pending');
    expect(prompt).toContain('do that prerequisite instead of the picked backlog item');
    expect(prompt).toContain('do not use newer backlog iteration notes to override the context');
    expect(prompt).toContain('after any required context-file prerequisites are satisfied');
    expect(prompt.indexOf('issue-fixing-campaign-context.md')).toBeLessThan(
      prompt.indexOf('Open `.ah/backlog.md`'),
    );
    expect(prompt.indexOf('Context files are authoritative')).toBeLessThan(
      prompt.indexOf('The backlog file is the persistent campaign state'),
    );
  });

  it('includes the worked-example git show hint when a SHA is present', () => {
    const prompt = renderCuratedBacklogPrompt({
      userPrompt: 'Migrate panels',
      backlogRelPath: '.ah/backlog.md',
      nextIterationId: '1.2',
      pickedItem: {
        id: '5.1',
        title: 'Migrate Foo panel',
        body: 'See the build panel migration.',
        workedExampleSha: 'cafebabe',
      },
      recentIterationNumbers: ['1.1'],
    });

    expect(prompt).toContain('git show cafebabe');
    expect(prompt).toContain('BEFORE writing any code');
  });

  it('omits the worked-example block heading when no SHA is set', () => {
    const prompt = renderCuratedBacklogPrompt({
      userPrompt: 'Audit',
      backlogRelPath: '.ah/backlog.md',
      nextIterationId: '1.1',
      pickedItem: { id: '5.1', title: 'First item', body: 'Body.' },
      recentIterationNumbers: [],
    });

    expect(prompt).not.toContain('## Worked example');
    expect(prompt).not.toContain('BEFORE writing any code');
  });
});

describe('strategy registry', () => {
  it('reports CUSTOM as implemented now that the curated-backlog strategy is wired', () => {
    expect(isStrategyImplemented('CUSTOM')).toBe(true);
  });

  it('returns a CuratedBacklogStrategy instance for CUSTOM', () => {
    const strategy = getStrategy('CUSTOM');
    expect(strategy).toBeInstanceOf(CuratedBacklogStrategy);
    expect(strategy.name).toBe('CUSTOM');
  });
});

describe('collectSessionEventsWithStatusFallback', () => {
  it('preserves an explicit timeout while REST says the session is active', async () => {
    let collectCalls = 0;
    const logs: string[] = [];
    const timeout = new SessionEventCollectionTimeoutError(10);

    await expect(
      collectSessionEventsWithStatusFallback({
        eventsUrl: 'http://example.test/sessions/session-1/events',
        sessionId: 'session-1',
        timeoutMs: 10,
        getSession: async () => ({ status: 'running' }),
        cancelSession: async () => {},
        collectEvents: async () => {
          collectCalls++;
          throw timeout;
        },
        log: message => logs.push(message),
      }),
    ).rejects.toBe(timeout);

    expect(collectCalls).toBe(1);
    expect(logs.join('\n')).toContain('preserving the collection error');
  });

  it('uses REST terminal status when the stream times out after the session ends', async () => {
    const result = await collectSessionEventsWithStatusFallback({
      eventsUrl: 'http://example.test/sessions/session-1/events',
      sessionId: 'session-1',
      timeoutMs: 10,
      getSession: async () => ({ status: 'completed' }),
      cancelSession: async () => {},
      collectEvents: async () => {
        throw new SessionEventCollectionTimeoutError(10);
      },
    });

    expect(result).toEqual({ events: [], finalStatus: 'completed' });
  });
});

describe('CuratedBacklogStrategy.ensureBacklogFile', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'curated-backlog-init-test-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('seeds a backlog file from the user prompt when none exists', async () => {
    const backlogPath = path.join(tmpDir, '.ah', 'backlog.md');
    const strategy = new CuratedBacklogStrategy();
    // ensureBacklogFile is private; exercise via parseBacklog after a manual init call
    // through the public surface — we call the private method directly via bracket access
    // for test purposes only.

    await (strategy as any).ensureBacklogFile(
      backlogPath,
      'Audit the codebase for memory leaks across all modules',
      undefined,
    );

    await access(backlogPath); // throws if missing
    const text = await readFile(backlogPath, 'utf8');
    expect(text).toContain('# Section 0 — Mission');
    expect(text).toContain('# Section 5 — Open Items');
    expect(text).toContain('# Section 6 — Picker Heuristics');
    expect(text).toContain('# Iterations');
    expect(text).toContain('memory leaks');
  });

  it('does not overwrite an existing backlog file', async () => {
    const backlogPath = path.join(tmpDir, 'existing.md');
    const original = '# Section 0 — Mission\n\nKeep this content.\n';
    await writeFile(backlogPath, original, 'utf8');
    const strategy = new CuratedBacklogStrategy();

    await (strategy as any).ensureBacklogFile(backlogPath, 'something else', undefined);

    const text = await readFile(backlogPath, 'utf8');
    expect(text).toBe(original);
  });
});

describe('CuratedBacklogStrategy.buildContextFiles', () => {
  it('registers backlog, process-observations, instructions, and learned-context by default', () => {
    const strategy = new CuratedBacklogStrategy();
    const workspace = path.join(os.tmpdir(), 'ws');
    const backlogPath = path.join(workspace, '.ah', 'backlog.md');

    const files = strategy.buildContextFiles({ workspace, learnedContext: true }, backlogPath);

    // The property is "directly under the workspace's `.ah` directory", and
    // these paths are handed to an agent to open on the LOCAL filesystem — so
    // the separator is the host's, not always POSIX. Spelling the expectation
    // as a POSIX literal asserted the separator rather than the location, and
    // failed on Windows against a perfectly correct `path.join`. The segments
    // stay explicit so this still checks that the right directory and filename
    // were joined, rather than echoing the implementation's own string.
    const inDotAh = (file: string): string => path.join(workspace, '.ah', file);

    const byName = Object.fromEntries(files.map(f => [f.name, f]));
    expect(byName['backlog']).toBeDefined();
    expect(byName['backlog']?.path).toBe(backlogPath);
    expect(byName['backlog']?.editable).toBe(true);
    expect(byName['backlog']?.appendOnly).toBe(false);

    expect(byName['process-observations']).toBeDefined();
    expect(byName['process-observations']?.path).toBe(inDotAh('process-observations.md'));
    expect(byName['process-observations']?.editable).toBe(false);
    expect(byName['process-observations']?.appendOnly).toBe(true);

    expect(byName['instructions']).toBeDefined();
    expect(byName['instructions']?.path).toBe(inDotAh('instructions.md'));
    expect(byName['instructions']?.editable).toBe(true);
    expect(byName['instructions']?.appendOnly).toBe(true);

    expect(byName['learned-context']).toBeDefined();
    // Asserted like its siblings rather than left to editable/appendOnly alone:
    // a learned-context registered at the wrong path is the one failure mode
    // that loses cross-milestone memory silently.
    expect(byName['learned-context']?.path).toBe(inDotAh('learned-context.md'));
    expect(byName['learned-context']?.editable).toBe(true);
    expect(byName['learned-context']?.appendOnly).toBe(false);

    // No dispatcher-prompt without an override path.
    expect(byName['dispatcher-prompt']).toBeUndefined();
  });

  it('omits learned-context when learnedContext is false and adds dispatcher-prompt when override is set', () => {
    const strategy = new CuratedBacklogStrategy();
    const overridePath = '/etc/loop-driver/dispatch.tmpl';
    const files = strategy.buildContextFiles(
      {
        workspace: '/tmp/ws',
        learnedContext: false,
        curatedBacklogPromptOverridePath: overridePath,
      },
      '/tmp/ws/.ah/backlog.md',
    );

    const names = files.map(f => f.name);
    expect(names).not.toContain('learned-context');
    expect(names).toContain('dispatcher-prompt');

    const dispatcher = files.find(f => f.name === 'dispatcher-prompt');
    expect(dispatcher?.path).toBe(overridePath);
    expect(dispatcher?.editable).toBe(true);
    expect(dispatcher?.appendOnly).toBe(false);
  });

  it('returns kebab-case names that match the daemon-side validator', () => {
    const strategy = new CuratedBacklogStrategy();
    const files = strategy.buildContextFiles(
      {
        workspace: '/tmp/ws',
        learnedContext: true,
        curatedBacklogPromptOverridePath: '/tmp/dispatch.md',
      },
      '/tmp/ws/.ah/backlog.md',
    );

    // The daemon validates names against ^[a-z0-9][a-z0-9-]{0,62}$
    const re = /^[a-z0-9][a-z0-9-]{0,62}$/;
    for (const file of files) {
      expect(file.name).toMatch(re);
    }
  });
});

describe('CuratedBacklogStrategy.requiredContextRelPaths', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'curated-backlog-context-test-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('discovers the issue-fixing campaign context file when present', async () => {
    const strategy = new CuratedBacklogStrategy();
    await mkdir(path.join(tmpDir, '.ah'), { recursive: true });
    await writeFile(
      path.join(tmpDir, '.ah', 'issue-fixing-campaign-context.md'),
      'Ground rules and baseline state.',
      'utf8',
    );

    await expect(strategy.requiredContextRelPaths(tmpDir)).resolves.toEqual([
      '.ah/issue-fixing-campaign-context.md',
    ]);
  });

  it('keeps generic curated-backlog loops free of campaign-specific context', async () => {
    const strategy = new CuratedBacklogStrategy();

    await expect(strategy.requiredContextRelPaths(tmpDir)).resolves.toEqual([]);
  });
});

describe('CuratedBacklogStrategy instructions inbox', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'curated-backlog-instructions-test-'));
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('prepends unapplied user instructions and marks them applied for one dispatcher round', async () => {
    const ahDir = path.join(tmpDir, '.ah');
    const instructionsPath = path.join(ahDir, 'instructions.md');
    await mkdir(ahDir, { recursive: true });
    await writeFile(
      instructionsPath,
      `Prior note.

# Applied 2026-05-03T07:00:00.000Z by iteration 1.4

Focus the next dispatcher on the smallest UI migration.
Do not pick recorder audits until that is closed.
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const prompt = await (strategy as any).applyInstructionInbox(
      {
        config: { workspace: tmpDir },
        log: () => undefined,
      },
      'DISPATCH PROMPT',
      '1.5',
    );

    expect(prompt).toContain('# USER INSTRUCTIONS');
    expect(prompt).toContain('Focus the next dispatcher on the smallest UI migration.');
    expect(prompt).toContain('Do not pick recorder audits until that is closed.');
    expect(prompt).not.toContain('Prior note.');
    expect(prompt).toContain('DISPATCH PROMPT');

    const after = await readFile(instructionsPath, 'utf8');
    expect(after).toContain('# Applied 2026-05-03T07:00:00.000Z by iteration 1.4');
    expect(after).toMatch(/# Applied .+ by iteration 1\.5/);
  });

  it('leaves the prompt unchanged when all instructions are already applied', async () => {
    const instructionsPath = path.join(tmpDir, '.ah', 'instructions.md');
    await mkdir(path.dirname(instructionsPath), { recursive: true });
    await writeFile(
      instructionsPath,
      `Already done.

# Applied 2026-05-03T07:00:00.000Z by iteration 1.4
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    const prompt = await (strategy as any).applyInstructionInbox(
      {
        config: { workspace: tmpDir },
        log: () => undefined,
      },
      'DISPATCH PROMPT',
      '1.5',
    );

    expect(prompt).toBe('DISPATCH PROMPT');
    const after = await readFile(instructionsPath, 'utf8');
    expect(after.match(/# Applied/g)).toHaveLength(1);
  });
});

describe('CuratedBacklogStrategy missing-commit guard', () => {
  let tmpDir: string;

  beforeEach(async () => {
    tmpDir = await mkdtemp(path.join(os.tmpdir(), 'curated-backlog-missing-commit-test-'));
    await execFileAsync('git', ['init'], { cwd: tmpDir });
    await execFileAsync('git', ['config', 'user.email', 'test@example.com'], { cwd: tmpDir });
    await execFileAsync('git', ['config', 'user.name', 'Test User'], { cwd: tmpDir });
    await writeFile(path.join(tmpDir, 'README.md'), 'initial\n', 'utf8');
    await execFileAsync('git', ['add', 'README.md'], { cwd: tmpDir });
    await execFileAsync('git', ['commit', '-m', 'initial'], { cwd: tmpDir });
  });

  afterEach(async () => {
    await rm(tmpDir, { recursive: true, force: true });
  });

  it('blocks instead of outer-restarting when a successful dispatcher produces no commit', async () => {
    const backlogPath = path.join(tmpDir, '.ah', 'backlog.md');
    await mkdir(path.dirname(backlogPath), { recursive: true });
    await writeFile(
      backlogPath,
      `# Section 0 — Mission

Keep iterations reproducible.

# Section 5 — Open Items

## 5.1 First task

Do the thing.

# Iterations
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    (strategy as any).runDispatchedSession = async () => {
      await writeFile(
        backlogPath,
        `# Section 0 — Mission

Keep iterations reproducible.

# Section 5 — Open Items

## 5.1 First task

Do the thing.

# Iterations

## 1.1 Claimed progress

Backlog changed, but no commit was created.
`,
        'utf8',
      );
      return {
        success: true,
        sessionId: 'sess-no-commit',
        events: [],
        finalStatus: 'completed',
      };
    };

    const transitions: Array<{ phase: string; reason: string; decision?: string }> = [];
    const result = await strategy.execute({
      config: {
        workspace: tmpDir,
        prompt: 'test prompt',
        maxIterations: 1,
        curatedBacklogPath: backlogPath,
      },
      decision: { strategy: 'CUSTOM', customLoopConfig: { maxIterations: 1 } },
      state: { loopId: 'loop-test', phase: 'startup', iteration: 0, sessions: [] },
      apiClient: {},
      recorder: null,
      transitionTo: async (phase: string, reason: string, decision?: string) => {
        transitions.push({ phase, reason, decision });
      },
      emit: () => undefined,
      log: () => undefined,
      incrementIteration: async () => undefined,
      setCurrentMilestone: async () => undefined,
      addSessionId: async () => undefined,
      setActiveSessionId: async () => undefined,
      setError: async () => undefined,
      setStrategy: async () => undefined,
      isCancelled: () => false,
      pauseCheckpoint: async () => true,
      checkAndDeliverFeedback: async () => [],
    } as any);

    expect(result.success).toBe(false);
    expect(result.decision).toBe('BLOCKED');
    expect(result.summary).toContain('produced no new commit');
    expect(transitions).toContainEqual(
      expect.objectContaining({ phase: 'failed', decision: 'BLOCKED' }),
    );
  });

  it('outer-restarts when a daemon-backed implementation session stops without loop cancellation', async () => {
    const backlogPath = path.join(tmpDir, '.ah', 'backlog.md');
    await mkdir(path.dirname(backlogPath), { recursive: true });
    await writeFile(
      backlogPath,
      `# Section 0 — Mission

Dogfood a long-running implementation session.

# Section 5 — Open Items

## 5.1 Establish the fresh Rust baseline

Run the full baseline and archive the result.

# Iterations
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    (strategy as any).runDispatchedSession = async () => ({
      success: false,
      sessionId: 'sess-stopped-before-progress',
      events: [],
      finalStatus: 'stopped',
      error: 'Session ended with status: stopped',
    });

    let incrementCalls = 0;
    const transitions: Array<{ phase: string; reason: string; decision?: string }> = [];
    const result = await strategy.execute({
      config: {
        workspace: tmpDir,
        prompt: 'test prompt',
        maxIterations: 1,
        curatedBacklogPath: backlogPath,
        workingCopyMode: 'in_place',
      },
      decision: { strategy: 'CUSTOM', customLoopConfig: { maxIterations: 1 } },
      state: { loopId: 'loop-test', phase: 'startup', iteration: 0, sessions: [] },
      apiClient: {},
      recorder: null,
      transitionTo: async (phase: string, reason: string, decision?: string) => {
        transitions.push({ phase, reason, decision });
      },
      emit: () => undefined,
      log: () => undefined,
      incrementIteration: async () => {
        incrementCalls++;
      },
      setCurrentMilestone: async () => undefined,
      addSessionId: async () => undefined,
      setActiveSessionId: async () => undefined,
      setError: async () => undefined,
      setStrategy: async () => undefined,
      isCancelled: () => false,
      pauseCheckpoint: async () => true,
      checkAndDeliverFeedback: async () => [],
    } as any);

    expect(result.success).toBe(true);
    expect(result.decision).toBe('CONTINUE_DEVELOPMENT');
    expect(result.summary).toContain("recoverable status 'stopped'");
    expect(result.summary).toContain('outer restart');
    expect(incrementCalls).toBe(0);
    expect(transitions).toContainEqual(
      expect.objectContaining({ phase: 'paused', decision: 'CONTINUE_DEVELOPMENT' }),
    );
  });

  it('does not outer-restart a stopped session after explicit loop cancellation', async () => {
    const backlogPath = path.join(tmpDir, '.ah', 'backlog.md');
    await mkdir(path.dirname(backlogPath), { recursive: true });
    await writeFile(
      backlogPath,
      `# Section 0 — Mission

Dogfood a long-running implementation session.

# Section 5 — Open Items

## 5.1 Establish the fresh Rust baseline

Run the full baseline and archive the result.

# Iterations
`,
      'utf8',
    );

    let cancelled = false;
    const strategy = new CuratedBacklogStrategy();
    (strategy as any).runDispatchedSession = async () => {
      cancelled = true;
      return {
        success: false,
        sessionId: 'sess-user-stopped',
        events: [],
        finalStatus: 'stopped',
        error: 'Session ended with status: stopped',
      };
    };

    const transitions: Array<{ phase: string; reason: string; decision?: string }> = [];
    const result = await strategy.execute({
      config: {
        workspace: tmpDir,
        prompt: 'test prompt',
        maxIterations: 1,
        curatedBacklogPath: backlogPath,
        workingCopyMode: 'in_place',
      },
      decision: { strategy: 'CUSTOM', customLoopConfig: { maxIterations: 1 } },
      state: { loopId: 'loop-test', phase: 'startup', iteration: 0, sessions: [] },
      apiClient: {},
      recorder: null,
      transitionTo: async (phase: string, reason: string, decision?: string) => {
        transitions.push({ phase, reason, decision });
      },
      emit: () => undefined,
      log: () => undefined,
      incrementIteration: async () => undefined,
      setCurrentMilestone: async () => undefined,
      addSessionId: async () => undefined,
      setActiveSessionId: async () => undefined,
      setError: async () => undefined,
      setStrategy: async () => undefined,
      isCancelled: () => cancelled,
      pauseCheckpoint: async () => true,
      checkAndDeliverFeedback: async () => [],
    } as any);

    expect(result.success).toBe(false);
    expect(result.decision).toBe('BLOCKED');
    expect(result.summary).toContain('Session ended with status: stopped');
    expect(transitions).toContainEqual(
      expect.objectContaining({ phase: 'failed', decision: undefined }),
    );
  });

  it('continues without a commit in in-place dogfooding mode when the backlog advances', async () => {
    const backlogPath = path.join(tmpDir, '.ah', 'backlog.md');
    await mkdir(path.dirname(backlogPath), { recursive: true });
    await writeFile(
      backlogPath,
      `# Section 0 — Mission

Dogfood an intentionally dirty in-place workspace.

# Section 5 — Open Items

## 5.1 First task

Do the thing.

# Iterations
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    (strategy as any).runDispatchedSession = async () => {
      await writeFile(
        backlogPath,
        `# Section 0 — Mission

Dogfood an intentionally dirty in-place workspace.

# Section 5 — Open Items

## 5.1 First task

Do the thing.

# Iterations

## 1.1 Logged in-place progress

Backlog advanced without creating a commit because the campaign is in-place.
`,
        'utf8',
      );
      return {
        success: true,
        sessionId: 'sess-in-place-no-commit',
        events: [],
        finalStatus: 'completed',
      };
    };

    const transitions: Array<{ phase: string; reason: string; decision?: string }> = [];
    const result = await strategy.execute({
      config: {
        workspace: tmpDir,
        prompt: 'test prompt',
        maxIterations: 1,
        curatedBacklogPath: backlogPath,
        workingCopyMode: 'in_place',
      },
      decision: { strategy: 'CUSTOM', customLoopConfig: { maxIterations: 1 } },
      state: { loopId: 'loop-test', phase: 'startup', iteration: 0, sessions: [] },
      apiClient: {},
      recorder: null,
      transitionTo: async (phase: string, reason: string, decision?: string) => {
        transitions.push({ phase, reason, decision });
      },
      emit: () => undefined,
      log: () => undefined,
      incrementIteration: async () => undefined,
      setCurrentMilestone: async () => undefined,
      addSessionId: async () => undefined,
      setActiveSessionId: async () => undefined,
      setError: async () => undefined,
      setStrategy: async () => undefined,
      isCancelled: () => false,
      pauseCheckpoint: async () => true,
      checkAndDeliverFeedback: async () => [],
    } as any);

    expect(result.success).toBe(true);
    expect(result.decision).toBe('CONTINUE_DEVELOPMENT');
    expect(transitions).toContainEqual(expect.objectContaining({ phase: 'paused' }));
  });

  it('blocks in in-place dogfooding mode when the session makes no measurable progress', async () => {
    const backlogPath = path.join(tmpDir, '.ah', 'backlog.md');
    await mkdir(path.dirname(backlogPath), { recursive: true });
    await writeFile(
      backlogPath,
      `# Section 0 — Mission

Dogfood an intentionally dirty in-place workspace.

# Section 5 — Open Items

## 5.1 First task

Do the thing.

# Iterations
`,
      'utf8',
    );

    const strategy = new CuratedBacklogStrategy();
    (strategy as any).runDispatchedSession = async () => ({
      success: true,
      sessionId: 'sess-in-place-no-progress',
      events: [],
      finalStatus: 'completed',
    });

    const transitions: Array<{ phase: string; reason: string; decision?: string }> = [];
    const result = await strategy.execute({
      config: {
        workspace: tmpDir,
        prompt: 'test prompt',
        maxIterations: 1,
        curatedBacklogPath: backlogPath,
        workingCopyMode: 'in_place',
      },
      decision: { strategy: 'CUSTOM', customLoopConfig: { maxIterations: 1 } },
      state: { loopId: 'loop-test', phase: 'startup', iteration: 0, sessions: [] },
      apiClient: {},
      recorder: null,
      transitionTo: async (phase: string, reason: string, decision?: string) => {
        transitions.push({ phase, reason, decision });
      },
      emit: () => undefined,
      log: () => undefined,
      incrementIteration: async () => undefined,
      setCurrentMilestone: async () => undefined,
      addSessionId: async () => undefined,
      setActiveSessionId: async () => undefined,
      setError: async () => undefined,
      setStrategy: async () => undefined,
      isCancelled: () => false,
      pauseCheckpoint: async () => true,
      checkAndDeliverFeedback: async () => [],
    } as any);

    expect(result.success).toBe(false);
    expect(result.decision).toBe('BLOCKED');
    expect(result.summary).toContain('produced no new commit');
    expect(result.summary).toContain('did not append a 1.X entry');
    expect(transitions).toContainEqual(
      expect.objectContaining({ phase: 'failed', decision: 'BLOCKED' }),
    );
  });
});
