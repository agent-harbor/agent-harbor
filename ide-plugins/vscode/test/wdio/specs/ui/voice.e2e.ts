/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { createHash } from 'node:crypto';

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

const responseText = 'Approved from VS Code voice input';

function fixtureWavBytes(): Buffer {
  const sampleRate = 16_000;
  const samples = sampleRate / 4;
  const dataBytes = samples * 2;
  const bytes = Buffer.alloc(44 + dataBytes);
  bytes.write('RIFF', 0);
  bytes.writeUInt32LE(36 + dataBytes, 4);
  bytes.write('WAVEfmt ', 8);
  bytes.writeUInt32LE(16, 16);
  bytes.writeUInt16LE(1, 20);
  bytes.writeUInt16LE(1, 22);
  bytes.writeUInt32LE(sampleRate, 24);
  bytes.writeUInt32LE(sampleRate * 2, 28);
  bytes.writeUInt16LE(2, 32);
  bytes.writeUInt16LE(16, 34);
  bytes.write('data', 36);
  bytes.writeUInt32LE(dataBytes, 40);
  for (let index = 0; index < samples; index += 1) {
    const phase = (index / sampleRate) * 440 * Math.PI * 2;
    bytes.writeInt16LE(Math.trunc(Math.sin(phase) * 0x7fff * 0.25), 44 + index * 2);
  }
  return bytes;
}

async function writeVoiceFixture(): Promise<{ path: string; bytes: Buffer; sha256: string }> {
  const dir = path.join(os.tmpdir(), 'agent-harbor-vscode-voice');
  await fs.mkdir(dir, { recursive: true });
  const bytes = fixtureWavBytes();
  const fixturePath = path.join(dir, `voice-${process.pid}-${Date.now()}.wav`);
  await fs.writeFile(fixturePath, bytes);
  return {
    path: fixturePath,
    bytes,
    sha256: createHash('sha256').update(bytes).digest('hex'),
  };
}

describe('Agent Harbor VS Code voice input', () => {
  let llmMock: LlmMockServer | undefined;

  afterEach(async () => {
    await llmMock?.stop();
    llmMock = undefined;
  });

  it('e2e_vscode_voice_click_to_talk', async function () {
    this.timeout(90_000);
    const fixture = await writeVoiceFixture();
    process.env['AH_VOICE_FIXTURE_WAV'] = fixture.path;
    process.env['AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT'] = responseText;

    await waitForStatusBarText('AH ● connected', 5000);
    const selectedScenarioPath = scenarioFilePath(feedbackImmediateScenario.scenarioFile);
    const workspace = await prepareGitWorkspace('voice-click-to-talk');
    await installFeedbackGateScript(workspace.root);
    await openWorkspaceFolder(workspace.root);
    llmMock = await LlmMockServer.start('voice-click-to-talk', selectedScenarioPath);
    const launch = await mockAgentLaunchSettings(
      'voice-click-to-talk',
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
      'new task submit button to become enabled for voice scenario',
    );
    await sidebar.submitNewTask();

    const created = await waitFor(
      async () => {
        const state = await sidebar.state();
        return state.mode === 'timeline' && state.selectedTaskId ? state : undefined;
      },
      15_000,
      'sidebar to focus created voice task',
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
      expectedText: responseText,
      timeoutMs: 9_500,
    });

    await sidebar.waitForFeedback(
      feedbackRequest.id,
      'Approve the immediate feedback request?',
      15_000,
    );
    await sidebar.inWebview(async () => {
      await browser.execute(base64Audio => {
        (
          window as typeof window & { __agentHarborVoiceFixtureBase64?: string }
        ).__agentHarborVoiceFixtureBase64 = base64Audio;
      }, fixture.bytes.toString('base64'));
    });
    await sidebar.submitVoiceReply();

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
            JSON.stringify(item).includes(responseText),
        );
        return answered &&
          historyJson.includes('feedback_responded') &&
          historyJson.includes('m7-feedback-gate answered') &&
          historyJson.includes(responseText) &&
          state.focusedStatus === 'completed'
          ? { state, feedback, daemonState }
          : undefined;
      },
      20_000,
      'voice feedback response history and completed task state',
    );

    expect(matched.state.pendingFeedbackTaskIds).not.toContain(taskId);
    expect(matched.state.focusedStatus).toBe('completed');

    await writeEvidence('m27_vscode_voice_click_to_talk', {
      taskId,
      workspace,
      feedback: matched.feedback,
      daemon: matched.daemonState,
      sidebar: matched.state,
      voiceFixture: {
        path: fixture.path,
        bytes: fixture.bytes.length,
        sha256: fixture.sha256,
      },
    });
  });
});
