/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * DraftCard ViewModel Tests
 *
 * Comprehensive test suite for draft card display logic covering:
 * - Prompt display computation (truncation, empty detection, placeholder)
 * - Save status mapping (text, icon, color, background for all states)
 * - Agent selection display (summary text, instance counting, empty state)
 * - Validation state (empty prompt, no agents, can submit)
 * - Focus/selection state
 * - Submit button text
 * - Edge cases (whitespace-only prompts, very long prompts, zero-instance agents)
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect, vi } from 'vitest';
import {
  DraftCardVM,
  type DraftCardVMConfig,
  type DraftCardViewProps,
  getSaveStatusDisplayInfo,
  truncateDraftPrompt,
  countTotalAgentInstances,
  formatAgentSummary,
} from '../draft-card-vm';
import type { DraftTask } from '~/lib/api';
import type { SaveStatusType } from '~/components/task-feed/draft/SaveStatus';

// =============================================================================
// Test fixtures
// =============================================================================

/**
 * Creates a minimal DraftTask fixture with sensible defaults.
 */
function createTestDraft(overrides?: Partial<DraftTask>): DraftTask {
  return {
    id: 'draft-test-1',
    prompt: 'Implement authentication',
    repo: {
      mode: 'git',
      url: 'https://github.com/example/project.git',
      branch: 'main',
    },
    agents: [{ type: 'claude-sonnet-4-5', version: '1.0.0', instances: 1 }],
    runtime: { type: 'devcontainer' },
    delivery: { mode: 'pr' },
    createdAt: '2026-01-26T10:00:00Z',
    updatedAt: '2026-01-26T10:00:00Z',
    ...overrides,
  };
}

/** No-op callbacks for config construction. */
const noopCallbacks = {
  onPromptInput: () => {},
  onPromptKeyDown: () => {},
  onPromptFocus: () => {},
  registerPromptTextarea: () => {},
  onRepositoryChange: () => {},
  onBranchChange: () => {},
  onAgentSelectionsChange: () => {},
  onSubmit: () => {},
  onRemove: () => {},
};

/**
 * Creates a minimal DraftCardVMConfig fixture.
 */
