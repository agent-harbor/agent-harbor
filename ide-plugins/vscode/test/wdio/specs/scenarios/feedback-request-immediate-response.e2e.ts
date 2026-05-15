/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  allTaskHistory,
  configureNewTaskDefaults,
  createFeedbackRequest,
  daemonBaseUrl,
  feedbackImmediateScenario,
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

describe('Agent Harbor sidebar feedback immediate scenario', () => {
  let llmMock: LlmMockServer | undefined;

  afterEach(async () => {
    await llmMock?.stop();
    llmMock = undefined;
  });

  it('surfaces a pending feedback request and submits the reply through the VS Code REST bridge', async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 5000);

    const selectedScenarioPath = scenarioFilePath(feedbackImmediateScenario.scenarioFile);
    const workspace = await prepareGitWorkspace('feedback-request-immediate-response');
    await installFeedbackGateScript(workspace.root);
    await openWorkspaceFolder(workspace.root);
    llmMock = await LlmMockServer.start(
      'feedback-request-immediate-response',
      selectedScenarioPath,
    );
    const launch = await mockAgentLaunchSettings(
      'feedback-request-immediate-response',
      llmMock,
      selectedScenarioPath,
    );
    await configureNewTaskDefaults(daemonBaseUrl(), launch);
    await refreshDaemonStatus();
    await waitForStatusBarText('AH ● connected', 5000);

    const sidebar = await AgentHarborSidebar.open();
    await sidebar.clickNewTask();
    await sidebar.waitForNewTaskDefaults();
    await sidebar.fillNewTaskPrompt(feedbackImmediateScenario.prompt);
    await waitFor(
      async () => ((await sidebar.newTaskForm()).canSubmit ? true : undefined),
      5000,
      'new task submit button to become enabled for feedback scenario',
    );
    await sidebar.submitNewTask();

    const created = await waitFor(
      async () => {
        const state = await sidebar.state();
        return state.mode === 'timeline' && state.selectedTaskId ? state : undefined;
      },
      15_000,
      'sidebar to focus created feedback task',
    );
    const taskId = created.selectedTaskId;
    await sidebar.waitForTask(taskId);
    await sidebar.clickTask(taskId);
    await sidebar.waitForTimelineText(feedbackImmediateScenario.feedbackId, 20_000);

    const selectedBeforeFeedback = await sidebar.state();
    const feedbackRequest = await createFeedbackRequest(taskId, {
      type: 'confirmation',
      question: 'Approve the immediate feedback request?',
      sessionId: selectedBeforeFeedback.selectedSessionId,
    });
    await writeFeedbackGateConfig(workspace.root, 'immediate-response-gate', {
      taskId,
      feedbackId: feedbackRequest.id,
      expectedText: feedbackImmediateScenario.responseText,
      timeoutMs: 9_500,
    });

    await sidebar.waitForFeedback(
      feedbackRequest.id,
      'Approve the immediate feedback request?',
      15_000,
    );
    const quickActionState = await sidebar.state();
    expect(quickActionState.replyRows).toBe(1);
    expect(quickActionState.pendingFeedbackTaskIds).toContain(taskId);
    expect(quickActionState.focusedStatus).not.toBe('completed');
    expect(quickActionState.quickActionIds).toContain('reply-quick-approve');
    expect(quickActionState.quickActionIds).toContain('reply-quick-reject');
    await sidebar.submitQuickApprove(feedbackImmediateScenario.responseText);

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
            JSON.stringify(item.response).includes('confirmed') &&
            JSON.stringify(item).includes(feedbackImmediateScenario.responseText),
        );
        return answered &&
          historyJson.includes('feedback_responded') &&
          historyJson.includes('m7-feedback-gate answered') &&
          historyJson.includes(feedbackImmediateScenario.responseText) &&
          state.focusedStatus === 'completed'
          ? { state, feedback, daemonState }
          : undefined;
      },
      20_000,
      'feedback response history and completed task state',
    );

    expect(matched.state.pendingFeedbackTaskIds).not.toContain(taskId);
    expect(matched.state.focusedStatus).toBe('completed');
    expect(JSON.stringify(matched.daemonState.histories)).toContain('feedback_responded');
    expect(JSON.stringify(matched.daemonState.histories)).toContain('m7-feedback-gate answered');
    expect(JSON.stringify(matched.daemonState.histories)).toContain(
      feedbackImmediateScenario.responseText,
    );

    await writeEvidence('m7_feedback_request_immediate_response_sidebar', {
      taskId,
      taskAssertionId: feedbackImmediateScenario.taskAssertionId,
      workspace,
      llmMockRequestLogPath: llmMock.requestLogPath,
      feedback: matched.feedback,
      feedbackId: feedbackRequest.id,
      daemon: matched.daemonState,
      sidebar: matched.state,
    });
  });
});
