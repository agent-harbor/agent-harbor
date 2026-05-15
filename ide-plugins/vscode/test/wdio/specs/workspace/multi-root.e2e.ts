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
} from '../../helpers/scenario';
import { AgentHarborSidebar } from '../../helpers/webview';
import { waitForStatusBarText } from '../../helpers/workbench';

interface WorkspaceFoldersState {
  mode: 'window-per-task' | 'multi-root-worktrees';
  focused?: {
    taskId?: string;
    branchPath: string;
    folderName: string;
  };
  workspaceFolderEvents: number;
  lastFocus?: {
    action: 'focused-existing-folder' | 'added-workspace-folder';
    taskId?: string;
    branchPath: string;
    folderName: string;
    workspaceFolderIndex: number;
    workspaceFolderEventDelta: number;
  };
  lastScopedSearch?: {
    taskId?: string;
    branchPath: string;
    query: string;
    files: Array<{ path: string; matches: number }>;
  };
  builtInGit?: {
    active: boolean;
    detectWorktrees: boolean;
    repositories: string[];
  };
}

interface BranchFixture {
  root: string;
  branchA: string;
  branchB: string;
  hashA: string;
  hashB: string;
}

interface TaskPairFixture {
  branches: BranchFixture;
  taskA: string;
  taskB: string;
  llmA: LlmMockServer;
  llmB: LlmMockServer;
}

async function workspaceFoldersState(): Promise<WorkspaceFoldersState> {
  return browser.executeWorkbench(async vscode => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.test.workspaceFolders.state',
    )) as WorkspaceFoldersState;
  });
}

async function currentWorkspaceFolders(): Promise<string[]> {
  return browser.executeWorkbench(async vscode => {
    return (vscode.workspace.workspaceFolders ?? []).map(
      (folder: { uri: { fsPath: string } }) => folder.uri.fsPath,
    );
  });
}

async function setWorkspaceMode(mode: 'window-per-task' | 'multi-root-worktrees'): Promise<void> {
  await browser.executeWorkbench(async (vscode, selectedMode) => {
    await vscode.workspace
      .getConfiguration('agentHarbor')
      .update('workspaceMode', selectedMode, vscode.ConfigurationTarget.Global);
  }, mode);
}

async function clearWorkspaceFolders(): Promise<void> {
  await browser.executeWorkbench(async vscode => {
    const count = vscode.workspace.workspaceFolders?.length ?? 0;
    if (count > 0 && !vscode.workspace.updateWorkspaceFolders(0, count)) {
      throw new Error('failed to clear workspace folders');
    }
  });
}

async function scopedSearch(query: string): Promise<WorkspaceFoldersState['lastScopedSearch']> {
  return browser.executeWorkbench(async (vscode, selectedQuery) => {
    return (await vscode.commands.executeCommand(
      'agentHarbor.scopeSearchToFocused',
      selectedQuery,
      '**/*.txt',
    )) as WorkspaceFoldersState['lastScopedSearch'];
  }, query);
}

async function openTerminalInFocused(): Promise<string> {
  return browser.executeWorkbench(async vscode => {
    const cwd = (await vscode.commands.executeCommand(
      'agentHarbor.openTerminalInFocused',
    )) as string;
    await new Promise(resolve => setTimeout(resolve, 250));
    for (const terminal of vscode.window.terminals) {
      terminal.dispose();
    }
    return cwd;
  });
}

