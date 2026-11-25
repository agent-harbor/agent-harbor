/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Sub-Agent Card ViewModel Tests
 *
 * Pure unit tests for the sub-agent card ViewModel:
 * - deriveSubAgentStatus: status derivation from accumulated events
 * - summarizeLatestActivity: human-readable activity summary
 * - formatActivityLines: 3-line activity display
 * - SubAgentCardVM: class lifecycle and state management
 *
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import type { SessionEvent } from '@agent-harbor/rest-client';
import {
  deriveSubAgentStatus,
  summarizeLatestActivity,
  formatActivityLines,
  SubAgentCardVM,
} from '@agent-harbor/webui-shared/viewmodel/sub-agent-card-vm';

// =============================================================================
// Test Fixtures
// =============================================================================

function makeEvent(overrides: Partial<SessionEvent> & { type: string }): SessionEvent {
  return {
    ts: '2025-01-01T00:00:00Z',
    ...overrides,
  } as SessionEvent;
}

function makeThoughtEvent(thought: string): SessionEvent {
  return makeEvent({ type: 'thinking', thought } as any);
}

function makeToolUseEvent(toolName: string): SessionEvent {
  return makeEvent({ type: 'tool_execution', tool_name: toolName } as any);
}

function makeFileEditEvent(filePath: string): SessionEvent {
  return makeEvent({ type: 'file_edit', file_path: filePath } as any);
}

function makeFileReadEvent(filePath: string): SessionEvent {
  return makeEvent({ type: 'file_read', file_path: filePath } as any);
}

function makeLlmRequestEvent(model: string): SessionEvent {
  return makeEvent({ type: 'llm_request', model, timestamp: Date.now() } as any);
}

function makeStatusEvent(status: string): SessionEvent {
  return makeEvent({ type: 'status', status } as any);
}

// =============================================================================
// deriveSubAgentStatus
// =============================================================================

describe('deriveSubAgentStatus', () => {
  it('returns spawned for empty events', () => {
    expect(deriveSubAgentStatus([])).toBe('spawned');
  });

  it('returns running when events exist but no terminal status', () => {
    const events = [makeThoughtEvent('thinking...'), makeToolUseEvent('bash')];
    expect(deriveSubAgentStatus(events)).toBe('running');
  });

  it('returns completed when last event is status=completed', () => {
    const events = [makeThoughtEvent('done'), makeStatusEvent('completed')];
    expect(deriveSubAgentStatus(events)).toBe('completed');
  });

  it('returns failed when last event is status=failed', () => {
    const events = [makeThoughtEvent('oops'), makeStatusEvent('failed')];
    expect(deriveSubAgentStatus(events)).toBe('failed');
  });

  it('returns failed when last event is status=cancelled', () => {
    const events = [makeStatusEvent('cancelled')];
    expect(deriveSubAgentStatus(events)).toBe('failed');
  });

  it('returns running when status event is not last', () => {
    const events = [makeStatusEvent('completed'), makeThoughtEvent('still going')];
    expect(deriveSubAgentStatus(events)).toBe('running');
  });
});

// =============================================================================
// summarizeLatestActivity
// =============================================================================

describe('summarizeLatestActivity', () => {
  it('returns Starting... for empty events', () => {
    expect(summarizeLatestActivity([])).toBe('Starting...');
  });

  it('summarizes thought events', () => {
    const result = summarizeLatestActivity([makeThoughtEvent('analyzing the code')]);
    expect(result).toBe('Thinking: analyzing the code');
  });

  it('truncates long thought text', () => {
    const longThought = 'a'.repeat(100);
    const result = summarizeLatestActivity([makeThoughtEvent(longThought)]);
    expect(result).toContain('...');
    expect(result.length).toBeLessThan(80);
  });

  it('summarizes tool_use events', () => {
    const result = summarizeLatestActivity([makeToolUseEvent('grep')]);
    expect(result).toBe('Using: grep');
  });

  it('summarizes file_edit events', () => {
    const result = summarizeLatestActivity([makeFileEditEvent('src/main.ts')]);
    expect(result).toBe('Editing: src/main.ts');
  });

  it('summarizes unknown event types', () => {
    const result = summarizeLatestActivity([makeEvent({ type: 'some_custom_type' } as any)]);
    expect(result).toBe('some custom type');
  });
});

// =============================================================================
// formatActivityLines
// =============================================================================

