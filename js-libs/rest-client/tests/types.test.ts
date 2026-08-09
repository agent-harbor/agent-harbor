/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Tests for the REST API contract types.
 *
 * These tests verify:
 * - Type guards work correctly for all event types
 * - SSE event parsing handles all event types without errors
 * - Backwards compatibility with existing types
 * - New types (user_input, plan, turn_complete, diff) deserialize correctly
 * - Tool execution with pipeline stages deserializes correctly
 */

import { describe, it, expect } from 'vitest';
import type {
  Session,
  SessionEvent,
  StatusEvent,
  LogEvent,
  ProgressEvent,
  ThinkingEvent,
  ToolExecutionEvent,
  FileEditEvent,
  SessionFileReadEvent,
  SessionUserInputEvent,
  SessionPlanEvent,
  SessionPlanEntry,
  SessionTurnCompleteEvent,
  SessionDiffEvent,
  SessionErrorEvent,
  OutputMetrics,
  PipelineStage,
  ManagerVoiceDescriptorsResponse,
  VoiceTtsBackendsResponse,
  VoiceTtsPreviewRequest,
  VoiceTtsPreviewResponse,
  TaskSessionInfo,
} from '../src/types.js';
import {
  isStatusEvent,
  isLogEvent,
  isProgressEvent,
  isThinkingEvent,
  isToolExecutionEvent,
  isFileEditEvent,
  isFileReadEvent,
  isUserInputEvent,
  isPlanEvent,
  isTurnCompleteEvent,
  isDiffEvent,
  isErrorEvent,
} from '../src/types.js';

// =============================================================================
// Test Fixtures - Sample Events for Testing
// =============================================================================

const sampleStatusEvent: StatusEvent = {
  type: 'status',
  sessionId: 'session-123',
  status: 'running',
  ts: '2026-01-20T10:00:00Z',
};

const sampleLogEvent: LogEvent = {
  type: 'log',
  sessionId: 'session-123',
  level: 'info',
  message: 'Processing task...',
  ts: '2026-01-20T10:00:01Z',
};

const sampleProgressEvent: ProgressEvent = {
  type: 'progress',
  sessionId: 'session-123',
  progress: 50,
  stage: 'analyzing',
  ts: '2026-01-20T10:00:02Z',
};

const sampleThinkingEvent: ThinkingEvent = {
  type: 'thinking',
  sessionId: 'session-123',
  thought: 'I need to analyze the codebase first...',
  ts: '2026-01-20T10:00:03Z',
};

const sampleToolExecutionEvent: ToolExecutionEvent = {
  type: 'tool_execution',
  sessionId: 'session-123',
  tool_name: 'bash',
  tool_args: { command: 'ls -la' },
  tool_output: 'file1.txt\nfile2.txt',
  tool_status: 'completed',
  ts: '2026-01-20T10:00:04Z',
};

const sampleToolExecutionWithMetrics: ToolExecutionEvent = {
  type: 'tool_execution',
  sessionId: 'session-123',
  tool_name: 'bash',
  tool_args: { command: 'grep "error" log.txt | wc -l' },
  tool_output: '42',
  tool_status: 'completed',
  exit_code: 0,
  output_metrics: {
    bytes: 3,
    lines: 1,
    tokens: 1,
    stderr_bytes: 0,
  },
  pipeline_stages: [
    { command: 'grep', exit_code: 0, output_bytes: 1024, skipped: false },
    { command: 'wc', exit_code: 0, output_bytes: 3, skipped: false },
  ],
  ts: '2026-01-20T10:00:05Z',
};

const sampleFileEditEvent: FileEditEvent = {
  type: 'file_edit',
  sessionId: 'session-123',
  file_path: '/src/main.ts',
  lines_added: 10,
  lines_removed: 5,
  diff_preview: '+ const x = 1;\n- const x = 0;',
  ts: '2026-01-20T10:00:06Z',
};

const sampleFileReadEvent: SessionFileReadEvent = {
  type: 'file_read',
  sessionId: 'session-123',
  file_path: '/src/config.ts',
  start_line: 10,
  end_line: 50,
  ts: '2026-01-20T10:00:07Z',
};

const sampleUserInputEvent: SessionUserInputEvent = {
  type: 'user_input',
  sessionId: 'session-123',
  content: 'Please also add unit tests',
  input_type: 'text',
  user_id: 'user-456',
  user_name: 'John Doe',
  ts: '2026-01-20T10:00:08Z',
};

const samplePlanEvent: SessionPlanEvent = {
  type: 'plan',
  sessionId: 'session-123',
  entries: [
    { content: 'Analyze requirements', priority: 'high', status: 'completed' },
    { content: 'Implement core logic', priority: 'high', status: 'in_progress' },
    { content: 'Write tests', priority: 'medium', status: 'pending' },
    { content: 'Update documentation', priority: 'low', status: 'pending' },
  ],
  is_update: false,
  ts: '2026-01-20T10:00:09Z',
};

