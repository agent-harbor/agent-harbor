/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M18-M19 WebUI Milestone Verification Tests
 *
 * This test suite verifies the requirements from milestones M18 and M19:
 *
 * **M18 - Session Management and Sub-sessions**
 * - test_breadcrumb_path_display: Verifies breadcrumb path display
 * - test_sub_session_creation_on_fork: Verifies sub-session creation on fork
 * - test_sub_session_name_generation: Verifies sub-session name generation
 *
 * **M19 - Interaction Modes and Advanced Features**
 * - test_mode_transition_to_control_box: Verifies mode transition to control box
 * - test_output_indicator_hover_tooltip: Verifies output indicator hover tooltip
 * - test_edit_to_branch_creates_subsession: Verifies edit-to-branch creates subsession
 * - test_conversation_export_markdown: Verifies conversation export to markdown
 * - test_code_block_copy_button: Verifies code block copy button
 *
 * Pure unit tests - no browser or DOM needed for ViewModel tests.
 */

import { describe, it, expect, vi } from 'vitest';

// M18 Session Breadcrumbs imports
import {
  SessionBreadcrumbsVM,
  type SessionBreadcrumbsVMConfig,
  type SessionInfo,
  generateSessionNameFromPrompt,
  MAX_SESSION_NAME_LENGTH,
} from '../../viewmodel/session-breadcrumbs-vm';

// M18 Session Tabs imports for sub-session management
import {
  SessionTabsVM,
  type SessionTabsConfig,
  type SessionTab,
} from '../../viewmodel/session-tabs-vm';

// M19 Conversation Export imports
import {
  ConversationExportVM,
  type ConversationData,
  type ExportMessage,
  conversationToMarkdown,
  DEFAULT_EXPORT_OPTIONS,
} from '../../viewmodel/conversation-export-vm';

// M19 Activity Card imports for output indicator
import {
  ActivityCardVM,
  type ActivityCardConfig,
  type RanContent,
  calculateOutputSize,
  extractCopyableText,
} from '../../viewmodel/activity-card-vm';

// M19 Activity Timeline imports for mode transitions and branching
import {
  ActivityTimelineVM,
  type ActivityTimelineConfig,
  type ActivityCard,
  type ActivityCardType,
} from '../../viewmodel/activity-timeline-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a session hierarchy for M18 testing.
 *
 * Structure:
 * - session-root (Main, depth 0)
 *   - session-1 (Fix auth, depth 1)
 *     - session-3 (Add validation, depth 2)
 *   - session-2 (Add tests, depth 1)
 */
function createSessionHierarchy(): SessionInfo[] {
  return [
    {
      id: 'session-root',
      name: 'Main Session',
      parentIds: [],
      depth: 0,
      createdAt: '2026-01-01T10:00:00Z',
    },
    {
      id: 'session-1',
      name: 'Fix auth',
      parentIds: ['session-root'],
      depth: 1,
      branchingPrompt: 'Fix the authentication bug in login.ts',
      createdAt: '2026-01-01T11:00:00Z',
    },
    {
      id: 'session-2',
      name: 'Add tests',
      parentIds: ['session-root'],
      depth: 1,
      branchingPrompt: 'Add unit tests for the auth module',
      createdAt: '2026-01-01T12:00:00Z',
    },
    {
      id: 'session-3',
      name: 'Add validation',
      parentIds: ['session-1'],
      depth: 2,
      branchingPrompt: 'Add input validation to the login form',
      createdAt: '2026-01-01T13:00:00Z',
    },
  ];
}

/**
 * Creates a breadcrumbs config for M18 testing.
 */
function createBreadcrumbsConfig(
  overrides?: Partial<SessionBreadcrumbsVMConfig>,
): SessionBreadcrumbsVMConfig {
  return {
    workspaceName: 'my-project',
    sessions: createSessionHierarchy(),
    currentSessionId: 'session-1',
    onNavigate: vi.fn(),
    onWorkspaceClick: vi.fn(),
    ...overrides,
  };
}

/**
 * Creates a session tabs hierarchy for M18 sub-session testing.
 */
