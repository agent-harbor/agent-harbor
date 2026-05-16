/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import crypto from 'node:crypto';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';

import { browser, expect } from '@wdio/globals';

import { writeEvidence } from '../../helpers/artifacts';
import {
  daemonBaseUrl,
  LlmMockServer,
  mockAgentLaunchSettings,
  openWorkspaceFolder,
  waitFor,
  type CreateTaskResponse,
} from '../../helpers/scenario';
import { waitForStatusBarText } from '../../helpers/workbench';

type WorkspaceMode = 'window-per-task' | 'multi-root-worktrees' | 'single-window-live-retarget';

interface LiveRetargetState {
  activationId: string;
  platform: NodeJS.Platform;
  editorPid: number;
  current?: {
    taskId: string;
    branchPath: string;
    branchId: string;
  };
  lastDecision?: {
    action: 'initialized-current-task' | 'retargeted' | 'fallback-rerooted-workspace';
    fromTaskId?: string;
    fromBranchPath?: string;
    fromBranchId?: string;
    toTaskId?: string;
    toBranchPath: string;
    toBranchId?: string;
    retargetStatus?: 'not-requested' | 'manifest-only' | 'blocked' | 'retargeted';
    retargeted: boolean;
    osRetargetProven: boolean;
    fallbackRerootedWorkspace: boolean;
    windowReloaded: false;
    manifestChanges: Array<{ path: string; kind: string }>;
    syntheticWatcherEvents: Array<{ uri: string; path: string; kind: string; type: number }>;
    dirtyBuffersStashed: Array<{
      taskId: string;
      editorPid: number;
      relativePath: string;
      sizeBytes: number;
      stored: boolean;
      basename?: string;
    }>;
    lspRestarts: Array<{ command: string; ok: boolean; error?: string }>;
    gitRefresh: { command: string; ok: boolean; error?: string };
    filesExplorerRefresh: { command: string; ok: boolean; error?: string };
  };
  osRetargetProven: boolean;
  fallbackRerootedWorkspace: boolean;
  retargetCallCount: number;
  workspaceFolderEvents: number;
  fakeLspRestartCount: number;
}

interface BranchFixture {
  root: string;
  branchA: string;
  branchB: string;
  branchAId: string;
  branchBId: string;
  hashA: string;
  hashB: string;
}

interface TaskPairFixture {
  branches: BranchFixture;
  taskA: string;
  taskB: string;
  sessionA: string;
  sessionB: string;
  llmA: LlmMockServer;
  llmB: LlmMockServer;
}

async function liveRetargetState(): Promise<LiveRetargetState> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.liveRetarget.state',
    )) as LiveRetargetState;
  });
}

async function resetLiveRetargetState(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    await vscode.commands.executeCommand('agentHarbor.test.liveRetarget.reset');
  });
}

async function setWorkspaceMode(mode: WorkspaceMode): Promise<void> {
  await browser.executeWorkbench(async (vscode, selectedMode) => {
    await vscode.workspace
      .getConfiguration('agentHarbor')
      .update('workspaceMode', selectedMode, vscode.ConfigurationTarget.Global);
  }, mode);
}

async function configureLiveRetargetSettings(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    const config = vscode.workspace.getConfiguration('agentHarbor');
    await config.update(
      'liveRetarget.dirtyBufferPolicy',
      'stash',
      vscode.ConfigurationTarget.Global,
    );
    await config.update(
      'lsp.restartCommands',
      ['agentHarbor.test.liveRetarget.fakeLspRestart'],
      vscode.ConfigurationTarget.Global,
    );
  });
}

async function clearWorkspaceFolders(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    const count = vscode.workspace.workspaceFolders?.length ?? 0;
    if (count > 0 && !vscode.workspace.updateWorkspaceFolders(0, count)) {
      throw new Error('failed to clear workspace folders');
    }
  });
  await browser.waitUntil(
    async () => {
      const folders = await currentWorkspaceFolders();
      return folders.length === 0;
    },
    {
      timeout: 5000,
      interval: 100,
      timeoutMsg: 'workspace folders did not clear',
    },
  );
}

