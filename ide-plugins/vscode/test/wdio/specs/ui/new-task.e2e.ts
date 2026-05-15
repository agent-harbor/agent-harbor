/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { spawnSync } from 'node:child_process';
import * as assert from 'node:assert/strict';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import { startRecordingProxy, type RecordingProxy } from '../../helpers/recording-proxy';
import {
  allTaskHistory,
  daemonBaseUrl,
  getSessionDetails,
  getTaskSessions,
  LlmMockServer,
  mockAgentLaunchSettings,
  singleTaskScenario,
  waitFor,
  waitForTaskActivity,
  type MockAgentLaunchSettings,
} from '../../helpers/scenario';
import { AgentHarborSidebar, type SidebarSnapshot } from '../../helpers/webview';
import { refreshDaemonStatus, waitForStatusBarText } from '../../helpers/workbench';

interface GitWorkspace {
  root: string;
  branch: string;
}

interface SessionDetails {
  id: string;
  workspace?: {
    mountPath?: string;
    mount_path?: string;
  };
  vcs?: {
    branch?: string;
  };
  parentSessionIds?: string[];
}

describe('Agent Harbor sidebar new task flow', () => {
  let llmMock: LlmMockServer | undefined;
  let proxy: RecordingProxy | undefined;

  afterEach(async () => {
    await proxy?.close();
    proxy = undefined;
    await llmMock?.stop();
    llmMock = undefined;
  });

  it('e2e_vscode_new_task_flow: submits through the real REST bridge and streams the returned task', async function () {
    this.timeout(90_000);
    await waitForStatusBarText('AH ● connected', 5000);

    const workspace = await prepareGitWorkspace('new-task-flow');
    await openWorkspaceFolder(workspace.root);

    llmMock = await LlmMockServer.start('new-task-flow');
    const launch = await mockAgentLaunchSettings('new-task-flow', llmMock);
    proxy = await startRecordingProxy(daemonBaseUrl());
    await configureNewTaskDefaults(proxy.baseUrl, launch);
    await refreshDaemonStatus();
    await waitForStatusBarText('AH ● connected', 5000);

    const sidebar = await AgentHarborSidebar.open();
    await sidebar.clickNewTask();
    const defaults = await sidebar.waitForNewTaskDefaults();
    expect(defaults.workspacePath).toBe(workspace.root);
    expect(defaults.branch).toBe(workspace.branch);
    expect(defaults.agentType).toBe('acp');
    expect(defaults.model).toBe(launch.model);

    const prompt = 'Editor M6 manager kickoff: create task from VS Code sidebar';
    await sidebar.fillNewTaskPrompt(prompt);
    await waitFor(
      async () => ((await sidebar.newTaskForm()).canSubmit ? true : undefined),
      5000,
      'new task submit button to become enabled after filling the prompt',
    );
    await sidebar.submitNewTask();

    const posted = await waitFor(
      async () => proxy?.taskPosts[0],
      15_000,
      'recorded POST /api/v1/tasks payload through the daemon proxy',
    );
    expect(posted.path).toBe('/api/v1/tasks');
    expect(posted.body).toMatchObject({
      prompt,
      repo: { mode: 'none', branch: workspace.branch },
      runtime: { type: 'local' },
      workspace_path: workspace.root,
      working_copy_mode: 'in_place',
      taskExecutor: { engine: 'agent-harbor' },
      output: { format: 'stream-json', flavor: 'ah', nonInteractive: true },
      llmProvider: {
        apiStyle: 'anthropic',
        baseUrl: launch.llmProviderBaseUrl,
        apiKey: launch.llmProviderApiKey,
        model: launch.model,
      },
      agents: [
        {
          type: 'acp',
          version: 'latest',
          count: 1,
          settings: { model: launch.model },
          acpStdioLaunchCommand: {
            binary: launch.acpCommandBinary,
            args: launch.acpCommandArgs,
          },
        },
      ],
    });

    const created = await waitFor<SidebarSnapshot>(
      async () => {
        const state = await sidebar.state();
        return state.mode === 'timeline' && state.selectedTaskId && state.selectedSessionId
          ? state
          : undefined;
      },
      15_000,
      'sidebar to return to the timeline focused on the created task',
    );
    const taskId = created.selectedTaskId;
    const rootSessionId = created.selectedSessionId;
    await sidebar.waitForTask(taskId, 15_000);

    const taskSessions = await getTaskSessions(taskId);
    expect(taskSessions.task_id).toBe(taskId);
    expect(taskSessions.sessions.map(session => session.id)).toContain(rootSessionId);

    await waitForTaskActivity(taskId, 20_000);
    await sidebar.waitForStatus(taskId, 'completed', 20_000);
    await sidebar.waitForTimelineText(singleTaskScenario.expectedFile, 20_000);

    const matched = await waitFor<{
      ui: SidebarSnapshot;
      daemon: Awaited<ReturnType<typeof allTaskHistory>>;
      session: SessionDetails;
    }>(
      async () => {
        const ui = await sidebar.state();
        const daemon = await allTaskHistory(taskId);
        const session = (await getSessionDetails(rootSessionId)) as SessionDetails;
        const daemonSessionIds = new Set(daemon.sessions.map(candidate => candidate.id));
        const firstCard = ui.timelineCards[0];
        return ui.selectedTaskId === taskId &&
          ui.selectedSessionId === rootSessionId &&
          session.id === rootSessionId &&
          daemonSessionIds.has(rootSessionId) &&
          ui.timelineCards.length > 0 &&
          firstCard !== undefined &&
          firstCard.type === 'workspace' &&
          firstCard.text.includes(workspace.root) &&
          daemon.totalEvents > 0 &&
          ui.sseEventCount >= ui.timelineEventCount &&
          ui.sseEventCount > 0
          ? { ui, daemon, session }
          : undefined;
      },
      20_000,
      'new task accordion row, first SSE-backed timeline card, and daemon metadata to agree',
    );

    const taskSessionIds = new Set(taskSessions.sessions.map(session => session.id));
    const renderedSessionDetails = await Promise.all(
      [...new Set(matched.ui.timelineCards.map(card => card.sessionId))].map(async sessionId => {
        return (await getSessionDetails(sessionId)) as SessionDetails;
      }),
    );
    const renderedSessionDetailsById = new Map(
      renderedSessionDetails.map(session => [session.id, session]),
    );
    const firstCardSession = renderedSessionDetailsById.get(matched.ui.timelineCards[0]!.sessionId);

    assert.ok(matched.ui.taskIds.includes(taskId), `sidebar task list did not include ${taskId}`);
    assert.ok(
      matched.ui.focusedTitle.includes(prompt),
      `focused title ${JSON.stringify(matched.ui.focusedTitle)} did not include prompt`,
    );
    assert.equal(matched.ui.focusedStatus, 'completed');
    assert.ok(
      firstCardSession !== undefined &&
        sessionIsLinkedToTaskRoot(firstCardSession, rootSessionId, taskSessionIds),
      `first timeline card session ${matched.ui.timelineCards[0]!.sessionId} was not linked to root task session ${rootSessionId}`,
    );
    assert.equal(matched.ui.timelineCards[0]!.type, 'workspace');
    assert.ok(
      matched.ui.timelineCards[0]!.text.includes(workspace.root),
      `first timeline card did not include workspace ${workspace.root}`,
    );
    assert.ok(matched.ui.sseEventCount > 0, 'sidebar did not receive SSE events');
    assert.ok(matched.ui.timelineEventCount > 0, 'sidebar did not render timeline cards');
    assert.ok(
      matched.ui.sseEventCount >= matched.ui.timelineEventCount,
      `received ${matched.ui.sseEventCount} SSE events but rendered ${matched.ui.timelineEventCount} cards`,
    );
    assert.ok(
      matched.ui.modifiedFiles.includes(singleTaskScenario.expectedFile),
      `modified files did not include ${singleTaskScenario.expectedFile}`,
    );
    assert.ok(matched.daemon.totalEvents > 0, 'daemon task history was empty');
    assert.ok(
      JSON.stringify(matched.daemon.histories).includes(singleTaskScenario.expectedFile),
      `daemon history did not include ${singleTaskScenario.expectedFile}`,
    );
    assert.ok(
      renderedSessionDetails.every(session =>
        sessionIsLinkedToTaskRoot(session, rootSessionId, taskSessionIds),
      ),
      'at least one rendered timeline card was not backed by a daemon session linked to the root task session',
    );
    assert.equal(sessionWorkspaceMountPath(matched.session), workspace.root);
    assert.equal(matched.session.vcs?.branch, workspace.branch);

    await writeEvidence('m6_new_task_flow', {
      taskId,
      rootSessionId,
      workspace,
      posted,
      sidebar: matched.ui,
      daemon: matched.daemon,
      session: matched.session,
      llmMockRequestLogPath: llmMock.requestLogPath,
    });
  });
});