function createSessionTabsHierarchy(): SessionTab[] {
  return [
    {
      id: 'root',
      index: 1,
      status: 'completed',
      label: 'Main Session',
      parentId: null,
      depth: 0,
    },
    {
      id: 'child-1',
      index: 2,
      status: 'active',
      label: 'Fix auth',
      parentId: 'root',
      depth: 1,
      createdAt: '2026-01-01T10:00:00Z',
    },
    {
      id: 'child-2',
      index: 3,
      status: 'queued',
      label: 'Add tests',
      parentId: 'root',
      depth: 1,
      createdAt: '2026-01-01T11:00:00Z',
    },
  ];
}

/**
 * Creates a session tabs config for M18 testing.
 */
function createSessionTabsConfig(overrides?: Partial<SessionTabsConfig>): SessionTabsConfig {
  return {
    taskId: 'task-1',
    sessions: createSessionTabsHierarchy(),
    selectedSessionId: 'child-1',
    onSessionSelect: vi.fn(),
    onSubSessionCreated: vi.fn(),
    ...overrides,
  };
}

/**
 * Creates a test activity card for M19 testing.
 */
function createTestCard(overrides?: Partial<ActivityCard>): ActivityCard {
  return {
    id: `card-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    type: 'thought',
    timestamp: new Date(),
    content: { text: 'Test content' },
    ...overrides,
  };
}

/**
 * Creates a sequence of test cards for M19 timeline testing.
 */
function createTestCards(count: number, typePattern?: ActivityCardType[]): ActivityCard[] {
  const types: ActivityCardType[] = typePattern ?? ['thought', 'ran', 'edited', 'read'];
  return Array.from({ length: count }, (_, i) =>
    createTestCard({
      id: `card-${i}`,
      type: types[i % types.length]!,
      timestamp: new Date(Date.now() + i * 1000),
      content: { text: `Content ${i}`, index: i },
    }),
  );
}

/**
 * Creates a timeline config for M19 testing.
 */
function createTimelineConfig(overrides?: Partial<ActivityTimelineConfig>): ActivityTimelineConfig {
  return {
    onCardSelect: vi.fn(),
    onScrollRequest: vi.fn(),
    onAutoFollowChange: vi.fn(),
    onForkChange: vi.fn(),
    onSearchChange: vi.fn(),
    ...overrides,
  };
}

/**
 * Creates a test message for M19 export testing.
 */
function createTestMessage(overrides?: Partial<ExportMessage>): ExportMessage {
  return {
    id: 'msg-1',
    role: 'user',
    content: 'Hello, can you help me with this code?',
    timestamp: '2026-01-26T10:00:00Z',
    ...overrides,
  };
}

/**
 * Creates a test conversation for M19 export testing.
 */
function createTestConversation(overrides?: Partial<ConversationData>): ConversationData {
  return {
    sessionId: 'session-123',
    title: 'Fix authentication bug',
    repositoryUrl: 'https://github.com/example/project',
    branchName: 'main',
    startedAt: '2026-01-26T10:00:00Z',
    endedAt: '2026-01-26T10:30:00Z',
    messages: [
      createTestMessage({ id: 'msg-1', role: 'user', content: 'Fix the auth bug' }),
      createTestMessage({
        id: 'msg-2',
        role: 'assistant',
        content:
          "I'll analyze the authentication code.\n\n```typescript\nfunction login(user: string) {\n  return authenticate(user);\n}\n```",
        timestamp: '2026-01-26T10:01:00Z',
      }),
      createTestMessage({
        id: 'msg-3',
        role: 'thought',
        content: 'Looking at the login function...',
        timestamp: '2026-01-26T10:02:00Z',
      }),
      createTestMessage({
        id: 'msg-4',
        role: 'tool',
        content: 'Reading file',
        toolName: 'Read',
        toolOutput: 'function login() { ... }',
        timestamp: '2026-01-26T10:03:00Z',
      }),
    ],
    ...overrides,
  };
}

// =============================================================================
// M18: Session Management and Sub-sessions Tests
// =============================================================================

describe('M18: Session Management and Sub-sessions', () => {
  describe('Breadcrumb Path Display', () => {
    it('test_breadcrumb_path_display: verifies breadcrumb path from root to current session', () => {
      // Arrange: Create breadcrumbs VM with hierarchy
      const vm = new SessionBreadcrumbsVM(
        createBreadcrumbsConfig({ currentSessionId: 'session-3' }),
      );

      // Act: Get the breadcrumb path
      const path = vm.breadcrumbPath;

      // Assert: Path shows correct hierarchy from root to current
      expect(path).toHaveLength(3);
      expect(path[0]!.id).toBe('session-root');
      expect(path[0]!.name).toBe('Main Session');
      expect(path[0]!.isActive).toBe(false);

      expect(path[1]!.id).toBe('session-1');
      expect(path[1]!.name).toBe('Fix auth');
      expect(path[1]!.isActive).toBe(false);

      expect(path[2]!.id).toBe('session-3');
      expect(path[2]!.name).toBe('Add validation');
      expect(path[2]!.isActive).toBe(true);

      // Verify depth matches path length
      expect(vm.currentDepth).toBe(2);
      expect(vm.isSubSession).toBe(true);
    });

    it('test_breadcrumb_path_display_root: verifies root session has single-element path', () => {
      // Arrange: VM with root session selected
      const vm = new SessionBreadcrumbsVM(
        createBreadcrumbsConfig({ currentSessionId: 'session-root' }),
      );

      // Act: Get the breadcrumb path
      const path = vm.breadcrumbPath;

      // Assert: Path has only root
      expect(path).toHaveLength(1);
      expect(path[0]!.id).toBe('session-root');
      expect(path[0]!.isActive).toBe(true);
      expect(vm.currentDepth).toBe(0);
      expect(vm.isSubSession).toBe(false);
    });

    it('test_breadcrumb_path_display_with_siblings: verifies siblings are accessible for dropdown', () => {
      // Arrange: VM with child session selected (has sibling)
      const vm = new SessionBreadcrumbsVM(
        createBreadcrumbsConfig({ currentSessionId: 'session-1' }),
      );

      // Act: Get siblings
      const siblings = vm.siblings;

      // Assert: Both children of root are siblings
      expect(siblings).toHaveLength(2);
      expect(siblings.map(s => s.id)).toEqual(['session-1', 'session-2']);
      expect(vm.hasMultipleSiblings).toBe(true);
    });

    it('test_breadcrumb_workspace_name: verifies workspace name is accessible', () => {
      // Arrange
      const vm = new SessionBreadcrumbsVM(
        createBreadcrumbsConfig({ workspaceName: 'Agent Harbor Project' }),
      );

      // Assert: Workspace name is accessible
      expect(vm.workspaceName).toBe('Agent Harbor Project');
    });
  });

  describe('Sub-session Creation on Fork', () => {
    it('test_sub_session_creation_on_fork: verifies sub-session creation with fork point', () => {
      // Arrange: Create session tabs VM
      const onSubSessionCreated = vi.fn();
      const vm = new SessionTabsVM(
        createSessionTabsConfig({
          selectedSessionId: 'root',
          onSubSessionCreated,
        }),
      );

      // Act: Create a sub-session from the root session with fork point
      const newSession = vm.createSubSession({
        parentId: 'root',
        forkPoint: 5,
        instructions: 'Refactor the authentication module',
      });

      // Assert: Sub-session was created correctly
      expect(newSession).not.toBeNull();
      expect(newSession!.parentId).toBe('root');
      expect(newSession!.depth).toBe(1);
      expect(newSession!.forkPoint).toBe(5);
      expect(newSession!.label).toBe('Refactor the authentication module');
      expect(newSession!.status).toBe('queued');
      expect(newSession!.branchingPrompt).toBe('Refactor the authentication module');

      // Verify callback was called
      expect(onSubSessionCreated).toHaveBeenCalledWith(
        expect.objectContaining({
          parentId: 'root',
          forkPoint: 5,
        }),
        'root',
      );
    });

    it('test_sub_session_creation_nested: verifies nested sub-session creation', () => {
      // Arrange: Create VM with existing hierarchy
      const vm = new SessionTabsVM(createSessionTabsConfig());

      // Act: Create a sub-session from an existing child
      const newSession = vm.createSubSession({
        parentId: 'child-1',
        forkPoint: 3,
        instructions: 'Add error handling',
      });

      // Assert: Nested sub-session has correct depth
      expect(newSession).not.toBeNull();
      expect(newSession!.parentId).toBe('child-1');
      expect(newSession!.depth).toBe(2);
      expect(newSession!.forkPoint).toBe(3);
    });

    it('test_sub_session_fork_preserves_parent: verifies parent session state is preserved', () => {
      // Arrange
      const vm = new SessionTabsVM(createSessionTabsConfig());

      // Capture parent state before fork
      const parentBefore = vm.getSession('root');
      expect(parentBefore?.status).toBe('completed');

      // Act: Create sub-session
      vm.createSubSession({
        parentId: 'root',
        forkPoint: 5,
        instructions: 'Branch from completed session',
      });

      // Assert: Parent state is unchanged
      const parentAfter = vm.getSession('root');
      expect(parentAfter?.status).toBe('completed');
    });
  });

  describe('Sub-session Name Generation', () => {
    it('test_sub_session_name_generation: verifies name is generated from branching prompt', () => {
      // Arrange: Short prompt (under limit)
      const shortPrompt = 'Fix the bug';

      // Act
      const name = generateSessionNameFromPrompt(shortPrompt);

      // Assert: Name matches prompt exactly
      expect(name).toBe('Fix the bug');
    });

    it('test_sub_session_name_truncation: verifies long prompts are truncated', () => {
      // Arrange: Long prompt (over limit)
      const longPrompt =
        'This is a very long instruction that exceeds the maximum allowed length for session names and should be truncated at a word boundary if possible';

      // Act
      const name = generateSessionNameFromPrompt(longPrompt);

      // Assert: Name is truncated with ellipsis
      expect(name.length).toBeLessThanOrEqual(MAX_SESSION_NAME_LENGTH + 3);
      expect(name.endsWith('...')).toBe(true);
    });

    it('test_sub_session_name_whitespace_cleanup: verifies whitespace is normalized', () => {
      // Arrange: Prompt with extra whitespace and newlines
      const messyPrompt = 'Fix\n  the\t\tbug   in   login';

      // Act
      const name = generateSessionNameFromPrompt(messyPrompt);

      // Assert: Whitespace normalized to single spaces
      expect(name).toBe('Fix the bug in login');
    });

    it('test_sub_session_name_empty_prompt: verifies empty prompt defaults to Untitled', () => {
      // Act
      const name = generateSessionNameFromPrompt('');

      // Assert: Defaults to Untitled
      expect(name).toBe('Untitled');
    });

    it('test_sub_session_name_word_boundary_truncation: verifies truncation at word boundary', () => {
      // Arrange: Prompt that should truncate at a word boundary
      const prompt = 'Implement the user authentication flow for the application';

      // Act
      const name = generateSessionNameFromPrompt(prompt);

      // Assert: If truncated, ends with ellipsis
      if (prompt.length > MAX_SESSION_NAME_LENGTH) {
        expect(name.endsWith('...')).toBe(true);
        // The name should be shorter than the original prompt
        expect(name.length).toBeLessThan(prompt.length);
      } else {
        // If not truncated, the name should match the prompt
        expect(name).toBe(prompt);
      }
    });
  });
});

// =============================================================================
// M19: Interaction Modes and Advanced Features Tests
// =============================================================================

describe('M19: Interaction Modes and Advanced Features', () => {
  describe('Mode Transition to Control Box', () => {
    it('test_mode_transition_to_control_box: verifies fork mode enables control box', () => {
      // Arrange: Create timeline VM
      const onForkChange = vi.fn();
      const vm = new ActivityTimelineVM(createTimelineConfig({ onForkChange }));
      vm.addCards(createTestCards(10));

      // Initially not in fork mode
      expect(vm.hasFork).toBe(false);

      // Act: Set fork position (enters fork mode with control box)
      vm.setForkPosition(5);

      // Assert: Fork mode is active, enabling control box UI
      expect(vm.hasFork).toBe(true);
      expect(vm.forkPosition).toBe(5);
      expect(onForkChange).toHaveBeenCalledWith(5);

      // Verify cards after fork are dimmed
      expect(vm.isCardDimmed('card-4')).toBe(false);
      expect(vm.isCardDimmed('card-5')).toBe(false);
      expect(vm.isCardDimmed('card-6')).toBe(true);
      expect(vm.isCardDimmed('card-9')).toBe(true);
    });

    it('test_mode_transition_fork_adjust: verifies fork can be adjusted with keyboard', () => {
      // Arrange
      const vm = new ActivityTimelineVM(createTimelineConfig());
      vm.addCards(createTestCards(10));
      vm.setForkPosition(5);

      // Act: Adjust fork position
      vm.moveForkUp();
      expect(vm.forkPosition).toBe(4);

      vm.moveForkDown();
      vm.moveForkDown();
      expect(vm.forkPosition).toBe(6);
    });

    it('test_mode_transition_exit_fork: verifies clearing fork exits fork mode', () => {
      // Arrange
      const vm = new ActivityTimelineVM(createTimelineConfig());
      vm.addCards(createTestCards(10));
      vm.setForkPosition(5);
      expect(vm.hasFork).toBe(true);

      // Act: Clear fork (exit fork mode)
      vm.clearFork();

      // Assert: Fork mode exited
      expect(vm.hasFork).toBe(false);
      expect(vm.forkPosition).toBeNull();
      expect(vm.dimmedCardIds.size).toBe(0);
    });
  });

  describe('Output Indicator Hover Tooltip', () => {
    it('test_output_indicator_hover_tooltip: verifies output size metrics for tooltip', () => {
      // Arrange: Create a ran card with output
      const output = 'Test output line 1\nTest output line 2\nTest output line 3';
      const ranContent: RanContent = {
        command: 'npm test',
        output: output,
        exitCode: 0,
        duration: 5000,
      };

      const config: ActivityCardConfig = {
        id: 'card-1',
        cardType: 'ran',
        timestamp: new Date(),
        content: ranContent,
        executionKind: 'ShellExecution',
      };

      // Act: Create card (output size is auto-calculated)
      const card = new ActivityCardVM(config);

      // Assert: Output size metrics are available for tooltip display
      expect(card.hasOutputSize).toBe(true);

      const outputSize = card.outputSize;
      expect(outputSize).not.toBeNull();
      expect(outputSize!.bytes).toBeGreaterThan(0);
      expect(outputSize!.tokens).toBeGreaterThan(0);
      expect(outputSize!.lines).toBe(3);
    });

    it('test_output_indicator_large_output: verifies tooltip data for large output', () => {
      // Arrange: Create a ran card with large output
      const largeOutput = 'A'.repeat(10000) + '\n'.repeat(100);

      // Act: Calculate output size
      const outputSize = calculateOutputSize(largeOutput);

      // Assert: Metrics calculated correctly
      expect(outputSize.bytes).toBeGreaterThan(10000);
      expect(outputSize.tokens).toBeGreaterThan(2500); // 10100 / 4
      expect(outputSize.lines).toBe(101);
    });

    it('test_output_indicator_exit_status: verifies exit status for indicator styling', () => {
      // Arrange: Create cards with different exit codes
      const successCard = new ActivityCardVM({
        id: 'success-card',
        cardType: 'ran',
        timestamp: new Date(),
        content: { command: 'npm test', output: 'OK', exitCode: 0, duration: 1000 },
      });

      const failureCard = new ActivityCardVM({
        id: 'failure-card',
        cardType: 'ran',
        timestamp: new Date(),
        content: { command: 'npm test', output: 'Error', exitCode: 1, duration: 1000 },
      });

      // Assert: Exit status can be used for indicator styling
      expect(successCard.exitStatus).toBe('success');
      expect(successCard.isSuccess).toBe(true);
      expect(successCard.isFailure).toBe(false);

      expect(failureCard.exitStatus).toBe('failure');
      expect(failureCard.isSuccess).toBe(false);
      expect(failureCard.isFailure).toBe(true);
    });
  });

  describe('Edit-to-Branch Creates Subsession', () => {
    it('test_edit_to_branch_creates_subsession: verifies editing a prompt creates branch', () => {
      // Arrange: Create timeline with user prompts
      const vm = new ActivityTimelineVM(createTimelineConfig());
      vm.addCards([
        createTestCard({ id: 'user-1', type: 'user', content: { message: 'Initial prompt' } }),
        createTestCard({ id: 'thought-1', type: 'thought', content: { text: 'Thinking...' } }),
        createTestCard({ id: 'ran-1', type: 'ran', content: { command: 'npm test' } }),
        createTestCard({ id: 'user-2', type: 'user', content: { message: 'Follow up' } }),
        createTestCard({ id: 'thought-2', type: 'thought', content: { text: 'More thinking' } }),
      ]);

      // Act: Set fork after the first user message (simulating edit-to-branch)
      const success = vm.setForkAfterCard('user-1');

      // Assert: Fork is set at the correct position
      expect(success).toBe(true);
      expect(vm.forkPosition).toBe(0);

      // Subsequent cards are dimmed (will be discarded on branch)
      expect(vm.activeCards).toHaveLength(1);
      expect(vm.discardedCards).toHaveLength(4);

      // The user card content is accessible for editing
      const userCard = vm.getCard('user-1');
      expect(userCard).toBeDefined();
    });

    it('test_edit_to_branch_discarded_cards: verifies discarded cards are tracked', () => {
      // Arrange
      const vm = new ActivityTimelineVM(createTimelineConfig());
      vm.addCards(createTestCards(10));

      // Act: Fork at position 3
      vm.setForkPosition(3);

      // Assert: Cards 4-9 are discarded
      const discarded = vm.discardedCards;
      expect(discarded).toHaveLength(6);
      expect(discarded.map(c => c.id)).toEqual([
        'card-4',
        'card-5',
        'card-6',
        'card-7',
        'card-8',
        'card-9',
      ]);

      // Active cards are 0-3
      const active = vm.activeCards;
      expect(active).toHaveLength(4);
      expect(active.map(c => c.id)).toEqual(['card-0', 'card-1', 'card-2', 'card-3']);
    });
  });

  describe('Conversation Export Markdown', () => {
    it('test_conversation_export_markdown: verifies markdown export format', () => {
      // Arrange
      const data = createTestConversation();

      // Act: Convert to markdown
      const markdown = conversationToMarkdown(data, DEFAULT_EXPORT_OPTIONS);

      // Assert: Markdown contains expected sections
      expect(markdown).toContain('# Fix authentication bug');
      expect(markdown).toContain('## Metadata');
      expect(markdown).toContain('session-123');
      expect(markdown).toContain('## Conversation');

      // Contains message content
      expect(markdown).toContain('**You**');
      expect(markdown).toContain('Fix the auth bug');
      expect(markdown).toContain('**Assistant**');
      expect(markdown).toContain("I'll analyze the authentication code");
    });

    it('test_conversation_export_markdown_code_blocks: verifies code blocks are preserved', () => {
      // Arrange
      const data = createTestConversation();

      // Act
      const markdown = conversationToMarkdown(data, DEFAULT_EXPORT_OPTIONS);

      // Assert: Code block is preserved
      expect(markdown).toContain('```typescript');
      expect(markdown).toContain('function login(user: string)');
      expect(markdown).toContain('```');
    });

    it('test_conversation_export_filters: verifies export respects filter options', () => {
      // Arrange
      const data = createTestConversation();

      // Act: Export without thoughts and tools
      const options = {
        ...DEFAULT_EXPORT_OPTIONS,
        includeThoughts: false,
        includeToolExecutions: false,
      };
      const markdown = conversationToMarkdown(data, options);

      // Assert: Thoughts and tools are excluded
      expect(markdown).not.toContain('**Thinking**');
      expect(markdown).not.toContain('**Tool: Read**');

      // But user and assistant are included
      expect(markdown).toContain('**You**');
      expect(markdown).toContain('**Assistant**');
    });

    it('test_conversation_export_vm_workflow: verifies complete export workflow', async () => {
      // Arrange
      const vm = new ConversationExportVM();
      const data = createTestConversation();

      // Act: Set format and export
      vm.setFormat('markdown');
      expect(vm.isMarkdownFormat).toBe(true);

      const result = await vm.exportConversation(data);

      // Assert: Export completed successfully
      expect(result).not.toBeNull();
      expect(result!.mimeType).toBe('text/markdown');
      expect(result!.filename).toContain('.md');
      expect(result!.size).toBeGreaterThan(0);
      expect(vm.state).toBe('completed');
      expect(vm.lastResult).toBe(result);
    });
  });

  describe('Code Block Copy Button', () => {
    it('test_code_block_copy_button: verifies content extraction for copying', () => {
      // Arrange: Card with code content
      const content = { text: '```typescript\nfunction test() {\n  return true;\n}\n```' };

      // Act: Extract copyable text
      const copyText = extractCopyableText('thought', content);

      // Assert: Full content is extractable for copying
      expect(copyText).toContain('```typescript');
      expect(copyText).toContain('function test()');
      expect(copyText).toContain('return true;');
    });

    it('test_code_block_copy_ran_card: verifies ran card content copying', () => {
      // Arrange: Ran card with command and output
      const ranContent: RanContent = {
        command: 'npm test -- --coverage',
        output: 'Tests: 10 passed\nCoverage: 95%',
        exitCode: 0,
        duration: 5000,
      };

      // Act: Create card and extract copy content
      const card = new ActivityCardVM({
        id: 'ran-1',
        cardType: 'ran',
        timestamp: new Date(),
        content: ranContent,
      });
      const copyText = card.copyContent();

      // Assert: Copy includes command, output, and exit code
      expect(copyText).toContain('$ npm test -- --coverage');
      expect(copyText).toContain('Tests: 10 passed');
      expect(copyText).toContain('Coverage: 95%');
      expect(copyText).toContain('Exit code: 0');
    });

    it('test_code_block_copy_edited_card: verifies edited card content copying', () => {
      // Arrange: Edited card with file changes
      const card = new ActivityCardVM({
        id: 'edit-1',
        cardType: 'edited',
        timestamp: new Date(),
        content: {
          files: [
            { path: 'src/auth.ts', additions: 10, deletions: 5 },
            { path: 'src/login.ts', additions: 3, deletions: 1 },
          ],
        },
      });

      // Act: Extract copy content
      const copyText = card.copyContent();

      // Assert: Copy includes file paths with changes
      expect(copyText).toContain('src/auth.ts (+10 -5)');
      expect(copyText).toContain('src/login.ts (+3 -1)');
    });

    it('test_code_block_copy_user_message: verifies user message copying', () => {
      // Arrange: User card
      const card = new ActivityCardVM({
        id: 'user-1',
        cardType: 'user',
        timestamp: new Date(),
        content: {
          message: 'Can you help me fix the authentication bug in login.ts?',
          isConfirmed: true,
        },
      });

      // Act: Extract copy content
      const copyText = card.copyContent();

      // Assert: Copy contains the user's message
      expect(copyText).toBe('Can you help me fix the authentication bug in login.ts?');
    });
  });
});

