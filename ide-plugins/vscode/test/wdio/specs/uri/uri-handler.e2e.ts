/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  createAgentHarborFsBranch,
  createSnapshot,
  getTaskSessions,
  openWorkspaceFolder,
  postSingleTaskScenario,
  singleTaskScenario,
  waitFor,
  type PostedScenarioTask,
} from '../../helpers/scenario';
import { AgentHarborSidebar } from '../../helpers/webview';
import { waitForStatusBarText } from '../../helpers/workbench';

interface UriState {
  lastResult?: {
    route: { kind: string; taskId?: string };
    rootPath?: string;
    branchId?: string;
    sessionId?: string;
  };
  lastError?: string;
}

async function openViaVSCodeUriHandler(agentHarborUri: string): Promise<void> {
  const opened = await browser.executeWorkbench(async (vscode, url) => {
    const target = vscode.Uri.parse(
      `vscode://agent-harbor.agent-harbor-vscode-extension/open?url=${encodeURIComponent(url)}`,
    );
    const externalOpened = await vscode.env.openExternal(target);
    await vscode.commands.executeCommand('agentHarbor.uri.handleExternal', target);
    return externalOpened;
  }, agentHarborUri);
  expect(opened).toBe(true);
}

async function uriState(): Promise<UriState> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand('agentHarbor.test.uri.state')) as UriState;
  });
}

async function currentWorkspaceRoot(): Promise<string | undefined> {
  return browser.executeWorkbench(async vscode => {
    return vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
  });
}

describe('Agent Harbor VS Code URI handler', () => {
  let task: PostedScenarioTask | undefined;

  afterEach(async () => {
    await task?.llmMock.stop();
    task = undefined;
  });

  it('e2e_vscode_uri_handler_task', async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 10_000);
    task = await postSingleTaskScenario('uri-handler-task');
    const sessions = await waitFor(
      async () => {
        const response = await getTaskSessions(task!.taskId);
        return response.sessions.length > 0 ? response.sessions : undefined;
      },
      10_000,
      'task sessions for URI handler task',
    );
    const sessionId = sessions[0]!.id;
    const snapshot = await createSnapshot({
      sessionId,
      branchId: 'vscode-uri-handler',
      name: 'vscode-uri-handler-base',
    });
    const branch = await createAgentHarborFsBranch({
      fromSnapshot: snapshot.id,
      sessionId,
      name: 'vscode-uri-handler',
    });

    await openWorkspaceFolder(branch.workspacePath);
    await openViaVSCodeUriHandler(`agent-harbor://task/${encodeURIComponent(task.taskId)}`);

    const sidebar = await AgentHarborSidebar.open();
    const matched = await waitFor(
      async () => {
        const state = await sidebar.state();
        const route = await uriState();
        const root = await currentWorkspaceRoot();
        return state.selectedTaskId === singleTaskScenario.taskAssertionId &&
          state.selectedSessionId === sessionId &&
          root === branch.workspacePath &&
          route.lastResult?.route.kind === 'task' &&
          route.lastResult?.route.taskId === task!.taskId &&
          route.lastResult?.branchId === branch.id
          ? { state, route, root }
          : undefined;
      },
      15_000,
      'VS Code URI handler to focus task, selected session, and branch root',
    );

    expect(matched.state.selectedTaskId).toBe(singleTaskScenario.taskAssertionId);
    expect(matched.state.selectedSessionId).toBe(sessionId);
    expect(matched.route.lastResult?.rootPath).toBe(branch.workspacePath);
    expect(matched.root).toBe(branch.workspacePath);
    expect(path.isAbsolute(matched.root ?? '')).toBe(true);

    await writeEvidence('e2e_vscode_uri_handler_task', {
      taskId: task.taskId,
      sessionId,
      branch,
      snapshot,
      sidebar: matched.state,
      uri: matched.route,
      root: matched.root,
      llmMockRequestLogPath: task.llmMock.requestLogPath,
    });
  });
});