function sessionWorkspaceMountPath(session: SessionDetails): string | undefined {
  return session.workspace?.mountPath ?? session.workspace?.mount_path;
}

function sessionIsLinkedToTaskRoot(
  session: SessionDetails,
  rootSessionId: string,
  taskSessionIds: Set<string>,
): boolean {
  return (
    session.id === rootSessionId ||
    taskSessionIds.has(session.id) ||
    (session.parentSessionIds?.includes(rootSessionId) ?? false)
  );
}

async function prepareGitWorkspace(name: string): Promise<GitWorkspace> {
  const branch = 'editor-support-m6';
  const root = await fs.mkdtemp(path.join(os.tmpdir(), `ah-vscode-${name}-`));
  await fs.mkdir(path.join(root, 'src'), { recursive: true });
  await fs.writeFile(
    path.join(root, 'Cargo.toml'),
    `[package]
name = "editor-new-task-fixture"
version = "0.1.0"
edition = "2021"
`,
  );
  await fs.writeFile(
    path.join(root, 'src', 'lib.rs'),
    `pub fn greet(name: &str) -> String {
    todo!("implement greeting")
}
`,
  );
  runGit(root, ['init']);
  runGit(root, ['config', 'user.email', 'editor-m6@example.test']);
  runGit(root, ['config', 'user.name', 'Editor M6']);
  runGit(root, ['add', '.']);
  runGit(root, ['commit', '-m', 'Initial fixture']);
  runGit(root, ['checkout', '-b', branch]);
  return { root, branch };
}

