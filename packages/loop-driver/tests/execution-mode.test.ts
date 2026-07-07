/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the explicit execution-mode plumbing: how `--working-copy-mode`
 * and `--no-sandbox` flow into the task-creation request body.
 *
 * The REST `CreateTaskRequest` contract has no way to *explicitly* express a
 * disabled sandbox (no `sandbox.profile` field, no `disabled` sandbox mode), so
 * "no sandbox" is represented by omitting the `sandbox` field entirely. Per the
 * executor (`crates/ah-core/src/agent_executor.rs`), launcher/ACP agents run
 * with `--no-sandbox` by default when no explicit sandbox config is present.
 */

import { describe, it, expect } from 'vitest';
import { buildAgentSettingsFields, buildExecutionModeFields } from '../src/strategies/utils.js';
import { LoopConfigSchema } from '../src/types.js';

describe('buildExecutionModeFields', () => {
  it('always emits working_copy_mode explicitly', () => {
    const fields = buildExecutionModeFields({ workingCopyMode: 'in_place' });
    expect(fields.working_copy_mode).toBe('in_place');
  });

  it('passes through non-default working-copy modes', () => {
    expect(buildExecutionModeFields({ workingCopyMode: 'git_worktree' }).working_copy_mode).toBe(
      'git_worktree',
    );
    expect(buildExecutionModeFields({ workingCopyMode: 'overlay' }).working_copy_mode).toBe(
      'overlay',
    );
  });

  it('omits the sandbox field when no-sandbox is requested (contract has no disabled profile)', () => {
    const fields = buildExecutionModeFields({ workingCopyMode: 'in_place', noSandbox: true });
    // "no sandbox" == absent sandbox field, which yields --no-sandbox for launcher agents.
    expect('sandbox' in fields).toBe(false);
    expect(fields.working_copy_mode).toBe('in_place');
  });

  it('omits the sandbox field in the default (sandbox-not-specified) case too', () => {
    const fields = buildExecutionModeFields({ workingCopyMode: 'in_place', noSandbox: false });
    expect('sandbox' in fields).toBe(false);
  });
});

describe('buildAgentSettingsFields', () => {
  it('omits settings when no explicit model is configured', () => {
    expect(buildAgentSettingsFields()).toEqual({});
  });

  it('omits settings for a blank model string', () => {
    expect(buildAgentSettingsFields('   ')).toEqual({});
  });

  it('emits a trimmed explicit model', () => {
    expect(buildAgentSettingsFields('  gpt-5.5  ')).toEqual({
      settings: { model: 'gpt-5.5' },
    });
  });
});

describe('LoopConfigSchema noSandbox', () => {
  it('defaults noSandbox to false', () => {
    const config = LoopConfigSchema.parse({
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
    });
    expect(config.noSandbox).toBe(false);
  });

  it('honors an explicit noSandbox = true', () => {
    const config = LoopConfigSchema.parse({
      apiBaseUrl: 'http://localhost:8080/api/v1',
      workspace: '/path/to/workspace',
      prompt: 'Test prompt',
      noSandbox: true,
      workingCopyMode: 'in_place',
    });
    expect(config.noSandbox).toBe(true);
    expect(config.workingCopyMode).toBe('in_place');
  });
});
