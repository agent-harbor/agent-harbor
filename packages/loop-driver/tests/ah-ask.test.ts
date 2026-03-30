/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for browser-backed `ah ask` helpers.
 */

import { describe, expect, it } from 'vitest';
import type { Milestone } from '../src/types.js';
import {
  buildAhAskInvocation,
  buildPlanningBriefPrompt,
  buildResearchPrompt,
  buildReviewPrompt,
  runAhAsk,
  truncateForAgentContext,
} from '../src/ah-ask.js';

const baseConfig = {
  ahBinary: '/usr/local/bin/ah',
  browserProfile: 'chatgpt-pro',
  service: 'chatgpt',
  timeoutSeconds: 120,
  chromiumPath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  enableResearch: true,
  enablePlanning: true,
  enableReview: true,
} as const;

const milestone = {
  id: 'M1',
  name: 'Wire the loop',
  status: 'in_progress',
  deliverables: [{ description: 'Implement the feature', completed: false }],
  verification: [
    {
      testName: 'test_loop_driver',
      description: 'Verifies the loop driver end-to-end',
      status: 'pending',
    },
  ],
} as unknown as Milestone;

describe('buildAhAskInvocation', () => {
  it('builds the expected command arguments and environment', () => {
    const invocation = buildAhAskInvocation(baseConfig, 'Explain the task');

    expect(invocation.command).toBe('/usr/local/bin/ah');
    expect(invocation.args).toEqual([
      'ask',
      '--service',
      'chatgpt',
      '--browser-profile',
      'chatgpt-pro',
      '--timeout',
      '120',
      'Explain the task',
    ]);
    expect(invocation.env['AH_CHROMIUM_PATH']).toBe(
      '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
    );
  });
});

describe('runAhAsk', () => {
  it('returns normalized stdout and stderr', async () => {
    const result = await runAhAsk(baseConfig, 'Prompt text', {
      cwd: '/tmp/workspace',
      runner: async (_file, _args, options) => {
        expect(options.cwd).toBe('/tmp/workspace');
        return {
          stdout: '  concise answer  \n',
          stderr: '  warning text  \n',
        };
      },
    });

    expect(result.output).toBe('concise answer');
    expect(result.stderr).toBe('warning text');
  });

  it('includes stdout and stderr in failure details', async () => {
    await expect(
      runAhAsk(baseConfig, 'Prompt text', {
        runner: async () => {
          throw Object.assign(new Error('process failed'), {
            stdout: 'partial output',
            stderr: 'stderr output',
          });
        },
      }),
    ).rejects.toThrow(/partial output/);

    await expect(
      runAhAsk(baseConfig, 'Prompt text', {
        runner: async () => {
          throw Object.assign(new Error('process failed'), {
            stdout: 'partial output',
            stderr: 'stderr output',
          });
        },
      }),
    ).rejects.toThrow(/stderr output/);
  });
});

describe('prompt builders', () => {
  it('builds a research prompt with hints and questions', () => {
    const prompt = buildResearchPrompt({
      taskPrompt: 'Implement a Rust parser',
      workspace: '/tmp/workspace',
      planningHints: {
        suggestedMilestones: ['M1: Parser core', 'M2: CLI wiring'],
        estimatedComplexity: 'high',
        keyTechnicalChallenges: ['Parsing edge cases'],
      },
      researchQuestions: ['What file format constraints matter most?'],
    });

    expect(prompt).toContain('External Research Brief');
    expect(prompt).toContain('M1: Parser core');
    expect(prompt).toContain('What file format constraints matter most?');
  });

  it('builds a planning brief prompt using prior research', () => {
    const prompt = buildPlanningBriefPrompt({
      taskPrompt: 'Implement a Rust parser',
      workspace: '/tmp/workspace',
      planningHints: {
        suggestedMilestones: ['M1: Parser core'],
        estimatedComplexity: 'medium',
      },
      researchBrief: 'Prefer parser combinators and add round-trip tests.',
    });

    expect(prompt).toContain('External Planning Brief');
    expect(prompt).toContain('Prefer parser combinators');
    expect(prompt).toContain('Verification Matrix');
  });

  it('builds a review prompt with milestone and git context', () => {
    const prompt = buildReviewPrompt({
      taskPrompt: 'Implement a Rust parser',
      milestone,
      reviewers: ['testing', 'security'],
      reviewContext: {
        gitStatus: ' M src/lib.rs',
        diffStat: ' src/lib.rs | 12 +++++++++---',
        diffPatch: '@@ -1 +1 @@',
      },
    });

    expect(prompt).toContain('External Review Brief');
    expect(prompt).toContain('test_loop_driver');
    expect(prompt).toContain('src/lib.rs');
    expect(prompt).toContain('Highest-Risk Bugs');
  });
});

describe('truncateForAgentContext', () => {
  it('truncates oversized content with a marker', () => {
    const result = truncateForAgentContext('abcdefghij', 5);

    expect(result).toBe('abcde\n...[truncated]');
  });
});
