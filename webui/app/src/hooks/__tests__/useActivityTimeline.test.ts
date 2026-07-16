/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for useActivityTimeline Hook
 *
 * This test suite verifies:
 * - SSE event conversion to ActivityCard format
 * - Event flow from SSE to ActivityTimelineVM
 * - Connection state management
 * - Error handling and reconnection
 * - Initial event population
 *
 * **Testing Strategy**:
 * Since the hook uses SolidJS primitives, we test the pure functions
 * (conversion utilities) directly and verify the hook's behavior
 * through integration-style tests with mocked SSE.
 *
 * **Verification Requirements from Spec**:
 * - test_sse_events_flow_to_viewmodel: Verifies SSE events update ActivityTimelineVM state
 * - test_activity_card_renders_from_sse: Verifies activity cards appear when SSE events arrive
 */

import { createRoot, createSignal } from 'solid-js';
import { describe, it, expect } from 'vitest';
import type {
  SessionEvent,
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionFileReadEvent,
  SessionUserInputEvent,
  SessionTurnCompleteEvent,
  SessionDiffEvent,
  SessionPlanEvent,
  StatusEvent,
  LogEvent,
  DelegationEvent,
  OrchestrationEvent,
} from '~/lib/api';
import {
  useActivityTimeline,
  activityCardDedupKey,
  convertSessionEventToCard,
  convertEventsToCards,
  createTimelineFromEvents,
} from '../useActivityTimeline';
// =============================================================================
// Type Definitions for Card Content
// =============================================================================

/**
 * Type definitions for ActivityCard content based on card type.
 * Used for type-safe access in tests.
 */
interface ThoughtContent {
  text: string;
}

interface RanContent {
  command: string;
  output: string;
  exitCode?: number;
  duration: number;
  pipelineStages?: Array<{
    command: string;
    exit_code: number;
    output_bytes: number;
    skipped: boolean;
  }>;
  outputMetrics?: { bytes: number; lines: number; tokens: number; stderr_bytes: number };
}

interface EditedContent {
  files: Array<{ path: string; additions: number; deletions: number }>;
}

interface ReadContent {
  files: Array<{ path: string; lineRange?: { start: number; end: number } }>;
}

interface UserContent {
  message: string;
  isConfirmed: boolean;
}

interface CompletedContent {
  summary: string;
  accomplishments: string[];
}

interface DelegationContent {
  kind: string;
  description: string;
  activeSubAgents: number;
  totalSubAgents: number;
}

interface OrchestrationContent {
  kind: string;
  description: string;
  targetSessionId?: string;
}

// =============================================================================
// Test Fixtures
// =============================================================================

/**
 * Creates a mock ThinkingEvent.
 */
