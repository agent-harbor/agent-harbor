/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import {
  DraftTaskEntryVM,
  buildDraftTaskEntryCreateTaskRequest,
  draftTaskEntryCanSubmit,
  type DraftTaskEntryFormState,
  type DraftTaskEntryLaunchDefaults,
} from './draft-card-vm';

const validState: DraftTaskEntryFormState = {
  prompt: 'Implement editor-created task flow\n\nVerify the branch metadata is preserved.',
  workspacePath: '/home/zahary/work/agent-harbor',
  branch: 'feature/editor-m6',
  agentType: 'acp',
  agentVersion: 'latest',
  model: 'test-model-manager',
  agentCount: 2,
  title: 'Editor-created task flow',
};

const launchDefaults: DraftTaskEntryLaunchDefaults = {
  workingCopyMode: 'in_place',
  acpStdioLaunchCommand: {
    binary: '/home/zahary/blocksense/agent-harbor/target/debug/mock-agent',
    args: [
      '--scenario',
      '/home/zahary/blocksense/agent-harbor/tests/ide-e2e/scenarios/single-task-impl-then-review.yaml',
      '--disable-follower',
    ],
  },
  llmProvider: {
    apiStyle: 'anthropic',
    baseUrl: 'http://127.0.0.1:43123',
    apiKey: 'test-key-manager_agent',
    model: 'will-be-replaced-by-form-model',
  },
  taskExecutor: { engine: 'agent-harbor' },
  labels: {
    'agentHarbor.testScenario': 'editor-support-m6',
  },
};

describe('DraftTaskEntryVM', () => {
  it('vitest_draft_card_vm_submission: builds the exact POST /api/v1/tasks payload from valid fields', () => {
    const payload = buildDraftTaskEntryCreateTaskRequest(validState, launchDefaults);

    expect(payload).toEqual({
      prompt: 'Implement editor-created task flow\n\nVerify the branch metadata is preserved.',
      repo: {
        mode: 'none',
        branch: 'feature/editor-m6',
      },
      runtime: { type: 'local' },
      workspace_path: '/home/zahary/work/agent-harbor',
      working_copy_mode: 'in_place',
      agents: [
        {
          type: 'acp',
          version: 'latest',
          count: 2,
          settings: { model: 'test-model-manager' },
          acpStdioLaunchCommand: {
            binary: '/home/zahary/blocksense/agent-harbor/target/debug/mock-agent',
            args: [
              '--scenario',
              '/home/zahary/blocksense/agent-harbor/tests/ide-e2e/scenarios/single-task-impl-then-review.yaml',
              '--disable-follower',
            ],
          },
        },
      ],
      output: { format: 'stream-json', flavor: 'ah', nonInteractive: true },
      taskExecutor: { engine: 'agent-harbor' },
      labels: {
        'agentHarbor.source': 'vscode',
        agentHarborTaskTitle: 'Editor-created task flow',
        'agentHarbor.taskTitle': 'Editor-created task flow',
        'agentHarbor.testScenario': 'editor-support-m6',
      },
      llmProvider: {
        apiStyle: 'anthropic',
        baseUrl: 'http://127.0.0.1:43123',
        apiKey: 'test-key-manager_agent',
        model: 'test-model-manager',
      },
    });
  });

  it('disables submit and refuses payload generation when required fields are missing', () => {
    const invalidStates: DraftTaskEntryFormState[] = [
      { ...validState, prompt: '   ' },
      { ...validState, workspacePath: '' },
      { ...validState, agentType: '' },
      { ...validState, model: '' },
      { ...validState, agentCount: 0 },
    ];

    for (const state of invalidStates) {
      const vm = new DraftTaskEntryVM({ state });
      expect(draftTaskEntryCanSubmit(state)).toBe(false);
      expect(vm.canSubmit).toBe(false);
      expect(() => vm.payload).toThrow();
    }
  });
});