function createTestConfig(overrides?: Partial<DraftCardVMConfig>): DraftCardVMConfig {
  return {
    draft: createTestDraft(),
    isSelected: false,
    prompt: 'Implement authentication',
    saveStatus: 'saved',
    selectedRepository: {
      id: '1',
      name: 'project',
      url: 'https://github.com/example/project.git',
    },
    selectedBranch: 'main',
    agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 1 }],
    canSubmit: true,
    isSubmitting: false,
    ...noopCallbacks,
    ...overrides,
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('DraftCard ViewModel Tests', () => {
  // ---------------------------------------------------------------------------
  // Prompt display computation
  // ---------------------------------------------------------------------------
  describe('Prompt Display', () => {
    it('test_prompt_short: returns short prompt as-is', () => {
      expect(truncateDraftPrompt('Fix a bug')).toBe('Fix a bug');
    });

    it('test_prompt_exactly_100_chars: returns 100-char prompt without truncation', () => {
      const prompt100 = 'a'.repeat(100);
      expect(truncateDraftPrompt(prompt100)).toBe(prompt100);
    });

    it('test_prompt_101_chars: truncates at 101 characters', () => {
      const prompt101 = 'a'.repeat(101);
      expect(truncateDraftPrompt(prompt101)).toBe('a'.repeat(100) + '...');
    });

    it('test_prompt_very_long: truncates very long prompt to 100 chars + ellipsis', () => {
      const longPrompt = 'x'.repeat(500);
      const result = truncateDraftPrompt(longPrompt);
      expect(result).toBe('x'.repeat(100) + '...');
      expect(result.length).toBe(103);
    });

    it('test_prompt_empty: handles empty string', () => {
      expect(truncateDraftPrompt('')).toBe('');
    });

    it('test_prompt_custom_max: respects custom max length', () => {
      const prompt = 'Hello World, this is a test prompt';
      expect(truncateDraftPrompt(prompt, 10)).toBe('Hello Worl...');
    });

    it('test_vm_prompt: returns current prompt from config', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: 'Build REST API' }));
      expect(vm.prompt).toBe('Build REST API');
    });

    it('test_vm_truncated_prompt: returns truncated prompt for long text', () => {
      const longPrompt = 'a'.repeat(200);
      const vm = new DraftCardVM(createTestConfig({ prompt: longPrompt }));
      expect(vm.truncatedPrompt).toBe('a'.repeat(100) + '...');
    });

    it('test_vm_truncated_prompt_short: returns full prompt when short', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: 'Fix bug' }));
      expect(vm.truncatedPrompt).toBe('Fix bug');
    });

    it('test_vm_is_prompt_empty: detects empty prompt', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: '' }));
      expect(vm.isPromptEmpty).toBe(true);
    });

    it('test_vm_is_prompt_empty_whitespace: whitespace-only counts as empty', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: '   \t\n  ' }));
      expect(vm.isPromptEmpty).toBe(true);
    });

    it('test_vm_is_prompt_not_empty: non-empty prompt detected correctly', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: 'Some text' }));
      expect(vm.isPromptEmpty).toBe(false);
    });

    it('test_vm_prompt_placeholder: returns expected placeholder text', () => {
      const vm = new DraftCardVM(createTestConfig());
      expect(vm.promptPlaceholder).toBe('Describe what you want the agent to do...');
    });
  });

  // ---------------------------------------------------------------------------
  // Save status mapping
  // ---------------------------------------------------------------------------
  describe('Save Status Mapping', () => {
    it('test_save_status_unsaved: maps unsaved to gray circle', () => {
      const info = getSaveStatusDisplayInfo('unsaved');
      expect(info.text).toBe('Unsaved');
      expect(info.icon).toBe('\u25CB'); // ○
      expect(info.color).toBe('text-gray-500');
      expect(info.bgColor).toBe('bg-gray-50');
    });

    it('test_save_status_saving: maps saving to orange spinner', () => {
      const info = getSaveStatusDisplayInfo('saving');
      expect(info.text).toBe('Saving...');
      expect(info.icon).toBe('\u27F3'); // ⟳
      expect(info.color).toBe('text-orange-600');
      expect(info.bgColor).toBe('bg-orange-50');
    });

    it('test_save_status_saved: maps saved to green check', () => {
      const info = getSaveStatusDisplayInfo('saved');
      expect(info.text).toBe('Saved');
      expect(info.icon).toBe('\u2713'); // ✓
      expect(info.color).toBe('text-green-600');
      expect(info.bgColor).toBe('bg-green-50');
    });

    it('test_save_status_error: maps error to red cross', () => {
      const info = getSaveStatusDisplayInfo('error');
      expect(info.text).toBe('Save failed');
      expect(info.icon).toBe('\u2717'); // ✗
      expect(info.color).toBe('text-red-600');
      expect(info.bgColor).toBe('bg-red-50');
    });

    it('test_vm_save_status_getters: VM exposes all save status fields', () => {
      const vm = new DraftCardVM(createTestConfig({ saveStatus: 'saving' }));
      expect(vm.saveStatus).toBe('saving');
      expect(vm.saveStatusText).toBe('Saving...');
      expect(vm.saveStatusIcon).toBe('\u27F3');
      expect(vm.saveStatusColor).toBe('text-orange-600');
      expect(vm.saveStatusBgColor).toBe('bg-orange-50');
    });

    it('test_vm_save_status_display_info: returns full display info object', () => {
      const vm = new DraftCardVM(createTestConfig({ saveStatus: 'error' }));
      const info = vm.saveStatusDisplayInfo;
      expect(info).toEqual({
        text: 'Save failed',
        icon: '\u2717',
        color: 'text-red-600',
        bgColor: 'bg-red-50',
      });
    });

    it('test_all_save_statuses_produce_valid_display: every status has text and color', () => {
      const allStatuses: SaveStatusType[] = ['unsaved', 'saving', 'saved', 'error'];
      for (const status of allStatuses) {
        const info = getSaveStatusDisplayInfo(status);
        expect(info.text.length).toBeGreaterThan(0);
        expect(info.icon.length).toBeGreaterThan(0);
        expect(info.color).toMatch(/^text-/);
        expect(info.bgColor).toMatch(/^bg-/);
      }
    });
  });

  // ---------------------------------------------------------------------------
  // Agent selection display
  // ---------------------------------------------------------------------------
  describe('Agent Selection Display', () => {
    it('test_count_total_zero: returns 0 for empty selections', () => {
      expect(countTotalAgentInstances([])).toBe(0);
    });

    it('test_count_total_single: counts single agent instances', () => {
      expect(countTotalAgentInstances([{ model: 'GPT-4', instances: 3 }])).toBe(3);
    });

    it('test_count_total_multiple: sums instances across agents', () => {
      expect(
        countTotalAgentInstances([
          { model: 'Claude 3.5 Sonnet', instances: 2 },
          { model: 'GPT-4', instances: 1 },
          { model: 'Claude 3 Haiku', instances: 3 },
        ]),
      ).toBe(6);
    });

    it('test_format_summary_empty: formats empty selection', () => {
      expect(formatAgentSummary([])).toBe('No agents selected');
    });

    it('test_format_summary_single_one_instance: formats single agent with 1 instance', () => {
      expect(formatAgentSummary([{ model: 'GPT-4', instances: 1 }])).toBe('GPT-4');
    });

    it('test_format_summary_single_multiple_instances: formats single agent with N instances', () => {
      expect(formatAgentSummary([{ model: 'Claude 3.5 Sonnet', instances: 3 }])).toBe(
        'Claude 3.5 Sonnet (\u00D73)',
      );
    });

    it('test_format_summary_multiple: formats multiple agents as count summary', () => {
      const result = formatAgentSummary([
        { model: 'Claude 3.5 Sonnet', instances: 2 },
        { model: 'GPT-4', instances: 1 },
      ]);
      expect(result).toBe('2 models, 3 instances');
    });

    it('test_vm_has_agents_selected_true: detects agents are selected', () => {
      const vm = new DraftCardVM(
        createTestConfig({
          agentSelections: [{ model: 'GPT-4', instances: 1 }],
        }),
      );
      expect(vm.hasAgentsSelected).toBe(true);
    });

    it('test_vm_has_agents_selected_false: detects no agents selected', () => {
      const vm = new DraftCardVM(
        createTestConfig({
          agentSelections: [],
        }),
      );
      expect(vm.hasAgentsSelected).toBe(false);
    });

    it('test_vm_total_agent_instances: returns total count', () => {
      const vm = new DraftCardVM(
        createTestConfig({
          agentSelections: [
            { model: 'Claude 3.5 Sonnet', instances: 2 },
            { model: 'GPT-4', instances: 3 },
          ],
        }),
      );
      expect(vm.totalAgentInstances).toBe(5);
    });

    it('test_vm_agent_summary: returns formatted summary', () => {
      const vm = new DraftCardVM(
        createTestConfig({
          agentSelections: [
            { model: 'Claude 3.5 Sonnet', instances: 2 },
            { model: 'GPT-4', instances: 1 },
          ],
        }),
      );
      expect(vm.agentSummary).toBe('2 models, 3 instances');
    });
  });

  // ---------------------------------------------------------------------------
  // Validation state
  // ---------------------------------------------------------------------------
  describe('Validation State', () => {
    it('test_vm_can_submit_true: reflects canSubmit config', () => {
      const vm = new DraftCardVM(createTestConfig({ canSubmit: true }));
      expect(vm.canSubmit).toBe(true);
    });

    it('test_vm_can_submit_false: reflects canSubmit config when false', () => {
      const vm = new DraftCardVM(createTestConfig({ canSubmit: false }));
      expect(vm.canSubmit).toBe(false);
    });

    it('test_vm_is_submitting: reflects isSubmitting config', () => {
      const vmSubmitting = new DraftCardVM(createTestConfig({ isSubmitting: true }));
      expect(vmSubmitting.isSubmitting).toBe(true);

      const vmNotSubmitting = new DraftCardVM(createTestConfig({ isSubmitting: false }));
      expect(vmNotSubmitting.isSubmitting).toBe(false);
    });

    it('test_vm_submit_button_text_normal: shows "Go" when not submitting', () => {
      const vm = new DraftCardVM(createTestConfig({ isSubmitting: false }));
      expect(vm.submitButtonText).toBe('Go');
    });

    it('test_vm_submit_button_text_submitting: shows "..." when submitting', () => {
      const vm = new DraftCardVM(createTestConfig({ isSubmitting: true }));
      expect(vm.submitButtonText).toBe('...');
    });
  });

  // ---------------------------------------------------------------------------
  // Focus / Selection state
  // ---------------------------------------------------------------------------
  describe('Focus and Selection State', () => {
    it('test_vm_is_selected_true: reflects selection state', () => {
      const vm = new DraftCardVM(createTestConfig({ isSelected: true }));
      expect(vm.isSelected).toBe(true);
    });

    it('test_vm_is_selected_false: reflects unselected state', () => {
      const vm = new DraftCardVM(createTestConfig({ isSelected: false }));
      expect(vm.isSelected).toBe(false);
    });

    it('test_vm_draft_id: returns draft ID', () => {
      const vm = new DraftCardVM(
        createTestConfig({
          draft: createTestDraft({ id: 'my-draft-42' }),
        }),
      );
      expect(vm.draftId).toBe('my-draft-42');
    });
  });

  // ---------------------------------------------------------------------------
  // Repository / Branch
  // ---------------------------------------------------------------------------
  describe('Repository and Branch', () => {
    it('test_vm_selected_repository: returns selected repo', () => {
      const repo = { id: '1', name: 'my-repo', url: 'https://example.com/repo.git' };
      const vm = new DraftCardVM(createTestConfig({ selectedRepository: repo }));
      expect(vm.selectedRepository).toEqual(repo);
    });

    it('test_vm_selected_repository_null: returns null when no repo', () => {
      const vm = new DraftCardVM(createTestConfig({ selectedRepository: null }));
      expect(vm.selectedRepository).toBeNull();
    });

    it('test_vm_selected_branch: returns selected branch', () => {
      const vm = new DraftCardVM(createTestConfig({ selectedBranch: 'develop' }));
      expect(vm.selectedBranch).toBe('develop');
    });

    it('test_vm_selected_branch_empty: returns empty string when no branch', () => {
      const vm = new DraftCardVM(createTestConfig({ selectedBranch: '' }));
      expect(vm.selectedBranch).toBe('');
    });
  });

  // ---------------------------------------------------------------------------
  // Callbacks
  // ---------------------------------------------------------------------------
  describe('Callbacks', () => {
    it('test_vm_on_submit_callback: passes through onSubmit handler', () => {
      const spy = vi.fn();
      const vm = new DraftCardVM(createTestConfig({ onSubmit: spy }));
      vm.onSubmit();
      expect(spy).toHaveBeenCalledOnce();
    });

    it('test_vm_on_remove_callback: passes through onRemove handler', () => {
      const spy = vi.fn();
      const vm = new DraftCardVM(createTestConfig({ onRemove: spy }));
      vm.onRemove();
      expect(spy).toHaveBeenCalledOnce();
    });

    it('test_vm_on_prompt_input_callback: passes through onPromptInput handler', () => {
      const spy = vi.fn();
      const vm = new DraftCardVM(createTestConfig({ onPromptInput: spy }));
      vm.onPromptInput('new value');
      expect(spy).toHaveBeenCalledWith('new value');
    });

    it('test_vm_on_prompt_focus_callback: passes through onPromptFocus handler', () => {
      const spy = vi.fn();
      const vm = new DraftCardVM(createTestConfig({ onPromptFocus: spy }));
      vm.onPromptFocus();
      expect(spy).toHaveBeenCalledOnce();
    });

    it('test_vm_on_repository_change_callback: passes through onRepositoryChange', () => {
      const spy = vi.fn();
      const repo = { id: '2', name: 'other-repo' };
      const vm = new DraftCardVM(createTestConfig({ onRepositoryChange: spy }));
      vm.onRepositoryChange(repo);
      expect(spy).toHaveBeenCalledWith(repo);
    });

    it('test_vm_on_branch_change_callback: passes through onBranchChange', () => {
      const spy = vi.fn();
      const vm = new DraftCardVM(createTestConfig({ onBranchChange: spy }));
      vm.onBranchChange('feature/new');
      expect(spy).toHaveBeenCalledWith('feature/new');
    });

    it('test_vm_on_agent_selections_change_callback: passes through handler', () => {
      const spy = vi.fn();
      const selections = [{ model: 'GPT-4', instances: 2 }];
      const vm = new DraftCardVM(createTestConfig({ onAgentSelectionsChange: spy }));
      vm.onAgentSelectionsChange(selections);
      expect(spy).toHaveBeenCalledWith(selections);
    });
  });

  // ---------------------------------------------------------------------------
  // viewProps assembly
  // ---------------------------------------------------------------------------
  describe('DraftCardVM viewProps', () => {
    it('test_vm_view_props_complete: produces complete props object', () => {
      const onSubmit = vi.fn();
      const onRemove = vi.fn();
      const onPromptInput = vi.fn();

      const vm = new DraftCardVM(
        createTestConfig({
          draft: createTestDraft({ id: 'draft-xyz' }),
          isSelected: true,
          prompt: 'Build a REST API for user management',
          saveStatus: 'saving',
          selectedRepository: { id: '1', name: 'my-project', url: 'https://example.com/p.git' },
          selectedBranch: 'develop',
          agentSelections: [{ model: 'Claude 3.5 Sonnet', instances: 2 }],
          canSubmit: true,
          isSubmitting: false,
          onSubmit,
          onRemove,
          onPromptInput,
        }),
      );

      const props: DraftCardViewProps = vm.viewProps;

      expect(props.draftId).toBe('draft-xyz');
      expect(props.prompt).toBe('Build a REST API for user management');
      expect(props.truncatedPrompt).toBe('Build a REST API for user management');
      expect(props.isPromptEmpty).toBe(false);
      expect(props.promptPlaceholder).toBe('Describe what you want the agent to do...');
      expect(props.saveStatus).toBe('saving');
      expect(props.saveStatusText).toBe('Saving...');
      expect(props.saveStatusIcon).toBe('\u27F3');
      expect(props.saveStatusColor).toBe('text-orange-600');
      expect(props.saveStatusBgColor).toBe('bg-orange-50');
      expect(props.agentSelections).toEqual([{ model: 'Claude 3.5 Sonnet', instances: 2 }]);
      expect(props.hasAgentsSelected).toBe(true);
      expect(props.totalAgentInstances).toBe(2);
      expect(props.agentSummary).toBe('Claude 3.5 Sonnet (\u00D72)');
      expect(props.selectedRepository).toEqual({
        id: '1',
        name: 'my-project',
        url: 'https://example.com/p.git',
      });
      expect(props.selectedBranch).toBe('develop');
      expect(props.canSubmit).toBe(true);
      expect(props.isSubmitting).toBe(false);
      expect(props.submitButtonText).toBe('Go');
      expect(props.isSelected).toBe(true);
      expect(props.onSubmit).toBe(onSubmit);
      expect(props.onRemove).toBe(onRemove);
      expect(props.onPromptInput).toBe(onPromptInput);
    });
  });

  // ---------------------------------------------------------------------------
  // Update method
  // ---------------------------------------------------------------------------
  describe('DraftCardVM Update', () => {
    it('test_vm_update_selection: toggles selection state via update', () => {
      const vm = new DraftCardVM(createTestConfig({ isSelected: false }));
      expect(vm.isSelected).toBe(false);

      vm.update({ isSelected: true });
      expect(vm.isSelected).toBe(true);

      vm.update({ isSelected: false });
      expect(vm.isSelected).toBe(false);
    });

    it('test_vm_update_save_status: updates save status', () => {
      const vm = new DraftCardVM(createTestConfig({ saveStatus: 'saved' }));
      expect(vm.saveStatusText).toBe('Saved');

      vm.update({ saveStatus: 'saving' });
      expect(vm.saveStatusText).toBe('Saving...');

      vm.update({ saveStatus: 'error' });
      expect(vm.saveStatusText).toBe('Save failed');
    });

    it('test_vm_update_prompt: updates prompt and derived values', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: 'Short' }));
      expect(vm.isPromptEmpty).toBe(false);

      vm.update({ prompt: '' });
      expect(vm.isPromptEmpty).toBe(true);

      vm.update({ prompt: 'x'.repeat(200) });
      expect(vm.truncatedPrompt).toBe('x'.repeat(100) + '...');
    });

    it('test_vm_update_agent_selections: updates agent display', () => {
      const vm = new DraftCardVM(createTestConfig({ agentSelections: [] }));
      expect(vm.hasAgentsSelected).toBe(false);
      expect(vm.agentSummary).toBe('No agents selected');

      vm.update({
        agentSelections: [
          { model: 'Claude 3.5 Sonnet', instances: 2 },
          { model: 'GPT-4', instances: 1 },
        ],
      });
      expect(vm.hasAgentsSelected).toBe(true);
      expect(vm.totalAgentInstances).toBe(3);
      expect(vm.agentSummary).toBe('2 models, 3 instances');
    });
  });

  // ---------------------------------------------------------------------------
  // Edge cases
  // ---------------------------------------------------------------------------
  describe('Edge Cases', () => {
    it('test_edge_empty_prompt_whitespace: whitespace-only prompt is empty', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: '   ' }));
      expect(vm.isPromptEmpty).toBe(true);
      expect(vm.truncatedPrompt).toBe('   ');
    });

    it('test_edge_very_long_prompt: handles extremely long prompt', () => {
      const prompt = 'A'.repeat(10000);
      const vm = new DraftCardVM(createTestConfig({ prompt }));
      expect(vm.truncatedPrompt).toBe('A'.repeat(100) + '...');
      expect(vm.prompt).toBe(prompt); // Full prompt still accessible
    });

    it('test_edge_zero_instance_agents: agents with 0 instances count as none', () => {
      const vm = new DraftCardVM(
        createTestConfig({
          agentSelections: [{ model: 'GPT-4', instances: 0 }],
        }),
      );
      // 0 total instances means no agents effectively selected
      expect(vm.totalAgentInstances).toBe(0);
      expect(vm.hasAgentsSelected).toBe(false);
    });

    it('test_edge_single_char_prompt: single character is non-empty', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: 'x' }));
      expect(vm.isPromptEmpty).toBe(false);
      expect(vm.truncatedPrompt).toBe('x');
    });

    it('test_edge_newlines_in_prompt: newlines count as non-empty', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: '\nHello\nWorld\n' }));
      expect(vm.isPromptEmpty).toBe(false);
    });

    it('test_edge_tabs_only_prompt: tabs-only prompt is empty', () => {
      const vm = new DraftCardVM(createTestConfig({ prompt: '\t\t\t' }));
      expect(vm.isPromptEmpty).toBe(true);
    });

    it('test_edge_many_agents: handles many agent selections', () => {
      const selections = Array.from({ length: 10 }, (_, i) => ({
        model: `Model-${i}`,
        instances: i + 1,
      }));
      const vm = new DraftCardVM(createTestConfig({ agentSelections: selections }));
      // 1+2+3+...+10 = 55
      expect(vm.totalAgentInstances).toBe(55);
      expect(vm.hasAgentsSelected).toBe(true);
      expect(vm.agentSummary).toBe('10 models, 55 instances');
    });
  });
});