async function closeAllEditors(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    await vscode.commands.executeCommand('workbench.action.closeAllEditors');
  });
}

async function currentWorkspaceFolders(): Promise<string[]> {
  return browser.executeWorkbench(async vscode => {
    return (vscode.workspace.workspaceFolders ?? []).map(
      (folder: { uri: { fsPath: string } }) => folder.uri.fsPath,
    );
  });
}

async function activeEditorSnapshot(): Promise<{ uri?: string; text?: string; dirty?: boolean }> {
  return browser.executeWorkbench(async vscode => {
    const editor = vscode.window.activeTextEditor;
    return {
      uri: editor?.document.uri.fsPath,
      text: editor?.document.getText(),
      dirty: editor?.document.isDirty,
    };
  });
}

async function openFileInWorkbench(filePath: string): Promise<void> {
  await browser.executeWorkbench(async (vscode, target) => {
    const document = await vscode.workspace.openTextDocument(vscode.Uri.file(target));
    await vscode.window.showTextDocument(document, { preview: false });
  }, filePath);
}

async function replaceActiveEditorText(text: string): Promise<void> {
  await browser.executeWorkbench(async (vscode, replacement) => {
    const editor = vscode.window.activeTextEditor;
    if (!editor) {
      throw new Error('no active editor to edit');
    }
    const fullRange = new vscode.Range(
      editor.document.positionAt(0),
      editor.document.positionAt(editor.document.getText().length),
    );
    const ok = await editor.edit((edit: { replace(range: unknown, value: string): void }) =>
      edit.replace(fullRange, replacement),
    );
    if (!ok) {
      throw new Error('failed to replace active editor text');
    }
  }, text);
}

async function prepareBranchDirectories(name: string): Promise<{
  root: string;
  branchA: string;
  branchB: string;
}> {
  const root = await fs.mkdtemp(
    path.join(process.env['AH_VSCODE_E2E_HARNESS_ROOT'] ?? os.tmpdir(), `${name}-`),
  );
  const branchA = path.join(root, 'task-a');
  const branchB = path.join(root, 'task-b');
  await fs.mkdir(path.join(branchA, 'src'), { recursive: true });
  await fs.mkdir(path.join(branchB, 'src'), { recursive: true });

  for (const branch of [branchA, branchB]) {
    await fs.writeFile(path.join(branch, 'src', 'live-target.txt'), 'base live target\n');
    await fs.writeFile(path.join(branch, 'src', 'delete-in-b.txt'), 'base delete marker\n');
  }

  return { root, branchA, branchB };
}

async function createTaskPair(name: string): Promise<TaskPairFixture> {
  const dirs = await prepareBranchDirectories(name);
  const llmA = await LlmMockServer.start(`${name}-task-a`);
  const llmB = await LlmMockServer.start(`${name}-task-b`);
  const launchA = await mockAgentLaunchSettings(`${name}-task-a`, llmA);
  const launchB = await mockAgentLaunchSettings(`${name}-task-b`, llmB);
  const taskAResponse = await postTask(`${name}-task-a`, 'M37 task A', dirs.branchA, launchA);
  const taskBResponse = await postTask(`${name}-task-b`, 'M37 task B', dirs.branchB, launchB);
  const sessionA = firstSessionId(taskAResponse);
  const sessionB = firstSessionId(taskBResponse);

  const baseA = await postJson<{ id: string }>('/api/v1/snapshots', {
    sessionId: sessionA,
    name: `${name}-base-a`,
  });
  const baseB = await postJson<{ id: string }>('/api/v1/snapshots', {
    sessionId: sessionB,
    name: `${name}-base-b`,
  });
  const branchA = await postJson<{ id: string }>('/api/v1/branches', {
    fromSnapshot: baseA.id,
    name: `${name}-branch-a`,
    sessionId: sessionA,
  });
  const branchB = await postJson<{ id: string }>('/api/v1/branches', {
    fromSnapshot: baseB.id,
    name: `${name}-branch-b`,
    sessionId: sessionB,
  });

  await fs.writeFile(path.join(dirs.branchA, 'src', 'live-target.txt'), 'task A live target\n');
  await fs.writeFile(path.join(dirs.branchA, 'src', 'delete-in-b.txt'), 'task A keeps this\n');
  await postJson('/api/v1/snapshots', {
    sessionId: sessionA,
    branchId: branchA.id,
    name: `${name}-branch-a-head`,
  });

  await fs.writeFile(path.join(dirs.branchB, 'src', 'live-target.txt'), 'task B live target\n');
  await fs.rm(path.join(dirs.branchB, 'src', 'delete-in-b.txt'), { force: true });
  await fs.writeFile(path.join(dirs.branchB, 'src', 'added-in-b.txt'), 'task B added file\n');
  await postJson('/api/v1/snapshots', {
    sessionId: sessionB,
    branchId: branchB.id,
    name: `${name}-branch-b-head`,
  });
  initializeGitRepository(dirs.branchA);
  initializeGitRepository(dirs.branchB);

  return {
    branches: {
      ...dirs,
      branchAId: branchA.id,
      branchBId: branchB.id,
      hashA: await hashFile(path.join(dirs.branchA, 'src', 'live-target.txt')),
      hashB: await hashFile(path.join(dirs.branchB, 'src', 'live-target.txt')),
    },
    taskA: taskAResponse.task_id,
    taskB: taskBResponse.task_id,
    sessionA,
    sessionB,
    llmA,
    llmB,
  };
}