function createThinkingEvent(thought: string, sessionId = 'test-session'): ThinkingEvent {
  return {
    type: 'thinking',
    sessionId,
    thought,
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock ToolExecutionEvent.
 */
function createToolExecutionEvent(
  toolName: string,
  toolArgs: Record<string, unknown>,
  options: Partial<ToolExecutionEvent> = {},
): ToolExecutionEvent {
  return {
    type: 'tool_execution',
    sessionId: 'test-session',
    tool_name: toolName,
    tool_args: toolArgs,
    ts: new Date().toISOString(),
    ...options,
  };
}

/**
 * Creates a mock FileEditEvent.
 */
function createFileEditEvent(filePath: string, linesAdded = 5, linesRemoved = 2): FileEditEvent {
  return {
    type: 'file_edit',
    sessionId: 'test-session',
    file_path: filePath,
    lines_added: linesAdded,
    lines_removed: linesRemoved,
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock SessionFileReadEvent.
 */
function createFileReadEvent(
  filePath: string,
  startLine?: number,
  endLine?: number,
): SessionFileReadEvent {
  const event: SessionFileReadEvent = {
    type: 'file_read',
    sessionId: 'test-session',
    file_path: filePath,
    ts: new Date().toISOString(),
  };
  if (startLine !== undefined) {
    event.start_line = startLine;
  }
  if (endLine !== undefined) {
    event.end_line = endLine;
  }
  return event;
}

/**
 * Creates a mock SessionUserInputEvent.
 */
function createUserInputEvent(
  content: string,
  inputType: 'text' | 'audio' = 'text',
): SessionUserInputEvent {
  return {
    type: 'user_input',
    sessionId: 'test-session',
    content,
    input_type: inputType,
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock SessionTurnCompleteEvent.
 */
function createTurnCompleteEvent(
  stopReason: string,
  inputTokens: number,
  outputTokens: number,
): SessionTurnCompleteEvent {
  return {
    type: 'turn_complete',
    sessionId: 'test-session',
    stop_reason: stopReason,
    input_tokens: inputTokens,
    output_tokens: outputTokens,
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock SessionDiffEvent.
 */
function createDiffEvent(path: string): SessionDiffEvent {
  return {
    type: 'diff',
    sessionId: 'test-session',
    path,
    old_text: 'old content',
    new_text: 'new content',
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock SessionPlanEvent.
 */
function createPlanEvent(): SessionPlanEvent {
  return {
    type: 'plan',
    sessionId: 'test-session',
    entries: [
      { content: 'Step 1', priority: 'high', status: 'pending' },
      { content: 'Step 2', priority: 'medium', status: 'pending' },
    ],
    is_update: false,
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock StatusEvent.
 */
function createStatusEvent(status: string): StatusEvent {
  return {
    type: 'status',
    sessionId: 'test-session',
    status,
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock LogEvent.
 */
function createLogEvent(message: string, level = 'info'): LogEvent {
  return {
    type: 'log',
    sessionId: 'test-session',
    level,
    message,
    ts: new Date().toISOString(),
  };
}

/**
 * Creates a mock DelegationEvent.
 */
function createDelegationEvent(): DelegationEvent {
  return {
    type: 'delegation',
    kind: 'started',
    description: 'Launching review agents',
    activeSubAgents: 1,
    totalSubAgents: 3,
    timestamp: 1735689600,
  };
}

/**
 * Creates a mock OrchestrationEvent.
 */
function createOrchestrationEvent(
  kind: OrchestrationEvent['kind'] = 'session_metadata',
): OrchestrationEvent {
  return {
    type: 'orchestration',
    kind,
    targetSessionId: 'test-session',
    description: 'Agent Harbor foreground session metadata',
    timestamp: 1735689600,
  };
}

// =============================================================================
// Event Conversion Tests
// =============================================================================

describe('useActivityTimeline - Event Conversion', () => {
  describe('convertSessionEventToCard', () => {
    describe('ThinkingEvent conversion', () => {
      it('test_thinking_event_converts_to_thought_card', () => {
        const event = createThinkingEvent('Analyzing the codebase');
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('thought');
        expect(card!.content).toEqual({ text: 'Analyzing the codebase' });
        expect(card!.timestamp).toBeInstanceOf(Date);
        expect(card!.id).toMatch(/^card-thinking-/);
      });

      it('test_thinking_event_preserves_timestamp', () => {
        const ts = '2025-01-15T10:30:00.000Z';
        const event: ThinkingEvent = {
          type: 'thinking',
          sessionId: 'test-session',
          thought: 'Test thought',
          ts,
        };
        const card = convertSessionEventToCard(event);

        expect(card!.timestamp.toISOString()).toBe(ts);
      });
    });

    describe('ToolExecutionEvent conversion', () => {
      it('test_bash_tool_extracts_command', () => {
        const event = createToolExecutionEvent('bash', { command: 'npm test' });
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('ran');
        expect((card!.content as RanContent).command).toBe('npm test');
      });

      it('test_shell_tool_extracts_cmd', () => {
        const event = createToolExecutionEvent('shell', { cmd: 'cargo build' });
        const card = convertSessionEventToCard(event);

        expect(card!.type).toBe('ran');
        expect((card!.content as RanContent).command).toBe('cargo build');
      });

      // FM2: real agents (Claude Code, Codex) emit the shell tool as `Bash`
      // (capital B). The RAN card must render the actual command line, not the
      // tool name. Regression guard for the case-insensitive shell-tool match.
      it('test_activity_ran_card_renders_command_line', () => {
        const command = 'echo "hello from terminal" > terminal-output.txt';
        const event = createToolExecutionEvent('Bash', {
          command,
          cwd: '/tmp/workspace',
        });
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('ran');
        const rendered = (card!.content as RanContent).command;
        // The card renders the real command, not the tool name.
        expect(rendered).toBe(command);
        expect(rendered).not.toContain('Bash');
      });

      it('test_read_tool_formats_path', () => {
        const event = createToolExecutionEvent('Read', { file_path: '/src/main.rs' });
        const card = convertSessionEventToCard(event);

        expect(card!.type).toBe('ran');
        expect((card!.content as RanContent).command).toBe('Read /src/main.rs');
      });

      it('test_write_tool_formats_path', () => {
        const event = createToolExecutionEvent('Write', { path: '/src/lib.rs' });
        const card = convertSessionEventToCard(event);

        expect(card!.type).toBe('ran');
        expect((card!.content as RanContent).command).toBe('Write /src/lib.rs');
      });

      it('test_edit_tool_formats_path', () => {
        const event = createToolExecutionEvent('Edit', { file_path: '/src/config.rs' });
        const card = convertSessionEventToCard(event);

        expect(card!.type).toBe('ran');
        expect((card!.content as RanContent).command).toBe('Edit /src/config.rs');
      });

      it('test_generic_tool_includes_arg_names', () => {
        const event = createToolExecutionEvent('custom_tool', { arg1: 'value1', arg2: 'value2' });
        const card = convertSessionEventToCard(event);

        expect(card!.type).toBe('ran');
        const content = card!.content as RanContent;
        expect(content.command).toContain('custom_tool');
        expect(content.command).toContain('arg1');
        expect(content.command).toContain('arg2');
      });

      it('test_tool_output_captured', () => {
        const event = createToolExecutionEvent(
          'bash',
          { command: 'echo hello' },
          { tool_output: 'hello\nworld\ndone' },
        );
        const card = convertSessionEventToCard(event);

        expect((card!.content as RanContent).output).toBe('hello\nworld\ndone');
      });

      it('test_tool_last_line_fallback', () => {
        const event = createToolExecutionEvent(
          'bash',
          { command: 'echo hello' },
          { last_line: 'last output line' },
        );
        const card = convertSessionEventToCard(event);

        expect((card!.content as RanContent).output).toBe('last output line');
      });

      it('test_tool_exit_code_captured', () => {
        const event = createToolExecutionEvent('bash', { command: 'false' }, { exit_code: 1 });
        const card = convertSessionEventToCard(event);

        expect((card!.content as RanContent).exitCode).toBe(1);
      });

      it('test_started_tool_without_exit_code_stays_running', () => {
        const event = createToolExecutionEvent('bash', { command: 'sleep 60' });
        const card = convertSessionEventToCard(event);

        const content = card!.content as RanContent;
        expect(content.command).toBe('sleep 60');
        expect(content.exitCode).toBeUndefined();
        expect(Object.prototype.hasOwnProperty.call(content, 'exitCode')).toBe(false);
      });

      it('test_tool_pipeline_stages_captured', () => {
        const event = createToolExecutionEvent(
          'bash',
          { command: 'grep foo | awk | sort' },
          {
            pipeline_stages: [
              { command: 'grep', exit_code: 0, output_bytes: 100, skipped: false },
              { command: 'awk', exit_code: 0, output_bytes: 50, skipped: false },
              { command: 'sort', exit_code: 0, output_bytes: 50, skipped: false },
            ],
          },
        );
        const card = convertSessionEventToCard(event);
        const content = card!.content as RanContent;

        expect(content.pipelineStages).toHaveLength(3);
        expect(content.pipelineStages?.[0]?.command).toBe('grep');
      });

      it('test_tool_output_metrics_captured', () => {
        const event = createToolExecutionEvent(
          'bash',
          { command: 'ls -la' },
          {
            output_metrics: {
              bytes: 1024,
              lines: 50,
              tokens: 100,
              stderr_bytes: 0,
            },
          },
        );
        const card = convertSessionEventToCard(event);

        expect((card!.content as RanContent).outputMetrics).toEqual({
          bytes: 1024,
          lines: 50,
          tokens: 100,
          stderr_bytes: 0,
        });
      });
    });

    describe('FileEditEvent conversion', () => {
      it('test_file_edit_event_converts_to_edited_card', () => {
        const event = createFileEditEvent('/src/main.rs', 10, 5);
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('edited');
        const content = card!.content as EditedContent;
        expect(content.files).toHaveLength(1);
        expect(content.files[0]).toEqual({
          path: '/src/main.rs',
          additions: 10,
          deletions: 5,
        });
      });

      it('test_file_edit_without_line_counts', () => {
        const event: FileEditEvent = {
          type: 'file_edit',
          sessionId: 'test-session',
          file_path: '/src/lib.rs',
          ts: new Date().toISOString(),
        };
        const card = convertSessionEventToCard(event);
        const content = card!.content as EditedContent;

        expect(content.files[0]?.additions).toBe(0);
        expect(content.files[0]?.deletions).toBe(0);
      });
    });

    describe('SessionFileReadEvent conversion', () => {
      it('test_file_read_event_converts_to_read_card', () => {
        const event = createFileReadEvent('/src/config.rs');
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('read');
        const content = card!.content as ReadContent;
        expect(content.files).toHaveLength(1);
        expect(content.files[0]?.path).toBe('/src/config.rs');
      });

      it('test_file_read_with_line_range', () => {
        const event = createFileReadEvent('/src/main.rs', 10, 50);
        const card = convertSessionEventToCard(event);
        const content = card!.content as ReadContent;

        expect(content.files[0]?.lineRange).toEqual({ start: 10, end: 50 });
      });

      it('test_file_read_without_line_range', () => {
        const event = createFileReadEvent('/src/lib.rs');
        const card = convertSessionEventToCard(event);
        const content = card!.content as ReadContent;

        expect(content.files[0]?.lineRange).toBeUndefined();
      });
    });

    describe('SessionUserInputEvent conversion', () => {
      it('test_user_input_event_converts_to_user_card', () => {
        const event = createUserInputEvent('Please add error handling');
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('user');
        const content = card!.content as UserContent;
        expect(content.message).toBe('Please add error handling');
        expect(content.isConfirmed).toBe(true);
      });

      it('test_user_input_text_type', () => {
        const event = createUserInputEvent('Test message', 'text');
        const card = convertSessionEventToCard(event);

        expect(card!.type).toBe('user');
      });

      it('test_user_input_audio_type', () => {
        const event = createUserInputEvent('Voice input', 'audio');
        const card = convertSessionEventToCard(event);

        expect(card!.type).toBe('user');
      });

      it('test_user_input_event_accepts_epoch_millis_timestamp_without_ts', () => {
        const event = {
          type: 'user_input',
          sessionId: 'test-session',
          content: 'Review the VM child session',
          input_type: 'text',
          timestamp: 1735689600123,
        } as unknown as SessionUserInputEvent;
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('user');
        expect(card!.timestamp.toISOString()).toBe('2025-01-01T00:00:00.123Z');
      });
    });

    describe('SessionTurnCompleteEvent conversion', () => {
      it('test_turn_complete_event_converts_to_completed_card', () => {
        const event = createTurnCompleteEvent('end_turn', 1000, 500);
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('completed');
        const content = card!.content as CompletedContent;
        expect(content.summary).toContain('end_turn');
        expect(content.accomplishments).toContain('Input tokens: 1000');
        expect(content.accomplishments).toContain('Output tokens: 500');
      });

      it('test_turn_complete_various_stop_reasons', () => {
        const reasons = ['end_turn', 'tool_use', 'max_tokens', 'stop_sequence'];

        for (const reason of reasons) {
          const event = createTurnCompleteEvent(reason, 100, 50);
          const card = convertSessionEventToCard(event);
          const content = card!.content as CompletedContent;

          expect(content.summary).toContain(reason);
        }
      });
    });

    describe('Harness lifecycle event conversion', () => {
      it('test_delegation_event_converts_to_delegation_card', () => {
        const event = createDelegationEvent();
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('delegation');
        expect(card!.timestamp.toISOString()).toBe('2025-01-01T00:00:00.000Z');
        expect(card!.content).toEqual({
          kind: 'started',
          description: 'Launching review agents',
          activeSubAgents: 1,
          totalSubAgents: 3,
        } satisfies DelegationContent);
      });

      it('test_orchestration_event_converts_to_orchestration_card', () => {
        const event = createOrchestrationEvent();
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('orchestration');
        expect(card!.timestamp.toISOString()).toBe('2025-01-01T00:00:00.000Z');
        expect(card!.content).toEqual({
          kind: 'session_metadata',
          description: 'Agent Harbor foreground session metadata',
          targetSessionId: 'test-session',
        } satisfies OrchestrationContent);
      });

      it('test_orchestration_event_accepts_epoch_millis_timestamp', () => {
        const event = {
          ...createOrchestrationEvent(),
          timestamp: 1735689600456,
        };
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.timestamp.toISOString()).toBe('2025-01-01T00:00:00.456Z');
      });
    });

    describe('Events that do not map to cards', () => {
      it('test_status_event_returns_null', () => {
        const event = createStatusEvent('running');
        const card = convertSessionEventToCard(event);

        expect(card).toBeNull();
      });

      it('test_log_event_maps_to_orchestration_card_for_live_agent_output', () => {
        const event = createLogEvent('Test log message');
        const card = convertSessionEventToCard(event);

        expect(card).not.toBeNull();
        expect(card!.type).toBe('orchestration');
        expect(card!.content).toEqual({
          kind: 'session_log_info',
          description: 'Test log message',
          targetSessionId: 'test-session',
        } satisfies OrchestrationContent);
      });

      it('test_plan_event_returns_null', () => {
        const event = createPlanEvent();
        const card = convertSessionEventToCard(event);

        expect(card).toBeNull();
      });

      it('test_diff_event_returns_null', () => {
        const event = createDiffEvent('/src/main.rs');
        const card = convertSessionEventToCard(event);

        expect(card).toBeNull();
      });
    });
  });

  describe('convertEventsToCards', () => {
    it('test_filters_null_cards', () => {
      const events: SessionEvent[] = [
        createThinkingEvent('Thought 1'),
        createStatusEvent('running'),
        createThinkingEvent('Thought 2'),
        createOrchestrationEvent(),
        createLogEvent('Log message'),
      ];

      const cards = convertEventsToCards(events);

      expect(cards).toHaveLength(4);
      expect(cards[0]?.type).toBe('thought');
      expect(cards[1]?.type).toBe('thought');
      expect(cards[2]?.type).toBe('orchestration');
      expect(cards[3]?.type).toBe('orchestration');
    });

    it('test_preserves_event_order', () => {
      const events: SessionEvent[] = [
        createThinkingEvent('First'),
        createToolExecutionEvent('bash', { command: 'npm test' }),
        createFileEditEvent('/src/main.rs'),
      ];

      const cards = convertEventsToCards(events);

      expect(cards).toHaveLength(3);
      expect(cards[0]?.type).toBe('thought');
      expect(cards[1]?.type).toBe('ran');
      expect(cards[2]?.type).toBe('edited');
    });

    it('test_empty_events_array', () => {
      const cards = convertEventsToCards([]);

      expect(cards).toEqual([]);
    });

    it('test_all_non_mappable_events', () => {
      const events: SessionEvent[] = [
        createStatusEvent('running'),
        createPlanEvent(),
        createDiffEvent('/path'),
      ];

      const cards = convertEventsToCards(events);

      expect(cards).toEqual([]);
    });
  });

  describe('createTimelineFromEvents', () => {
    it('test_creates_timeline_with_cards', () => {
      const events: SessionEvent[] = [
        createThinkingEvent('Analyzing code'),
        createToolExecutionEvent('bash', { command: 'npm test' }),
        createFileEditEvent('/src/main.rs'),
      ];

      const vm = createTimelineFromEvents(events);

      expect(vm.cardCount).toBe(3);
      expect(vm.hasCards).toBe(true);
    });

    it('test_cards_are_in_correct_order', () => {
      const events: SessionEvent[] = [
        createThinkingEvent('First'),
        createThinkingEvent('Second'),
        createThinkingEvent('Third'),
      ];

      const vm = createTimelineFromEvents(events);

      expect(vm.cardCount).toBe(3);
      expect((vm.getCardAt(0)?.content as { text: string }).text).toBe('First');
      expect((vm.getCardAt(2)?.content as { text: string }).text).toBe('Third');
    });

    it('test_empty_events_creates_empty_timeline', () => {
      const vm = createTimelineFromEvents([]);

      expect(vm.cardCount).toBe(0);
      expect(vm.isEmpty).toBe(true);
    });

    it('test_skips_non_mappable_events', () => {
      const events: SessionEvent[] = [
        createThinkingEvent('Thought'),
        createStatusEvent('running'),
        createLogEvent('Log'),
      ];

      const vm = createTimelineFromEvents(events);

      expect(vm.cardCount).toBe(2);
    });

    it('test_sse_events_flow_to_viewmodel: SSE events update ActivityTimelineVM state', () => {
      // This test verifies the spec requirement: test_sse_events_flow_to_viewmodel
      const events: SessionEvent[] = [
        createThinkingEvent('Analyzing the codebase structure'),
        createToolExecutionEvent(
          'bash',
          { command: 'cargo check' },
          { tool_output: 'Finished dev' },
        ),
        createFileEditEvent('/src/main.rs', 5, 2),
        createThinkingEvent('Considering implementation options'),
        createToolExecutionEvent(
          'bash',
          { command: 'npm test' },
          { tool_output: '5 tests passed' },
        ),
        createFileEditEvent('/src/lib.rs', 12, 0),
        createToolExecutionEvent('bash', { command: 'rustfmt' }),
      ];

      const vm = createTimelineFromEvents(events);

      // Verify all cards were added
      expect(vm.cardCount).toBe(7);

      // Verify card types are correct
      expect(vm.getCardCountByType('thought')).toBe(2);
      expect(vm.getCardCountByType('ran')).toBe(3);
      expect(vm.getCardCountByType('edited')).toBe(2);

      // Verify card order (first to last)
      expect(vm.getCardAt(0)?.type).toBe('thought');
      expect(vm.getCardAt(1)?.type).toBe('ran');
      expect(vm.getCardAt(2)?.type).toBe('edited');
    });

    it('test_activity_card_renders_from_sse: Activity cards contain correct data', () => {
      // This test verifies the spec requirement: test_activity_card_renders_from_sse
      const thinkingEvent = createThinkingEvent('Analyzing the repository structure');
      const toolEvent = createToolExecutionEvent(
        'bash',
        { command: 'npm install' },
        { tool_output: 'added 150 packages' },
      );
      const fileEvent = createFileEditEvent('/src/components/App.tsx', 25, 10);

      const vm = createTimelineFromEvents([thinkingEvent, toolEvent, fileEvent]);

      // Verify thinking card
      const thoughtCard = vm.getCardAt(0);
      expect(thoughtCard?.type).toBe('thought');
      expect((thoughtCard?.content as ThoughtContent).text).toBe(
        'Analyzing the repository structure',
      );

      // Verify tool card
      const toolCard = vm.getCardAt(1);
      expect(toolCard?.type).toBe('ran');
      const toolContent = toolCard?.content as RanContent;
      expect(toolContent.command).toBe('npm install');
      expect(toolContent.output).toBe('added 150 packages');

      // Verify edit card
      const editCard = vm.getCardAt(2);
      expect(editCard?.type).toBe('edited');
      const editContent = editCard?.content as EditedContent;
      expect(editContent.files[0]).toEqual({
        path: '/src/components/App.tsx',
        additions: 25,
        deletions: 10,
      });
    });
  });
});

// =============================================================================
// Card ID Generation Tests
// =============================================================================

describe('useActivityTimeline - Card ID Generation', () => {
  it('test_activity_card_dedup_key_matches_durable_and_live_log_records', () => {
    const message = 'Agent process failed: agent process exited unsuccessfully: exit status: 1';
    const timestamp = 1783347648742;
    const durableEvent = {
      type: 'orchestration',
      kind: 'session_log_info',
      targetSessionId: 'test-session',
      description: message,
      timestamp,
    } satisfies OrchestrationEvent;
    const liveEvent: LogEvent = {
      type: 'log',
      sessionId: 'test-session',
      level: 'error',
      message,
      ts: new Date(timestamp).toISOString(),
    };

    const durableCard = convertSessionEventToCard(durableEvent);
    const liveCard = convertSessionEventToCard(liveEvent);

    expect(durableCard).not.toBeNull();
    expect(liveCard).not.toBeNull();
    expect(activityCardDedupKey(durableCard!)).toBe(activityCardDedupKey(liveCard!));
  });

  it('test_unique_ids_for_same_event_type', () => {
    const event1 = createThinkingEvent('First thought');
    const event2 = createThinkingEvent('Second thought');

    const card1 = convertSessionEventToCard(event1);
    const card2 = convertSessionEventToCard(event2);

    expect(card1!.id).not.toBe(card2!.id);
  });

  it('test_id_format_includes_type', () => {
    const thinkingEvent = createThinkingEvent('Test');
    const toolEvent = createToolExecutionEvent('bash', { command: 'test' });
    const editEvent = createFileEditEvent('/path');

    const thinkingCard = convertSessionEventToCard(thinkingEvent);
    const toolCard = convertSessionEventToCard(toolEvent);
    const editCard = convertSessionEventToCard(editEvent);

    expect(thinkingCard!.id).toContain('thinking');
    expect(toolCard!.id).toContain('tool_execution');
    expect(editCard!.id).toContain('file_edit');
  });
});

// =============================================================================
// Edge Cases Tests
// =============================================================================

describe('useActivityTimeline - Edge Cases', () => {
  it('test_empty_tool_args', () => {
    const event = createToolExecutionEvent('custom', {});
    const card = convertSessionEventToCard(event);

    expect(card!.type).toBe('ran');
    expect((card!.content as RanContent).command).toBe('custom');
  });

  it('test_undefined_tool_output', () => {
    const event = createToolExecutionEvent('bash', { command: 'test' });
    const card = convertSessionEventToCard(event);

    expect((card!.content as RanContent).output).toBe('');
  });

  it('test_complex_tool_args', () => {
    const event = createToolExecutionEvent('complex_tool', {
      nested: { deep: { value: 'test' } },
      array: [1, 2, 3],
    });
    const card = convertSessionEventToCard(event);
    const content = card!.content as RanContent;

    expect(content.command).toContain('complex_tool');
    expect(content.command).toContain('nested');
    expect(content.command).toContain('array');
  });

  it('test_special_characters_in_thought', () => {
    const event = createThinkingEvent('Analyzing <html> & "JSON" content');
    const card = convertSessionEventToCard(event);

    expect((card!.content as ThoughtContent).text).toBe('Analyzing <html> & "JSON" content');
  });

  it('test_unicode_in_content', () => {
    const event = createThinkingEvent('Processing: \u2713 Complete \u2714 Done');
    const card = convertSessionEventToCard(event);
    const content = card!.content as ThoughtContent;

    expect(content.text).toContain('\u2713');
    expect(content.text).toContain('\u2714');
  });

  it('test_very_long_command', () => {
    const longCommand = 'x'.repeat(10000);
    const event = createToolExecutionEvent('bash', { command: longCommand });
    const card = convertSessionEventToCard(event);
    const content = card!.content as RanContent;

    expect(content.command).toBe(longCommand);
    expect(content.command.length).toBe(10000);
  });

  it('test_file_path_with_spaces', () => {
    const event = createFileEditEvent('/path/to/My File Name.ts');
    const card = convertSessionEventToCard(event);
    const content = card!.content as EditedContent;

    expect(content.files[0]?.path).toBe('/path/to/My File Name.ts');
  });

  it('test_timestamps_with_milliseconds', () => {
    const event: ThinkingEvent = {
      type: 'thinking',
      sessionId: 'test-session',
      thought: 'Test',
      ts: '2025-01-15T10:30:45.123Z',
    };
    const card = convertSessionEventToCard(event);

    // The timestamp should be parsed correctly including milliseconds
    expect(card!.timestamp.getMilliseconds()).toBe(123);
  });

  it('test_turn_complete_with_zero_tokens', () => {
    const event = createTurnCompleteEvent('error', 0, 0);
    const card = convertSessionEventToCard(event);
    const content = card!.content as CompletedContent;

    expect(content.accomplishments).toContain('Input tokens: 0');
    expect(content.accomplishments).toContain('Output tokens: 0');
  });

  it('test_file_read_partial_range', () => {
    // Only start_line provided, no end_line
    const event: SessionFileReadEvent = {
      type: 'file_read',
      sessionId: 'test-session',
      file_path: '/src/main.rs',
      start_line: 10,
      ts: new Date().toISOString(),
    };
    const card = convertSessionEventToCard(event);
    const content = card!.content as ReadContent;

    // Without both start and end, lineRange should be undefined
    expect(content.files[0]?.lineRange).toBeUndefined();
  });
});

// =============================================================================
// Integration Scenario Tests
// =============================================================================

describe('useActivityTimeline - Integration Scenarios', () => {
  it('test_realistic_agent_workflow', () => {
    // Simulate a realistic agent workflow
    const events: SessionEvent[] = [
      createThinkingEvent('Reading the task requirements'),
      createToolExecutionEvent('Read', { file_path: '/README.md' }),
      createThinkingEvent('Understanding the project structure'),
      createToolExecutionEvent(
        'bash',
        { command: 'ls -la src/' },
        { tool_output: 'main.rs\nlib.rs' },
      ),
      createFileReadEvent('/src/main.rs'),
      createThinkingEvent('Found the main entry point'),
      createFileEditEvent('/src/main.rs', 15, 3),
      createToolExecutionEvent('bash', { command: 'cargo build' }, { exit_code: 0 }),
      createFileEditEvent('/src/lib.rs', 8, 0),
      createToolExecutionEvent(
        'bash',
        { command: 'cargo test' },
        { tool_output: '10 tests passed' },
      ),
      createTurnCompleteEvent('end_turn', 5000, 2000),
    ];

    const vm = createTimelineFromEvents(events);

    // Verify timeline structure
    expect(vm.cardCount).toBe(11);
    expect(vm.getCardCountByType('thought')).toBe(3);
    expect(vm.getCardCountByType('ran')).toBe(4); // bash + Read + file_read
    expect(vm.getCardCountByType('edited')).toBe(2);
    expect(vm.getCardCountByType('read')).toBe(1);
    expect(vm.getCardCountByType('completed')).toBe(1);

    // Verify timeline is properly populated
    expect(vm.firstCard?.type).toBe('thought');
    expect(vm.lastCard?.type).toBe('completed');
  });

  it('test_user_interaction_workflow', () => {
    const events: SessionEvent[] = [
      createUserInputEvent('Please add logging to the function'),
      createThinkingEvent('Understanding the request'),
      createFileEditEvent('/src/utils.ts', 5, 0),
      createUserInputEvent('Can you also add error handling?'),
      createThinkingEvent('Adding error handling as requested'),
      createFileEditEvent('/src/utils.ts', 10, 2),
      createTurnCompleteEvent('end_turn', 3000, 1500),
    ];

    const vm = createTimelineFromEvents(events);

    expect(vm.cardCount).toBe(7);
    expect(vm.getCardCountByType('user')).toBe(2);
  });

  it('test_mixed_status_and_activity_events', () => {
    // This tests that status events are properly filtered
    const events: SessionEvent[] = [
      createStatusEvent('running'),
      createThinkingEvent('Starting work'),
      createLogEvent('Processing started'),
      createToolExecutionEvent('bash', { command: 'npm install' }),
      createStatusEvent('paused'),
      createLogEvent('Paused by user'),
      createStatusEvent('running'),
      createFileEditEvent('/package.json', 1, 1),
      createStatusEvent('completed'),
    ];

    const vm = createTimelineFromEvents(events);

    // Status events are filtered; log, thinking, tool, and edit events create cards.
    expect(vm.cardCount).toBe(5);
    expect(vm.getCardCountByType('thought')).toBe(1);
    expect(vm.getCardCountByType('ran')).toBe(1);
    expect(vm.getCardCountByType('edited')).toBe(1);
    expect(vm.getCardCountByType('orchestration')).toBe(2);
  });

  it('test_initial_events_accessor_hydrates_after_mount', async () => {
    await new Promise<void>((resolve, reject) => {
      createRoot(dispose => {
        const [events, setEvents] = createSignal<SessionEvent[]>([]);
        const result = useActivityTimeline(() => 'test-session', {
          autoSubscribe: false,
          initialEvents: events,
        });

        expect(result.timeline().cardCount).toBe(0);
        expect(result.isLoading()).toBe(true);

        setEvents([createOrchestrationEvent()]);

        queueMicrotask(() => {
          try {
            expect(result.timeline().cardCount).toBe(1);
            expect(result.timeline().getCardAt(0)?.type).toBe('orchestration');
            expect(result.isLoading()).toBe(false);
            dispose();
            resolve();
          } catch (error) {
            dispose();
            reject(error);
          }
        });
      });
    });
  });

  it('test_live_sse_replay_does_not_duplicate_hydrated_log_card', async () => {
    await new Promise<void>((resolve, reject) => {
      createRoot(dispose => {
        const message = 'Agent process failed: agent process exited unsuccessfully: exit status: 1';
        const timestamp = 1783347648742;
        let emit: ((event: SessionEvent) => void) | undefined;
        const result = useActivityTimeline(() => 'test-session', {
          initialEvents: [
            {
              type: 'orchestration',
              kind: 'session_log_info',
              targetSessionId: 'test-session',
              description: message,
              timestamp,
            } satisfies OrchestrationEvent,
          ],
          subscribeToSessionEvents: (_sessionId, handler) => {
            emit = handler;
            return () => undefined;
          },
        });

        queueMicrotask(() => {
          try {
            expect(emit).toBeDefined();
            emit?.({
              type: 'log',
              sessionId: 'test-session',
              level: 'error',
              message,
              ts: new Date(timestamp).toISOString(),
            } satisfies LogEvent);

            expect(result.timeline().cardCount).toBe(1);
            expect(result.timeline().getCardAt(0)?.type).toBe('orchestration');
            dispose();
            resolve();
          } catch (error) {
            dispose();
            reject(error);
          }
        });
      });
    });
  });
});