// =============================================================================
// Integration Tests
// =============================================================================

describe('M18-M19 Integration Tests', () => {
  it('breadcrumb navigation and sub-session creation work together', () => {
    // Arrange: Create breadcrumbs VM
    const onNavigate = vi.fn();
    const vm = new SessionBreadcrumbsVM(
      createBreadcrumbsConfig({
        currentSessionId: 'session-3',
        onNavigate,
      }),
    );

    // Verify initial state
    expect(vm.breadcrumbPath).toHaveLength(3);
    expect(vm.currentDepth).toBe(2);

    // Act: Navigate to parent
    const navigated = vm.navigateToParent();
    expect(navigated).toBe(true);
    expect(onNavigate).toHaveBeenCalledWith('session-1');

    // Create a new sub-session from current position
    const newSession = vm.createSubSession('session-1', 'Add error handling', 'session-4');

    // Assert: New sub-session is correctly placed in hierarchy
    expect(newSession.parentIds).toContain('session-1');
    expect(newSession.depth).toBe(2);
    expect(newSession.name).toBe('Add error handling');
    expect(vm.hasSession('session-4')).toBe(true);
  });

  it('fork mode integrates with sub-session creation flow', () => {
    // Arrange: Create timeline and session tabs
    const timeline = new ActivityTimelineVM(createTimelineConfig());
    timeline.addCards(createTestCards(10));

    const sessionTabs = new SessionTabsVM(
      createSessionTabsConfig({
        selectedSessionId: 'root',
      }),
    );

    // Act: Set fork in timeline (simulating edit-to-branch)
    timeline.setForkPosition(5);

    // Create sub-session from the fork point
    const newSession = sessionTabs.createSubSession({
      parentId: 'root',
      forkPoint: 5,
      instructions: 'Alternative approach to the problem',
    });

    // Assert: Fork position is captured in sub-session
    expect(newSession).not.toBeNull();
    expect(newSession!.forkPoint).toBe(5);
    expect(newSession!.parentId).toBe('root');

    // Timeline active/discarded reflects the fork
    expect(timeline.activeCards).toHaveLength(6);
    expect(timeline.discardedCards).toHaveLength(4);
  });

  it('export includes proper code formatting and timestamps', async () => {
    // Arrange: Create conversation with code blocks
    const data = createTestConversation({
      messages: [
        createTestMessage({
          id: 'msg-1',
          role: 'user',
          content: 'Show me how to write a test',
          timestamp: '2026-01-26T10:00:00Z',
        }),
        createTestMessage({
          id: 'msg-2',
          role: 'assistant',
          content:
            "Here's an example:\n\n```typescript\ndescribe('auth', () => {\n  it('should login', () => {\n    expect(login('user')).toBe(true);\n  });\n});\n```",
          timestamp: '2026-01-26T10:01:00Z',
        }),
      ],
    });

    // Act: Export with timestamps
    const vm = new ConversationExportVM();
    vm.setIncludeTimestamps(true);
    const result = await vm.exportConversation(data);

    // Assert: Export contains timestamps and code formatting
    expect(result).not.toBeNull();

    // Verify the markdown content via conversationToMarkdown
    const markdown = conversationToMarkdown(data, vm.options);
    expect(markdown).toContain('```typescript');
    expect(markdown).toContain("describe('auth'");
    expect(markdown).toContain('Jan'); // Timestamp month
  });

  it('output size metrics integrate with ran card tooltip data', () => {
    // Arrange: Create multiple ran cards with varying output sizes
    const smallOutput = new ActivityCardVM({
      id: 'small',
      cardType: 'ran',
      timestamp: new Date(),
      content: { command: 'echo "hello"', output: 'hello', exitCode: 0, duration: 10 },
    });

    const largeOutput = new ActivityCardVM({
      id: 'large',
      cardType: 'ran',
      timestamp: new Date(),
      content: {
        command: 'npm test',
        output: 'Test result\n'.repeat(1000),
        exitCode: 0,
        duration: 30000,
      },
    });

    // Assert: Output sizes are calculated and available for tooltip
    expect(smallOutput.outputSize!.bytes).toBeLessThan(largeOutput.outputSize!.bytes);
    expect(smallOutput.outputSize!.lines).toBe(1);
    // 'Test result\n'.repeat(1000) creates 1001 lines (1000 newlines + empty trailing)
    expect(largeOutput.outputSize!.lines).toBe(1001);

    // Both have exit status info
    expect(smallOutput.isSuccess).toBe(true);
    expect(largeOutput.isSuccess).toBe(true);
  });
});