async function postTask(
  taskId: string,
  title: string,
  workspacePath: string,
  launch: Awaited<ReturnType<typeof mockAgentLaunchSettings>>,
): Promise<CreateTaskResponse> {
  return postJson<CreateTaskResponse>('/api/v1/tasks', {
    prompt: `Editor M37 manager kickoff: ${title}`,
    repo: { mode: 'none' },
    runtime: { type: 'local' },
    output: { format: 'stream-json', flavor: 'ah', nonInteractive: true },
    workspace_path: workspacePath,
    working_copy_mode: 'in_place',
    agents: [
      {
        type: launch.agentType,
        acpStdioLaunchCommand: {
          binary: launch.acpCommandBinary,
          args: launch.acpCommandArgs,
        },
      },
    ],
    llmProvider: {
      apiStyle: launch.llmProviderApiStyle,
      baseUrl: launch.llmProviderBaseUrl,
      apiKey: launch.llmProviderApiKey,
      model: launch.model,
    },
    taskExecutor: { engine: 'agent-harbor' },
    labels: {
      agentHarborTaskId: taskId,
      agentHarborTaskTitle: title,
      'agentHarbor.taskId': taskId,
      'agentHarbor.taskTitle': title,
    },
  });
}

async function postJson<T = unknown>(apiPath: string, body: unknown): Promise<T> {
  const response = await fetch(`${daemonBaseUrl()}${apiPath}`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  });
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`POST ${apiPath} failed with HTTP ${response.status}: ${text}`);
  }
  return text.length > 0 ? (JSON.parse(text) as T) : (undefined as T);
}

function firstSessionId(response: CreateTaskResponse): string {
  const sessionId = response.session_ids[0];
  if (sessionId === undefined) {
    throw new Error(`task ${response.task_id} did not create a session`);
  }
  return sessionId;
}

async function focusLiveRetargetTask(
  taskId: string,
  expectedBranchPath: string,
  expectedBranchId: string,
): Promise<void> {
  await browser.executeWorkbench(
    async (vscode, request) => {
      await vscode.commands.executeCommand(
        'agentHarbor.test.liveRetarget.focusTaskBranch',
        request,
      );
    },
    {
      taskId,
      branchPath: expectedBranchPath,
      branchId: expectedBranchId,
    },
  );
}

async function waitForTaskBRetarget(fixture: TaskPairFixture): Promise<LiveRetargetState> {
  return waitFor(
    async () => {
      const state = await liveRetargetState();
      const decision = state.lastDecision;
      return decision?.toTaskId === fixture.taskB && state.retargetCallCount > 0
        ? state
        : undefined;
    },
    15_000,
    'task B live retarget diagnostics',
  );
}

