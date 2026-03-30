/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for type definitions and schemas.
 */

import { describe, it, expect } from 'vitest';
import { LoopConfigSchema, Strategy, LoopPhase, SessionRole } from '../src/types.js';

describe('LoopConfigSchema', () => {
  it('validates a minimal valid config', () => {
    const config = {
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
    };

    const result = LoopConfigSchema.parse(config);

    expect(result.apiBaseUrl).toBe('http://localhost:8080/api/v1');
    expect(result.workspace).toBe('/path/to/workspace');
    expect(result.prompt).toBe('Test prompt');
    // Check defaults
    expect(result.agentType).toBe('opencode');
    expect(result.model).toBe('opencode/grok-code');
    expect(result.workingCopyMode).toBe('in_place');
    expect(result.maxIterations).toBe(10);
    expect(result.sessionTimeoutMs).toBe(600000);
    expect(result.parallelReviews).toBe(false);
  });

  it('validates a full config', () => {
    const config = {
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
      dumpDir: '/path/to/dump',
      agentType: 'custom-agent',
      model: 'custom/model',
      workingCopyMode: 'git_worktree' as const,
      maxIterations: 5,
      sessionTimeoutMs: 300000,
      parallelReviews: true,
      statusFilePath: '/path/to/status.org',
      forceStrategy: 'PLANNING' as const,
      ahAsk: {
        ahBinary: '/usr/local/bin/ah',
        browserProfile: 'chatgpt-pro',
        service: 'chatgpt',
        timeoutSeconds: 180,
        chromiumPath: '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
        enableResearch: true,
        enablePlanning: false,
        enableReview: true,
      },
    };

    const result = LoopConfigSchema.parse(config);

    expect(result.dumpDir).toBe('/path/to/dump');
    expect(result.agentType).toBe('custom-agent');
    expect(result.model).toBe('custom/model');
    expect(result.workingCopyMode).toBe('git_worktree');
    expect(result.maxIterations).toBe(5);
    expect(result.sessionTimeoutMs).toBe(300000);
    expect(result.parallelReviews).toBe(true);
    expect(result.statusFilePath).toBe('/path/to/status.org');
    expect(result.forceStrategy).toBe('PLANNING');
    expect(result.ahAsk?.browserProfile).toBe('chatgpt-pro');
    expect(result.ahAsk?.timeoutSeconds).toBe(180);
    expect(result.ahAsk?.enablePlanning).toBe(false);
  });

  it('rejects invalid API URL', () => {
    const config = {
      apiBaseUrl: 'not-a-url',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
    };

    expect(() => LoopConfigSchema.parse(config)).toThrow();
  });

  it('rejects missing required fields', () => {
    const config = {
      apiBaseUrl: 'http://localhost:8080/api/v1',
      // Missing workspace and prompt
    };

    expect(() => LoopConfigSchema.parse(config)).toThrow();
  });

  it('rejects invalid workingCopyMode', () => {
    const config = {
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
      workingCopyMode: 'invalid_mode',
    };

    expect(() => LoopConfigSchema.parse(config)).toThrow();
  });

  it('rejects negative maxIterations', () => {
    const config = {
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
      maxIterations: -1,
    };

    expect(() => LoopConfigSchema.parse(config)).toThrow();
  });

  it('rejects ahAsk config without a browser profile', () => {
    const config = {
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
      ahAsk: {
        ahBinary: 'ah',
      },
    };

    expect(() => LoopConfigSchema.parse(config)).toThrow();
  });
});

describe('Strategy enum', () => {
  it('contains all expected values', () => {
    const strategies = Strategy.options;

    expect(strategies).toContain('ONE_OFF');
    expect(strategies).toContain('PLANNING');
    expect(strategies).toContain('RESEARCH');
    expect(strategies).toContain('CUSTOM');
    expect(strategies).toContain('SPEC_WRITING');
    expect(strategies).toHaveLength(5);
  });

  it('validates valid strategies', () => {
    expect(Strategy.parse('ONE_OFF')).toBe('ONE_OFF');
    expect(Strategy.parse('PLANNING')).toBe('PLANNING');
    expect(Strategy.parse('RESEARCH')).toBe('RESEARCH');
    expect(Strategy.parse('CUSTOM')).toBe('CUSTOM');
    expect(Strategy.parse('SPEC_WRITING')).toBe('SPEC_WRITING');
  });

  it('rejects invalid strategies', () => {
    expect(() => Strategy.parse('INVALID')).toThrow();
    expect(() => Strategy.parse('one_off')).toThrow(); // Case sensitive
  });
});

describe('LoopPhase enum', () => {
  it('contains all expected values', () => {
    const phases = LoopPhase.options;

    expect(phases).toContain('startup');
    expect(phases).toContain('implementation');
    expect(phases).toContain('coordination');
    expect(phases).toContain('review');
    expect(phases).toContain('supervision');
    expect(phases).toContain('planning');
    expect(phases).toContain('completed');
    expect(phases).toContain('failed');
    expect(phases).toContain('paused');
  });
});

describe('SessionRole enum', () => {
  it('contains all expected values', () => {
    const roles = SessionRole.options;

    expect(roles).toContain('startup');
    expect(roles).toContain('planning');
    expect(roles).toContain('implementation');
    expect(roles).toContain('coordinator');
    expect(roles).toContain('reviewer');
    expect(roles).toContain('supervisor');
  });
});