describe('formatActivityLines', () => {
  it('returns 3 empty strings for empty events', () => {
    const lines = formatActivityLines([]);
    expect(lines).toEqual(['', '', '']);
    expect(lines).toHaveLength(3);
  });

  it('pads to 3 lines when only 1 meaningful event', () => {
    const lines = formatActivityLines([makeThoughtEvent('hello')]);
    expect(lines).toHaveLength(3);
    expect(lines[0]).toBe('Thinking: hello');
    expect(lines[1]).toBe('');
    expect(lines[2]).toBe('');
  });

  it('shows last 3 meaningful events from 5 events', () => {
    const events = [
      makeThoughtEvent('first'),
      makeFileEditEvent('a.ts'),
      makeToolUseEvent('bash'),
      makeFileReadEvent('b.ts'),
      makeLlmRequestEvent('claude-4'),
    ];
    const lines = formatActivityLines(events);
    expect(lines).toHaveLength(3);
    // Should be the last 3 meaningful events
    expect(lines[0]).toContain('bash');
    expect(lines[1]).toContain('b.ts');
    expect(lines[2]).toContain('Claude 4');
  });

  it('filters out non-meaningful events', () => {
    const events = [
      makeStatusEvent('running'),
      makeThoughtEvent('thinking'),
      makeEvent({ type: 'user_input' } as any),
    ];
    const lines = formatActivityLines(events);
    expect(lines).toHaveLength(3);
    // Only thought is meaningful
    expect(lines[0]).toBe('Thinking: thinking');
    expect(lines[1]).toBe('');
    expect(lines[2]).toBe('');
  });
});

// =============================================================================
// SubAgentCardVM
// =============================================================================

describe('SubAgentCardVM', () => {
  it('constructs with correct identity', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-session-1');
    expect(vm.subAgentId).toBe('sub-1');
    expect(vm.parentSessionId).toBe('parent-session-1');
  });

  it('starts with zero events', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    expect(vm.eventCount).toBe(0);
    expect(vm.status).toBe('spawned');
    expect(vm.latestActivity).toBe('Starting...');
    expect(vm.isActive).toBe(true);
  });

  it('addEvent increments count', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    vm.addEvent(makeThoughtEvent('hello'));
    expect(vm.eventCount).toBe(1);
    vm.addEvent(makeToolUseEvent('grep'));
    expect(vm.eventCount).toBe(2);
  });

  it('status transitions from spawned to running on first event', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    expect(vm.status).toBe('spawned');
    vm.addEvent(makeThoughtEvent('start'));
    expect(vm.status).toBe('running');
  });

  it('status transitions to completed', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    vm.addEvent(makeThoughtEvent('working'));
    expect(vm.status).toBe('running');
    vm.addEvent(makeStatusEvent('completed'));
    expect(vm.status).toBe('completed');
    expect(vm.isActive).toBe(false);
  });

  it('status transitions to failed', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    vm.addEvent(makeThoughtEvent('trying'));
    vm.addEvent(makeStatusEvent('failed'));
    expect(vm.status).toBe('failed');
    expect(vm.isActive).toBe(false);
  });

  it('latestActivity updates with each event', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    expect(vm.latestActivity).toBe('Starting...');
    vm.addEvent(makeThoughtEvent('analyzing'));
    expect(vm.latestActivity).toBe('Thinking: analyzing');
    vm.addEvent(makeToolUseEvent('grep'));
    expect(vm.latestActivity).toBe('Using: grep');
  });

  it('activityLines populated with meaningful events', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    vm.addEvent(makeThoughtEvent('step 1'));
    vm.addEvent(makeFileEditEvent('foo.ts'));
    const lines = vm.activityLines;
    expect(lines).toHaveLength(3);
    expect(lines[0]).toBe('Thinking: step 1');
    expect(lines[1]).toBe('Editing: foo.ts');
    expect(lines[2]).toBe('');
  });

  it('isActive is true for spawned and running', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    expect(vm.isActive).toBe(true); // spawned
    vm.addEvent(makeThoughtEvent('go'));
    expect(vm.isActive).toBe(true); // running
  });

  it('isActive is false for completed and failed', () => {
    const vm1 = new SubAgentCardVM('sub-1', 'parent-1');
    vm1.addEvent(makeStatusEvent('completed'));
    expect(vm1.isActive).toBe(false);

    const vm2 = new SubAgentCardVM('sub-2', 'parent-1');
    vm2.addEvent(makeStatusEvent('failed'));
    expect(vm2.isActive).toBe(false);
  });

  it('allEvents returns the accumulated events', () => {
    const vm = new SubAgentCardVM('sub-1', 'parent-1');
    const e1 = makeThoughtEvent('a');
    const e2 = makeToolUseEvent('b');
    vm.addEvent(e1);
    vm.addEvent(e2);
    expect(vm.allEvents).toHaveLength(2);
    expect(vm.allEvents[0]).toBe(e1);
    expect(vm.allEvents[1]).toBe(e2);
  });
});
