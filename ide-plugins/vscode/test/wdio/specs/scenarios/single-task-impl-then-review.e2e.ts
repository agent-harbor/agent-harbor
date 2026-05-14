/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  allSidebarTaskHistory,
  postSingleTaskScenario,
  singleTaskScenario,
  waitFor,
  waitForTaskActivity,
  type PostedScenarioTask,
} from '../../helpers/scenario';
import { AgentHarborSidebar, type SidebarSnapshot } from '../../helpers/webview';
import { waitForStatusBarText } from '../../helpers/workbench';

describe('Agent Harbor sidebar single-task scenario', () => {
  let task: PostedScenarioTask | undefined;

  afterEach(async () => {
    await task?.llmMock.stop();
    task = undefined;
  });

  it('renders the active task, activity timeline, modified files, and terminal state from daemon REST/SSE/history', async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 5000);
    const sidebar = await AgentHarborSidebar.open();
    task = await postSingleTaskScenario('single-task-impl-then-review');

    await sidebar.waitForTask(singleTaskScenario.taskAssertionId);
    await sidebar.clickTask(singleTaskScenario.taskAssertionId);
    await sidebar.waitForStatus(singleTaskScenario.taskAssertionId, 'running', 15_000);

    await waitForTaskActivity(task.taskId, 15_000);
    await sidebar.waitForStatus(singleTaskScenario.taskAssertionId, 'completed', 15_000);
    await sidebar.waitForTimelineText(singleTaskScenario.expectedFile, 15_000);

    const matched = await waitFor<{
      ui: SidebarSnapshot;
      daemon: Awaited<ReturnType<typeof allSidebarTaskHistory>>;
    }>(
      async () => {
        const state = await sidebar.state();
        const daemonState = await allSidebarTaskHistory(singleTaskScenario.taskAssertionId);
        const daemonSessionIds = new Set(daemonState.sessions.map(session => session.id));
        const daemonHistoryJson = JSON.stringify(daemonState.histories);
        const timelineText = state.timelineCards.map(card => card.text).join('\n');
        const hasExpectedFile = state.modifiedFiles.includes(singleTaskScenario.expectedFile);
        const hasDaemonEvents = state.timelineEventCount === daemonState.totalEvents;
        const hasTimelineCards = state.timelineCards.length > 0;
        const cardsBelongToDaemonSessions = state.timelineCards.every(card =>
          daemonSessionIds.has(card.sessionId),
        );
        const snippetsAgree = singleTaskScenario.expectedSnippets.every(
          snippet => timelineText.includes(snippet) && daemonHistoryJson.includes(snippet),
        );
        return hasExpectedFile &&
          hasDaemonEvents &&
          hasTimelineCards &&
          cardsBelongToDaemonSessions &&
          snippetsAgree
          ? { ui: state, daemon: daemonState }
          : undefined;
      },
      15_000,
      'sidebar state to exactly match daemon REST/SSE/history',
    );

    const { ui, daemon: latestDaemonState } = matched;
    const daemonSessionIds = new Set(latestDaemonState.sessions.map(session => session.id));
    const daemonHistoryJson = JSON.stringify(latestDaemonState.histories);
    const timelineText = ui.timelineCards.map(card => card.text).join('\n');
    const timelineIds = ui.timelineCards.map(card => card.id);

    expect(ui.taskIds).toContain(singleTaskScenario.taskAssertionId);
    expect(ui.selectedTaskId).toBe(singleTaskScenario.taskAssertionId);
    expect(ui.selectedSessionId.length).toBeGreaterThan(0);
    expect(daemonSessionIds.has(ui.selectedSessionId)).toBe(true);
    expect(ui.focusedTitle).toContain(singleTaskScenario.title);
    expect(ui.focusedStatus).toBe('completed');
    expect(ui.modifiedFiles).toContain(singleTaskScenario.expectedFile);
    expect(ui.timelineEventCount).toBe(latestDaemonState.totalEvents);
    expect(ui.sseEventCount).toBeGreaterThan(0);
    expect(ui.timelineCards.every(card => daemonSessionIds.has(card.sessionId))).toBe(true);
    expect(ui.timelineCards.map(card => card.type)).toEqual(
      expect.arrayContaining(['edited', 'thought', 'tool_use', 'tool_result']),
    );
    expect(timelineText).toContain(singleTaskScenario.expectedFile);
    expect(daemonHistoryJson).toContain(singleTaskScenario.expectedFile);
    for (const snippet of singleTaskScenario.expectedSnippets) {
      expect(timelineText).toContain(snippet);
      expect(daemonHistoryJson).toContain(snippet);
    }
    expect(new Set(timelineIds).size).toBe(timelineIds.length);

    await writeEvidence('m5_single_task_impl_then_review_sidebar', {
      taskId: task.taskId,
      taskAssertionId: singleTaskScenario.taskAssertionId,
      workspacePath: task.workspacePath,
      llmMockRequestLogPath: task.llmMock.requestLogPath,
      daemon: latestDaemonState,
      sidebar: ui,
    });
  });
});
