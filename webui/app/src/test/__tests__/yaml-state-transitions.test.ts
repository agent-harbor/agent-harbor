/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * YAML-Driven State Transition Tests
 *
 * Loads YAML scenario files from tests/scenarios/webui-state/ and executes
 * them against LiveStore with TestClock. Each scenario contains a timeline
 * of SSE events and inline `assert` steps that verify LiveStore state at
 * specific points.
 *
 * These tests replace browser-based E2E tests for logic that doesn't need
 * a DOM — SSE event processing, activity row scrolling, tool execution
 * lifecycle, and session status transitions.
 *
 * Architecture:
 * - YAML scenario → ScenarioRunner → onSSEEvent callback → LiveStore
 * - Assert steps → getState() → LiveStore queries → validation
 * - TestClock provides deterministic time for debounce/timing logic
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { loadScenarioSync } from '../scenario-loader';
import { ScenarioRunner } from '../scenario-runner';
import type { ScenarioState } from '../scenario-runner';
import { LiveStore } from '~/state/live-store';
import { createTestRuntime } from '../TestRuntime';
import { resetTestTime } from '@agent-harbor/webui-shared/services/clock';
import { Effect } from 'effect';
import type { Session, SessionEvent } from '~/lib/api';
import * as path from 'node:path';

// Mock SSE manager — required by LiveStore import but not used in these tests.
// The ScenarioRunner injects events directly via store['applySessionEvent'].
vi.mock('~/lib/sse-manager', () => ({
  subscribeToSession: vi.fn(() => () => {}),
  getConnectionStats: vi.fn(() => ({ activeSessions: 0, sessions: [] })),
}));

// Absolute path to webui-state scenario directory.
// __dirname is webui/webui/app/src/test/__tests__, scenarios are at webui/tests/
const SCENARIOS_DIR = path.resolve(__dirname, '../../../../../tests/scenarios/webui-state');

/**
 * Creates a LiveStore initialized with a single running session matching
 * the scenario's sessionStart step. Returns the store and a getState()
 * function suitable for ScenarioRunner assertions.
 */
async function createTestHarness(sessionId: string) {
  await Effect.runPromise(resetTestTime(0));

  const testRuntime = await createTestRuntime({
    mockApiClient: {
      listSessions: vi.fn().mockResolvedValue([]),
      updateDraft: vi.fn().mockResolvedValue({}),
    },
  });

  const store = new LiveStore(testRuntime);

  // Initialize with a running session matching the scenario's sessionStart
  const session: Session = {
    id: sessionId,
    status: 'running',
    createdAt: new Date(0).toISOString(),
    recent_events: [],
    vcs: { repo_url: 'https://github.com/test/repo', branch: 'main' },
    runtime: { type: 'local' },
    agent: { type: 'claude', version: 'latest' },
    links: { self: '', events: '', logs: '' },
    prompt: 'Test task',
  } as any;

  store.initialize({ sessions: [session], drafts: [] });

  // Build getState callback providing all assertion-relevant state
  const getState = (): ScenarioState => ({
    sessions: store.listSessions(),
    drafts: store.listDrafts(),
    activityLines: Object.fromEntries(
      store.listSessions().map(s => [s.id, store.getLiveActivityLines(s.id)]),
    ),
    focusState: store.getFocusState(),
    draftSaveStates: Object.fromEntries(
      store.listDrafts().map(d => [d.id, store.getDraftSaveState(d.id)!]),
    ),
    footerShortcuts: store.getFooterShortcuts(),
  });

  return { store, getState };
}

/**
 * Helper: loads a YAML scenario, wires it to a LiveStore, runs it,
 * and returns the result.
 */
async function runScenario(scenarioFile: string) {
  const scenarioPath = path.join(SCENARIOS_DIR, scenarioFile);
  const scenario = loadScenarioSync(scenarioPath);

  // Extract sessionId from the scenario's sessionStart step
  const sessionStartStep = scenario.timeline.find(
    (step): step is { sessionStart: { sessionId: string } } => 'sessionStart' in step,
  );
  const sessionId = sessionStartStep?.sessionStart.sessionId ?? 'unknown';

  const { store, getState } = await createTestHarness(sessionId);

  const runner = new ScenarioRunner(scenario, {
    onSSEEvent: (sid, event) => {
      // Access private method via bracket notation — same pattern as
      // existing tests in e2e-scenario-tests.test.ts
      store['applySessionEvent'](sid, event as unknown as SessionEvent);
    },
    getState,
  });

  return runner.execute();
}

describe('YAML State Transition Tests', () => {
  beforeEach(async () => {
    await Effect.runPromise(resetTestTime(0));
  });

  describe('Thinking Activity Rows', () => {
    it('scrolls activity rows when more than 3 thinking events arrive', async () => {
      const result = await runScenario('thinking_activity_rows.yaml');

      expect(result.success).toBe(true);
      expect(result.failures).toEqual([]);
      // Scenario has 5 assert steps (one after each thinking event)
      expect(result.events.length).toBeGreaterThan(0);
    });
  });

  describe('Tool Execution with Last Line', () => {
    it('tracks tool start, last_line updates, and completion', async () => {
      const result = await runScenario('tool_with_last_line.yaml');

      expect(result.success).toBe(true);
      expect(result.failures).toEqual([]);
    });
  });

  describe('File Edit Activity', () => {
    it('produces formatted activity rows for file edits', async () => {
      const result = await runScenario('file_edit_activity.yaml');

      expect(result.success).toBe(true);
      expect(result.failures).toEqual([]);
    });
  });

  describe('Mixed Event Scrolling', () => {
    it('scrolls across different event types (thinking + tool + file)', async () => {
      const result = await runScenario('mixed_event_scrolling.yaml');

      expect(result.success).toBe(true);
      expect(result.failures).toEqual([]);
    });
  });

  describe('Session Lifecycle', () => {
    it('handles session cancellation via userCancelSession', async () => {
      const result = await runScenario('session_lifecycle.yaml');

      expect(result.success).toBe(true);
      expect(result.failures).toEqual([]);
    });
  });

  describe('Determinism', () => {
    it('produces identical results across 10 consecutive runs', async () => {
      // Run the most complex scenario (mixed events) 10 times
      // to verify TestClock determinism
      const results: boolean[] = [];

      for (let i = 0; i < 10; i++) {
        const result = await runScenario('mixed_event_scrolling.yaml');
        results.push(result.success);
      }

      expect(results).toHaveLength(10);
      expect(results.every(s => s === true)).toBe(true);
    });
  });
});