async function waitForInitialLiveRetargetFocus(
  fixture: TaskPairFixture,
  taskId: string,
  branchPath: string,
): Promise<LiveRetargetState> {
  return waitFor(
    async () => {
      const state = await liveRetargetState();
      const decision = state.lastDecision;
      return decision?.action === 'initialized-current-task' &&
        decision.toTaskId === taskId &&
        decision.toBranchPath === branchPath &&
        state.current?.taskId === taskId
        ? state
        : undefined;
    },
    15_000,
    `initial live-retarget focus for ${fixture.taskA}`,
  );
}

async function readStash(taskId: string, editorPid: number, relativePath: string): Promise<string> {
  const params = new URLSearchParams({
    editor_pid: editorPid.toString(),
    path: relativePath,
  });
  const response = await fetch(
    `${daemonBaseUrl()}/api/v1/sessions/${encodeURIComponent(taskId)}/stash?${params.toString()}`,
  );
  if (!response.ok) {
    throw new Error(`GET stash failed with HTTP ${response.status}: ${await response.text()}`);
  }
  return response.text();
}

async function hashFile(filePath: string): Promise<string> {
  return crypto
    .createHash('sha256')
    .update(await fs.readFile(filePath))
    .digest('hex');
}

function runGit(cwd: string, args: string[]): void {
  const result = spawnSync('git', args, { cwd, encoding: 'utf8' });
  if (result.status !== 0) {
    throw new Error(
      `git ${args.join(' ')} failed in ${cwd}\nstdout:\n${result.stdout}\nstderr:\n${result.stderr}`,
    );
  }
}

function initializeGitRepository(cwd: string): void {
  runGit(cwd, ['init']);
  runGit(cwd, ['config', 'user.email', 'editor-m37@example.test']);
  runGit(cwd, ['config', 'user.name', 'Editor M37']);
  runGit(cwd, ['add', '.']);
  runGit(cwd, ['commit', '-m', 'Task content fixture']);
}