async function prepareGitWorktreeFixture(name: string): Promise<BranchFixture> {
  const parent = await fs.mkdtemp(
    path.join(process.env['AH_VSCODE_E2E_HARNESS_ROOT'] ?? os.tmpdir(), `${name}-`),
  );
  const branchA = path.join(parent, 'repo');
  const branchB = path.join(parent, 'task-b-worktree');
  await fs.mkdir(path.join(branchA, 'src'), { recursive: true });
  await fs.writeFile(path.join(branchA, 'src', 'search-target.txt'), 'task-a scoped needle\n');
  runGit(branchA, ['init']);
  runGit(branchA, ['config', 'user.email', 'editor-m25@example.test']);
  runGit(branchA, ['config', 'user.name', 'Editor M25']);
  runGit(branchA, ['add', '.']);
  runGit(branchA, ['commit', '-m', 'Initial task A fixture']);
  runGit(branchA, ['checkout', '-b', 'task-a']);
  runGit(branchA, ['worktree', 'add', '-b', 'task-b', branchB, 'task-a']);
  await fs.writeFile(path.join(branchB, 'src', 'search-target.txt'), 'task-b scoped needle\n');
  runGit(branchB, ['add', '.']);
  runGit(branchB, ['commit', '-m', 'Task B fixture']);

  return {
    root: parent,
    branchA,
    branchB,
    hashA: await hashFile(path.join(branchA, 'src', 'search-target.txt')),
    hashB: await hashFile(path.join(branchB, 'src', 'search-target.txt')),
  };
}

async function createTaskPair(name: string): Promise<TaskPairFixture> {
  const branches = await prepareGitWorktreeFixture(name);
  const llmA = await LlmMockServer.start(`${name}-task-a`);
  const llmB = await LlmMockServer.start(`${name}-task-b`);
  const launchA = await mockAgentLaunchSettings(`${name}-task-a`, llmA);
  const launchB = await mockAgentLaunchSettings(`${name}-task-b`, llmB);
  const taskA = await postTask(`${name}-task-a`, 'M25 task A', branches.branchA, launchA);
  const taskB = await postTask(`${name}-task-b`, 'M25 task B', branches.branchB, launchB);
  return { branches, taskA, taskB, llmA, llmB };
}

async function postTask(
  taskId: string,
  title: string,
  workspacePath: string,
  launch: Awaited<ReturnType<typeof mockAgentLaunchSettings>>,
): Promise<string> {
  const response = await fetch(`${daemonBaseUrl()}/api/v1/tasks`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      prompt: `Editor M25 manager kickoff: ${title}`,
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
    }),
  });
  const text = await response.text();
  if (!response.ok) {
    throw new Error(`POST /tasks failed with HTTP ${response.status}: ${text}`);
  }
  const parsed = JSON.parse(text) as { task_id?: string };
  if (parsed.task_id === undefined) {
    throw new Error(`POST /tasks did not return task_id: ${text}`);
  }
  return taskId;
}

