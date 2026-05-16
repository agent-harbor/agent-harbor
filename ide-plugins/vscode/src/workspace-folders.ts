/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import fs from 'node:fs/promises';
import path from 'node:path';

import * as vscode from 'vscode';

import type { FocusOrOpenTaskBranchRequest } from './window-broker.js';

const OPEN_TERMINAL_COMMAND = 'agentHarbor.openTerminalInFocused';
const SCOPE_SEARCH_COMMAND = 'agentHarbor.scopeSearchToFocused';
const TEST_STATE_COMMAND = 'agentHarbor.test.workspaceFolders.state';
const TEST_FOCUS_COMMAND = 'agentHarbor.test.workspaceFolders.focusTaskBranch';

export type WorkspaceMode =
  | 'window-per-task'
  | 'multi-root-worktrees'
  | 'single-window-live-retarget';

export interface WorkspaceFolderFocusResult {
  action: 'focused-existing-folder' | 'added-workspace-folder';
  taskId?: string;
  branchPath: string;
  folderName: string;
  workspaceFolderIndex: number;
  workspaceFolderEventDelta: number;
}

export interface ScopedSearchResult {
  taskId?: string;
  branchPath: string;
  query: string;
  files: Array<{ path: string; matches: number }>;
}

export interface WorkspaceFoldersDiagnostics {
  mode: WorkspaceMode;
  focused?: {
    taskId?: string;
    branchPath: string;
    folderName: string;
  };
  workspaceFolderEvents: number;
  lastFocus?: WorkspaceFolderFocusResult;
  lastScopedSearch?: ScopedSearchResult;
  builtInGit?: {
    active: boolean;
    detectWorktrees: boolean;
    repositories: string[];
  };
}

type BuiltInGitDiagnostics = NonNullable<WorkspaceFoldersDiagnostics['builtInGit']>;

function normalizePathForCompare(value: string): string {
  const normalized = path.resolve(value);
  return process.platform === 'win32' ? normalized.toLowerCase() : normalized;
}

function pathsEqual(left: string, right: string): boolean {
  return normalizePathForCompare(left) === normalizePathForCompare(right);
}

function currentWorkspaceMode(): WorkspaceMode {
  return vscode.workspace
    .getConfiguration('agentHarbor')
    .get<WorkspaceMode>('workspaceMode', 'window-per-task');
}

function folderNameFor(request: FocusOrOpenTaskBranchRequest, branchPath: string): string {
  const taskId = request.taskId?.trim();
  return taskId && taskId.length > 0 ? taskId : path.basename(branchPath);
}

function workspaceFolderForPath(branchPath: string): vscode.WorkspaceFolder | undefined {
  return vscode.workspace.workspaceFolders?.find(
    folder => folder.uri.scheme === 'file' && pathsEqual(folder.uri.fsPath, branchPath),
  );
}

async function fileContains(uri: vscode.Uri, query: string): Promise<number> {
  if (query.length === 0) {
    return 1;
  }
  try {
    const text = await fs.readFile(uri.fsPath, 'utf8');
    return text.split(query).length - 1;
  } catch {
    return 0;
  }
}

export class WorkspaceFoldersVM implements vscode.Disposable {
  private readonly disposables: vscode.Disposable[] = [];
  private focused: WorkspaceFolderFocusResult | undefined;
  private workspaceFolderEvents = 0;
  private lastScopedSearch: ScopedSearchResult | undefined;

  constructor(private readonly output: vscode.OutputChannel) {}

  start(): void {
    this.disposables.push(
      vscode.workspace.onDidChangeWorkspaceFolders(() => {
        this.workspaceFolderEvents += 1;
      }),
      vscode.commands.registerCommand(OPEN_TERMINAL_COMMAND, () => this.openTerminalInFocused()),
      vscode.commands.registerCommand(SCOPE_SEARCH_COMMAND, (query?: string, glob?: string) =>
        this.scopeSearchToFocused(query, glob),
      ),
      vscode.commands.registerCommand(TEST_STATE_COMMAND, () => this.diagnostics()),
      vscode.commands.registerCommand(TEST_FOCUS_COMMAND, (request: FocusOrOpenTaskBranchRequest) =>
        this.focusTaskBranch(request),
      ),
    );
  }

  dispose(): void {
    for (const disposable of this.disposables.splice(0)) {
      disposable.dispose();
    }
  }

  mode(): WorkspaceMode {
    return currentWorkspaceMode();
  }

  async focusTaskBranch(
    request: FocusOrOpenTaskBranchRequest,
  ): Promise<WorkspaceFolderFocusResult> {
    const branchPath = request.branchPath.trim();
    if (!branchPath) {
      throw new Error('Task branch path is not available');
    }

    await this.activateBuiltInGit();

    const existing = workspaceFolderForPath(branchPath);
    if (existing !== undefined) {
      const result = this.resultForFolder('focused-existing-folder', request, existing, 0);
      this.focused = result;
      return result;
    }

    const folderName = folderNameFor(request, branchPath);
    const index = vscode.workspace.workspaceFolders?.length ?? 0;
    const folderEvent = this.waitForWorkspaceFolderEvent(branchPath);
    const added = vscode.workspace.updateWorkspaceFolders(index, 0, {
      uri: vscode.Uri.file(branchPath),
      name: folderName,
    });
    if (!added) {
      throw new Error(`Failed to add Agent Harbor task workspace folder: ${branchPath}`);
    }

    const localEvents = await folderEvent;
    const folder = workspaceFolderForPath(branchPath);
    if (folder === undefined) {
      throw new Error(`Workspace folder was not added: ${branchPath}`);
    }
    const result = this.resultForFolder('added-workspace-folder', request, folder, localEvents);
    this.focused = result;
    return result;
  }