function runGit(cwd: string, args: string[]): void {
  const result = spawnSync('git', args, { cwd, encoding: 'utf8' });
  if (result.status !== 0) {
    throw new Error(
      `git ${args.join(' ')} failed in ${cwd}\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    );
  }
}

async function openWorkspaceFolder(workspacePath: string): Promise<void> {
  await browser.executeWorkbench(async (vscode, folderPath) => {
    type WorkspaceFolderLike = { uri: { fsPath: string } };
    const hasFolder = () =>
      vscode.workspace.workspaceFolders?.some(
        (folder: WorkspaceFolderLike) => folder.uri.fsPath === folderPath,
      ) ?? false;

    const count = vscode.workspace.workspaceFolders?.length ?? 0;
    const updated = vscode.workspace.updateWorkspaceFolders(0, count, {
      uri: vscode.Uri.file(folderPath),
      name: 'Editor M6 workspace',
    });
    if (!updated) {
      throw new Error(`failed to open workspace folder: ${folderPath}`);
    }
    if (hasFolder()) {
      return;
    }

    await new Promise<void>((resolve, reject) => {
      const subscriptionRef: { current?: { dispose(): void } } = {};
      const timeout = setTimeout(() => {
        subscriptionRef.current?.dispose();
        const visibleFolders = (vscode.workspace.workspaceFolders ?? [])
          .map((folder: WorkspaceFolderLike) => folder.uri.fsPath)
          .join(', ');
        reject(
          new Error(
            `workspace folder ${folderPath} was not visible after update; visible=[${visibleFolders}]`,
          ),
        );
      }, 5000);
      subscriptionRef.current = vscode.workspace.onDidChangeWorkspaceFolders(() => {
        if (!hasFolder()) {
          return;
        }
        clearTimeout(timeout);
        subscriptionRef.current?.dispose();
        resolve();
      });
    });
  }, workspacePath);
}

async function configureNewTaskDefaults(
  daemonUrl: string,
  launch: MockAgentLaunchSettings,
): Promise<void> {
  await browser.executeWorkbench(
    async (vscode, settings) => {
      const target = vscode.ConfigurationTarget.Global;
      const config = vscode.workspace.getConfiguration('agentHarbor');
      await config.update('daemonUrl', settings.daemonUrl, target);
      await config.update('newTask.agentType', settings.agentType, target);
      await config.update('newTask.agentVersion', 'latest', target);
      await config.update('newTask.model', settings.model, target);
      await config.update('newTask.workingCopyMode', 'in_place', target);
      await config.update('newTask.taskExecutorEngine', 'agent-harbor', target);
      await config.update('newTask.acpCommandBinary', settings.acpCommandBinary, target);
      await config.update('newTask.acpCommandArgs', settings.acpCommandArgs, target);
      await config.update('newTask.llmProviderBaseUrl', settings.llmProviderBaseUrl, target);
      await config.update('newTask.llmProviderApiStyle', settings.llmProviderApiStyle, target);
      await config.update('newTask.llmProviderApiKey', settings.llmProviderApiKey, target);
    },
    {
      daemonUrl,
      ...launch,
    },
  );
}