describe('Agent Harbor VS Code single-window live retarget workspace', () => {
  let fixture: TaskPairFixture | undefined;

  before(async function () {
    this.timeout(120_000);
    await waitForStatusBarText('AH ● connected', 10_000);
    await setWorkspaceMode('single-window-live-retarget');
    await configureLiveRetargetSettings();
  });

  beforeEach(async () => {
    await closeAllEditors();
    await clearWorkspaceFolders();
    await resetLiveRetargetState();
  });

  afterEach(async () => {
    await closeAllEditors();
    await clearWorkspaceFolders();
    await fixture?.llmA.stop();
    await fixture?.llmB.stop();
    if (fixture !== undefined) {
      await fs.rm(fixture.branches.root, { recursive: true, force: true });
    }
    fixture = undefined;
  });

  after(async () => {
    await setWorkspaceMode('window-per-task');
  });

  it('e2e_vscode_model_b_live_retarget', async function () {
    this.timeout(120_000);
    fixture = await createTaskPair('m37-live-retarget');
    await openWorkspaceFolder(fixture.branches.branchA);
    await setWorkspaceMode('single-window-live-retarget');
    await configureLiveRetargetSettings();
    await openFileInWorkbench(path.join(fixture.branches.branchA, 'src', 'live-target.txt'));

    await focusLiveRetargetTask(
      fixture.taskA,
      fixture.branches.branchA,
      fixture.branches.branchAId,
    );
    const before = await waitForInitialLiveRetargetFocus(
      fixture,
      fixture.taskA,
      fixture.branches.branchA,
    );
    await focusLiveRetargetTask(
      fixture.taskB,
      fixture.branches.branchB,
      fixture.branches.branchBId,
    );
    const after = await waitForTaskBRetarget(fixture);
    const folders = await currentWorkspaceFolders();
    const editor = await activeEditorSnapshot();
    const hashB = await hashFile(path.join(fixture.branches.branchB, 'src', 'live-target.txt'));
    const decision = after.lastDecision;

    expect(before.activationId).toBe(after.activationId);
    expect(decision?.windowReloaded).toBe(false);
    expect(decision?.fromBranchId).toBe(fixture.branches.branchAId);
    expect(decision?.toBranchId).toBe(fixture.branches.branchBId);
    expect(decision?.manifestChanges).toContainEqual({
      path: 'src/live-target.txt',
      kind: 'modified',
    });
    expect(decision?.manifestChanges).toContainEqual({
      path: 'src/delete-in-b.txt',
      kind: 'deleted',
    });
    expect(decision?.manifestChanges).toContainEqual({ path: 'src/added-in-b.txt', kind: 'added' });
    expect(decision?.syntheticWatcherEvents.map(event => event.path)).toContain(
      'src/live-target.txt',
    );
    expect(decision?.lspRestarts).toContainEqual({
      command: 'agentHarbor.test.liveRetarget.fakeLspRestart',
      ok: true,
    });
    expect(after.fakeLspRestartCount).toBeGreaterThanOrEqual(1);
    expect(decision?.gitRefresh.command).toBe('git.refresh');
    expect(decision?.filesExplorerRefresh.command).toBe(
      'workbench.files.action.refreshFilesExplorer',
    );
    expect(hashB).toBe(fixture.branches.hashB);
    expect(hashB).not.toBe(fixture.branches.hashA);
    expect(editor.text).toContain('task B live target');

    if (decision?.retargeted === true) {
      expect(decision.osRetargetProven).toBe(true);
      expect(decision.fallbackRerootedWorkspace).toBe(false);
    } else {
      expect(decision?.osRetargetProven).toBe(false);
      expect(decision?.fallbackRerootedWorkspace).toBe(true);
      expect(decision?.retargetStatus).toMatch(/^(manifest-only|blocked)$/);
      expect(folders[0]).toBe(fixture.branches.branchB);
    }

    await writeEvidence('e2e_vscode_model_b_live_retarget', {
      before,
      after,
      folders,
      editor,
      hashB,
      fixture: fixture.branches,
    });
  });

  it('e2e_vscode_model_b_dirty_buffer_stash', async function () {
    this.timeout(120_000);
    fixture = await createTaskPair('m37-dirty-stash');
    await openWorkspaceFolder(fixture.branches.branchA);
    await setWorkspaceMode('single-window-live-retarget');
    await configureLiveRetargetSettings();
    const dirtyBytes = `dirty buffer bytes ${crypto.randomUUID()}\nsecond line\n`;

    await focusLiveRetargetTask(
      fixture.taskA,
      fixture.branches.branchA,
      fixture.branches.branchAId,
    );
    await waitForInitialLiveRetargetFocus(fixture, fixture.taskA, fixture.branches.branchA);
    await openFileInWorkbench(path.join(fixture.branches.branchA, 'src', 'live-target.txt'));
    await replaceActiveEditorText(dirtyBytes);
    expect((await activeEditorSnapshot()).dirty).toBe(true);

    await focusLiveRetargetTask(
      fixture.taskB,
      fixture.branches.branchB,
      fixture.branches.branchBId,
    );
    const after = await waitForTaskBRetarget(fixture);
    const decision = after.lastDecision;
    const stashed = await readStash(fixture.taskA, after.editorPid, 'src/live-target.txt');
    const branchBText = await fs.readFile(
      path.join(fixture.branches.branchB, 'src', 'live-target.txt'),
      'utf8',
    );
    const editor = await activeEditorSnapshot();

    expect(decision?.dirtyBuffersStashed).toContainEqual({
      taskId: fixture.taskA,
      editorPid: after.editorPid,
      relativePath: 'src/live-target.txt',
      sizeBytes: Buffer.byteLength(dirtyBytes),
      stored: true,
      basename: 'live-target.txt',
    });
    expect(stashed).toBe(dirtyBytes);
    expect(branchBText).toBe('task B live target\n');
    expect(branchBText).not.toBe(dirtyBytes);
    expect(editor.text).toContain('task B live target');
    expect(editor.text).not.toContain(dirtyBytes.trim());
    expect(decision?.windowReloaded).toBe(false);

    if (decision?.retargeted !== true) {
      expect(decision?.osRetargetProven).toBe(false);
      expect(decision?.fallbackRerootedWorkspace).toBe(true);
    }

    await writeEvidence('e2e_vscode_model_b_dirty_buffer_stash', {
      after,
      stashed,
      branchBText,
      editor,
      fixture: fixture.branches,
    });
  });
});
