/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the per-iteration / per-milestone meta-review metrics
 * extractor (Enhancement 3 v1).
 */

import { describe, it, expect, beforeEach, afterEach } from 'vitest';
import { mkdtemp, rm, readFile } from 'node:fs/promises';
import * as path from 'node:path';
import * as os from 'node:os';

import {
  computeMetrics,
  renderMetricsSection,
  appendProcessObservation,
  PROCESS_OBSERVATIONS_RELATIVE_PATH,
  type TranscriptEvent,
} from '../src/meta-review.js';

describe('computeMetrics', () => {
  it('returns zero-ish metrics for an empty transcript', () => {
    const m = computeMetrics({
      iterationId: '1.1',
      sessionId: 'sess-empty',
      finalStatus: 'completed',
      events: [],
    });

    expect(m.totalEvents).toBe(0);
    expect(m.durationMs).toBe(0);
    expect(m.firstToolCallMs).toBeUndefined();
    expect(m.firstEditMs).toBeUndefined();
    expect(m.firstBuildOrTestMs).toBeUndefined();
    expect(m.toolCallsByName).toEqual({});
  });

  it('computes wall-clock duration from numeric timestamps', () => {
    const events: TranscriptEvent[] = [
      { type: 'message', timestamp: 1000 },
      { type: 'message', timestamp: 5000 },
      { type: 'status', timestamp: 5500 },
    ];
    const m = computeMetrics({
      iterationId: '1.1',
      sessionId: 's1',
      finalStatus: 'completed',
      events,
    });
    expect(m.durationMs).toBe(4500);
    expect(m.totalEvents).toBe(3);
  });

  it('parses ISO timestamps and computes first-tool/first-edit/first-build offsets', () => {
    const t0 = '2026-05-01T12:00:00.000Z';
    const events: TranscriptEvent[] = [
      { type: 'session_start', timestamp: t0 },
      { type: 'message', timestamp: '2026-05-01T12:00:05.000Z' },
      { type: 'tool_call', name: 'Read', timestamp: '2026-05-01T12:00:10.000Z' },
      { type: 'tool_call', name: 'Edit', timestamp: '2026-05-01T12:00:15.000Z' },
      { type: 'tool_call', name: 'Bash', timestamp: '2026-05-01T12:00:20.000Z' },
    ];
    const m = computeMetrics({
      iterationId: '1.1',
      sessionId: 's1',
      finalStatus: 'completed',
      events,
    });
    expect(m.firstToolCallMs).toBe(10_000);
    expect(m.firstEditMs).toBe(15_000);
    // 'Bash' is not a build/test pattern by itself; first build/test stays undefined
    // unless name matches build|test|cargo|...
    expect(m.firstBuildOrTestMs).toBeUndefined();
  });

  it('detects build/test commands by tool name substring', () => {
    const t0 = 1000;
    const events: TranscriptEvent[] = [
      { type: 'tool_call', name: 'Read', timestamp: t0 },
      { type: 'tool_call', name: 'Bash', timestamp: t0 + 1000 },
      { type: 'tool_call', name: 'cargo build', timestamp: t0 + 2000 },
    ];
    const m = computeMetrics({
      iterationId: '1.1',
      sessionId: 's1',
      finalStatus: 'completed',
      events,
    });
    expect(m.firstBuildOrTestMs).toBe(2000);
  });

  it('counts failed tool calls when ok=false or error present', () => {
    const events: TranscriptEvent[] = [
      { type: 'tool_call', name: 'Read', ok: true, timestamp: 0 },
      { type: 'tool_call', name: 'Read', ok: false, timestamp: 100 },
      { type: 'tool_call', name: 'Bash', error: 'permission denied', timestamp: 200 },
    ];
    const m = computeMetrics({
      iterationId: '1.1',
      sessionId: 's1',
      finalStatus: 'completed',
      events,
    });
    expect(m.toolCallsByName['Read']).toBe(2);
    expect(m.failedToolCallsByName['Read']).toBe(1);
    expect(m.failedToolCallsByName['Bash']).toBe(1);
  });

  it('counts events by their type field even for unknown types', () => {
    const events: TranscriptEvent[] = [{ type: 'foo' }, { type: 'foo' }, { type: 'bar' }];
    const m = computeMetrics({
      iterationId: '1.1',
      sessionId: 's1',
      finalStatus: 'completed',
      events,
    });
    expect(m.eventCountsByType['foo']).toBe(2);
    expect(m.eventCountsByType['bar']).toBe(1);
  });
});

describe('renderMetricsSection', () => {
  it('produces a Markdown block with the iteration id as a level-2 heading', () => {
    const text = renderMetricsSection({
      iterationId: '1.5',
      sessionId: 'sess-abc',
      totalEvents: 42,
      durationMs: 12_345,
      finalStatus: 'completed',
      eventCountsByType: { message: 30, tool_call: 12 },
      toolCallsByName: { Read: 8, Edit: 4 },
      failedToolCallsByName: { Read: 1 },
      firstToolCallMs: 1500,
      firstEditMs: 4000,
      firstBuildOrTestMs: 9000,
    });
    expect(text).toContain('## 1.5');
    expect(text).toContain('Final status: `completed`');
    expect(text).toContain('Time to first tool call');
    expect(text).toContain('Time to first edit');
    expect(text).toContain('Tool calls (top 10)');
    expect(text).toContain('`Read`: 8');
    expect(text).toContain('1 failed');
    expect(text).toContain('Failed tool calls');
  });

  it('omits time-to-first lines when undefined', () => {
    const text = renderMetricsSection({
      iterationId: '1.1',
      sessionId: 's1',
      totalEvents: 0,
      durationMs: 0,
      finalStatus: 'unknown',
      eventCountsByType: {},
      toolCallsByName: {},
      failedToolCallsByName: {},
    });
    expect(text).not.toContain('Time to first tool call');
    expect(text).not.toContain('Time to first edit');
    expect(text).not.toContain('Time to first build/test');
  });
});

describe('appendProcessObservation', () => {
  let workspace: string;

  beforeEach(async () => {
    workspace = await mkdtemp(path.join(os.tmpdir(), 'process-obs-test-'));
  });

  afterEach(async () => {
    await rm(workspace, { recursive: true, force: true });
  });

  it('creates the file with a preamble on first append, then appends thereafter', async () => {
    await appendProcessObservation(workspace, {
      iterationId: '1.1',
      sessionId: 's1',
      totalEvents: 5,
      durationMs: 2000,
      finalStatus: 'completed',
      eventCountsByType: { tool_call: 5 },
      toolCallsByName: { Read: 5 },
      failedToolCallsByName: {},
    });

    let content = await readFile(path.join(workspace, PROCESS_OBSERVATIONS_RELATIVE_PATH), 'utf8');
    expect(content).toContain('# Process Observations');
    expect(content).toContain('## 1.1');

    await appendProcessObservation(workspace, {
      iterationId: '1.2',
      sessionId: 's2',
      totalEvents: 10,
      durationMs: 5000,
      finalStatus: 'completed',
      eventCountsByType: { tool_call: 10 },
      toolCallsByName: { Edit: 10 },
      failedToolCallsByName: {},
    });
    content = await readFile(path.join(workspace, PROCESS_OBSERVATIONS_RELATIVE_PATH), 'utf8');
    expect(content).toContain('## 1.1');
    expect(content).toContain('## 1.2');
    // Preamble should appear exactly once
    const preambleCount = (content.match(/# Process Observations/g) ?? []).length;
    expect(preambleCount).toBe(1);
  });
});