const sampleTurnCompleteEvent: SessionTurnCompleteEvent = {
  type: 'turn_complete',
  sessionId: 'session-123',
  stop_reason: 'end_turn',
  input_tokens: 1500,
  output_tokens: 750,
  ts: '2026-01-20T10:00:10Z',
};

const sampleDiffEvent: SessionDiffEvent = {
  type: 'diff',
  sessionId: 'session-123',
  path: '/src/utils.ts',
  tool_execution_id: 'tool-789',
  old_text: 'const OLD = 1;',
  new_text: 'const NEW = 2;',
  truncated: false,
  ts: '2026-01-20T10:00:11Z',
};

const sampleErrorEvent: SessionErrorEvent = {
  type: 'error',
  sessionId: 'session-123',
  message: 'Agent encountered an unexpected error during execution',
  ts: '2026-01-20T10:00:13Z',
};

const sampleTruncatedDiffEvent: SessionDiffEvent = {
  type: 'diff',
  sessionId: 'session-123',
  path: '/src/large-file.ts',
  tool_execution_id: 'tool-790',
  old_text_head: 'const start = ...',
  old_text_tail: '...end;',
  new_text_head: 'const newStart = ...',
  new_text_tail: '...newEnd;',
  truncated: true,
  full_diff_url: '/api/v1/diffs/diff-123',
  ts: '2026-01-20T10:00:12Z',
};

// =============================================================================
// Type Guard Tests
// =============================================================================