async function focusTaskBThroughSidebar(
  fixture: TaskPairFixture,
  options: { openInitialFolder?: boolean } = {},
): Promise<void> {
  if (options.openInitialFolder !== false) {
    await openWorkspaceFolder(fixture.branches.branchA);
  }
  const sidebar = await AgentHarborSidebar.open();
  await sidebar.waitForTask(fixture.taskA, 20_000);
  await sidebar.waitForTask(fixture.taskB, 20_000);
  await waitFor(
    async () => {
      const branchPath = await sidebar.inWebview(async () =>
        browser.execute(taskId => {
          const row = Array.from(document.querySelectorAll('[data-testid="active-task-row"]')).find(
            element => element.getAttribute('data-task-id') === taskId,
          );
          const branchPath = row?.getAttribute('data-branch-path') ?? '';
          return branchPath.length > 0 ? branchPath : undefined;
        }, fixture.taskB),
      );
      return branchPath === fixture.branches.branchB ? branchPath : undefined;
    },
    20_000,
    'task B branch metadata to render in the production sidebar',
  );
  await sidebar.clickTask(fixture.taskB);
  await waitFor(
    async () => {
      const state = await workspaceFoldersState();
      return state.lastFocus?.taskId === fixture.taskB &&
        state.lastFocus.branchPath === fixture.branches.branchB
        ? state
        : undefined;
    },
    10_000,
    'task B focus to route through WorkspaceFoldersVM',
  );
  await waitFor(
    async () => {
      const folders = await currentWorkspaceFolders();
      return folders.includes(fixture.branches.branchB) ? folders : undefined;
    },
    10_000,
    'task B branch to be visible as a workspace folder',
  );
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

describe('Agent Harbor VS Code multi-root worktree workspace', () => {
  let fixture: TaskPairFixture | undefined;

  before(async function () {
    this.timeout(120_000);
    await waitForStatusBarText('AH ● connected', 10_000);
    await setWorkspaceMode('multi-root-worktrees');
  });

  beforeEach(async () => {
    await clearWorkspaceFolders();
  });

  afterEach(async () => {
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

  it('e2e_vscode_model_d_adds_folder', async function () {
    this.timeout(90_000);
    fixture = await createTaskPair('m25-adds-folder');
    await openWorkspaceFolder(fixture.branches.branchA);
    const before = await workspaceFoldersState();

    await focusTaskBThroughSidebar(fixture, { openInitialFolder: false });
    const after = await workspaceFoldersState();
    const folders = await currentWorkspaceFolders();
    const hashA = await hashFile(path.join(fixture.branches.branchA, 'src', 'search-target.txt'));
    const hashB = await hashFile(path.join(fixture.branches.branchB, 'src', 'search-target.txt'));

    expect(after.mode).toBe('multi-root-worktrees');
    expect(after.lastFocus?.action).toBe('added-workspace-folder');
    expect(after.lastFocus?.taskId).toBe(fixture.taskB);
    expect(after.lastFocus?.workspaceFolderIndex).toBeGreaterThan(0);
    expect(after.lastFocus?.workspaceFolderEventDelta).toBe(1);
    expect(after.workspaceFolderEvents).toBeGreaterThanOrEqual(before.workspaceFolderEvents + 1);
    expect(folders[0]).toBe(fixture.branches.branchA);
    expect(folders).toContain(fixture.branches.branchB);
    expect(hashA).toBe(fixture.branches.hashA);
    expect(hashB).toBe(fixture.branches.hashB);
    expect(hashA).not.toBe(hashB);

    await writeEvidence('e2e_vscode_model_d_adds_folder', {
      before,
      after,
      folders,
      hashA,
      hashB,
      fixture: fixture.branches,
    });
  });

  it('e2e_vscode_model_d_scoped_search', async function () {
    this.timeout(90_000);
    fixture = await createTaskPair('m25-scoped-search');
    await focusTaskBThroughSidebar(fixture);

    const terminalCwd = await openTerminalInFocused();
    const result = await scopedSearch('scoped needle');
    expect(terminalCwd).toBe(fixture.branches.branchB);
    expect(result?.taskId).toBe(fixture.taskB);
    expect(result?.branchPath).toBe(fixture.branches.branchB);
    expect(result?.files).toEqual([{ path: 'src/search-target.txt', matches: 1 }]);

    await writeEvidence('e2e_vscode_model_d_scoped_search', {
      terminalCwd,
      result,
      folders: await currentWorkspaceFolders(),
      fixture: fixture.branches,
    });
  });

  it('e2e_vscode_model_d_built_in_git_worktree', async function () {
    this.timeout(90_000);
    fixture = await createTaskPair('m25-built-in-git');
    await focusTaskBThroughSidebar(fixture);

    const state = await waitFor(
      async () => {
        const diagnostics = await workspaceFoldersState();
        const repositories = diagnostics.builtInGit?.repositories ?? [];
        return diagnostics.builtInGit?.active === true &&
          repositories.includes(fixture!.branches.branchB)
          ? diagnostics
          : undefined;
      },
      20_000,
      'built-in Git extension to report the added worktree repository',
    );
    const commonDir = spawnSync('git', ['rev-parse', '--git-common-dir'], {
      cwd: fixture.branches.branchB,
      encoding: 'utf8',
    }).stdout.trim();

    expect(state.builtInGit?.detectWorktrees).toBe(true);
    expect(state.builtInGit?.repositories).toContain(fixture.branches.branchA);
    expect(state.builtInGit?.repositories).toContain(fixture.branches.branchB);
    expect(path.isAbsolute(commonDir)).toBe(true);
    expect(commonDir).not.toBe(path.join(fixture.branches.branchB, '.git'));

    await writeEvidence('e2e_vscode_model_d_built_in_git_worktree', {
      state,
      commonDir,
      fixture: fixture.branches,
    });
  });
});
