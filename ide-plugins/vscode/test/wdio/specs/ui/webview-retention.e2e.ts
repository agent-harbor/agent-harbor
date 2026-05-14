/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  allSidebarTaskHistory,
  postSingleTaskScenario,
  singleTaskScenario,
  waitFor,
  waitForAdditionalSidebarTaskEvents,
  waitForTaskActivity,
  type PostedScenarioTask,
} from '../../helpers/scenario';
import { AgentHarborSidebar, type SidebarSnapshot } from '../../helpers/webview';
import { waitForStatusBarText } from '../../helpers/workbench';

describe('Agent Harbor sidebar webview retention', () => {
  let task: PostedScenarioTask | undefined;

  afterEach(async () => {
    await task?.llmMock.stop();
    task = undefined;
  });

  it('retains focus and scroll while hidden without missing or duplicating task events', async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 5000);
    const sidebar = await AgentHarborSidebar.open();
    const retainedTaskId = 'ide-task-retention-focused';
    task = await postSingleTaskScenario('webview-retention-focused', {
      taskAssertionId: retainedTaskId,
      title: 'Retention focused task',
    });

    await sidebar.waitForTask(retainedTaskId);
    await sidebar.clickTask(retainedTaskId);
    await sidebar.waitForStatus(retainedTaskId, 'running', 15_000);
    await waitFor(
      async () => ((await sidebar.state()).timelineCards.length > 1 ? true : undefined),
      15_000,
      'enough rendered timeline cards to exercise scroll retention',
    );
    await sidebar.scrollTimeline(64);

    const before = await waitFor<SidebarSnapshot>(
      async () => {
        const state = await sidebar.state();
        return state.selectedTaskId === retainedTaskId &&
          state.selectedSessionId &&
          state.scrollTop > 0
          ? state
          : undefined;
      },
      15_000,
      'focused, scrolled sidebar task before hiding',
    );

    await browser.executeWorkbench(async vscode => {
      try {
        await vscode.commands.executeCommand('workbench.view.explorer');
      } catch (error) {
        return { error: error instanceof Error ? error.message : String(error) };
      }
      return null;
    });

    const hiddenEvents = await waitForAdditionalSidebarTaskEvents(
      retainedTaskId,
      before.timelineEventCount,
      15_000,
    );
    const terminalState = await waitForTaskActivity(task.taskId, 15_000);

    const restored = await AgentHarborSidebar.open();
    await restored.waitForTask(retainedTaskId);
    await restored.waitForStatus(retainedTaskId, 'completed', 15_000);
    const matched = await waitFor<{
      after: SidebarSnapshot;
      daemon: Awaited<ReturnType<typeof allSidebarTaskHistory>>;
    }>(
      async () => {
        const state = await restored.state();
        const daemonState = await allSidebarTaskHistory(retainedTaskId);
        const timelineIds = state.timelineCards.map(card => card.id);
        const historyExactlyMatchesDaemon = state.timelineEventCount === daemonState.totalEvents;
        const noDuplicateCards = new Set(timelineIds).size === timelineIds.length;
        const focusSurvived =
          state.selectedTaskId === retainedTaskId &&
          state.selectedSessionId === before.selectedSessionId;
        return focusSurvived && historyExactlyMatchesDaemon && noDuplicateCards
          ? { after: state, daemon: daemonState }
          : undefined;
      },
      15_000,
      'retained sidebar state with exact daemon event history after returning from a hidden webview',
    );

    const { after, daemon } = matched;
    const timelineIds = after.timelineCards.map(card => card.id);
    expect(after.selectedTaskId).toBe(retainedTaskId);
    expect(after.selectedSessionId).toBe(before.selectedSessionId);
    expect(after.scrollTop).toBe(before.scrollTop);
    expect(after.timelineEventCount).toBeGreaterThan(before.timelineEventCount);
    expect(after.timelineEventCount).toBe(daemon.totalEvents);
    expect(hiddenEvents.totalEvents).toBeGreaterThan(before.timelineEventCount);
    expect(terminalState.totalEvents).toBeLessThanOrEqual(daemon.totalEvents);
    expect(new Set(timelineIds).size).toBe(timelineIds.length);
    expect(after.modifiedFiles).toContain(singleTaskScenario.expectedFile);

    await writeEvidence('m5_webview_retention', {
      taskId: task.taskId,
      retainedTaskId,
      workspacePath: task.workspacePath,
      llmMockRequestLogPath: task.llmMock.requestLogPath,
      before,
      hiddenEvents,
      terminalState,
      daemon,
      after,
    });
  });
});