describe('SessionEvent Type Guards', () => {
  const allEvents: SessionEvent[] = [
    sampleStatusEvent,
    sampleLogEvent,
    sampleProgressEvent,
    sampleThinkingEvent,
    sampleToolExecutionEvent,
    sampleFileEditEvent,
    sampleFileReadEvent,
    sampleUserInputEvent,
    samplePlanEvent,
    sampleTurnCompleteEvent,
    sampleDiffEvent,
    sampleErrorEvent,
  ];

  describe('isStatusEvent', () => {
    it('returns true for status events', () => {
      expect(isStatusEvent(sampleStatusEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonStatusEvents = allEvents.filter(e => e.type !== 'status');
      for (const event of nonStatusEvents) {
        expect(isStatusEvent(event)).toBe(false);
      }
    });
  });

  describe('isLogEvent', () => {
    it('returns true for log events', () => {
      expect(isLogEvent(sampleLogEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonLogEvents = allEvents.filter(e => e.type !== 'log');
      for (const event of nonLogEvents) {
        expect(isLogEvent(event)).toBe(false);
      }
    });
  });

  describe('isProgressEvent', () => {
    it('returns true for progress events', () => {
      expect(isProgressEvent(sampleProgressEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonProgressEvents = allEvents.filter(e => e.type !== 'progress');
      for (const event of nonProgressEvents) {
        expect(isProgressEvent(event)).toBe(false);
      }
    });
  });

  describe('isThinkingEvent', () => {
    it('returns true for thinking events', () => {
      expect(isThinkingEvent(sampleThinkingEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonThinkingEvents = allEvents.filter(e => e.type !== 'thinking');
      for (const event of nonThinkingEvents) {
        expect(isThinkingEvent(event)).toBe(false);
      }
    });
  });

  describe('isToolExecutionEvent', () => {
    it('returns true for tool execution events', () => {
      expect(isToolExecutionEvent(sampleToolExecutionEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonToolEvents = allEvents.filter(e => e.type !== 'tool_execution');
      for (const event of nonToolEvents) {
        expect(isToolExecutionEvent(event)).toBe(false);
      }
    });
  });

  describe('isFileEditEvent', () => {
    it('returns true for file edit events', () => {
      expect(isFileEditEvent(sampleFileEditEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonFileEditEvents = allEvents.filter(e => e.type !== 'file_edit');
      for (const event of nonFileEditEvents) {
        expect(isFileEditEvent(event)).toBe(false);
      }
    });
  });

  describe('isFileReadEvent', () => {
    it('returns true for file read events', () => {
      expect(isFileReadEvent(sampleFileReadEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonFileReadEvents = allEvents.filter(e => e.type !== 'file_read');
      for (const event of nonFileReadEvents) {
        expect(isFileReadEvent(event)).toBe(false);
      }
    });
  });

  describe('isUserInputEvent', () => {
    it('returns true for user input events', () => {
      expect(isUserInputEvent(sampleUserInputEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonUserInputEvents = allEvents.filter(e => e.type !== 'user_input');
      for (const event of nonUserInputEvents) {
        expect(isUserInputEvent(event)).toBe(false);
      }
    });
  });

  describe('isPlanEvent', () => {
    it('returns true for plan events', () => {
      expect(isPlanEvent(samplePlanEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonPlanEvents = allEvents.filter(e => e.type !== 'plan');
      for (const event of nonPlanEvents) {
        expect(isPlanEvent(event)).toBe(false);
      }
    });
  });

  describe('isTurnCompleteEvent', () => {
    it('returns true for turn complete events', () => {
      expect(isTurnCompleteEvent(sampleTurnCompleteEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonTurnCompleteEvents = allEvents.filter(e => e.type !== 'turn_complete');
      for (const event of nonTurnCompleteEvents) {
        expect(isTurnCompleteEvent(event)).toBe(false);
      }
    });
  });

  describe('isDiffEvent', () => {
    it('returns true for diff events', () => {
      expect(isDiffEvent(sampleDiffEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonDiffEvents = allEvents.filter(e => e.type !== 'diff');
      for (const event of nonDiffEvents) {
        expect(isDiffEvent(event)).toBe(false);
      }
    });
  });

  describe('isErrorEvent', () => {
    it('returns true for error events', () => {
      expect(isErrorEvent(sampleErrorEvent)).toBe(true);
    });

    it('returns false for other event types', () => {
      const nonErrorEvents = allEvents.filter(e => e.type !== 'error');
      for (const event of nonErrorEvents) {
        expect(isErrorEvent(event)).toBe(false);
      }
    });
  });
});

// =============================================================================
// SSE Event Parsing Tests
// =============================================================================

describe('SSE Event Parsing', () => {
  /**
   * Simulates SSE event parsing by taking a JSON string and parsing it as a SessionEvent.
   * This mirrors how the actual SSE client would process incoming events.
   */
  function parseSSEEvent(jsonString: string): SessionEvent {
    return JSON.parse(jsonString) as SessionEvent;
  }

  describe('test_sse_event_parsing_all_types', () => {
    it('parses status event from JSON', () => {
      const json = JSON.stringify(sampleStatusEvent);
      const parsed = parseSSEEvent(json);
      expect(isStatusEvent(parsed)).toBe(true);
      expect(parsed.sessionId).toBe('session-123');
    });

    it('parses log event from JSON', () => {
      const json = JSON.stringify(sampleLogEvent);
      const parsed = parseSSEEvent(json);
      expect(isLogEvent(parsed)).toBe(true);
      if (isLogEvent(parsed)) {
        expect(parsed.message).toBe('Processing task...');
      }
    });

    it('parses progress event from JSON', () => {
      const json = JSON.stringify(sampleProgressEvent);
      const parsed = parseSSEEvent(json);
      expect(isProgressEvent(parsed)).toBe(true);
      if (isProgressEvent(parsed)) {
        expect(parsed.progress).toBe(50);
      }
    });

    it('parses thinking event from JSON', () => {
      const json = JSON.stringify(sampleThinkingEvent);
      const parsed = parseSSEEvent(json);
      expect(isThinkingEvent(parsed)).toBe(true);
      if (isThinkingEvent(parsed)) {
        expect(parsed.thought).toContain('analyze');
      }
    });

    it('parses tool execution event from JSON', () => {
      const json = JSON.stringify(sampleToolExecutionEvent);
      const parsed = parseSSEEvent(json);
      expect(isToolExecutionEvent(parsed)).toBe(true);
      if (isToolExecutionEvent(parsed)) {
        expect(parsed.tool_name).toBe('bash');
      }
    });

    it('parses file edit event from JSON', () => {
      const json = JSON.stringify(sampleFileEditEvent);
      const parsed = parseSSEEvent(json);
      expect(isFileEditEvent(parsed)).toBe(true);
      if (isFileEditEvent(parsed)) {
        expect(parsed.lines_added).toBe(10);
      }
    });

    it('parses file read event from JSON', () => {
      const json = JSON.stringify(sampleFileReadEvent);
      const parsed = parseSSEEvent(json);
      expect(isFileReadEvent(parsed)).toBe(true);
      if (isFileReadEvent(parsed)) {
        expect(parsed.start_line).toBe(10);
        expect(parsed.end_line).toBe(50);
      }
    });

    it('parses user input event from JSON', () => {
      const json = JSON.stringify(sampleUserInputEvent);
      const parsed = parseSSEEvent(json);
      expect(isUserInputEvent(parsed)).toBe(true);
      if (isUserInputEvent(parsed)) {
        expect(parsed.content).toContain('unit tests');
        expect(parsed.input_type).toBe('text');
      }
    });

    it('parses plan event from JSON', () => {
      const json = JSON.stringify(samplePlanEvent);
      const parsed = parseSSEEvent(json);
      expect(isPlanEvent(parsed)).toBe(true);
      if (isPlanEvent(parsed)) {
        expect(parsed.entries).toHaveLength(4);
        expect(parsed.is_update).toBe(false);
      }
    });

    it('parses turn complete event from JSON', () => {
      const json = JSON.stringify(sampleTurnCompleteEvent);
      const parsed = parseSSEEvent(json);
      expect(isTurnCompleteEvent(parsed)).toBe(true);
      if (isTurnCompleteEvent(parsed)) {
        expect(parsed.input_tokens).toBe(1500);
        expect(parsed.output_tokens).toBe(750);
      }
    });

    it('parses diff event from JSON', () => {
      const json = JSON.stringify(sampleDiffEvent);
      const parsed = parseSSEEvent(json);
      expect(isDiffEvent(parsed)).toBe(true);
      if (isDiffEvent(parsed)) {
        expect(parsed.path).toBe('/src/utils.ts');
        expect(parsed.truncated).toBe(false);
      }
    });

    it('parses error event from JSON', () => {
      const json = JSON.stringify(sampleErrorEvent);
      const parsed = parseSSEEvent(json);
      expect(isErrorEvent(parsed)).toBe(true);
      if (isErrorEvent(parsed)) {
        expect(parsed.message).toContain('unexpected error');
      }
    });
  });
});

// =============================================================================
// New Type Tests
// =============================================================================

describe('test_user_input_event_parsing', () => {
  it('deserializes text input correctly', () => {
    const event: SessionUserInputEvent = {
      type: 'user_input',
      sessionId: 'session-abc',
      content: 'Hello, please help me with this task',
      input_type: 'text',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('user_input');
    expect(event.content).toBe('Hello, please help me with this task');
    expect(event.input_type).toBe('text');
    expect(event.user_id).toBeUndefined();
    expect(event.user_name).toBeUndefined();
  });

  it('deserializes audio input with user info', () => {
    const event: SessionUserInputEvent = {
      type: 'user_input',
      sessionId: 'session-abc',
      content: '[Transcribed audio content]',
      input_type: 'audio',
      user_id: 'user-123',
      user_name: 'Alice',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.input_type).toBe('audio');
    expect(event.user_id).toBe('user-123');
    expect(event.user_name).toBe('Alice');
  });

  it('round-trips through JSON correctly', () => {
    const original = sampleUserInputEvent;
    const json = JSON.stringify(original);
    const parsed = JSON.parse(json) as SessionUserInputEvent;

    expect(parsed.type).toBe(original.type);
    expect(parsed.sessionId).toBe(original.sessionId);
    expect(parsed.content).toBe(original.content);
    expect(parsed.input_type).toBe(original.input_type);
    expect(parsed.user_id).toBe(original.user_id);
    expect(parsed.user_name).toBe(original.user_name);
    expect(parsed.ts).toBe(original.ts);
  });
});

describe('test_plan_event_parsing', () => {
  it('deserializes plan with entries correctly', () => {
    const event: SessionPlanEvent = {
      type: 'plan',
      sessionId: 'session-xyz',
      entries: [
        { content: 'Step 1', priority: 'high', status: 'completed' },
        { content: 'Step 2', priority: 'medium', status: 'in_progress' },
        { content: 'Step 3', priority: 'low', status: 'pending' },
      ],
      is_update: false,
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('plan');
    expect(event.entries).toHaveLength(3);
    expect(event.entries[0]?.priority).toBe('high');
    expect(event.entries[1]?.status).toBe('in_progress');
    expect(event.is_update).toBe(false);
  });

  it('handles plan updates correctly', () => {
    const event: SessionPlanEvent = {
      type: 'plan',
      sessionId: 'session-xyz',
      entries: [
        { content: 'Step 1', priority: 'high', status: 'completed' },
        { content: 'Step 2', priority: 'high', status: 'completed' },
        { content: 'Step 3', priority: 'medium', status: 'in_progress' },
      ],
      is_update: true,
      ts: '2026-01-20T12:05:00Z',
    };

    expect(event.is_update).toBe(true);
  });

  it('round-trips through JSON correctly', () => {
    const original = samplePlanEvent;
    const json = JSON.stringify(original);
    const parsed = JSON.parse(json) as SessionPlanEvent;

    expect(parsed.type).toBe(original.type);
    expect(parsed.entries).toHaveLength(original.entries.length);
    expect(parsed.is_update).toBe(original.is_update);
    for (let i = 0; i < original.entries.length; i++) {
      expect(parsed.entries[i]?.content).toBe(original.entries[i]?.content);
      expect(parsed.entries[i]?.priority).toBe(original.entries[i]?.priority);
      expect(parsed.entries[i]?.status).toBe(original.entries[i]?.status);
    }
  });
});

describe('test_turn_complete_event_parsing', () => {
  it('deserializes with token counts correctly', () => {
    const event: SessionTurnCompleteEvent = {
      type: 'turn_complete',
      sessionId: 'session-def',
      stop_reason: 'end_turn',
      input_tokens: 2000,
      output_tokens: 500,
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('turn_complete');
    expect(event.stop_reason).toBe('end_turn');
    expect(event.input_tokens).toBe(2000);
    expect(event.output_tokens).toBe(500);
  });

  it('handles different stop reasons', () => {
    const stopReasons = ['end_turn', 'tool_use', 'max_tokens', 'stop_sequence'];

    for (const reason of stopReasons) {
      const event: SessionTurnCompleteEvent = {
        type: 'turn_complete',
        sessionId: 'session-def',
        stop_reason: reason,
        input_tokens: 100,
        output_tokens: 50,
        ts: '2026-01-20T12:00:00Z',
      };

      expect(event.stop_reason).toBe(reason);
    }
  });

  it('round-trips through JSON correctly', () => {
    const original = sampleTurnCompleteEvent;
    const json = JSON.stringify(original);
    const parsed = JSON.parse(json) as SessionTurnCompleteEvent;

    expect(parsed.type).toBe(original.type);
    expect(parsed.sessionId).toBe(original.sessionId);
    expect(parsed.stop_reason).toBe(original.stop_reason);
    expect(parsed.input_tokens).toBe(original.input_tokens);
    expect(parsed.output_tokens).toBe(original.output_tokens);
    expect(parsed.ts).toBe(original.ts);
  });
});

describe('test_tool_execution_with_pipeline_stages', () => {
  it('deserializes with pipeline stages array correctly', () => {
    const event: ToolExecutionEvent = sampleToolExecutionWithMetrics;

    expect(event.type).toBe('tool_execution');
    expect(event.exit_code).toBe(0);
    expect(event.output_metrics).toBeDefined();
    expect(event.output_metrics?.bytes).toBe(3);
    expect(event.output_metrics?.lines).toBe(1);
    expect(event.pipeline_stages).toBeDefined();
    expect(event.pipeline_stages).toHaveLength(2);
    expect(event.pipeline_stages?.[0]?.command).toBe('grep');
    expect(event.pipeline_stages?.[1]?.command).toBe('wc');
  });

  it('handles tool execution without metrics', () => {
    const event: ToolExecutionEvent = sampleToolExecutionEvent;

    expect(event.type).toBe('tool_execution');
    expect(event.exit_code).toBeUndefined();
    expect(event.output_metrics).toBeUndefined();
    expect(event.pipeline_stages).toBeUndefined();
  });

  it('handles skipped pipeline stages', () => {
    const event: ToolExecutionEvent = {
      type: 'tool_execution',
      sessionId: 'session-123',
      tool_name: 'bash',
      tool_args: { command: 'failing-cmd | next-cmd' },
      tool_status: 'completed',
      exit_code: 1,
      pipeline_stages: [
        { command: 'failing-cmd', exit_code: 1, output_bytes: 0, skipped: false },
        { command: 'next-cmd', exit_code: null, output_bytes: 0, skipped: true },
      ],
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.pipeline_stages?.[0]?.skipped).toBe(false);
    expect(event.pipeline_stages?.[1]?.skipped).toBe(true);
    expect(event.pipeline_stages?.[1]?.exit_code).toBeNull();
  });

  it('round-trips through JSON correctly', () => {
    const original = sampleToolExecutionWithMetrics;
    const json = JSON.stringify(original);
    const parsed = JSON.parse(json) as ToolExecutionEvent;

    expect(parsed.exit_code).toBe(original.exit_code);
    expect(parsed.output_metrics?.bytes).toBe(original.output_metrics?.bytes);
    expect(parsed.output_metrics?.lines).toBe(original.output_metrics?.lines);
    expect(parsed.output_metrics?.tokens).toBe(original.output_metrics?.tokens);
    expect(parsed.output_metrics?.stderr_bytes).toBe(original.output_metrics?.stderr_bytes);
    expect(parsed.pipeline_stages).toHaveLength(original.pipeline_stages?.length ?? 0);
  });
});

describe('SessionDiffEvent', () => {
  it('handles non-truncated diffs', () => {
    const event = sampleDiffEvent;

    expect(event.type).toBe('diff');
    expect(event.path).toBe('/src/utils.ts');
    expect(event.old_text).toBe('const OLD = 1;');
    expect(event.new_text).toBe('const NEW = 2;');
    expect(event.truncated).toBe(false);
    expect(event.full_diff_url).toBeUndefined();
  });

  it('handles truncated diffs', () => {
    const event = sampleTruncatedDiffEvent;

    expect(event.truncated).toBe(true);
    expect(event.old_text_head).toBeDefined();
    expect(event.old_text_tail).toBeDefined();
    expect(event.new_text_head).toBeDefined();
    expect(event.new_text_tail).toBeDefined();
    expect(event.full_diff_url).toBe('/api/v1/diffs/diff-123');
  });

  it('round-trips through JSON correctly', () => {
    const original = sampleDiffEvent;
    const json = JSON.stringify(original);
    const parsed = JSON.parse(json) as SessionDiffEvent;

    expect(parsed.type).toBe(original.type);
    expect(parsed.path).toBe(original.path);
    expect(parsed.tool_execution_id).toBe(original.tool_execution_id);
    expect(parsed.old_text).toBe(original.old_text);
    expect(parsed.new_text).toBe(original.new_text);
  });
});

describe('SessionFileReadEvent', () => {
  it('handles file read without line range', () => {
    const event: SessionFileReadEvent = {
      type: 'file_read',
      sessionId: 'session-123',
      file_path: '/src/index.ts',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('file_read');
    expect(event.file_path).toBe('/src/index.ts');
    expect(event.start_line).toBeUndefined();
    expect(event.end_line).toBeUndefined();
  });

  it('handles file read with line range', () => {
    const event = sampleFileReadEvent;

    expect(event.start_line).toBe(10);
    expect(event.end_line).toBe(50);
  });
});

// =============================================================================
// Backwards Compatibility Tests
// =============================================================================

describe('Backwards Compatibility', () => {
  it('existing StatusEvent structure is unchanged', () => {
    const event: StatusEvent = {
      type: 'status',
      sessionId: 'session-123',
      status: 'completed',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('status');
    expect(event.sessionId).toBeDefined();
    expect(event.status).toBeDefined();
    expect(event.ts).toBeDefined();
  });

  it('existing LogEvent structure is unchanged', () => {
    const event: LogEvent = {
      type: 'log',
      sessionId: 'session-123',
      level: 'error',
      message: 'An error occurred',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('log');
    expect(event.level).toBeDefined();
    expect(event.message).toBeDefined();
  });

  it('existing ToolExecutionEvent structure is backwards compatible', () => {
    // Old-style event without new fields should still work
    const oldStyleEvent: ToolExecutionEvent = {
      type: 'tool_execution',
      sessionId: 'session-123',
      tool_name: 'read_file',
      tool_args: { path: '/src/main.ts' },
      ts: '2026-01-20T12:00:00Z',
    };

    expect(oldStyleEvent.type).toBe('tool_execution');
    expect(oldStyleEvent.exit_code).toBeUndefined();
    expect(oldStyleEvent.output_metrics).toBeUndefined();
    expect(oldStyleEvent.pipeline_stages).toBeUndefined();
  });

  it('SessionEvent union can be narrowed using type guards', () => {
    const events: SessionEvent[] = [
      sampleStatusEvent,
      sampleUserInputEvent,
      samplePlanEvent,
      sampleTurnCompleteEvent,
      sampleDiffEvent,
      sampleErrorEvent,
    ];

    for (const event of events) {
      // This tests that TypeScript correctly narrows the union type
      if (isStatusEvent(event)) {
        expect(event.status).toBeDefined();
      } else if (isUserInputEvent(event)) {
        expect(event.content).toBeDefined();
        expect(event.input_type).toBeDefined();
      } else if (isPlanEvent(event)) {
        expect(event.entries).toBeDefined();
        expect(event.is_update).toBeDefined();
      } else if (isTurnCompleteEvent(event)) {
        expect(event.stop_reason).toBeDefined();
        expect(event.input_tokens).toBeDefined();
      } else if (isDiffEvent(event)) {
        expect(event.path).toBeDefined();
      } else if (isErrorEvent(event)) {
        expect(event.message).toBeDefined();
      }
    }
  });
});

// =============================================================================
// TypeScript Type Verification Tests
// =============================================================================

describe('test_typescript_types_match_rust_contract', () => {
  /**
   * These tests verify that our TypeScript types include all the fields
   * defined in the Rust contract. Type safety is enforced at compile time,
   * but we also verify the structure at runtime for documentation purposes.
   */

  it('OutputMetrics includes all Rust contract fields', () => {
    const metrics: OutputMetrics = {
      bytes: 1000,
      lines: 50,
      tokens: 200,
      stderr_bytes: 100,
    };

    // Verify all fields are present
    expect('bytes' in metrics).toBe(true);
    expect('lines' in metrics).toBe(true);
    expect('tokens' in metrics).toBe(true);
    expect('stderr_bytes' in metrics).toBe(true);
  });

  it('PipelineStage includes all Rust contract fields', () => {
    const stage: PipelineStage = {
      command: 'grep',
      exit_code: 0,
      output_bytes: 1024,
      skipped: false,
    };

    expect('command' in stage).toBe(true);
    expect('exit_code' in stage).toBe(true);
    expect('output_bytes' in stage).toBe(true);
    expect('skipped' in stage).toBe(true);
  });

  it('Session and TaskSessionInfo expose starting-point selection metadata', () => {
    const fallbackReason = 'no exact Layer-4 image artifact matched the requested starting point';
    const startingPointSelection: NonNullable<Session['startingPointSelection']> = {
      kind: 'image-backed',
      startingPointId: 'sp-m64-selected',
      selectedArtifactIdentity: 'sp-artifact-sha256-m64-selected',
      fallbackReason,
      build: {
        status: 'cache-hit',
        materializationKey: 'materialization-m64-selected',
      },
    };
    const session: Session = {
      id: 'session-123',
      status: 'running',
      createdAt: '2026-01-20T12:00:00Z',
      updatedAt: '2026-01-20T12:00:00Z',
      prompt: 'Run the task',
      vcs: {},
      runtime: { type: 'local' },
      workspace: {
        snapshotProvider: 'cow-overlay',
        snapshotPreference: ['zfs', 'btrfs'],
        mountPath: '/workspace',
      },
      agent: { type: 'codex', version: 'latest' },
      startingPointSelection,
      startingPointFallbackReason: fallbackReason,
      links: {
        self: '/api/v1/sessions/session-123',
        events: '/api/v1/sessions/session-123/events',
        logs: '/api/v1/sessions/session-123/logs',
      },
    };
    const taskSession: TaskSessionInfo = {
      id: session.id,
      status: session.status,
      started_at: session.createdAt,
      startingPointSelection: session.startingPointSelection,
      startingPointFallbackReason: session.startingPointFallbackReason,
    };

    expect(session.startingPointSelection).toEqual(startingPointSelection);
    expect(session.workspace?.snapshotPreference).toEqual(['zfs', 'btrfs']);
    expect(taskSession.startingPointSelection).toEqual(startingPointSelection);
    expect(taskSession.startingPointSelection?.kind).toBe('image-backed');
    expect(taskSession.startingPointSelection?.startingPointId).toBe('sp-m64-selected');
    expect(taskSession.startingPointSelection?.selectedArtifactIdentity).toBe(
      'sp-artifact-sha256-m64-selected',
    );
    expect(taskSession.startingPointSelection?.fallbackReason).toBe(fallbackReason);
    expect(taskSession.startingPointSelection?.build).toEqual({
      status: 'cache-hit',
      materializationKey: 'materialization-m64-selected',
    });
    expect(session.startingPointFallbackReason).toBe(fallbackReason);
    expect(taskSession.startingPointFallbackReason).toBe(fallbackReason);
    expect('startingPointSelection' in session).toBe(true);
    expect('startingPointSelection' in taskSession).toBe(true);
    expect('startingPointFallbackReason' in session).toBe(true);
    expect('startingPointFallbackReason' in taskSession).toBe(true);
  });

  it('SessionUserInputEvent includes all Rust contract fields', () => {
    const event: SessionUserInputEvent = {
      type: 'user_input',
      sessionId: 'session-123',
      content: 'Test content',
      input_type: 'text',
      user_id: 'user-456',
      user_name: 'Test User',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('user_input');
    expect('sessionId' in event).toBe(true);
    expect('content' in event).toBe(true);
    expect('input_type' in event).toBe(true);
    expect('user_id' in event).toBe(true);
    expect('user_name' in event).toBe(true);
    expect('ts' in event).toBe(true);
  });

  it('SessionPlanEntry includes all Rust contract fields', () => {
    const entry: SessionPlanEntry = {
      content: 'Test entry',
      priority: 'high',
      status: 'pending',
    };

    expect('content' in entry).toBe(true);
    expect('priority' in entry).toBe(true);
    expect('status' in entry).toBe(true);
  });

  it('SessionPlanEvent includes all Rust contract fields', () => {
    const event: SessionPlanEvent = {
      type: 'plan',
      sessionId: 'session-123',
      entries: [],
      is_update: false,
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('plan');
    expect('sessionId' in event).toBe(true);
    expect('entries' in event).toBe(true);
    expect('is_update' in event).toBe(true);
    expect('ts' in event).toBe(true);
  });

  it('SessionTurnCompleteEvent includes all Rust contract fields', () => {
    const event: SessionTurnCompleteEvent = {
      type: 'turn_complete',
      sessionId: 'session-123',
      stop_reason: 'end_turn',
      input_tokens: 100,
      output_tokens: 50,
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('turn_complete');
    expect('sessionId' in event).toBe(true);
    expect('stop_reason' in event).toBe(true);
    expect('input_tokens' in event).toBe(true);
    expect('output_tokens' in event).toBe(true);
    expect('ts' in event).toBe(true);
  });

  it('SessionDiffEvent includes all Rust contract fields', () => {
    const event: SessionDiffEvent = {
      type: 'diff',
      sessionId: 'session-123',
      path: '/test.ts',
      tool_execution_id: 'tool-123',
      old_text: 'old',
      new_text: 'new',
      old_text_head: 'head',
      old_text_tail: 'tail',
      new_text_head: 'new head',
      new_text_tail: 'new tail',
      truncated: true,
      full_diff_url: '/api/diff',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('diff');
    expect('sessionId' in event).toBe(true);
    expect('path' in event).toBe(true);
    expect('tool_execution_id' in event).toBe(true);
    expect('old_text' in event).toBe(true);
    expect('new_text' in event).toBe(true);
    expect('old_text_head' in event).toBe(true);
    expect('old_text_tail' in event).toBe(true);
    expect('new_text_head' in event).toBe(true);
    expect('new_text_tail' in event).toBe(true);
    expect('truncated' in event).toBe(true);
    expect('full_diff_url' in event).toBe(true);
    expect('ts' in event).toBe(true);
  });

  it('SessionFileReadEvent includes start_line and end_line fields', () => {
    const event: SessionFileReadEvent = {
      type: 'file_read',
      sessionId: 'session-123',
      file_path: '/test.ts',
      start_line: 1,
      end_line: 100,
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('file_read');
    expect('start_line' in event).toBe(true);
    expect('end_line' in event).toBe(true);
  });

  it('ToolExecutionEvent includes exit_code, output_metrics, and pipeline_stages', () => {
    const event: ToolExecutionEvent = {
      type: 'tool_execution',
      sessionId: 'session-123',
      tool_name: 'bash',
      tool_args: { command: 'test' },
      exit_code: 0,
      output_metrics: { bytes: 100, lines: 10, tokens: 20, stderr_bytes: 0 },
      pipeline_stages: [{ command: 'test', exit_code: 0, output_bytes: 100, skipped: false }],
      ts: '2026-01-20T12:00:00Z',
    };

    expect('exit_code' in event).toBe(true);
    expect('output_metrics' in event).toBe(true);
    expect('pipeline_stages' in event).toBe(true);
  });

  it('SessionErrorEvent includes all Rust contract fields', () => {
    const event: SessionErrorEvent = {
      type: 'error',
      sessionId: 'session-123',
      message: 'Something went wrong',
      ts: '2026-01-20T12:00:00Z',
    };

    expect(event.type).toBe('error');
    expect('sessionId' in event).toBe(true);
    expect('message' in event).toBe(true);
    expect('ts' in event).toBe(true);
  });
});

describe('Voice TTS backend types', () => {
  it('models manager voice descriptor metadata for REST-backed MCP-style wiring', () => {
    const response: ManagerVoiceDescriptorsResponse = {
      schemaVersion: 'manager-voice-descriptors.v1',
      transport: 'rest',
      resources: [
        {
          id: 'surface.desktop',
          name: 'Desktop Surface',
          uriTemplate: 'ah://desktop/windows/{windowId}',
          description: 'Active app/window metadata and approved screen summary references.',
          source: 'desktop',
          consentRequired: true,
        },
      ],
      prompts: [
        {
          id: 'manager.thinking.objective',
          name: 'Thinking Assistant Objective',
          description: 'Bounded background assistant objective template.',
          arguments: ['callId', 'taskId', 'objective'],
          userControlled: true,
        },
      ],
      tools: [
        {
          id: 'manager.context_snapshot.fetch',
          name: 'Fetch Manager Context Snapshot',
          method: 'GET',
          path: '/api/v1/manager/context-snapshot',
          description: 'Fetch policy-filtered context metadata.',
          readOnly: true,
          mutating: false,
          consentRequired: false,
          resourceUriScopes: ['ah://manager/context-snapshot'],
        },
      ],
    };

    expect(response.resources[0]?.consentRequired).toBe(true);
    expect(response.prompts[0]?.arguments).toContain('objective');
    expect(response.tools[0]?.readOnly).toBe(true);
  });

  it('models configured TTS engine availability and voices', () => {
    const response: VoiceTtsBackendsResponse = {
      configSource: 'env:AH_VOICE_REST_CONFIG',
      defaultTtsEngineId: 'fixture-tts',
      engines: [
        {
          id: 'fixture-tts',
          label: 'Fixture TTS',
          availability: 'available',
          requiresModel: false,
          deterministic: true,
          voices: [
            {
              id: 'fixture-voice',
              label: 'Fixture Voice',
              availability: 'available',
            },
          ],
        },
        {
          id: 'piper',
          label: 'Piper',
          availability: 'unavailable',
          reason: 'piper model path is not configured',
          requiresModel: true,
          deterministic: true,
          voices: [
            {
              id: 'piper-model',
              label: 'Piper Model',
              availability: 'unavailable',
              reason: 'piper model path is not configured',
            },
          ],
        },
      ],
    };

    expect(response.engines.map(engine => engine.id)).toEqual(['fixture-tts', 'piper']);
    expect(response.engines[1]?.availability).toBe('unavailable');
    expect(response.engines[1]?.voices[0]?.reason).toContain('piper model');
  });

  it('models TTS preview requests and audio responses', () => {
    const request: VoiceTtsPreviewRequest = {
      backendId: 'fixture-tts',
      voiceId: 'fixture-voice',
      text: 'Preview this voice.',
      sampleRateHz: 16000,
      applyContentAdaptation: true,
    };
    const response: VoiceTtsPreviewResponse = {
      audioBase64: 'UklGRg==',
      contentType: 'audio/wav',
      backendId: request.backendId,
      voiceId: request.voiceId!,
      audioBytes: 44,
      sampleRateHz: 16000,
      durationMs: 250,
      audioBlake3: 'preview-hash',
      text: 'Preview this voice.',
      adapted: true,
    };

    expect(response.backendId).toBe(request.backendId);
    expect(response.contentType).toBe('audio/wav');
    expect(response.audioBytes).toBeGreaterThan(0);
  });
});
