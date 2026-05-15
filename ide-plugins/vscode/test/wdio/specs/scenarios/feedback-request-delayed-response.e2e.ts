/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  allTaskHistory,
  configureNewTaskDefaults,
  createFeedbackRequest,
  daemonBaseUrl,
  feedbackDelayedScenario,
  installFeedbackGateScript,
  LlmMockServer,
  listFeedback,
  mockAgentLaunchSettings,
  openWorkspaceFolder,
  prepareGitWorkspace,
  scenarioFilePath,
  waitFor,
  writeFeedbackGateConfig,
} from '../../helpers/scenario';
import { AgentHarborSidebar } from '../../helpers/webview';
import { refreshDaemonStatus, waitForStatusBarText } from '../../helpers/workbench';

describe('Agent Harbor sidebar feedback delayed scenario', () => {
  let llmMock: LlmMockServer | undefined;

  afterEach(async () => {
    await llmMock?.stop();
    llmMock = undefined;
  });

  it('keeps feedback pending before reply and completes only after the editor response', async function () {
    this.timeout(100_000);
    await waitForStatusBarText('AH ● connected', 5000);

    const selectedScenarioPath = scenarioFilePath(feedbackDelayedScenario.scenarioFile);
    const workspace = await prepareGitWorkspace('feedback-request-delayed-response');
    await installFeedbackGateScript(workspace.root);
    await openWorkspaceFolder(workspace.root);
    llmMock = await LlmMockServer.start('feedback-request-delayed-response', selectedScenarioPath);
    const launch = await mockAgentLaunchSettings(
      'feedback-request-delayed-response',
      llmMock,
      selectedScenarioPath,
    );
    await configureNewTaskDefaults(daemonBaseUrl(), launch);
    await refreshDaemonStatus();
    await waitForStatusBarText('AH ● connected', 5000);

    const sidebar = await AgentHarborSidebar.open();
    await sidebar.clickNewTask();
    await sidebar.waitForNewTaskDefaults();
    await sidebar.fillNewTaskPrompt(feedbackDelayedScenario.prompt);
    await waitFor(
      async () => ((await sidebar.newTaskForm()).canSubmit ? true : undefined),
      5000,
      'new task submit button to become enabled for delayed feedback scenario',
    );
    await sidebar.submitNewTask();

    const created = await waitFor(
      async () => {
        const state = await sidebar.state();
        return state.mode === 'timeline' && state.selectedTaskId ? state : undefined;
      },
      15_000,
      'sidebar to focus created delayed feedback task',
    );
    const taskId = created.selectedTaskId;
    await sidebar.waitForTask(taskId);
    await sidebar.clickTask(taskId);

    const selectedBeforeFeedback = await waitFor(
      async () => {
        const state = await sidebar.state();
        return state.selectedSessionId && state.focusedStatus !== 'completed' ? state : undefined;
      },
      10_000,
      'running delayed feedback task before creating feedback request',
    );
    const feedbackRequest = await createFeedbackRequest(taskId, {
      type: 'question',
      question: 'Approve after checking the diff?',
      sessionId: selectedBeforeFeedback.selectedSessionId,
    });
    await writeFeedbackGateConfig(workspace.root, 'delayed-response-gate', {
      taskId,
      feedbackId: feedbackRequest.id,
      expectedText: feedbackDelayedScenario.responseText,
      timeoutMs: 9_500,
    });

    await sidebar.waitForFeedback(feedbackRequest.id, 'Approve after checking the diff?', 15_000);
    const pendingObservedAt = Date.now();
    const initialPendingState = await sidebar.state();
    expect(initialPendingState.pendingFeedbackTaskIds).toContain(taskId);
    expect(initialPendingState.focusedStatus).not.toBe('completed');

    await sidebar.enableMultiLineReply();
    const multiLineState = await sidebar.state();
    expect(multiLineState.replyRows).toBe(4);

    await browser.pause(5_250);

    const pendingState = await sidebar.state();
    const pendingFeedback = await listFeedback(taskId);
    expect(Date.now() - pendingObservedAt).toBeGreaterThanOrEqual(5_000);
    expect(pendingState.pendingFeedbackTaskIds).toContain(taskId);
    expect(pendingState.focusedStatus).not.toBe('completed');
    expect(
      pendingFeedback.items.some(
        item => item.id === feedbackRequest.id && item.status === 'pending',
      ),
    ).toBe(true);

    await sidebar.submitReply(feedbackDelayedScenario.responseText);

    const matched = await waitFor(
      async () => {
        const state = await sidebar.state();
        const feedback = await listFeedback(taskId);
        const daemonState = await allTaskHistory(taskId);
        const historyJson = JSON.stringify(daemonState.histories);
        const answered = feedback.items.some(
          item =>
            item.id === feedbackRequest.id &&
            item.status === 'answered' &&
            JSON.stringify(item.response).includes(feedbackDelayedScenario.responseText),
        );
        return answered &&
          historyJson.includes('feedback_responded') &&
          historyJson.includes('m7-feedback-gate answered') &&
          historyJson.includes(feedbackDelayedScenario.responseText) &&
          state.focusedStatus === 'completed'
          ? { state, feedback, daemonState }
          : undefined;
      },
      25_000,
      'delayed feedback response history and completed task state',
    );

    expect(matched.state.focusedStatus).toBe('completed');
    expect(JSON.stringify(matched.daemonState.histories)).toContain('feedback_responded');
    expect(JSON.stringify(matched.daemonState.histories)).toContain('m7-feedback-gate answered');
    expect(JSON.stringify(matched.daemonState.histories)).toContain(
      feedbackDelayedScenario.responseText,
    );

    await writeEvidence('m7_feedback_request_delayed_response_sidebar', {
      taskId,
      taskAssertionId: feedbackDelayedScenario.taskAssertionId,
      workspace,
      llmMockRequestLogPath: llmMock.requestLogPath,
      feedbackId: feedbackRequest.id,
      pendingState,
      feedback: matched.feedback,
      daemon: matched.daemonState,
      sidebar: matched.state,
    });
  });
});
