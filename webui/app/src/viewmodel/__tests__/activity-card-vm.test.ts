/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Activity Card ViewModel Tests
 *
 * Comprehensive test suite for the activity card ViewModel covering:
 * - Each card type instantiation
 * - Expand/collapse state management
 * - Elapsed time updates (for hero cards)
 * - Dimmed state transitions
 * - Exit status (success/failure) based on exit code
 * - Content copying (text extraction for each card type)
 * - Output size tracking
 * - Hero card state management
 * - Type guards and content type detection
 * - Computed properties
 * - Edge cases
 *
 * **Architecture Note**: ViewModels expose state as ENUMS, not display values.
 * Display mapping (colors, CSS classes, icons) is handled by the View layer.
 * These tests only verify semantic state.
 *
 * Pure unit tests -- no browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  ActivityCardVM,
  type ActivityCardConfig,
  type ActivityCardType,
  type CardContent,
  type ThoughtContent,
  type RanContent,
  type EditedContent,
  type ReadContent,
  type DeletedContent,
  type CompletedContent,
  type UserContent,
  type OutputSize,
  type PlanContent,
  type PlanContentEntry,
  type PlanEntryStatus,
  type ExecutionKind,
  // Helper functions
  determineExitStatus,
  extractCopyableText,
  calculateOutputSize,
  // Type guards
  isThoughtContent,
  isRanContent,
  isEditedContent,
  isReadContent,
  isDeletedContent,
  isCompletedContent,
  isUserContent,
  isPlanContent,
} from '@agent-harbor/webui-shared/viewmodel/activity-card-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a timestamp for testing (with optional offset in seconds).
 */
function createTimestamp(offsetSeconds: number = 0): Date {
  return new Date(Date.now() - offsetSeconds * 1000);
}

/**
 * Creates a thought content fixture.
 */
function createThoughtContent(text: string = 'Test thought'): ThoughtContent {
  return { text };
}

/**
 * Creates a ran content fixture.
 */
function createRanContent(overrides?: Partial<RanContent>): RanContent {
  return {
    command: 'npm test',
    output: 'All tests passed\n10 tests, 0 failures',
    exitCode: 0,
    duration: 5000,
    ...overrides,
  };
}

/**
 * Creates an edited content fixture.
 */
function createEditedContent(fileCount: number = 2): EditedContent {
  return {
    files: Array.from({ length: fileCount }, (_, i) => ({
      path: `src/file${i + 1}.ts`,
      additions: (i + 1) * 10,
      deletions: (i + 1) * 5,
    })),
  };
}

/**
 * Creates a read content fixture.
 */
function createReadContent(fileCount: number = 2, withLineRange: boolean = false): ReadContent {
  return {
    files: Array.from({ length: fileCount }, (_, i) => ({
      path: `src/file${i + 1}.ts`,
      ...(withLineRange ? { lineRange: { start: i * 10 + 1, end: (i + 1) * 10 } } : {}),
    })),
  };
}

/**
 * Creates a deleted content fixture.
 */
function createDeletedContent(fileCount: number = 2): DeletedContent {
  return {
    files: Array.from({ length: fileCount }, (_, i) => ({
      path: `src/deprecated${i + 1}.ts`,
    })),
  };
}

/**
 * Creates a completed content fixture.
 */
function createCompletedContent(overrides?: Partial<CompletedContent>): CompletedContent {
  return {
    summary: 'Task completed successfully',
    accomplishments: ['Implemented feature X', 'Fixed bug Y', 'Added tests'],
    ...overrides,
  };
}

/**
 * Creates a user content fixture.
 */
function createUserContent(overrides?: Partial<UserContent>): UserContent {
  return {
    message: 'Please implement the feature',
    isConfirmed: true,
    ...overrides,
  };
}

/**
 * Creates a plan content fixture.
 *
 * @param overrides - Optional overrides for the plan content
 */
function createPlanContent(overrides?: Partial<PlanContent>): PlanContent {
  return {
    entries: [
      { content: 'Implement feature', status: 'completed' },
      { content: 'Write tests', status: 'in_progress' },
      { content: 'Update docs', status: 'pending' },
    ],
    ...overrides,
  };
}

/**
 * Creates an activity card config for a specific type.
 */
function createCardConfig(
  cardType: ActivityCardType,
  content?: CardContent,
  overrides?: Partial<ActivityCardConfig>,
): ActivityCardConfig {
  const defaultContent: Record<ActivityCardType, CardContent> = {
    thought: createThoughtContent(),
    ran: createRanContent(),
    edited: createEditedContent(),
    read: createReadContent(),
    deleted: createDeletedContent(),
    completed: createCompletedContent(),
    user: createUserContent(),
    plan: createPlanContent(),
    'sub-agent': { subAgentId: 'sa-1', kind: 'spawned', task: 'Test task' },
    delegation: { kind: 'started', activeSubAgents: 1, totalSubAgents: 2 },
    orchestration: { kind: 'milestone_updated', description: 'Test orchestration' },
    'llm-request': {
      model: 'test-model',
      inputTokens: 100,
      outputTokens: 50,
      hasToolCalls: false,
      responseSummary: 'Test',
    },
    // AQA M6: the inline AGENT QUESTION card is rendered by the timeline VM +
    // AgentQuestionCard (keyed off SessionEvent::AgentQuestion), not by this
    // per-card VM's content union; a thought-shaped placeholder satisfies the
    // exhaustive record here.
    'agent-question': createThoughtContent(),
    'anti-halting': {
      eventKind: 'stall_concluded',
      classification: 'deadlock',
      confidencePct: 94,
      diagnosticLevel: 'L2',
      command: 'cargo test --workspace',
      commandId: 'cmd-1',
      pid: 4242,
      summary: 'Concluded deadlock stall after 45s (L2)',
      recoveryAction: 'process_terminated',
      ptyAttachable: false,
    },
  };

  return {
    id: `card-${cardType}-${Date.now()}`,
    cardType,
    timestamp: createTimestamp(),
    content: content ?? defaultContent[cardType],
    ...overrides,
  };
}

// =============================================================================
// Tests
// =============================================================================

