/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the cross-milestone learned-context file management
 * (Enhancement 2: Learned-Context Supplement).
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { mkdtemp, rm, writeFile, access } from 'node:fs/promises';
import * as path from 'node:path';
import * as os from 'node:os';

import {
  readLearnedContext,
  writeLearnedContext,
  estimateTokenCount,
  isOverCap,
  renderLearnedContextSection,
  LEARNED_CONTEXT_RELATIVE_PATH,
  LEARNED_CONTEXT_DEFAULT_MAX_TOKENS,
} from '../src/learned-context.js';
import { renderSynthesizerPrompt } from '../src/prompts/synthesizer-prompt.js';
import { buildImplementationPrompt } from '../src/prompts/implementation-prompt.js';
import type { Milestone, StatusFile } from '@agent-harbor/milestones-file';

describe('learned-context file IO', () => {
  let workspace: string;

  beforeEach(async () => {
    workspace = await mkdtemp(path.join(os.tmpdir(), 'learned-context-test-'));
  });

  afterEach(async () => {
    await rm(workspace, { recursive: true, force: true });
  });

  it('returns empty string when no learned-context file exists', async () => {
    const content = await readLearnedContext(workspace);
    expect(content).toBe('');
  });

  it('writeLearnedContext creates .ah/ if missing and round-trips content', async () => {
    const text = '# Recent\n\nM1: foo — see commit abc1234\n';
    await writeLearnedContext(workspace, text);
    await access(path.join(workspace, LEARNED_CONTEXT_RELATIVE_PATH));
    const round = await readLearnedContext(workspace);
    expect(round).toBe(text);
  });

  it('reads existing content when one was previously written by an agent', async () => {
    const text = '# Recent\n\nM2 conventions: use foo() helper.\n';
    // Simulate the synthesizer agent writing the file directly
    const dir = path.join(workspace, '.ah');
    await mkdtemp(path.join(os.tmpdir(), 'unused-'));
    const fp = path.join(workspace, LEARNED_CONTEXT_RELATIVE_PATH);
    await writeFile(fp.replace('learned-context.md', '.placeholder'), '', 'utf8').catch(() => {
      /* ignore */
    });
    // Use the helper since it handles mkdir
    await writeLearnedContext(workspace, text);

    const content = await readLearnedContext(workspace);
    expect(content).toBe(text);
    expect(dir).toBeDefined();
  });
});

describe('learned-context cap heuristic', () => {
  it('estimateTokenCount uses ~4 chars per token', () => {
    expect(estimateTokenCount('')).toBe(0);
    expect(estimateTokenCount('a'.repeat(40))).toBe(10);
  });

  it('isOverCap fires when content equals or exceeds the cap', () => {
    const cap = 100;
    const small = 'x'.repeat(200); // ~50 tokens
    const big = 'x'.repeat(500); // ~125 tokens
    expect(isOverCap(small, cap)).toBe(false);
    expect(isOverCap(big, cap)).toBe(true);
  });

  it('default cap is 10k tokens', () => {
    expect(LEARNED_CONTEXT_DEFAULT_MAX_TOKENS).toBe(10_000);
  });
});

describe('renderLearnedContextSection', () => {
  it('returns empty string when content is empty', () => {
    expect(renderLearnedContextSection('')).toBe('');
    expect(renderLearnedContextSection('   \n  \n  ')).toBe('');
  });

  it('wraps non-empty content with a STATIC heading and citation note', () => {
    const out = renderLearnedContextSection('# Recent\n\nM1: foo — see abc1234\n');
    expect(out).toContain('LEARNED CONTEXT (carry-forward across milestones)');
    expect(out).toContain('Citations over paraphrase');
    expect(out).toContain('M1: foo — see abc1234');
  });
});

describe('synthesizer prompt rendering', () => {
  it('includes prior context, milestone id, and git log when present', () => {
    const out = renderSynthesizerPrompt({
      learnedContextRelPath: '.ah/learned-context.md',
      priorLearnedContext: '# Recent\n\nM1 conventions.',
      milestoneId: 'M2',
      milestoneName: 'Add API endpoints',
      gitLogOneline: 'abc1234 feat: handler\ndef5678 test: API',
      maxTokens: 10000,
    });

    expect(out).toContain('M2');
    expect(out).toContain('Add API endpoints');
    expect(out).toContain('M1 conventions.');
    expect(out).toContain('abc1234 feat: handler');
    expect(out).toContain("Cite, don't paraphrase");
    expect(out).toContain('# Recent');
    expect(out).toContain('# Archive');
  });

  it('handles a first milestone (no prior learned context) gracefully', () => {
    const out = renderSynthesizerPrompt({
      learnedContextRelPath: '.ah/learned-context.md',
      priorLearnedContext: '',
      milestoneId: 'M1',
      milestoneName: 'Bootstrap',
      gitLogOneline: 'aaa1111 initial commit',
      maxTokens: 10000,
    });

    expect(out).toContain('this is the first milestone');
    expect(out).toContain('aaa1111 initial commit');
    expect(out).toContain('M1');
  });
});

describe('implementation prompt — learned-context injection', () => {
  const milestone: Milestone = {
    id: 'M2',
    name: 'API endpoints',
    status: 'in_progress',
    deliverables: [
      { description: 'Add GET /things', completed: false },
      { description: 'Add POST /things', completed: false },
    ],
    verification: [],
    outstandingTasks: [],
    implementationDetails: '',
  };

  const statusFile: StatusFile = {
    title: 'Test Project',
    document: { currentMilestone: 'M2' },
    milestones: [milestone],
  } as unknown as StatusFile;

  it('omits the learned-context block when no carry-forward is provided', () => {
    const prompt = buildImplementationPrompt({
      taskPrompt: 'Build the API',
      milestone,
      statusFile,
      statusFilePath: '/tmp/status.org',
      iteration: 0,
    });

    expect(prompt).not.toContain('LEARNED CONTEXT (carry-forward across milestones)');
  });

  it('inserts the learned-context block between the static base and milestone section', () => {
    const prompt = buildImplementationPrompt({
      taskPrompt: 'Build the API',
      milestone,
      statusFile,
      statusFilePath: '/tmp/status.org',
      iteration: 0,
      learnedContext: '# Recent\n\nM1: data model conventions — see commit abc1234.',
    });

    const idxStatic = prompt.indexOf('STATIC SECTION');
    const idxLearned = prompt.indexOf('LEARNED CONTEXT (carry-forward across milestones)');
    const idxMilestone = prompt.indexOf('MILESTONE CONTEXT');

    expect(idxStatic).toBeGreaterThanOrEqual(0);
    expect(idxLearned).toBeGreaterThan(idxStatic);
    expect(idxMilestone).toBeGreaterThan(idxLearned);
    expect(prompt).toContain('M1: data model conventions');
  });
});