  async openTerminalInFocused(): Promise<string> {
    const focused = this.requireFocused();
    const terminal = vscode.window.createTerminal({
      name: focused.taskId ? `Agent Harbor: ${focused.taskId}` : 'Agent Harbor Task',
      cwd: focused.branchPath,
    });
    terminal.show();
    return focused.branchPath;
  }

  async scopeSearchToFocused(query = '', glob = '**/*'): Promise<ScopedSearchResult> {
    const focused = this.requireFocused();
    const folder = workspaceFolderForPath(focused.branchPath);
    if (folder === undefined) {
      throw new Error(`Focused task folder is no longer in the workspace: ${focused.branchPath}`);
    }

    const files = await vscode.workspace.findFiles(
      new vscode.RelativePattern(folder, glob),
      '**/.git/**',
      500,
    );
    const matches: ScopedSearchResult['files'] = [];
    for (const uri of files) {
      if (uri.scheme !== 'file') {
        continue;
      }
      const count = await fileContains(uri, query);
      if (count > 0) {
        matches.push({
          path: path.relative(focused.branchPath, uri.fsPath).split(path.sep).join('/'),
          matches: count,
        });
      }
    }

    const result: ScopedSearchResult = {
      ...(focused.taskId !== undefined ? { taskId: focused.taskId } : {}),
      branchPath: focused.branchPath,
      query,
      files: matches.sort((left, right) => left.path.localeCompare(right.path)),
    };
    this.lastScopedSearch = result;

    try {
      await vscode.commands.executeCommand('workbench.action.findInFiles', {
        query,
        filesToInclude: new vscode.RelativePattern(folder, glob),
        triggerSearch: query.length > 0,
      });
    } catch (error) {
      this.output.appendLine(`Agent Harbor scoped search UI command failed: ${String(error)}`);
    }

    return result;
  }

  async diagnostics(): Promise<WorkspaceFoldersDiagnostics> {
    return {
      mode: this.mode(),
      ...(this.focused !== undefined
        ? {
            focused: {
              ...(this.focused.taskId !== undefined ? { taskId: this.focused.taskId } : {}),
              branchPath: this.focused.branchPath,
              folderName: this.focused.folderName,
            },
          }
        : {}),
      workspaceFolderEvents: this.workspaceFolderEvents,
      ...(this.focused !== undefined ? { lastFocus: this.focused } : {}),
      ...(this.lastScopedSearch !== undefined ? { lastScopedSearch: this.lastScopedSearch } : {}),
      builtInGit: await this.gitDiagnostics(),
    };
  }

  private resultForFolder(
    action: WorkspaceFolderFocusResult['action'],
    request: FocusOrOpenTaskBranchRequest,
    folder: vscode.WorkspaceFolder,
    workspaceFolderEventDelta: number,
  ): WorkspaceFolderFocusResult {
    return {
      action,
      ...(request.taskId !== undefined ? { taskId: request.taskId } : {}),
      branchPath: folder.uri.fsPath,
      folderName: folder.name,
      workspaceFolderIndex: folder.index,
      workspaceFolderEventDelta,
    };
  }

  private async waitForWorkspaceFolderEvent(branchPath: string): Promise<number> {
    return new Promise((resolve, reject) => {
      let events = 0;
      const timeout = setTimeout(() => {
        subscription.dispose();
        reject(new Error(`Workspace folder event did not arrive for: ${branchPath}`));
      }, 5000);
      const subscription = vscode.workspace.onDidChangeWorkspaceFolders(() => {
        events += 1;
        const folder = workspaceFolderForPath(branchPath);
        if (folder === undefined) {
          return;
        }
        clearTimeout(timeout);
        subscription.dispose();
        resolve(events);
      });
    });
  }

  private requireFocused(): WorkspaceFolderFocusResult {
    if (this.focused === undefined) {
      throw new Error('No Agent Harbor task is focused in this workspace.');
    }
    return this.focused;
  }

  private async activateBuiltInGit(): Promise<void> {
    try {
      const gitConfig = vscode.workspace.getConfiguration('git');
      if (gitConfig.get<boolean>('detectWorktrees', true) !== true) {
        await gitConfig.update('detectWorktrees', true, vscode.ConfigurationTarget.Workspace);
      }
      await vscode.extensions.getExtension('vscode.git')?.activate();
    } catch (error) {
      this.output.appendLine(
        `Agent Harbor could not activate built-in Git worktree support: ${String(error)}`,
      );
    }
  }

  private async gitDiagnostics(): Promise<BuiltInGitDiagnostics> {
    const extension = vscode.extensions.getExtension('vscode.git');
    if (extension === undefined) {
      return { active: false, detectWorktrees: false, repositories: [] };
    }

    let api: unknown;
    try {
      api = await extension.activate();
    } catch {
      return { active: false, detectWorktrees: false, repositories: [] };
    }

    const gitApi =
      typeof (api as { getAPI?: unknown }).getAPI === 'function'
        ? (api as { getAPI(version: number): unknown }).getAPI(1)
        : undefined;
    const repositories = Array.isArray((gitApi as { repositories?: unknown }).repositories)
      ? ((gitApi as { repositories: Array<{ rootUri?: vscode.Uri }> }).repositories ?? [])
          .map(repository => repository.rootUri?.fsPath)
          .filter((value): value is string => typeof value === 'string')
      : [];

    return {
      active: extension.isActive,
      detectWorktrees: vscode.workspace
        .getConfiguration('git')
        .get<boolean>('detectWorktrees', true),
      repositories,
    };
  }
}