describe('Activity Card ViewModel Tests', () => {
  // ===========================================================================
  // Pure Helper Function Tests
  // ===========================================================================

  describe('determineExitStatus', () => {
    it('test_exit_status_success: returns success for exit code 0', () => {
      expect(determineExitStatus(0)).toBe('success');
    });

    it('test_exit_status_failure_one: returns failure for exit code 1', () => {
      expect(determineExitStatus(1)).toBe('failure');
    });

    it('test_exit_status_failure_other: returns failure for other non-zero codes', () => {
      expect(determineExitStatus(127)).toBe('failure');
      expect(determineExitStatus(255)).toBe('failure');
      expect(determineExitStatus(-1)).toBe('failure');
    });

    it('test_exit_status_null: returns null for null input', () => {
      expect(determineExitStatus(null)).toBeNull();
    });
  });

  describe('calculateOutputSize', () => {
    it('test_calculate_empty_output: handles empty string', () => {
      const size = calculateOutputSize('');
      expect(size.bytes).toBe(0);
      expect(size.tokens).toBe(0);
      expect(size.lines).toBe(0);
    });

    it('test_calculate_simple_output: calculates simple string', () => {
      const size = calculateOutputSize('Hello');
      expect(size.bytes).toBe(5);
      expect(size.tokens).toBeGreaterThan(0);
      expect(size.lines).toBe(1);
    });

    it('test_calculate_multiline_output: counts lines correctly', () => {
      const size = calculateOutputSize('Line 1\nLine 2\nLine 3');
      expect(size.lines).toBe(3);
    });

    it('test_calculate_unicode_output: handles unicode correctly', () => {
      const size = calculateOutputSize('Hello');
      // ASCII bytes
      expect(size.bytes).toBe(5);
    });

    it('test_calculate_large_output: handles large output', () => {
      const largeOutput = 'x'.repeat(10000);
      const size = calculateOutputSize(largeOutput);
      expect(size.bytes).toBe(10000);
      expect(size.tokens).toBe(2500); // ~4 chars per token
    });
  });

  describe('extractCopyableText', () => {
    it('test_extract_thought: extracts thought text', () => {
      const content = createThoughtContent('Analyzing the codebase');
      const text = extractCopyableText('thought', content);
      expect(text).toBe('Analyzing the codebase');
    });

    it('test_extract_ran: extracts command and output', () => {
      const content = createRanContent({
        command: 'npm test',
        output: 'Tests passed',
        exitCode: 0,
      });
      const text = extractCopyableText('ran', content);
      expect(text).toContain('$ npm test');
      expect(text).toContain('Tests passed');
      expect(text).toContain('Exit code: 0');
    });

    it('test_extract_ran_no_output: handles empty output', () => {
      const content = createRanContent({
        command: 'mkdir test',
        output: '',
        exitCode: 0,
      });
      const text = extractCopyableText('ran', content);
      expect(text).toContain('$ mkdir test');
      expect(text).toContain('Exit code: 0');
    });

    it('test_extract_edited: extracts file paths with changes', () => {
      const content = createEditedContent(2);
      const text = extractCopyableText('edited', content);
      expect(text).toContain('src/file1.ts (+10 -5)');
      expect(text).toContain('src/file2.ts (+20 -10)');
    });

    it('test_extract_edited_empty: handles no files edited', () => {
      const content: EditedContent = { files: [] };
      const text = extractCopyableText('edited', content);
      expect(text).toBe('No files edited');
    });

    it('test_extract_read: extracts file paths', () => {
      const content = createReadContent(2, false);
      const text = extractCopyableText('read', content);
      expect(text).toContain('src/file1.ts');
      expect(text).toContain('src/file2.ts');
    });

    it('test_extract_read_with_line_range: includes line ranges', () => {
      const content = createReadContent(2, true);
      const text = extractCopyableText('read', content);
      expect(text).toContain('src/file1.ts:1-10');
      expect(text).toContain('src/file2.ts:11-20');
    });

    it('test_extract_read_empty: handles no files read', () => {
      const content: ReadContent = { files: [] };
      const text = extractCopyableText('read', content);
      expect(text).toBe('No files read');
    });

    it('test_extract_deleted: extracts deleted file paths', () => {
      const content = createDeletedContent(2);
      const text = extractCopyableText('deleted', content);
      expect(text).toContain('src/deprecated1.ts');
      expect(text).toContain('src/deprecated2.ts');
    });

    it('test_extract_deleted_empty: handles no files deleted', () => {
      const content: DeletedContent = { files: [] };
      const text = extractCopyableText('deleted', content);
      expect(text).toBe('No files deleted');
    });

    it('test_extract_completed: extracts summary and accomplishments', () => {
      const content = createCompletedContent();
      const text = extractCopyableText('completed', content);
      expect(text).toContain('Task completed successfully');
      expect(text).toContain('Accomplishments:');
      expect(text).toContain('- Implemented feature X');
      expect(text).toContain('- Fixed bug Y');
      expect(text).toContain('- Added tests');
    });

    it('test_extract_completed_no_accomplishments: handles no accomplishments', () => {
      const content: CompletedContent = {
        summary: 'Done',
        accomplishments: [],
      };
      const text = extractCopyableText('completed', content);
      expect(text).toBe('Done');
      expect(text).not.toContain('Accomplishments');
    });

    it('test_extract_user: extracts user message', () => {
      const content = createUserContent({ message: 'Please fix the bug' });
      const text = extractCopyableText('user', content);
      expect(text).toBe('Please fix the bug');
    });
  });

  // ===========================================================================
  // Type Guard Tests
  // ===========================================================================

  describe('Type Guards', () => {
    it('test_is_thought_content: identifies thought content', () => {
      expect(isThoughtContent(createThoughtContent())).toBe(true);
      expect(isThoughtContent(createRanContent())).toBe(false);
      expect(isThoughtContent(createEditedContent())).toBe(false);
    });

    it('test_is_ran_content: identifies ran content', () => {
      expect(isRanContent(createRanContent())).toBe(true);
      expect(isRanContent(createThoughtContent())).toBe(false);
      expect(isRanContent(createEditedContent())).toBe(false);
    });

    it('test_is_edited_content: identifies edited content', () => {
      expect(isEditedContent(createEditedContent())).toBe(true);
      expect(isEditedContent(createThoughtContent())).toBe(false);
      expect(isEditedContent(createRanContent())).toBe(false);
    });

    it('test_is_edited_content_empty: handles empty files array', () => {
      const content: EditedContent = { files: [] };
      expect(isEditedContent(content)).toBe(true);
    });

    it('test_is_read_content: identifies read content', () => {
      // ReadContent with lineRange is unambiguous
      expect(isReadContent(createReadContent(2, true))).toBe(true);
      expect(isReadContent(createThoughtContent())).toBe(false);
      expect(isReadContent(createEditedContent())).toBe(false);
    });

    it('test_is_read_content_without_linerange: files without lineRange also pass', () => {
      // Note: Files with only 'path' are ambiguous with DeletedContent,
      // but we accept them as ReadContent. The ViewModel uses cardType to disambiguate.
      expect(isReadContent(createReadContent(2, false))).toBe(true);
    });

    it('test_is_deleted_content: identifies deleted content', () => {
      expect(isDeletedContent(createDeletedContent())).toBe(true);
      expect(isDeletedContent(createThoughtContent())).toBe(false);
      expect(isDeletedContent(createEditedContent())).toBe(false);
    });

    it('test_is_read_vs_deleted_ambiguity: files with only path match both guards', () => {
      // This documents intentional behavior: files with only 'path' are ambiguous
      // The ViewModel relies on cardType for disambiguation, not content structure
      const filesWithOnlyPath: ReadContent = { files: [{ path: 'file.ts' }] };
      expect(isReadContent(filesWithOnlyPath)).toBe(true);
      expect(isDeletedContent(filesWithOnlyPath)).toBe(true);
    });

    it('test_is_completed_content: identifies completed content', () => {
      expect(isCompletedContent(createCompletedContent())).toBe(true);
      expect(isCompletedContent(createThoughtContent())).toBe(false);
    });

    it('test_is_user_content: identifies user content', () => {
      expect(isUserContent(createUserContent())).toBe(true);
      expect(isUserContent(createThoughtContent())).toBe(false);
    });

    it('test_is_plan_content: identifies plan content', () => {
      expect(isPlanContent(createPlanContent())).toBe(true);
      expect(isPlanContent(createThoughtContent())).toBe(false);
      expect(isPlanContent(createRanContent())).toBe(false);
    });

    it('test_is_plan_content_empty_entries: handles empty entries array', () => {
      const content: PlanContent = { entries: [] };
      expect(isPlanContent(content)).toBe(true);
    });

    it('test_is_plan_content_with_is_update: handles isUpdate flag', () => {
      const content: PlanContent = {
        entries: [{ content: 'Task', status: 'pending' }],
        isUpdate: true,
      };
      expect(isPlanContent(content)).toBe(true);
    });

    it('test_is_plan_content_not_array: rejects content without entries array', () => {
      const notPlan = { entries: 'not an array' };
      expect(isPlanContent(notPlan as unknown as CardContent)).toBe(false);
    });

    it('test_is_plan_content_missing_entries: rejects content without entries property', () => {
      const notPlan = { text: 'some text' };
      expect(isPlanContent(notPlan as unknown as CardContent)).toBe(false);
    });
  });

  // ===========================================================================
  // Plan Card Specific Tests (M3.1)
  // ===========================================================================

  describe('Plan Card VM Entry Status', () => {
    it('test_plan_card_vm_entry_status_pending: tracks pending status', () => {
      const content: PlanContent = {
        entries: [
          { content: 'Task 1', status: 'pending' },
          { content: 'Task 2', status: 'pending' },
        ],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      expect(vm.cardType).toBe('plan');
      expect(vm.content).toEqual(content);

      // Verify entries have correct status
      const planContent = vm.content as PlanContent;
      expect(planContent.entries[0]?.status).toBe('pending');
      expect(planContent.entries[1]?.status).toBe('pending');
    });

    it('test_plan_card_vm_entry_status_in_progress: tracks in_progress status', () => {
      const content: PlanContent = {
        entries: [{ content: 'Active task', status: 'in_progress' }],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.entries[0]?.status).toBe('in_progress');
    });

    it('test_plan_card_vm_entry_status_completed: tracks completed status', () => {
      const content: PlanContent = {
        entries: [{ content: 'Done task', status: 'completed' }],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.entries[0]?.status).toBe('completed');
    });

    it('test_plan_card_vm_entry_status_mixed: tracks mixed statuses correctly', () => {
      const content: PlanContent = {
        entries: [
          { content: 'Done', status: 'completed' },
          { content: 'Doing', status: 'in_progress' },
          { content: 'Todo', status: 'pending' },
        ],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.entries.length).toBe(3);
      expect(planContent.entries[0]?.status).toBe('completed');
      expect(planContent.entries[1]?.status).toBe('in_progress');
      expect(planContent.entries[2]?.status).toBe('pending');
    });

    it('test_plan_card_vm_entry_priority: tracks priority correctly', () => {
      const content: PlanContent = {
        entries: [
          { content: 'High priority', status: 'in_progress', priority: 'high' },
          { content: 'Medium priority', status: 'pending', priority: 'medium' },
          { content: 'Low priority', status: 'pending', priority: 'low' },
          { content: 'No priority', status: 'pending' },
        ],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.entries[0]?.priority).toBe('high');
      expect(planContent.entries[1]?.priority).toBe('medium');
      expect(planContent.entries[2]?.priority).toBe('low');
      expect(planContent.entries[3]?.priority).toBeUndefined();
    });

    it('test_plan_card_vm_is_update_true: tracks isUpdate flag as true', () => {
      const content: PlanContent = {
        entries: [{ content: 'Updated task', status: 'in_progress' }],
        isUpdate: true,
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.isUpdate).toBe(true);
    });

    it('test_plan_card_vm_is_update_false: tracks isUpdate flag as false', () => {
      const content: PlanContent = {
        entries: [{ content: 'New task', status: 'pending' }],
        isUpdate: false,
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.isUpdate).toBe(false);
    });

    it('test_plan_card_vm_is_update_undefined: handles undefined isUpdate', () => {
      const content: PlanContent = {
        entries: [{ content: 'Task', status: 'pending' }],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.isUpdate).toBeUndefined();
    });
  });

  describe('Plan Card Status Icons', () => {
    // These tests verify the ViewModel correctly tracks status values
    // that the View layer will map to icons:
    // - pending -> ○ (empty circle)
    // - in_progress -> ● (filled circle)
    // - completed -> ✓ (checkmark)

    it('test_plan_card_status_icons_pending: pending status is preserved for icon mapping', () => {
      const entry: PlanContentEntry = { content: 'Pending task', status: 'pending' };
      const content: PlanContent = { entries: [entry] };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      // ViewModel preserves 'pending' status which View maps to ○ icon
      expect(planContent.entries[0]?.status).toBe('pending');
    });

    it('test_plan_card_status_icons_in_progress: in_progress status is preserved for icon mapping', () => {
      const entry: PlanContentEntry = { content: 'Active task', status: 'in_progress' };
      const content: PlanContent = { entries: [entry] };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      // ViewModel preserves 'in_progress' status which View maps to ● icon with cyan color
      expect(planContent.entries[0]?.status).toBe('in_progress');
    });

    it('test_plan_card_status_icons_completed: completed status is preserved for icon mapping', () => {
      const entry: PlanContentEntry = { content: 'Done task', status: 'completed' };
      const content: PlanContent = { entries: [entry] };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      // ViewModel preserves 'completed' status which View maps to ✓ icon with green color
      expect(planContent.entries[0]?.status).toBe('completed');
    });

    it('test_plan_card_status_icons_all_statuses: all status values are valid', () => {
      const statuses: PlanEntryStatus[] = ['pending', 'in_progress', 'completed'];
      const entries = statuses.map((status, i) => ({
        content: `Task ${i + 1}`,
        status,
      }));
      const content: PlanContent = { entries };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      statuses.forEach((expectedStatus, i) => {
        expect(planContent.entries[i]?.status).toBe(expectedStatus);
      });
    });
  });

  describe('Plan Card Incremental Update', () => {
    it('test_plan_card_incremental_update_true: isUpdate=true shows as incremental update', () => {
      const content: PlanContent = {
        entries: [
          { content: 'Original task', status: 'completed' },
          { content: 'New task added', status: 'in_progress' },
        ],
        isUpdate: true,
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.isUpdate).toBe(true);
      // This flag indicates to the View layer to show "Plan Updated" title
      // and the update badge UI element
    });

    it('test_plan_card_incremental_update_false: isUpdate=false is new plan', () => {
      const content: PlanContent = {
        entries: [{ content: 'Initial plan', status: 'pending' }],
        isUpdate: false,
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.isUpdate).toBe(false);
      // This means View layer shows "Agent Plan" title without update badge
    });

    it('test_plan_card_incremental_update_with_progress: update shows progress changes', () => {
      // Simulates a plan update where some tasks progressed
      const content: PlanContent = {
        entries: [
          { content: 'Task 1', status: 'completed' },
          { content: 'Task 2', status: 'completed' },
          { content: 'Task 3', status: 'in_progress' },
          { content: 'Task 4', status: 'pending' },
        ],
        isUpdate: true,
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const planContent = vm.content as PlanContent;
      expect(planContent.isUpdate).toBe(true);
      expect(planContent.entries.filter(e => e.status === 'completed').length).toBe(2);
      expect(planContent.entries.filter(e => e.status === 'in_progress').length).toBe(1);
      expect(planContent.entries.filter(e => e.status === 'pending').length).toBe(1);
    });
  });

  describe('Plan Card extractCopyableText', () => {
    it('test_extract_plan_basic: extracts plan entries as copyable text', () => {
      const content = createPlanContent();
      const text = extractCopyableText('plan', content);

      expect(text).toContain('[completed] Implement feature');
      expect(text).toContain('[in_progress] Write tests');
      expect(text).toContain('[pending] Update docs');
    });

    it('test_extract_plan_empty: handles empty plan', () => {
      const content: PlanContent = { entries: [] };
      const text = extractCopyableText('plan', content);

      expect(text).toBe('');
    });

    it('test_extract_plan_single_entry: handles single entry', () => {
      const content: PlanContent = {
        entries: [{ content: 'Single task', status: 'pending' }],
      };
      const text = extractCopyableText('plan', content);

      expect(text).toBe('[pending] Single task');
    });

    it('test_extract_plan_all_statuses: includes all status values', () => {
      const content: PlanContent = {
        entries: [
          { content: 'Done', status: 'completed' },
          { content: 'Active', status: 'in_progress' },
          { content: 'Todo', status: 'pending' },
        ],
      };
      const text = extractCopyableText('plan', content);

      const lines = text.split('\n');
      expect(lines[0]).toBe('[completed] Done');
      expect(lines[1]).toBe('[in_progress] Active');
      expect(lines[2]).toBe('[pending] Todo');
    });

    it('test_extract_plan_preserves_order: entries are in original order', () => {
      const content: PlanContent = {
        entries: [
          { content: 'First', status: 'pending' },
          { content: 'Second', status: 'pending' },
          { content: 'Third', status: 'pending' },
        ],
      };
      const text = extractCopyableText('plan', content);

      const lines = text.split('\n');
      expect(lines[0]).toContain('First');
      expect(lines[1]).toContain('Second');
      expect(lines[2]).toContain('Third');
    });

    it('test_extract_plan_multiline_content: handles entries with spaces', () => {
      const content: PlanContent = {
        entries: [{ content: 'A task with multiple words and spaces', status: 'pending' }],
      };
      const text = extractCopyableText('plan', content);

      expect(text).toBe('[pending] A task with multiple words and spaces');
    });

    it('test_extract_plan_special_characters: handles special characters', () => {
      const content: PlanContent = {
        entries: [{ content: 'Fix bug #123: "null pointer"', status: 'in_progress' }],
      };
      const text = extractCopyableText('plan', content);

      expect(text).toBe('[in_progress] Fix bug #123: "null pointer"');
    });
  });

  describe('Plan Card VM copyContent', () => {
    it('test_copy_plan_content: copies plan entries via VM', () => {
      const content = createPlanContent();
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const copied = vm.copyContent();
      expect(copied).toContain('[completed] Implement feature');
      expect(copied).toContain('[in_progress] Write tests');
      expect(copied).toContain('[pending] Update docs');
    });

    it('test_copy_plan_empty: copies empty plan', () => {
      const content: PlanContent = { entries: [] };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const copied = vm.copyContent();
      expect(copied).toBe('');
    });

    it('test_copy_plan_with_priority: copies plan (priority not included in text)', () => {
      // Note: The current extractCopyableText implementation does not include priority
      // in the copied text. This test documents that behavior.
      const content: PlanContent = {
        entries: [{ content: 'High priority task', status: 'in_progress', priority: 'high' }],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      const copied = vm.copyContent();
      expect(copied).toBe('[in_progress] High priority task');
      // Priority is not included in the text output
    });
  });

  describe('Plan Card Integration', () => {
    it('test_plan_card_all_features: card with all plan features', () => {
      const content: PlanContent = {
        entries: [
          { content: 'Completed task', status: 'completed' },
          { content: 'Active high priority', status: 'in_progress', priority: 'high' },
          { content: 'Pending task', status: 'pending', priority: 'medium' },
          { content: 'Low priority item', status: 'pending', priority: 'low' },
        ],
        isUpdate: true,
      };
      const timestamp = new Date('2025-06-15T14:30:00Z');
      const vm = new ActivityCardVM(
        createCardConfig('plan', content, {
          id: 'plan-card-1',
          timestamp,
          isExpanded: true,
        }),
      );

      // Identity
      expect(vm.id).toBe('plan-card-1');
      expect(vm.cardType).toBe('plan');
      expect(vm.timestamp).toEqual(timestamp);

      // Expansion state
      expect(vm.isExpanded).toBe(true);

      // Content structure
      const planContent = vm.content as PlanContent;
      expect(planContent.isUpdate).toBe(true);
      expect(planContent.entries.length).toBe(4);

      // Copy content works
      const copied = vm.copyContent();
      expect(copied).toContain('[completed]');
      expect(copied).toContain('[in_progress]');
      expect(copied).toContain('[pending]');
    });

    it('test_plan_card_type_guards_combination: plan content passes only isPlanContent', () => {
      const planContent = createPlanContent();

      expect(isPlanContent(planContent)).toBe(true);
      expect(isThoughtContent(planContent)).toBe(false);
      expect(isRanContent(planContent)).toBe(false);
      expect(isEditedContent(planContent)).toBe(false);
      expect(isReadContent(planContent)).toBe(false);
      expect(isDeletedContent(planContent)).toBe(false);
      expect(isCompletedContent(planContent)).toBe(false);
      expect(isUserContent(planContent)).toBe(false);
    });

    it('test_plan_card_summary: returns plan summary', () => {
      const content: PlanContent = {
        entries: [
          { content: 'Task 1', status: 'pending' },
          { content: 'Task 2', status: 'pending' },
          { content: 'Task 3', status: 'pending' },
        ],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));
      expect(vm.summary).toBe('Agent plan (3 items)');
    });

    it('test_plan_card_summary_single_item: returns singular form', () => {
      const content: PlanContent = {
        entries: [{ content: 'Single task', status: 'pending' }],
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));
      expect(vm.summary).toBe('Agent plan (1 item)');
    });

    it('test_plan_card_summary_update: includes update in summary', () => {
      const content: PlanContent = {
        entries: [
          { content: 'Task 1', status: 'completed' },
          { content: 'Task 2', status: 'in_progress' },
        ],
        isUpdate: true,
      };
      const vm = new ActivityCardVM(createCardConfig('plan', content));
      expect(vm.summary).toBe('Plan updated (2 items)');
    });

    it('test_plan_card_summary_empty: handles empty plan', () => {
      const content: PlanContent = { entries: [] };
      const vm = new ActivityCardVM(createCardConfig('plan', content));
      expect(vm.summary).toBe('Agent plan (0 items)');
    });

    it('test_plan_content_accessor: returns plan content via accessor', () => {
      const content = createPlanContent();
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      expect(vm.planContent).not.toBeNull();
      expect(vm.planContent?.entries.length).toBe(3);
    });

    it('test_plan_content_accessor_null_for_other_types: returns null for non-plan', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.planContent).toBeNull();
    });
  });

  // ===========================================================================
  // Card Instantiation Tests
  // ===========================================================================

  describe('Card Instantiation', () => {
    it('test_create_thought_card: creates thought card', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.cardType).toBe('thought');
      expect(vm.thoughtContent).not.toBeNull();
    });

    it('test_create_ran_card: creates ran card', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));
      expect(vm.cardType).toBe('ran');
      expect(vm.ranContent).not.toBeNull();
    });

    it('test_create_edited_card: creates edited card', () => {
      const vm = new ActivityCardVM(createCardConfig('edited'));
      expect(vm.cardType).toBe('edited');
      expect(vm.editedContent).not.toBeNull();
    });

    it('test_create_read_card: creates read card', () => {
      const vm = new ActivityCardVM(createCardConfig('read'));
      expect(vm.cardType).toBe('read');
      expect(vm.readContent).not.toBeNull();
    });

    it('test_create_deleted_card: creates deleted card', () => {
      const vm = new ActivityCardVM(createCardConfig('deleted'));
      expect(vm.cardType).toBe('deleted');
      expect(vm.deletedContent).not.toBeNull();
    });

    it('test_create_completed_card: creates completed card', () => {
      const vm = new ActivityCardVM(createCardConfig('completed'));
      expect(vm.cardType).toBe('completed');
      expect(vm.completedContent).not.toBeNull();
    });

    it('test_create_user_card: creates user card', () => {
      const vm = new ActivityCardVM(createCardConfig('user'));
      expect(vm.cardType).toBe('user');
      expect(vm.userContent).not.toBeNull();
    });

    it('test_create_plan_card: creates plan card', () => {
      const vm = new ActivityCardVM(createCardConfig('plan'));
      expect(vm.cardType).toBe('plan');
      expect(vm.planContent).not.toBeNull();
    });

    it('test_card_id: stores and returns id', () => {
      const config = createCardConfig('thought', undefined, { id: 'my-unique-id' });
      const vm = new ActivityCardVM(config);
      expect(vm.id).toBe('my-unique-id');
    });

    it('test_card_timestamp: stores and returns timestamp', () => {
      const timestamp = new Date('2025-01-15T12:00:00Z');
      const config = createCardConfig('thought', undefined, { timestamp });
      const vm = new ActivityCardVM(config);
      expect(vm.timestamp).toEqual(timestamp);
    });

    it('test_card_content: stores and returns content', () => {
      const content = createThoughtContent('Specific thought');
      const config = createCardConfig('thought', content);
      const vm = new ActivityCardVM(config);
      expect(vm.content).toEqual(content);
    });
  });

  // ===========================================================================
  // Expansion State Tests
  // ===========================================================================

  describe('Expansion State', () => {
    it('test_initial_collapsed: card is collapsed by default', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.isExpanded).toBe(false);
    });

    it('test_initial_expanded: card can be created expanded', () => {
      const vm = new ActivityCardVM(createCardConfig('thought', undefined, { isExpanded: true }));
      expect(vm.isExpanded).toBe(true);
    });

    it('test_toggle_expanded: toggles expansion state', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.isExpanded).toBe(false);

      vm.toggleExpanded();
      expect(vm.isExpanded).toBe(true);

      vm.toggleExpanded();
      expect(vm.isExpanded).toBe(false);
    });

    it('test_set_expanded: sets expansion state directly', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));

      vm.setExpanded(true);
      expect(vm.isExpanded).toBe(true);

      vm.setExpanded(false);
      expect(vm.isExpanded).toBe(false);
    });

    it('test_expand: expands the card', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));

      vm.expand();
      expect(vm.isExpanded).toBe(true);

      // Calling expand again should be idempotent
      vm.expand();
      expect(vm.isExpanded).toBe(true);
    });

    it('test_collapse: collapses the card', () => {
      const vm = new ActivityCardVM(createCardConfig('thought', undefined, { isExpanded: true }));
      expect(vm.isExpanded).toBe(true);

      vm.collapse();
      expect(vm.isExpanded).toBe(false);

      // Calling collapse again should be idempotent
      vm.collapse();
      expect(vm.isExpanded).toBe(false);
    });
  });

  // ===========================================================================
  // Hero State Tests
  // ===========================================================================

  describe('Hero State', () => {
    it('test_initial_not_hero: card is not hero by default', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));
      expect(vm.isHero).toBe(false);
    });

    it('test_initial_hero: card can be created as hero', () => {
      const vm = new ActivityCardVM(createCardConfig('ran', undefined, { isHero: true }));
      expect(vm.isHero).toBe(true);
    });

    it('test_set_hero_true: sets hero state to true', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.setHero(true);
      expect(vm.isHero).toBe(true);
    });

    it('test_set_hero_false: sets hero state to false', () => {
      const vm = new ActivityCardVM(createCardConfig('ran', undefined, { isHero: true }));

      vm.setHero(false);
      expect(vm.isHero).toBe(false);
    });

    it('test_hero_toggle: toggles hero state', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.setHero(true);
      expect(vm.isHero).toBe(true);

      vm.setHero(false);
      expect(vm.isHero).toBe(false);
    });
  });

  // ===========================================================================
  // Dimmed State Tests
  // ===========================================================================

  describe('Dimmed State', () => {
    it('test_initial_not_dimmed: card is not dimmed by default', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.isDimmed).toBe(false);
    });

    it('test_initial_dimmed: card can be created dimmed', () => {
      const vm = new ActivityCardVM(createCardConfig('thought', undefined, { isDimmed: true }));
      expect(vm.isDimmed).toBe(true);
    });

    it('test_set_dimmed_true: sets dimmed state to true', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));

      vm.setDimmed(true);
      expect(vm.isDimmed).toBe(true);
    });

    it('test_set_dimmed_false: sets dimmed state to false', () => {
      const vm = new ActivityCardVM(createCardConfig('thought', undefined, { isDimmed: true }));

      vm.setDimmed(false);
      expect(vm.isDimmed).toBe(false);
    });

    it('test_dimmed_transition_off_on: transitions from not dimmed to dimmed', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.isDimmed).toBe(false);

      vm.setDimmed(true);
      expect(vm.isDimmed).toBe(true);
    });

    it('test_dimmed_transition_on_off: transitions from dimmed to not dimmed', () => {
      const vm = new ActivityCardVM(createCardConfig('thought', undefined, { isDimmed: true }));
      expect(vm.isDimmed).toBe(true);

      vm.setDimmed(false);
      expect(vm.isDimmed).toBe(false);
    });
  });

  // ===========================================================================
  // Elapsed Time Tests
  // ===========================================================================

  describe('Elapsed Time', () => {
    it('test_initial_no_elapsed: elapsed time is null by default', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));
      expect(vm.elapsedTime).toBeNull();
      expect(vm.hasElapsedTime).toBe(false);
    });

    it('test_update_elapsed: updates elapsed time', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.updateElapsed(5000);
      expect(vm.elapsedTime).toBe(5000);
      expect(vm.hasElapsedTime).toBe(true);
    });

    it('test_update_elapsed_multiple: updates elapsed time multiple times', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.updateElapsed(1000);
      expect(vm.elapsedTime).toBe(1000);

      vm.updateElapsed(2000);
      expect(vm.elapsedTime).toBe(2000);

      vm.updateElapsed(3000);
      expect(vm.elapsedTime).toBe(3000);
    });

    it('test_clear_elapsed: clears elapsed time', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));
      vm.updateElapsed(5000);
      expect(vm.hasElapsedTime).toBe(true);

      vm.clearElapsed();
      expect(vm.elapsedTime).toBeNull();
      expect(vm.hasElapsedTime).toBe(false);
    });

    it('test_start_elapsed_tracking: starts tracking from timestamp', () => {
      const timestamp = new Date(Date.now() - 10000); // 10 seconds ago
      const vm = new ActivityCardVM(createCardConfig('ran', undefined, { timestamp }));

      const now = Date.now();
      vm.startElapsedTracking(now);

      // Should be approximately 10000ms
      expect(vm.elapsedTime).toBeGreaterThanOrEqual(9900);
      expect(vm.elapsedTime).toBeLessThanOrEqual(10100);
    });

    it('test_start_elapsed_tracking_default_now: uses current time by default', () => {
      const timestamp = new Date(Date.now() - 5000); // 5 seconds ago
      const vm = new ActivityCardVM(createCardConfig('ran', undefined, { timestamp }));

      vm.startElapsedTracking();

      // Should be approximately 5000ms
      expect(vm.elapsedTime).toBeGreaterThanOrEqual(4900);
      expect(vm.elapsedTime).toBeLessThanOrEqual(5200);
    });

    it('test_elapsed_for_hero_card: elapsed time works for hero cards', () => {
      const vm = new ActivityCardVM(createCardConfig('ran', undefined, { isHero: true }));

      vm.updateElapsed(15000);

      expect(vm.isHero).toBe(true);
      expect(vm.elapsedTime).toBe(15000);
    });

    it('test_elapsed_zero: handles zero elapsed time', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.updateElapsed(0);
      expect(vm.elapsedTime).toBe(0);
      expect(vm.hasElapsedTime).toBe(true);
    });
  });

  // ===========================================================================
  // Exit Status Tests
  // ===========================================================================

  describe('Exit Status', () => {
    it('test_exit_status_success_code_0: exit code 0 is success', () => {
      const content = createRanContent({ exitCode: 0 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.exitStatus).toBe('success');
      expect(vm.isSuccess).toBe(true);
      expect(vm.isFailure).toBe(false);
    });

    it('test_exit_status_failure_code_1: exit code 1 is failure', () => {
      const content = createRanContent({ exitCode: 1 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.exitStatus).toBe('failure');
      expect(vm.isSuccess).toBe(false);
      expect(vm.isFailure).toBe(true);
    });

    it('test_exit_status_failure_code_127: exit code 127 is failure', () => {
      const content = createRanContent({ exitCode: 127 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.exitStatus).toBe('failure');
      expect(vm.isFailure).toBe(true);
    });

    it('test_exit_status_failure_code_255: exit code 255 is failure', () => {
      const content = createRanContent({ exitCode: 255 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.exitStatus).toBe('failure');
    });

    it('test_exit_status_failure_negative: negative exit code is failure', () => {
      const content = createRanContent({ exitCode: -1 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.exitStatus).toBe('failure');
    });

    it('test_exit_status_null_for_non_ran: non-ran cards have null exit status', () => {
      const thoughtVm = new ActivityCardVM(createCardConfig('thought'));
      expect(thoughtVm.exitStatus).toBeNull();
      expect(thoughtVm.isSuccess).toBe(false);
      expect(thoughtVm.isFailure).toBe(false);

      const editedVm = new ActivityCardVM(createCardConfig('edited'));
      expect(editedVm.exitStatus).toBeNull();

      const userVm = new ActivityCardVM(createCardConfig('user'));
      expect(userVm.exitStatus).toBeNull();
    });

    it('test_exit_code_accessor: returns exit code for ran cards', () => {
      const content = createRanContent({ exitCode: 42 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.exitCode).toBe(42);
    });

    it('test_exit_code_null_for_non_ran: non-ran cards have null exit code', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.exitCode).toBeNull();
    });
  });

  // ===========================================================================
  // Output Size Tests
  // ===========================================================================

  describe('Output Size', () => {
    it('test_auto_calculate_output_size: calculates output size for ran cards', () => {
      const content = createRanContent({ output: 'Line 1\nLine 2\nLine 3' });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.outputSize).not.toBeNull();
      expect(vm.outputSize?.lines).toBe(3);
      expect(vm.hasOutputSize).toBe(true);
    });

    it('test_custom_output_size: uses provided output size', () => {
      const customSize: OutputSize = { bytes: 1000, tokens: 250, lines: 50 };
      const content = createRanContent();
      const vm = new ActivityCardVM(createCardConfig('ran', content, { outputSize: customSize }));

      expect(vm.outputSize).toEqual(customSize);
    });

    it('test_output_size_null_for_non_ran: non-ran cards have null output size', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.outputSize).toBeNull();
      expect(vm.hasOutputSize).toBe(false);
    });

    it('test_set_output_size: sets output size manually', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));

      const size: OutputSize = { bytes: 500, tokens: 125, lines: 25 };
      vm.setOutputSize(size);

      expect(vm.outputSize).toEqual(size);
      expect(vm.hasOutputSize).toBe(true);
    });

    it('test_set_output_size_null: clears output size', () => {
      const content = createRanContent();
      const vm = new ActivityCardVM(createCardConfig('ran', content));
      expect(vm.hasOutputSize).toBe(true);

      vm.setOutputSize(null);
      expect(vm.outputSize).toBeNull();
      expect(vm.hasOutputSize).toBe(false);
    });

    it('test_output_size_empty_output: calculates size for empty output', () => {
      const content = createRanContent({ output: '' });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.outputSize?.bytes).toBe(0);
      expect(vm.outputSize?.lines).toBe(0);
    });

    it('test_output_size_large_output: handles large output', () => {
      const largeOutput = 'x'.repeat(100000);
      const content = createRanContent({ output: largeOutput });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.outputSize?.bytes).toBe(100000);
    });
  });

  // ===========================================================================
  // Content Copying Tests
  // ===========================================================================

  describe('Content Copying', () => {
    it('test_copy_thought: copies thought text', () => {
      const content = createThoughtContent('My deep thoughts');
      const vm = new ActivityCardVM(createCardConfig('thought', content));

      const copied = vm.copyContent();
      expect(copied).toBe('My deep thoughts');
    });

    it('test_copy_ran: copies command and output', () => {
      const content = createRanContent({
        command: 'echo hello',
        output: 'hello',
        exitCode: 0,
      });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      const copied = vm.copyContent();
      expect(copied).toContain('$ echo hello');
      expect(copied).toContain('hello');
      expect(copied).toContain('Exit code: 0');
    });

    it('test_copy_edited: copies file list with changes', () => {
      const vm = new ActivityCardVM(createCardConfig('edited'));
      const copied = vm.copyContent();

      expect(copied).toContain('src/file1.ts');
      expect(copied).toContain('+10');
      expect(copied).toContain('-5');
    });

    it('test_copy_read: copies file list', () => {
      const vm = new ActivityCardVM(createCardConfig('read'));
      const copied = vm.copyContent();

      expect(copied).toContain('src/file1.ts');
    });

    it('test_copy_read_with_line_range: copies file list with line ranges', () => {
      const content = createReadContent(1, true);
      const vm = new ActivityCardVM(createCardConfig('read', content));
      const copied = vm.copyContent();

      expect(copied).toContain(':1-10');
    });

    it('test_copy_deleted: copies deleted file list', () => {
      const vm = new ActivityCardVM(createCardConfig('deleted'));
      const copied = vm.copyContent();

      expect(copied).toContain('src/deprecated1.ts');
    });

    it('test_copy_completed: copies summary and accomplishments', () => {
      const vm = new ActivityCardVM(createCardConfig('completed'));
      const copied = vm.copyContent();

      expect(copied).toContain('Task completed successfully');
      expect(copied).toContain('Accomplishments');
      expect(copied).toContain('- Implemented feature X');
    });

    it('test_copy_user: copies user message', () => {
      const content = createUserContent({ message: 'Please help me' });
      const vm = new ActivityCardVM(createCardConfig('user', content));
      const copied = vm.copyContent();

      expect(copied).toBe('Please help me');
    });
  });

  // ===========================================================================
  // Content Accessors Tests
  // ===========================================================================

  describe('Content Accessors', () => {
    it('test_thought_content_accessor: returns thought content', () => {
      const content = createThoughtContent('Test');
      const vm = new ActivityCardVM(createCardConfig('thought', content));

      expect(vm.thoughtContent).toEqual(content);
      expect(vm.ranContent).toBeNull();
    });

    it('test_ran_content_accessor: returns ran content', () => {
      const content = createRanContent();
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.ranContent).toEqual(content);
      expect(vm.thoughtContent).toBeNull();
    });

    it('test_edited_content_accessor: returns edited content', () => {
      const content = createEditedContent();
      const vm = new ActivityCardVM(createCardConfig('edited', content));

      expect(vm.editedContent).toEqual(content);
    });

    it('test_read_content_accessor: returns read content', () => {
      const content = createReadContent();
      const vm = new ActivityCardVM(createCardConfig('read', content));

      expect(vm.readContent).toEqual(content);
    });

    it('test_deleted_content_accessor: returns deleted content', () => {
      const content = createDeletedContent();
      const vm = new ActivityCardVM(createCardConfig('deleted', content));

      expect(vm.deletedContent).toEqual(content);
    });

    it('test_completed_content_accessor: returns completed content', () => {
      const content = createCompletedContent();
      const vm = new ActivityCardVM(createCardConfig('completed', content));

      expect(vm.completedContent).toEqual(content);
    });

    it('test_user_content_accessor: returns user content', () => {
      const content = createUserContent();
      const vm = new ActivityCardVM(createCardConfig('user', content));

      expect(vm.userContent).toEqual(content);
    });

    it('test_wrong_type_accessor_returns_null: returns null for wrong type', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));

      expect(vm.ranContent).toBeNull();
      expect(vm.editedContent).toBeNull();
      expect(vm.readContent).toBeNull();
      expect(vm.deletedContent).toBeNull();
      expect(vm.completedContent).toBeNull();
      expect(vm.userContent).toBeNull();
      expect(vm.planContent).toBeNull();
    });

    it('test_plan_content_accessor: returns plan content', () => {
      const content = createPlanContent();
      const vm = new ActivityCardVM(createCardConfig('plan', content));

      expect(vm.planContent).toEqual(content);
      expect(vm.thoughtContent).toBeNull();
      expect(vm.ranContent).toBeNull();
    });
  });

  // ===========================================================================
  // Computed Properties Tests
  // ===========================================================================

  describe('Computed Properties', () => {
    it('test_total_additions: calculates total additions', () => {
      const content = createEditedContent(3);
      const vm = new ActivityCardVM(createCardConfig('edited', content));

      // 10 + 20 + 30 = 60
      expect(vm.totalAdditions).toBe(60);
    });

    it('test_total_additions_non_edited: returns 0 for non-edited', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.totalAdditions).toBe(0);
    });

    it('test_total_deletions: calculates total deletions', () => {
      const content = createEditedContent(3);
      const vm = new ActivityCardVM(createCardConfig('edited', content));

      // 5 + 10 + 15 = 30
      expect(vm.totalDeletions).toBe(30);
    });

    it('test_total_deletions_non_edited: returns 0 for non-edited', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.totalDeletions).toBe(0);
    });

    it('test_file_count_edited: counts edited files', () => {
      const content = createEditedContent(5);
      const vm = new ActivityCardVM(createCardConfig('edited', content));

      expect(vm.fileCount).toBe(5);
    });

    it('test_file_count_read: counts read files', () => {
      const content = createReadContent(3);
      const vm = new ActivityCardVM(createCardConfig('read', content));

      expect(vm.fileCount).toBe(3);
    });

    it('test_file_count_deleted: counts deleted files', () => {
      const content = createDeletedContent(4);
      const vm = new ActivityCardVM(createCardConfig('deleted', content));

      expect(vm.fileCount).toBe(4);
    });

    it('test_file_count_non_file_type: returns 0 for non-file types', () => {
      const thoughtVm = new ActivityCardVM(createCardConfig('thought'));
      expect(thoughtVm.fileCount).toBe(0);

      const ranVm = new ActivityCardVM(createCardConfig('ran'));
      expect(ranVm.fileCount).toBe(0);

      const userVm = new ActivityCardVM(createCardConfig('user'));
      expect(userVm.fileCount).toBe(0);
    });

    it('test_command_accessor: returns command for ran cards', () => {
      const content = createRanContent({ command: 'npm install' });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.command).toBe('npm install');
    });

    it('test_command_null_for_non_ran: returns null for non-ran', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.command).toBeNull();
    });

    it('test_duration_accessor: returns duration for ran cards', () => {
      const content = createRanContent({ duration: 12345 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.duration).toBe(12345);
    });

    it('test_duration_null_for_non_ran: returns null for non-ran', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.duration).toBeNull();
    });

    it('test_accomplishment_count: counts accomplishments', () => {
      const content = createCompletedContent({
        accomplishments: ['A', 'B', 'C', 'D'],
      });
      const vm = new ActivityCardVM(createCardConfig('completed', content));

      expect(vm.accomplishmentCount).toBe(4);
    });

    it('test_accomplishment_count_non_completed: returns 0 for non-completed', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.accomplishmentCount).toBe(0);
    });

    it('test_is_message_confirmed_true: returns true when confirmed', () => {
      const content = createUserContent({ isConfirmed: true });
      const vm = new ActivityCardVM(createCardConfig('user', content));

      expect(vm.isMessageConfirmed).toBe(true);
    });

    it('test_is_message_confirmed_false: returns false when not confirmed', () => {
      const content = createUserContent({ isConfirmed: false });
      const vm = new ActivityCardVM(createCardConfig('user', content));

      expect(vm.isMessageConfirmed).toBe(false);
    });

    it('test_is_message_confirmed_non_user: returns false for non-user', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.isMessageConfirmed).toBe(false);
    });
  });

  // ===========================================================================
  // Summary Tests
  // ===========================================================================

  describe('Summary', () => {
    it('test_summary_thought: returns thinking message', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.summary).toBe('Thinking...');
    });

    it('test_summary_ran: returns command', () => {
      const content = createRanContent({ command: 'npm test' });
      const vm = new ActivityCardVM(createCardConfig('ran', content));
      expect(vm.summary).toBe('npm test');
    });

    it('test_summary_edited_singular: returns singular for 1 file', () => {
      const content = createEditedContent(1);
      const vm = new ActivityCardVM(createCardConfig('edited', content));
      expect(vm.summary).toBe('Edited 1 file');
    });

    it('test_summary_edited_plural: returns plural for multiple files', () => {
      const content = createEditedContent(3);
      const vm = new ActivityCardVM(createCardConfig('edited', content));
      expect(vm.summary).toBe('Edited 3 files');
    });

    it('test_summary_read_singular: returns singular for 1 file', () => {
      const content = createReadContent(1);
      const vm = new ActivityCardVM(createCardConfig('read', content));
      expect(vm.summary).toBe('Read 1 file');
    });

    it('test_summary_read_plural: returns plural for multiple files', () => {
      const content = createReadContent(5);
      const vm = new ActivityCardVM(createCardConfig('read', content));
      expect(vm.summary).toBe('Read 5 files');
    });

    it('test_summary_deleted_singular: returns singular for 1 file', () => {
      const content = createDeletedContent(1);
      const vm = new ActivityCardVM(createCardConfig('deleted', content));
      expect(vm.summary).toBe('Deleted 1 file');
    });

    it('test_summary_deleted_plural: returns plural for multiple files', () => {
      const content = createDeletedContent(2);
      const vm = new ActivityCardVM(createCardConfig('deleted', content));
      expect(vm.summary).toBe('Deleted 2 files');
    });

    it('test_summary_completed: returns completion summary', () => {
      const content = createCompletedContent({ summary: 'All done!' });
      const vm = new ActivityCardVM(createCardConfig('completed', content));
      expect(vm.summary).toBe('All done!');
    });

    it('test_summary_user: returns user message indicator', () => {
      const vm = new ActivityCardVM(createCardConfig('user'));
      expect(vm.summary).toBe('User message');
    });
  });

  // ===========================================================================
  // Edge Cases Tests
  // ===========================================================================

  describe('Edge Cases', () => {
    it('test_empty_thought_text: handles empty thought text', () => {
      const content = createThoughtContent('');
      const vm = new ActivityCardVM(createCardConfig('thought', content));

      expect(vm.copyContent()).toBe('');
    });

    it('test_empty_command: handles empty command', () => {
      const content = createRanContent({ command: '' });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.command).toBe('');
      expect(vm.copyContent()).toContain('$ ');
    });

    it('test_empty_files_edited: handles no edited files', () => {
      const content: EditedContent = { files: [] };
      const vm = new ActivityCardVM(createCardConfig('edited', content));

      expect(vm.fileCount).toBe(0);
      expect(vm.totalAdditions).toBe(0);
      expect(vm.totalDeletions).toBe(0);
      expect(vm.summary).toBe('Edited 0 files');
    });

    it('test_empty_files_read: handles no read files', () => {
      const content: ReadContent = { files: [] };
      const vm = new ActivityCardVM(createCardConfig('read', content));

      expect(vm.fileCount).toBe(0);
      expect(vm.summary).toBe('Read 0 files');
    });

    it('test_empty_files_deleted: handles no deleted files', () => {
      const content: DeletedContent = { files: [] };
      const vm = new ActivityCardVM(createCardConfig('deleted', content));

      expect(vm.fileCount).toBe(0);
      expect(vm.summary).toBe('Deleted 0 files');
    });

    it('test_empty_accomplishments: handles no accomplishments', () => {
      const content = createCompletedContent({ accomplishments: [] });
      const vm = new ActivityCardVM(createCardConfig('completed', content));

      expect(vm.accomplishmentCount).toBe(0);
    });

    it('test_long_command: handles very long command', () => {
      const longCommand = 'npm ' + 'x'.repeat(10000);
      const content = createRanContent({ command: longCommand });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.command).toBe(longCommand);
      expect(vm.summary).toBe(longCommand);
    });

    it('test_multiline_thought: handles multiline thought text', () => {
      const content = createThoughtContent('Line 1\nLine 2\nLine 3');
      const vm = new ActivityCardVM(createCardConfig('thought', content));

      expect(vm.copyContent()).toBe('Line 1\nLine 2\nLine 3');
    });

    it('test_special_characters_in_content: handles special characters', () => {
      const content = createThoughtContent('Test <script>alert("xss")</script>');
      const vm = new ActivityCardVM(createCardConfig('thought', content));

      expect(vm.copyContent()).toContain('<script>');
    });

    it('test_unicode_content: handles unicode content', () => {
      const content = createThoughtContent('Hello');
      const vm = new ActivityCardVM(createCardConfig('thought', content));

      expect(vm.copyContent()).toBe('Hello');
    });

    it('test_all_states_combined: handles all states at once', () => {
      const vm = new ActivityCardVM(
        createCardConfig('ran', createRanContent(), {
          isExpanded: true,
          isHero: true,
          isDimmed: true,
        }),
      );

      expect(vm.isExpanded).toBe(true);
      expect(vm.isHero).toBe(true);
      expect(vm.isDimmed).toBe(true);
      expect(vm.exitStatus).toBe('success');
      expect(vm.hasOutputSize).toBe(true);
    });

    it('test_state_transitions_sequence: handles multiple state transitions', () => {
      const vm = new ActivityCardVM(createCardConfig('ran', createRanContent()));

      // Initial state
      expect(vm.isExpanded).toBe(false);
      expect(vm.isHero).toBe(false);
      expect(vm.isDimmed).toBe(false);
      expect(vm.elapsedTime).toBeNull();

      // Expand
      vm.expand();
      expect(vm.isExpanded).toBe(true);

      // Set as hero
      vm.setHero(true);
      expect(vm.isHero).toBe(true);

      // Start tracking elapsed
      vm.updateElapsed(1000);
      expect(vm.elapsedTime).toBe(1000);

      // Update elapsed
      vm.updateElapsed(2000);
      expect(vm.elapsedTime).toBe(2000);

      // Complete - no longer hero
      vm.setHero(false);
      vm.clearElapsed();
      expect(vm.isHero).toBe(false);
      expect(vm.elapsedTime).toBeNull();

      // Dim (after fork)
      vm.setDimmed(true);
      expect(vm.isDimmed).toBe(true);

      // Collapse
      vm.collapse();
      expect(vm.isExpanded).toBe(false);
    });

    it('test_zero_values: handles zero values correctly', () => {
      const content = createRanContent({
        exitCode: 0,
        duration: 0,
        output: '',
      });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.exitCode).toBe(0);
      expect(vm.exitStatus).toBe('success');
      expect(vm.duration).toBe(0);
    });

    it('test_negative_duration: handles negative duration', () => {
      const content = createRanContent({ duration: -1000 });
      const vm = new ActivityCardVM(createCardConfig('ran', content));

      expect(vm.duration).toBe(-1000);
    });

    it('test_large_file_counts: handles large file counts', () => {
      const content: EditedContent = {
        files: Array.from({ length: 1000 }, (_, i) => ({
          path: `file${i}.ts`,
          additions: 1,
          deletions: 0,
        })),
      };
      const vm = new ActivityCardVM(createCardConfig('edited', content));

      expect(vm.fileCount).toBe(1000);
      expect(vm.totalAdditions).toBe(1000);
      expect(vm.summary).toBe('Edited 1000 files');
    });
  });

  // ===========================================================================
  // Integration Tests
  // ===========================================================================

  describe('Integration Tests', () => {
    it('test_typical_ran_card_workflow: simulates typical ran card lifecycle', () => {
      // Card created when command starts
      const vm = new ActivityCardVM(
        createCardConfig(
          'ran',
          createRanContent({
            command: 'npm test',
            output: '',
            exitCode: 0,
            duration: 0,
          }),
          { isHero: true },
        ),
      );

      // Card is hero and starts tracking time
      expect(vm.isHero).toBe(true);
      vm.updateElapsed(0);

      // Time passes
      vm.updateElapsed(1000);
      vm.updateElapsed(2000);
      vm.updateElapsed(3000);
      expect(vm.elapsedTime).toBe(3000);

      // Command completes
      vm.setHero(false);
      vm.clearElapsed();
      expect(vm.isHero).toBe(false);
      expect(vm.elapsedTime).toBeNull();

      // User can expand to see details
      vm.expand();
      expect(vm.isExpanded).toBe(true);

      // User copies content
      const copied = vm.copyContent();
      expect(copied).toContain('npm test');
    });

    it('test_forking_workflow: simulates forking behavior', () => {
      // Create several cards
      const cards = [
        new ActivityCardVM(createCardConfig('thought', undefined, { id: 'card-1' })),
        new ActivityCardVM(createCardConfig('ran', undefined, { id: 'card-2' })),
        new ActivityCardVM(createCardConfig('edited', undefined, { id: 'card-3' })),
      ];

      // All start not dimmed
      expect(cards.every(c => !c.isDimmed)).toBe(true);

      // Fork at card-1: cards after fork point get dimmed
      cards[1]!.setDimmed(true);
      cards[2]!.setDimmed(true);

      expect(cards[0]!.isDimmed).toBe(false);
      expect(cards[1]!.isDimmed).toBe(true);
      expect(cards[2]!.isDimmed).toBe(true);

      // Clear fork: all cards undimmed
      cards.forEach(c => c.setDimmed(false));
      expect(cards.every(c => !c.isDimmed)).toBe(true);
    });

    it('test_card_type_specific_behavior: each type has appropriate properties', () => {
      const types: ActivityCardType[] = [
        'thought',
        'ran',
        'edited',
        'read',
        'deleted',
        'completed',
        'user',
        'plan',
      ];

      for (const type of types) {
        const vm = new ActivityCardVM(createCardConfig(type));

        // All cards should have basic properties
        expect(vm.id).toBeDefined();
        expect(vm.cardType).toBe(type);
        expect(vm.timestamp).toBeInstanceOf(Date);
        expect(vm.content).toBeDefined();

        // All cards should support state management
        expect(typeof vm.isExpanded).toBe('boolean');
        expect(typeof vm.isHero).toBe('boolean');
        expect(typeof vm.isDimmed).toBe('boolean');

        // copyContent should always return a string
        expect(typeof vm.copyContent()).toBe('string');

        // summary should always return a string
        expect(typeof vm.summary).toBe('string');
      }
    });

    it('test_parallel_hero_cards: multiple cards can track elapsed independently', () => {
      const vm1 = new ActivityCardVM(createCardConfig('ran', undefined, { isHero: true }));
      const vm2 = new ActivityCardVM(createCardConfig('ran', undefined, { isHero: true }));

      vm1.updateElapsed(1000);
      vm2.updateElapsed(2000);

      expect(vm1.elapsedTime).toBe(1000);
      expect(vm2.elapsedTime).toBe(2000);

      vm1.updateElapsed(1500);
      expect(vm1.elapsedTime).toBe(1500);
      expect(vm2.elapsedTime).toBe(2000); // Unchanged
    });
  });

  // ===========================================================================
  // Boundary Tests
  // ===========================================================================

  describe('Boundary Tests', () => {
    it('test_max_safe_integer_elapsed: handles max safe integer for elapsed', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.updateElapsed(Number.MAX_SAFE_INTEGER);
      expect(vm.elapsedTime).toBe(Number.MAX_SAFE_INTEGER);
    });

    it('test_negative_elapsed: handles negative elapsed time', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.updateElapsed(-1000);
      expect(vm.elapsedTime).toBe(-1000);
    });

    it('test_infinity_values: handles Infinity values', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.updateElapsed(Infinity);
      expect(vm.elapsedTime).toBe(Infinity);
    });

    it('test_nan_elapsed: handles NaN elapsed time', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      vm.updateElapsed(NaN);
      expect(vm.elapsedTime).toBe(NaN);
    });

    it('test_empty_string_id: handles empty string ID', () => {
      const vm = new ActivityCardVM(createCardConfig('thought', undefined, { id: '' }));
      expect(vm.id).toBe('');
    });

    it('test_very_old_timestamp: handles very old timestamps', () => {
      const oldDate = new Date('1970-01-01T00:00:00Z');
      const vm = new ActivityCardVM(createCardConfig('thought', undefined, { timestamp: oldDate }));
      expect(vm.timestamp).toEqual(oldDate);
    });

    it('test_future_timestamp: handles future timestamps', () => {
      const futureDate = new Date('2099-12-31T23:59:59Z');
      const vm = new ActivityCardVM(
        createCardConfig('thought', undefined, { timestamp: futureDate }),
      );
      expect(vm.timestamp).toEqual(futureDate);
    });
  });

  // ===========================================================================
  // Error Resilience Tests
  // ===========================================================================

  describe('Error Resilience', () => {
    it('test_content_type_mismatch_safety: type guards prevent wrong content access', () => {
      // Even if we somehow create a card with mismatched type and content,
      // the type guards should prevent accessing wrong properties
      const vm = new ActivityCardVM(createCardConfig('thought', createThoughtContent('test')));

      // These should all be null due to type guards
      expect(vm.ranContent).toBeNull();
      expect(vm.editedContent).toBeNull();
      expect(vm.readContent).toBeNull();
      expect(vm.deletedContent).toBeNull();
      expect(vm.completedContent).toBeNull();
      expect(vm.userContent).toBeNull();
    });

    it('test_rapid_state_changes: handles rapid state changes', () => {
      const vm = new ActivityCardVM(createCardConfig('ran'));

      // Rapidly toggle states
      for (let i = 0; i < 100; i++) {
        vm.toggleExpanded();
        vm.setHero(i % 2 === 0);
        vm.setDimmed(i % 3 === 0);
        vm.updateElapsed(i * 100);
      }

      // Final state should be consistent
      expect(typeof vm.isExpanded).toBe('boolean');
      expect(typeof vm.isHero).toBe('boolean');
      expect(typeof vm.isDimmed).toBe('boolean');
      expect(vm.elapsedTime).toBe(9900);
    });
  });

  // ===========================================================================
  // M0 Canonical Terminology Tests (ExecutionKind)
  // ===========================================================================

  describe('Execution Kind (M0 Canonical Terminology)', () => {
    /**
     * These tests verify the M0 ViewModel Foundation requirement to use
     * canonical terminology from specs/Glossary.md for classifying
     * activity card executions.
     *
     * ExecutionKind mirrors ToolKind in state/activity-rows.ts for consistent
     * terminology across ActivityRow (compact) and ActivityCardVM (full) views.
     */

    it('test_execution_kind_undefined_by_default: executionKind is undefined when not set', () => {
      const vm = new ActivityCardVM(createCardConfig('thought'));
      expect(vm.executionKind).toBeUndefined();
      expect(vm.isToolInvocation).toBe(false);
      expect(vm.isShellExecution).toBe(false);
      expect(vm.isProcessExecution).toBe(false);
    });

    it('test_execution_kind_tool_invocation: thought card with ToolInvocation', () => {
      const vm = new ActivityCardVM(
        createCardConfig('thought', undefined, { executionKind: 'ToolInvocation' }),
      );

      expect(vm.executionKind).toBe('ToolInvocation');
      expect(vm.isToolInvocation).toBe(true);
      expect(vm.isShellExecution).toBe(false);
      expect(vm.isProcessExecution).toBe(false);
    });

    it('test_execution_kind_shell_execution: ran card with ShellExecution', () => {
      const vm = new ActivityCardVM(
        createCardConfig('ran', undefined, { executionKind: 'ShellExecution' }),
      );

      expect(vm.executionKind).toBe('ShellExecution');
      expect(vm.isToolInvocation).toBe(false);
      expect(vm.isShellExecution).toBe(true);
      expect(vm.isProcessExecution).toBe(false);
    });

    it('test_execution_kind_process_execution: ran card with ProcessExecution', () => {
      const vm = new ActivityCardVM(
        createCardConfig('ran', undefined, { executionKind: 'ProcessExecution' }),
      );

      expect(vm.executionKind).toBe('ProcessExecution');
      expect(vm.isToolInvocation).toBe(false);
      expect(vm.isShellExecution).toBe(false);
      expect(vm.isProcessExecution).toBe(true);
    });

    it('test_execution_kind_edited_tool_invocation: edited card as ToolInvocation', () => {
      // File edit operations are typically LLM ToolInvocations
      const vm = new ActivityCardVM(
        createCardConfig('edited', undefined, { executionKind: 'ToolInvocation' }),
      );

      expect(vm.executionKind).toBe('ToolInvocation');
      expect(vm.isToolInvocation).toBe(true);
    });

    it('test_execution_kind_read_tool_invocation: read card as ToolInvocation', () => {
      // File read operations are typically LLM ToolInvocations
      const vm = new ActivityCardVM(
        createCardConfig('read', undefined, { executionKind: 'ToolInvocation' }),
      );

      expect(vm.executionKind).toBe('ToolInvocation');
      expect(vm.isToolInvocation).toBe(true);
    });

    it('test_execution_kind_user_card_undefined: user cards have no execution kind', () => {
      // User messages are not executions, so executionKind is undefined
      const vm = new ActivityCardVM(createCardConfig('user'));
      expect(vm.executionKind).toBeUndefined();
    });

    it('test_execution_kind_completed_card_undefined: completed cards have no execution kind', () => {
      // Task completion is not an execution, so executionKind is undefined
      const vm = new ActivityCardVM(createCardConfig('completed'));
      expect(vm.executionKind).toBeUndefined();
    });

    it('test_execution_kind_all_types_valid: all ExecutionKind values work', () => {
      const kinds: ExecutionKind[] = ['ToolInvocation', 'ShellExecution', 'ProcessExecution'];

      for (const kind of kinds) {
        const vm = new ActivityCardVM(createCardConfig('ran', undefined, { executionKind: kind }));
        expect(vm.executionKind).toBe(kind);
      }
    });

    it('test_execution_kind_readonly: executionKind is read-only', () => {
      const vm = new ActivityCardVM(
        createCardConfig('ran', undefined, { executionKind: 'ShellExecution' }),
      );

      // executionKind should be readonly - no setter method exists
      expect(vm.executionKind).toBe('ShellExecution');
      // TypeScript would prevent direct assignment to private field
    });

    it('test_execution_kind_preserves_with_other_config: executionKind works with other options', () => {
      const vm = new ActivityCardVM(
        createCardConfig('ran', createRanContent({ command: 'npm test' }), {
          executionKind: 'ShellExecution',
          isExpanded: true,
          isHero: true,
          isDimmed: false,
        }),
      );

      expect(vm.executionKind).toBe('ShellExecution');
      expect(vm.isExpanded).toBe(true);
      expect(vm.isHero).toBe(true);
      expect(vm.isDimmed).toBe(false);
      expect(vm.command).toBe('npm test');
    });
  });
});
